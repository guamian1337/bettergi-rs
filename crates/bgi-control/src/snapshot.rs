use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::config::{CharacterProfileSnapshot, CoreConfig, DomainCatalogEntry, GroupTaskOverrides};
use crate::hotkey::HotkeyAction;
use crate::task::{PathSummary, TaskReport, TaskState, WindowCandidate};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CvDebugResult {
    pub updated_seq: u64,
    pub source_label: String,
    pub game_x: Option<f32>,
    pub game_y: Option<f32>,
    pub match_confidence: Option<f64>,
    pub floor: Option<i32>,
    pub camera_angle: Option<f32>,
    pub camera_confidence: Option<f32>,
    pub character_angle: Option<i32>,
    pub ocr_text: Option<String>,
    pub elapsed_ms: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CaptureStats {
    pub captured_frames: u64,
    pub source_width: u32,
    pub source_height: u32,
    pub last_capture_ms: f32,
    pub measured_fps: f32,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct StageMetricsSnapshot {
    pub samples: u64,
    pub total_ms: f32,
    pub max_ms: f32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RuntimeMetricsSnapshot {
    pub submitted: u64,
    pub completed: u64,
    pub dropped: u64,
    pub deadline_hits: u64,
    pub deadline_misses: u64,
    pub deadline_hit_rate: f32,
    pub average_queue_delay_us: u64,
    pub max_queue_delay_us: u64,
    pub capture: StageMetricsSnapshot,
    pub recognition: StageMetricsSnapshot,
    pub decision: StageMetricsSnapshot,
    pub input: StageMetricsSnapshot,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SalvagePreviewPosition {
    pub page: u8,
    pub slot: usize,
    pub row: u8,
    pub column: u8,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SalvagePreviewCandidate {
    /// Observation ID scoped to one preview session, not a persistent game item ID.
    pub id: u64,
    pub position: SalvagePreviewPosition,
    pub star: u8,
    pub confidence: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct SalvagePreviewSkipStats {
    pub empty: usize,
    pub locked: usize,
    pub selected: usize,
    pub five_star: usize,
    pub overlapping: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SalvagePreviewStopReason {
    Complete,
    EmptyPage,
    PageLimit,
    NoProgress,
    InteractionBudget,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SalvagePreviewReport {
    pub candidates: Vec<SalvagePreviewCandidate>,
    pub skipped: SalvagePreviewSkipStats,
    pub pages_seen: u8,
    pub interactions_used: u16,
    pub no_progress: u8,
    pub selection_clicks: u16,
    pub salvage_clicks: u16,
    pub confirmation_clicks: u16,
    pub stop_reason: Option<SalvagePreviewStopReason>,
    pub failure: Option<String>,
    /// Always false. A preview report never authorizes destructive confirmation.
    pub final_confirmation_authorized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriggerLeaseStatus {
    pub id: u64,
    pub name: String,
    pub options: serde_json::Value,
}

/// 配置组摘要（对应 C# `ScriptGroup` 的 UI 展示字段）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ScriptGroupSummary {
    pub name: String,
    pub index: i32,
    pub project_count: usize,
    pub enabled_count: usize,
    #[serde(default)]
    pub notify_on_complete: bool,
    /// 组级独立任务设置（跟随全局 / 本组独立覆写）。
    #[serde(default)]
    pub task_overrides: GroupTaskOverrides,
    /// 项目明细（序号 / 名称 / 类型 / 是否启用），供 UI 展示与删除。
    #[serde(default)]
    pub projects: Vec<ScriptGroupProjectSummary>,
}

/// 配置组项目摘要。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ScriptGroupProjectSummary {
    pub index: i32,
    pub name: String,
    pub project_type: String,
    pub folder_name: String,
    pub enabled: bool,
    #[serde(default = "default_one_i32")]
    pub run_num: i32,
    #[serde(default)]
    pub js_script_settings: Option<serde_json::Value>,
}

fn default_one_i32() -> i32 {
    1
}

/// 配置组当前执行进度。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ScriptGroupProgress {
    pub group_name: String,
    pub project_name: String,
    pub project_index: usize,
    pub project_total: usize,
    pub run_num: i32,
}

/// Read-only state snapshot published by `bgi-core` via `watch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct UiSnapshot {
    pub task_state: TaskState,
    pub selected_window: Option<WindowCandidate>,
    #[serde(default)]
    pub available_windows: Arc<Vec<WindowCandidate>>,
    pub raw_input_active: bool,
    pub raw_input_error: Option<String>,
    pub last_raw_key: Option<String>,
    pub capturing_hotkey_for: Option<HotkeyAction>,
    pub active_path_file: Option<String>,
    #[serde(default)]
    pub paths: Arc<Vec<PathSummary>>,
    pub config: CoreConfig,
    pub preview_enabled: bool,
    #[serde(default)]
    pub capturer_active: bool,
    #[serde(default)]
    pub triggers_active: bool,
    #[serde(default)]
    pub trigger_leases: Vec<TriggerLeaseStatus>,
    #[serde(default)]
    pub capture_stats: CaptureStats,
    #[serde(default)]
    pub runtime_metrics: RuntimeMetricsSnapshot,
    pub cv_debug: CvDebugResult,
    #[serde(default)]
    pub last_task_report: Option<TaskReport>,
    #[serde(default)]
    pub last_salvage_preview_report: Option<SalvagePreviewReport>,
    #[serde(default)]
    pub script_groups: Arc<Vec<ScriptGroupSummary>>,
    #[serde(default)]
    pub script_group_progress: Option<ScriptGroupProgress>,
    #[serde(default)]
    pub fight_strategies: Arc<Vec<String>>,
    #[serde(default)]
    pub js_scripts: Arc<Vec<JsScriptSummary>>,
    #[serde(default)]
    pub invalid_js_scripts: Arc<Vec<InvalidJsScriptSummary>>,
    #[serde(default)]
    pub key_mouse_scripts: Arc<Vec<String>>,
    #[serde(default)]
    pub key_mouse_recording: bool,
    #[serde(default)]
    pub frame_recording: bool,
    #[serde(default)]
    pub frame_replaying: bool,
    #[serde(default)]
    pub active_script_name: Option<String>,
    #[serde(default)]
    pub domain_names: Arc<Vec<String>>,
    #[serde(default)]
    pub domain_catalog: Arc<Vec<DomainCatalogEntry>>,
    #[serde(default)]
    pub last_character_profile: Option<CharacterProfileSnapshot>,
    #[serde(default)]
    pub pip_active: bool,
    #[serde(default)]
    pub repo_catalog: RepoCatalogSnapshot,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RepoEntrySummary {
    pub rel_path: String,
    pub category: String,
    pub parent_folder: String,
    pub name: String,
    pub is_dir: bool,
    pub version: String,
    pub author: String,
    pub description: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub last_updated: String,
    pub has_update: bool,
    pub subscribed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RepoCatalogSnapshot {
    pub repo_ready: bool,
    pub repo_folder_name: String,
    pub repo_time: String,
    pub updating: bool,
    pub progress_text: String,
    #[serde(default)]
    pub entries: Arc<Vec<RepoEntrySummary>>,
    #[serde(default)]
    pub subscribed_paths: Arc<Vec<String>>,
    pub updatable_count: usize,
    #[serde(default)]
    pub entries_rev: u64,
    #[serde(default)]
    pub sub_rev: u64,
}

/// JS 脚本 `settings.json` 控件定义摘要（用于 UI 动态表单渲染）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct JsSettingControlSummary {
    pub name: String,
    pub control_type: String,
    pub label: String,
    #[serde(default)]
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub options: Vec<String>,
}

/// 独立 JS 脚本摘要（来自 `User/JsScript/<folder>/manifest.json`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct JsScriptSummary {
    pub folder_name: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub has_settings: bool,
    #[serde(default)]
    pub controls: Vec<JsSettingControlSummary>,
    #[serde(default)]
    pub user_settings: serde_json::Value,
}

/// JS 脚本扫描失败诊断条目（避免损坏的 manifest/settings 被静默吞掉）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct InvalidJsScriptSummary {
    pub folder_name: String,
    pub error: String,
}

/// 批量加入配置组的项目描述。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct BatchScriptGroupProject {
    pub project_type: String,
    pub folder_name: String,
    pub name: String,
    #[serde(default)]
    pub js_script_settings: Option<serde_json::Value>,
}

/// Separate image data plane (`ArcSwap` single-slot, newest frame wins).
#[derive(Debug, Clone)]
pub struct FramePreview {
    pub seq: u64,
    pub width: u32,
    pub height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub capture_ms: f32,
    pub rgba: Vec<u8>,
}
