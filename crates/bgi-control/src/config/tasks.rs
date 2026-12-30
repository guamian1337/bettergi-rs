use serde::{Deserialize, Serialize};

/// 自动战斗完整配置（对齐 C# `AutoFightConfig` / `FightFinishDetectConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoFightConfig {
    /// 战斗策略文件名（留空则按队伍自动选择）
    pub strategy_name: String,
    /// 强制指定队伍角色（英文逗号分隔，留空则实时识别）
    pub team_names: String,
    /// 战斗超时（秒）
    pub timeout_secs: u64,
    /// 是否启用战斗结束检测
    pub finish_detect_enabled: bool,
    /// 快速检查战斗结束
    pub fast_check_enabled: bool,
    /// 快速检查参数（如 `5` 或 `5;白术;`）
    pub fast_check_params: String,
    /// 旋转寻找敌人位置（与 `skip_when_enemy_visible` 互斥）
    pub rotate_find_enemy_enabled: bool,
    /// 旋转因子（1..=13，默认 12）
    pub rotary_factor: u8,
    /// 敌人血条可见时跳过结束检测（与 `rotate_find_enemy_enabled` 互斥）
    pub skip_when_enemy_visible: bool,
    /// 触发结束检测前的延时配置（如 `0.4;钟离,1.4;`）
    pub check_end_delay: String,
    /// 按 L 后检测编队色块的延时（毫秒，默认 400）
    pub before_detect_delay_ms: u64,
    /// 派蒙辅助检测开关
    pub paimon_end_check_enabled: bool,
    /// 派蒙辅助检测延时（毫秒，默认 200）
    pub paimon_end_check_delay_ms: u64,
    /// 开战后阻断结束检测秒数（默认 0）
    pub block_check_before_battle_secs: u64,
    /// 根据技能 CD 优化出招跳过（如 `白术;钟离,12;`）
    pub action_scheduler_by_cd: String,
    /// 盾奶位队伍序号（0 = 关闭，1..=4 = 对应槽位）
    pub guardian_slot: u8,
    /// 盾奶位是否长按 E
    pub guardian_hold: bool,
    /// 盾奶位跳过普通战斗命令
    pub guardian_combat_skip: bool,
    /// 盾奶位爆发模式
    pub burst_enabled: bool,
    /// 战后万叶/琴聚怪拾取
    pub kazuha_pickup_enabled: bool,
    /// 战后光柱扫描拾取掉落物
    pub pick_drops_after_fight_enabled: bool,
    /// 战后扫描掉落物秒数
    pub pick_drops_after_fight_secs: u64,
    /// 战后拾取战斗人次阈值（<2 关闭，默认 -1）
    pub battle_threshold_for_loot: i32,
}

impl Default for AutoFightConfig {
    fn default() -> Self {
        Self {
            strategy_name: String::new(),
            team_names: String::new(),
            timeout_secs: 120,
            finish_detect_enabled: true,
            fast_check_enabled: false,
            fast_check_params: String::new(),
            rotate_find_enemy_enabled: false,
            rotary_factor: 12,
            skip_when_enemy_visible: false,
            check_end_delay: "0.4;钟离,1.4;".to_string(),
            before_detect_delay_ms: 400,
            paimon_end_check_enabled: false,
            paimon_end_check_delay_ms: 200,
            block_check_before_battle_secs: 0,
            action_scheduler_by_cd: String::new(),
            guardian_slot: 0,
            guardian_hold: false,
            guardian_combat_skip: false,
            burst_enabled: false,
            kazuha_pickup_enabled: true,
            pick_drops_after_fight_enabled: true,
            pick_drops_after_fight_secs: 15,
            battle_threshold_for_loot: -1,
        }
    }
}

