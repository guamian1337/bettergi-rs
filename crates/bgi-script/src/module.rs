//! 模块化宿主 API 注册与 O(1) 路由（低耦合 / 高内聚）。
//!
//! 每个宿主能力域（如 `genshin`、`file`、`strategyFile`、`dispatcher`、`cv2`、`htmlMask`、`postMessage` 等）
//! 实现 [`HostModule`]，并在同一文件内声明 [`MethodSpec`] 清单与实现体：
//! - Rust 侧通过 [`ModuleRouter`] 按命名空间 O(1) 分发，不再在单个巨型 `match` 中堆叠字符串；
//! - JS 侧通过 [`ModuleRouter::api_manifest`] 在启动时自动绑定所有声明的方法（大小写不敏感 O(1) 查找），
//!   新增宿主方法只需改 Rust 模块文件一处，彻底消除 JS/Rust 双端手写漂移。

use std::collections::HashMap;
use std::sync::Arc;

use serde::Serialize;

use crate::error::HostError;
use crate::kernel::{HostFuture, HostValue, canonical_method};

/// 宿主方法调用模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MethodKind {
    Sync,
    Async,
}

/// 单个宿主方法的元数据声明（作为 Rust 与 JS 自动绑定的单一事实来源）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MethodSpec {
    pub name: &'static str,
    pub kind: MethodKind,
    /// 返回值是否为需要 `wrapHandle` 包装的宿主资源句柄。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wrap_handle: bool,
}

impl MethodSpec {
    pub const fn sync(name: &'static str) -> Self {
        Self {
            name,
            kind: MethodKind::Sync,
            wrap_handle: false,
        }
    }

    pub const fn sync_handle(name: &'static str) -> Self {
        Self {
            name,
            kind: MethodKind::Sync,
            wrap_handle: true,
        }
    }

    pub const fn async_(name: &'static str) -> Self {
        Self {
            name,
            kind: MethodKind::Async,
            wrap_handle: false,
        }
    }

    pub const fn async_handle(name: &'static str) -> Self {
        Self {
            name,
            kind: MethodKind::Async,
            wrap_handle: true,
        }
    }
}

/// 单个宿主模块的导出清单（序列化为 JSON 注入 QuickJS `globalThis.__apiManifest`）。
#[derive(Debug, Clone, Serialize)]
pub struct ModuleManifest {
    /// 命名空间（如 `"genshin"`、`"file"`、`"postMessage"`；空字符串表示全局函数）。
    pub namespace: &'static str,
    pub methods: &'static [MethodSpec],
}

/// 高内聚宿主模块接口：每个业务域独立实现，互不耦合。
pub trait HostModule: Send + Sync + 'static {
    /// 规范命名空间名（小驼峰，空字符串表示全局函数）。
    fn namespace(&self) -> &'static str;

    /// 本模块对外暴露的方法元数据清单。
    fn methods(&self) -> &'static [MethodSpec];

    /// 同步方法分发（`method` 已去掉命名空间前缀并规范化为小驼峰）。
    fn call_sync(&self, method: &str, _args: Vec<HostValue>) -> Result<HostValue, HostError> {
        let full = if self.namespace().is_empty() {
            method.to_string()
        } else {
            format!("{}.{method}", self.namespace())
        };
        Err(HostError::Unimplemented(full))
    }

    /// 异步方法分发（`method` 已去掉命名空间前缀并规范化为小驼峰）。
    fn call_async(&self, method: &str, _args: Vec<HostValue>) -> HostFuture {
        let full = if self.namespace().is_empty() {
            method.to_string()
        } else {
            format!("{}.{method}", self.namespace())
        };
        Box::pin(async move { Err(HostError::Unimplemented(full)) })
    }
}

/// 按命名空间 O(1) 路由多个 [`HostModule`] 的组合器。
#[derive(Default)]
pub struct ModuleRouter {
    modules: HashMap<String, Arc<dyn HostModule>>,
    ordered: Vec<Arc<dyn HostModule>>,
}

impl std::fmt::Debug for ModuleRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let namespaces: Vec<&str> = self.ordered.iter().map(|m| m.namespace()).collect();
        f.debug_struct("ModuleRouter")
            .field("namespaces", &namespaces)
            .finish()
    }
}

impl ModuleRouter {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册一个宿主模块（按小写命名空间索引，支持大小写不敏感查找）。
    pub fn register<M: HostModule>(&mut self, module: M) -> &mut Self {
        self.register_arc(Arc::new(module))
    }

    pub fn register_arc(&mut self, module: Arc<dyn HostModule>) -> &mut Self {
        let key = module.namespace().to_ascii_lowercase();
        self.modules.insert(key, module.clone());
        self.ordered.push(module);
        self
    }

    /// 导出所有已注册模块的元数据清单，供 QuickJS 启动时自动绑定。
    pub fn api_manifest(&self) -> Vec<ModuleManifest> {
        self.ordered
            .iter()
            .map(|m| ModuleManifest {
                namespace: m.namespace(),
                methods: m.methods(),
            })
            .collect()
    }

    /// 尝试路由同步调用；若命名空间未注册返回 `None`（允许外层回退旧路径，便于渐进迁移）。
    pub fn dispatch_sync(
        &self,
        full_method: &str,
        args: Vec<HostValue>,
    ) -> Option<Result<HostValue, HostError>> {
        let canonical = canonical_method(full_method);
        let (ns, member) = split_namespace(&canonical);
        let module = self.modules.get(&ns.to_ascii_lowercase())?;
        // 仅当该方法在本模块声明的 sync 清单中时接管，未声明则交回外层处理或报 Unimplemented。
        if !module
            .methods()
            .iter()
            .any(|spec| spec.kind == MethodKind::Sync && spec.name.eq_ignore_ascii_case(member))
        {
            return None;
        }
        Some(module.call_sync(member, args))
    }

    /// 尝试路由异步调用；若命名空间未注册或未声明该方法返回 `None`。
    pub fn dispatch_async(&self, full_method: &str, args: Vec<HostValue>) -> Option<HostFuture> {
        let canonical = canonical_method(full_method);
        let (ns, member) = split_namespace(&canonical);
        let module = self.modules.get(&ns.to_ascii_lowercase())?;
        if !module
            .methods()
            .iter()
            .any(|spec| spec.kind == MethodKind::Async && spec.name.eq_ignore_ascii_case(member))
        {
            return None;
        }
        Some(module.call_async(member, args))
    }
}

fn split_namespace(canonical: &str) -> (&str, &str) {
    match canonical.split_once('.') {
        Some((ns, member)) => (ns, member),
        None => ("", canonical),
    }
}
