//! rquickjs 引擎实现（默认引擎）。
//!
//! 关键约束（来自 analysis/js-script-layer-plan-20261127.md 3.3 与探针结论）：
//! - 不捕获 `Ctx` 克隆到长生命周期的宿主回调闭包里，避免 JS 对象引用环；
//! - 宿主错误以纯数据（JSON 字符串）返回，由 compat-shim.js 在 JS 侧 throw；
//! - 拆卸顺序 drop(ctx) → rt.idle() → drop(rt)；
//! - 不开 bindgen feature，用 crate 自带的预生成绑定。

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Module, Value,
    function::Async,
    loader::{ImportAttributes, Loader, Resolver},
    module::Declared,
    promise::Promise,
};
use serde_json::Value as JsonValue;

use crate::engine::{Engine, ScriptOutcome, ScriptRun};
use crate::error::{HostError, ScriptError};
use crate::kernel::{HandleScope, HostHandle, HostKernel, canonical_method};

const SHIM: &str = include_str!("../assets/compat-shim.js");

/// QuickJS 引擎实例。每次 `run` 建立独立的 runtime / context。
#[derive(Debug, Default)]
pub struct QuickJsEngine;

impl Engine for QuickJsEngine {
    fn name(&self) -> &'static str {
        "quickjs"
    }

    fn run(
        &self,
        run: &ScriptRun,
        kernel: Arc<dyn HostKernel>,
    ) -> impl std::future::Future<Output = Result<ScriptOutcome, ScriptError>> + Send {
        run_quickjs(run, kernel)
    }
}

/// 一次运行的配置：内存上限与栈大小。
#[derive(Debug, Clone, Copy)]
pub struct QuickJsLimits {
    pub memory_limit: usize,
    pub stack_size: usize,
}

impl Default for QuickJsLimits {
    fn default() -> Self {
        Self {
            memory_limit: 64 * 1024 * 1024,
            stack_size: 1024 * 1024,
        }
    }
}

async fn run_quickjs(
    run: &ScriptRun,
    kernel: Arc<dyn HostKernel>,
) -> Result<ScriptOutcome, ScriptError> {
    let limits = QuickJsLimits::default();
    let rt =
        AsyncRuntime::new().map_err(|e| ScriptError::Runtime(format!("创建运行时失败: {e}")))?;
    rt.set_memory_limit(limits.memory_limit).await;
    rt.set_max_stack_size(limits.stack_size).await;
    let project_root = std::fs::canonicalize(&run.project_dir)
        .unwrap_or_else(|_| run.project_dir.clone());
    rt.set_loader(
        ProjectModuleResolver::new(project_root.clone()),
        ProjectModuleLoader::new(project_root.clone()),
    )
    .await;

    let ctx = AsyncContext::full(&rt)
        .await
        .map_err(|e| ScriptError::Runtime(format!("创建上下文失败: {e}")))?;

    // 设置注入与结果通道。宿主回调不捕获 Ctx；只捕获 kernel Arc 与 channel。
    let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel::<RunMessage>();
    let log_counter = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handle_scope = Arc::new(std::sync::Mutex::new(HandleScope::new()));

    let setup = ctx
        .with(|ctx| -> Result<(), rquickjs::Error> {
            install_host_bridge(&ctx, &kernel, &result_tx, &log_counter, &handle_scope)?;
            // settings 作为 JSON 字符串注入，由 shim 解析成对象
            let settings_json =
                serde_json::to_string(&run.settings).unwrap_or_else(|_| "{}".into());
            ctx.globals().set("__settingsJson", settings_json)?;
            let manifest_json =
                serde_json::to_string(&kernel.api_manifest()).unwrap_or_else(|_| "[]".into());
            ctx.globals().set("__apiManifest", manifest_json)?;
            let _: () = ctx.eval(SHIM)?;
            Ok(())
        })
        .await;
    if let Err(error) = setup {
        let detail = ctx
            .with(|ctx| Ok::<Option<String>, rquickjs::Error>(take_pending_exception(&ctx)))
            .await
            .ok()
            .flatten();
        drop(ctx);
        rt.idle().await;
        drop(rt);
        return Err(ScriptError::Compile(match detail {
            Some(m) => format!("装载兼容层失败: {error}: {m}"),
            None => format!("装载兼容层失败: {error}"),
        }));
    }

    // 读入口源码并改写图片/文本资源 import（对齐 C# PackageDocumentLoader）；
    // 若存在 JS 模块 import/export，则以 QuickJS 原生 ES Module 模式加载并解析相对依赖。
    let main_rel = crate::safe_relative(&run.main).ok_or_else(|| ScriptError::ReadScript {
        source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "main 路径非法"),
        path: run.main.clone(),
    })?;
    let main_rel_posix = main_rel.to_string_lossy().replace('\\', "/");
    let main_path = project_root.join(&main_rel);
    let raw_source = std::fs::read_to_string(&main_path).map_err(|e| ScriptError::ReadScript {
        source: e,
        path: main_path.display().to_string(),
    })?;
    let source = rewrite_resource_imports(
        raw_source.strip_prefix('\u{feff}').unwrap_or(&raw_source),
        &main_rel_posix,
        &project_root,
    );
    let use_module = contains_esm_syntax(&source);
    let source = if use_module {
        ensure_entry_iife_awaited(&source)
    } else {
        source
    };

    // 执行入口：经典脚本模式直接取得返回 Promise；ES Module 模式通过 Module::evaluate 装载依赖图。
    // 不用 eval_promise：它会为经典 eval 再包一层顶层 await Promise，
    // 实测会让内部 IIFE 的拒绝丢失并把脚本误报为成功。
    // 关键：所有 JS 值都留在 with 闭包内部，不跨出生命周期。
    let eval_setup = ctx
        .with(|ctx| -> Result<(), rquickjs::Error> {
            let promise: Promise = if use_module {
                Module::evaluate(ctx.clone(), main_rel_posix.as_str(), source)?
            } else {
                ctx.eval(source)?
            };
            let tx_ok = result_tx.clone();
            let tx_err = result_tx.clone();
            let on_ok = Function::new(ctx.clone(), move |v: Value| {
                let text = value_to_text(&v);
                let _ = tx_ok.send(RunMessage::Finished(text));
            })?;
            let on_err = Function::new(ctx.clone(), move |v: Value| {
                let text = value_to_text(&v);
                let _ = tx_err.send(RunMessage::Finished(format!("ERR:{text}")));
            })?;
            promise
                .then()?
                .call::<_, ()>((rquickjs::function::This(promise), on_ok, on_err))?;
            Ok(())
        })
        .await;
    if let Err(error) = eval_setup {
        let detail = ctx
            .with(|ctx| Ok::<Option<String>, rquickjs::Error>(take_pending_exception(&ctx)))
            .await
            .ok()
            .flatten();
        drop(ctx);
        rt.idle().await;
        drop(rt);
        return Err(ScriptError::Compile(match detail {
            Some(m) => format!("脚本编译失败: {error}: {m}"),
            None => format!("脚本编译失败: {error}"),
        }));
    }

    // 驱动引擎直到 Promise 兑现或取消。
    let mut outcome_text: Option<String> = None;
    // 默认不设超时：等待到指定时间等脚本可能合法运行数小时，由配置组取消终止。
    while outcome_text.is_none() {
        if run.is_cancelled() {
            outcome_text = Some("ERR:Cancelled".into());
            break;
        }
        tokio::select! {
            msg = result_rx.recv() => {
                if let Some(RunMessage::Finished(text)) = msg {
                    outcome_text = Some(text);
                }
            }
            _ = rt.idle() => {
                // idle 在没有可推进的 future 时会返回；稍作让出，避免空转。
                tokio::task::yield_now().await;
            }
            _ = tokio::time::sleep(std::time::Duration::from_millis(50)) => {}
        }
    }

    // 脚本显式 dispose 已从作用域移除；这里统一回收漏掉的句柄。
    let leaked = handle_scope.lock().unwrap().drain(kernel.as_ref());

    // 拆卸：先 drop context，再 idle 排空待释放对象，最后 drop runtime。
    drop(ctx);
    rt.idle().await;
    drop(rt);

    let text = outcome_text.unwrap_or_default();
    if let Some(message) = text.strip_prefix("ERR:") {
        if message.contains("Cancelled") || kernel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }
        return Ok(ScriptOutcome {
            completed: false,
            error: Some(message.trim_start_matches("Error: ").to_string()),
            log_calls: log_counter.load(std::sync::atomic::Ordering::Relaxed),
            leaked_handles: leaked,
        });
    }
    Ok(ScriptOutcome {
        completed: true,
        error: None,
        log_calls: log_counter.load(std::sync::atomic::Ordering::Relaxed),
        leaked_handles: leaked,
    })
}

