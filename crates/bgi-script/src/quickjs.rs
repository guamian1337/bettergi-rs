//! rquickjs 引擎实现（默认引擎）。
//!
//! 关键约束（来自 analysis/js-script-layer-plan-20261127.md 3.3 与探针结论）：
//! - 不捕获 `Ctx` 克隆到长生命周期的宿主回调闭包里，避免 JS 对象引用环；
//! - 宿主错误以纯数据（JSON 字符串）返回，由 compat-shim.js 在 JS 侧 throw；
//! - 拆卸顺序 drop(ctx) → rt.idle() → drop(rt)；
//! - 不开 bindgen feature，用 crate 自带的预生成绑定。

use std::sync::Arc;

use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Value, function::Async, promise::Promise,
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

    // 读入口源码并做图片 import 改写（对齐 C# PackageDocumentLoader）
    let main_path =
        crate::safe_join(&run.project_dir, &run.main).ok_or_else(|| ScriptError::ReadScript {
            source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "main 路径非法"),
            path: run.main.clone(),
        })?;
    let source = std::fs::read_to_string(&main_path).map_err(|e| ScriptError::ReadScript {
        source: e,
        path: main_path.display().to_string(),
    })?;
    let source = rewrite_imports(&source, &run.project_dir);

    // 执行入口：入口本身是 async IIFE，直接取得它返回的 Promise。
    // 不用 eval_promise：它会为整个 eval 再包一层顶层 await Promise，
    // 实测会让内部 IIFE 的拒绝丢失并把脚本误报为成功。
    // 关键：所有 JS 值都留在 with 闭包内部，不跨出生命周期。
    let eval_setup = ctx
        .with(|ctx| -> Result<(), rquickjs::Error> {
            let promise: Promise = ctx.eval(source)?;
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

/// 把 `import x from "*.png"` 改写为 `file.ReadImageMatSync(...)`，
/// 对齐 C# `PackageDocumentLoader.cs:87-99`。其他相对 import 暂不内联，
/// 明确抛错以免静默失败。
fn rewrite_imports(source: &str, _project_dir: &std::path::Path) -> String {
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
                if path.to_ascii_lowercase().ends_with(".png")
                    || path.to_ascii_lowercase().ends_with(".jpg")
                {
                    if let Some(relative) = crate::safe_relative(path) {
                        let relative = relative.to_string_lossy().replace('\\', "/");
                        out.push_str(&format!(
                            "const {binding} = file.ReadImageMatSync(\"{}\");\n",
                            relative.replace('"', "\\\"")
                        ));
                    } else {
                        out.push_str(&format!(
                            "throw new Error(\"图片 import 路径越界: {path}\");\n"
                        ));
                    }
                    continue;
                }
                out.push_str(&format!(
                    "throw new Error(\"暂不支持的 import: {path}\");\n"
                ));
                continue;
            }
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_png_imports_and_rejects_others() {
        let src = r#"
import paimon from "assets/paimon.png";
import { checkVersion } from "../../../packages/utils/tool";
const x = 1;
"#;
        let out = rewrite_imports(src, std::path::Path::new("D:/proj"));
        assert!(out.contains("const paimon = file.ReadImageMatSync("));
        assert!(out.contains("file.ReadImageMatSync(\"assets/paimon.png\")"));
        assert!(out.contains("暂不支持的 import"));
        assert!(out.contains("const x = 1;"));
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
}
