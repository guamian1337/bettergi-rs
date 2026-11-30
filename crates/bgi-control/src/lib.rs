use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot, watch};

/// Capture backend mode exposed cleanly in settings and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum CaptureMode {
    #[default]
    BitBlt,
    Wgc,
    DwmSharedSurface,
}

impl CaptureMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::BitBlt => "BitBlt",
            Self::Wgc => "WGC (自研双缓冲)",
            Self::DwmSharedSurface => "DwmSharedSurface (无WGC)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskOutcome {
    Success,
    Partial,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReport {
    pub task_id: u64,
    pub task_name: String,
    pub outcome: TaskOutcome,
    pub runs_completed: u32,
    pub runs_requested: u32,
    pub current_index: Option<usize>,
    pub total_points: usize,
    pub failure: Option<String>,
    pub stage: String,
    pub elapsed_ms: u64,
}

/// Logical task state tracked by core and rendered in UI snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TaskState {
    #[default]
    Idle,
    Previewing,
    Pathing {
        task_id: u64,
        task_name: String,
        current_index: usize,
        total_points: usize,
    },
    Cooking {
        task_id: u64,
        task_name: String,
    },
    ClaimingRewards {
        task_id: u64,
        task_name: String,
    },
    OpeningChest {
        task_id: u64,
        task_name: String,
    },
    AutoWood {
        task_id: u64,
        task_name: String,
    },
    OneKeyExpedition {
        task_id: u64,
        task_name: String,
    },
    SalvagePreview {
        task_id: u64,
        task_name: String,
    },
    Fishing {
        task_id: u64,
        task_name: String,
    },
    Mining {
        task_id: u64,
        task_name: String,
    },
    Fighting {
        task_id: u64,
        task_name: String,
    },
    Stopping {
        task_id: u64,
        task_name: String,
        current_index: usize,
        total_points: usize,
    },
    Error(String),
}

impl TaskState {
    pub fn is_task_active(&self) -> bool {
        matches!(
            self,
            Self::Pathing { .. }
                | Self::Cooking { .. }
                | Self::ClaimingRewards { .. }
                | Self::OpeningChest { .. }
                | Self::AutoWood { .. }
                | Self::OneKeyExpedition { .. }
                | Self::SalvagePreview { .. }
                | Self::Fishing { .. }
                | Self::Mining { .. }
                | Self::Fighting { .. }
                | Self::Stopping { .. }
        )
    }
}

/// Supported global hotkey actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HotkeyAction {
    StartStopPathing,
    EmergencyStop,
    TogglePreview,
    TestPing,
}

impl HotkeyAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StartStopPathing => "启动 / 停止基础寻路",
            Self::EmergencyStop => "全局急停 (释放按键)",
            Self::TogglePreview => "开关抓图预览",
            Self::TestPing => "热键测试信号",
        }
    }
}

/// Physical modifier keys tracked by `RawInputHub`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ModifierMask {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

impl ModifierMask {
    pub fn format_prefix(self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        parts.join("+")
    }
}

/// Format a human-readable Win32 virtual-key + modifier string.
pub fn format_hotkey(modifiers: ModifierMask, vk: u16) -> String {
    let key_name = vk_name(vk);
    let prefix = modifiers.format_prefix();
    if prefix.is_empty() {
        key_name
    } else {
        format!("{prefix}+{key_name}")
    }
}

/// Minimal readable Win32 virtual key naming table.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0 => "未绑定".to_string(),
        0x08 => "Backspace".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x13 => "Pause".to_string(),
        0x1B => "Esc".to_string(),
        0x20 => "Space".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x30..=0x39 => format!("{}", (vk as u8) as char),
        0x41..=0x5A => format!("{}", (vk as u8) as char),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0xA0 => "LShift".to_string(),
        0xA1 => "RShift".to_string(),
        0xA2 => "LCtrl".to_string(),
        0xA3 => "RCtrl".to_string(),
        0xA4 => "LAlt".to_string(),
        0xA5 => "RAlt".to_string(),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xDE => "'".to_string(),
        _ => format!("VK(0x{vk:02X})"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub action: HotkeyAction,
    pub vk: u16,
    pub modifiers: ModifierMask,
}