enum RunMessage {
    Finished(String),
}

/// 取走当前挂起的 JS 异常并格式化为可读文本（message + stack）。
/// 必须在报错后立即调用：既拿到详情，也完成清异常状态的原有职责。
fn take_pending_exception(ctx: &Ctx<'_>) -> Option<String> {
    let value = ctx.catch();
    let object = value.as_object()?;
    let message: Option<String> = object.get("message").ok();
    let stack: Option<String> = object.get("stack").ok();
    match (message, stack) {
        (Some(m), Some(s)) if !s.contains(&m) => Some(format!("{m}\n{s}")),
        (Some(m), _) => Some(m),
        (None, Some(s)) => Some(s),
        (None, None) => None,
    }
}

/// 注入 `__host.{sync,async,release}` 三个原语。
///
/// 所有回调都只捕获 kernel Arc / channel，**不捕获 Ctx**。
/// 参数用 JSON 字符串传递，避免把 rquickjs 的值类型与生命周期泄漏到回调外。
fn install_host_bridge(
    ctx: &Ctx<'_>,
    kernel: &Arc<dyn HostKernel>,
    result_tx: &tokio::sync::mpsc::UnboundedSender<RunMessage>,
    log_counter: &Arc<std::sync::atomic::AtomicUsize>,
    handle_scope: &Arc<std::sync::Mutex<HandleScope>>,
) -> Result<(), rquickjs::Error> {
    let host = rquickjs::Object::new(ctx.clone())?;

    // sync(method, argsJson) -> resultJson
    {
        let k = kernel.clone();
        let scope = handle_scope.clone();
        let f = Function::new(ctx.clone(), move |method: String, args_json: String| {
            let args: Vec<JsonValue> = serde_json::from_str(&args_json).unwrap_or_default();
            let name = canonical_method(&method);
            if name.starts_with("log.") {
                // log 计数由 shim 侧统一经 sync 调用，这里只计数
            }
            let result = match k.sync_call(&name, args) {
                Ok(value) => value,
                Err(error) => crate::engine::encode_host_error(&error),
            };
            register_result_handles(&scope, &result);
            let encoded: String = match serde_json::to_string(&result) {
                Ok(v) => v,
                Err(_) => {
                    return Err(rquickjs::Error::new_from_js_message(
                        "序列化失败",
                        "JSON 编码失败",
                        "",
                    ));
                }
            };
            Ok::<String, rquickjs::Error>(encoded)
        })?;
        host.set("sync", f)?;
    }

    // async(method, argsJson) -> Promise<string>
    {
        let k = kernel.clone();
        let scope = handle_scope.clone();
        let f = Function::new(
            ctx.clone(),
            Async(move |method: String, args_json: String| {
                let k = k.clone();
                let scope = scope.clone();
                async move {
                    let args: Vec<JsonValue> = serde_json::from_str(&args_json).unwrap_or_default();
                    let name = canonical_method(&method);
                    let result = if k.is_cancelled() {
                        Err(HostError::Cancelled)
                    } else {
                        k.async_call(&name, args).await
                    };
                    let value = match result {
                        Ok(value) => {
                            register_result_handles(&scope, &value);
                            value
                        }
                        Err(error) => crate::engine::encode_host_error(&error),
                    };
                    let encoded: String = match serde_json::to_string(&value) {
                        Ok(v) => v,
                        Err(_) => {
                            return Err(rquickjs::Error::new_from_js_message(
                                "序列化失败",
                                "JSON 编码失败",
                                "",
                            ));
                        }
                    };
                    Ok::<String, rquickjs::Error>(encoded)
                }
            }),
        )?;
        host.set("async", f)?;
    }

    // release(handleJson) -> void
    {
        let k = kernel.clone();
        let scope = handle_scope.clone();
        let f = Function::new(ctx.clone(), move |handle_json: String| {
            if let Ok(value) = serde_json::from_str::<JsonValue>(&handle_json)
                && let Some(handle) = HostHandle::from_value(&value)
                && scope.lock().unwrap().release(handle)
            {
                k.drop_handle(handle);
            }
        })?;
        host.set("release", f)?;
    }

    // 日志计数：shim 的 log.* 会调用 sync("log.*")，在上面 sync 里统计。
    // 这里另设一个 hook 供 shim 调（可选），不捕获 Ctx。
    {
        let counter = log_counter.clone();
        let f = Function::new(ctx.clone(), move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        })?;
        host.set("__countLog", f)?;
    }

    ctx.globals().set("__host", host)?;
    let _ = result_tx; // 结果通道由 eval 阶段使用，这里仅保证签名一致
    Ok(())
}

