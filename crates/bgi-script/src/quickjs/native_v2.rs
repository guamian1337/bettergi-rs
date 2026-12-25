//! Native JS v2 运行时：`__bgi_native` 原生模块 + `"bgi"` 薄 ESM 模块。
//!
//! 关键约束：
//! - 不装载 `compat-shim.js`，不向 `globalThis` 注入 `genshin` / `file` / `log` 等 v1 全局；
//! - Rust 侧绝不构造 QuickJS 异常对象表示宿主错误，统一返回 `{"$hostError": kind, "message": ...}`
//!   纯数据 JSON 字符串，由 `"bgi"` 模块在 JS 侧解码并 `throw new BgiError(...)`；
//! - `Frame` 使用 JS 私有字段 `#id` 隐藏内部句柄 ID；
//! - `signal` 仅暴露 `aborted`、`reason`、`throwIfAborted()`；
//! - 严格拆卸顺序：`handle_scope.drain_native(kernel)` → `drop(ctx)` → `rt.idle().await` → `drop(rt)`。

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use rquickjs::{
    AsyncContext, AsyncRuntime, Ctx, Function, Module, Value,
    function::Async,
    loader::{ImportAttributes, Loader, Resolver},
    module::{Declarations, Declared, Exports, ModuleDef},
    promise::Promise,
};
use serde_json::Value as JsonValue;

use crate::engine::{ScriptOutcome, ScriptRun, encode_host_error};
use crate::error::{HostError, ScriptError};
use crate::kernel::{HandleScope, HostHandle, NativeHostKernel};
use crate::native_op::{LogLevel, NativeAsyncOp, NativeSyncOp};

use super::bridge::value_to_text;
use super::module_loader::ProjectModuleLoader;
use super::{QuickJsLimits, RunMessage, take_pending_exception};

const NATIVE_MODULE_NAME: &str = "__bgi_native";
const BGI_MODULE_NAME: &str = "bgi";

const BGI_MODULE_SOURCE: &str = r#"
import {
  invokeSync as _invokeSync,
  invokeAsync as _invokeAsync,
  releaseHandle as _releaseHandle,
  settingsJson as _settingsJson,
  isCancelled as _isCancelled,
} from "__bgi_native";

export class BgiError extends Error {
  constructor(kind, message) {
    super(message);
    this.name = "BgiError";
    this.kind = kind;
  }
}

function decodeResult(raw) {
  const data = JSON.parse(raw);
  if (data && typeof data === "object" && typeof data.$hostError === "string") {
    throw new BgiError(data.$hostError, data.message || data.$hostError);
  }
  return data;
}

function callSync(op, args) {
  const payload = args === undefined ? { op } : { op, args };
  return decodeResult(_invokeSync(JSON.stringify(payload)));
}

async function callAsync(op, args) {
  const payload = args === undefined ? { op } : { op, args };
  const raw = await _invokeAsync(JSON.stringify(payload));
  return decodeResult(raw);
}

class Frame {
  #id;
  #disposed = false;
  #width;
  #height;
  #originX;
  #originY;

  constructor(meta) {
    this.#id = meta.$handle !== undefined ? meta.$handle : meta.handleId;
    this.#width = meta.width ?? 0;
    this.#height = meta.height ?? 0;
    this.#originX = meta.originX ?? 0;
    this.#originY = meta.originY ?? 0;
  }

