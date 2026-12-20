# BetterGI-rs Native JS v2 脚本 API 架构设计

> 状态：契约冻结并进入实现阶段  
> 对应类型声明：[`crates/bgi-script/assets/bgi.d.ts`](../crates/bgi-script/assets/bgi.d.ts)  
> 运行时基座：`crates/bgi-script`（`rquickjs = "0.14.0"`，`features = ["futures", "parallel", "loader"]`，不开启 `bindgen`）

## 1. 背景与设计目标

当前 BetterGI-rs 脚本层（v1）为了兼容 C# ClearScript 社区脚本，采用了以下折中方案：

- 启动时向全局作用域注入 `crates/bgi-script/assets/compat-shim.js`，模拟 `genshin`、`file`、`log`、`dispatcher`、`captureGameRegion`、`RecognitionObject` 等大小写不敏感的全局对象；
- 经 `__host.{sync,async,release}` 三个通道传递字符串方法名与 JSON 参数数组，再由 `canonical_method` 归一化并在 `ModuleRouter` 与 `CoreHostKernel` 内部按字符串分支分发；
- 入口脚本需经过 `rewrite_resource_imports`、`contains_esm_syntax` 与 `ensure_entry_iife_awaited` 文本改写。

Native JS v2 的目标是**在不破坏 v1 社区脚本兼容性的前提下**，为新脚本提供一套现代、强类型、可静态检查的原生 ESM 模块接口（`import { game, cv, input, pathing, fs, tasks, log, settings, sleep, signal } from "bgi"`），并在 Rust 侧以编译期穷举 `match` 消除字符串路由漏配与双端漂移。

### 核心设计原则

1. **双轨隔离**：v1 与 v2 在 `manifest.json` 层显式分流；v2 运行时**永不装载** `compat-shim.js`。
2. **现代 JS 风格**：全小驼峰（camelCase）、统一选项对象参数、零多态重载、除纯本地工具与显式同步句柄释放外统一 `async/await`（`Promise<T>`）。
3. **编译期安全分发**：以 `NativeSyncOp` / `NativeAsyncOp` 强类型枚举 + `rquickjs` 原生模块绑定替代字符串路由。
4. **严格继承安全不变量**：完全遵守 `crates/bgi-script/src/engine.rs` 与 `crates/bgi-script/src/quickjs/` 的错误处理、句柄生命周期、拆卸顺序和取消语义。
5. **最小化重复造轮子**：底层能力优先复用 `bgi-app/src/script_host`、`bgi-task`、`bgi-pathing` 等现有实现。

---

## 2. 版本分流方案

### 2.1 `Manifest` 新增 `api_version: u32`

在 `crates/bgi-script/src/manifest.rs` 的 `Manifest` 结构体中新增字段：

```rust
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct Manifest {
    pub manifest_version: u32,
    /// 脚本 API 版本：1 = 经典全局兼容层（compat-shim.js），2 = 原生 ESM "bgi" 模块。
    #[serde(default = "default_api_version")]
    pub api_version: u32,
    // ... 其余现有字段保持不变 ...
}

fn default_api_version() -> u32 {
    1
}
```

并在 `impl Default for Manifest` 中将 `api_version` 设为 `1`。

### 2.2 解析与校验规则

`Manifest::parse` 仍按 `serde_json::from_str` 解析并调用 `Manifest::validate(&self)`。对 `api_version` 增加显式校验：

| `manifest.json` 中 `api_version` 取值 | 解析结果 | 校验结果 | 运行时路由 |
|---|---|---|---|
| 缺失（未声明） | `1`（由 `default_api_version` 补齐） | `Ok` | v1 兼容模式 |
| `1` | `1` | `Ok` | v1 兼容模式 |
| `2` | `2` | `Ok` | v2 原生 ESM 模式 |
| `0` 或 `>= 3` | 原数值 | `Err(ManifestError::Invalid(...))` | 拒绝加载并提示不支持的 `api_version` |
| 非整数（如 `"2"` / `2.0`） | 反序列化失败 | `Err(ManifestError::Json(...))` | 拒绝加载 |

校验代码草图：

```rust
pub const SUPPORTED_API_VERSIONS: &[u32] = &[1, 2];

if !SUPPORTED_API_VERSIONS.contains(&self.api_version) {
    return Err(ManifestError::Invalid(format!(
        "不支持的 api_version: {}（当前支持: {:?}）",
        self.api_version, SUPPORTED_API_VERSIONS
    )));
}
```

同时，在 `crates/bgi-script/src/engine.rs` 的 `ScriptRun` 中增加：

```rust
pub struct ScriptRun {
    pub project_dir: PathBuf,
    pub main: String,
    /// 来源于 Manifest::api_version，默认 1。
    pub api_version: u32,
    pub settings: BTreeMap<String, Value>,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub allowed_methods: Vec<String>,
}
```