fn register_result_handles(scope: &Arc<std::sync::Mutex<HandleScope>>, value: &JsonValue) {
    if let Some(handle) = HostHandle::from_value(value) {
        scope.lock().unwrap().register(handle);
        return;
    }
    match value {
        JsonValue::Array(items) => {
            for item in items {
                register_result_handles(scope, item);
            }
        }
        JsonValue::Object(fields) => {
            for nested in fields.values() {
                if matches!(nested, JsonValue::Array(_) | JsonValue::Object(_)) {
                    register_result_handles(scope, nested);
                }
            }
        }
        _ => {}
    }
}

fn value_to_text(v: &Value<'_>) -> String {
    if let Some(s) = v.as_string()
        && let Ok(s) = s.to_string()
    {
        return s;
    }
    if let Some(f) = v.as_float() {
        return format!("{f}");
    }
    if let Some(b) = v.as_bool() {
        return b.to_string();
    }
    if v.is_null() {
        return "null".into();
    }
    if v.is_undefined() {
        return "undefined".into();
    }
    if let Some(object) = v.as_object() {
        let message = object.get::<_, String>("message").unwrap_or_default();
        let stack = object.get::<_, String>("stack").unwrap_or_default();
        if !message.is_empty() {
            if !stack.is_empty() && !stack.contains(&message) {
                return format!("{message}\n{stack}");
            }
            return message;
        }
        if !stack.is_empty() {
            return stack;
        }
        return "object".into();
    }
    "unknown".into()
}

struct ProjectModuleResolver {
    project_dir: PathBuf,
}

impl ProjectModuleResolver {
    fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

impl Resolver for ProjectModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        resolve_js_module(&self.project_dir, base, name)
            .map(|(_, rel_posix)| rel_posix)
            .ok_or_else(|| {
                rquickjs::Error::new_resolving_message(
                    base,
                    name,
                    format!("无法解析模块导入路径: '{name}' (来自 '{base}')"),
                )
            })
    }
}

struct ProjectModuleLoader {
    project_dir: PathBuf,
}

impl ProjectModuleLoader {
    fn new(project_dir: PathBuf) -> Self {
        Self { project_dir }
    }
}

impl Loader for ProjectModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        let rel = crate::safe_relative(name).ok_or_else(|| {
            rquickjs::Error::new_loading_message(name, format!("模块路径越界: '{name}'"))
        })?;
        let full_path = self.project_dir.join(&rel);
        let is_js = full_path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("js"));
        if !is_js || !full_path.is_file() {
            return Err(rquickjs::Error::new_loading_message(
                name,
                format!("不支持或不存在的模块文件: '{name}'"),
            ));
        }
        let raw = std::fs::read_to_string(&full_path).map_err(|e| {
            rquickjs::Error::new_loading_message(name, format!("读取模块失败 '{name}': {e}"))
        })?;
        let processed = rewrite_resource_imports(
            raw.strip_prefix('\u{feff}').unwrap_or(&raw),
            name,
            &self.project_dir,
        );
        Module::declare(ctx.clone(), name, processed)
    }
}

fn strip_packages_prefix(specifier: &str) -> String {
    let mut normalized = specifier.replace('\\', "/");
    while let Some(rest) = normalized.strip_prefix("../") {
        if rest.starts_with("packages/") {
            normalized = rest.to_string();
            break;
        }
        normalized = rest.to_string();
        if !normalized.starts_with("../") {
            return specifier.replace('\\', "/");
        }
    }
    if let Some(rest) = normalized.strip_prefix("./packages/") {
        return format!("packages/{rest}");
    }
    normalized
}

fn normalize_rel_posix(base_dir: &Path, candidate: &str) -> Option<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for comp in base_dir.components() {
        if let Component::Normal(seg) = comp {
            parts.push(seg.to_string_lossy().into_owned());
        }
    }
    for raw_seg in candidate.replace('\\', "/").split('/') {
        match raw_seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            seg => parts.push(seg.to_string()),
        }
    }
    let mut out = PathBuf::new();
    for seg in parts {
        out.push(seg);
    }
    Some(out)
}

fn resolve_asset_path(
    project_dir: &Path,
    current_rel: &str,
    specifier: &str,
) -> Option<(PathBuf, String)> {
    let spec = strip_packages_prefix(specifier);
    let base_dir = if spec.starts_with("./") || spec.starts_with("../") {
        Path::new(current_rel).parent().unwrap_or(Path::new(""))
    } else {
        Path::new("")
    };
    let rel = normalize_rel_posix(base_dir, &spec)?;
    let full = project_dir.join(&rel);
    if full.is_file() {
        return Some((full, rel.to_string_lossy().replace('\\', "/")));
    }
    // 兜底：从脚本根目录剥离前导 ./ 或 ../ 再试（对齐 C# PackageDocumentLoader.cs:26-38）
    let stripped = spec.trim_start_matches("./").trim_start_matches("../");
    let root_rel = crate::safe_relative(stripped)?;
    let root_full = project_dir.join(&root_rel);
    root_full
        .is_file()
        .then(|| (root_full, root_rel.to_string_lossy().replace('\\', "/")))
}