impl HotkeyBinding {
    pub fn display_combo(&self) -> String {
        format_hotkey(self.modifiers, self.vk)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCandidate {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSummary {
    pub name: String,
    pub file_path: String,
    pub waypoint_count: usize,
    pub supported_count: usize,
    pub skipped_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLimitsConfig {
    pub reward_claim_max_clicks: usize,
    pub reward_claim_timeout_ms: u64,
    pub auto_open_chest_timeout_ms: u64,
    pub auto_open_chest_target_lost_timeout_ms: u64,
    pub auto_open_chest_verify_timeout_ms: u64,
    pub auto_wood_total_timeout_ms: u64,
    pub auto_wood_gain_timeout_ms: u64,
    pub auto_wood_login_timeout_ms: u64,
    pub auto_wood_menu_timeout_ms: u64,
    pub auto_wood_logout_confirm_timeout_ms: u64,
    pub auto_wood_empty_ocr_limit: u8,
    #[serde(default = "default_fishing_timeout")]
    pub fishing_total_timeout_ms: u64,
    #[serde(default = "default_mining_max_shots")]
    pub mining_max_shots: u8,
    #[serde(default = "default_mining_timeout")]
    pub mining_total_timeout_ms: u64,
}

impl Default for TaskLimitsConfig {
    fn default() -> Self {
        Self {
            reward_claim_max_clicks: 30,
            reward_claim_timeout_ms: 30_000,
            auto_open_chest_timeout_ms: 60_000,
            auto_open_chest_target_lost_timeout_ms: 1500,
            auto_open_chest_verify_timeout_ms: 2000,
            auto_wood_total_timeout_ms: 120_000,
            auto_wood_gain_timeout_ms: 30_000,
            auto_wood_login_timeout_ms: 90_000,
            auto_wood_menu_timeout_ms: 10_000,
            auto_wood_logout_confirm_timeout_ms: 15_000,
            auto_wood_empty_ocr_limit: 3,
            fishing_total_timeout_ms: default_fishing_timeout(),
            mining_max_shots: default_mining_max_shots(),
            mining_total_timeout_ms: default_mining_timeout(),
        }
    }
}

impl TaskLimitsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.reward_claim_max_clicks) {
            return Err("单页领取点击上限必须在 1..=100".into());
        }
        for (name, value, min, max) in [
            ("领取总超时", self.reward_claim_timeout_ms, 1000, 600_000),
            (
                "开箱总超时",
                self.auto_open_chest_timeout_ms,
                1000,
                3_600_000,
            ),
            (
                "开箱目标丢失超时",
                self.auto_open_chest_target_lost_timeout_ms,
                500,
                10_000,
            ),
            (
                "开箱验证超时",
                self.auto_open_chest_verify_timeout_ms,
                500,
                30_000,
            ),
            (
                "砍树总超时",
                self.auto_wood_total_timeout_ms,
                1000,
                3_600_000,
            ),
            (
                "砍树收益超时",
                self.auto_wood_gain_timeout_ms,
                1000,
                600_000,
            ),
            (
                "砍树登录超时",
                self.auto_wood_login_timeout_ms,
                1000,
                600_000,
            ),
            ("砍树菜单超时", self.auto_wood_menu_timeout_ms, 1000, 60_000),
            (
                "砍树退出确认超时",
                self.auto_wood_logout_confirm_timeout_ms,
                1000,
                60_000,
            ),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("{name}必须在 {min}..={max} ms"));
            }
        }
        if !(1..=10).contains(&self.auto_wood_empty_ocr_limit) {
            return Err("砍树空 OCR 上限必须在 1..=10".into());
        }
        if !(1000..=3_600_000).contains(&self.fishing_total_timeout_ms) {
            return Err("钓鱼总超时必须在 1000..=3600000 ms".into());
        }
        if !(1..=20).contains(&self.mining_max_shots) {
            return Err("采矿射击次数上限必须在 1..=20".into());
        }
        if !(1000..=3_600_000).contains(&self.mining_total_timeout_ms) {
            return Err("采矿总超时必须在 1000..=3600000 ms".into());
        }
        Ok(())
    }
}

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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    /// 小地图精匹配灰度图缓存模式："lazy"=按需解码+LRU(3)（默认，省 ~430MB），
    /// "resident"=全量常驻（原版行为）。可用环境变量 BGI_MAP_GRAY_MODE 临时覆盖。
    #[serde(default = "default_map_gray_mode")]
    pub map_gray_mode: String,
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
    #[serde(default)]
    pub notification: NotificationConfig,
    pub hotkeys: Vec<HotkeyBinding>,
}

/// 自动秘境配置（对齐 C# `AutoDomainConfig` / `AutoDomainParam`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoDomainConfig {
    pub domain_name: String,
    pub rounds: u32,
    pub party_name: String,
    pub strategy: String,
    pub prefer_condensed: bool,
    pub auto_salvage: bool,
    pub salvage_max_star: u8,
}

impl Default for AutoDomainConfig {
    fn default() -> Self {
        Self {
            domain_name: String::new(),
            rounds: 5,
            party_name: String::new(),
            strategy: String::new(),
            prefer_condensed: true,
            auto_salvage: false,
            salvage_max_star: 4,
        }
    }
}

/// 自动地脉花配置（对齐 C# `AutoLeyLineOutcropConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoLeyLineConfig {
    pub country: String,
    pub ley_line_type: String,
    pub count: u32,
    pub strategy: String,
    pub timeout_secs: u64,
    pub prefer_condensed: bool,
}

impl Default for AutoLeyLineConfig {
    fn default() -> Self {
        Self {
            country: "蒙德".to_string(),
            ley_line_type: "启示之花".to_string(),
            count: 4,
            strategy: String::new(),
            timeout_secs: 120,
            prefer_condensed: true,
        }
    }
}

/// 自动音游配置（对齐 C# `AutoMusicGameConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoMusicGameConfig {
    pub use_capture_pipeline: bool,
    pub hold_min_ms: u64,
}

impl Default for AutoMusicGameConfig {
    fn default() -> Self {
        Self {
            use_capture_pipeline: true,
            hold_min_ms: 80,
        }
    }
}

/// 自动首领讨伐配置（对齐 C# `AutoBossConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoBossConfig {
    pub country: String,
    pub boss_name: String,
    pub strategy: String,
    pub rounds: u32,
    pub specify_run_count: bool,
    pub return_to_statue_after_each: bool,
}

