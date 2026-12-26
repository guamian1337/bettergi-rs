//! rquickjs 引擎实现（默认引擎）。
//!
//! 关键约束（来自 analysis/js-script-layer-plan-20261127.md 3.3 与探针结论）：
//! - 不捕获 `Ctx` 克隆到长生命周期的宿主回调闭包里，避免 JS 对象引用环；
//! - 宿主错误以纯数据（JSON 字符串）返回，由 compat-shim.js 在 JS 侧 throw；
//! - 拆卸顺序 drop(ctx) → rt.idle() → drop(rt)；
//! - 不开 bindgen feature，用 crate 自带的预生成绑定。

mod bridge;
mod module_loader;
mod native_v2;
#[cfg(test)]
mod tests;

use bridge::{install_host_bridge, value_to_text};
use module_loader::{
    ProjectModuleLoader, ProjectModuleResolver, contains_esm_syntax, ensure_entry_iife_awaited,
    rewrite_resource_imports,
};

use std::sync::Arc;

use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Module, Value, context::EvalOptions,
    promise::Promise,
};

use crate::engine::{Engine, ScriptOutcome, ScriptRun};
use crate::error::ScriptError;
use crate::kernel::{HandleScope, HostKernel};

const SHIM: &str = include_str!("../../assets/compat-shim.js");

/// QuickJS 引擎实例。每次 `run` 建立独立的 runtime / context。
#[derive(Debug, Default)]
pub struct QuickJsEngine;

impl QuickJsEngine {
    /// 执行 Native JS v2 脚本（不装载 `compat-shim.js`，只暴露 `"bgi"` ESM 模块）。
    pub async fn run_v2(
        &self,
        run: &ScriptRun,
        kernel: Arc<dyn crate::kernel::NativeHostKernel>,
    ) -> Result<ScriptOutcome, ScriptError> {
        native_v2::run_quickjs_v2(run, kernel).await
    }
}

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
                // rquickjs 默认 strict: true，会导致直接 eval() 里的 function/var 声明
                // 被限制在独立词法作用域内，破坏 BetterGI 经典脚本用 eval 加载 lib/*.js 的约定。
                // 对齐 C# ClearScript 经典脚本非严格默认；显式写了 "use strict" 的脚本仍会自行启用。
                let mut options = EvalOptions::default();
                options.strict = false;
                ctx.eval_with_options(source, options)?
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
            Some(m) => format!("{error}: {m}"),
            None => format!("{error}"),
        }));
    }

    // 驱动引擎直到 Promise 兑现或取消。
    // 使用 rt.drive() 而非 rt.idle()：后者在 SchedularPoll::Empty 时会立即返回 Ready(())，
    // 若 JS 存在未挂入调度器任务的悬空 Promise（如 `new Promise(() => {})`）会引发 100% CPU 忙等；
    // drive() 在空闲时会挂起等待 waker，同时避免每次 50ms 取消轮询都取消重建 future 并重锁运行时。
    let mut outcome_text: Option<String> = None;
    {
        let drive = rt.drive();
        tokio::pin!(drive);
        let mut cancel_tick = tokio::time::interval(std::time::Duration::from_millis(50));
        cancel_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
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
                _ = &mut drive => {}
                _ = cancel_tick.tick() => {}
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
