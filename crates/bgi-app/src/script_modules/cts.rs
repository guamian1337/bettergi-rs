//! `cts` 宿主模块：为 JS `CancellationTokenSource` 提供真实的宿主级取消标志。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bgi_script::{HostError, HostModule, HostValue, MethodSpec};
use serde_json::{Value, json};

pub(crate) struct CtsModule {
    next_id: Arc<AtomicU64>,
    tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
}

impl CtsModule {
    pub(crate) fn new(
        next_id: Arc<AtomicU64>,
        tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    ) -> Self {
        Self { next_id, tokens }
    }
}

const METHODS: &[MethodSpec] = &[
    MethodSpec::sync("new"),
    MethodSpec::sync("cancel"),
    MethodSpec::sync("isCancelled"),
    MethodSpec::sync("dispose"),
];

impl HostModule for CtsModule {
    fn namespace(&self) -> &'static str {
        "cts"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, args: Vec<HostValue>) -> Result<HostValue, HostError> {
        match method {
            "new" => {
                let id = self.next_id.fetch_add(1, Ordering::Relaxed);
                self.tokens
                    .lock()
                    .unwrap()
                    .insert(id, Arc::new(AtomicBool::new(false)));
                Ok(json!({ "$ctsId": id }))
            }
            "cancel" => {
                let id = arg_u64(&args, 0, "cts.cancel")?;
                if let Some(flag) = self.tokens.lock().unwrap().get(&id) {
                    flag.store(true, Ordering::Release);
                }
                Ok(Value::Null)
            }
            "isCancelled" => {
                let id = arg_u64(&args, 0, "cts.isCancelled")?;
                let cancelled = self
                    .tokens
                    .lock()
                    .unwrap()
                    .get(&id)
                    .is_some_and(|flag| flag.load(Ordering::Acquire));
                Ok(Value::Bool(cancelled))
            }
            "dispose" => {
                let id = arg_u64(&args, 0, "cts.dispose")?;
                if let Some(flag) = self.tokens.lock().unwrap().remove(&id) {
                    flag.store(true, Ordering::Release);
                }
                Ok(Value::Null)
            }
            _ => Err(HostError::Unimplemented(format!("cts.{method}"))),
        }
    }
}

fn arg_u64(args: &[HostValue], idx: usize, ctx: &str) -> Result<u64, HostError> {
    args.get(idx)
        .and_then(Value::as_u64)
        .ok_or_else(|| HostError::InvalidArgs(ctx.into(), format!("缺少有效整数参数 #{idx}")))
}