/// 秘境分类（对齐 `tp.json` 中的 `BlessDomain` / `MasteryDomain` / `ForgeryDomain`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DomainCategory {
    /// 祝圣秘境（圣遗物）
    Bless,
    /// 精通秘境（天赋培养素材）
    Mastery,
    /// 炼武秘境（武器突破素材）
    Forgery,
}

impl DomainCategory {
    pub fn label(self) -> &'static str {
        match self {
            Self::Bless => "圣遗物",
            Self::Mastery => "天赋",
            Self::Forgery => "武器",
        }
    }
}

/// 单个秘境的目录元数据（名称、分类、国家、掉落物描述）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainCatalogEntry {
    pub name: String,
    pub category: DomainCategory,
    #[serde(default)]
    pub country: String,
    #[serde(default)]
    pub rewards: Vec<String>,
}

/// 自动秘境配置（对齐 C# `AutoDomainConfig` / `AutoDomainParam`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoDomainConfig {
    pub domain_name: String,
    /// 刷取轮数；0 表示刷到树脂耗尽为止
    pub rounds: u32,
    /// 进本前切换的队伍名称（留空则不切队）
    pub party_name: String,
    /// 秘境专用战斗策略（留空则使用全局自动战斗配置）
    pub strategy: String,
    /// 优先使用浓缩树脂（兼容旧配置）
    pub prefer_condensed: bool,
    /// 是否允许使用须臾树脂
    pub use_transient_resin: bool,
    /// 是否允许使用脆弱树脂
    pub use_fragile_resin: bool,
    /// 树脂消费优先级列表（支持：浓缩树脂 / 原粹树脂 / 须臾树脂 / 脆弱树脂）
    pub resin_priority_list: Vec<String>,
    /// 周日/全开放奖励序号（"" = 不选，"1" / "2" / "3"）
    pub sunday_selected_value: String,
    /// 战斗结束后等待进入寻树阶段的毫秒数（默认 3500ms）
    pub fight_end_delay_ms: u64,
    /// 寻找古树/钥匙时采用短步移动（适合帧率较低的机器）
    pub short_movement: bool,
    /// 寻找古树失败时左右微调试探次数（默认 3）
    pub left_right_move_times: u8,
    /// 战斗死亡/挑战失败重试次数（默认 3）
    pub revive_retry_count: u8,
    /// 结束后是否自动分解圣遗物
    pub auto_salvage: bool,
    pub salvage_max_star: u8,
}

impl Default for AutoDomainConfig {
    fn default() -> Self {
        Self {
            domain_name: String::new(),
            rounds: 0,
            party_name: String::new(),
            strategy: String::new(),
            prefer_condensed: true,
            use_transient_resin: false,
            use_fragile_resin: false,
            resin_priority_list: vec!["浓缩树脂".to_string(), "原粹树脂".to_string()],
            sunday_selected_value: String::new(),
            fight_end_delay_ms: 3500,
            short_movement: false,
            left_right_move_times: 3,
            revive_retry_count: 3,
            auto_salvage: false,
            salvage_max_star: 4,
        }
    }
}

/// 自动地脉花配置（对齐 C# `AutoLeyLineOutcropConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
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

/// 原神自动启动与自动进入游戏（开门）配置（对齐 C# `GenshinStartConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GenshinStartConfig {
    /// 启动截图器时若未发现游戏窗口，自动联动启动原神本体。
    pub linked_start_enabled: bool,
    /// 启动截图器后自动识别登录/开门界面、适龄提示与空月祝福，进入大世界或 5 分钟后自停。
    pub auto_enter_game_enabled: bool,
    /// 原神可执行文件（`YuanShen.exe` / `GenshinImpact.exe`）路径，留空时自动探测。
    pub install_path: String,
    /// 启动命令行参数（如 `-popupwindow -screen-width 1920 -screen-height 1080`）。
    pub start_args: String,
    /// 启动游戏前自动关闭原神 HDR 注册表键（`WINDOWS_HDR_ON_h3132281285`）。
    pub auto_disable_hdr: bool,
}