### 2.3 运行时初始化分流流程

```mermaid
flowchart TD
    A["Manifest::parse(manifest.json)"] --> B{"api_version"}
    B -->|1| C["v1 经典兼容管线"]
    B -->|2| D["v2 原生 ESM 管线"]
    B -->|其他| E["返回 ManifestError::Invalid"]

    C --> C1["install_host_bridge (__host.{sync,async,release})"]
    C1 --> C2["注入 __settingsJson / __apiManifest"]
    C2 --> C3["ctx.eval(compat-shim.js)"]
    C3 --> C4["rewrite_resource_imports + contains_esm_syntax"]
    C4 --> C5["若为 ESM 则 ensure_entry_iife_awaited"]
    C5 --> C6["ctx.eval 或 Module::evaluate 执行入口"]

    D --> D1["install_native_bridge (typed op 通道, 不注入 __host)"]
    D1 --> D2["注册原生 ESM 模块 \"bgi\" (永不加载 compat-shim.js)"]
    D2 --> D3["ProjectModuleResolver 仅放行 \"bgi\" 与项目内相对 JS 模块"]
    D3 --> D4["跳过 rewrite_resource_imports 与 ensure_entry_iife_awaited"]
    D4 --> D5["Module::evaluate(ctx, main_rel_posix, source) 强制 ESM 执行"]
```

关键差异说明：

1. **v2 永不加载 `compat-shim.js`**：不仅不执行 `ctx.eval(SHIM)`，也不注入 `__apiManifest` 与大小写不敏感的全局命名空间（`genshin` / `file` / `dispatcher` / `captureGameRegion` 等），从根源上避免全局污染与旧 API 误用。
2. **模块解析边界**：`ProjectModuleResolver` 在 v2 模式下识别裸说明符 `"bgi"` 并将其解析到内建原生模块；其他非相对裸说明符一律返回 `rquickjs::Error::new_resolving_message` 拒绝解析；相对路径模块仍受 `safe_relative` 项目目录沙箱约束。
3. **不执行源码正则改写**：v2 脚本是标准 ES Module，支持原生顶层 `await`，因此跳过 `rewrite_resource_imports`（文本/配置统一走 `fs.readText` / `fs.readJson`，模板图直接通过 `templatePath` 传给 `findTemplate` / `waitTemplate`）与 `ensure_entry_iife_awaited`。
4. **入口要求**：v2 入口文件始终以 `Module::evaluate` 装载；`main` 仍通过 `crate::safe_relative(&run.main)` 校验。

---

## 3. 强类型分发与边界设计

### 3.1 v1 字符串分发 vs. v2 强类型分发对比

| 维度 | v1 兼容路径（现状） | v2 原生 ESM 路径（设计） |
|---|---|---|
| 暴露方式 | `compat-shim.js` 挂载全局对象 | `rquickjs` 原生 ESM 模块 `"bgi"`（`ModuleDef` + 极薄 JS 封装层） |
| 方法路由键 | 字符串 `method: &str`，经 `canonical_method` 大小写归一化 | 强类型枚举 `NativeSyncOp` / `NativeAsyncOp` |
| 分发机制 | `ModuleRouter::dispatch_sync/async` HashMap + 多文件 `match name.as_str()` | 单一穷举 `match op { ... }`，新增/漏配在**编译期报错** |
| 错误兜底 | 运行时返回 `HostError::Unimplemented(method)` | 编译期穷举 `match`，**严禁 `_ => Unimplemented` 通配分支**；未知 op 仅在 JSON 反序列化边界返回 `HostError::InvalidArgs` |
| 参数形态 | 位置参数数组 `Vec<HostValue>`，逐项 `Self::arg(args, idx)` + 多字段名回退 | 统一 options 结构体（`#[serde(rename_all = "camelCase", deny_unknown_fields)]`） |
| 句柄管理 | `{$handle, $kind}` 散落于多处 `wrapHandle`，并向 JS 暴露内部标识 | 统一托管资源句柄 `Frame`（对外仅暴露 `width`/`height`/`originX`/`originY`/`disposed` 与 `crop`/`ocr`/`findTemplate`/`dispose`，隐藏 `HostHandleKind`、`HostHandleRef` 与 `Frame.id`） |
| 全局污染 | 高（注入十余个全局对象） | 零（所有能力经 `import { ... } from "bgi"` 获取） |

### 3.2 `rquickjs` 原生 `ModuleDef` 方案

在 `crates/bgi-script/src/quickjs/native_v2.rs`（后续实现阶段新增）中，采用**“Rust `ModuleDef` 提供最小强类型原语 + 极薄内建 JS 胶水模块导出 `"bgi"`”**的双层结构：

