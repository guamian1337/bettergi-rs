pub mod tasks;
pub use tasks::*;

use serde::{Deserialize, Serialize};

use crate::hotkey::{HotkeyAction, HotkeyBinding, ModifierMask};
use crate::task::{CaptureMode, TaskLimitsConfig};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AutoPickListMode {
    #[default]
    Whitelist,
    Blacklist,
}

impl AutoPickListMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Whitelist => "白名单模式",
            Self::Blacklist => "黑名单模式",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum AutoSkipOptionMode {
    Disabled,
    #[default]
    First,
    Last,
}

impl AutoSkipOptionMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Disabled => "不自动选择",
            Self::First => "优先第一项",
            Self::Last => "优先最后一项",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CoreConfig {
    pub capture_mode: CaptureMode,
    pub preferred_process: String,
    pub preview_fps: u32,
    #[serde(default)]
    pub capture_only_no_render: bool,
    pub pathing_dir: String,
    pub assets_dir: String,
    #[serde(default = "default_pathing_runs")]
    pub pathing_runs: u32,
    #[serde(default = "default_pathing_loop_delay")]
    pub pathing_loop_delay_ms: u64,
    #[serde(default)]
    pub pathing_wait_for_loading: bool,
    #[serde(default = "default_true")]
    pub pathing_auto_pick: bool,
    #[serde(default)]
    pub auto_pick_mode: AutoPickListMode,
    #[serde(default)]
    pub auto_pick_fuzzy: bool,
    #[serde(default = "default_auto_pick_key")]
    pub auto_pick_key: String,
    #[serde(default)]
    pub auto_pick_custom_words: String,
    #[serde(default = "default_true")]
    pub auto_pick_rec_only: bool,
    #[serde(default)]
    pub auto_skip: bool,
    #[serde(default = "default_true")]
    pub auto_skip_quick_advance: bool,
    #[serde(default = "default_auto_skip_interval")]
    pub auto_skip_interval_ms: u64,
    #[serde(default)]
    pub auto_skip_option_mode: AutoSkipOptionMode,
    #[serde(default = "default_auto_skip_option_delay")]
    pub auto_skip_option_delay_ms: u64,
    #[serde(default)]
    pub auto_skip_custom_options: String,
    #[serde(default = "default_true")]
    pub auto_skip_submit_goods: bool,
    #[serde(default)]
    pub auto_eat: bool,
    #[serde(default = "default_auto_eat_recover_cooldown")]
    pub auto_eat_recover_cooldown_ms: u64,
    #[serde(default = "default_auto_eat_revive_cooldown")]
    pub auto_eat_revive_cooldown_ms: u64,
    #[serde(default)]
    pub quick_teleport: bool,
    #[serde(default = "default_quick_teleport_list_delay")]
    pub quick_teleport_list_click_delay_ms: u64,
    #[serde(default = "default_quick_teleport_panel_delay")]
    pub quick_teleport_wait_panel_delay_ms: u64,
    #[serde(default)]
    pub quick_teleport_require_alt: bool,
    #[serde(default = "default_auto_fight_timeout")]
    pub auto_fight_timeout_secs: u64,
    #[serde(default)]
    pub auto_fight_strategy: String,
    #[serde(default)]
    pub auto_fight: AutoFightConfig,
    /// 全量结构化因果遥测 JSONL 录制开关（默认关闭；失败因果树黑匣子始终自动导出）。
    #[serde(default)]
    pub telemetry_jsonl_enabled: bool,
    /// 失去焦点时自动激活游戏窗口（对齐 C# OtherConfig.RestoreFocusOnLostEnabled，
    /// 默认 false = 软暂停等待切回）。
    #[serde(default)]
    pub restore_focus_on_lost: bool,
    #[serde(default = "default_auto_cook_interval")]
    pub auto_cook_interval_ms: u64,
    #[serde(default = "default_true")]
    pub auto_cook_stop_on_recover: bool,
    #[serde(default = "default_auto_cook_timeout")]
    pub auto_cook_timeout_ms: u64,
    /// 已弃用，保留字段仅用于平滑兼容旧配置文件反序列化（内部已统一为 0.5x 稀疏瓦片）。
    #[serde(default = "default_map_gray_mode")]
    pub map_gray_mode: String,
    /// 界面渲染模式："auto"=本地 GPU (`winit-skia`) / RDP 远程会话 CPU (`winit-skia-software`)（默认），
    /// "gpu"=强制 GPU (`winit-skia`)，"cpu"=强制 CPU 软件渲染 (`winit-skia-software`)。
    /// 环境变量 `SLINT_BACKEND` 优先级高于此配置，修改后需重启生效。
    #[serde(default = "default_ui_render_mode")]
    pub ui_render_mode: String,
    /// WGC 回读策略："auto"（默认低延迟 Sync），"sync"（始终同步 Map），
    /// "pingpong"（始终 2 槽位双缓冲 ping-pong）。即时生效。
    #[serde(default = "default_wgc_readback_mode")]
    pub wgc_readback_mode: String,
    /// 截图调度模式："poll"（默认 20Hz 定时轮询，兼容全部后端），
    /// "event"（WGC `FrameArrived` -> `tokio::sync::watch` 异步唤醒 + `ArcSwap` 共享最新帧，
    /// 非 WGC 或回放模式自动回退 `poll`）。即时生效。
    #[serde(default = "default_capture_delivery_mode")]
    pub capture_delivery_mode: String,
    /// OCR 推理后端："ort"（ONNX Runtime，默认）或 "opencv_dnn"（OpenCV 5.1 DNN CPU 图引擎）。即时生效。
    #[serde(default = "default_ocr_backend")]
    pub ocr_backend: String,
    /// 传送引擎："legacy"（默认传送，已修复）或 "gemini"（基米传送 / GeminiTeleport）。即时生效。
    #[serde(default = "default_teleport_mode")]
    pub teleport_mode: String,
    /// 基米传送操作延时倍率（范围 [0.2, 3.0]，默认 1.0）。即时生效。
    #[serde(default = "default_gemini_tp_delay_scale")]
    pub gemini_tp_op_delay_scale: f32,
    /// 基米传送识别延时倍率（范围 [0.2, 3.0]，默认 1.0）。即时生效。
    #[serde(default = "default_gemini_tp_delay_scale")]
    pub gemini_tp_recog_delay_scale: f32,
    /// 大地图滚轮缩放每格间隔（毫秒，范围 [0, 50]，默认 15ms 对齐 C# 原版）。即时生效。
    #[serde(default = "default_map_zoom_wheel_interval_ms")]
    pub map_zoom_wheel_interval_ms: u64,
    /// OpenCV 并行线程数：0=系统默认（自动），1=禁用并行线程池（单线程顺序执行，降低 ConcRT 自旋开销），
    /// 2/4 或其他正整数=指定线程数（上限 64）。`cv::setNumThreads` 非线程安全，修改后需重启生效。
    #[serde(default)]
    pub opencv_threads: i32,
    #[serde(default)]
    pub enable_e_skill_classify: bool,
    #[serde(default)]
    pub task_limits: TaskLimitsConfig,
    #[serde(default = "default_true")]
    pub fishing_dry_run: bool,
    #[serde(default)]
    pub auto_fishing_trigger: bool,
    #[serde(default)]
    pub skill_cd: SkillCdConfig,
    #[serde(default)]
    pub macro_cfg: MacroConfig,
    #[serde(default)]
    pub auto_domain: AutoDomainConfig,
    #[serde(default)]
    pub auto_ley_line: AutoLeyLineConfig,
    #[serde(default)]
    pub auto_music: AutoMusicGameConfig,
    #[serde(default)]
    pub auto_boss: AutoBossConfig,
    #[serde(default)]
    pub auto_stygian: AutoStygianConfig,
    #[serde(default)]
    pub redeem_codes: UseRedeemCodeConfig,
    #[serde(default)]
    pub one_dragon: OneDragonConfig,
    #[serde(default)]
    pub map_mask: MapMaskConfig,
    #[serde(default)]
    pub html_mask: HtmlMaskConfig,
    #[serde(default)]
    pub pip_enabled: bool,
    #[serde(default = "default_true")]
    pub dark_theme: bool,
    #[serde(default)]
    pub window_x: Option<i32>,
    #[serde(default)]
    pub window_y: Option<i32>,
    #[serde(default)]
    pub window_width: Option<u32>,
    #[serde(default)]
    pub window_height: Option<u32>,
    #[serde(default)]
    pub notification: NotificationConfig,
    #[serde(default)]
    pub script_repo: ScriptRepoConfig,
    #[serde(default)]
    pub genshin_start: GenshinStartConfig,
    pub hotkeys: Vec<HotkeyBinding>,
}

