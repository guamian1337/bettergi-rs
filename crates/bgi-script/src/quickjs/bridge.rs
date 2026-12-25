use std::sync::Arc;

use rquickjs::{Ctx, Function, Value, function::Async};
use serde_json::Value as JsonValue;

use crate::error::HostError;
use crate::kernel::{HandleScope, HostHandle, HostKernel, canonical_method};
use super::RunMessage;

/// 注入 `__host.{sync,async,release}` 三个原语。
///
/// 所有回调都只捕获 kernel Arc / channel，**不捕获 Ctx**。
/// 参数用 JSON 字符串传递，避免把 rquickjs 的值类型与生命周期泄漏到回调外。
pub(super) fn install_host_bridge(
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
            let args: Vec<JsonValue> = match serde_json::from_str(&args_json) {
                Ok(v) => v,
                Err(err) => {
                    tracing::warn!(
                        target: "bgi::script",
                        method = %method,
                        error = %err,
                        "QuickJS bridge sync 参数 JSON 解析失败，回退为空参数"
                    );
                    Vec::new()
                }
            };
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
                Err(err) => {
                    tracing::warn!(
                        target: "bgi::script",
                        method = %name,
                        error = %err,
                        "QuickJS bridge sync 返回值 JSON 序列化失败"
                    );
                    return Err(rquickjs::Error::new_from_js_message(
                        "序列化失败",
                        "JSON 编码失败",
                        &err.to_string(),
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
                    let args: Vec<JsonValue> = match serde_json::from_str(&args_json) {
                        Ok(v) => v,
                        Err(err) => {
                            tracing::warn!(
                                target: "bgi::script",
                                method = %method,
                                error = %err,
                                "QuickJS bridge async 参数 JSON 解析失败，回退为空参数"
                            );
                            Vec::new()
                        }
                    };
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
                        Err(err) => {
                            tracing::warn!(
                                target: "bgi::script",
                                method = %name,
                                error = %err,
                                "QuickJS bridge async 返回值 JSON 序列化失败"
                            );
                            return Err(rquickjs::Error::new_from_js_message(
                                "序列化失败",
                                "JSON 编码失败",
                                &err.to_string(),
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

pub(super) fn value_to_text(v: &Value<'_>) -> String {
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