- **底层原生绑定模块 `"__bgi_native"`**（或直接作为 `"bgi"` 的私有内部导入）：
  通过 `rquickjs::module::ModuleDef`（或 `Module::declare_def`）在 Rust 侧导出 3 个最小原语与运行时常量：
  - `invokeSync(opJson: string): string`
  - `invokeAsync(opJson: string): Promise<string>`
  - `releaseHandle(handleId: u64, kind: string): void`
  - `settingsJson: string`
  - `isCancelled(): boolean`
- **对外公开 ESM 模块 `"bgi"`**：
  极薄、无兼容性逻辑的 ESM 源码（不含任何 `compat-shim.js` 逻辑），仅负责：
  1. 封装 `game`、`cv`、`input`、`pathing`、`fs`、`tasks`、`log`、`settings`、`sleep`、`signal`；
  2. 解析 Rust 返回的纯数据 JSON，若命中 `$hostError` 则在 **JS 侧** `throw new BgiError(kind, message)`；
  3. 将返回的句柄元数据包装为 `Frame` 类实例，将内部句柄 ID 保存在闭包 / `#id` 私有字段中（**对外隐藏 `HostHandleKind`、`HostHandleRef`、`Frame.id`**），仅暴露 `crop`、`ocr`、`findTemplate`、`dispose` 与只读尺寸/偏移属性；
  4. 冻结对外暴露的 `settings` 与命名空间对象（可选 `Object.freeze`）。

> 为什么保留一层极薄的 JS 封装？  
> 直接遵守 `engine.rs` 第 3 条安全不变量——**不在 Rust 侧直接构造 QuickJS 异常对象**，所有宿主错误统一作为纯数据返回并在 JS 侧抛出；同时也能将内部桥接字段（`HostHandleKind` / `HostHandleRef` / `Frame.id`）彻底隔离在模块内部。  
> **关于 `signal` 精简**：`signal` 仅暴露 `aborted`、`reason`、`throwIfAborted()`，**不提供 `addEventListener` / `removeEventListener`**，以避免 Rust 取消触发时反向回调 JS 造成异步重入风险。

### 3.3 强类型枚举草图

以下枚举定义在 `crates/bgi-script/src/native_op.rs`（后续实现阶段新增），使用 `#[serde(tag = "op", content = "args", rename_all = "camelCase")]` 进行边界序列化：

```rust
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 同步宿主操作：必须立即返回，不得阻塞 tokio worker。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum NativeSyncOp {
    // --- log ---
    LogWrite(LogWriteArgs),

    // --- game (只读元数据/指标) ---
    GameGetVersion,

    // --- runtime / signal ---
    SignalCheck,
}

/// 异步宿主操作：通过 tokio / spawn_blocking 推进，并在边界与循环内检查 cancel。
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum NativeAsyncOp {
    // --- sleep ---
    Sleep(SleepArgs),

    // --- input (对外统一 async Promise<void>，轻量单次键鼠动作立即完成) ---
    InputKeyDown(KeyArgs),
    InputKeyUp(KeyArgs),
    InputKeyPress(KeyPressArgs),
    InputText(TextArgs),
    InputMoveMouseTo(PointArgs),
    InputMoveMouseBy(MoveMouseByArgs),
    InputClick(MouseClickArgs),
    InputMouseDown(MouseButtonArgs),
    InputMouseUp(MouseButtonArgs),
    InputScroll(ScrollArgs),
    InputReleaseAllKeys,

    // --- game ---
    GameGetMetrics,
    GameSetMetrics(GameMetricsArgs),
    GameGetUid,
    GameGetAvatars,
    GameGetCameraOrientation,
    GameReturnMainUi,
    GameTeleport(TeleportArgs),
    GameTeleportToStatue,
    GameSwitchParty(SwitchPartyArgs),
    GameSwitchCharacter(SwitchCharacterArgs),
    GameSetBigMapZoomLevel(ZoomLevelArgs),
    GameClickMapPoint(PointArgs),
    GameRelogin,
    GameGetServerTime,

    // --- cv (抓帧、识别与复合等待原语) ---
    CvCapture(CaptureArgs),
    CvFrameCrop(FrameCropArgs),
    CvFrameOcr(FrameOcrArgs),
    CvFrameFindTemplate(FrameTemplateArgs),
    CvOcr(FrameOcrArgs),
    CvFindText(FindTextArgs),
    CvFindTemplate(FrameTemplateArgs),
    CvWaitText(WaitTextArgs),
    CvWaitTemplate(WaitTemplateArgs),

    // --- pathing ---
    PathingRunFile(PathingRunFileArgs),
    PathingRunData(PathingRunDataArgs),

    // --- tasks (内置任务与实时触发器编排) ---
    TasksRun(TasksRunArgs),
    TasksSetTrigger(TasksSetTriggerArgs),
    TasksClearTriggers,

    // --- fs (严格限制在脚本项目目录内) ---
    FsReadText(FsPathArgs),
    FsWriteText(FsWriteTextArgs),
    FsReadJson(FsPathArgs),
    FsWriteJson(FsWriteJsonArgs),
    FsExists(FsPathArgs),
    FsListDir(OptionalFsPathArgs),
    FsRemove(FsPathArgs),
    FsMkdir(FsPathArgs),
}
```