impl Default for AutoBossConfig {
    fn default() -> Self {
        Self {
            country: "蒙德".to_string(),
            boss_name: "急冻树".to_string(),
            strategy: String::new(),
            rounds: 2,
            specify_run_count: true,
            return_to_statue_after_each: false,
        }
    }
}

/// 幽境危战配置（对齐 C# `AutoStygianOnslaughtConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoStygianConfig {
    pub strategy: String,
    pub rounds: u32,
    pub prefer_condensed: bool,
}

impl Default for AutoStygianConfig {
    fn default() -> Self {
        Self {
            strategy: String::new(),
            rounds: 3,
            prefer_condensed: true,
        }
    }
}

/// 兑换码批量使用配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UseRedeemCodeConfig {
    pub codes_text: String,
}

/// 一条龙内置步骤种类。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OneDragonStepKind {
    ClaimMail,
    CraftCondensedResin,
    Expedition,
    AutoDomain,
    AutoBoss,
    AutoStygian,
    AutoLeyLine,
    ClaimDailyRewards,
    SereniteaPot,
    ScriptGroup(String),
}

impl OneDragonStepKind {
    pub fn default_name(&self) -> String {
        match self {
            Self::ClaimMail => "领取邮件".to_string(),
            Self::CraftCondensedResin => "合成浓缩树脂".to_string(),
            Self::Expedition => "探索派遣".to_string(),
            Self::AutoDomain => "自动秘境".to_string(),
            Self::AutoBoss => "自动首领讨伐".to_string(),
            Self::AutoStygian => "幽境危战".to_string(),
            Self::AutoLeyLine => "自动地脉花".to_string(),
            Self::ClaimDailyRewards => "领取每日奖励".to_string(),
            Self::SereniteaPot => "尘歌壶领宝钱".to_string(),
            Self::ScriptGroup(group) => format!("配置组：{group}"),
        }
    }
}

/// 一条龙单个步骤配置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OneDragonStepItem {
    pub id: String,
    pub name: String,
    pub kind: OneDragonStepKind,
    pub enabled: bool,
}

/// 一条龙调度总配置（对齐 C# `OneDragonFlowConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct OneDragonConfig {
    pub profile_name: String,
    pub steps: Vec<OneDragonStepItem>,
    pub resume_from_id: String,
    pub notify_on_complete: bool,
}

impl Default for OneDragonConfig {
    fn default() -> Self {
        let defaults = [
            ("mail", OneDragonStepKind::ClaimMail, true),
            ("condensed", OneDragonStepKind::CraftCondensedResin, true),
            ("expedition", OneDragonStepKind::Expedition, true),
            ("domain", OneDragonStepKind::AutoDomain, false),
            ("boss", OneDragonStepKind::AutoBoss, false),
            ("stygian", OneDragonStepKind::AutoStygian, false),
            ("leyline", OneDragonStepKind::AutoLeyLine, false),
            ("daily", OneDragonStepKind::ClaimDailyRewards, true),
            ("pot", OneDragonStepKind::SereniteaPot, true),
        ];
        Self {
            profile_name: "默认日常".to_string(),
            steps: defaults
                .into_iter()
                .map(|(id, kind, enabled)| OneDragonStepItem {
                    id: id.to_string(),
                    name: kind.default_name(),
                    kind,
                    enabled,
                })
                .collect(),
            resume_from_id: String::new(),
            notify_on_complete: true,
        }
    }
}

/// 地图点位遮罩配置（对齐 C# `MapMaskConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MapMaskConfig {
    pub enabled: bool,
    pub show_waypoints: bool,
    pub show_domains: bool,
    pub custom_markers_json: String,
}

impl Default for MapMaskConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            show_waypoints: true,
            show_domains: true,
            custom_markers_json: String::new(),
        }
    }
}

/// 自定义 HTML/文本 HUD 遮罩配置（对齐 C# `MaskWindowConfig.CustomHtmlMask*`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HtmlMaskConfig {
    pub enabled: bool,
    pub click_through: bool,
    pub template_text: String,
}

impl Default for HtmlMaskConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            click_through: true,
            template_text: "<div class=\"panel\">BetterGI 遮罩就绪</div>".to_string(),
        }
    }
}

/// 角色养成面板 OCR 快照（CharacterDevelopment / FarmingPlan）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CharacterProfileSnapshot {
    pub captured_at: String,
    pub summary: String,
    pub details: Vec<String>,
}

/// 快捷宏与分解参数配置（对齐 C# `MacroConfig` / `AutoArtifactSalvageConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacroConfig {
    pub enhance_wait_delay_ms: u64,
    pub turn_around_mouse_dx: i32,
    pub salvage_max_star: u8,
}

impl Default for MacroConfig {
    fn default() -> Self {
        Self {
            enhance_wait_delay_ms: 100,
            turn_around_mouse_dx: 200,
            salvage_max_star: 4,
        }
    }
}

/// 后台角色技能 CD 悬浮提示配置（对齐 C# `SkillCdConfig`）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillCdConfig {
    pub enabled: bool,
    pub trigger_on_skill_use: bool,
    pub hide_when_zero: bool,
    pub px: f32,
    pub py: f32,
    pub gap: f32,
    pub scale: f32,
    /// 自定义角色 CD 覆盖（每行或逗号分隔，如 `钟离:12,纳西妲:5`）。
    pub custom_cd_rules: String,
}