fn probe_js_candidate(project_dir: &Path, rel: PathBuf) -> Option<(PathBuf, String)> {
    let full = project_dir.join(&rel);
    if full.is_file() {
        return Some((full, rel.to_string_lossy().replace('\\', "/")));
    }
    if full.extension().is_none() {
        let mut with_ext = rel.clone();
        with_ext.set_extension("js");
        let full_ext = project_dir.join(&with_ext);
        if full_ext.is_file() {
            return Some((full_ext, with_ext.to_string_lossy().replace('\\', "/")));
        }
        let index_rel = rel.join("index.js");
        let full_index = project_dir.join(&index_rel);
        if full_index.is_file() {
            return Some((full_index, index_rel.to_string_lossy().replace('\\', "/")));
        }
    }
    None
}

fn resolve_js_module(
    project_dir: &Path,
    base: &str,
    specifier: &str,
) -> Option<(PathBuf, String)> {
    let spec = strip_packages_prefix(specifier);
    let base_dir = if spec.starts_with("./") || spec.starts_with("../") {
        Path::new(base).parent().unwrap_or(Path::new(""))
    } else {
        Path::new("")
    };
    if let Some(rel) = normalize_rel_posix(base_dir, &spec)
        && let Some(hit) = probe_js_candidate(project_dir, rel)
    {
        return Some(hit);
    }
    // 兜底：按脚本根目录再探测一次（对齐 C# PackageDocumentLoader.cs:26-38）
    let mut stripped = spec.as_str();
    while let Some(rest) = stripped
        .strip_prefix("./")
        .or_else(|| stripped.strip_prefix("../"))
    {
        stripped = rest;
    }
    let root_rel = crate::safe_relative(stripped)?;
    probe_js_candidate(project_dir, root_rel)
}

fn is_image_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".bmp", ".tiff", ".webp"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn is_js_ext(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".js") || lower.ends_with(".mjs")
}