impl Default for GenshinStartConfig {
    fn default() -> Self {
        Self {
            linked_start_enabled: false,
            auto_enter_game_enabled: false,
            install_path: String::new(),
            start_args: String::new(),
            auto_disable_hdr: false,
        }
    }
}

/// 任务组级独立任务配置覆写（一条龙与自由清单彻底融合后的组内独立参数）。
///
/// - `use_custom_tasks == false`：该组内所有独立任务步骤继承「独立任务」页的全局设置；
/// - `use_custom_tasks == true`：该组执行内置独立任务时优先使用本组覆写配置（缺省项仍回退全局）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct GroupTaskOverrides {
    /// 是否启用本组独立任务设置（false = 跟随全局，true = 使用本组独立设置）
    pub use_custom_tasks: bool,
    /// 冒险家协会/合成台所属国家（用于合成浓缩树脂、探索派遣、领取每日奖励；留空则默认「蒙德」）
    pub guild_country: String,
    /// 本组独立的自动秘境设置
    pub auto_domain: Option<AutoDomainConfig>,
    /// 本组独立的自动首领讨伐设置
    pub auto_boss: Option<AutoBossConfig>,
    /// 本组独立的幽境危战设置
    pub auto_stygian: Option<AutoStygianConfig>,
    /// 本组独立的自动地脉花设置
    pub auto_ley_line: Option<AutoLeyLineConfig>,
    /// 本组独立的自动战斗设置
    pub auto_fight: Option<AutoFightConfig>,
}

impl Default for GroupTaskOverrides {
    fn default() -> Self {
        Self {
            use_custom_tasks: false,
            guild_country: "蒙德".to_string(),
            auto_domain: None,
            auto_boss: None,
            auto_stygian: None,
            auto_ley_line: None,
            auto_fight: None,
        }
    }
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
    pub fn as_builtin_key(&self) -> Option<&'static str> {
        match self {
            Self::ClaimMail => Some("ClaimMail"),
            Self::CraftCondensedResin => Some("CraftCondensedResin"),
            Self::Expedition => Some("Expedition"),
            Self::AutoDomain => Some("AutoDomain"),
            Self::AutoBoss => Some("AutoBoss"),
            Self::AutoStygian => Some("AutoStygian"),
            Self::AutoLeyLine => Some("AutoLeyLine"),
            Self::ClaimDailyRewards => Some("ClaimDailyRewards"),
            Self::SereniteaPot => Some("SereniteaPot"),
            Self::ScriptGroup(_) => None,
        }
    }

    pub fn from_builtin_key(key: &str) -> Option<Self> {
        match key {
            "ClaimMail" => Some(Self::ClaimMail),
            "CraftCondensedResin" => Some(Self::CraftCondensedResin),
            "Expedition" => Some(Self::Expedition),
            "AutoDomain" => Some(Self::AutoDomain),
            "AutoBoss" => Some(Self::AutoBoss),
            "AutoStygian" => Some(Self::AutoStygian),
            "AutoLeyLine" => Some(Self::AutoLeyLine),
            "ClaimDailyRewards" => Some(Self::ClaimDailyRewards),
            "SereniteaPot" => Some(Self::SereniteaPot),
            _ => None,
        }
    }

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

fn default_repo_channel() -> String {
    "CNB".to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptRepoConfig {
    #[serde(default = "default_repo_channel")]
    pub selected_channel: String,
    #[serde(default)]
    pub custom_repo_url: String,
    #[serde(default)]
    pub auto_update_subscribed: bool,
    #[serde(default)]
    pub last_update_epoch_secs: u64,
}

impl Default for ScriptRepoConfig {
    fn default() -> Self {
        Self {
            selected_channel: default_repo_channel(),
            custom_repo_url: String::new(),
            auto_update_subscribed: false,
            last_update_epoch_secs: 0,
        }
    }
}