对应的选项结构体统一使用 `#[serde(rename_all = "camelCase")]` 与 `#[serde(deny_unknown_fields)]`，从结构上杜绝多态重载和拼写错误。例如：

```rust
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitTextArgs {
    pub text: String,
    #[serde(default)]
    pub roi: Option<RectArgs>,
    #[serde(default)]
    pub exact: bool,
    #[serde(default)]
    pub min_confidence: Option<f64>,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_poll_interval_ms")]
    pub interval_ms: u64,
    /// 可选：每次未命中重试时按下的按键（纯数据配置，不经 JSON 边界传 JS 回调）。
    #[serde(default)]
    pub retry_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitTemplateArgs {
    pub template_path: String,
    #[serde(default)]
    pub roi: Option<RectArgs>,
    #[serde(default = "default_threshold")]
    pub threshold: f64,
    #[serde(default)]
    pub grayscale: bool,
    #[serde(default = "default_wait_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default = "default_poll_interval_ms")]
    pub interval_ms: u64,
    /// 可选：每次未命中重试时按下的按键（纯数据配置，不经 JSON 边界传 JS 回调）。
    #[serde(default)]
    pub retry_key: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TasksRunArgs {
    pub name: String,
    #[serde(default)]
    pub config: Option<Value>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TasksSetTriggerArgs {
    pub name: String,
    pub enabled: bool,
    #[serde(default)]
    pub config: Option<Value>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathingRunFileArgs {
    pub path: String,
    #[serde(default)]
    pub start_index: Option<usize>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub map_name: Option<String>,
}
```

### 3.4 编译期穷举 `match` 边界 Trait

在 `crates/bgi-script/src/kernel.rs` 中（或独立的 `NativeKernel` trait），为 v2 提供强类型入口，同时允许已有 `HostKernel` 实现渐进适配：

```rust
pub trait NativeHostKernel: Send + Sync + 'static {
    fn sync_op(&self, op: NativeSyncOp) -> Result<HostValue, HostError>;
    fn async_op(&self, op: NativeAsyncOp) -> HostFuture;
    fn drop_handle(&self, handle: HostHandle);
    fn is_cancelled(&self) -> bool;
}
```

当 `NativeSyncOp` 或 `NativeAsyncOp` 新增变体时，Rust 编译器会强制要求 `impl NativeHostKernel for CoreHostKernel` 中的 `match op` 同步补齐实现分支。**实现中严禁出现 `_ => Err(HostError::Unimplemented(...))` 通配分支**，从编译期彻底消除 v1 中“JS 调了字符串、Rust 漏了 `match` 分支，直到运行时才报 `Unimplemented`”的问题。

### 3.5 JS ↔ Rust 序列化与边界策略

1. **JSON 字符串边界（与 `bridge.rs` 一致）**：  
   请求与响应在 JS↔Rust 边界以 UTF-8 JSON 字符串传递，避免把 `rquickjs::Value<'js>` 的生命周期泄漏到异步闭包或后台线程外，也无需开启 `rquickjs` 的 `bindgen` feature。
2. **禁止捕获 `Ctx`**：  
   所有原生回调函数只捕获 `Arc<dyn NativeHostKernel>`、`Arc<Mutex<HandleScope>>`、`Arc<AtomicUsize>`（日志计数）与 `mpsc::UnboundedSender<RunMessage>`，严禁捕获 `Ctx` 克隆，防止 QuickJS 引用环导致运行时泄漏或退出中止。
3. **句柄自动登记与对外隐藏**：  
   同步/异步操作返回 JSON 后，仍沿用 `crates/bgi-script/src/quickjs/bridge.rs` 的 `register_result_handles` 逻辑，将返回值中的所有 `{$handle, $kind}` 注册进本次运行的 `HandleScope`。公开的 `bgi.d.ts` 与 `"bgi"` JS 契约**不导出 `HostHandleKind`、`HostHandleRef` 或 `Frame.id`**，脚本只通过 `Frame` 方法与只读几何属性交互。

---

## 4. 安全不变量（严格遵守 `engine.rs` 与 `quickjs/`）

以下三条不变量直接来自 `crates/bgi-script/src/engine.rs`、`crates/bgi-script/src/kernel.rs` 与 `crates/bgi-script/src/quickjs/mod.rs`，v2 **不得以任何理由弱化或绕过**：

### 4.1 宿主错误纯数据编码，JS 侧抛出