impl Default for SkillCdConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            trigger_on_skill_use: false,
            hide_when_zero: false,
            px: 1520.0,
            py: 245.0,
            gap: 91.2,
            scale: 1.0,
            custom_cd_rules: String::new(),
        }
    }
}

impl Eq for SkillCdConfig {}

/// 外部消息推送、JS HTTP 权限与服务器时区配置（对齐 C# `NotificationConfig` / `OtherConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NotificationConfig {
    pub allow_js_http: bool,
    pub js_notification_enabled: bool,
    /// 服务器相对 UTC 偏移（分钟）；默认 480（UTC+8 亚/国服），美服 -300，欧服 +60。
    pub server_time_offset_minutes: i32,
    pub include_task_events: bool,

    pub webhook_enabled: bool,
    pub webhook_endpoint: String,
    pub webhook_send_to: String,

    pub discord_enabled: bool,
    pub discord_webhook_url: String,
    pub discord_username: String,

    pub telegram_enabled: bool,
    pub telegram_bot_token: String,
    pub telegram_chat_id: String,
    pub telegram_api_base_url: String,

    pub feishu_enabled: bool,
    pub feishu_webhook_url: String,

    pub workweixin_enabled: bool,
    pub workweixin_webhook_url: String,

    pub dingding_enabled: bool,
    pub dingding_webhook_url: String,
    pub dingding_secret: String,

    pub serverchan_enabled: bool,
    pub serverchan_send_key: String,

    pub bark_enabled: bool,
    pub bark_api_endpoint: String,
    pub bark_device_keys: String,
    pub bark_group: String,
    pub bark_sound: String,

    pub onebot_enabled: bool,
    pub onebot_endpoint: String,
    pub onebot_user_id: String,
    pub onebot_group_id: String,
    pub onebot_token: String,

    pub gotify_enabled: bool,
    pub gotify_url: String,
    pub gotify_app_token: String,
    pub gotify_priority: i32,

    pub meow_enabled: bool,
    pub meow_nickname: String,
    pub meow_title: String,

    pub xxtui_enabled: bool,
    pub xxtui_api_key: String,
    pub xxtui_channels: String,
    pub xxtui_from: String,
}

impl Default for NotificationConfig {
    fn default() -> Self {
        Self {
            allow_js_http: false,
            js_notification_enabled: false,
            server_time_offset_minutes: 480,
            include_task_events: true,
            webhook_enabled: false,
            webhook_endpoint: String::new(),
            webhook_send_to: String::new(),
            discord_enabled: false,
            discord_webhook_url: String::new(),
            discord_username: "BetterGI·更好的原神".to_string(),
            telegram_enabled: false,
            telegram_bot_token: String::new(),
            telegram_chat_id: String::new(),
            telegram_api_base_url: String::new(),
            feishu_enabled: false,
            feishu_webhook_url: String::new(),
            workweixin_enabled: false,
            workweixin_webhook_url: String::new(),
            dingding_enabled: false,
            dingding_webhook_url: String::new(),
            dingding_secret: String::new(),
            serverchan_enabled: false,
            serverchan_send_key: String::new(),
            bark_enabled: false,
            bark_api_endpoint: String::new(),
            bark_device_keys: String::new(),
            bark_group: "default".to_string(),
            bark_sound: "minuet".to_string(),
            onebot_enabled: false,
            onebot_endpoint: String::new(),
            onebot_user_id: String::new(),
            onebot_group_id: String::new(),
            onebot_token: String::new(),
            gotify_enabled: false,
            gotify_url: String::new(),
            gotify_app_token: String::new(),
            gotify_priority: 3,
            meow_enabled: false,
            meow_nickname: String::new(),
            meow_title: String::new(),
            xxtui_enabled: false,
            xxtui_api_key: String::new(),
            xxtui_channels: "WX_MP".to_string(),
            xxtui_from: "Better原神".to_string(),
        }
    }
}

fn default_true() -> bool {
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

fn default_fishing_timeout() -> u64 {
    // C# `AutoFishingConfig.WholeProcessTimeoutSeconds` default = 300.
    300_000
}

fn default_mining_max_shots() -> u8 {
    3
}

fn default_mining_timeout() -> u64 {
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
    "lazy".to_string()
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
            restore_focus_on_lost: false,
            auto_cook_interval_ms: default_auto_cook_interval(),
            auto_cook_stop_on_recover: true,
            auto_cook_timeout_ms: default_auto_cook_timeout(),
            map_gray_mode: "lazy".to_string(),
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
            notification: NotificationConfig::default(),
            hotkeys: vec![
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
            ],
        }
    }
}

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
    pub available_windows: Vec<WindowCandidate>,
    pub raw_input_active: bool,
    pub raw_input_error: Option<String>,
    pub last_raw_key: Option<String>,
    pub capturing_hotkey_for: Option<HotkeyAction>,
    pub active_path_file: Option<String>,
    pub paths: Vec<PathSummary>,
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
    pub script_groups: Vec<ScriptGroupSummary>,
    #[serde(default)]
    pub script_group_progress: Option<ScriptGroupProgress>,
    #[serde(default)]
    pub fight_strategies: Vec<String>,
    #[serde(default)]
    pub js_scripts: Vec<JsScriptSummary>,
    #[serde(default)]
    pub invalid_js_scripts: Vec<InvalidJsScriptSummary>,
    #[serde(default)]
    pub key_mouse_scripts: Vec<String>,
    #[serde(default)]
    pub key_mouse_recording: bool,
    #[serde(default)]
    pub active_script_name: Option<String>,
    #[serde(default)]
    pub domain_names: Vec<String>,
    #[serde(default)]
    pub last_character_profile: Option<CharacterProfileSnapshot>,
    #[serde(default)]
    pub pip_active: bool,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warn => 2,
            Self::Error => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub timestamp: String,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
}