pub(crate) fn default_true() -> bool {
    true
}

fn default_auto_pick_key() -> String {
    "F".to_string()
}

fn default_auto_skip_interval() -> u64 {
    200
}

fn default_auto_skip_option_delay() -> u64 {
    300
}

fn default_auto_eat_recover_cooldown() -> u64 {
    1000
}

fn default_auto_eat_revive_cooldown() -> u64 {
    2000
}

fn default_quick_teleport_list_delay() -> u64 {
    150
}

fn default_quick_teleport_panel_delay() -> u64 {
    120
}

fn default_auto_fight_timeout() -> u64 {
    120
}

pub(crate) fn default_fishing_timeout() -> u64 {
    // C# `AutoFishingConfig.WholeProcessTimeoutSeconds` default = 300.
    300_000
}

pub(crate) fn default_mining_max_shots() -> u8 {
    3
}

pub(crate) fn default_mining_timeout() -> u64 {
    180_000
}

fn default_pathing_runs() -> u32 {
    1
}

fn default_pathing_loop_delay() -> u64 {
    1000
}

fn default_auto_cook_interval() -> u64 {
    10
}

fn default_auto_cook_timeout() -> u64 {
    120_000
}

fn default_map_gray_mode() -> String {
    "sparse".to_string()
}

fn default_ui_render_mode() -> String {
    "auto".to_string()
}

fn default_wgc_readback_mode() -> String {
    "auto".to_string()
}