- `engine.rs` 现有契约：`encode_host_error(error: &HostError) -> Value` 将宿主错误编码为纯数据：
  ```json
  { "$hostError": "<kind>", "message": "<message>" }
  ```
  其中 `<kind>` 仅取以下 6 个固定值：`"Unimplemented"`、`"InvalidArgs"`、`"Cancelled"`、`"Runtime"`、`"Io"`、`"Timeout"`（可由 `decode_host_error` 无损还原）。
- **禁止**在 Rust 宿主回调中直接构造或抛出 QuickJS 异常对象（避免触发 `rquickjs` 内部断言及跨边界未捕获状态）。
- `"bgi"` 的薄 JS 封装层在 `JSON.parse(raw)` 后检查：
  ```js
  if (val && typeof val === "object" && typeof val.$hostError === "string") {
    throw new BgiError(val.$hostError, String(val.message ?? ""));
  }
  ```
- 仅当 `JSON.stringify` / `serde_json::to_string` 本身失败时才沿用 `bridge.rs` 现有的 `rquickjs::Error::new_from_js_message("序列化失败", "JSON 编码失败", "")` 保护路径。

### 4.2 安全拆卸顺序与 `leaked_handles == 0`

- `crates/bgi-script/src/quickjs/mod.rs` 现有的安全拆卸顺序为：
  1. `let leaked = handle_scope.lock().unwrap().drain(kernel.as_ref());`（释放脚本漏掉的全部宿主句柄）
  2. `drop(ctx);`
  3. `rt.idle().await;`（排空待释放 JS 对象与未决 microtask）
  4. `drop(rt);`
  > 注意：在 `setup` 失败或 `eval_setup` 失败的早退分支上，也**必须**保持同样的 `drop(ctx) → rt.idle().await → drop(rt)` 顺序；v2 中建议在早退分支前同样调用 `handle_scope.drain(...)`。
- **`Frame` 托管资源模型**：
  - `cv.capture()` 返回的 `Frame` 封装 `ImageRegion` 句柄（内部复用 `HostHandle { id, kind: "ImageRegion" }`，但对 JS 调用方**隐藏 `Frame.id`、`HostHandleKind` 与 `HostHandleRef`**）。
  - `frame.crop(roi)` 返回派生 `Frame`（独立注册新句柄，同样受 `HandleScope` 跟踪）。
  - `frame.dispose()` 调用内部 `releaseHandle`，重复调用幂等（对齐 `HandleScope::release` 返回 `false` 且不报错的语义）。
  - 推荐统一使用 `try { ... } finally { frame.dispose(); }` 显式释放（**不假设当前 QuickJS 运行时支持 ES `using` 语法**）：
    ```js
    const frame = await cv.capture();
    try {
      const hits = await frame.ocr({ roi: { x: 0, y: 0, width: 640, height: 120 } });
      log.info("OCR 识别完成", { count: hits.length });
    } finally {
      frame.dispose();
    }
    ```
  - 即便脚本发生未捕获异常、提前 `return`、取消或作者忘记调用 `dispose()`，运行结束时的 `handle_scope.drain(kernel)` 仍会回收全部剩余句柄；在规范编写 `try ... finally { frame.dispose(); }` 的脚本中，`ScriptOutcome.leaked_handles` 恒为 `0`。

### 4.3 `ScriptRun.cancel` 及时取消

- `ScriptRun.cancel: Arc<AtomicBool>` 与 `HostKernel::is_cancelled()` 使用 `Ordering::Acquire` 读取。
- v2 驱动循环继续沿用 `quickjs/mod.rs` 中的 `tokio::select!` 轮询结构（50ms 间隔检查 `run.is_cancelled()`，置位时标记 `ERR:Cancelled` 并返回 `ScriptError::Cancelled`）。
- 所有**阻塞/长耗时原语**必须在入口、轮询间隙和工作线程内部及时响应取消：

| 阻塞点 | 取消响应策略 |
|---|---|
| `sleep(ms)` | 先经 `ensure_game_focus`（内部每 50ms 检查 `cancel`），再以 ≤ 50ms 分片 `tokio::time::sleep` 循环检查 `cancel` |
| `cv.waitText(options)` | 每轮 OCR/截图前与 `intervalMs` 分片睡眠（≤ 50ms）内检查 `cancel`；未命中且配置 `retryKey` 时触发按键重试；超时抛出 `kind === "Timeout"` 的 `BgiError` |
| `cv.waitTemplate(options)` | 每轮模板匹配前与 `intervalMs` 分片睡眠（≤ 50ms）内检查 `cancel`；未命中且配置 `retryKey` 时触发按键重试；超时抛出 `kind === "Timeout"` 的 `BgiError` |
| `tasks.run` | 将 `cancel.clone()` 传入独立任务运行器并在结束/取消后调用 `bgi_input::release_all_keys()` |
| `pathing.runData` / `pathing.runFile` | 将 `cancel.clone()` 传入 `runtime.pathing_host(task_id, cancel)` 驱动 `PathExecutor::run`，并在退出/取消路径调用 `bgi_input::release_all_keys()` 防止卡键 |
| `game.teleport` / `game.switchParty` / `game.relogin` / `game.returnMainUi` | 复用现有 `run_blocking` + `job_sleep(&cancel, ...)` + `capture_frame(&cancel)`；退出时 `bgi_input::release_all_keys()` |
| `signal` 导出对象 | 仅提供 `aborted`、`reason`、`throwIfAborted()`（**移除 `addEventListener` / `removeEventListener`**，避免 Rust→JS 异步取消回调重入风险） |