/// Events sent over bounded mpsc from core to UI (`try_send` on core side).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreEvent {
    Log(LogEntry),
    HotkeyTriggered {
        action: HotkeyAction,
        combo: String,
    },
    RawKeyObserved {
        vk: u16,
        scan_code: u16,
        extended: bool,
        pressed: bool,
        combo: String,
    },
}

/// Commands sent from UI/Tray to core with optional completion receipt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreCommand {
    RefreshWindows,
    SelectWindow {
        hwnd: Option<isize>,
    },
    SetCaptureMode(CaptureMode),
    SetCapturerActive(bool),
    SetPreviewEnabled(bool),
    SetCaptureNoRender(bool),
    SetPreviewFps(u32),
    CaptureSingleFrame,
    StartFrameRecording(String),
    StopFrameRecording,
    StartFrameReplay(String),
    StopFrameReplay,
    SetPathingDir(String),
    BrowsePathingDir,
    OpenPathingDir,
    BrowseImportPathingFiles,
    ImportPathingFiles {
        paths: Vec<String>,
    },
    SetPathingRuns(u32),
    SetPathingLoopDelayMs(u64),
    SetPathingWaitForLoading(bool),
    SetPathingAutoPick(bool),
    SetAutoPickOptions {
        mode: AutoPickListMode,
        fuzzy: bool,
        key: String,
        custom_words: String,
        #[serde(default = "default_true")]
        rec_only: bool,
    },
    SetAutoSkipEnabled(bool),
    SetAutoSkipOptions {
        quick_advance: bool,
        interval_ms: u64,
        option_mode: AutoSkipOptionMode,
        option_delay_ms: u64,
        custom_options: String,
        submit_goods: bool,
    },
    SetAutoEatEnabled(bool),
    SetAutoEatOptions {
        recover_cooldown_ms: u64,
        revive_cooldown_ms: u64,
    },
    SetQuickTeleportEnabled(bool),
    SetQuickTeleportOptions {
        list_click_delay_ms: u64,
        wait_panel_delay_ms: u64,
        require_alt: bool,
    },
    RefreshFightStrategies,
    StartAutoFight {
        strategy: String,
        timeout_secs: u64,
    },
    SetAutoCookIntervalMs(u64),
    SetAutoCookStopOnRecover(bool),
    SetAutoCookTimeoutMs(u64),
    SetTaskLimits(TaskLimitsConfig),
    SetAssetsDir(String),
    RefreshPaths,
    SelectPath {
        file_path: String,
    },
    ProbeMiniMapCv,
    ProbeBigMapSift,
    ProbeOcrScreen,
    ProbeWeaponDetails,
    ProbeTalentDetails,
    ProbeCharacterAttributes,
    ProbeRewardResultCards,
    ProbeExpeditionStatus,
    ProbeMining,
    StartMining,
    BeginHotkeyCapture(Option<HotkeyAction>),
    UpdateHotkey(HotkeyBinding),
    TestInputKey {
        vk: u16,
    },
    StartBasicPathing,
    StartAutoCook,
    ClaimCurrentPageRewards,
    ClaimVisiblePageRewards,
    OpenCurrentChest,
    StartAutoWood {
        verify_gain: bool,
    },
    StartOneKeyExpedition,
    StartArtifactSalvagePreview,
    StartFishing {
        dry_run: bool,
    },
    SetFishingDryRun(bool),
    SetAutoFishingTriggerEnabled(bool),
    SetSkillCdConfig(SkillCdConfig),
    RefreshJsScripts,
    OpenJsScriptDir,
    BrowseImportJsScriptDir,
    ImportJsScriptDirs {
        paths: Vec<String>,
    },
    SaveJsStandaloneSettings {
        folder_name: String,
        settings: serde_json::Value,
    },
    StartJsScript {
        folder_name: String,
    },
    StopActiveScript,
    StartKeyMouseScript {
        name: String,
    },
    StartQuickSereniteaPot,
    StartQuickBuy,
    StartQuickForge,
    RunQuickEnhanceArtifact,
    RunTurnAroundMacro,
    StartArtifactSalvageExecute {
        max_star: u8,
    },
    StartContinuousFishing {
        dry_run: bool,
    },
    StartKeyMouseRecording,
    StopKeyMouseRecording {
        name: Option<String>,
    },
    SetMacroConfig(MacroConfig),
    SetAutoDomainConfig(AutoDomainConfig),
    StartAutoDomain(AutoDomainConfig),
    SetAutoLeyLineConfig(AutoLeyLineConfig),
    StartAutoLeyLineOutcrop(AutoLeyLineConfig),
    SetAutoMusicGameConfig(AutoMusicGameConfig),
    StartAutoMusicGame(AutoMusicGameConfig),
    SetAutoBossConfig(AutoBossConfig),
    StartAutoBoss(AutoBossConfig),
    SetAutoStygianConfig(AutoStygianConfig),
    StartAutoStygian(AutoStygianConfig),
    SetUseRedeemCodeConfig(UseRedeemCodeConfig),
    StartUseRedeemCode(UseRedeemCodeConfig),
    SetOneDragonConfig(OneDragonConfig),
    StartOneDragon(OneDragonConfig),
    ProbeCharacterProfile,
    SetMapMaskConfig(MapMaskConfig),
    SetHtmlMaskConfig(HtmlMaskConfig),
    SetPictureInPictureEnabled(bool),
    /// 配置组：刷新列表（从 User/ScriptGroup 重新加载）。
    RefreshScriptGroups,
    /// 配置组：按名称启动，可选从断点项目索引开始。
    StartScriptGroup {
        name: String,
        from_index: Option<i32>,
    },
    /// 配置组：停止并保留断点。
    StopScriptGroup,
    /// 配置组：新建空组。
    CreateScriptGroup {
        name: String,
    },
    /// 配置组：删除组（同时删除其 JSON 文件）。
    DeleteScriptGroup {
        name: String,
    },
    /// 配置组：重命名组。
    RenameScriptGroup {
        old_name: String,
        new_name: String,
    },
    /// 配置组：复制组。
    DuplicateScriptGroup {
        source_name: String,
        new_name: String,
    },
    /// 配置组：新增一个项目。
    AddScriptGroupProject {
        group: String,
        project_type: String,
        folder_name: String,
        name: String,
    },
    /// 配置组：批量新增多个项目。
    BatchAddScriptGroupProjects {
        group: String,
        items: Vec<BatchScriptGroupProject>,
    },
    /// 配置组：启用或禁用单个项目。
    ToggleScriptGroupProject {
        group: String,
        index: i32,
        enabled: bool,
    },
    /// 配置组：移动项目顺序并重排序号。
    MoveScriptGroupProject {
        group: String,
        index: i32,
        target_index: i32,
    },
    /// 配置组：更新单个项目的运行次数或 JS 参数配置。
    UpdateScriptGroupProject {
        group: String,
        index: i32,
        run_num: i32,
        js_script_settings: Option<serde_json::Value>,
    },
    /// 配置组：删除一个项目（按索引）。
    RemoveScriptGroupProject {
        group: String,
        index: i32,
    },
    StopPathing,
    SetNotificationConfig(NotificationConfig),
    TestNotification {
        channel: String,
    },
    OpenLogDir,
    EmergencyStop,
    ShutdownCore,
}

