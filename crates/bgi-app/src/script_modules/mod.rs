//! `bgi-app` 侧高内聚 JS 宿主模块集合（实现 `bgi_script::HostModule`）。
//!
//! 每个子模块独立负责单一业务域，在同一文件内声明 `MethodSpec` 元数据与实现体：
//! - 通过 [`build_router`] 组合为 `ModuleRouter` 注入 `CoreHostKernel`；
//! - `QuickJsEngine` 启动时自动读取 `api_manifest()` 并将所有方法绑定到 JS，
//!   新增宿主方法无需修改 `compat-shim.js`。

pub(crate) mod cts;
pub(crate) mod dispatcher_ext;
pub(crate) mod fs_ext;
pub(crate) mod genshin_ext;
pub(crate) mod post_message;
pub(crate) mod strategy_file;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex};

use bgi_script::ModuleRouter;

use crate::script_host::ScriptHostRuntime;

/// 构造当前脚本运行实例的模块化宿主路由器。
pub(crate) fn build_router(
    project_dir: PathBuf,
    cancel: Arc<AtomicBool>,
    runtime: Option<Arc<ScriptHostRuntime>>,
    next_handle: Arc<AtomicU64>,
    cts_tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
) -> ModuleRouter {
    let mut router = ModuleRouter::new();
    router.register(strategy_file::StrategyFileModule);
    router.register(fs_ext::FileExtModule::new(project_dir));
    router.register(cts::CtsModule::new(next_handle.clone(), cts_tokens.clone()));
    router.register(post_message::PostMessageModule::new(runtime.clone()));
    router.register(dispatcher_ext::DispatcherExtModule::new(
        runtime.clone(),
        cancel.clone(),
        next_handle.clone(),
        cts_tokens,
    ));
    router.register(genshin_ext::GenshinExtModule::new(
        runtime,
        cancel,
        next_handle,
    ));
    router
}