- 注意：当 `cancel` 已置位时，仅允许极少数清理/诊断操作继续执行（对齐 `sync_dispatch/mod.rs` 允许 `log.*` 等收尾动作），其余同步/异步操作一律立即返回 `Err(HostError::Cancelled)`。

---

## 5. 与现有 `CoreHostKernel` 的复用关系矩阵

下表基于对 `crates/bgi-app/src/script_host/`、`crates/bgi-task/src/lib.rs`、`crates/bgi-pathing/src/lib.rs` 的实际阅读整理：

| v2 模块 / API | 复用类型 | 现有实现位置（文件 / Trait / Struct / 方法） | 是否需要新封装 |
|---|---|---|---|
| `log.{debug,info,warn,error}` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/overlay_io.rs` (`CoreHostKernel::dispatch_overlay_io`, `log_pub.emit`, `log_calls`) | 极薄枚举适配 |
| `sleep(options)` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` (`"sleep"` 分支) + `CoreHostKernel::ensure_game_focus` (`mod.rs`) | 极薄枚举适配 |
| `signal` | 直接复用 | `ScriptRun.cancel` (`crates/bgi-script/src/engine.rs`) + `CoreHostKernel::is_cancelled` (`mod.rs`) | JS 侧仅封装 `aborted` / `reason` / `throwIfAborted()` |
| `settings` | 直接复用 | `crates/bgi-script/src/manifest.rs` (`parse_settings_ui`, `settings_defaults`, `merge_settings`) | v2 模块直接冻结导出 |
| `game.getServerTime` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/overlay_io.rs` (`"serverTime.getServerTimeZoneOffset"`) | **需新增**：结合当前 UTC 时间与服务器偏移量返回 ISO 8601 字符串 |
| `game.getMetrics` / `game.setMetrics` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/input_and_game.rs` (`"getGameMetrics"`, `"setGameMetrics"`, `GameMetrics`) | 统一选项对象（`dpiScale` 字段名对齐 `bgi.d.ts`） |
| `game.getCameraOrientation` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::minimap`) + `sync_dispatch/genshin_and_region.rs` | 改为 async `run_blocking` 封装，避免阻塞引擎线程 |
| `game.setBigMapZoomLevel` / `game.clickMapPoint` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::set_big_map_zoom_level`, `click_map_point`) | 极薄枚举适配 |
| `game.getUid` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::read_uid`) | 极薄枚举适配（未识别时返回 `null`） |
| `game.getAvatars` | 直接复用 | `crates/bgi-app/src/script_host/mod.rs` (`ScriptHostRuntime::avatar_names`) + `crate::fight_host::recognize_team_with_retry` | 改为 async `run_blocking` 封装 |
| `game.returnMainUi` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::return_main_ui`, `wait_main_ui`) | 极薄枚举适配 |
| `game.teleport` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` (`"genshin.tp"`) + `bgi_pathing::TpTask::teleport` + `bgi_pathing::PathingHost::set_active_map` | 极薄枚举适配 |
| `game.teleportToStatue` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::tp_to_statue`) + `bgi_pathing::TpTask::teleport` | 极薄枚举适配 |
| `game.switchParty` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::switch_party`) | 极薄枚举适配 |
| `game.switchCharacter` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` (`"genshin.switchCharacter"`, `bgi_input::key_tap`) | 极薄枚举适配 |
| `game.relogin` | 直接复用 | `crates/bgi-app/src/script_host/genshin_ops.rs` (`CoreHostKernel::relogin`) | 极薄枚举适配 |
| `input.*` (键鼠操作) | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/input_and_game.rs` + `helpers.rs` (`parse_vk`, `click_client`, `bgi_input::*`) + `ScriptHostRuntime::pauses` (`bgi_task::PauseController`) | 统一参数结构，保留 `pauses.pause()` 语义 |
| `cv.capture` | 直接复用 | `crates/bgi-app/src/script_host/mod.rs` (`ScriptHostRuntime::capture_mat`, `capture_frame`) + `vision.rs` (`CoreHostKernel::alloc_mat`) | 改为 async `run_blocking` 封装并返回 `Frame` |
| `Frame.crop` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/genshin_and_region.rs` (`"region.deriveCrop"`) + `vision.rs` (`clamp_roi`, `ResourceValue::Mat`) | 极薄枚举适配 |
| `Frame.ocr` / `cv.ocr` / `cv.findText` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/genshin_and_region.rs` (`"region.ocr"`) + `vision.rs` (`CoreHostKernel::find` / `RecognitionKind::Ocr`) + `CvOcrServices::ocr_script_mat` | **需新增**：统一返回结构化 `OcrResult[]`（`text`, `confidence`, `bounds`） |
| `Frame.findTemplate` / `cv.findTemplate` | 直接复用 | `crates/bgi-app/src/script_host/vision.rs` (`CoreHostKernel::find`, `template_find_one`, `template_find_multi`, `gray_cache`) + `sync_dispatch/file_ops.rs` (模板加载) | **需新增**：支持直接传项目内相对路径并内部复用 `template_cache`（免去脚本手动管理 `Mat`/`RecognitionObject` 句柄） |
| `cv.waitText` / `cv.waitTemplate` | **新增复合原语** | 底层复用 `ScriptHostRuntime::capture_mat`、`CvOcrServices::ocr_script_mat`、`template_find_one`、`job_sleep`、`bgi_input::key_tap` | **需新增**：在 Rust 侧实现带 `roi`/`timeoutMs`/`intervalMs`/`retryKey`/`cancel` 的异步轮询循环，超时返回 `HostError::Timeout` |
| `pathing.runData` / `pathing.runFile` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` + `genshin_ops.rs` (`CoreHostKernel::run_pathing`) + `bgi_pathing::load_path_file` + `bgi_pathing::PathExecutor::run` + `bgi_pathing::PathingTaskFile` | 极薄枚举适配（返回 `PathingRunResult`） |
| `tasks.run` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` (`"dispatcher.runTask"`, `"dispatcher.runAutoFightTask"` -> `crate::fight_host::run_standalone_fight` / `crate::domain_leyline::*` / `crate::daily_suite::*` / `crate::quick_tasks::*`) | 极薄枚举适配，统一 `TaskName` 与 `TaskRunResult`；未知任务名在显式分支中返回 `HostError::InvalidArgs` |
| `tasks.setTrigger` / `tasks.clearTriggers` | 直接复用 | `crates/bgi-task/src/lib.rs` (`PauseController`, `PauseLease`, `TriggerLease`, `TriggerLeaseRegistry`, `UiCategory`) + `crates/bgi-app/src/script_host/sync_dispatch/genshin_and_region.rs` (`"dispatcher.addTrigger"`, `"dispatcher.clearAllTriggers"`) | 极薄枚举适配，`enabled: false` 时释放对应租约 |
| `fs.readText` / `fs.writeText` | 直接复用 | `crates/bgi-app/src/script_host/async_dispatch.rs` (`"file.readText"`, `"file.writeText"`) + `helpers.rs` (`resolve_under`) | 极薄枚举适配 |
| `fs.readJson` / `fs.writeJson` | **新增便利封装** | 底层复用 `resolve_under` + `tokio::fs::{read_to_string, write}` + `serde_json` | **需新增**：JSON 解析/格式化与错误统一映射为 `HostError::InvalidArgs` / `HostError::Io` |
| `fs.exists` / `fs.listDir` / `fs.remove` / `fs.mkdir` | 直接复用 | `crates/bgi-app/src/script_host/sync_dispatch/file_ops.rs` (`"file.isExists"`, `"file.readPathSync"`, `"file.deletePathSync"`, `"file.createDirectory"`) | **需新增**：改为 `tokio::fs` / `spawn_blocking` 异步包装，并将 `listDir` 返回统一为 `DirEntry[]`（POSIX `/` 路径） |

---

## 6. `fs` 沙箱与社区 Pathing JSON 兼容性

### 6.1 `fs` 项目目录沙箱规则

v2 的 `fs` 命名空间**严格限定在脚本项目根目录（`project_dir`）内**，完全继承并强化现有 `safe_relative` 与 `resolve_under` 规则：

1. **路径归一化与静态拒绝**（复用 `crates/bgi-script/src/manifest.rs::safe_relative`）：
   - 拒绝空路径、前导 `/` 或 `\`、任何含 `:` 的盘符/流路径（如 `C:/...`、`a:b`）、UNC 路径（`\\server\share`）以及 `\\?\` 前缀；
   - 拒绝任何 `..` 路径段；
   - 仅允许 `Component::Normal(_)` 构成的有效相对路径（忽略空段与 `.`）。
2. **根目录前缀校验**（复用 `crates/bgi-app/src/script_host/helpers.rs::resolve_under`）：
   - 拼接后校验 `path.starts_with(root)`；
   - **符号链接加固（v2 建议补充）**：对已存在的路径（或写操作时最近的已存在父目录）执行 `std::fs::canonicalize` 并再次验证 `canonical_target.starts_with(&canonical_project_dir)`，防止项目目录内存在指向外部的 symlink/junction 逃逸。
3. **Windows 中文文件名兼容**：
   - 凡涉及 OpenCV 图像读写（如 `cv.waitTemplate` / `Frame.findTemplate` 加载项目内模板图），统一沿用 `sync_dispatch/file_ops.rs` 中 `std::fs::read` + `imgcodecs::imdecode`（以及写盘 `imgcodecs::imencode_def` + `std::fs::write`）的做法，绕开 Windows 下 `cv::imread` 按 ANSI 代码页解析路径导致中文文件名乱码的问题。
4. **`listDir` 路径规范**：
   - 与 v1 `file.readPathSync` 为兼容旧脚本保留 Windows 反斜杠不同，v2 `fs.listDir` 返回的相对路径统一使用 POSIX `/` 分隔符。

### 6.2 社区 BetterGI Pathing JSON 兼容性

v2 的 `pathing.runFile(path, options?)` 与 `pathing.runData(task, options?)` 直接复用 `crates/bgi-pathing`，对原版 BetterGI 社区路径文件保持 100% 结构兼容：

- **解析与合并**：复用 `bgi_pathing::load_path_file`（内部调用 `merger::merge_pathing_json`），兼容标准 JSON、`json5` 与同目录 `control.json5` 覆写，并自动剥离 UTF-8 BOM。
- **字段与默认值**：复用 `PathingTaskFile`、`PathingInfo`、`PathingTaskConfig`、`FarmingInfo`、`Waypoint`、`PointExtParams`、`Misidentification` 的既有默认值（如 `map_name = "Teyvat"`、`waypoint_type = "path"`、`move_mode = "walk"`），所有未知字段经 `#[serde(flatten)] pub unknown: BTreeMap<String, Value>` 原样保留往返。
- **动作表**：复用 `ACTION_CAPABILITIES`（经 `pub fn action_capabilities()` 暴露）全部既有动作（`stop_flying`、`log_output`、`use_gadget`、`pick_around`、`force_tp`、`nahida_collect`、`fight`、`up_down_grab_leaf`、`hydro/electro/anemo/pyro_collect`、`combat_script`、`mining`、`linnea_mining`、`fishing`、`exit_and_relogin`、`wonderland_cycle`、`set_time`、`pick_up_collect` 等）。
- **版本检查**：沿用 `validate_required_version` 校验 `info.bgi_version`。
- **路径沙箱**：`pathing.runFile` 的 `path` 严格经 `resolve_under(&project_dir, path)` 校验（仅允许读取脚本项目目录内文件，禁止路径穿越；与 `bgi.d.ts` 一致）。