pub struct CommandEnvelope {
    pub cmd: CoreCommand,
    pub reply: oneshot::Sender<Result<(), String>>,
}

pub const MAX_LOG_HISTORY: usize = 1000;

pub type SharedPreview = Arc<ArcSwap<Option<Arc<FramePreview>>>>;
pub type UiWakeCallback = Arc<dyn Fn() + Send + Sync>;
pub type TimestampProvider = Arc<dyn Fn() -> String + Send + Sync>;
pub type LogMirrorCallback = Arc<dyn Fn(&LogEntry) + Send + Sync>;

/// Shared log sink bridging `CoreEndpoint::emit_log`, `tracing` layers, disk persistence, and UI.
#[derive(Clone)]
pub struct LogPublisher {
    event_tx: mpsc::Sender<CoreEvent>,
    waker_slot: UiWakerSlot,
    log_seq: Arc<AtomicU64>,
    start_instant: std::time::Instant,
    history: Arc<Mutex<VecDeque<LogEntry>>>,
    timestamp_fn: Arc<ArcSwap<Option<TimestampProvider>>>,
    mirror_slot: Arc<ArcSwap<Option<LogMirrorCallback>>>,
}

impl LogPublisher {
    /// Installs an optional wall-clock timestamp formatter (e.g. `HH:MM:SS.mmm`).
    pub fn set_timestamp_provider(&self, provider: Option<TimestampProvider>) {
        self.timestamp_fn.store(Arc::new(provider));
    }

    /// Installs an optional synchronous sink (such as rolling file + stderr mirror).
    /// Implementations must NOT call `tracing::*!` inside this callback.
    pub fn set_mirror(&self, mirror: Option<LogMirrorCallback>) {
        self.mirror_slot.store(Arc::new(mirror));
    }

    pub fn emit(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        let seq = self.log_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let elapsed_ms = self.start_instant.elapsed().as_millis() as u64;
        let timestamp = self
            .timestamp_fn
            .load()
            .as_ref()
            .as_ref()
            .map(|cb| cb())
            .unwrap_or_else(|| format!("{:>7}ms", elapsed_ms));
        let entry = LogEntry {
            seq,
            elapsed_ms,
            timestamp,
            level,
            target: target.into(),
            message: message.into(),
        };

        {
            let mut guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= MAX_LOG_HISTORY {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }

        if let Some(mirror) = self.mirror_slot.load().as_ref() {
            mirror(&entry);
        }

        let _ = self.event_tx.try_send(CoreEvent::Log(entry));
        self.waker_slot.wake();
    }
}

/// Thread-safe UI repaint hook registered only while an `egui` window is open.
#[derive(Clone, Default)]
pub struct UiWakerSlot {
    inner: Arc<ArcSwap<Option<UiWakeCallback>>>,
}

impl UiWakerSlot {
    pub fn set(&self, waker: Option<UiWakeCallback>) {
        self.inner.store(Arc::new(waker));
    }