  #assertLive() {
    if (this.#disposed) {
      throw new BgiError("InvalidArgs", "Frame has already been disposed");
    }
  }

  get width() { return this.#width; }
  get height() { return this.#height; }
  get originX() { return this.#originX; }
  get originY() { return this.#originY; }
  get disposed() { return this.#disposed; }

  crop(roi) {
    this.#assertLive();
    const meta = callSync("cvFrameCrop", { frameId: this.#id, roi });
    return new Frame(meta);
  }

  ocr(roi) {
    this.#assertLive();
    const args = roi === undefined ? { frameId: this.#id } : { frameId: this.#id, roi };
    return callSync("cvFrameOcr", args);
  }

  findTemplate(templatePath, options) {
    this.#assertLive();
    const args = { frameId: this.#id, templatePath };
    if (options && options.roi !== undefined) args.roi = options.roi;
    if (options && options.threshold !== undefined) args.threshold = options.threshold;
    return callSync("cvFrameFindTemplate", args);
  }

  dispose() {
    if (!this.#disposed) {
      this.#disposed = true;
      _releaseHandle(this.#id);
    }
  }
}

export const settings = Object.freeze(JSON.parse(_settingsJson || "{}"));

export const log = Object.freeze({
  debug(message) { callSync("logWrite", { level: "debug", message: String(message) }); },
  info(message) { callSync("logWrite", { level: "info", message: String(message) }); },
  warn(message) { callSync("logWrite", { level: "warn", message: String(message) }); },
  error(message) { callSync("logWrite", { level: "error", message: String(message) }); },
});

export const signal = Object.freeze({
  get aborted() {
    return Boolean(_isCancelled());
  },
  get reason() {
    if (!_isCancelled()) return undefined;
    const state = callSync("signalCheck");
    if (state && typeof state === "object" && state.reason !== undefined) {
      return state.reason;
    }
    return "Cancelled";
  },
  throwIfAborted() {
    if (_isCancelled()) {
      throw new BgiError("Cancelled", "取消自动任务");
    }
  },
});

export function sleep(ms) {
  return callAsync("sleep", { ms });
}

export const game = Object.freeze({
  getVersion() { return callSync("gameGetVersion"); },
  getMetrics() { return callSync("gameGetMetrics"); },
  setMetrics(width, height, dpiScale) {
    const args = dpiScale === undefined ? { width, height } : { width, height, dpiScale };
    return callSync("gameSetMetrics", args);
  },
  getUid() { return callAsync("gameGetUid"); },
  getAvatars() { return callSync("gameGetAvatars"); },
  getCameraOrientation() { return callSync("gameGetCameraOrientation"); },
  getServerTime() { return callSync("gameGetServerTime"); },
  returnMainUi() { return callAsync("gameReturnMainUi"); },
  teleport(x, y, force) {
    const args = force === undefined ? { x, y } : { x, y, force };
    return callAsync("gameTeleport", args);
  },
  teleportToStatue() { return callAsync("gameTeleportToStatue"); },
  switchParty(name) { return callAsync("gameSwitchParty", { name }); },
  switchCharacter(index) { return callAsync("gameSwitchCharacter", { index }); },
  setBigMapZoomLevel(level) { return callAsync("gameSetBigMapZoomLevel", { level }); },
  clickMapPoint(x, y) { return callAsync("gameClickMapPoint", { x, y }); },
  relogin() { return callAsync("gameRelogin"); },
});

export const cv = Object.freeze({
  capture() {
    const meta = callSync("cvCapture");
    return new Frame(meta);
  },
  ocr(roi) {
    const args = roi === undefined ? {} : { roi };
    return callSync("cvOcr", args);
  },
  findText(text, options) {
    const args = { text };
    if (options && options.roi !== undefined) args.roi = options.roi;
    if (options && options.exact !== undefined) args.exact = options.exact;
    return callSync("cvFindText", args);
  },
  findTemplate(templatePath, options) {
    const args = { templatePath };
    if (options && options.roi !== undefined) args.roi = options.roi;
    if (options && options.threshold !== undefined) args.threshold = options.threshold;
    return callSync("cvFindTemplate", args);
  },
  waitText(text, options) {
    const args = { text };
    if (options) {
      if (options.roi !== undefined) args.roi = options.roi;
      if (options.exact !== undefined) args.exact = options.exact;
      if (options.timeoutMs !== undefined) args.timeoutMs = options.timeoutMs;
      if (options.intervalMs !== undefined) args.intervalMs = options.intervalMs;
      if (options.retryKey !== undefined) args.retryKey = options.retryKey;
      if (options.retryIntervalMs !== undefined) args.retryIntervalMs = options.retryIntervalMs;
    }
    return callAsync("cvWaitText", args);
  },
  waitTemplate(templatePath, options) {
    const args = { templatePath };
    if (options) {
      if (options.roi !== undefined) args.roi = options.roi;
      if (options.threshold !== undefined) args.threshold = options.threshold;
      if (options.timeoutMs !== undefined) args.timeoutMs = options.timeoutMs;
      if (options.intervalMs !== undefined) args.intervalMs = options.intervalMs;
      if (options.retryKey !== undefined) args.retryKey = options.retryKey;
      if (options.retryIntervalMs !== undefined) args.retryIntervalMs = options.retryIntervalMs;
    }
    return callAsync("cvWaitTemplate", args);
  },
});

export const input = Object.freeze({
  keyDown(key) { return callSync("inputKeyDown", { key }); },
  keyUp(key) { return callSync("inputKeyUp", { key }); },
  keyPress(key) { return callSync("inputKeyPress", { key }); },
  inputText(text) { return callSync("inputText", { text }); },
  moveMouseTo(x, y) { return callSync("inputMoveMouseTo", { x, y }); },
  moveMouseBy(dx, dy) { return callSync("inputMoveMouseBy", { dx, dy }); },
  click(button, x, y) {
    const args = {};
    if (button !== undefined) args.button = button;
    if (x !== undefined) args.x = x;
    if (y !== undefined) args.y = y;
    return callSync("inputClick", args);
  },
  mouseDown(button) {
    const args = button === undefined ? {} : { button };
    return callSync("inputMouseDown", args);
  },
  mouseUp(button) {
    const args = button === undefined ? {} : { button };
    return callSync("inputMouseUp", args);
  },
  scroll(delta) { return callSync("inputScroll", { delta }); },
  releaseAllKeys() { return callSync("inputReleaseAllKeys"); },
});

export const pathing = Object.freeze({
  runFile(path) { return callAsync("pathingRunFile", { path }); },
  runData(data) { return callAsync("pathingRunData", { data }); },
});

export const fs = Object.freeze({
  readText(path) { return callSync("fsReadText", { path }); },
  writeText(path, content) { return callSync("fsWriteText", { path, content }); },
  readJson(path) { return callSync("fsReadJson", { path }); },
  writeJson(path, data) { return callSync("fsWriteJson", { path, data }); },
  exists(path) { return callSync("fsExists", { path }); },
  listDir(path, recursive) {
    const args = recursive === undefined ? { path } : { path, recursive };
    return callSync("fsListDir", args);
  },
  remove(path, recursive) {
    const args = recursive === undefined ? { path } : { path, recursive };
    return callSync("fsRemove", args);
  },
  mkdir(path) { return callSync("fsMkdir", { path }); },
});

export const tasks = Object.freeze({
  run(name, options) {
    const args = options === undefined ? { name } : { name, options };
    return callAsync("tasksRun", args);
  },
  setTrigger(name, enabled) {
    return callSync("tasksSetTrigger", { name, enabled });
  },
  clearTriggers() {
    return callSync("tasksClearTriggers");
  },
});
"#;

struct NativeBridgeState {
    kernel: Arc<dyn NativeHostKernel>,
    handle_scope: Arc<Mutex<HandleScope>>,
    log_counter: Arc<AtomicUsize>,
    settings_json: String,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

// SAFETY: NativeBridgeState 仅包含 'static Rust 状态（Arc / String），不持有任何 JS 引用。
unsafe impl<'js> rquickjs::JsLifetime<'js> for NativeBridgeState {
    type Changed<'to> = NativeBridgeState;
}

struct BgiNativeModule;

impl ModuleDef for BgiNativeModule {
    fn declare<'js>(decl: &Declarations<'js>) -> rquickjs::Result<()> {
        decl.declare("invokeSync")?;
        decl.declare("invokeAsync")?;
        decl.declare("releaseHandle")?;
        decl.declare("settingsJson")?;
        decl.declare("isCancelled")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> rquickjs::Result<()> {
        let state = ctx
            .userdata::<NativeBridgeState>()
            .ok_or_else(|| {
                rquickjs::Error::new_loading_message(
                    NATIVE_MODULE_NAME,
                    "missing NativeBridgeState userdata",
                )
            })?;
        let kernel = state.kernel.clone();
        let handle_scope = state.handle_scope.clone();
        let log_counter = state.log_counter.clone();
        let settings_json = state.settings_json.clone();
        let cancel = state.cancel.clone();
        drop(state);

        // invokeSync(opJson) -> resultJson
        {
            let k = kernel.clone();
            let scope = handle_scope.clone();
            let logs = log_counter.clone();
            let cancel = cancel.clone();
            let f = Function::new(ctx.clone(), move |op_json: String| {
                let value = match serde_json::from_str::<NativeSyncOp>(&op_json) {
                    Ok(op) => {
                        if matches!(
                            op,
                            NativeSyncOp::LogWrite(crate::native_op::LogWriteArgs {
                                level: LogLevel::Debug
                                    | LogLevel::Info
                                    | LogLevel::Warn
                                    | LogLevel::Error,
                                ..
                            })
                        ) {
                            logs.fetch_add(1, Ordering::Relaxed);
                        }
                        if cancel.load(Ordering::Acquire) || k.is_cancelled() {
                            encode_host_error(&HostError::Cancelled)
                        } else {
                            match k.sync_op(op) {
                                Ok(v) => {
                                    register_native_handles(&scope, &v);
                                    v
                                }
                                Err(err) => encode_host_error(&err),
                            }
                        }
                    }
                    Err(e) => encode_host_error(&HostError::InvalidArgs(
                        "native.sync".into(),
                        e.to_string(),
                    )),
                };
                Ok::<String, rquickjs::Error>(serialize_json_or_error(&value))
            })?;
            exports.export("invokeSync", f)?;
        }

        // invokeAsync(opJson) -> Promise<resultJson>
        {
            let k = kernel.clone();
            let scope = handle_scope.clone();
            let cancel = cancel.clone();
            let f = Function::new(
                ctx.clone(),
                Async(move |op_json: String| {
                    let k = k.clone();
                    let scope = scope.clone();
                    let cancel = cancel.clone();
                    async move {
                        let value = match serde_json::from_str::<NativeAsyncOp>(&op_json) {
                            Ok(op) => {
                                if cancel.load(Ordering::Acquire) || k.is_cancelled() {
                                    encode_host_error(&HostError::Cancelled)
                                } else {
                                    match k.async_op(op).await {
                                        Ok(v) => {
                                            register_native_handles(&scope, &v);
                                            v
                                        }
                                        Err(err) => encode_host_error(&err),
                                    }
                                }
                            }
                            Err(e) => encode_host_error(&HostError::InvalidArgs(
                                "native.async".into(),
                                e.to_string(),
                            )),
                        };
                        Ok::<String, rquickjs::Error>(serialize_json_or_error(&value))
                    }
                }),
            )?;
            exports.export("invokeAsync", f)?;
        }

        // releaseHandle(handleId) -> void
        {
            let k = kernel.clone();
            let scope = handle_scope.clone();
            let f = Function::new(ctx.clone(), move |handle_id: u64| {
                let mut guard = scope.lock().unwrap();
                for kind in ["Mat", "ImageRegion", "RecognitionObject"] {
                    let handle = HostHandle { id: handle_id, kind };
                    if guard.release(handle) {
                        drop(guard);
                        k.drop_handle(handle);
                        return;
                    }
                }
            })?;
            exports.export("releaseHandle", f)?;
        }

        // settingsJson: string
        exports.export("settingsJson", settings_json)?;

        // isCancelled() -> boolean
        {
            let k = kernel;
            let f = Function::new(ctx.clone(), move || {
                cancel.load(Ordering::Acquire) || k.is_cancelled()
            })?;
            exports.export("isCancelled", f)?;
        }

        Ok(())
    }
}

fn serialize_json_or_error(value: &JsonValue) -> String {
    serde_json::to_string(value).unwrap_or_else(|e| {
        encode_host_error(&HostError::Runtime("native.json".into(), e.to_string())).to_string()
    })
}

fn register_native_handles(scope: &Arc<Mutex<HandleScope>>, value: &JsonValue) {
    if let Some(handle) = HostHandle::from_value(value) {
        scope.lock().unwrap().register(handle);
        return;
    }
    if let Some(id) = value.get("handleId").and_then(JsonValue::as_u64) {
        scope.lock().unwrap().register(HostHandle {
            id,
            kind: "ImageRegion",
        });
    }
}

struct V2ModuleResolver {
    project_dir: PathBuf,
}

impl Resolver for V2ModuleResolver {
    fn resolve<'js>(
        &mut self,
        _ctx: &Ctx<'js>,
        base: &str,
        name: &str,
        _attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<String> {
        if name == BGI_MODULE_NAME {
            return Ok(BGI_MODULE_NAME.to_string());
        }
        if name == NATIVE_MODULE_NAME && base == BGI_MODULE_NAME {
            return Ok(NATIVE_MODULE_NAME.to_string());
        }
        // Reject any other bare specifier (not starting with "./", "../", or "/")
        let is_relative = name.starts_with("./") || name.starts_with("../");
        if !is_relative {
            return Err(rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("Native JS v2 不允许裸模块导入: '{name}'"),
            ));
        }
        let base_dir = std::path::Path::new(base)
            .parent()
            .unwrap_or(std::path::Path::new(""));
        let candidate = base_dir.join(name);
        let normalized = normalize_path(&candidate).ok_or_else(|| {
            rquickjs::Error::new_resolving_message(
                base,
                name,
                format!("模块路径越界: '{name}' (来自 '{base}')"),
            )
        })?;
        let full = self.project_dir.join(&normalized);
        if full.is_file() {
            return Ok(normalized.to_string_lossy().replace('\\', "/"));
        }
        if full.extension().is_none() {
            let mut with_js = normalized.clone();
            with_js.set_extension("js");
            if self.project_dir.join(&with_js).is_file() {
                return Ok(with_js.to_string_lossy().replace('\\', "/"));
            }
            let index_js = normalized.join("index.js");
            if self.project_dir.join(&index_js).is_file() {
                return Ok(index_js.to_string_lossy().replace('\\', "/"));
            }
        }
        Err(rquickjs::Error::new_resolving_message(
            base,
            name,
            format!("无法解析模块导入路径: '{name}' (来自 '{base}')"),
        ))
    }
}

fn normalize_path(path: &std::path::Path) -> Option<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for seg in path.to_string_lossy().replace('\\', "/").split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other.to_string()),
        }
    }
    if parts.is_empty() {
        return None;
    }
    let mut out = PathBuf::new();
    for part in parts {
        out.push(part);
    }
    Some(out)
}

struct V2ModuleLoader {
    inner: ProjectModuleLoader,
}

impl Loader for V2ModuleLoader {
    fn load<'js>(
        &mut self,
        ctx: &Ctx<'js>,
        name: &str,
        attributes: Option<ImportAttributes<'js>>,
    ) -> rquickjs::Result<Module<'js, Declared>> {
        if name == NATIVE_MODULE_NAME {
            return Module::declare_def::<BgiNativeModule, _>(ctx.clone(), NATIVE_MODULE_NAME);
        }
        if name == BGI_MODULE_NAME {
            return Module::declare(ctx.clone(), BGI_MODULE_NAME, BGI_MODULE_SOURCE);
        }
        self.inner.load(ctx, name, attributes)
    }
}

async fn teardown(
    ctx: AsyncContext,
    rt: AsyncRuntime,
    handle_scope: &Arc<Mutex<HandleScope>>,
    kernel: &Arc<dyn NativeHostKernel>,
) -> usize {
    let leaked = handle_scope.lock().unwrap().drain_native(kernel.as_ref());
    drop(ctx);
    rt.idle().await;
    drop(rt);
    leaked
}

pub(crate) async fn run_quickjs_v2(
    run: &ScriptRun,
    kernel: Arc<dyn NativeHostKernel>,
) -> Result<ScriptOutcome, ScriptError> {
    let limits = QuickJsLimits::default();
    let rt =
        AsyncRuntime::new().map_err(|e| ScriptError::Runtime(format!("创建运行时失败: {e}")))?;
    rt.set_memory_limit(limits.memory_limit).await;
    rt.set_max_stack_size(limits.stack_size).await;

    let project_root = match std::fs::canonicalize(&run.project_dir) {
        Ok(p) => p,
        Err(err) => {
            tracing::debug!(
                target: "bgi::script",
                path = %run.project_dir.display(),
                error = %err,
                "脚本目录 canonicalize 失败，使用原始路径"
            );
            run.project_dir.clone()
        }
    };
    rt.set_loader(
        V2ModuleResolver {
            project_dir: project_root.clone(),
        },
        V2ModuleLoader {
            inner: ProjectModuleLoader::new(project_root.clone()),
        },
    )
    .await;

    let ctx = AsyncContext::full(&rt)
        .await
        .map_err(|e| ScriptError::Runtime(format!("创建上下文失败: {e}")))?;

    let (result_tx, mut result_rx) = tokio::sync::mpsc::unbounded_channel::<RunMessage>();
    let log_counter = Arc::new(AtomicUsize::new(0));
    let handle_scope = Arc::new(Mutex::new(HandleScope::new()));
    let settings_json = match serde_json::to_string(&run.settings) {
        Ok(s) => s,
        Err(err) => {
            tracing::warn!(
                target: "bgi::script",
                main = %run.main,
                error = %err,
                "脚本 settings 序列化失败，回退为空对象"
            );
            "{}".into()
        }
    };

    let main_rel = match crate::safe_relative(&run.main) {
        Some(rel) => rel,
        None => {
            let _ = teardown(ctx, rt, &handle_scope, &kernel).await;
            return Err(ScriptError::ReadScript {
                source: std::io::Error::new(std::io::ErrorKind::InvalidInput, "main 路径非法"),
                path: run.main.clone(),
            });
        }
    };
    let main_rel_posix = main_rel.to_string_lossy().replace('\\', "/");
    let main_path = project_root.join(&main_rel);
    let raw_source = match std::fs::read_to_string(&main_path) {
        Ok(src) => src,
        Err(e) => {
            let _ = teardown(ctx, rt, &handle_scope, &kernel).await;
            return Err(ScriptError::ReadScript {
                source: e,
                path: main_path.display().to_string(),
            });
        }
    };
    let source = raw_source.strip_prefix('\u{feff}').unwrap_or(&raw_source).to_string();

    let eval_setup = ctx
        .with(|ctx| -> Result<(), rquickjs::Error> {
            let _ = ctx.store_userdata(NativeBridgeState {
                kernel: kernel.clone(),
                handle_scope: handle_scope.clone(),
                log_counter: log_counter.clone(),
                settings_json: settings_json.clone(),
                cancel: run.cancel.clone(),
            });
            let promise: Promise = Module::evaluate(ctx.clone(), main_rel_posix.as_str(), source)?;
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
        let detail = match ctx
            .with(|ctx| Ok::<Option<String>, rquickjs::Error>(take_pending_exception(&ctx)))
            .await
        {
            Ok(d) => d,
            Err(err) => {
                tracing::debug!(
                    target: "bgi::script",
                    main = %run.main,
                    error = %err,
                    "读取 QuickJS 待处理异常失败"
                );
                None
            }
        };
        let leaked = teardown(ctx, rt, &handle_scope, &kernel).await;
        if leaked > 0 {
            tracing::warn!(
                target: "bgi::script",
                main = %run.main,
                leaked_handles = leaked,
                "脚本编译失败清理时检测到未释放句柄"
            );
        }
        return Err(ScriptError::Compile(match detail {
            Some(m) => format!("脚本编译失败: {error}: {m}"),
            None => format!("脚本编译失败: {error}"),
        }));
    }

    let mut outcome_text: Option<String> = None;
    {
        let drive = rt.drive();
        tokio::pin!(drive);
        let mut cancel_tick = tokio::time::interval(std::time::Duration::from_millis(50));
        cancel_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        while outcome_text.is_none() {
            if run.is_cancelled() || kernel.is_cancelled() {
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

    let leaked = teardown(ctx, rt, &handle_scope, &kernel).await;

    let text = outcome_text.unwrap_or_default();
    if let Some(message) = text.strip_prefix("ERR:") {
        if message.contains("Cancelled") || run.is_cancelled() || kernel.is_cancelled() {
            return Err(ScriptError::Cancelled);
        }
        return Ok(ScriptOutcome {
            completed: false,
            error: Some(message.trim_start_matches("Error: ").to_string()),
            log_calls: log_counter.load(Ordering::Relaxed),
            leaked_handles: leaked,
        });
    }

    Ok(ScriptOutcome {
        completed: true,
        error: None,
        log_calls: log_counter.load(Ordering::Relaxed),
        leaked_handles: leaked,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native_op::{LogWriteArgs, NativeAsyncOp, NativeSyncOp};
    use std::collections::BTreeMap;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[derive(Debug, Default)]
    struct MockV2Kernel {
        calls: Mutex<Vec<String>>,
        dropped: Mutex<Vec<HostHandle>>,
        cancelled: AtomicBool,
        next_handle: std::sync::atomic::AtomicU64,
        fail_fs_read: AtomicBool,
    }

    impl NativeHostKernel for MockV2Kernel {
        fn sync_op(&self, op: NativeSyncOp) -> Result<JsonValue, HostError> {
            match op {
                NativeSyncOp::LogWrite(LogWriteArgs { level, message }) => {
                    self.calls
                        .lock()
                        .unwrap()
                        .push(format!("sync logWrite({level:?}):{message}"));
                    Ok(JsonValue::Null)
                }
                NativeSyncOp::SignalCheck => Ok(serde_json::json!({
                    "aborted": self.is_cancelled(),
                    "reason": if self.is_cancelled() { serde_json::json!("user") } else { JsonValue::Null }
                })),
                NativeSyncOp::CvCapture => {
                    let id = self.next_handle.fetch_add(1, Ordering::Relaxed) + 1;
                    self.calls.lock().unwrap().push(format!("sync cvCapture#{id}"));
                    Ok(serde_json::json!({
                        "$handle": id,
                        "$kind": "Mat",
                        "width": 1920,
                        "height": 1080,
                        "originX": 0,
                        "originY": 0
                    }))
                }
                NativeSyncOp::CvFrameCrop(args) => {
                    let id = self.next_handle.fetch_add(1, Ordering::Relaxed) + 1;
                    self.calls
                        .lock()
                        .unwrap()
                        .push(format!("sync cvFrameCrop({}->{id})", args.frame_id));
                    Ok(serde_json::json!({
                        "$handle": id,
                        "$kind": "Mat",
                        "width": args.roi.width,
                        "height": args.roi.height,
                        "originX": args.roi.x,
                        "originY": args.roi.y
                    }))
                }
                NativeSyncOp::FsReadText(args) => {
                    if self.fail_fs_read.load(Ordering::Acquire) {
                        return Err(HostError::Io(format!("denied: {}", args.path)));
                    }
                    Ok(JsonValue::String("hello".into()))
                }
                NativeSyncOp::TasksSetTrigger(args) => {
                    self.calls
                        .lock()
                        .unwrap()
                        .push(format!("sync tasksSetTrigger({},{})", args.name, args.enabled));
                    Ok(JsonValue::Null)
                }
                NativeSyncOp::TasksClearTriggers => {
                    self.calls.lock().unwrap().push("sync tasksClearTriggers".into());
                    Ok(JsonValue::Null)
                }
                other => {
                    self.calls.lock().unwrap().push(format!("sync {other:?}"));
                    Ok(JsonValue::Null)
                }
            }
        }

        fn async_op(&self, op: NativeAsyncOp) -> crate::kernel::HostFuture {
            let label = match &op {
                NativeAsyncOp::Sleep(args) => format!("async sleep({})", args.ms),
                NativeAsyncOp::TasksRun(args) => format!("async tasksRun({})", args.name),
                other => format!("async {other:?}"),
            };
            self.calls.lock().unwrap().push(label);
            Box::pin(async move {
                match op {
                    NativeAsyncOp::Sleep(args) => {
                        tokio::time::sleep(Duration::from_millis(args.ms.min(50))).await;
                        Ok(JsonValue::Null)
                    }
                    NativeAsyncOp::TasksRun(args) => {
                        Ok(serde_json::json!({ "ok": true, "task": args.name }))
                    }
                    _ => Ok(JsonValue::Null),
                }
            })
        }

        fn drop_handle(&self, handle: HostHandle) {
            self.dropped.lock().unwrap().push(handle);
        }

        fn is_cancelled(&self) -> bool {
            self.cancelled.load(Ordering::Acquire)
        }
    }

    fn make_v2_run(name: &str, source: &str) -> (PathBuf, ScriptRun) {
        let dir = std::env::temp_dir().join(format!("bgi-v2-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("main.js"), source).unwrap();
        let run = ScriptRun {
            project_dir: dir.clone(),
            main: "main.js".into(),
            settings: BTreeMap::from([("mode".into(), serde_json::json!("fast"))]),
            cancel: Arc::new(AtomicBool::new(false)),
            allowed_methods: Vec::new(),
        };
        (dir, run)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn v2_isolates_globals_and_exposes_slim_signal_and_tasks() {
        let (dir, run) = make_v2_run(
            "isolation",
            r#"
import { log, settings, sleep, signal, tasks } from "bgi";

for (const name of ["genshin", "file", "log", "sleep", "__host", "dispatcher"]) {
  if (typeof globalThis[name] !== "undefined") {
    throw new Error("v1 global leaked: " + name);
  }
}
if (settings.mode !== "fast") throw new Error("settings mismatch");
if (typeof signal.aborted !== "boolean") throw new Error("signal.aborted missing");
if (typeof signal.throwIfAborted !== "function") throw new Error("signal.throwIfAborted missing");
if ("addEventListener" in signal || "removeEventListener" in signal) {
  throw new Error("signal must not expose addEventListener/removeEventListener");
}
signal.throwIfAborted();

log.info("v2-ok");
await sleep(5);
tasks.setTrigger("autoPick", true);
const taskRes = await tasks.run("autoDomain", { times: 1 });
if (!taskRes.ok || taskRes.task !== "autoDomain") throw new Error("tasks.run mismatch");
tasks.clearTriggers();
"#,
        );
        let kernel = Arc::new(MockV2Kernel::default());
        let outcome = crate::QuickJsEngine.run_v2(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.log_calls, 1);
        assert_eq!(outcome.leaked_handles, 0);
        let calls = kernel.calls.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.contains("tasksSetTrigger(autoPick,true)")));
        assert!(calls.iter().any(|c| c.contains("tasksRun(autoDomain)")));
        assert!(calls.iter().any(|c| c.contains("tasksClearTriggers")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn v2_decodes_host_error_as_bgi_error() {
        let (dir, run) = make_v2_run(
            "host-error",
            r#"
import { fs, BgiError } from "bgi";

let caught = null;
try {
  fs.readText("secret.txt");
} catch (e) {
  caught = e;
}
if (!caught) throw new Error("expected BgiError");
if (!(caught instanceof BgiError) || caught.name !== "BgiError") {
  throw new Error("wrong error class: " + caught);
}
if (caught.kind !== "Io" || !caught.message.includes("secret.txt")) {
  throw new Error("wrong error payload: " + caught.kind + ":" + caught.message);
}
"#,
        );
        let kernel = Arc::new(MockV2Kernel::default());
        kernel.fail_fs_read.store(true, Ordering::Release);
        let outcome = crate::QuickJsEngine.run_v2(&run, kernel).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn v2_frame_hides_id_and_releases_explicit_and_leaked_handles() {
        let (dir, run) = make_v2_run(
            "frame-handles",
            r#"
import { cv } from "bgi";

const frame = cv.capture();
if ("id" in frame || frame.id !== undefined) {
  throw new Error("Frame.id must be hidden");
}
if (frame.width !== 1920 || frame.height !== 1080) {
  throw new Error("Frame dimensions mismatch");
}
const crop = frame.crop({ x: 10, y: 20, width: 100, height: 50 });
if ("id" in crop || crop.originX !== 10 || crop.width !== 100) {
  throw new Error("cropped Frame invalid");
}
try {
  crop.dispose();
  crop.dispose();
} finally {
  if (!crop.disposed) throw new Error("crop should be disposed");
}
// Intentionally leave `frame` undisposed to verify automatic scope-end drain.
"#,
        );
        let kernel = Arc::new(MockV2Kernel::default());
        let outcome = crate::QuickJsEngine.run_v2(&run, kernel.clone()).await.unwrap();
        assert!(outcome.completed, "{outcome:?}");
        assert_eq!(outcome.leaked_handles, 1, "only frame should be drained at scope end");
        let dropped = kernel.dropped.lock().unwrap().clone();
        assert_eq!(dropped.len(), 2, "both crop and frame must be dropped: {dropped:?}");
        assert_eq!(dropped[0], HostHandle { id: 2, kind: "Mat" });
        assert_eq!(dropped[1], HostHandle { id: 1, kind: "Mat" });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn v2_rejects_unknown_bare_specifiers() {
        let (dir, run) = make_v2_run(
            "bare-specifier",
            r#"import foo from "lodash"; foo();"#,
        );
        let kernel = Arc::new(MockV2Kernel::default());
        let err = crate::QuickJsEngine.run_v2(&run, kernel).await.unwrap_err();
        assert!(
            matches!(err, ScriptError::Compile(ref msg) if msg.contains("lodash")),
            "expected Compile error for bare specifier, got: {err:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn v2_cancellation_stops_waiting() {
        let (dir, run) = make_v2_run(
            "cancel",
            r#"
import { sleep } from "bgi";
await sleep(5000);
"#,
        );
        let cancel = run.cancel.clone();
        let kernel = Arc::new(MockV2Kernel::default());
        let handle = tokio::spawn(async move { crate::QuickJsEngine.run_v2(&run, kernel).await });
        tokio::task::yield_now().await;
        cancel.store(true, Ordering::Release);
        let result = tokio::time::timeout(Duration::from_secs(3), handle).await;
        assert!(
            matches!(result, Ok(Ok(Err(ScriptError::Cancelled)))),
            "expected Cancelled, got: {result:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