---

## 7. 迁移与渐进演进路线

1. **阶段 0（当前阶段）：契约冻结**
   - 完成本文档与 [`crates/bgi-script/assets/bgi.d.ts`](../crates/bgi-script/assets/bgi.d.ts) 的命名、选项字段、错误码与句柄语义评审。
2. **阶段 1：基础设施与分流骨架**
   - `Manifest` 新增 `api_version: u32`（默认 `1`）及校验测试；
   - 新增 `NativeSyncOp` / `NativeAsyncOp` 枚举与 `NativeHostKernel` trait；
   - `quickjs/` 新增 `native_v2.rs`，实现 `"bgi"` 原生 ESM 模块绑定与 `api_version == 2` 分流（确保不加载 `compat-shim.js`）。
3. **阶段 2：`CoreHostKernel` 适配与复合原语落地**
   - 为 `CoreHostKernel` 实现 `NativeHostKernel` 的穷举 `match`；
   - 实现 `cv.waitText`、`cv.waitTemplate`、`fs.readJson` / `fs.writeJson` 与模板路径缓存复用；
   - 补齐 `Frame.dispose` 与早退分支 `handle_scope.drain(...)` 测试，断言 `leaked_handles == 0`。
4. **阶段 3：测试验证与文档发布**
   - 增加单测/集成测覆盖：v1/v2 分流隔离、`api_version` 非法值拒绝、纯数据错误 JS 侧 `throw`、句柄显式/自动回收（`leaked_handles == 0`）、阻塞点及时取消、`fs` 沙箱越界拦截、社区 Pathing JSON 直接运行；
   - 发布 v2 示例脚本模板与 `bgi.d.ts`（配合 `// @ts-check` 开箱即用）。
5. **阶段 4：生态共存与长期维护**
   - v1（`compat-shim.js`）持续保留以兼容存量社区脚本，不再新增非必要扩展；
   - 所有新脚本与官方示例默认采用 `api_version: 2`。