    pub fn wake(&self) {
        if let Some(cb) = self.inner.load().as_ref() {
            cb();
        }
    }
}

pub struct ControlClient {
    cmd_tx: mpsc::Sender<CommandEnvelope>,
    snapshot_rx: watch::Receiver<Arc<UiSnapshot>>,
    event_rx: mpsc::Receiver<CoreEvent>,
    preview_slot: SharedPreview,
    waker_slot: UiWakerSlot,
    log_history: Arc<Mutex<VecDeque<LogEntry>>>,
}

impl ControlClient {
    /// Non-blocking command dispatch so UI thread never stalls.
    pub fn send_cmd(
        &self,
        cmd: CoreCommand,
    ) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .try_send(CommandEnvelope {
                cmd,
                reply: reply_tx,
            })
            .map_err(|err| format!("控制通道拥塞或已关闭: {err}"))?;
        Ok(reply_rx)
    }

    /// Reads the latest snapshot and immediately drops the watch lock guard.
    pub fn snapshot(&mut self) -> Arc<UiSnapshot> {
        self.snapshot_rx.borrow_and_update().clone()
    }

    pub fn has_snapshot_update(&self) -> bool {
        self.snapshot_rx.has_changed().unwrap_or(false)
    }

    pub fn try_recv_event(&mut self) -> Option<CoreEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn recent_logs(&self) -> Vec<LogEntry> {
        self.log_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn latest_preview(&self) -> Option<Arc<FramePreview>> {
        self.preview_slot.load_full().as_ref().clone()
    }

    pub fn waker_slot(&self) -> &UiWakerSlot {
        &self.waker_slot
    }
}

/// Lightweight command handle suitable for tray menus or non-UI callers.
#[derive(Clone)]
pub struct CommandDispatcher {
    cmd_tx: mpsc::Sender<CommandEnvelope>,
}

impl CommandDispatcher {
    pub fn try_send(
        &self,
        cmd: CoreCommand,
    ) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .try_send(CommandEnvelope {
                cmd,
                reply: reply_tx,
            })
            .map_err(|err| format!("控制通道拥塞或已关闭: {err}"))?;
        Ok(reply_rx)
    }
}

pub struct CoreEndpoint {
    pub cmd_rx: mpsc::Receiver<CommandEnvelope>,
    snapshot_tx: watch::Sender<Arc<UiSnapshot>>,
    event_tx: mpsc::Sender<CoreEvent>,
    preview_slot: SharedPreview,
    waker_slot: UiWakerSlot,
    log_publisher: LogPublisher,
}

impl CoreEndpoint {
    pub fn publish_snapshot(&self, snapshot: Arc<UiSnapshot>) {
        let _ = self.snapshot_tx.send(snapshot);
        self.waker_slot.wake();
    }

    pub fn publish_preview(&self, preview: FramePreview) {
        self.preview_slot.store(Arc::new(Some(Arc::new(preview))));
        self.waker_slot.wake();
    }

    pub fn clear_preview(&self) {
        self.preview_slot.store(Arc::new(None));
        self.waker_slot.wake();
    }

    pub fn log_publisher(&self) -> LogPublisher {
        self.log_publisher.clone()
    }

    /// Bounded non-blocking event emission (`try_send` never back-pressures core tasks).
    pub fn emit_event(&self, event: CoreEvent) {
        let _ = self.event_tx.try_send(event);
        self.waker_slot.wake();
    }

    pub fn emit_log(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        self.log_publisher.emit(level, target, message);
    }
}