fn default_capture_delivery_mode() -> String {
    "poll".to_string()
}

fn default_ocr_backend() -> String {
    "ort".to_string()
}

fn default_teleport_mode() -> String {
    "legacy".to_string()
}

fn default_gemini_tp_delay_scale() -> f32 {
    1.0
}

fn default_map_zoom_wheel_interval_ms() -> u64 {
    15
}

impl Default for CoreConfig {
    fn default() -> Self {
        Self {
            capture_mode: CaptureMode::BitBlt,
            preferred_process: "YuanShen.exe".to_string(),
            preview_fps: 10,
            capture_only_no_render: false,
            pathing_dir: String::new(),
            assets_dir: String::new(),
            pathing_runs: 1,
            pathing_loop_delay_ms: 1000,
            pathing_wait_for_loading: false,
            pathing_auto_pick: true,
            auto_pick_mode: AutoPickListMode::Whitelist,
            auto_pick_fuzzy: false,
            auto_pick_key: default_auto_pick_key(),
            auto_pick_custom_words: String::new(),
            auto_pick_rec_only: true,
            auto_skip: false,
            auto_skip_quick_advance: true,
            auto_skip_interval_ms: default_auto_skip_interval(),
            auto_skip_option_mode: AutoSkipOptionMode::First,
            auto_skip_option_delay_ms: default_auto_skip_option_delay(),
            auto_skip_custom_options: String::new(),
            auto_skip_submit_goods: true,
            auto_eat: false,
            auto_eat_recover_cooldown_ms: default_auto_eat_recover_cooldown(),
            auto_eat_revive_cooldown_ms: default_auto_eat_revive_cooldown(),
            quick_teleport: false,
            quick_teleport_list_click_delay_ms: default_quick_teleport_list_delay(),
            quick_teleport_wait_panel_delay_ms: default_quick_teleport_panel_delay(),
            quick_teleport_require_alt: false,
            auto_fight_timeout_secs: default_auto_fight_timeout(),
            auto_fight_strategy: String::new(),
            auto_fight: AutoFightConfig::default(),
            telemetry_jsonl_enabled: false,
            restore_focus_on_lost: false,
            auto_cook_interval_ms: default_auto_cook_interval(),
            auto_cook_stop_on_recover: true,
            auto_cook_timeout_ms: default_auto_cook_timeout(),
            map_gray_mode: default_map_gray_mode(),
            ui_render_mode: "auto".to_string(),
            wgc_readback_mode: "auto".to_string(),
            capture_delivery_mode: default_capture_delivery_mode(),
            ocr_backend: default_ocr_backend(),
            teleport_mode: default_teleport_mode(),
            gemini_tp_op_delay_scale: default_gemini_tp_delay_scale(),
            gemini_tp_recog_delay_scale: default_gemini_tp_delay_scale(),
            map_zoom_wheel_interval_ms: default_map_zoom_wheel_interval_ms(),
            opencv_threads: 0,
            enable_e_skill_classify: false,
            task_limits: TaskLimitsConfig::default(),
            fishing_dry_run: true,
            auto_fishing_trigger: false,
            skill_cd: SkillCdConfig::default(),
            macro_cfg: MacroConfig::default(),
            auto_domain: AutoDomainConfig::default(),
            auto_ley_line: AutoLeyLineConfig::default(),
            auto_music: AutoMusicGameConfig::default(),
            auto_boss: AutoBossConfig::default(),
            auto_stygian: AutoStygianConfig::default(),
            redeem_codes: UseRedeemCodeConfig::default(),
            one_dragon: OneDragonConfig::default(),
            map_mask: MapMaskConfig::default(),
            html_mask: HtmlMaskConfig::default(),
            pip_enabled: false,
            dark_theme: true,
            window_x: None,
            window_y: None,
            window_width: None,
            window_height: None,
            notification: NotificationConfig::default(),
            script_repo: ScriptRepoConfig::default(),
            genshin_start: GenshinStartConfig::default(),
            hotkeys: Self::default_hotkeys(),
        }
    }
}

impl CoreConfig {
    pub fn default_hotkeys() -> Vec<HotkeyBinding> {
        vec![
            HotkeyBinding {
                action: HotkeyAction::StartStopPathing,
                vk: 0x77, // F8
                modifiers: ModifierMask::default(),
            },
            HotkeyBinding {
                action: HotkeyAction::EmergencyStop,
                vk: 0x78, // F9
                modifiers: ModifierMask::default(),
            },
            HotkeyBinding {
                action: HotkeyAction::TogglePreview,
                vk: 0x79, // F10
                modifiers: ModifierMask::default(),
            },
            HotkeyBinding {
                action: HotkeyAction::TestPing,
                vk: 0x50, // Ctrl+Shift+P
                modifiers: ModifierMask {
                    ctrl: true,
                    shift: true,
                    ..Default::default()
                },
            },
        ]
    }

    pub fn default_hotkey_for(action: HotkeyAction) -> Option<HotkeyBinding> {
        Self::default_hotkeys()
            .into_iter()
            .find(|b| b.action == action)
    }
}