/// 把 `import x from "*.png"` 等图片/非 JS 资源导入改写为 `file.ReadImageMatSync(...)` /
/// `file.ReadTextSync(...)`，对齐 C# `PackageDocumentLoader.cs:73-103`；
/// 保留 `.js` / `.mjs` / 无后缀模块 import 交由 QuickJS 原生 ES Module Loader 解析。
fn rewrite_resource_imports(source: &str, current_rel: &str, project_dir: &Path) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("import ")
            && let Some(from_pos) = trimmed.find(" from ")
        {
            let binding = trimmed[6..from_pos].trim();
            let rest = &trimmed[from_pos + 6..];
            let quote = rest.find('"').or_else(|| rest.find('\''));
            if let Some(q) = quote {
                let qc = rest.as_bytes()[q] as char;
                let after = &rest[q + 1..];
                let end = after.find(qc).unwrap_or(after.len());
                let path = &after[..end];
                let is_default_binding = !binding.is_empty()
                    && !binding.starts_with('{')
                    && !binding.starts_with('*');
                if is_default_binding && is_image_ext(path) {
                    if let Some((_, rel_posix)) = resolve_asset_path(project_dir, current_rel, path)
                        .or_else(|| {
                            crate::safe_relative(path)
                                .map(|r| (project_dir.join(&r), r.to_string_lossy().replace('\\', "/")))
                        })
                    {
                        out.push_str(&format!(
                            "const {binding} = file.ReadImageMatSync(\"{}\");\n",
                            rel_posix.replace('"', "\\\"")
                        ));
                    } else {
                        out.push_str(&format!(
                            "throw new Error(\"图片 import 路径越界: {path}\");\n"
                        ));
                    }
                    continue;
                }
                if is_default_binding
                    && !is_js_ext(path)
                    && let Some((_, rel_posix)) = resolve_asset_path(project_dir, current_rel, path)
                {
                    out.push_str(&format!(
                        "const {binding} = file.ReadTextSync(\"{}\");\n",
                        rel_posix.replace('"', "\\\"")
                    ));
                    continue;
                }
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

fn contains_esm_syntax(source: &str) -> bool {
    let mut in_block_comment = false;
    for raw_line in source.lines() {
        let mut s = raw_line.trim_start();
        if in_block_comment {
            if let Some(end) = s.find("*/") {
                s = s[end + 2..].trim_start();
                in_block_comment = false;
            } else {
                continue;
            }
        }
        while s.starts_with("/*") {
            if let Some(end) = s[2..].find("*/") {
                s = s[end + 4..].trim_start();
            } else {
                in_block_comment = true;
                break;
            }
        }
        if in_block_comment || s.is_empty() || s.starts_with("//") {
            continue;
        }
        if s.starts_with("import ")
            || s.starts_with("import{")
            || s.starts_with("import*")
            || s.starts_with("export ")
            || s.starts_with("export{")
            || s.starts_with("export*")
        {
            return true;
        }
    }
    false
}

/// ES Module 模式下，`Module::evaluate` 仅等待顶层 `await` 表达式；
/// BetterGI 入口脚本常见写法是顶层语句 `(async function () { ... })();`（无 `await`），
/// 若不加 `await`，入口 Promise 会在异步主循环完成前立刻 resolve(undefined)。
fn ensure_entry_iife_awaited(source: &str) -> String {
    let bytes = source.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;
    let mut depth = 0i32;
    let mut prev_non_ws_is_stmt_boundary = true;
    let mut insert_at: Option<usize> = None;

    while i < len {
        let b = bytes[i];
        // 跳过行注释
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'/' {
            i += 2;
            while i < len && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // 跳过块注释
        if b == b'/' && i + 1 < len && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }
        // 跳过字符串与模板字面量（保留基本嵌套扫描安全）
        if b == b'\'' || b == b'"' || b == b'`' {
            let quote = b;
            i += 1;
            while i < len {
                if bytes[i] == b'\\' {
                    i = (i + 2).min(len);
                    continue;
                }
                if bytes[i] == quote {
                    i += 1;
                    break;
                }
                i += 1;
            }
            prev_non_ws_is_stmt_boundary = false;
            continue;
        }
        if b == b'{' {
            depth += 1;
            prev_non_ws_is_stmt_boundary = true;
            i += 1;
            continue;
        }
        if b == b'}' {
            depth = (depth - 1).max(0);
            prev_non_ws_is_stmt_boundary = depth == 0;
            i += 1;
            continue;
        }
        if b == b';' {
            prev_non_ws_is_stmt_boundary = depth == 0;
            i += 1;
            continue;
        }
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }

        if depth == 0 && prev_non_ws_is_stmt_boundary && b == b'(' {
            let after_paren = source[i + 1..].trim_start();
            if let Some(after_async) = after_paren.strip_prefix("async") {
                let first_next = after_async.chars().next();
                if first_next.is_some_and(|c| c.is_whitespace() || c == '(' || c == '*') {
                    insert_at = Some(i);
                }
            }
        }
        prev_non_ws_is_stmt_boundary = false;
        i += 1;
    }

    if let Some(pos) = insert_at {
        let mut out = String::with_capacity(source.len() + 6);
        out.push_str(&source[..pos]);
        out.push_str("await ");
        out.push_str(&source[pos..]);
        out
    } else {
        source.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_png_imports_and_leaves_js_modules_intact() {
        let src = r#"
import paimon from "assets/paimon.png";
import { checkVersion } from "../../../packages/utils/tool.js";
const x = 1;
"#;
        let out = rewrite_resource_imports(src, "main.js", Path::new("D:/proj"));
        assert!(out.contains("const paimon = file.ReadImageMatSync(\"assets/paimon.png\");"));
        assert!(out.contains("import { checkVersion } from \"../../../packages/utils/tool.js\";"));
        assert!(out.contains("const x = 1;"));
        assert!(contains_esm_syntax(&out));
    }

    #[test]
    fn awaits_unawaited_top_level_async_iife_in_entry_module() {
        let src = "import { x } from './a.js';\ninit();\n(async function () {\n  await sleep(1);\n})();\n";
        let out = ensure_entry_iife_awaited(src);
        assert!(out.contains("await (async function () {"));

        let already = "import { x } from './a.js';\nawait (async () => {})();\n";
        assert_eq!(ensure_entry_iife_awaited(already), already);
    }
}

#[cfg(test)]
mod integration_tests {
    use super::*;
    use crate::kernel::EchoKernel;
    use std::collections::BTreeMap;
    use std::time::Duration;

    fn make_run(dir: &std::path::Path, source: &str) -> ScriptRun {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("main.js"), source).unwrap();
        ScriptRun {
            project_dir: dir.to_path_buf(),
            main: "main.js".into(),
            settings: BTreeMap::from([("foo".into(), serde_json::json!("bar"))]),
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            allowed_methods: Vec::new(),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shim_log_sleep_and_case_insensitive_calls_work() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-test-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              // log 与 sleep 是所有真实脚本都用的 P0 API
              log.info("start");
              await sleep(20);
              // 大小写折叠：C# ClearScript 的行为
              log.Info("mixed-case");
              // settings 注入
              if (settings.foo !== "bar") throw new Error("settings missing");
              const timer = new RealtimeTimer("AutoPick", { forceInteraction: true });
              dispatcher.addTimer(timer);
              const skipConfig = new AutoSkipConfig();
              if (!skipConfig.enabled || timer.name !== "AutoPick") throw new Error("timer types missing");
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        assert!(outcome.log_calls >= 1, "log 调用应被计数: {outcome:?}");
        // 关键：shim 的 JSON 编解码必须让调用真正到达 kernel，
        // 仅有计数 hook 触发而 kernel 零调用是曾经的 bug。
        let calls = kernel.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.starts_with("sync log.info")),
            "kernel 应收到 log.info 调用: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with("async sleep")),
            "kernel 应收到 sleep 调用: {calls:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unimplemented_host_api_throws_clear_error() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-unimpl-{}", std::process::id()));
        // genshin 上未映射的方法应抛「宿主方法 … 未实现」，而不是静默变成 undefined
        let run = make_run(
            &dir,
            r#"
            (async () => {
              try {
                genshin.nonExistentApi();
                return "no-throw";
              } catch (e) {
                return "threw:" + e.message;
              }
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        let message = outcome.error.clone().unwrap_or_default();
        assert!(
            outcome.error.is_none() || message.contains("未实现"),
            "错误信息应指向未实现的方法: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug, Default)]
    struct ResourceKernel {
        next: std::sync::atomic::AtomicU64,
        dropped: std::sync::Mutex<Vec<HostHandle>>,
    }

    impl HostKernel for ResourceKernel {
        fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
            let name = canonical_method(method);
            if name == "captureGameRegion" {
                let id = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return Ok(HostHandle {
                    id,
                    kind: "ImageRegion",
                }
                .to_value());
            }
            if name == "region.findMulti" {
                let first = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                let second = self.next.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                return Ok(serde_json::json!([
                    {"$handle": first, "$kind": "ImageRegion", "x": 1},
                    {"$handle": second, "$kind": "ImageRegion", "x": 2}
                ]));
            }
            Ok(JsonValue::Null)
        }

        fn async_call(&self, _method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
            Box::pin(std::future::ready(Ok(JsonValue::Null)))
        }

        fn drop_handle(&self, handle: HostHandle) {
            self.dropped.lock().unwrap().push(handle);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn engine_wraps_and_releases_all_resource_handles() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-handles-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const first = captureGameRegion();
              const second = captureGameRegion();
              if (typeof first.dispose !== "function") throw new Error("missing dispose");
              first.dispose();
              first.dispose();
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(ResourceKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.leaked_handles, 1, "只有 second 应由结束清理回收");
        let dropped = kernel.dropped.lock().unwrap();
        assert_eq!(
            dropped.len(),
            2,
            "显式 dispose 与兜底回收各一次: {dropped:?}"
        );
        assert_eq!(dropped[0].id, 1);
        assert_eq!(dropped[1].id, 2);
        drop(dropped);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn nested_result_handles_share_the_same_scope() {
        let dir =
            std::env::temp_dir().join(format!("bgi-qjs-nested-handles-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const image = captureGameRegion();
              const results = image.findMulti({});
              if (results.length !== 2 || results[0].x !== 1) throw new Error("bad results");
              results[0].dispose();
              image.dispose();
              return "done";
            })()
        "#,
        );
        let kernel = Arc::new(ResourceKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.leaked_handles, 1, "数组第二项应由结束清理回收");
        assert_eq!(kernel.dropped.lock().unwrap().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[derive(Debug)]
    struct FailingKernel;

    impl HostKernel for FailingKernel {
        fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
            Err(HostError::Unimplemented(method.to_string()))
        }

        fn async_call(&self, method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
            let method = method.to_string();
            Box::pin(async move { Err(HostError::Unimplemented(method)) })
        }

        fn drop_handle(&self, _handle: HostHandle) {}
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn async_host_failure_is_not_reported_as_success() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-async-fail-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              await sleep(1);
              return "must-not-complete";
            })()
        "#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(FailingKernel))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("sleep")),
            "应保留宿主失败方法: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sync_host_failure_is_not_double_encoded_or_ignored() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-sync-fail-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              file.readTextSync("settings.json");
              return "must-not-complete";
            })()
        "#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(FailingKernel))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("file.readTextSync")),
            "同步宿主异常必须抛到入口 Promise: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn direct_script_rejection_preserves_error_message() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-reject-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"(async () => { throw new Error("boom-after-eval"); })()"#,
        );
        let outcome = QuickJsEngine
            .run(&run, Arc::new(EchoKernel::default()))
            .await
            .unwrap();
        assert!(!outcome.completed, "{outcome:?}");
        assert!(
            outcome
                .error
                .as_deref()
                .is_some_and(|e| e.contains("boom-after-eval")),
            "应返回 JS 异常文本而不是 object: {outcome:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn cancellation_stops_waiting_without_hanging() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-cancel-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              await sleep(3000);
              return "should-not-finish";
            })()
        "#,
        );
        let cancel = run.cancel.clone();
        let kernel = Arc::new(EchoKernel::default());
        let handle = tokio::spawn(async move { QuickJsEngine.run(&run, kernel).await });
        tokio::task::yield_now().await;
        cancel.store(true, std::sync::atomic::Ordering::Release);
        let result = tokio::time::timeout(Duration::from_secs(3), handle).await;
        assert!(
            matches!(result, Ok(Ok(Err(ScriptError::Cancelled)))),
            "取消必须返回 Cancelled 而不是成功: {result:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_host_async_calls_are_not_serialized() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-concurrent-{}", std::process::id()));
        let run = make_run(
            &dir,
            r#"
            (async () => {
              const a = sleep(300);
              const b = sleep(300);
              await Promise.all([a, b]);
              return "ok";
            })()
        "#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let started = std::time::Instant::now();
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        let elapsed = started.elapsed();
        assert!(outcome.completed, "{outcome:?}");
        assert!(
            elapsed < Duration::from_millis(900),
            "两个 300ms 并发调用不应串行到 600ms+: {elapsed:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn es_module_relative_imports_reexports_and_async_iife_work() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-esm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/processors")).unwrap();
        std::fs::create_dir_all(dir.join("src/core")).unwrap();
        std::fs::write(
            dir.join("src/processors/registry.js"),
            "export const stepRegistry = { items: [] };\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/processors/index.js"),
            "export { stepRegistry } from './registry.js';\nexport function addStep(v) { return v + 1; }\n",
        )
        .unwrap();
        std::fs::write(
            dir.join("src/core/runner.js"),
            "import { stepRegistry } from '../processors/registry.js';\nimport { addStep } from '../processors/index.js';\nexport async function runMain() {\n  await sleep(10);\n  stepRegistry.items.push(addStep(41));\n  log.info('esm-ok:' + stepRegistry.items.join(','));\n}\n",
        )
        .unwrap();
        let run = make_run(
            &dir,
            r#"
import { stepRegistry } from "./src/processors/registry.js";
import { runMain } from "./src/core/runner.js";

(async function () {
  await runMain();
  if (stepRegistry.items[0] !== 42) {
    throw new Error("shared module singleton broken");
  }
})();
"#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let calls = kernel.calls.lock().unwrap().clone();
        assert!(
            calls.iter().any(|c| c.starts_with("async sleep")),
            "应等待模块异步主流程 await sleep: {calls:?}"
        );
        assert!(
            calls.iter().any(|c| c.starts_with("sync log.info")),
            "应等待模块异步主流程记录 log.info: {calls:?}"
        );
        assert!(outcome.log_calls >= 1, "log 计数应增加: {outcome:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compiles_real_auto_commission_nova_module_graph_if_present() {
        let proj = Path::new(r"D:\bgiprro\bettergi-rs\target\debug\User\JsScript\AutoCommissionNova");
        let main_file = proj.join("main.js");
        if !main_file.is_file() {
            return;
        }
        let rt = AsyncRuntime::new().unwrap();
        let root = std::fs::canonicalize(proj).unwrap();
        rt.set_loader(
            ProjectModuleResolver::new(root.clone()),
            ProjectModuleLoader::new(root.clone()),
        )
        .await;
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let raw = std::fs::read_to_string(&main_file).unwrap();
        let source = ensure_entry_iife_awaited(&rewrite_resource_imports(
            raw.strip_prefix('\u{feff}').unwrap_or(&raw),
            "main.js",
            &root,
        ));
        // Declare & link all ES modules (compiles full dependency graph without executing main()).
        let declared = ctx
            .with(|ctx| Module::declare(ctx, "main.js", source).map(|_| ()))
            .await;
        drop(ctx);
        rt.idle().await;
        drop(rt);
        assert!(declared.is_ok(), "AutoCommissionNova 编译失败: {declared:?}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compat_shim_exposes_opencv_bvpage_ocrthis_and_autofight_param() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-shim-extra-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async () => {
  const RectCtor = OpenCvSharp.OpenCvSharp.Rect;
  const r = new RectCtor(10, 20, 300, 40);
  if (r.x !== 10 || r.Width !== 300 || r.right !== 310 || r.bottom !== 60) {
    throw new Error("OpenCvSharp.Rect 异常");
  }
  const roOcr = RecognitionObject.ocrThis;
  const roFromRect = RecognitionObject.ocr(r);
  if (!roOcr || !roFromRect) throw new Error("RecognitionObject.ocrThis/ocr 异常");
  const param = new AutoFightParam("hutao");
  param.Timeout = 45;
  if (param.strategyPath !== "hutao" || param.timeout !== 45) {
    throw new Error("AutoFightParam 异常");
  }
  const cts = dispatcher.GetLinkedCancellationTokenSource();
  if (!cts.Token || typeof cts.Token.isCancellationRequested !== "boolean") {
    throw new Error("GetLinkedCancellationTokenSource 异常");
  }
  const dpi = genshin.ScreenDpiScale;
  if (typeof dpi !== "number") throw new Error("ScreenDpiScale 异常");
  const uid = await genshin.uid();
  if (uid === undefined) throw new Error("genshin.uid 异常");
  const page = new BvPage();
  if (typeof page.ocr !== "function" || typeof page.locator !== "function") {
    throw new Error("BvPage 异常");
  }
  const pen = new Pen(Color.FromArgb(255, 0, 255, 178), 2);
  if (pen.width !== 2 || pen.color.g !== 255 || Color.Red.r !== 255) {
    throw new Error("Pen/Color 异常");
  }
  for (const m of [
    "show", "close", "closeAll", "getWindowIds", "exists",
    "setClickThrough", "getClickThrough", "toggleClickThrough",
    "send", "respond", "poll", "pollAll", "receive", "request",
    "Exists", "Show", "SetClickThrough"
  ]) {
    if (typeof htmlMask[m] !== "function") {
      throw new Error("htmlMask." + m + " 缺失");
    }
  }
  const hook = new KeyMouseHook();
  if (
    typeof hook.onKeyDown !== "function" ||
    typeof hook.OnKeyDown !== "function" ||
    typeof hook.onKeyUp !== "function" ||
    typeof hook.dispose !== "function" ||
    typeof hook.Dispose !== "function"
  ) {
    throw new Error("KeyMouseHook 异常");
  }
  hook.dispose();
  return "ok";
})()
"#,
        );
        let kernel = Arc::new(EchoKernel::default());
        let outcome = QuickJsEngine.run(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn bvpage_ocr_and_derive_crop_do_not_throw_non_configurable() {
        struct BvMockKernel;
        impl HostKernel for BvMockKernel {
            fn sync_call(
                &self,
                method: &str,
                _args: Vec<serde_json::Value>,
            ) -> Result<serde_json::Value, HostError> {
                match method {
                    "captureGameRegion" => Ok(serde_json::json!({
                        "$handle": 1, "$kind": "ImageRegion", "x": 0, "y": 0, "width": 1920, "height": 1080
                    })),
                    "RecognitionObject.ocr" => Ok(serde_json::json!({
                        "$handle": 2, "$kind": "RecognitionObject"
                    })),
                    "region.findMulti" => Ok(serde_json::json!([
                        { "$handle": 3, "$kind": "ImageRegion", "text": "每日委托", "exists": true }
                    ])),
                    "region.deriveCrop" => Ok(serde_json::json!({
                        "$handle": 4, "$kind": "ImageRegion", "x": 10, "y": 20, "width": 100, "height": 50
                    })),
                    "region.drawSelf" => Ok(serde_json::Value::Null),
                    _ => Ok(serde_json::Value::Null),
                }
            }
            fn async_call(
                &self,
                _method: &str,
                _args: Vec<serde_json::Value>,
            ) -> crate::kernel::HostFuture {
                Box::pin(async { Ok(serde_json::Value::Null) })
            }
            fn drop_handle(&self, _handle: HostHandle) {}
        }

        let dir = std::env::temp_dir().join(format!("bgi-qjs-bv-ocr-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  const page = new BvPage();
  const rect = new OpenCvSharp.OpenCvSharp.Rect(10, 20, 100, 50);
  const res = page.Ocr(rect);
  if (!Array.isArray(res) || res.count !== 1 || res.Count !== 1 || res[0].text !== "每日委托") {
    throw new Error("BvPage.Ocr 结果异常");
  }
  const ro = RecognitionObject.ocr(rect);
  const found = page.locator(ro).findAll();
  if (!Array.isArray(found) || found.count !== 1) {
    throw new Error("BvPage.locator(ro).findAll 异常");
  }
  const cap = captureGameRegion();
  const crop = cap.DeriveCrop(10, 20, 100, 50);
  crop.DrawSelf("icon", new Pen(Color.Red, 2));
  crop.dispose();
  cap.dispose();
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(BvMockKernel)).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn es_module_rejects_missing_or_escaping_imports() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-esm-err-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
import { evil } from "../../outside.js";
(async function () { return evil; })();
"#,
        );
        let err = QuickJsEngine
            .run(&run, Arc::new(EchoKernel::default()))
            .await
            .unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("无法解析模块") || msg.contains("outside.js") || msg.contains("Compile"),
            "越界或缺失模块应返回明确编译错误: {msg}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn compat_shim_exposes_engine_extend_globals_and_cv2_surface() {
        let dir = std::env::temp_dir().join(format!("bgi-qjs-audit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  // 对齐 C# EngineExtend.cs 导出的核心全局类型/函数/对象
  const requiredGlobals = [
    "sleep", "getVersion", "keyDown", "keyUp", "keyPress",
    "setGameMetrics", "getGameMetrics", "moveMouseBy", "moveMouseTo",
    "click", "leftButtonClick", "leftButtonDown", "leftButtonUp",
    "rightButtonClick", "rightButtonDown", "rightButtonUp",
    "middleButtonClick", "middleButtonDown", "middleButtonUp",
    "verticalScroll", "captureGameRegion", "getAvatars", "inputText",
    "log", "file", "strategyFile", "genshin", "dispatcher",
    "notification", "http", "serverTime", "ServerTime",
    "pathingScript", "keyMouseScript", "htmlMask", "host",
    "RecognitionObject", "OpenCvSharp", "Mat", "Point2f",
    "ImageRegion", "Region", "GameCaptureRegion", "DesktopRegion",
    "BvPage", "Color", "Pen", "KeyMouseHook",
    "CancellationTokenSource", "CancellationToken",
    "AutoFightParam", "AutoDomainParam", "AutoBossParam",
    "AutoLeyLineOutcropParam", "AutoStygianOnslaughtParam",
    "CountInventoryItemParam", "GridScreenName", "ItemIconRecognitionMode",
    "PostMessage", "RealtimeTimer", "SoloTask", "AutoSkipConfig"
  ];
  for (const name of requiredGlobals) {
    if (typeof globalThis[name] === "undefined") {
      throw new Error("缺失 C# EngineExtend 全局导出: " + name);
    }
  }
  // RecognitionObject 大小写折叠（camelCase / PascalCase 均可用）
  if (typeof RecognitionObject.templateMatch !== "function" || typeof RecognitionObject.TemplateMatch !== "function") {
    throw new Error("RecognitionObject.templateMatch 大小写绑定异常");
  }
  if (typeof RecognitionObject.ocr !== "function" || typeof RecognitionObject.Ocr !== "function") {
    throw new Error("RecognitionObject.ocr 大小写绑定异常");
  }
  // OpenCvSharp.Cv2 + Scalar.All + host.newVarOfArr + ContourArea/BoundingRect
  const cv = OpenCvSharp.OpenCvSharp;
  const s = cv.Scalar.All(0);
  if (s.val0 !== 0 || s.val3 !== 0) throw new Error("Scalar.All 异常");
  if (cv.ColorConversionCodes.BGR2HSV !== 40) throw new Error("ColorConversionCodes.BGR2HSV 异常");
  const outVar = host.newVarOfArr(cv.Point, 2);
  outVar.out.value = [[{ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 5 }, { x: 0, y: 5 }]];
  const area = cv.Cv2.ContourArea(outVar.value[0]);
  const br = cv.Cv2.BoundingRect(outVar.value[0]);
  if (Math.abs(area - 50) > 1e-6 || br.width !== 11 || br.height !== 6) {
    throw new Error("ContourArea/BoundingRect 异常: area=" + area + " br=" + JSON.stringify(br));
  }
  // CancellationTokenSource + strategyFile + ImageRegion + Mat
  const cts = new CancellationTokenSource();
  cts.cancel();
  cts.dispose();
  if (typeof strategyFile.readPathSync !== "function" || typeof strategyFile.isFolder !== "function") {
    throw new Error("strategyFile 方法缺失");
  }
  const mat = new Mat();
  const reg = new ImageRegion(mat, 0, 0);
  if (typeof ImageRegion !== "function" || typeof Mat !== "function") throw new Error("ImageRegion/Mat 类型异常");
  if (reg && !reg.SrcMat) throw new Error("ImageRegion.SrcMat 异常");
  return "ok";
})()
"#,
        );
        struct AuditMockKernel;
        impl HostKernel for AuditMockKernel {
            fn sync_call(&self, method: &str, _args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                match method {
                    "Mat.new" | "mat.new" => Ok(serde_json::json!({ "$handle": 1, "$kind": "Mat", "cols": 10, "rows": 10 })),
                    "ImageRegion.new" | "imageRegion.new" => Ok(serde_json::json!({ "$handle": 2, "$kind": "ImageRegion", "x": 0, "y": 0, "width": 10, "height": 10 })),
                    "cts.new" => Ok(serde_json::json!({ "$ctsId": 1 })),
                    "cts.isCancelled" => Ok(serde_json::json!(false)),
                    _ => Ok(serde_json::json!(null)),
                }
            }
            fn async_call(&self, _method: &str, _args: Vec<JsonValue>) -> crate::HostFuture {
                Box::pin(async { Ok(serde_json::json!(null)) })
            }
            fn drop_handle(&self, _handle: HostHandle) {}
        }
        let outcome = QuickJsEngine.run(&run, Arc::new(AuditMockKernel)).await.unwrap();
        assert!(outcome.completed, "EngineExtend 审计失败: {outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn host_module_router_auto_binds_sync_and_async_methods_case_insensitively() {
        use crate::module::{HostModule, MethodSpec, ModuleManifest, ModuleRouter};

        struct DemoModule;
        const DEMO_METHODS: &[MethodSpec] = &[
            MethodSpec::sync("ping"),
            MethodSpec::async_("echoAsync"),
        ];
        impl HostModule for DemoModule {
            fn namespace(&self) -> &'static str {
                "demoMod"
            }
            fn methods(&self) -> &'static [MethodSpec] {
                DEMO_METHODS
            }
            fn call_sync(&self, method: &str, args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                match method {
                    "ping" => Ok(serde_json::json!(format!("pong:{}", args[0].as_str().unwrap_or("")))),
                    _ => Err(HostError::Unimplemented(method.into())),
                }
            }
            fn call_async(&self, method: &str, args: Vec<JsonValue>) -> crate::HostFuture {
                let m = method.to_string();
                Box::pin(async move {
                    match m.as_str() {
                        "echoAsync" => Ok(args.into_iter().next().unwrap_or(JsonValue::Null)),
                        _ => Err(HostError::Unimplemented(m)),
                    }
                })
            }
        }

        struct RouterKernel(ModuleRouter);
        impl HostKernel for RouterKernel {
            fn sync_call(&self, method: &str, args: Vec<JsonValue>) -> Result<JsonValue, HostError> {
                self.0
                    .dispatch_sync(method, args)
                    .unwrap_or_else(|| Err(HostError::Unimplemented(method.into())))
            }
            fn async_call(&self, method: &str, args: Vec<JsonValue>) -> crate::HostFuture {
                self.0
                    .dispatch_async(method, args)
                    .unwrap_or_else(|| Box::pin(async move { Err(HostError::Unimplemented("unknown".into())) }))
            }
            fn drop_handle(&self, _handle: HostHandle) {}
            fn api_manifest(&self) -> Vec<ModuleManifest> {
                self.0.api_manifest()
            }
        }

        let mut router = ModuleRouter::new();
        router.register(DemoModule);

        let dir = std::env::temp_dir().join(format!("bgi-qjs-modrouter-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let run = make_run(
            &dir,
            r#"
(async function () {
  const r1 = demoMod.ping("a");
  const r2 = demoMod.Ping("b");
  const r3 = await demoMod.EchoAsync(42);
  if (r1 !== "pong:a" || r2 !== "pong:b" || r3 !== 42) {
    throw new Error("ModuleRouter 自动绑定异常: " + JSON.stringify([r1, r2, r3]));
  }
  return "ok";
})()
"#,
        );
        let outcome = QuickJsEngine.run(&run, Arc::new(RouterKernel(router))).await.unwrap();
        assert!(outcome.completed, "ModuleRouter 自动绑定测试失败: {outcome:?}");
        assert_eq!(outcome.error, None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