pub fn create_control_bus(
    initial_snapshot: UiSnapshot,
) -> (ControlClient, CommandDispatcher, CoreEndpoint) {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (snapshot_tx, snapshot_rx) = watch::channel(Arc::new(initial_snapshot));
    let (event_tx, event_rx) = mpsc::channel(512);
    let preview_slot: SharedPreview = Arc::new(ArcSwap::from_pointee(None));
    let waker_slot = UiWakerSlot::default();
    let log_history = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_HISTORY)));
    let log_publisher = LogPublisher {
        event_tx: event_tx.clone(),
        waker_slot: waker_slot.clone(),
        log_seq: Arc::new(AtomicU64::new(0)),
        start_instant: std::time::Instant::now(),
        history: log_history.clone(),
        timestamp_fn: Arc::new(ArcSwap::from_pointee(None)),
        mirror_slot: Arc::new(ArcSwap::from_pointee(None)),
    };

    let dispatcher = CommandDispatcher {
        cmd_tx: cmd_tx.clone(),
    };
    let client = ControlClient {
        cmd_tx,
        snapshot_rx,
        event_rx,
        preview_slot: preview_slot.clone(),
        waker_slot: waker_slot.clone(),
        log_history,
    };
    let core = CoreEndpoint {
        cmd_rx,
        snapshot_tx,
        event_tx,
        preview_slot,
        waker_slot,
        log_publisher,
    };

    (client, dispatcher, core)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_and_bounded_log_do_not_block() {
        let (mut client, dispatcher, core) = create_control_bus(UiSnapshot::default());

        // Overfill bounded event channel (>512) without reading; must not panic or block.
        for i in 0..600 {
            core.emit_log(LogLevel::Info, "test", format!("msg {i}"));
        }

        let mut received = 0;
        while client.try_recv_event().is_some() {
            received += 1;
        }
        assert_eq!(received, 512);

        // History retains all 600 entries even after channel overflow, and caps at MAX_LOG_HISTORY.
        let recent = client.recent_logs();
        assert_eq!(recent.len(), 600);
        assert_eq!(recent.last().map(|e| e.seq), Some(600));

        for i in 600..1200 {
            core.emit_log(LogLevel::Debug, "test", format!("msg {i}"));
        }
        let capped = client.recent_logs();
        assert_eq!(capped.len(), MAX_LOG_HISTORY);
        assert_eq!(capped.first().map(|e| e.seq), Some(201));
        assert_eq!(capped.last().map(|e| e.seq), Some(1200));

        let rx = dispatcher.try_send(CoreCommand::RefreshWindows).unwrap();
        drop(rx);
    }

    #[test]
    fn legacy_config_defaults_auto_cook_bounds() {
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        for key in [
            "auto_cook_interval_ms",
            "auto_cook_stop_on_recover",
            "auto_cook_timeout_ms",
        ] {
            value.as_object_mut().unwrap().remove(key);
        }
        value.as_object_mut().unwrap().remove("task_limits");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert_eq!(config.task_limits, TaskLimitsConfig::default());
        assert_eq!(config.auto_cook_interval_ms, 10);
        assert!(config.auto_cook_stop_on_recover);
        assert_eq!(config.auto_cook_timeout_ms, 120_000);
    }

    #[test]
    fn legacy_config_defaults_fishing_to_dry_run() {
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("fishing_dry_run");
        value["task_limits"]
            .as_object_mut()
            .unwrap()
            .remove("fishing_total_timeout_ms");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(config.fishing_dry_run);
        assert_eq!(config.task_limits.fishing_total_timeout_ms, 300_000);
    }

    #[test]
    fn config_defaults_auto_pick_to_on_like_csharp() {
        assert!(CoreConfig::default().pathing_auto_pick);
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("pathing_auto_pick");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(config.pathing_auto_pick);
    }

    #[test]
    fn task_limits_round_trip_and_reject_out_of_range_values() {
        let config = TaskLimitsConfig {
            reward_claim_max_clicks: 17,
            reward_claim_timeout_ms: 45_000,
            ..TaskLimitsConfig::default()
        };
        let restored: TaskLimitsConfig =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(restored, config);

        for invalid in [
            TaskLimitsConfig {
                reward_claim_max_clicks: 0,
                ..Default::default()
            },
            TaskLimitsConfig {
                reward_claim_max_clicks: 101,
                ..Default::default()
            },
            TaskLimitsConfig {
                reward_claim_timeout_ms: 999,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_open_chest_target_lost_timeout_ms: 499,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_open_chest_verify_timeout_ms: 30_001,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_menu_timeout_ms: 60_001,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_empty_ocr_limit: 0,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_empty_ocr_limit: 11,
                ..Default::default()
            },
            TaskLimitsConfig {
                fishing_total_timeout_ms: 999,
                ..Default::default()
            },
            TaskLimitsConfig {
                fishing_total_timeout_ms: 3_600_001,
                ..Default::default()
            },
        ] {
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn trigger_lease_status_round_trips_and_legacy_snapshots_default_empty() {
        let snapshot = UiSnapshot {
            trigger_leases: vec![TriggerLeaseStatus {
                id: 7,
                name: "PathRequest".into(),
                options: serde_json::json!({"task_name": "Daily route", "request_every_n": 3}),
            }],
            ..Default::default()
        };
        let restored: UiSnapshot =
            serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();
        assert_eq!(restored.trigger_leases, snapshot.trigger_leases);

        let mut legacy = serde_json::to_value(snapshot).unwrap();
        legacy.as_object_mut().unwrap().remove("trigger_leases");
        let restored: UiSnapshot = serde_json::from_value(legacy).unwrap();
        assert!(restored.trigger_leases.is_empty());
    }

    #[test]
    fn running_and_stopping_states_keep_the_task_lease() {
        let running = TaskState::Pathing {
            task_id: 1,
            task_name: "route".into(),
            current_index: 1,
            total_points: 2,
        };
        let stopping = TaskState::Stopping {
            task_id: 1,
            task_name: "route".into(),
            current_index: 1,
            total_points: 2,
        };
        assert!(running.is_task_active());
        assert!(stopping.is_task_active());
        assert!(
            TaskState::OpeningChest {
                task_id: 2,
                task_name: "自动开箱当前目标".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::AutoWood {
                task_id: 3,
                task_name: "自动砍树（王树瑞佑）".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::AutoWood {
                task_id: 1,
                task_name: "wood".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::OneKeyExpedition {
                task_id: 1,
                task_name: "expedition".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::Fishing {
                task_id: 4,
                task_name: "自动钓鱼".into(),
            }
            .is_task_active()
        );
        assert!(!TaskState::Idle.is_task_active());
        assert!(!TaskState::Error("failed".into()).is_task_active());
    }

    #[test]
    fn hotkey_formatting_matches_expected_labels() {
        let combo = format_hotkey(
            ModifierMask {
                ctrl: true,
                shift: true,
                alt: false,
                win: false,
            },
            0x77,
        );
        assert_eq!(combo, "Ctrl+Shift+F8");
    }

    #[test]
    fn auto_pick_rec_only_defaults_to_true_even_when_missing_in_json() {
        assert!(CoreConfig::default().auto_pick_rec_only);
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("auto_pick_rec_only");
        let parsed: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(parsed.auto_pick_rec_only);
    }
}
