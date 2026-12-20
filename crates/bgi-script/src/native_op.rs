//! Native JS v2 强类型宿主操作协议。
//!
//! JS 侧（`"bgi"` 薄封装模块）通过 `__bgi_native.{invokeSync,invokeAsync}` 发送
//! `{"op": "...", "args": {...}}` JSON 消息，Rust 侧反序列化为强类型枚举
//! [`NativeSyncOp`] / [`NativeAsyncOp`] 后穷尽分发（禁止 `_ => Unimplemented` 通配分支）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 日志级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

/// 鼠标按键。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

/// 矩形感兴趣区域（像素坐标）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Roi {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LogWriteArgs {
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SleepArgs {
    pub ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetMetricsArgs {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub dpi_scale: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TeleportArgs {
    pub x: f64,
    pub y: f64,
    #[serde(default)]
    pub force: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchPartyArgs {
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchCharacterArgs {
    pub index: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ZoomArgs {
    pub level: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MapPointArgs {
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameCropArgs {
    pub frame_id: u64,
    pub roi: Roi,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameOcrArgs {
    pub frame_id: u64,
    #[serde(default)]
    pub roi: Option<Roi>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindTemplateOptions {
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub threshold: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameFindTemplateArgs {
    pub frame_id: u64,
    pub template_path: String,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub threshold: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CvOcrArgs {
    #[serde(default)]
    pub roi: Option<Roi>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindTextArgs {
    pub text: String,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub exact: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FindTemplateArgs {
    pub template_path: String,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub threshold: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitTextArgs {
    pub text: String,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub exact: Option<bool>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub interval_ms: Option<u64>,
    #[serde(default)]
    pub retry_key: Option<String>,
    #[serde(default)]
    pub retry_interval_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WaitTemplateArgs {
    pub template_path: String,
    #[serde(default)]
    pub roi: Option<Roi>,
    #[serde(default)]
    pub threshold: Option<f64>,
    #[serde(default)]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub interval_ms: Option<u64>,
    #[serde(default)]
    pub retry_key: Option<String>,
    #[serde(default)]
    pub retry_interval_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct KeyArgs {
    pub key: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct InputTextArgs {
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PointArgs {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DeltaArgs {
    pub dx: i32,
    pub dy: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClickArgs {
    #[serde(default)]
    pub button: Option<MouseButton>,
    #[serde(default)]
    pub x: Option<i32>,
    #[serde(default)]
    pub y: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MouseButtonArgs {
    #[serde(default)]
    pub button: Option<MouseButton>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ScrollArgs {
    pub delta: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathingFileArgs {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PathingDataArgs {
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FsPathArgs {
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FsWriteTextArgs {
    pub path: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FsWriteJsonArgs {
    pub path: String,
    pub data: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FsListDirArgs {
    pub path: String,
    #[serde(default)]
    pub recursive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FsRemoveArgs {
    pub path: String,
    #[serde(default)]
    pub recursive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TasksRunArgs {
    pub name: String,
    #[serde(default)]
    pub options: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SetTriggerArgs {
    pub name: String,
    pub enabled: bool,
}

/// Native JS v2 同步操作枚举（穷尽匹配，禁止通配分支）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum NativeSyncOp {
    LogWrite(LogWriteArgs),
    SignalCheck,
    GameGetVersion,
    GameGetMetrics,
    GameSetMetrics(SetMetricsArgs),
    GameGetAvatars,
    GameGetCameraOrientation,
    GameGetServerTime,
    CvCapture,
    CvFrameCrop(FrameCropArgs),
    CvFrameOcr(FrameOcrArgs),
    CvFrameFindTemplate(FrameFindTemplateArgs),
    CvOcr(CvOcrArgs),
    CvFindText(FindTextArgs),
    CvFindTemplate(FindTemplateArgs),
    InputKeyDown(KeyArgs),
    InputKeyUp(KeyArgs),
    InputKeyPress(KeyArgs),
    InputText(InputTextArgs),
    InputMoveMouseTo(PointArgs),
    InputMoveMouseBy(DeltaArgs),
    InputClick(ClickArgs),
    InputMouseDown(MouseButtonArgs),
    InputMouseUp(MouseButtonArgs),
    InputScroll(ScrollArgs),
    InputReleaseAllKeys,
    FsReadText(FsPathArgs),
    FsWriteText(FsWriteTextArgs),
    FsReadJson(FsPathArgs),
    FsWriteJson(FsWriteJsonArgs),
    FsExists(FsPathArgs),
    FsListDir(FsListDirArgs),
    FsRemove(FsRemoveArgs),
    FsMkdir(FsPathArgs),
    TasksSetTrigger(SetTriggerArgs),
    TasksClearTriggers,
}

/// Native JS v2 异步操作枚举（穷尽匹配，禁止通配分支）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "args", rename_all = "camelCase")]
pub enum NativeAsyncOp {
    Sleep(SleepArgs),
    GameGetUid,
    GameReturnMainUi,
    GameTeleport(TeleportArgs),
    GameTeleportToStatue,
    GameSwitchParty(SwitchPartyArgs),
    GameSwitchCharacter(SwitchCharacterArgs),
    GameSetBigMapZoomLevel(ZoomArgs),
    GameClickMapPoint(MapPointArgs),
    GameRelogin,
    CvWaitText(WaitTextArgs),
    CvWaitTemplate(WaitTemplateArgs),
    PathingRunFile(PathingFileArgs),
    PathingRunData(PathingDataArgs),
    TasksRun(TasksRunArgs),
}
