mod theme;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use bgi_control::{
    AutoBossConfig, AutoDomainConfig, AutoLeyLineConfig, AutoMusicGameConfig, AutoPickListMode,
    AutoSkipOptionMode, AutoStygianConfig, BatchScriptGroupProject, CaptureMode, ControlClient,
    CoreCommand, CoreEvent, HtmlMaskConfig, JsScriptSummary, JsSettingControlSummary, LogEntry,
    LogLevel, MAX_LOG_HISTORY, MacroConfig, MapMaskConfig, NotificationConfig, OneDragonConfig,
    OneDragonStepItem, OneDragonStepKind, PathSummary, ScriptGroupProjectSummary, SkillCdConfig,
    TaskLimitsConfig, TaskState, UiSnapshot, UseRedeemCodeConfig,
};
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, TextureHandle, TextureOptions, Vec2};
use tokio::sync::oneshot;

const MISANS_REGULAR: &[u8] = include_bytes!("../../../assets/MiSans-Regular.ttf");
const MAX_LOGS: usize = MAX_LOG_HISTORY;
const MAX_EVENTS_PER_FRAME: usize = 64;
const MAX_RAW_KEY_HISTORY: usize = 32;

const BOSS_GROUPS: &[(&str, &[&str])] = &[
    ("蒙德", &["急冻树", "无相之雷", "守望者·堕天"]),
    (
        "璃月",
        &[
            "爆炎树",
            "纯水精灵",
            "古岩龙蜥",
            "无相之岩",
            "遗迹巨蛇",
            "隐山猊兽",
        ],
    ),
    (
        "稻妻",
        &["无相之火", "恒常机关阵列", "雷音权现", "魔偶剑鬼", "无相之水"],
    ),
    (
        "须弥",
        &[
            "掣电树",
            "半永恒统辖矩阵",
            "翠翎恐蕈",
            "风蚀沙虫",
            "无相之草",
            "深罪浸礼者",
            "兆载永劫龙兽",
        ],
    ),
    (
        "枫丹",
        &[
            "歌裴莉娅的葬送",
            "科培琉司的劫罚",
            "实验性场力发生装置",
            "魔像督军",
            "千年珍珠骏麟",
            "水形幻人",
            "铁甲熔火帝皇",
        ],
    ),
    (
        "纳塔",
        &[
            "金焰绒翼龙暴君",
            "灵觉隐修的迷者",
            "秘源机兵·构型械",
            "秘源机兵·统御械",
            "熔岩辉龙像",
            "深邃摹结株",
            "贪食匿叶龙山王",
        ],
    ),
    (
        "挪德卡莱",
        &[
            "蕴光月守宫",
            "深黯魇语之主",
            "超重型陆巡舰·机动战垒",
            "霜夜巡天灵主",
            "蕴光月幻蝶",
            "重拳出击鸭",
        ],
    ),
    (
        "至冬",
        &["不灭衍生造物", "嵌合翼骏狮", "游雪的护刃", "浪涛锚定者"],
    ),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Home,
    OneDragon,
    Triggers,
    Tasks,
    ScriptGroup,
    Scripts,
    Pathing,
    Capture,
    Input,
    Logs,
    Settings,
    CvDebug,
}

#[derive(Debug, Clone)]
enum SettingsModalTarget {
    StandaloneJs {
        folder_name: String,
    },
    GroupProject {
        group: String,
        index: i32,
        is_js: bool,
    },
}

#[derive(Debug, Clone)]
struct SettingsEditModal {
    title: String,
    target: SettingsModalTarget,
    controls: Vec<JsSettingControlSummary>,
    values: serde_json::Value,
    run_num: i32,
}

const PATH_ROW_HEIGHT: f32 = 52.0;
const PICKER_PATH_ROW_HEIGHT: f32 = 26.0;

#[derive(Debug, Clone)]
struct IndexedPathEntry {
    folder: String,
    file_name: String,
    search_lower: String,
}

#[derive(Debug, Clone)]
struct PathFolderNode {
    name: String,
    full_path: String,
    total_count: usize,
    children: Vec<PathFolderNode>,
}

#[derive(Debug, Clone)]
struct PickerFolderOption {
    full_path: String,
    label: String,
}

#[derive(Debug, Default)]
struct PathingUiCache {
    last_snapshot_ptr: usize,
    last_fingerprint: (usize, u64),
    revision: u64,
    entries: Vec<IndexedPathEntry>,
    tree_roots: Vec<PathFolderNode>,
    root_direct_count: usize,
    folder_count: usize,
    picker_folder_options: Vec<PickerFolderOption>,
    main_filter_revision: u64,
    main_filter_text: String,
    main_filter_folder: String,
    main_filter_direct_only: bool,
    main_filtered: Vec<usize>,
    picker_filter_revision: u64,
    picker_filter_text: String,
    picker_filter_folder: String,
    picker_filtered: Vec<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiShellAction {
    None,
    HideToTray,
    QuitApp,
}

pub struct BgiAppUi {
    active_tab: NavTab,
    logs: VecDeque<LogEntry>,
    log_min_level: LogLevel,
    log_filter: String,
    log_auto_scroll: bool,
    logs_hydrated: bool,
    last_log_seq: u64,
    raw_keys: VecDeque<String>,
    pending_replies: Vec<(String, oneshot::Receiver<Result<(), String>>)>,
    status_toast: Option<(String, bool)>,
    preview_texture: Option<TextureHandle>,
    last_preview_seq: u64,
    path_filter: String,
    path_folder_filter: String,
    path_folder_direct_only: bool,
    expanded_path_folders: BTreeSet<String>,
    path_cache: PathingUiCache,
    selected_path_files: BTreeSet<String>,
    path_target_group: String,
    pathing_dir_draft: String,
    last_pathing_dir_snapshot: String,
    pathing_runs_draft: u32,
    pathing_loop_delay_ms_draft: u64,
    pathing_wait_for_loading_draft: bool,
    pathing_auto_pick_draft: bool,
    auto_skip_draft: bool,
    auto_eat_draft: bool,
    auto_cook_interval_ms_draft: u64,
    auto_cook_stop_on_recover_draft: bool,
    auto_cook_timeout_ms_draft: u64,
    task_limits_draft: TaskLimitsConfig,
    fishing_dry_run_draft: bool,
    auto_wood_verify_gain: bool,
    selected_script_group: String,
    script_group_from_index: String,
    new_group_name: String,
    sg_rename_draft: String,
    sg_rename_open: bool,
    sg_duplicate_draft: String,
    sg_duplicate_open: bool,
    sg_picker_open: bool,
    sg_picker_tab: usize,
    sg_picker_filter: String,
    sg_picker_folder: String,
    sg_picker_selected_paths: BTreeSet<String>,
    sg_picker_selected_js: BTreeSet<String>,
    sg_picker_selected_km: BTreeSet<String>,
    new_project_name: String,
    new_project_folder: String,
    new_project_type: String,
    script_filter: String,
    settings_modal: Option<SettingsEditModal>,
    assets_dir_draft: String,
    preferred_proc_draft: String,
    fps_draft: i32,
    drafts_initialized: bool,
    test_vk: u16,
    home_capture_expanded: bool,
    trigger_pick_expanded: bool,
    trigger_skip_expanded: bool,
    trigger_eat_expanded: bool,
    trigger_tp_expanded: bool,
    trigger_cd_expanded: bool,
    skill_cd_draft: SkillCdConfig,
    auto_fishing_trigger_draft: bool,
    auto_pick_mode_draft: AutoPickListMode,
    auto_pick_fuzzy_draft: bool,
    auto_pick_key_draft: String,
    auto_pick_custom_words_draft: String,
    auto_pick_rec_only_draft: bool,
    auto_skip_quick_advance_draft: bool,
    auto_skip_interval_ms_draft: u64,
    auto_skip_option_mode_draft: AutoSkipOptionMode,
    auto_skip_option_delay_ms_draft: u64,
    auto_skip_custom_options_draft: String,
    auto_skip_submit_goods_draft: bool,
    auto_eat_recover_cooldown_ms_draft: u64,
    auto_eat_revive_cooldown_ms_draft: u64,
    quick_teleport_draft: bool,
    quick_teleport_list_click_delay_ms_draft: u64,
    quick_teleport_wait_panel_delay_ms_draft: u64,
    quick_teleport_require_alt_draft: bool,
    auto_fight_strategy_draft: String,
    auto_fight_timeout_secs_draft: u64,
    macro_cfg_draft: MacroConfig,
    auto_domain_draft: AutoDomainConfig,
    auto_ley_line_draft: AutoLeyLineConfig,
    auto_music_draft: AutoMusicGameConfig,
    auto_boss_draft: AutoBossConfig,
    auto_stygian_draft: AutoStygianConfig,
    redeem_codes_draft: UseRedeemCodeConfig,
    one_dragon_draft: OneDragonConfig,
    one_dragon_group_pick: String,
    map_mask_draft: MapMaskConfig,
    html_mask_draft: HtmlMaskConfig,
    trigger_map_expanded: bool,
    trigger_html_expanded: bool,
    km_record_name_draft: String,
    notification_draft: NotificationConfig,
}

impl Default for BgiAppUi {
    fn default() -> Self {
        Self::new()
    }
}

impl BgiAppUi {
    pub fn new() -> Self {
        Self {
            active_tab: NavTab::Home,
            logs: VecDeque::with_capacity(MAX_LOGS),
            log_min_level: LogLevel::Info,
            log_filter: String::new(),
            log_auto_scroll: true,
            logs_hydrated: false,
            last_log_seq: 0,
            raw_keys: VecDeque::with_capacity(MAX_RAW_KEY_HISTORY),
            pending_replies: Vec::new(),
            status_toast: None,
            preview_texture: None,
            last_preview_seq: 0,
            path_filter: String::new(),
            path_folder_filter: String::new(),
            path_folder_direct_only: false,
            expanded_path_folders: BTreeSet::new(),
            path_cache: PathingUiCache::default(),
            selected_path_files: BTreeSet::new(),
            path_target_group: String::new(),
            pathing_dir_draft: String::new(),
            last_pathing_dir_snapshot: String::new(),
            pathing_runs_draft: 1,
            pathing_loop_delay_ms_draft: 1000,
            pathing_wait_for_loading_draft: false,
            pathing_auto_pick_draft: true,
            auto_skip_draft: false,
            auto_eat_draft: false,
            auto_cook_interval_ms_draft: 10,
            auto_cook_stop_on_recover_draft: true,
            auto_cook_timeout_ms_draft: 120_000,
            task_limits_draft: TaskLimitsConfig::default(),
            fishing_dry_run_draft: true,
            auto_wood_verify_gain: false,
            selected_script_group: String::new(),
            script_group_from_index: String::new(),
            new_group_name: String::new(),
            sg_rename_draft: String::new(),
            sg_rename_open: false,
            sg_duplicate_draft: String::new(),
            sg_duplicate_open: false,
            sg_picker_open: false,
            sg_picker_tab: 0,
            sg_picker_filter: String::new(),
            sg_picker_folder: String::new(),
            sg_picker_selected_paths: BTreeSet::new(),
            sg_picker_selected_js: BTreeSet::new(),
            sg_picker_selected_km: BTreeSet::new(),
            new_project_name: String::new(),
            new_project_folder: String::new(),
            new_project_type: "Pathing".to_string(),
            script_filter: String::new(),
            settings_modal: None,
            assets_dir_draft: String::new(),
            preferred_proc_draft: String::new(),
            fps_draft: 10,
            drafts_initialized: false,
            test_vk: 0x7B, // F12
            home_capture_expanded: false,
            trigger_pick_expanded: false,
            trigger_skip_expanded: false,
            trigger_eat_expanded: false,
            trigger_tp_expanded: false,
            trigger_cd_expanded: false,
            skill_cd_draft: SkillCdConfig::default(),
            auto_fishing_trigger_draft: false,
            auto_pick_mode_draft: AutoPickListMode::Whitelist,
            auto_pick_fuzzy_draft: false,
            auto_pick_key_draft: "F".to_string(),
            auto_pick_custom_words_draft: String::new(),
            auto_pick_rec_only_draft: true,
            auto_skip_quick_advance_draft: true,
            auto_skip_interval_ms_draft: 200,
            auto_skip_option_mode_draft: AutoSkipOptionMode::First,
            auto_skip_option_delay_ms_draft: 300,
            auto_skip_custom_options_draft: String::new(),
            auto_skip_submit_goods_draft: true,
            auto_eat_recover_cooldown_ms_draft: 1000,
            auto_eat_revive_cooldown_ms_draft: 2000,
            quick_teleport_draft: false,
            quick_teleport_list_click_delay_ms_draft: 150,
            quick_teleport_wait_panel_delay_ms_draft: 120,
            quick_teleport_require_alt_draft: false,
            auto_fight_strategy_draft: String::new(),
            auto_fight_timeout_secs_draft: 120,
            macro_cfg_draft: MacroConfig::default(),
            auto_domain_draft: AutoDomainConfig::default(),
            auto_ley_line_draft: AutoLeyLineConfig::default(),
            auto_music_draft: AutoMusicGameConfig::default(),
            auto_boss_draft: AutoBossConfig::default(),
            auto_stygian_draft: AutoStygianConfig::default(),
            redeem_codes_draft: UseRedeemCodeConfig::default(),
            one_dragon_draft: OneDragonConfig::default(),
            one_dragon_group_pick: String::new(),
            map_mask_draft: MapMaskConfig::default(),
            html_mask_draft: HtmlMaskConfig::default(),
            trigger_map_expanded: false,
            trigger_html_expanded: false,
            km_record_name_draft: String::new(),
            notification_draft: NotificationConfig::default(),
        }
    }

    pub fn set_active_tab(&mut self, tab: NavTab) {
        self.active_tab = tab;
    }

    /// Configures embedded MiSans font and modern dark visuals once per created `egui::Context`.
    pub fn configure_context(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();
        fonts.font_data.insert(
            "misans".to_owned(),
            Arc::new(egui::FontData::from_static(MISANS_REGULAR)),
        );
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            family.insert(0, "misans".to_owned());
        }
        if let Some(family) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            family.insert(0, "misans".to_owned());
        }
        ctx.set_fonts(fonts);

        theme::apply_theme(ctx);
    }

    pub fn render(&mut self, ui: &mut egui::Ui, client: &mut ControlClient) -> UiShellAction {
        let ctx = ui.ctx().clone();

        let snapshot = client.snapshot();
        self.sync_drafts_if_needed(&snapshot);
        if self.active_tab == NavTab::Pathing || self.sg_picker_open {
            self.path_cache.sync(&snapshot);
        }
        if self.selected_script_group.is_empty()
            && let Some(first) = snapshot.script_groups.first()
        {
            self.selected_script_group = first.name.clone();
        }
        if self.path_target_group.is_empty()
            && let Some(first) = snapshot.script_groups.first()
        {
            self.path_target_group = first.name.clone();
        }
        if snapshot.config.pathing_dir != self.last_pathing_dir_snapshot {
            self.last_pathing_dir_snapshot = snapshot.config.pathing_dir.clone();
            self.pathing_dir_draft = snapshot.config.pathing_dir.clone();
        }

        let dropped_paths: Vec<String> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_string_lossy().into_owned())
                .filter(|p| !p.is_empty())
                .collect()
        });
        if !dropped_paths.is_empty() {
            match self.active_tab {
                NavTab::Scripts => {
                    self.send_cmd(
                        client,
                        "拖拽导入 JS 脚本",
                        CoreCommand::ImportJsScriptDirs {
                            paths: dropped_paths,
                        },
                    );
                }
                _ => {
                    self.send_cmd(
                        client,
                        "拖拽导入地图路线",
                        CoreCommand::ImportPathingFiles {
                            paths: dropped_paths,
                        },
                    );
                }
            }
        }

        self.drain_events(client);
        self.poll_replies();
        self.sync_preview_texture(&ctx, client);

        let mut shell_action = UiShellAction::None;

        if snapshot.pip_active {
            self.render_pip_view(ui, client, &snapshot);
            return shell_action;
        }

        self.render_top_bar(ui, client, &snapshot, &mut shell_action);
        self.render_sidebar(ui, &snapshot);
        self.render_status_footer(ui);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::symmetric(18, 14)),
            )
            .show(ui, |ui| match self.active_tab {
                NavTab::Home => self.render_home_tab(ui, client, &snapshot),
                NavTab::OneDragon => self.render_one_dragon_tab(ui, client, &snapshot),
                NavTab::Triggers => self.render_triggers_tab(ui, client, &snapshot),
                NavTab::Tasks => self.render_tasks_tab(ui, client, &snapshot),
                NavTab::ScriptGroup => self.render_script_group_tab(ui, client, &snapshot),
                NavTab::Scripts => self.render_scripts_tab(ui, client, &snapshot),
                NavTab::Pathing => self.render_pathing_tab(ui, client, &snapshot),
                NavTab::Capture => self.render_capture_tab(ui, client, &snapshot),
                NavTab::Input => self.render_input_tab(ui, client, &snapshot),
                NavTab::Logs => self.render_logs_tab(ui, client),
                NavTab::Settings => self.render_settings_tab(ui, client, &snapshot),
                NavTab::CvDebug => self.render_cv_debug_tab(ui, client, &snapshot),
            });

        self.render_sg_picker_modal(&ctx, client, &snapshot);
        self.render_settings_modal(&ctx, client);

        shell_action
    }

    fn sync_drafts_if_needed(&mut self, snapshot: &UiSnapshot) {
        if self.drafts_initialized {
            return;
        }
        self.pathing_dir_draft = snapshot.config.pathing_dir.clone();
        self.pathing_runs_draft = snapshot.config.pathing_runs;
        self.pathing_loop_delay_ms_draft = snapshot.config.pathing_loop_delay_ms;
        self.pathing_wait_for_loading_draft = snapshot.config.pathing_wait_for_loading;
        self.pathing_auto_pick_draft = snapshot.config.pathing_auto_pick;
        self.auto_pick_mode_draft = snapshot.config.auto_pick_mode;
        self.auto_pick_fuzzy_draft = snapshot.config.auto_pick_fuzzy;
        self.auto_pick_key_draft = snapshot.config.auto_pick_key.clone();
        self.auto_pick_custom_words_draft = snapshot.config.auto_pick_custom_words.clone();
        self.auto_pick_rec_only_draft = snapshot.config.auto_pick_rec_only;
        self.auto_skip_draft = snapshot.config.auto_skip;
        self.auto_skip_quick_advance_draft = snapshot.config.auto_skip_quick_advance;
        self.auto_skip_interval_ms_draft = snapshot.config.auto_skip_interval_ms;
        self.auto_skip_option_mode_draft = snapshot.config.auto_skip_option_mode;
        self.auto_skip_option_delay_ms_draft = snapshot.config.auto_skip_option_delay_ms;
        self.auto_skip_custom_options_draft = snapshot.config.auto_skip_custom_options.clone();
        self.auto_skip_submit_goods_draft = snapshot.config.auto_skip_submit_goods;
        self.auto_eat_draft = snapshot.config.auto_eat;
        self.auto_eat_recover_cooldown_ms_draft = snapshot.config.auto_eat_recover_cooldown_ms;
        self.auto_eat_revive_cooldown_ms_draft = snapshot.config.auto_eat_revive_cooldown_ms;
        self.quick_teleport_draft = snapshot.config.quick_teleport;
        self.quick_teleport_list_click_delay_ms_draft =
            snapshot.config.quick_teleport_list_click_delay_ms;
        self.quick_teleport_wait_panel_delay_ms_draft =
            snapshot.config.quick_teleport_wait_panel_delay_ms;
        self.quick_teleport_require_alt_draft = snapshot.config.quick_teleport_require_alt;
        self.auto_fight_strategy_draft = snapshot.config.auto_fight_strategy.clone();
        self.auto_fight_timeout_secs_draft = snapshot.config.auto_fight_timeout_secs;
        self.auto_cook_interval_ms_draft = snapshot.config.auto_cook_interval_ms;
        self.auto_cook_stop_on_recover_draft = snapshot.config.auto_cook_stop_on_recover;
        self.auto_cook_timeout_ms_draft = snapshot.config.auto_cook_timeout_ms;
        self.task_limits_draft = snapshot.config.task_limits.clone();
        self.notification_draft = snapshot.config.notification.clone();
        self.skill_cd_draft = snapshot.config.skill_cd.clone();
        self.auto_fishing_trigger_draft = snapshot.config.auto_fishing_trigger;
        self.macro_cfg_draft = snapshot.config.macro_cfg.clone();
        self.auto_domain_draft = snapshot.config.auto_domain.clone();
        self.auto_ley_line_draft = snapshot.config.auto_ley_line.clone();
        self.auto_music_draft = snapshot.config.auto_music.clone();
        self.auto_boss_draft = snapshot.config.auto_boss.clone();
        self.auto_stygian_draft = snapshot.config.auto_stygian.clone();
        self.redeem_codes_draft = snapshot.config.redeem_codes.clone();
        self.one_dragon_draft = snapshot.config.one_dragon.clone();
        self.map_mask_draft = snapshot.config.map_mask.clone();
        self.html_mask_draft = snapshot.config.html_mask.clone();
        self.fishing_dry_run_draft = snapshot.config.fishing_dry_run;
        self.assets_dir_draft = snapshot.config.assets_dir.clone();
        self.preferred_proc_draft = snapshot.config.preferred_process.clone();
        self.fps_draft = snapshot.config.preview_fps as i32;
        self.drafts_initialized = true;
    }

    fn status_summary(snapshot: &UiSnapshot) -> (Color32, String) {
        if let Some(p) = &snapshot.script_group_progress {
            let idx = (p.project_index + 1).min(p.project_total.max(1));
            return (
                theme::ACCENT_AMBER,
                format!("配置组「{}」({idx}/{})", p.group_name, p.project_total),
            );
        }
        if let Some(script) = &snapshot.active_script_name {
            return (theme::ACCENT_AMBER, format!("运行脚本：{script}"));
        }
        match &snapshot.task_state {
            TaskState::Idle => {
                if snapshot.capturer_active {
                    (theme::ACCENT_GREEN, "截图器运行中".to_string())
                } else {
                    (theme::TEXT_SECONDARY, "待机中".to_string())
                }
            }
            TaskState::Previewing => (
                theme::ACCENT_SKY,
                if snapshot.config.capture_only_no_render {
                    "后台抓图中".to_string()
                } else {
                    "画面预览中".to_string()
                },
            ),
            TaskState::Pathing {
                task_name,
                current_index,
                total_points,
                ..
            } => (
                theme::ACCENT_AMBER,
                format!("寻路「{task_name}」({current_index}/{total_points})"),
            ),
            TaskState::Cooking { task_name, .. }
            | TaskState::ClaimingRewards { task_name, .. }
            | TaskState::OpeningChest { task_name, .. }
            | TaskState::AutoWood { task_name, .. }
            | TaskState::OneKeyExpedition { task_name, .. }
            | TaskState::Fishing { task_name, .. }
            | TaskState::Mining { task_name, .. }
            | TaskState::Fighting { task_name, .. } => (theme::ACCENT_AMBER, task_name.clone()),
            TaskState::SalvagePreview { task_name, .. } => (theme::ACCENT_SKY, task_name.clone()),
            TaskState::Stopping {
                task_name,
                current_index,
                total_points,
                ..
            } => (
                theme::ACCENT_RED,
                format!("正在停止「{task_name}」({current_index}/{total_points})"),
            ),
            TaskState::Error(e) => (theme::ACCENT_RED, format!("异常: {e}")),
        }
    }

    fn render_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        shell_action: &mut UiShellAction,
    ) {
        egui::Panel::top("bgi_top_bar")
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_TOPBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("BetterGI-RS")
                            .size(18.0)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.add_space(4.0);

                    let (dot_color, status_text) = Self::status_summary(snapshot);
                    theme::status_pill(ui, dot_color, &status_text);

                    ui.add_space(6.0);
                    self.render_window_picker(ui, client, snapshot, 250.0, "top_window_selector");

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("退出").clicked() {
                            *shell_action = UiShellAction::QuitApp;
                        }
                        if ui.button("退回托盘").clicked() {
                            *shell_action = UiShellAction::HideToTray;
                        }
                        let pip_label = if snapshot.pip_active {
                            "退出画中画"
                        } else {
                            "画中画"
                        };
                        if ui
                            .button(pip_label)
                            .on_hover_text("切换置顶紧凑预览与状态小窗")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "切换画中画",
                                CoreCommand::SetPictureInPictureEnabled(!snapshot.pip_active),
                            );
                        }
                        if ui
                            .add(theme::danger_button("急停"))
                            .on_hover_text("立即中断当前所有任务并释放按键")
                            .clicked()
                        {
                            self.send_cmd(client, "急停", CoreCommand::EmergencyStop);
                        }
                    });
                });
            });
    }

    fn render_window_picker(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        width: f32,
        id_salt: &str,
    ) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            let cur_title = snapshot
                .selected_window
                .as_ref()
                .map(|w| format!("{} ({}x{})", w.title, w.width, w.height))
                .unwrap_or_else(|| "未绑定游戏窗口（点击选择）".to_string());

            egui::ComboBox::from_id_salt(id_salt)
                .width(width)
                .selected_text(cur_title)
                .show_ui(ui, |ui| {
                    if snapshot.available_windows.is_empty() {
                        ui.label(
                            RichText::new("暂无候选窗口，请先打开游戏后点刷新")
                                .color(theme::TEXT_SECONDARY),
                        );
                    }
                    for w in &snapshot.available_windows {
                        let is_sel = snapshot
                            .selected_window
                            .as_ref()
                            .is_some_and(|s| s.hwnd == w.hwnd);
                        let label = format!(
                            "{} | {} ({}x{})",
                            w.process_name, w.title, w.width, w.height
                        );
                        if ui.selectable_label(is_sel, label).clicked() {
                            self.send_cmd(
                                client,
                                "绑定窗口",
                                CoreCommand::SelectWindow { hwnd: Some(w.hwnd) },
                            );
                        }
                    }
                });

            if ui
                .button("刷新")
                .on_hover_text("重新扫描桌面窗口列表")
                .clicked()
            {
                self.send_cmd(client, "刷新窗口", CoreCommand::RefreshWindows);
            }
        });
    }

    fn render_sidebar(&mut self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        egui::Panel::left("bgi_nav")
            .resizable(false)
            .default_size(168.0)
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_SIDEBAR)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .inner_margin(Margin::symmetric(10, 12)),
            )
            .show(ui, |ui| {
                ui.label(
                    RichText::new("常用功能")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(2.0);
                for (tab, label) in [
                    (NavTab::Home, "启动"),
                    (NavTab::OneDragon, "一条龙"),
                    (NavTab::Triggers, "实时触发"),
                    (NavTab::Tasks, "独立任务"),
                    (NavTab::ScriptGroup, "配置组"),
                    (NavTab::Scripts, "JS / 键鼠脚本"),
                    (NavTab::Pathing, "地图追踪"),
                ] {
                    if theme::nav_button(ui, self.active_tab == tab, label).clicked() {
                        self.active_tab = tab;
                    }
                }

                ui.add_space(10.0);
                ui.label(
                    RichText::new("工具与设置")
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
                ui.add_space(2.0);
                for (tab, label) in [
                    (NavTab::Capture, "画面捕获"),
                    (NavTab::Input, "热键与输入"),
                    (NavTab::Logs, "运行日志"),
                    (NavTab::Settings, "系统设置"),
                    (NavTab::CvDebug, "视觉调试"),
                ] {
                    if theme::nav_button(ui, self.active_tab == tab, label).clicked() {
                        self.active_tab = tab;
                    }
                }

                ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                    egui::Frame::new()
                        .fill(theme::BG_CARD)
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(10, 8))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            let (cap_line, cap_color) = if snapshot.capturer_active {
                                ("截图器: 运行中", theme::ACCENT_GREEN)
                            } else {
                                ("截图器: 未启动", theme::TEXT_MUTED)
                            };
                            let win_line = snapshot
                                .selected_window
                                .as_ref()
                                .map(|w| format!("窗口: {}x{}", w.width, w.height))
                                .unwrap_or_else(|| "窗口: 未绑定".to_string());
                            let hk_line = if snapshot.raw_input_active {
                                "热键: 监听中"
                            } else {
                                "热键: 未就绪"
                            };
                            let hk_color = if snapshot.raw_input_active {
                                theme::ACCENT_GREEN
                            } else {
                                theme::ACCENT_AMBER
                            };
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.label(RichText::new(cap_line).size(12.0).color(cap_color));
                                ui.label(
                                    RichText::new(win_line).size(12.0).color(theme::TEXT_PRIMARY),
                                );
                                ui.label(RichText::new(hk_line).size(11.5).color(hk_color));
                                ui.label(
                                    RichText::new(format!(
                                        "配置组 {} · 路线 {}",
                                        snapshot.script_groups.len(),
                                        snapshot.paths.len()
                                    ))
                                    .size(11.5)
                                    .color(theme::TEXT_MUTED),
                                );
                            });
                        });
                });
            });
    }

    fn render_status_footer(&mut self, ui: &mut egui::Ui) {
        if let Some((msg, is_err)) = self.status_toast.clone() {
            egui::Panel::bottom("bgi_status_footer")
                .frame(
                    egui::Frame::new()
                        .fill(theme::BG_TOPBAR)
                        .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                        .inner_margin(Margin::symmetric(16, 6)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let color = if is_err {
                            Color32::from_rgb(248, 113, 113)
                        } else {
                            theme::ACCENT_GREEN
                        };
                        ui.label(RichText::new(msg).size(12.5).color(color));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("关闭").clicked() {
                                self.status_toast = None;
                            }
                        });
                    });
                });
        }
    }

    fn render_active_task_banner(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        if !(snapshot.task_state.is_task_active()
            || snapshot.script_group_progress.is_some()
            || snapshot.active_script_name.is_some())
        {
            return;
        }
        theme::accent_card(ui, theme::ACCENT_SKY, |ui| {
            ui.horizontal(|ui| {
                let (_, text) = Self::status_summary(snapshot);
                ui.label(
                    RichText::new(format!("当前执行：{text}"))
                        .size(14.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if snapshot.script_group_progress.is_some() {
                        if ui.add(theme::danger_button("停止配置组")).clicked() {
                            self.send_cmd(
                                client,
                                "停止配置组",
                                CoreCommand::StopScriptGroup,
                            );
                        }
                    } else if snapshot.active_script_name.is_some() {
                        if ui.add(theme::danger_button("停止脚本")).clicked() {
                            self.send_cmd(
                                client,
                                "停止脚本",
                                CoreCommand::StopActiveScript,
                            );
                        }
                    } else if ui.add(theme::danger_button("停止任务")).clicked() {
                        self.send_cmd(client, "停止任务", CoreCommand::StopPathing);
                    }
                });
            });
            if let TaskState::Pathing {
                task_name,
                current_index,
                total_points,
                ..
            } = &snapshot.task_state
            {
                ui.add_space(6.0);
                let total = (*total_points).max(1);
                let frac = (*current_index as f32 / total as f32).clamp(0.0, 1.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("「{task_name}」点位 {current_index}/{total_points}"))
                        .animate(true),
                );
            }
        });
        ui.add_space(10.0);
    }

    fn render_home_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let (status_color, status_text) = Self::status_summary(snapshot);

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. C# HomePage 风格顶部主横幅（Hero Banner）
                theme::hero_card(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 4.0;
                            ui.label(
                                RichText::new("BetterGI · 更好的原神")
                                    .size(22.0)
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new(
                                    "免费且开源的桌面自动化辅助 · 原生 Rust 视觉与输入引擎",
                                )
                                .size(13.0)
                                .color(theme::TEXT_SECONDARY),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if let Some(win) = &snapshot.selected_window {
                                    theme::badge(
                                        ui,
                                        &format!(
                                            "已绑定窗口: {} ({}x{})",
                                            win.title, win.width, win.height
                                        ),
                                        theme::ACCENT_SKY,
                                        Color32::from_rgba_unmultiplied(56, 189, 248, 28),
                                    );
                                } else {
                                    theme::badge(
                                        ui,
                                        &format!(
                                            "启动时自动识别进程: {}",
                                            snapshot.config.preferred_process
                                        ),
                                        theme::TEXT_SECONDARY,
                                        Color32::from_rgb(30, 41, 59),
                                    );
                                }
                                theme::badge(
                                    ui,
                                    &format!("截图模式: {}", snapshot.config.capture_mode.label()),
                                    theme::TEXT_SECONDARY,
                                    Color32::from_rgb(30, 41, 59),
                                );
                            });
                        });
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
                            theme::status_pill(ui, status_color, &status_text);
                        });
                    });
                });

                ui.add_space(12.0);

                // 2. 核心主卡：BetterGI 截图器，启动！（C# CardExpander 交互）
                let launcher_body = |ui: &mut egui::Ui, this: &mut Self| {
                    ui.horizontal(|ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            ui.label(
                                RichText::new("BetterGI 截图器，启动！")
                                    .size(16.0)
                                    .strong()
                                    .color(theme::TEXT_PRIMARY),
                            );
                            ui.label(
                                RichText::new(
                                    "启动截图器后，实时触发器与游戏内透明遮罩即可工作；点击右侧展开启动相关配置",
                                )
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                            );
                        });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let exp_label = if this.home_capture_expanded {
                                "收起配置"
                            } else {
                                "启动配置"
                            };
                            if ui.button(exp_label).clicked() {
                                this.home_capture_expanded = !this.home_capture_expanded;
                            }

                            ui.add_space(6.0);
                            if snapshot.capturer_active {
                                if ui
                                    .add(
                                        theme::danger_button("停止")
                                            .min_size(Vec2::new(88.0, 32.0)),
                                    )
                                    .clicked()
                                {
                                    this.send_cmd(
                                        client,
                                        "停止截图器",
                                        CoreCommand::SetCapturerActive(false),
                                    );
                                }
                            } else if ui
                                .add(
                                    theme::success_button("启动")
                                        .min_size(Vec2::new(88.0, 32.0)),
                                )
                                .clicked()
                            {
                                this.send_cmd(
                                    client,
                                    "启动截图器",
                                    CoreCommand::SetCapturerActive(true),
                                );
                            }
                        });
                    });

                    if this.home_capture_expanded {
                        ui.add_space(10.0);
                        theme::hairline_divider(ui);
                        ui.add_space(10.0);

                        theme::setting_row(
                            ui,
                            "截图模式",
                            "推荐 WGC（Windows 10/11）或 BitBlt，出现黑屏时可切换尝试",
                            |ui| {
                                for mode in [
                                    CaptureMode::DwmSharedSurface,
                                    CaptureMode::Wgc,
                                    CaptureMode::BitBlt,
                                ] {
                                    let checked = snapshot.config.capture_mode == mode;
                                    if ui.selectable_label(checked, mode.label()).clicked() {
                                        this.send_cmd(
                                            client,
                                            "切换截图模式",
                                            CoreCommand::SetCaptureMode(mode),
                                        );
                                    }
                                }
                            },
                        );

                        ui.add_space(8.0);
                        theme::hairline_divider(ui);
                        ui.add_space(8.0);

                        theme::setting_row(
                            ui,
                            "手动选择窗口",
                            "默认启动时自动匹配优先进程名，也可以在这里显式绑定目标窗口",
                            |ui| {
                                this.render_window_picker(
                                    ui,
                                    client,
                                    snapshot,
                                    250.0,
                                    "home_window_selector",
                                );
                            },
                        );

                        ui.add_space(8.0);
                        theme::hairline_divider(ui);
                        ui.add_space(8.0);

                        theme::setting_row(
                            ui,
                            "抓图预览帧率 (FPS)",
                            "控制画面捕获预览的刷新频率；实时触发运行时将保持高响应节奏",
                            |ui| {
                                let resp = ui.add(egui::Slider::new(&mut this.fps_draft, 1..=60));
                                if !resp.dragged() && !resp.has_focus() {
                                    this.fps_draft = this.fps_draft.clamp(1, 60);
                                }
                                let target_fps = this.fps_draft.clamp(1, 60) as u32;
                                if target_fps != snapshot.config.preview_fps
                                    && (resp.changed() || resp.drag_stopped() || resp.lost_focus())
                                {
                                    this.send_cmd(
                                        client,
                                        "设置抓图 FPS",
                                        CoreCommand::SetPreviewFps(target_fps),
                                    );
                                }
                            },
                        );

                        ui.add_space(8.0);
                        theme::hairline_divider(ui);
                        ui.add_space(8.0);

                        theme::setting_row(
                            ui,
                            "图像捕获诊断与优先进程",
                            &format!(
                                "当前自动识别关键字: {}（可在系统设置中修改）",
                                snapshot.config.preferred_process
                            ),
                            |ui| {
                                if ui.button("系统设置").clicked() {
                                    this.active_tab = NavTab::Settings;
                                }
                                if ui.button("测试画面捕获").clicked() {
                                    this.active_tab = NavTab::Capture;
                                }
                            },
                        );
                    }
                };

                if snapshot.capturer_active {
                    theme::accent_card(ui, theme::ACCENT_GREEN, |ui| launcher_body(ui, self));
                } else {
                    theme::card(ui, |ui| launcher_body(ui, self));
                }

                ui.add_space(10.0);

                // 3. 运行中任务提示条（若有）
                self.render_active_task_banner(ui, client, snapshot);

                // 4. 功能快捷入口卡片（对应 C# 主导航分组）
                ui.label(
                    RichText::new("功能直达")
                        .size(14.5)
                        .strong()
                        .color(theme::TEXT_PRIMARY),
                );
                ui.add_space(6.0);

                let enabled_triggers = [
                    self.pathing_auto_pick_draft,
                    self.auto_skip_draft,
                    self.auto_eat_draft,
                    self.quick_teleport_draft,
                ]
                .into_iter()
                .filter(|v| *v)
                .count();

                ui.columns(3, |cols| {
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "实时触发");
                        ui.label(
                            RichText::new(format!(
                                "拾取 · 剧情 · 吃药 · 快速传送\n当前已启用 {enabled_triggers}/4 项"
                            ))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.add(theme::primary_button("前往设置")).clicked() {
                                self.active_tab = NavTab::Triggers;
                            }
                        });
                    });

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "独立任务");
                        ui.label(
                            RichText::new("一键领取奖励、探索派遣、\n自动烹饪、砍树、采矿与钓鱼")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.add(theme::primary_button("前往执行")).clicked() {
                                self.active_tab = NavTab::Tasks;
                            }
                        });
                    });

                    theme::card(&mut cols[2], |ui| {
                        theme::card_title(ui, "配置组与路线");
                        ui.label(
                            RichText::new(format!(
                                "已加载配置组 {} 个 · 路线 {} 条\n支持串联多个项目连续执行",
                                snapshot.script_groups.len(),
                                snapshot.paths.len()
                            ))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("配置组").clicked() {
                                self.active_tab = NavTab::ScriptGroup;
                            }
                            if ui.button("地图追踪").clicked() {
                                self.active_tab = NavTab::Pathing;
                            }
                        });
                    });
                });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn render_trigger_expander(
        ui: &mut egui::Ui,
        title: &str,
        subtitle: &str,
        enabled: bool,
        value: &mut bool,
        expanded: &mut bool,
        details: impl FnOnce(&mut egui::Ui),
    ) -> bool {
        let mut changed = false;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 3.0;
                    ui.label(
                        RichText::new(title)
                            .size(14.5)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    ui.label(
                        RichText::new(subtitle)
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let toggle_resp = ui
                        .add_enabled_ui(enabled, |ui| theme::toggle_switch(ui, value))
                        .inner;
                    if toggle_resp.changed() {
                        changed = true;
                    }
                    ui.add_space(8.0);
                    let exp_text = if *expanded { "收起设置" } else { "展开设置" };
                    if ui.button(exp_text).clicked() {
                        *expanded = !*expanded;
                    }
                });
            });

            if *expanded {
                ui.add_space(10.0);
                theme::hairline_divider(ui);
                ui.add_space(10.0);
                details(ui);
            }
        });
        changed
    }

    fn render_triggers_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "实时触发设置",
            "截图器启动后实时监控游戏画面并自动触发交互；点击「展开设置」调节详细参数",
        );

        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. 截图器联动状态条
                if snapshot.capturer_active {
                    theme::accent_card(ui, theme::ACCENT_GREEN, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("截图器运行中 · 实时触发已激活")
                                        .size(14.5)
                                        .strong()
                                        .color(theme::ACCENT_GREEN),
                                );
                                ui.label(
                                    RichText::new("当前已启用并在后台生效的触发器会响应前台游戏画面。")
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(theme::danger_button("停止截图器")).clicked() {
                                    self.send_cmd(
                                        client,
                                        "停止截图器",
                                        CoreCommand::SetCapturerActive(false),
                                    );
                                }
                            });
                        });
                    });
                } else if task_active {
                    theme::accent_card(ui, theme::ACCENT_SKY, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("任务执行中 · 实时触发通道由当前任务驱动")
                                        .size(14.5)
                                        .strong()
                                        .color(theme::ACCENT_SKY),
                                );
                                ui.label(
                                    RichText::new("自动剧情、自动吃药与快速传送可即时切换；自动拾取需在任务空闲时调整。")
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                        });
                    });
                } else {
                    theme::accent_card(ui, theme::ACCENT_AMBER, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("截图器尚未启动")
                                        .size(14.5)
                                        .strong()
                                        .color(theme::ACCENT_AMBER),
                                );
                                ui.label(
                                    RichText::new("下方开关与参数可随时配置；启动截图器后实时触发与游戏遮罩才会工作。")
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if ui.add(theme::success_button("启动截图器")).clicked() {
                                    self.send_cmd(
                                        client,
                                        "启动截图器",
                                        CoreCommand::SetCapturerActive(true),
                                    );
                                }
                                if ui.button("返回启动页").clicked() {
                                    self.active_tab = NavTab::Home;
                                }
                            });
                        });
                    });
                }

                ui.add_space(10.0);

                // 2. 自动拾取
                let mut auto_pick = self.pathing_auto_pick_draft;
                let mut pick_opts_changed = false;
                let mut expanded = self.trigger_pick_expanded;
                if Self::render_trigger_expander(
                    ui,
                    "自动拾取",
                    "根据白名单或黑名单模式识别拾取文本，并自动按拾取键（独立截图器与寻路期间均生效）",
                    !task_active,
                    &mut auto_pick,
                    &mut expanded,
                    |ui| {
                        ui.add_enabled_ui(!task_active, |ui| {
                            theme::setting_row(
                                ui,
                                "黑白名单模式",
                                "白名单模式仅拾取命中条目；黑名单模式除屏蔽词外全部拾取",
                                |ui| {
                                    for mode in [
                                        AutoPickListMode::Whitelist,
                                        AutoPickListMode::Blacklist,
                                    ] {
                                        if ui
                                            .selectable_label(
                                                self.auto_pick_mode_draft == mode,
                                                mode.label(),
                                            )
                                            .clicked()
                                        {
                                            self.auto_pick_mode_draft = mode;
                                            pick_opts_changed = true;
                                        }
                                    }
                                },
                            );

                            ui.add_space(6.0);
                            theme::hairline_divider(ui);
                            ui.add_space(6.0);

                            theme::setting_row(
                                ui,
                                "拾取按键与模糊匹配",
                                "自定义触发拾取/交互的键盘按键；模糊匹配可容忍少量 OCR 错字",
                                |ui| {
                                    if ui
                                        .checkbox(&mut self.auto_pick_fuzzy_draft, "模糊匹配")
                                        .changed()
                                    {
                                        pick_opts_changed = true;
                                    }
                                    ui.add_space(8.0);
                                    for key in ["F", "E", "G"] {
                                        if ui
                                            .selectable_label(
                                                self.auto_pick_key_draft.eq_ignore_ascii_case(key),
                                                key,
                                            )
                                            .clicked()
                                        {
                                            self.auto_pick_key_draft = key.to_string();
                                            pick_opts_changed = true;
                                        }
                                    }
                                },
                            );

                            ui.add_space(6.0);
                            theme::hairline_divider(ui);
                            ui.add_space(6.0);

                            theme::setting_row(
                                ui,
                                "快速识别模式 (rec-only)",
                                "直接裁剪交互白字行并跳过文字检测以降低延迟；若遇错字或误识别可关闭并回退经典 det+rec",
                                |ui| {
                                    if ui
                                        .checkbox(
                                            &mut self.auto_pick_rec_only_draft,
                                            "启用 rec-only 直识",
                                        )
                                        .changed()
                                    {
                                        pick_opts_changed = true;
                                    }
                                },
                            );

                            ui.add_space(6.0);
                            theme::hairline_divider(ui);
                            ui.add_space(6.0);

                            theme::setting_row(
                                ui,
                                "附加词条（白名单追加 / 黑名单屏蔽）",
                                "使用分号或逗号分隔多个词条，将与默认名单和 User/*.txt 合并",
                                |ui| {
                                    if ui.button("应用规则").clicked() {
                                        pick_opts_changed = true;
                                    }
                                    ui.add(
                                        egui::TextEdit::singleline(
                                            &mut self.auto_pick_custom_words_draft,
                                        )
                                        .desired_width(220.0)
                                        .hint_text("例如: 调查;晶蝶"),
                                    );
                                },
                            );
                        });
                    },
                ) {
                    self.pathing_auto_pick_draft = auto_pick;
                    self.send_cmd(
                        client,
                        "自动拾取",
                        CoreCommand::SetPathingAutoPick(auto_pick),
                    );
                }
                self.trigger_pick_expanded = expanded;
                if pick_opts_changed {
                    self.send_cmd(
                        client,
                        "更新自动拾取设置",
                        CoreCommand::SetAutoPickOptions {
                            mode: self.auto_pick_mode_draft,
                            fuzzy: self.auto_pick_fuzzy_draft,
                            key: self.auto_pick_key_draft.clone(),
                            custom_words: self.auto_pick_custom_words_draft.clone(),
                            rec_only: self.auto_pick_rec_only_draft,
                        },
                    );
                }

                ui.add_space(8.0);

                // 3. 自动剧情
                let mut auto_skip = self.auto_skip_draft;
                let mut skip_opts_changed = false;
                let mut skip_expanded = self.trigger_skip_expanded;
                if Self::render_trigger_expander(
                    ui,
                    "自动剧情",
                    "快速跳过对话文本、自动选择对话选项并点击黑屏过场（仅游戏位于前台时触发）",
                    true,
                    &mut auto_skip,
                    &mut skip_expanded,
                    |ui| {
                        theme::setting_row(
                            ui,
                            "快速跳过对话文本",
                            "对话播放期间按设定间隔自动按空格推进；关闭后仅保留自动选选项",
                            |ui| {
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                let resp = ui.add(
                                    egui::DragValue::new(&mut self.auto_skip_interval_ms_draft)
                                        .range(80..=2000)
                                        .speed(10),
                                );
                                if resp.changed() && !resp.has_focus() {
                                    skip_opts_changed = true;
                                }
                                ui.label(
                                    RichText::new("推进间隔").size(12.0).color(theme::TEXT_MUTED),
                                );
                                ui.add_space(8.0);
                                if ui
                                    .checkbox(
                                        &mut self.auto_skip_quick_advance_draft,
                                        "快速跳过对话",
                                    )
                                    .changed()
                                {
                                    skip_opts_changed = true;
                                }
                            },
                        );

                        ui.add_space(6.0);
                        theme::hairline_divider(ui);
                        ui.add_space(6.0);

                        theme::setting_row(
                            ui,
                            "对话选项选择策略",
                            "识别气泡/感叹号选项后等待延迟并点击；有自定义优先文本时优先匹配",
                            |ui| {
                                for mode in [
                                    AutoSkipOptionMode::First,
                                    AutoSkipOptionMode::Last,
                                    AutoSkipOptionMode::Disabled,
                                ] {
                                    if ui
                                        .selectable_label(
                                            self.auto_skip_option_mode_draft == mode,
                                            mode.label(),
                                        )
                                        .clicked()
                                    {
                                        self.auto_skip_option_mode_draft = mode;
                                        skip_opts_changed = true;
                                    }
                                }
                            },
                        );

                        ui.add_space(6.0);
                        theme::hairline_divider(ui);
                        ui.add_space(6.0);

                        theme::setting_row(
                            ui,
                            "选项延迟与自定义优先选项",
                            "延迟点击避免错过台词；优先文本可用分号分隔（如: 每日委托;探索派遣）",
                            |ui| {
                                if ui.button("应用设置").clicked() {
                                    skip_opts_changed = true;
                                }
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut self.auto_skip_custom_options_draft,
                                    )
                                    .desired_width(180.0)
                                    .hint_text("优先关键词(分号分隔)"),
                                );
                                ui.add_space(6.0);
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                let resp = ui.add(
                                    egui::DragValue::new(&mut self.auto_skip_option_delay_ms_draft)
                                        .range(0..=3000)
                                        .speed(20),
                                );
                                if resp.changed() && !resp.has_focus() {
                                    skip_opts_changed = true;
                                }
                                ui.label(
                                    RichText::new("选前延迟").size(12.0).color(theme::TEXT_MUTED),
                                );
                            },
                        );
                    },
                ) {
                    self.auto_skip_draft = auto_skip;
                    self.send_cmd(
                        client,
                        "自动剧情",
                        CoreCommand::SetAutoSkipEnabled(auto_skip),
                    );
                }
                self.trigger_skip_expanded = skip_expanded;
                if skip_opts_changed {
                    self.send_cmd(
                        client,
                        "更新自动剧情设置",
                        CoreCommand::SetAutoSkipOptions {
                            quick_advance: self.auto_skip_quick_advance_draft,
                            interval_ms: self.auto_skip_interval_ms_draft,
                            option_mode: self.auto_skip_option_mode_draft,
                            option_delay_ms: self.auto_skip_option_delay_ms_draft,
                            custom_options: self.auto_skip_custom_options_draft.clone(),
                            submit_goods: self.auto_skip_submit_goods_draft,
                        },
                    );
                }

                ui.add_space(8.0);

                // 4. 自动吃药 / 复活
                let mut auto_eat = self.auto_eat_draft;
                let mut eat_opts_changed = false;
                let mut eat_expanded = self.trigger_eat_expanded;
                if Self::render_trigger_expander(
                    ui,
                    "自动吃药 / 复活",
                    "检测到角色低血量或倒下且游戏位于前台时按 Z 使用便携营养袋",
                    true,
                    &mut auto_eat,
                    &mut eat_expanded,
                    |ui| {
                        theme::setting_row(
                            ui,
                            "吃药与复活冷却间隔",
                            "防止连续误触浪费料理；请提前在游戏内装备小道具「便携营养袋」",
                            |ui| {
                                if ui.button("应用设置").clicked() {
                                    eat_opts_changed = true;
                                }
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                ui.add(
                                    egui::DragValue::new(&mut self.auto_eat_revive_cooldown_ms_draft)
                                        .range(500..=15_000)
                                        .speed(50),
                                );
                                ui.label(
                                    RichText::new("复活冷却").size(12.0).color(theme::TEXT_MUTED),
                                );
                                ui.add_space(8.0);
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                ui.add(
                                    egui::DragValue::new(
                                        &mut self.auto_eat_recover_cooldown_ms_draft,
                                    )
                                    .range(300..=10_000)
                                    .speed(50),
                                );
                                ui.label(
                                    RichText::new("吃药冷却").size(12.0).color(theme::TEXT_MUTED),
                                );
                            },
                        );
                    },
                ) {
                    self.auto_eat_draft = auto_eat;
                    self.send_cmd(
                        client,
                        "自动吃药",
                        CoreCommand::SetAutoEatEnabled(auto_eat),
                    );
                }
                self.trigger_eat_expanded = eat_expanded;
                if eat_opts_changed {
                    self.send_cmd(
                        client,
                        "更新自动吃药设置",
                        CoreCommand::SetAutoEatOptions {
                            recover_cooldown_ms: self.auto_eat_recover_cooldown_ms_draft,
                            revive_cooldown_ms: self.auto_eat_revive_cooldown_ms_draft,
                        },
                    );
                }

                ui.add_space(8.0);

                // 5. 快速传送
                let mut quick_tp = self.quick_teleport_draft;
                let mut tp_opts_changed = false;
                let mut tp_expanded = self.trigger_tp_expanded;
                if Self::render_trigger_expander(
                    ui,
                    "快速传送",
                    "在大地图点击传送点或弹出候选列表时，自动点击右侧「传送」按钮",
                    true,
                    &mut quick_tp,
                    &mut tp_expanded,
                    |ui| {
                        theme::setting_row(
                            ui,
                            "按住 Alt 才触发快速传送",
                            "开启后平时查看地图不会自动传送，按住 Alt 点击图标才一键确认传送",
                            |ui| {
                                if ui
                                    .checkbox(
                                        &mut self.quick_teleport_require_alt_draft,
                                        "仅按住 Alt 时触发",
                                    )
                                    .changed()
                                {
                                    tp_opts_changed = true;
                                }
                            },
                        );

                        ui.add_space(6.0);
                        theme::hairline_divider(ui);
                        ui.add_space(6.0);

                        theme::setting_row(
                            ui,
                            "候选列表与弹出等待延迟",
                            "适当延后点击可避免列表未展开导致漏点传送按钮",
                            |ui| {
                                if ui.button("应用设置").clicked() {
                                    tp_opts_changed = true;
                                }
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                ui.add(
                                    egui::DragValue::new(
                                        &mut self.quick_teleport_wait_panel_delay_ms_draft,
                                    )
                                    .range(40..=1500)
                                    .speed(10),
                                );
                                ui.label(
                                    RichText::new("弹出等待").size(12.0).color(theme::TEXT_MUTED),
                                );
                                ui.add_space(8.0);
                                ui.label(RichText::new("ms").size(12.0).color(theme::TEXT_MUTED));
                                ui.add(
                                    egui::DragValue::new(
                                        &mut self.quick_teleport_list_click_delay_ms_draft,
                                    )
                                    .range(0..=1500)
                                    .speed(10),
                                );
                                ui.label(
                                    RichText::new("列表延迟").size(12.0).color(theme::TEXT_MUTED),
                                );
                            },
                        );
                    },
                ) {
                    self.quick_teleport_draft = quick_tp;
                    self.send_cmd(
                        client,
                        "快速传送",
                        CoreCommand::SetQuickTeleportEnabled(quick_tp),
                    );
                }
                self.trigger_tp_expanded = tp_expanded;
                if tp_opts_changed {
                    self.send_cmd(
                        client,
                        "更新快速传送设置",
                        CoreCommand::SetQuickTeleportOptions {
                            list_click_delay_ms: self.quick_teleport_list_click_delay_ms_draft,
                            wait_panel_delay_ms: self.quick_teleport_wait_panel_delay_ms_draft,
                            require_alt: self.quick_teleport_require_alt_draft,
                        },
                    );
                }

                ui.add_space(10.0);

                // 5. 后台技能 CD 悬浮提示 (SkillCdTrigger)
                let mut cd_enabled = self.skill_cd_draft.enabled;
                let mut cd_expanded = self.trigger_cd_expanded;
                let mut cd_opts_changed = false;
                if Self::render_trigger_expander(
                    ui,
                    "后台技能 CD 悬浮提示",
                    "切出后台时在透明遮罩上显示 1~4 号位角色 E 技能剩余冷却时间",
                    true,
                    &mut cd_enabled,
                    &mut cd_expanded,
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .checkbox(
                                    &mut self.skill_cd_draft.trigger_on_skill_use,
                                    "按 E 放技能立即记录",
                                )
                                .changed()
                            {
                                cd_opts_changed = true;
                            }
                            if ui
                                .checkbox(
                                    &mut self.skill_cd_draft.hide_when_zero,
                                    "冷却为 0 秒时隐藏",
                                )
                                .changed()
                            {
                                cd_opts_changed = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("X:");
                            ui.add(egui::DragValue::new(&mut self.skill_cd_draft.px).range(0.0..=1920.0).speed(2.0));
                            ui.label("Y:");
                            ui.add(egui::DragValue::new(&mut self.skill_cd_draft.py).range(0.0..=1080.0).speed(2.0));
                            ui.label("间距:");
                            ui.add(egui::DragValue::new(&mut self.skill_cd_draft.gap).range(0.0..=200.0).speed(0.5));
                            ui.label("缩放:");
                            ui.add(egui::DragValue::new(&mut self.skill_cd_draft.scale).range(0.4..=3.0).speed(0.05));
                            if ui.button("应用坐标/样式").clicked() {
                                cd_opts_changed = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("自定义 CD 覆盖:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.skill_cd_draft.custom_cd_rules)
                                    .hint_text("如 钟离:12,纳西妲:5")
                                    .desired_width(260.0),
                            );
                            if ui.button("应用规则").clicked() {
                                cd_opts_changed = true;
                            }
                        });
                    },
                ) {
                    self.skill_cd_draft.enabled = cd_enabled;
                    cd_opts_changed = true;
                }
                self.trigger_cd_expanded = cd_expanded;
                if cd_opts_changed {
                    self.send_cmd(
                        client,
                        "更新技能 CD 配置",
                        CoreCommand::SetSkillCdConfig(self.skill_cd_draft.clone()),
                    );
                }

                ui.add_space(10.0);

                // 6. 自动钓鱼实时触发器
                let mut fish_trigger = self.auto_fishing_trigger_draft;
                let mut fish_dummy_exp = false;
                if Self::render_trigger_expander(
                    ui,
                    "自动钓鱼实时触发器",
                    "捕获开启期间检测到游戏进入钓鱼界面后自动接管提竿与张力条控制",
                    false,
                    &mut fish_trigger,
                    &mut fish_dummy_exp,
                    |_| {},
                ) {
                    self.auto_fishing_trigger_draft = fish_trigger;
                    self.send_cmd(
                        client,
                        "自动钓鱼触发器",
                        CoreCommand::SetAutoFishingTriggerEnabled(fish_trigger),
                    );
                }

                ui.add_space(10.0);

                // 7. 大地图点位遮罩 (MapMask)
                let mut map_enabled = self.map_mask_draft.enabled;
                let mut map_exp = self.trigger_map_expanded;
                let mut map_changed = false;
                if Self::render_trigger_expander(
                    ui,
                    "地图点位遮罩 (MapMask)",
                    "在大地图画面实时计算视口并投射锚点、秘境与自定义标记到透明遮罩层",
                    true,
                    &mut map_enabled,
                    &mut map_exp,
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .checkbox(&mut self.map_mask_draft.show_waypoints, "显示传送锚点")
                                .changed()
                            {
                                map_changed = true;
                            }
                            if ui
                                .checkbox(&mut self.map_mask_draft.show_domains, "显示秘境图标")
                                .changed()
                            {
                                map_changed = true;
                            }
                        });
                        ui.label(
                            RichText::new("自定义标记 JSON（可选数组：[{\"name\":\"晶蝶\",\"x\":120,\"y\":-340}]）：")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.add(
                            egui::TextEdit::multiline(&mut self.map_mask_draft.custom_markers_json)
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        if ui.button("应用地图遮罩设置").clicked() {
                            map_changed = true;
                        }
                    },
                ) {
                    self.map_mask_draft.enabled = map_enabled;
                    map_changed = true;
                }
                self.trigger_map_expanded = map_exp;
                if map_changed {
                    self.send_cmd(
                        client,
                        "更新地图遮罩",
                        CoreCommand::SetMapMaskConfig(self.map_mask_draft.clone()),
                    );
                }

                ui.add_space(10.0);

                // 8. 自定义 HUD 文本/HTML 遮罩 (CustomHtmlMask)
                let mut html_enabled = self.html_mask_draft.enabled;
                let mut html_exp = self.trigger_html_expanded;
                let mut html_changed = false;
                if Self::render_trigger_expander(
                    ui,
                    "自定义悬浮文本遮罩 (HtmlMask)",
                    "在透明置顶遮罩渲染自定义提示面板（自动剥离 HTML 标签或渲染文本）与 JS 脚本图层",
                    true,
                    &mut html_enabled,
                    &mut html_exp,
                    |ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .checkbox(&mut self.html_mask_draft.click_through, "鼠标穿透")
                                .changed()
                            {
                                html_changed = true;
                            }
                            if ui.button("应用遮罩内容").clicked() {
                                html_changed = true;
                            }
                        });
                        ui.add(
                            egui::TextEdit::multiline(&mut self.html_mask_draft.template_text)
                                .desired_rows(3)
                                .desired_width(f32::INFINITY),
                        );
                    },
                ) {
                    self.html_mask_draft.enabled = html_enabled;
                    html_changed = true;
                }
                self.trigger_html_expanded = html_exp;
                if html_changed {
                    self.send_cmd(
                        client,
                        "更新自定义遮罩",
                        CoreCommand::SetHtmlMaskConfig(self.html_mask_draft.clone()),
                    );
                }

                ui.add_space(10.0);

                theme::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(format!(
                        "当前活动触发器租约 ({})",
                        snapshot.trigger_leases.len()
                    ))
                    .default_open(false)
                    .show(ui, |ui| {
                        if snapshot.trigger_leases.is_empty() {
                            ui.label(
                                RichText::new("当前没有活动任务租约。")
                                    .size(12.0)
                                    .color(theme::TEXT_MUTED),
                            );
                        } else {
                            for lease in &snapshot.trigger_leases {
                                ui.label(
                                    RichText::new(format!(
                                        "#{} {} · {}",
                                        lease.id, lease.name, lease.options
                                    ))
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                                );
                            }
                        }
                    });
                });
            });
    }

    fn render_tasks_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "独立任务",
            "一键执行日常领取、探索派遣、自动烹饪、自动砍树、自动采矿与自动钓鱼等独立任务",
        );

        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if snapshot.selected_window.is_none() {
                    theme::accent_card(ui, theme::ACCENT_AMBER, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new("尚未绑定游戏窗口")
                                        .size(14.0)
                                        .strong()
                                        .color(theme::ACCENT_AMBER),
                                );
                                ui.label(
                                    RichText::new("选择目标游戏窗口后即可运行下方独立任务。")
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                );
                            });
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                self.render_window_picker(
                                    ui,
                                    client,
                                    snapshot,
                                    250.0,
                                    "tasks_window_selector",
                                );
                            });
                        });
                    });
                    ui.add_space(10.0);
                }

                self.render_active_task_banner(ui, client, snapshot);

                ui.columns(2, |cols| {
                    // 左列：自动战斗、领取、烹饪、砍树、钓鱼
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动战斗");
                        ui.label(
                            RichText::new("自动识别队伍角色并执行对应战斗策略，支持结束检测与战后拾取。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            let selected_label = if self.auto_fight_strategy_draft.trim().is_empty()
                            {
                                "自动匹配队伍策略".to_string()
                            } else {
                                self.auto_fight_strategy_draft.clone()
                            };
                            egui::ComboBox::from_id_salt("tasks_fight_strategy")
                                .width(170.0)
                                .selected_text(selected_label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.auto_fight_strategy_draft,
                                        String::new(),
                                        "自动匹配队伍策略",
                                    );
                                    for name in &snapshot.fight_strategies {
                                        ui.selectable_value(
                                            &mut self.auto_fight_strategy_draft,
                                            name.clone(),
                                            name,
                                        );
                                    }
                                });
                            if ui.button("刷新").clicked() {
                                self.send_cmd(
                                    client,
                                    "刷新战斗策略",
                                    CoreCommand::RefreshFightStrategies,
                                );
                            }
                            ui.label(RichText::new("超时(s):").size(12.0).color(theme::TEXT_MUTED));
                            ui.add(
                                egui::DragValue::new(&mut self.auto_fight_timeout_secs_draft)
                                    .range(10..=1800)
                                    .speed(5),
                            );
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始战斗"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "开始自动战斗",
                                    CoreCommand::StartAutoFight {
                                        strategy: self.auto_fight_strategy_draft.clone(),
                                        timeout_secs: self.auto_fight_timeout_secs_draft,
                                    },
                                );
                            }
                        });
                    });
                    cols[0].add_space(6.0);

                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "一键领取奖励");
                        ui.label(
                            RichText::new("从上到下自动点击当前界面中的可领取图标。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("领取当前页"))
                                .on_hover_text(format!(
                                    "单次最多点击 {} 次，超时 {} 秒",
                                    snapshot.config.task_limits.reward_claim_max_clicks,
                                    snapshot.config.task_limits.reward_claim_timeout_ms / 1000
                                ))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "领取当前页",
                                    CoreCommand::ClaimCurrentPageRewards,
                                );
                            }
                            if ui
                                .add_enabled(!task_active, egui::Button::new("持续领取可见页"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "持续领取可见页",
                                    CoreCommand::ClaimVisiblePageRewards,
                                );
                            }
                        });
                    });
                    cols[0].add_space(6.0);

                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动烹饪");
                        ui.label(
                            RichText::new("手动开始烹饪后，自动识别最佳熟度条并按空格。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始烹饪"))
                                .clicked()
                            {
                                self.send_cmd(client, "开始烹饪", CoreCommand::StartAutoCook);
                            }
                            let mut stop_on_recover = self.auto_cook_stop_on_recover_draft;
                            if ui
                                .add_enabled(
                                    !task_active,
                                    egui::Checkbox::new(&mut stop_on_recover, "再次烹饪按钮出现后结束"),
                                )
                                .changed()
                            {
                                self.auto_cook_stop_on_recover_draft = stop_on_recover;
                                self.send_cmd(
                                    client,
                                    "烹饪结束条件",
                                    CoreCommand::SetAutoCookStopOnRecover(stop_on_recover),
                                );
                            }
                        });
                    });
                    cols[0].add_space(6.0);

                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动砍树（王树瑞佑）");
                        ui.label(
                            RichText::new("检测到已装备王树瑞佑后按 Z，可选重登刷新。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始砍树"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "自动砍树",
                                    CoreCommand::StartAutoWood {
                                        verify_gain: self.auto_wood_verify_gain,
                                    },
                                );
                            }
                            let mut verify_gain = self.auto_wood_verify_gain;
                            if ui
                                .add_enabled(
                                    !task_active,
                                    egui::Checkbox::new(&mut verify_gain, "验证收益后重登刷新"),
                                )
                                .changed()
                            {
                                self.auto_wood_verify_gain = verify_gain;
                            }
                        });
                    });
                    cols[0].add_space(6.0);

                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动钓鱼（单竿 / 连续抛竿）");
                        ui.label(
                            RichText::new("单次适合手动抛竿后接管；连续钓鱼支持自动长按抛竿并循环多条鱼。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("单次钓鱼"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "自动钓鱼",
                                    CoreCommand::StartFishing {
                                        dry_run: self.fishing_dry_run_draft,
                                    },
                                );
                            }
                            if ui
                                .add_enabled(!task_active, egui::Button::new("连续自动钓鱼"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "连续自动钓鱼",
                                    CoreCommand::StartContinuousFishing {
                                        dry_run: self.fishing_dry_run_draft,
                                    },
                                );
                            }
                            let mut dry_run = self.fishing_dry_run_draft;
                            if ui
                                .add_enabled(
                                    !task_active,
                                    egui::Checkbox::new(&mut dry_run, "预演（不发按键）"),
                                )
                                .changed()
                            {
                                self.fishing_dry_run_draft = dry_run;
                                self.send_cmd(
                                    client,
                                    "钓鱼预演",
                                    CoreCommand::SetFishingDryRun(dry_run),
                                );
                            }
                        });
                    });

                    // 右列：派遣、开箱、采矿、圣遗物预览
                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "一键探索派遣");
                        ui.label(
                            RichText::new("打开派遣界面后，自动点击「全部领取」并「再次派遣」。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("一键派遣"))
                                .on_hover_text("最多各点击一次，窗口失焦或取消时立即停止")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "一键派遣",
                                    CoreCommand::StartOneKeyExpedition,
                                );
                            }
                        });
                    });
                    cols[1].add_space(6.0);

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "自动开箱");
                        ui.label(
                            RichText::new("开启当前视野中的单个宝箱，失焦或切菜单立即停止。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开启当前目标"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "自动开箱",
                                    CoreCommand::OpenCurrentChest,
                                );
                            }
                        });
                    });
                    cols[1].add_space(6.0);

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "自动采矿（莉奈娅）");
                        ui.label(
                            RichText::new("需切换角色莉奈娅；瞄准开元素视野并自动锁定矿石挖掘。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始采矿"))
                                .clicked()
                            {
                                self.send_cmd(client, "自动采矿", CoreCommand::StartMining);
                            }
                            if ui
                                .add_enabled(!task_active, egui::Button::new("只读探测目标"))
                                .on_hover_text("只识别矿石坐标，不移动鼠标也不发送按键")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "采矿只读探测",
                                    CoreCommand::ProbeMining,
                                );
                            }
                        });
                        if snapshot.cv_debug.source_label.starts_with("自动采矿") {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(format!(
                                    "{} ({:.1} ms)",
                                    snapshot.cv_debug.source_label,
                                    snapshot.cv_debug.elapsed_ms.unwrap_or(0.0)
                                ))
                                .size(12.0)
                                .color(theme::ACCENT_SKY),
                            );
                            if let Some(text) = &snapshot.cv_debug.ocr_text {
                                ui.label(RichText::new(text).monospace().size(11.5));
                            }
                        }
                    });
                    cols[1].add_space(6.0);

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "圣遗物分解（预览与执行）");
                        ui.label(
                            RichText::new("支持只读统计预览，或按 1~4 星上限自动快速选择并点击分解。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始分解预览"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "分解预览",
                                    CoreCommand::StartArtifactSalvagePreview,
                                );
                            }
                            ui.label("最高星级:");
                            for star in 1..=4u8 {
                                if ui
                                    .selectable_label(
                                        self.macro_cfg_draft.salvage_max_star == star,
                                        format!("{star}★"),
                                    )
                                    .clicked()
                                {
                                    self.macro_cfg_draft.salvage_max_star = star;
                                    self.send_cmd(
                                        client,
                                        "保存分解星级",
                                        CoreCommand::SetMacroConfig(self.macro_cfg_draft.clone()),
                                    );
                                }
                            }
                            if ui
                                .add_enabled(!task_active, theme::danger_button("执行自动分解"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "执行圣遗物分解",
                                    CoreCommand::StartArtifactSalvageExecute {
                                        max_star: self.macro_cfg_draft.salvage_max_star.clamp(1, 4),
                                    },
                                );
                            }
                        });
                    });
                });

                ui.add_space(8.0);

                // 高频日常：自动秘境 & 自动地脉花
                ui.columns(2, |cols| {
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动秘境（AutoDomain）");
                        ui.label(
                            RichText::new("自动传送到秘境门口进本、清怪、领石化古树（支持浓缩/原粹）并连续刷取。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("秘境:");
                            let dom_label = if self.auto_domain_draft.domain_name.trim().is_empty() {
                                "原地直接开刷".to_string()
                            } else {
                                self.auto_domain_draft.domain_name.clone()
                            };
                            egui::ComboBox::from_id_salt("tasks_auto_domain_name")
                                .width(170.0)
                                .selected_text(dom_label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.auto_domain_draft.domain_name,
                                        String::new(),
                                        "原地直接开刷",
                                    );
                                    for name in &snapshot.domain_names {
                                        ui.selectable_value(
                                            &mut self.auto_domain_draft.domain_name,
                                            name.clone(),
                                            name,
                                        );
                                    }
                                });
                            ui.label("轮数:");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_domain_draft.rounds)
                                    .range(1..=99)
                                    .speed(0.2),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.auto_domain_draft.prefer_condensed, "优先浓缩树脂");
                            ui.label("策略:");
                            egui::ComboBox::from_id_salt("tasks_auto_domain_strat")
                                .width(130.0)
                                .selected_text(if self.auto_domain_draft.strategy.is_empty() {
                                    "自动匹配队伍"
                                } else {
                                    &self.auto_domain_draft.strategy
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.auto_domain_draft.strategy,
                                        String::new(),
                                        "自动匹配队伍",
                                    );
                                    for s in &snapshot.fight_strategies {
                                        ui.selectable_value(
                                            &mut self.auto_domain_draft.strategy,
                                            s.clone(),
                                            s,
                                        );
                                    }
                                });
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始自动秘境"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动自动秘境",
                                    CoreCommand::StartAutoDomain(self.auto_domain_draft.clone()),
                                );
                            }
                            if ui.button("保存配置").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存自动秘境配置",
                                    CoreCommand::SetAutoDomainConfig(self.auto_domain_draft.clone()),
                                );
                            }
                        });
                    });

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "自动地脉花（AutoLeyLine）");
                        ui.label(
                            RichText::new("按国家与花型自动跑地脉路线、清怪开树领取奖励。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label("国家:");
                            egui::ComboBox::from_id_salt("tasks_leyline_country")
                                .width(90.0)
                                .selected_text(&self.auto_ley_line_draft.country)
                                .show_ui(ui, |ui| {
                                    for c in ["蒙德", "璃月", "稻妻", "须弥", "枫丹", "纳塔", "挪德卡莱"] {
                                        ui.selectable_value(
                                            &mut self.auto_ley_line_draft.country,
                                            c.to_string(),
                                            c,
                                        );
                                    }
                                });
                            ui.label("类型:");
                            egui::ComboBox::from_id_salt("tasks_leyline_type")
                                .width(100.0)
                                .selected_text(&self.auto_ley_line_draft.ley_line_type)
                                .show_ui(ui, |ui| {
                                    for t in ["启示之花", "藏金之花"] {
                                        ui.selectable_value(
                                            &mut self.auto_ley_line_draft.ley_line_type,
                                            t.to_string(),
                                            t,
                                        );
                                    }
                                });
                            ui.label("次数:");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_ley_line_draft.count)
                                    .range(1..=40)
                                    .speed(0.2),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.auto_ley_line_draft.prefer_condensed, "优先浓缩树脂");
                        });
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始地脉花"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动自动地脉花",
                                    CoreCommand::StartAutoLeyLineOutcrop(
                                        self.auto_ley_line_draft.clone(),
                                    ),
                                );
                            }
                            if ui.button("保存配置").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存地脉花配置",
                                    CoreCommand::SetAutoLeyLineConfig(
                                        self.auto_ley_line_draft.clone(),
                                    ),
                                );
                            }
                        });
                    });
                });

                ui.add_space(8.0);

                // 快速生活辅助与快捷操作宏
                theme::card(ui, |ui| {
                    theme::card_title(ui, "快捷生活辅助与操作宏");
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("一键进出尘歌壶"))
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "一键进出尘歌壶",
                                CoreCommand::StartQuickSereniteaPot,
                            );
                        }
                        if ui
                            .add_enabled(!task_active, egui::Button::new("快速购买/买空"))
                            .clicked()
                        {
                            self.send_cmd(client, "快速购买", CoreCommand::StartQuickBuy);
                        }
                        if ui
                            .add_enabled(!task_active, egui::Button::new("快速锻造领取"))
                            .clicked()
                        {
                            self.send_cmd(client, "快速锻造", CoreCommand::StartQuickForge);
                        }
                        if ui
                            .add_enabled(!task_active, egui::Button::new("圣遗物快捷强化"))
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "圣遗物快捷强化",
                                CoreCommand::RunQuickEnhanceArtifact,
                            );
                        }
                        if ui
                            .add_enabled(!task_active, egui::Button::new("一键转身"))
                            .clicked()
                        {
                            self.send_cmd(client, "一键转身", CoreCommand::RunTurnAroundMacro);
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label("强化等待(ms):");
                        let d_resp = ui.add(
                            egui::DragValue::new(&mut self.macro_cfg_draft.enhance_wait_delay_ms)
                                .range(0..=2000)
                                .speed(10),
                        );
                        ui.label("转身偏移(dx):");
                        let t_resp = ui.add(
                            egui::DragValue::new(&mut self.macro_cfg_draft.turn_around_mouse_dx)
                                .range(-2000..=2000)
                                .speed(10),
                        );
                        if d_resp.drag_stopped() || t_resp.drag_stopped() || ui.button("保存宏参数").clicked() {
                            self.send_cmd(
                                client,
                                "保存宏参数",
                                CoreCommand::SetMacroConfig(self.macro_cfg_draft.clone()),
                            );
                        }
                    });
                });

                ui.add_space(8.0);

                // 自动首领讨伐 & 幽境危战
                ui.columns(2, |cols| {
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动首领讨伐 (AutoBoss)");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("地区:");
                            egui::ComboBox::from_id_salt("boss_country_combo")
                                .width(85.0)
                                .selected_text(&self.auto_boss_draft.country)
                                .show_ui(ui, |ui| {
                                    for (c, bosses) in BOSS_GROUPS {
                                        if ui
                                            .selectable_label(self.auto_boss_draft.country == *c, *c)
                                            .clicked()
                                        {
                                            self.auto_boss_draft.country = (*c).to_string();
                                            if let Some(first) = bosses.first() {
                                                self.auto_boss_draft.boss_name = (*first).to_string();
                                            }
                                        }
                                    }
                                });
                            ui.label("Boss:");
                            let bosses = BOSS_GROUPS
                                .iter()
                                .find(|(c, _)| *c == self.auto_boss_draft.country)
                                .map(|(_, b)| *b)
                                .unwrap_or(BOSS_GROUPS[0].1);
                            egui::ComboBox::from_id_salt("boss_name_combo")
                                .width(135.0)
                                .selected_text(&self.auto_boss_draft.boss_name)
                                .show_ui(ui, |ui| {
                                    for b in bosses {
                                        if ui
                                            .selectable_label(self.auto_boss_draft.boss_name == *b, *b)
                                            .clicked()
                                        {
                                            self.auto_boss_draft.boss_name = (*b).to_string();
                                        }
                                    }
                                });
                        });
                        ui.horizontal(|ui| {
                            ui.checkbox(&mut self.auto_boss_draft.specify_run_count, "限次数");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_boss_draft.rounds)
                                    .range(1..=40)
                                    .speed(0.5),
                            );
                            ui.checkbox(
                                &mut self.auto_boss_draft.return_to_statue_after_each,
                                "回神像等待",
                            );
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始讨伐"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动首领讨伐",
                                    CoreCommand::StartAutoBoss(self.auto_boss_draft.clone()),
                                );
                            }
                            if ui.button("保存").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存首领配置",
                                    CoreCommand::SetAutoBossConfig(self.auto_boss_draft.clone()),
                                );
                            }
                        });
                    });

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "幽境危战 (AutoStygian)");
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.label("轮数:");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_stygian_draft.rounds)
                                    .range(1..=30)
                                    .speed(0.5),
                            );
                            ui.checkbox(
                                &mut self.auto_stygian_draft.prefer_condensed,
                                "优先浓缩树脂",
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("战斗策略:");
                            egui::ComboBox::from_id_salt("stygian_strat_combo")
                                .width(150.0)
                                .selected_text(if self.auto_stygian_draft.strategy.is_empty() {
                                    "自动默认策略"
                                } else {
                                    &self.auto_stygian_draft.strategy
                                })
                                .show_ui(ui, |ui| {
                                    if ui
                                        .selectable_label(
                                            self.auto_stygian_draft.strategy.is_empty(),
                                            "自动默认策略",
                                        )
                                        .clicked()
                                    {
                                        self.auto_stygian_draft.strategy.clear();
                                    }
                                    for s in &snapshot.fight_strategies {
                                        if ui
                                            .selectable_label(
                                                self.auto_stygian_draft.strategy == *s,
                                                s,
                                            )
                                            .clicked()
                                        {
                                            self.auto_stygian_draft.strategy = s.clone();
                                        }
                                    }
                                });
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始幽境危战"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动幽境危战",
                                    CoreCommand::StartAutoStygian(self.auto_stygian_draft.clone()),
                                );
                            }
                            if ui.button("保存").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存幽境危战配置",
                                    CoreCommand::SetAutoStygianConfig(
                                        self.auto_stygian_draft.clone(),
                                    ),
                                );
                            }
                        });
                    });
                });

                ui.add_space(8.0);

                // 自动音游 & 批量使用兑换码
                ui.columns(2, |cols| {
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "自动音游 (AutoMusicGame)");
                        ui.label(
                            RichText::new("检测 6 轨音符按键区域（A/S/D/J/K/L）蓝色通道实现点按/长按")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                        ui.horizontal(|ui| {
                            ui.label("最短按住(ms):");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_music_draft.hold_min_ms)
                                    .range(40..=300)
                                    .speed(5),
                            );
                        });
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("启动自动演奏"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动自动音游",
                                    CoreCommand::StartAutoMusicGame(self.auto_music_draft.clone()),
                                );
                            }
                            if ui.button("保存参数").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存音游配置",
                                    CoreCommand::SetAutoMusicGameConfig(
                                        self.auto_music_draft.clone(),
                                    ),
                                );
                            }
                        });
                    });

                    theme::card(&mut cols[1], |ui| {
                        theme::card_title(ui, "批量使用兑换码 (UseRedeemCode)");
                        ui.add(
                            egui::TextEdit::multiline(&mut self.redeem_codes_draft.codes_text)
                                .hint_text("每行或逗号分隔输入多个兑换码，如 GENSHINGIFT")
                                .desired_rows(2)
                                .desired_width(f32::INFINITY),
                        );
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("开始批量兑换"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "使用兑换码",
                                    CoreCommand::StartUseRedeemCode(
                                        self.redeem_codes_draft.clone(),
                                    ),
                                );
                            }
                            if ui.button("保存列表").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存兑换码",
                                    CoreCommand::SetUseRedeemCodeConfig(
                                        self.redeem_codes_draft.clone(),
                                    ),
                                );
                            }
                        });
                    });
                });

                ui.add_space(8.0);

                // 角色养成快照 & 刷本规划精简视图
                theme::card(ui, |ui| {
                    ui.horizontal(|ui| {
                        theme::card_title(ui, "角色养成识别与每日刷本规划");
                        if ui
                            .add_enabled(!task_active, theme::primary_button("识别当前角色面板"))
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "识别角色养成信息",
                                CoreCommand::ProbeCharacterProfile,
                            );
                        }
                    });
                    if let Some(profile) = &snapshot.last_character_profile {
                        ui.label(
                            RichText::new(&profile.summary)
                                .size(12.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                    } else {
                        ui.label(
                            RichText::new("打开游戏角色属性/武器/天赋界面后点击“识别当前角色面板”汇总属性、武器与天赋；秘境与周本刷取可直接在一键一条龙中编排。")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    }
                });

                if let Some(report) = &snapshot.last_task_report {
                    ui.add_space(10.0);
                    self.render_last_task_report(ui, report);
                }

                if let Some(preview) = &snapshot.last_salvage_preview_report {
                    ui.add_space(10.0);
                    self.render_salvage_preview_report(ui, preview);
                }
            });
    }

    fn render_last_task_report(&self, ui: &mut egui::Ui, report: &bgi_control::TaskReport) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::card_title(ui, "最近任务结果");
                theme::badge(
                    ui,
                    &format!("{:?}", report.outcome),
                    theme::ACCENT_SKY,
                    Color32::from_rgba_unmultiplied(56, 189, 248, 30),
                );
                ui.label(
                    RichText::new(format!(
                        "「{}」· 完成 {} 轮 · {} ms · 阶段 {}",
                        report.task_name, report.runs_completed, report.elapsed_ms, report.stage
                    ))
                    .size(12.5)
                    .color(theme::TEXT_SECONDARY),
                );
            });
            if let Some(index) = report.current_index {
                ui.label(
                    RichText::new(format!("停止/失败点位: {}/{}", index, report.total_points))
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
            }
            if let Some(failure) = &report.failure {
                ui.label(
                    RichText::new(failure)
                        .size(12.5)
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            }
        });
    }

    fn render_salvage_preview_report(
        &self,
        ui: &mut egui::Ui,
        preview: &bgi_control::SalvagePreviewReport,
    ) {
        theme::card(ui, |ui| {
            theme::card_title(ui, "圣遗物分解预览报告（只读未分解）");
            ui.label(
                RichText::new(format!(
                    "状态: {:?} | 页数: {} | 滚屏: {} | 候选: {} | 跳过(空{} 锁{} 选{} 五星{} 重叠{})",
                    preview.stop_reason,
                    preview.pages_seen,
                    preview.interactions_used,
                    preview.candidates.len(),
                    preview.skipped.empty,
                    preview.skipped.locked,
                    preview.skipped.selected,
                    preview.skipped.five_star,
                    preview.skipped.overlapping
                ))
                .size(12.0)
                .color(theme::TEXT_SECONDARY),
            );
            if let Some(failure) = &preview.failure {
                ui.label(RichText::new(failure).color(Color32::from_rgb(248, 113, 113)));
            }
            if !preview.candidates.is_empty() {
                ui.add_space(4.0);
                egui::ScrollArea::vertical()
                    .id_salt("salvage_preview_candidates")
                    .max_height(150.0)
                    .show(ui, |ui| {
                        for c in &preview.candidates {
                            ui.label(
                                RichText::new(format!(
                                    "#{} 页{} 格{} ({}行{}列) {}星 置信度 {:.3}",
                                    c.id,
                                    c.position.page + 1,
                                    c.position.slot,
                                    c.position.row + 1,
                                    c.position.column + 1,
                                    c.star,
                                    c.confidence
                                ))
                                .monospace()
                                .size(12.0),
                            );
                        }
                    });
            }
        });
    }

    /// 配置组页：左列表 + 右详情（支持分组管理、行内编排、JS 参数弹窗与仓库批量添加）。
    fn render_script_group_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "配置组管理",
            "管理 User/ScriptGroup/*.json，支持多类型项目串联、仓库多选批量添加、排序与 JS 动态配置",
        );

        let avail = ui.available_size();
        let left_w = 248.0;
        let right_w = (avail.x - left_w - 14.0).max(320.0);

        ui.horizontal_top(|ui| {
            // 左侧：配置组列表
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            theme::card_title(
                                ui,
                                &format!("配置组 ({})", snapshot.script_groups.len()),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui.button("刷新").clicked() {
                                        self.send_cmd(
                                            client,
                                            "刷新配置组",
                                            CoreCommand::RefreshScriptGroups,
                                        );
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);

                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_group_name)
                                    .desired_width(142.0)
                                    .hint_text("输入新配置组名"),
                            );
                            if ui.button("新建").clicked() {
                                let name = self.new_group_name.trim().to_string();
                                if !name.is_empty() {
                                    self.selected_script_group = name.clone();
                                    self.send_cmd(
                                        client,
                                        "新建配置组",
                                        CoreCommand::CreateScriptGroup { name },
                                    );
                                    self.new_group_name.clear();
                                }
                            }
                        });

                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_list_scroll")
                            .max_height((avail.y - 120.0).max(200.0))
                            .show(ui, |ui| {
                                if snapshot.script_groups.is_empty() {
                                    ui.label(
                                        RichText::new("暂无配置组，请在上方新建或点击刷新")
                                            .size(12.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                                for group in &snapshot.script_groups {
                                    let selected = self.selected_script_group == group.name;
                                    let running = snapshot
                                        .script_group_progress
                                        .as_ref()
                                        .is_some_and(|p| p.group_name == group.name);
                                    let fill = if selected {
                                        Color32::from_rgba_unmultiplied(59, 130, 246, 48)
                                    } else {
                                        theme::BG_CARD_ALT
                                    };
                                    let stroke = if selected {
                                        Stroke::new(1.0, theme::ACCENT_SKY)
                                    } else {
                                        Stroke::new(1.0, theme::BORDER_SUBTLE)
                                    };
                                    let resp = egui::Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(10, 7))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.horizontal(|ui| {
                                                if running {
                                                    let (r, _) = ui.allocate_exact_size(
                                                        Vec2::splat(8.0),
                                                        egui::Sense::hover(),
                                                    );
                                                    ui.painter().circle_filled(
                                                        r.center(),
                                                        3.5,
                                                        theme::ACCENT_GREEN,
                                                    );
                                                }
                                                ui.label(
                                                    RichText::new(&group.name)
                                                        .strong()
                                                        .color(theme::TEXT_PRIMARY),
                                                );
                                            });
                                            ui.label(
                                                RichText::new(format!(
                                                    "启用 {} / 共 {} 项",
                                                    group.enabled_count, group.project_count
                                                ))
                                                .size(11.5)
                                                .color(theme::TEXT_SECONDARY),
                                            );
                                        })
                                        .response
                                        .interact(egui::Sense::click());
                                    if resp.clicked() {
                                        self.selected_script_group = group.name.clone();
                                        self.sg_rename_open = false;
                                        self.sg_duplicate_open = false;
                                    }
                                    ui.add_space(4.0);
                                }
                            });
                    });
                },
            );

            // 右侧：选中配置组详情
            ui.allocate_ui_with_layout(
                Vec2::new(right_w, avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    let selected_name = self.selected_script_group.clone();
                    let Some(group) = snapshot
                        .script_groups
                        .iter()
                        .find(|g| g.name == selected_name)
                        .cloned()
                    else {
                        theme::card(ui, |ui| {
                            ui.label(
                                RichText::new("请在左侧选择一个配置组查看项目并启动。")
                                    .size(14.0)
                                    .color(theme::TEXT_SECONDARY),
                            );
                        });
                        return;
                    };

                    let is_running = snapshot.script_group_progress.is_some();

                    // 顶部操作栏
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(
                                    RichText::new(&group.name)
                                        .size(17.0)
                                        .strong()
                                        .color(theme::TEXT_PRIMARY),
                                );
                                ui.label(
                                    RichText::new(format!(
                                        "共 {} 个项目 · {} 个已启用",
                                        group.project_count, group.enabled_count
                                    ))
                                    .size(12.0)
                                    .color(theme::TEXT_SECONDARY),
                                );
                            });

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(!is_running, egui::Button::new("删除组"))
                                        .clicked()
                                    {
                                        self.send_cmd(
                                            client,
                                            "删除配置组",
                                            CoreCommand::DeleteScriptGroup {
                                                name: group.name.clone(),
                                            },
                                        );
                                        self.selected_script_group.clear();
                                    }
                                    if ui
                                        .add_enabled(!is_running, egui::Button::new("重命名"))
                                        .clicked()
                                    {
                                        self.sg_rename_open = !self.sg_rename_open;
                                        self.sg_duplicate_open = false;
                                        self.sg_rename_draft = group.name.clone();
                                    }
                                    if ui.button("复制").clicked() {
                                        self.sg_duplicate_open = !self.sg_duplicate_open;
                                        self.sg_rename_open = false;
                                        self.sg_duplicate_draft = format!("{}_副本", group.name);
                                    }
                                    if is_running {
                                        if ui.add(theme::danger_button("停止配置组")).clicked() {
                                            self.send_cmd(
                                                client,
                                                "停止配置组",
                                                CoreCommand::StopScriptGroup,
                                            );
                                        }
                                    } else {
                                        let from_index = self
                                            .script_group_from_index
                                            .trim()
                                            .parse::<i32>()
                                            .ok();
                                        let btn_label = match from_index {
                                            Some(idx) => format!("从第 {idx} 项启动"),
                                            None => "启动配置组".to_string(),
                                        };
                                        if ui.add(theme::success_button(&btn_label)).clicked() {
                                            self.send_cmd(
                                                client,
                                                "启动配置组",
                                                CoreCommand::StartScriptGroup {
                                                    name: group.name.clone(),
                                                    from_index,
                                                },
                                            );
                                        }
                                        ui.add(
                                            egui::TextEdit::singleline(
                                                &mut self.script_group_from_index,
                                            )
                                            .desired_width(52.0)
                                            .hint_text("序号"),
                                        )
                                        .on_hover_text("可选：输入起始项目序号用于断点续跑，留空从头执行");
                                    }
                                },
                            );
                        });

                        if self.sg_rename_open && !is_running {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label("重命名为:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.sg_rename_draft)
                                        .desired_width(200.0),
                                );
                                if ui.add(theme::primary_button("确认重命名")).clicked() {
                                    let new_name = self.sg_rename_draft.trim().to_string();
                                    if !new_name.is_empty() {
                                        self.send_cmd(
                                            client,
                                            "重命名配置组",
                                            CoreCommand::RenameScriptGroup {
                                                old_name: group.name.clone(),
                                                new_name: new_name.clone(),
                                            },
                                        );
                                        self.selected_script_group = new_name;
                                        self.sg_rename_open = false;
                                    }
                                }
                                if ui.button("取消").clicked() {
                                    self.sg_rename_open = false;
                                }
                            });
                        }

                        if self.sg_duplicate_open {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label("复制为新组名:");
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.sg_duplicate_draft)
                                        .desired_width(200.0),
                                );
                                if ui.add(theme::primary_button("确认复制")).clicked() {
                                    let new_name = self.sg_duplicate_draft.trim().to_string();
                                    if !new_name.is_empty() {
                                        self.send_cmd(
                                            client,
                                            "复制配置组",
                                            CoreCommand::DuplicateScriptGroup {
                                                source_name: group.name.clone(),
                                                new_name: new_name.clone(),
                                            },
                                        );
                                        self.selected_script_group = new_name;
                                        self.sg_duplicate_open = false;
                                    }
                                }
                                if ui.button("取消").clicked() {
                                    self.sg_duplicate_open = false;
                                }
                            });
                        }

                        if let Some(progress) = &snapshot.script_group_progress {
                            ui.add_space(6.0);
                            let total = progress.project_total.max(1);
                            let idx = (progress.project_index + 1).min(total);
                            let frac = idx as f32 / total as f32;
                            ui.add(
                                egui::ProgressBar::new(frac)
                                    .text(format!(
                                        "正在执行：{}/{total} · {}（第 {} 轮）",
                                        idx, progress.project_name, progress.run_num
                                    ))
                                    .animate(true),
                            );
                        }
                    });

                    ui.add_space(8.0);

                    // 添加项目入口栏
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    !is_running,
                                    theme::primary_button("+ 从仓库批量添加项目"),
                                )
                                .clicked()
                            {
                                self.sg_picker_open = true;
                            }
                            if ui.button("去地图追踪库选路线").clicked() {
                                self.path_target_group = group.name.clone();
                                self.active_tab = NavTab::Pathing;
                            }
                            if ui.button("去 JS / 键鼠库").clicked() {
                                self.path_target_group = group.name.clone();
                                self.active_tab = NavTab::Scripts;
                            }
                        });
                    });

                    ui.add_space(8.0);

                    // 项目列表
                    theme::card(ui, |ui| {
                        theme::card_title(ui, "包含项目");
                        ui.add_space(4.0);
                        let list_h = (avail.y - 255.0).max(180.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_projects_scroll")
                            .max_height(list_h)
                            .show(ui, |ui| {
                                if group.projects.is_empty() {
                                    ui.label(
                                        RichText::new("此配置组还没有项目，可点击上方“+ 从仓库批量添加项目”。")
                                            .size(12.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                                let proj_count = group.projects.len();
                                for (pos, project) in group.projects.iter().enumerate() {
                                    let (type_fg, type_bg) = match project.project_type.as_str() {
                                        "Pathing" => (
                                            theme::ACCENT_SKY,
                                            Color32::from_rgba_unmultiplied(56, 189, 248, 30),
                                        ),
                                        "Javascript" => (
                                            theme::ACCENT_AMBER,
                                            Color32::from_rgba_unmultiplied(245, 158, 11, 30),
                                        ),
                                        "KeyMouse" => (
                                            theme::ACCENT_PURPLE,
                                            Color32::from_rgba_unmultiplied(168, 85, 247, 30),
                                        ),
                                        _ => (theme::TEXT_SECONDARY, theme::BG_CARD_ALT),
                                    };
                                    egui::Frame::new()
                                        .fill(theme::BG_CARD_ALT)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(10, 6))
                                        .show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                let mut enabled = project.enabled;
                                                if ui
                                                    .add_enabled(
                                                        !is_running,
                                                        egui::Checkbox::new(&mut enabled, ""),
                                                    )
                                                    .on_hover_text("启用 / 禁用此项目")
                                                    .changed()
                                                {
                                                    self.send_cmd(
                                                        client,
                                                        "切换项目启用状态",
                                                        CoreCommand::ToggleScriptGroupProject {
                                                            group: group.name.clone(),
                                                            index: project.index,
                                                            enabled,
                                                        },
                                                    );
                                                }
                                                ui.label(
                                                    RichText::new(format!("#{}", project.index))
                                                        .monospace()
                                                        .size(12.0)
                                                        .color(theme::TEXT_MUTED),
                                                );
                                                theme::badge(
                                                    ui,
                                                    &project.project_type,
                                                    type_fg,
                                                    type_bg,
                                                );
                                                ui.label(
                                                    RichText::new(&project.name)
                                                        .color(if project.enabled {
                                                            theme::TEXT_PRIMARY
                                                        } else {
                                                            theme::TEXT_MUTED
                                                        }),
                                                );
                                                if !project.folder_name.is_empty() {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "({})",
                                                            project.folder_name
                                                        ))
                                                        .size(11.5)
                                                        .color(theme::TEXT_MUTED),
                                                    );
                                                }
                                                if project.run_num > 1 {
                                                    theme::badge(
                                                        ui,
                                                        &format!("×{}", project.run_num),
                                                        theme::ACCENT_GREEN,
                                                        Color32::from_rgba_unmultiplied(
                                                            34, 197, 94, 28,
                                                        ),
                                                    );
                                                }
                                                if project.js_script_settings.is_some() {
                                                    theme::badge(
                                                        ui,
                                                        "已配参",
                                                        theme::ACCENT_AMBER,
                                                        Color32::from_rgba_unmultiplied(
                                                            245, 158, 11, 25,
                                                        ),
                                                    );
                                                }

                                                ui.with_layout(
                                                    egui::Layout::right_to_left(egui::Align::Center),
                                                    |ui| {
                                                        if ui
                                                            .add_enabled(
                                                                !is_running,
                                                                egui::Button::new("移除"),
                                                            )
                                                            .clicked()
                                                        {
                                                            self.send_cmd(
                                                                client,
                                                                "移除项目",
                                                                CoreCommand::RemoveScriptGroupProject {
                                                                    group: group.name.clone(),
                                                                    index: project.index,
                                                                },
                                                            );
                                                        }
                                                        if ui
                                                            .add_enabled(
                                                                !is_running && project.enabled,
                                                                egui::Button::new("从此项运行"),
                                                            )
                                                            .clicked()
                                                        {
                                                            self.send_cmd(
                                                                client,
                                                                "从此项运行",
                                                                CoreCommand::StartScriptGroup {
                                                                    name: group.name.clone(),
                                                                    from_index: Some(project.index),
                                                                },
                                                            );
                                                        }
                                                        if ui
                                                            .add_enabled(
                                                                !is_running,
                                                                egui::Button::new("⚙ 参数"),
                                                            )
                                                            .clicked()
                                                        {
                                                            self.open_group_project_settings(
                                                                &group.name,
                                                                project,
                                                                snapshot,
                                                            );
                                                        }
                                                        if pos + 1 < proj_count
                                                            && ui
                                                                .add_enabled(
                                                                    !is_running,
                                                                    egui::Button::new("↓"),
                                                                )
                                                                .clicked()
                                                        {
                                                            let target_index =
                                                                group.projects[pos + 1].index;
                                                            self.send_cmd(
                                                                client,
                                                                "下移项目",
                                                                CoreCommand::MoveScriptGroupProject {
                                                                    group: group.name.clone(),
                                                                    index: project.index,
                                                                    target_index,
                                                                },
                                                            );
                                                        }
                                                        if pos > 0
                                                            && ui
                                                                .add_enabled(
                                                                    !is_running,
                                                                    egui::Button::new("↑"),
                                                                )
                                                                .clicked()
                                                        {
                                                            let target_index =
                                                                group.projects[pos - 1].index;
                                                            self.send_cmd(
                                                                client,
                                                                "上移项目",
                                                                CoreCommand::MoveScriptGroupProject {
                                                                    group: group.name.clone(),
                                                                    index: project.index,
                                                                    target_index,
                                                                },
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            });
                    });
                },
            );
        });
    }

    fn render_sg_picker_modal(
        &mut self,
        ctx: &egui::Context,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        if !self.sg_picker_open {
            return;
        }
        let target_group = self.selected_script_group.clone();
        if target_group.is_empty() {
            self.sg_picker_open = false;
            return;
        }
        let mut open = true;
        egui::Window::new(format!("从仓库批量添加项目 -> 「{target_group}」"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(Vec2::new(660.0, 500.0))
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    for (tab_idx, label) in [
                        (0usize, format!("地图路线 ({})", snapshot.paths.len())),
                        (1usize, format!("JS 脚本 ({})", snapshot.js_scripts.len())),
                        (2usize, format!("键鼠宏 ({})", snapshot.key_mouse_scripts.len())),
                        (3usize, "Shell / 手动".to_string()),
                    ] {
                        if ui
                            .selectable_label(self.sg_picker_tab == tab_idx, label)
                            .clicked()
                        {
                            self.sg_picker_tab = tab_idx;
                        }
                    }
                });
                ui.separator();

                let filter_lower = self.sg_picker_filter.trim().to_ascii_lowercase();
                match self.sg_picker_tab {
                    0 => {
                        self.path_cache
                            .ensure_picker_filtered(&self.sg_picker_filter, &self.sg_picker_folder);
                        let picker_count = self.path_cache.picker_filtered.len();
                        ui.horizontal(|ui| {
                            egui::ComboBox::from_id_salt("sg_picker_path_folder")
                                .width(200.0)
                                .selected_text(match self.sg_picker_folder.as_str() {
                                    "" => format!("全部分类 ({})", snapshot.paths.len()),
                                    "__ROOT__" => "根目录".to_string(),
                                    other => other.to_string(),
                                })
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        &mut self.sg_picker_folder,
                                        String::new(),
                                        format!("全部分类 ({})", snapshot.paths.len()),
                                    );
                                    for opt in &self.path_cache.picker_folder_options {
                                        ui.selectable_value(
                                            &mut self.sg_picker_folder,
                                            opt.full_path.clone(),
                                            &opt.label,
                                        );
                                    }
                                });
                            ui.add(
                                egui::TextEdit::singleline(&mut self.sg_picker_filter)
                                    .desired_width(210.0)
                                    .hint_text("搜索路线名或路径..."),
                            );
                            if ui.button("全选当前").clicked() {
                                for &idx in &self.path_cache.picker_filtered {
                                    if let Some(p) = snapshot.paths.get(idx) {
                                        self.sg_picker_selected_paths.insert(p.file_path.clone());
                                    }
                                }
                            }
                            if ui.button("清空").clicked() {
                                self.sg_picker_selected_paths.clear();
                            }
                        });
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_picker_paths_scroll")
                            .max_height(320.0)
                            .auto_shrink([false, false])
                            .show_rows(ui, PICKER_PATH_ROW_HEIGHT, picker_count, |ui, row_range| {
                                ui.set_width(ui.available_width());
                                if snapshot.paths.is_empty() {
                                    ui.label("尚未扫描到路线，请先在「地图追踪」页选择路径目录。");
                                    return;
                                }
                                let row_w = ui.available_width();
                                for filtered_pos in row_range {
                                    let Some(&idx) = self.path_cache.picker_filtered.get(filtered_pos)
                                    else {
                                        continue;
                                    };
                                    let Some(p) = snapshot.paths.get(idx) else {
                                        continue;
                                    };
                                    let entry = self.path_cache.entries.get(idx);
                                    let folder_label = entry
                                        .map(|e| {
                                            if e.folder.is_empty() {
                                                "根目录"
                                            } else {
                                                e.folder.as_str()
                                            }
                                        })
                                        .unwrap_or("");
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(row_w, PICKER_PATH_ROW_HEIGHT),
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            let mut checked =
                                                self.sg_picker_selected_paths.contains(&p.file_path);
                                            if ui.checkbox(&mut checked, "").changed() {
                                                if checked {
                                                    self.sg_picker_selected_paths
                                                        .insert(p.file_path.clone());
                                                } else {
                                                    self.sg_picker_selected_paths
                                                        .remove(&p.file_path);
                                                }
                                            }
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{folder_label} · {} 点位",
                                                            p.waypoint_count
                                                        ))
                                                        .size(11.5)
                                                        .color(theme::TEXT_MUTED),
                                                    );
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&p.name)
                                                                .color(theme::TEXT_PRIMARY),
                                                        )
                                                        .truncate(),
                                                    )
                                                    .on_hover_text(&p.file_path);
                                                },
                                            );
                                        },
                                    );
                                }
                            });
                        ui.separator();
                        ui.horizontal(|ui| {
                            let count = self.sg_picker_selected_paths.len();
                            if ui
                                .add_enabled(
                                    count > 0,
                                    theme::primary_button(&format!("批量加入配置组 ({count})")),
                                )
                                .clicked()
                            {
                                let items: Vec<BatchScriptGroupProject> = self
                                    .sg_picker_selected_paths
                                    .iter()
                                    .map(|fp| {
                                        let (folder_name, name) =
                                            split_pathing_folder_and_name(fp);
                                        BatchScriptGroupProject {
                                            project_type: "Pathing".to_string(),
                                            folder_name,
                                            name,
                                            js_script_settings: None,
                                        }
                                    })
                                    .collect();
                                self.send_cmd(
                                    client,
                                    "批量添加路线到配置组",
                                    CoreCommand::BatchAddScriptGroupProjects {
                                        group: target_group.clone(),
                                        items,
                                    },
                                );
                                self.sg_picker_selected_paths.clear();
                                self.sg_picker_open = false;
                            }
                        });
                    }
                    1 => {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.sg_picker_filter)
                                    .desired_width(260.0)
                                    .hint_text("搜索 JS 脚本名称/目录/简介..."),
                            );
                            if ui.button("全选").clicked() {
                                for js in &snapshot.js_scripts {
                                    self.sg_picker_selected_js.insert(js.folder_name.clone());
                                }
                            }
                            if ui.button("清空").clicked() {
                                self.sg_picker_selected_js.clear();
                            }
                        });
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_picker_js_scroll")
                            .max_height(330.0)
                            .show(ui, |ui| {
                                for js in &snapshot.js_scripts {
                                    if !filter_lower.is_empty()
                                        && !js.name.to_ascii_lowercase().contains(&filter_lower)
                                        && !js
                                            .folder_name
                                            .to_ascii_lowercase()
                                            .contains(&filter_lower)
                                        && !js
                                            .description
                                            .to_ascii_lowercase()
                                            .contains(&filter_lower)
                                    {
                                        continue;
                                    }
                                    let mut checked =
                                        self.sg_picker_selected_js.contains(&js.folder_name);
                                    ui.horizontal(|ui| {
                                        if ui.checkbox(&mut checked, &js.name).changed() {
                                            if checked {
                                                self.sg_picker_selected_js
                                                    .insert(js.folder_name.clone());
                                            } else {
                                                self.sg_picker_selected_js.remove(&js.folder_name);
                                            }
                                        }
                                        ui.label(
                                            RichText::new(format!(
                                                "v{} ({})",
                                                js.version, js.folder_name
                                            ))
                                            .size(11.5)
                                            .color(theme::TEXT_MUTED),
                                        );
                                        if js.has_settings {
                                            theme::badge(
                                                ui,
                                                "可配参",
                                                theme::ACCENT_AMBER,
                                                Color32::from_rgba_unmultiplied(245, 158, 11, 25),
                                            );
                                        }
                                    });
                                }
                            });
                        ui.separator();
                        let count = self.sg_picker_selected_js.len();
                        if ui
                            .add_enabled(
                                count > 0,
                                theme::primary_button(&format!("批量加入配置组 ({count})")),
                            )
                            .clicked()
                        {
                            let items: Vec<BatchScriptGroupProject> = snapshot
                                .js_scripts
                                .iter()
                                .filter(|js| self.sg_picker_selected_js.contains(&js.folder_name))
                                .map(|js| BatchScriptGroupProject {
                                    project_type: "Javascript".to_string(),
                                    folder_name: js.folder_name.clone(),
                                    name: js.name.clone(),
                                    js_script_settings: if js.has_settings {
                                        Some(js.user_settings.clone())
                                    } else {
                                        None
                                    },
                                })
                                .collect();
                            self.send_cmd(
                                client,
                                "批量添加 JS 到配置组",
                                CoreCommand::BatchAddScriptGroupProjects {
                                    group: target_group.clone(),
                                    items,
                                },
                            );
                            self.sg_picker_selected_js.clear();
                            self.sg_picker_open = false;
                        }
                    }
                    2 => {
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.sg_picker_filter)
                                    .desired_width(260.0)
                                    .hint_text("搜索键鼠宏名称..."),
                            );
                            if ui.button("全选").clicked() {
                                for km in &snapshot.key_mouse_scripts {
                                    self.sg_picker_selected_km.insert(km.clone());
                                }
                            }
                            if ui.button("清空").clicked() {
                                self.sg_picker_selected_km.clear();
                            }
                        });
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_picker_km_scroll")
                            .max_height(330.0)
                            .show(ui, |ui| {
                                for km in &snapshot.key_mouse_scripts {
                                    if !filter_lower.is_empty()
                                        && !km.to_ascii_lowercase().contains(&filter_lower)
                                    {
                                        continue;
                                    }
                                    let mut checked = self.sg_picker_selected_km.contains(km);
                                    if ui.checkbox(&mut checked, km).changed() {
                                        if checked {
                                            self.sg_picker_selected_km.insert(km.clone());
                                        } else {
                                            self.sg_picker_selected_km.remove(km);
                                        }
                                    }
                                }
                            });
                        ui.separator();
                        let count = self.sg_picker_selected_km.len();
                        if ui
                            .add_enabled(
                                count > 0,
                                theme::primary_button(&format!("批量加入配置组 ({count})")),
                            )
                            .clicked()
                        {
                            let items: Vec<BatchScriptGroupProject> = self
                                .sg_picker_selected_km
                                .iter()
                                .map(|km| BatchScriptGroupProject {
                                    project_type: "KeyMouse".to_string(),
                                    folder_name: km.clone(),
                                    name: km.clone(),
                                    js_script_settings: None,
                                })
                                .collect();
                            self.send_cmd(
                                client,
                                "批量添加键鼠宏到配置组",
                                CoreCommand::BatchAddScriptGroupProjects {
                                    group: target_group.clone(),
                                    items,
                                },
                            );
                            self.sg_picker_selected_km.clear();
                            self.sg_picker_open = false;
                        }
                    }
                    _ => {
                        ui.label(
                            RichText::new("适用于 Shell 命令或手动指定相对路径：")
                                .size(12.5)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("类型:");
                            egui::ComboBox::from_id_salt("sg_manual_proj_type")
                                .width(115.0)
                                .selected_text(&self.new_project_type)
                                .show_ui(ui, |ui| {
                                    for kind in ["Shell", "Pathing", "Javascript", "KeyMouse"] {
                                        ui.selectable_value(
                                            &mut self.new_project_type,
                                            kind.to_string(),
                                            kind,
                                        );
                                    }
                                });
                        });
                        ui.horizontal(|ui| {
                            ui.label("目录(可选):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_project_folder)
                                    .desired_width(320.0)
                                    .hint_text("相对文件夹（Shell 留空）"),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("名称/命令:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_project_name)
                                    .desired_width(320.0)
                                    .hint_text("脚本名 / 文件名 / cmd 命令"),
                            );
                        });
                        ui.add_space(8.0);
                        if ui.add(theme::primary_button("添加到配置组")).clicked() {
                            let pname = self.new_project_name.trim().to_string();
                            if !pname.is_empty() {
                                self.send_cmd(
                                    client,
                                    "添加项目",
                                    CoreCommand::AddScriptGroupProject {
                                        group: target_group.clone(),
                                        project_type: self.new_project_type.trim().to_string(),
                                        folder_name: self.new_project_folder.trim().to_string(),
                                        name: pname,
                                    },
                                );
                                self.new_project_name.clear();
                                self.sg_picker_open = false;
                            }
                        }
                    }
                }
            });
        if !open {
            self.sg_picker_open = false;
        }
    }

    fn open_standalone_js_settings(&mut self, js: &JsScriptSummary) {
        self.settings_modal = Some(SettingsEditModal {
            title: format!("JS 参数设置 - {}", js.name),
            target: SettingsModalTarget::StandaloneJs {
                folder_name: js.folder_name.clone(),
            },
            controls: js.controls.clone(),
            values: js.user_settings.clone(),
            run_num: 1,
        });
    }

    fn open_group_project_settings(
        &mut self,
        group: &str,
        project: &ScriptGroupProjectSummary,
        snapshot: &UiSnapshot,
    ) {
        let matched_js = if project.project_type == "Javascript" {
            snapshot.js_scripts.iter().find(|js| {
                (!project.folder_name.is_empty() && js.folder_name == project.folder_name)
                    || js.name == project.name
            })
        } else {
            None
        };
        let controls = matched_js
            .map(|js| js.controls.clone())
            .unwrap_or_default();
        let mut merged_values = matched_js
            .map(|js| js.user_settings.clone())
            .unwrap_or_else(|| serde_json::Value::Object(Default::default()));
        if let (Some(base), Some(serde_json::Value::Object(saved))) = (
            merged_values.as_object_mut(),
            project.js_script_settings.as_ref(),
        ) {
            for (k, v) in saved {
                base.insert(k.clone(), v.clone());
            }
        }
        self.settings_modal = Some(SettingsEditModal {
            title: format!("项目参数 - {}", project.name),
            target: SettingsModalTarget::GroupProject {
                group: group.to_string(),
                index: project.index,
                is_js: project.project_type == "Javascript",
            },
            controls,
            values: merged_values,
            run_num: project.run_num.max(1),
        });
    }

    fn render_settings_modal(&mut self, ctx: &egui::Context, client: &ControlClient) {
        let Some(mut modal) = self.settings_modal.take() else {
            return;
        };
        let mut open = true;
        let mut keep_open = true;
        egui::Window::new(&modal.title)
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size(Vec2::new(500.0, 440.0))
            .show(ctx, |ui| {
                if let SettingsModalTarget::GroupProject { .. } = &modal.target {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("执行次数:").strong());
                        ui.add(
                            egui::DragValue::new(&mut modal.run_num)
                                .range(1..=999)
                                .speed(0.2)
                                .suffix(" 次"),
                        );
                    });
                    ui.separator();
                }

                egui::ScrollArea::vertical()
                    .id_salt("js_settings_modal_scroll")
                    .max_height(330.0)
                    .show(ui, |ui| {
                        if modal.controls.is_empty() {
                            ui.label(
                                RichText::new("此项目未定义 settings.json 参数控件。")
                                    .size(12.5)
                                    .color(theme::TEXT_MUTED),
                            );
                        } else {
                            render_settings_ui_controls(ui, &modal.controls, &mut modal.values);
                        }
                    });

                ui.separator();
                ui.horizontal(|ui| {
                    if !modal.controls.is_empty() && ui.button("恢复默认").clicked() {
                        modal.values = default_values_from_controls(&modal.controls);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("取消").clicked() {
                            keep_open = false;
                        }
                        if ui.add(theme::primary_button("保存配置")).clicked() {
                            match &modal.target {
                                SettingsModalTarget::StandaloneJs { folder_name } => {
                                    self.send_cmd(
                                        client,
                                        "保存 JS 参数配置",
                                        CoreCommand::SaveJsStandaloneSettings {
                                            folder_name: folder_name.clone(),
                                            settings: modal.values.clone(),
                                        },
                                    );
                                }
                                SettingsModalTarget::GroupProject {
                                    group,
                                    index,
                                    is_js,
                                } => {
                                    let js_settings = if *is_js && !modal.controls.is_empty() {
                                        Some(modal.values.clone())
                                    } else {
                                        None
                                    };
                                    self.send_cmd(
                                        client,
                                        "更新项目参数",
                                        CoreCommand::UpdateScriptGroupProject {
                                            group: group.clone(),
                                            index: *index,
                                            run_num: modal.run_num.max(1),
                                            js_script_settings: js_settings,
                                        },
                                    );
                                }
                            }
                            keep_open = false;
                        }
                    });
                });
            });
        if open && keep_open {
            self.settings_modal = Some(modal);
        }
    }

    fn render_scripts_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "JS 脚本与键鼠宏库",
            "浏览 User/JsScript 与 User/KeyMouseScript；支持动态参数表单、目录导入、拖拽导入与一键入组",
        );

        let busy = snapshot.task_state.is_task_active()
            || snapshot.script_group_progress.is_some()
            || snapshot.active_script_name.is_some();

        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.script_filter)
                        .desired_width(220.0)
                        .hint_text("搜索 JS 脚本 / 键鼠宏..."),
                );
                if ui.button("导入 JS 文件夹").clicked() {
                    self.send_cmd(
                        client,
                        "导入 JS 脚本目录",
                        CoreCommand::BrowseImportJsScriptDir,
                    );
                }
                if ui.button("打开 JsScript 目录").clicked() {
                    self.send_cmd(
                        client,
                        "打开 JS 目录",
                        CoreCommand::OpenJsScriptDir,
                    );
                }
                if ui.button("刷新库").clicked() {
                    self.send_cmd(client, "刷新脚本库", CoreCommand::RefreshJsScripts);
                }
                ui.separator();
                ui.label("加入目标组:");
                egui::ComboBox::from_id_salt("scripts_target_group")
                    .width(135.0)
                    .selected_text(if self.path_target_group.is_empty() {
                        "无配置组".to_string()
                    } else {
                        self.path_target_group.clone()
                    })
                    .show_ui(ui, |ui| {
                        for g in &snapshot.script_groups {
                            ui.selectable_value(
                                &mut self.path_target_group,
                                g.name.clone(),
                                &g.name,
                            );
                        }
                    });
            });
            ui.label(
                RichText::new("提示：可直接把包含 manifest.json 的 JS 文件夹拖拽到窗口中导入。")
                    .size(11.5)
                    .color(theme::TEXT_MUTED),
            );
        });

        if !snapshot.invalid_js_scripts.is_empty() {
            ui.add_space(6.0);
            theme::accent_card(ui, theme::ACCENT_AMBER, |ui| {
                ui.label(
                    RichText::new(format!(
                        "发现 {} 个无法加载的 JS 脚本目录：",
                        snapshot.invalid_js_scripts.len()
                    ))
                    .strong()
                    .color(theme::ACCENT_AMBER),
                );
                for bad in &snapshot.invalid_js_scripts {
                    ui.label(
                        RichText::new(format!("• {} — {}", bad.folder_name, bad.error))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                }
            });
        }

        ui.add_space(8.0);
        let filter_lower = self.script_filter.trim().to_ascii_lowercase();
        let avail_h = ui.available_height();

        egui::ScrollArea::vertical()
            .id_salt("scripts_tab_scroll")
            .max_height(avail_h.max(220.0))
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::card_title(
                        ui,
                        &format!("独立 JS 脚本 ({})", snapshot.js_scripts.len()),
                    );
                    ui.add_space(6.0);
                    if snapshot.js_scripts.is_empty() {
                        ui.label(
                            RichText::new(
                                "User/JsScript 下暂无有效脚本，可点击“导入 JS 文件夹”或直接拖入。",
                            )
                            .size(12.5)
                            .color(theme::TEXT_MUTED),
                        );
                    }
                    for js in &snapshot.js_scripts {
                        if !filter_lower.is_empty()
                            && !js.name.to_ascii_lowercase().contains(&filter_lower)
                            && !js.folder_name.to_ascii_lowercase().contains(&filter_lower)
                            && !js.description.to_ascii_lowercase().contains(&filter_lower)
                        {
                            continue;
                        }
                        egui::Frame::new()
                            .fill(theme::BG_CARD_ALT)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.vertical(|ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(&js.name).strong().size(14.0));
                                            if !js.version.is_empty() {
                                                theme::badge(
                                                    ui,
                                                    &format!("v{}", js.version),
                                                    theme::ACCENT_SKY,
                                                    Color32::from_rgba_unmultiplied(
                                                        56, 189, 248, 25,
                                                    ),
                                                );
                                            }
                                            if js.has_settings {
                                                theme::badge(
                                                    ui,
                                                    &format!("{} 项参数", js.controls.len()),
                                                    theme::ACCENT_AMBER,
                                                    Color32::from_rgba_unmultiplied(
                                                        245, 158, 11, 25,
                                                    ),
                                                );
                                            }
                                        });
                                        let desc = if js.description.trim().is_empty() {
                                            format!("目录: {}", js.folder_name)
                                        } else {
                                            format!("{} · 目录: {}", js.description, js.folder_name)
                                        };
                                        ui.label(
                                            RichText::new(desc)
                                                .size(12.0)
                                                .color(theme::TEXT_SECONDARY),
                                        );
                                    });
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add_enabled(
                                                    !busy,
                                                    theme::success_button("▶ 运行"),
                                                )
                                                .clicked()
                                            {
                                                self.send_cmd(
                                                    client,
                                                    &format!("运行 JS「{}」", js.name),
                                                    CoreCommand::StartJsScript {
                                                        folder_name: js.folder_name.clone(),
                                                    },
                                                );
                                            }
                                            if !self.path_target_group.is_empty()
                                                && ui.button("+ 配置组").clicked()
                                            {
                                                self.send_cmd(
                                                    client,
                                                    "添加 JS 到配置组",
                                                    CoreCommand::BatchAddScriptGroupProjects {
                                                        group: self.path_target_group.clone(),
                                                        items: vec![BatchScriptGroupProject {
                                                            project_type: "Javascript".to_string(),
                                                            folder_name: js.folder_name.clone(),
                                                            name: js.name.clone(),
                                                            js_script_settings: if js.has_settings {
                                                                Some(js.user_settings.clone())
                                                            } else {
                                                                None
                                                            },
                                                        }],
                                                    },
                                                );
                                            }
                                            if js.has_settings && ui.button("⚙ 参数").clicked() {
                                                self.open_standalone_js_settings(js);
                                            }
                                        },
                                    );
                                });
                            });
                        ui.add_space(4.0);
                    }
                });

                ui.add_space(8.0);

                theme::card(ui, |ui| {
                    theme::card_title(
                        ui,
                        &format!("键鼠脚本 ({})", snapshot.key_mouse_scripts.len()),
                    );
                    ui.add_space(6.0);
                    for km in &snapshot.key_mouse_scripts {
                        if !filter_lower.is_empty()
                            && !km.to_ascii_lowercase().contains(&filter_lower)
                        {
                            continue;
                        }
                        ui.horizontal(|ui| {
                            theme::badge(
                                ui,
                                "KeyMouse",
                                theme::ACCENT_PURPLE,
                                Color32::from_rgba_unmultiplied(168, 85, 247, 30),
                            );
                            ui.label(km);
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if ui
                                        .add_enabled(!busy, egui::Button::new("▶ 回放"))
                                        .clicked()
                                    {
                                        self.send_cmd(
                                            client,
                                            &format!("回放键鼠「{km}」"),
                                            CoreCommand::StartKeyMouseScript { name: km.clone() },
                                        );
                                    }
                                    if !self.path_target_group.is_empty()
                                        && ui.button("+ 配置组").clicked()
                                    {
                                        self.send_cmd(
                                            client,
                                            "添加键鼠宏到配置组",
                                            CoreCommand::BatchAddScriptGroupProjects {
                                                group: self.path_target_group.clone(),
                                                items: vec![BatchScriptGroupProject {
                                                    project_type: "KeyMouse".to_string(),
                                                    folder_name: km.clone(),
                                                    name: km.clone(),
                                                    js_script_settings: None,
                                                }],
                                            },
                                        );
                                    }
                                },
                            );
                        });
                        ui.add_space(3.0);
                    }
                });
            });
    }

    fn render_pathing_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "地图追踪 / 自动寻路",
            "按目录浏览、搜索并启动路线，支持原生选目录、拖拽导入 .json 与多选批量加入配置组",
        );

        let task_active = snapshot.task_state.is_task_active();
        let active_summary = snapshot
            .active_path_file
            .as_deref()
            .and_then(|f| snapshot.paths.iter().find(|p| p.file_path == f));

        // 顶部选中路线与执行控制卡片
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    if let Some(p) = active_summary {
                        ui.label(
                            RichText::new(format!("当前路线：{}", p.name))
                                .size(15.5)
                                .strong()
                                .color(theme::TEXT_PRIMARY),
                        );
                        ui.label(
                            RichText::new(format!(
                                "点位 {} · 基础可执行 {} · {}",
                                p.waypoint_count, p.supported_count, p.file_path
                            ))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                        );
                    } else {
                        ui.label(
                            RichText::new("尚未选择路线")
                                .size(15.0)
                                .strong()
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.label(
                            RichText::new("请先选择路线目录或在下方列表中点击任意路线。")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if task_active {
                        if ui.add(theme::danger_button("停止寻路")).clicked() {
                            self.send_cmd(client, "停止任务", CoreCommand::StopPathing);
                        }
                    } else if ui
                        .add_enabled(
                            active_summary.is_some(),
                            theme::success_button("启动寻路 (F8)"),
                        )
                        .clicked()
                    {
                        self.send_cmd(client, "启动基础寻路", CoreCommand::StartBasicPathing);
                    }
                });
            });

            if let TaskState::Pathing {
                task_name,
                current_index,
                total_points,
                ..
            } = &snapshot.task_state
            {
                ui.add_space(6.0);
                let total = (*total_points).max(1);
                let frac = (*current_index as f32 / total as f32).clamp(0.0, 1.0);
                ui.add(
                    egui::ProgressBar::new(frac)
                        .text(format!("正在执行「{task_name}」: 点位 {current_index}/{total_points}"))
                        .animate(true),
                );
            }

            ui.add_space(6.0);
            ui.separator();
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("执行策略:").strong());
                ui.label("连续轮数");
                let runs_resp = ui.add_enabled(
                    !task_active,
                    egui::DragValue::new(&mut self.pathing_runs_draft)
                        .range(0..=u32::MAX)
                        .speed(0.25)
                        .custom_formatter(|value, _| {
                            if value == 0.0 {
                                "无限".to_owned()
                            } else {
                                format!("{value:.0}")
                            }
                        }),
                );
                if runs_resp.drag_stopped() || (runs_resp.changed() && !runs_resp.dragged()) {
                    self.send_cmd(
                        client,
                        "设置连续轮数",
                        CoreCommand::SetPathingRuns(self.pathing_runs_draft),
                    );
                }

                ui.label("轮间延迟");
                let delay_resp = ui.add_enabled(
                    !task_active,
                    egui::DragValue::new(&mut self.pathing_loop_delay_ms_draft)
                        .range(0..=u64::MAX)
                        .speed(25.0)
                        .suffix(" ms"),
                );
                if delay_resp.drag_stopped() || (delay_resp.changed() && !delay_resp.dragged()) {
                    self.send_cmd(
                        client,
                        "设置轮间延迟",
                        CoreCommand::SetPathingLoopDelayMs(self.pathing_loop_delay_ms_draft),
                    );
                }

                let mut wait_for_loading = self.pathing_wait_for_loading_draft;
                if ui
                    .add_enabled(
                        !task_active,
                        egui::Checkbox::new(&mut wait_for_loading, "等待加载"),
                    )
                    .changed()
                {
                    self.pathing_wait_for_loading_draft = wait_for_loading;
                    self.send_cmd(
                        client,
                        "设置等待加载",
                        CoreCommand::SetPathingWaitForLoading(wait_for_loading),
                    );
                }

                let mut auto_pick = self.pathing_auto_pick_draft;
                if ui
                    .add_enabled(
                        !task_active,
                        egui::Checkbox::new(&mut auto_pick, "自动拾取"),
                    )
                    .changed()
                {
                    self.pathing_auto_pick_draft = auto_pick;
                    self.send_cmd(
                        client,
                        "设置自动拾取",
                        CoreCommand::SetPathingAutoPick(auto_pick),
                    );
                }
            });
        });

        ui.add_space(8.0);

        // 目录快捷操作条
        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("路线目录:").strong());
                let dir_text = if snapshot.config.pathing_dir.is_empty() {
                    "未设置（点击右侧“选择目录”或直接拖入 .json）"
                } else {
                    snapshot.config.pathing_dir.as_str()
                };
                ui.label(
                    RichText::new(dir_text)
                        .size(12.0)
                        .color(theme::TEXT_SECONDARY),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("刷新路线").clicked() {
                        self.send_cmd(client, "刷新路径", CoreCommand::RefreshPaths);
                    }
                    if ui.button("打开目录").clicked() {
                        self.send_cmd(client, "打开路径目录", CoreCommand::OpenPathingDir);
                    }
                    if ui.button("导入路线 (.json)").clicked() {
                        self.send_cmd(
                            client,
                            "导入地图路线",
                            CoreCommand::BrowseImportPathingFiles,
                        );
                    }
                    if ui.add(theme::primary_button("选择目录")).clicked() {
                        self.send_cmd(client, "选择路径目录", CoreCommand::BrowsePathingDir);
                    }
                });
            });
        });

        ui.add_space(8.0);

        // 左目录树 + 右路线多选列表（缓存过滤 + 虚拟滚动，支持 5000+ 路线流畅浏览）
        self.path_cache.ensure_main_filtered(
            &self.path_filter,
            &self.path_folder_filter,
            self.path_folder_direct_only,
        );
        let total_filtered = self.path_cache.main_filtered.len();
        let avail = ui.available_size();
        let tree_w = 240.0;
        let list_w = (avail.x - tree_w - 14.0).max(320.0);
        let mut pending_cmd: Option<(&'static str, CoreCommand)> = None;

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(tree_w, avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    theme::card(ui, |ui| {
                        ui.horizontal(|ui| {
                            theme::card_title(
                                ui,
                                &format!("目录分类 ({})", self.path_cache.folder_count),
                            );
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !self.expanded_path_folders.is_empty()
                                        && ui
                                            .small_button("全部收起")
                                            .on_hover_text("折叠所有子目录节点")
                                            .clicked()
                                    {
                                        self.expanded_path_folders.clear();
                                    }
                                },
                            );
                        });
                        ui.checkbox(&mut self.path_folder_direct_only, "仅显示本级路线（不含子目录）");
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("path_folder_tree_scroll")
                            .max_height((avail.y - 84.0).max(160.0))
                            .show(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        self.path_folder_filter.is_empty(),
                                        format!("全部路线 ({})", snapshot.paths.len()),
                                    )
                                    .clicked()
                                {
                                    self.path_folder_filter.clear();
                                }
                                if self.path_cache.root_direct_count > 0
                                    && ui
                                        .selectable_label(
                                            self.path_folder_filter == "__ROOT__",
                                            format!(
                                                "根目录 ({})",
                                                self.path_cache.root_direct_count
                                            ),
                                        )
                                        .clicked()
                                {
                                    self.path_folder_filter = "__ROOT__".to_string();
                                }
                                Self::render_path_folder_nodes(
                                    ui,
                                    &self.path_cache.tree_roots,
                                    0,
                                    &mut self.path_folder_filter,
                                    &mut self.expanded_path_folders,
                                );
                            });
                    });
                },
            );

            ui.allocate_ui_with_layout(
                Vec2::new(list_w, avail.y),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    theme::card(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.path_filter)
                                    .desired_width(210.0)
                                    .hint_text("搜索路线名称或目录关键字..."),
                            );
                            if !self.path_filter.is_empty() && ui.small_button("×").clicked() {
                                self.path_filter.clear();
                            }
                            if ui.button("全选当前").clicked() {
                                for &idx in &self.path_cache.main_filtered {
                                    if let Some(p) = snapshot.paths.get(idx) {
                                        self.selected_path_files.insert(p.file_path.clone());
                                    }
                                }
                            }
                            if ui.button("清空选择").clicked() {
                                self.selected_path_files.clear();
                            }
                            ui.separator();
                            egui::ComboBox::from_id_salt("path_target_group_combo")
                                .width(120.0)
                                .selected_text(if self.path_target_group.is_empty() {
                                    "目标配置组".to_string()
                                } else {
                                    self.path_target_group.clone()
                                })
                                .show_ui(ui, |ui| {
                                    for g in &snapshot.script_groups {
                                        ui.selectable_value(
                                            &mut self.path_target_group,
                                            g.name.clone(),
                                            &g.name,
                                        );
                                    }
                                });
                            let sel_count = self.selected_path_files.len();
                            if ui
                                .add_enabled(
                                    sel_count > 0 && !self.path_target_group.is_empty(),
                                    theme::primary_button(&format!(
                                        "+ 批量加入配置组 ({sel_count})"
                                    )),
                                )
                                .clicked()
                            {
                                let items: Vec<BatchScriptGroupProject> = self
                                    .selected_path_files
                                    .iter()
                                    .map(|fp| {
                                        let (folder_name, name) =
                                            split_pathing_folder_and_name(fp);
                                        BatchScriptGroupProject {
                                            project_type: "Pathing".to_string(),
                                            folder_name,
                                            name,
                                            js_script_settings: None,
                                        }
                                    })
                                    .collect();
                                pending_cmd = Some((
                                    "批量加入配置组",
                                    CoreCommand::BatchAddScriptGroupProjects {
                                        group: self.path_target_group.clone(),
                                        items,
                                    },
                                ));
                                self.selected_path_files.clear();
                            }
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "显示 {} / 共 {} 条",
                                            total_filtered,
                                            snapshot.paths.len()
                                        ))
                                        .size(12.0)
                                        .color(theme::TEXT_SECONDARY),
                                    );
                                },
                            );
                        });

                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            let scope_text = match self.path_folder_filter.as_str() {
                                "" => "全部路线".to_string(),
                                "__ROOT__" => "根目录".to_string(),
                                other => other.replace('/', " › "),
                            };
                            ui.label(
                                RichText::new(format!("当前分类: {scope_text}"))
                                    .size(11.5)
                                    .color(theme::TEXT_SECONDARY),
                            );
                            if !self.path_folder_filter.is_empty()
                                && ui.small_button("查看全部").clicked()
                            {
                                self.path_folder_filter.clear();
                            }
                        });

                        ui.add_space(4.0);
                        let list_max_h = (avail.y - 98.0).max(160.0);
                        egui::ScrollArea::vertical()
                            .id_salt("path_list_scroll")
                            .max_height(list_max_h)
                            .auto_shrink([false, false])
                            .show_rows(ui, PATH_ROW_HEIGHT, total_filtered, |ui, row_range| {
                                ui.set_width(ui.available_width());
                                if total_filtered == 0 {
                                    ui.label(
                                        RichText::new("当前筛选下没有路线，可调整搜索词或拖拽 .json 到窗口导入。")
                                            .size(12.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                    return;
                                }
                                let active_path_file = snapshot.active_path_file.as_deref();
                                let row_w = ui.available_width();
                                for filtered_pos in row_range {
                                    let Some(&idx) =
                                        self.path_cache.main_filtered.get(filtered_pos)
                                    else {
                                        continue;
                                    };
                                    let Some(path) = snapshot.paths.get(idx) else {
                                        continue;
                                    };
                                    let Some(entry) = self.path_cache.entries.get(idx) else {
                                        continue;
                                    };
                                    Self::render_path_row_fixed(
                                        ui,
                                        row_w,
                                        path,
                                        entry,
                                        active_path_file,
                                        &mut self.selected_path_files,
                                        &self.path_target_group,
                                        &mut pending_cmd,
                                    );
                                }
                            });
                    });
                },
            );
        });

        if let Some((label, cmd)) = pending_cmd {
            self.send_cmd(client, label, cmd);
        }
    }

    fn render_path_folder_nodes(
        ui: &mut egui::Ui,
        nodes: &[PathFolderNode],
        depth: usize,
        selected_folder: &mut String,
        expanded: &mut BTreeSet<String>,
    ) {
        for node in nodes {
            let has_children = !node.children.is_empty();
            let is_expanded = has_children && expanded.contains(&node.full_path);
            let is_selected = *selected_folder == node.full_path;
            ui.horizontal(|ui| {
                if depth > 0 {
                    ui.add_space((depth as f32) * 12.0);
                }
                if has_children {
                    let glyph = if is_expanded { "▾" } else { "▸" };
                    if ui
                        .add_sized([18.0, 18.0], egui::Button::new(glyph).frame(false))
                        .clicked()
                    {
                        if is_expanded {
                            expanded.remove(&node.full_path);
                        } else {
                            expanded.insert(node.full_path.clone());
                        }
                    }
                } else {
                    ui.add_space(18.0);
                }
                let resp = ui
                    .selectable_label(
                        is_selected,
                        format!("{} ({})", node.name, node.total_count),
                    )
                    .on_hover_text(&node.full_path);
                if resp.clicked() {
                    *selected_folder = node.full_path.clone();
                }
                if has_children && resp.double_clicked() {
                    if is_expanded {
                        expanded.remove(&node.full_path);
                    } else {
                        expanded.insert(node.full_path.clone());
                    }
                }
            });
            if is_expanded {
                Self::render_path_folder_nodes(
                    ui,
                    &node.children,
                    depth + 1,
                    selected_folder,
                    expanded,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_path_row_fixed(
        ui: &mut egui::Ui,
        row_w: f32,
        path: &PathSummary,
        entry: &IndexedPathEntry,
        active_path_file: Option<&str>,
        selected_path_files: &mut BTreeSet<String>,
        path_target_group: &str,
        pending_cmd: &mut Option<(&'static str, CoreCommand)>,
    ) {
        let selected = active_path_file.is_some_and(|p| p == path.file_path);
        let fill = if selected {
            Color32::from_rgba_unmultiplied(59, 130, 246, 42)
        } else {
            theme::BG_CARD_ALT
        };
        let stroke = if selected {
            Stroke::new(1.0, theme::ACCENT_SKY)
        } else {
            Stroke::new(1.0, theme::BORDER_SUBTLE)
        };
        let subtitle = if entry.folder.is_empty() {
            entry.file_name.clone()
        } else {
            format!("{}  ·  {}", entry.folder, entry.file_name)
        };
        let hover_text = if path.skipped_actions.is_empty() {
            path.file_path.clone()
        } else {
            format!("{}\n跳过动作: {}", path.file_path, path.skipped_actions.join(", "))
        };

        ui.allocate_ui_with_layout(
            Vec2::new(row_w, PATH_ROW_HEIGHT),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                egui::Frame::new()
                    .fill(fill)
                    .stroke(stroke)
                    .corner_radius(CornerRadius::same(6))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.set_width((row_w - 22.0).max(160.0));
                        ui.horizontal(|ui| {
                            let mut checked = selected_path_files.contains(&path.file_path);
                            if ui.checkbox(&mut checked, "").changed() {
                                if checked {
                                    selected_path_files.insert(path.file_path.clone());
                                } else {
                                    selected_path_files.remove(&path.file_path);
                                }
                            }

                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if !path_target_group.is_empty()
                                        && ui.button("+ 配置组").clicked()
                                    {
                                        *pending_cmd = Some((
                                            "加入配置组",
                                            CoreCommand::BatchAddScriptGroupProjects {
                                                group: path_target_group.to_string(),
                                                items: vec![BatchScriptGroupProject {
                                                    project_type: "Pathing".to_string(),
                                                    folder_name: entry.folder.clone(),
                                                    name: entry.file_name.clone(),
                                                    js_script_settings: None,
                                                }],
                                            },
                                        ));
                                    }
                                    if ui.button("选中").clicked() {
                                        *pending_cmd = Some((
                                            "选择路径",
                                            CoreCommand::SelectPath {
                                                file_path: path.file_path.clone(),
                                            },
                                        ));
                                    }

                                    let text_w = ui.available_width().max(120.0);
                                    let title_resp = ui
                                        .allocate_ui_with_layout(
                                            Vec2::new(text_w, 38.0),
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.with_layout(
                                                        egui::Layout::right_to_left(
                                                            egui::Align::Center,
                                                        ),
                                                        |ui| {
                                                            if !path.skipped_actions.is_empty() {
                                                                theme::badge(
                                                                    ui,
                                                                    &format!(
                                                                        "跳过 {}",
                                                                        path.skipped_actions.len()
                                                                    ),
                                                                    theme::ACCENT_AMBER,
                                                                    Color32::from_rgba_unmultiplied(
                                                                        245, 158, 11, 25,
                                                                    ),
                                                                );
                                                            }
                                                            theme::badge(
                                                                ui,
                                                                &format!("{} 点位", path.waypoint_count),
                                                                theme::ACCENT_SKY,
                                                                Color32::from_rgba_unmultiplied(
                                                                    56, 189, 248, 25,
                                                                ),
                                                            );
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(&path.name)
                                                                        .strong()
                                                                        .color(theme::TEXT_PRIMARY),
                                                                )
                                                                .truncate(),
                                                            );
                                                        },
                                                    );
                                                });
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&subtitle)
                                                            .size(11.5)
                                                            .color(theme::TEXT_MUTED),
                                                    )
                                                    .truncate(),
                                                );
                                            },
                                        )
                                        .response
                                        .interact(egui::Sense::click())
                                        .on_hover_text(&hover_text);
                                    if title_resp.clicked() {
                                        *pending_cmd = Some((
                                            "选择路径",
                                            CoreCommand::SelectPath {
                                                file_path: path.file_path.clone(),
                                            },
                                        ));
                                    }
                                },
                            );
                        });
                    });
            },
        );
    }

    fn render_capture_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "画面捕获与预览",
            "选择目标游戏窗口与捕获方式（推荐 WGC 或 BitBlt），测试帧率与画面是否正常",
        );

        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("目标窗口:").strong());
                self.render_window_picker(ui, client, snapshot, 340.0, "capture_window_selector");

                ui.separator();
                ui.label(RichText::new("捕获模式:").strong());
                for mode in [
                    CaptureMode::BitBlt,
                    CaptureMode::Wgc,
                    CaptureMode::DwmSharedSurface,
                ] {
                    let checked = snapshot.config.capture_mode == mode;
                    if ui.selectable_label(checked, mode.label()).clicked() {
                        self.send_cmd(client, "切换截图模式", CoreCommand::SetCaptureMode(mode));
                    }
                }
            });

            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("单帧抓图测试").clicked() {
                    self.send_cmd(client, "单帧抓图", CoreCommand::CaptureSingleFrame);
                }
                let preview_label = if snapshot.preview_enabled {
                    "停止实时预览"
                } else {
                    "开启实时预览"
                };
                let preview_btn = if snapshot.preview_enabled {
                    theme::danger_button(preview_label)
                } else {
                    theme::primary_button(preview_label)
                };
                if ui.add(preview_btn).clicked() {
                    self.send_cmd(
                        client,
                        "切换抓图",
                        CoreCommand::SetPreviewEnabled(!snapshot.preview_enabled),
                    );
                }

                let mut no_render = snapshot.config.capture_only_no_render;
                if ui
                    .checkbox(&mut no_render, "仅后台抓图（不渲染预览）")
                    .on_hover_text("开启后只执行抓图与计数统计，跳过纹理上传以测试纯抓图性能")
                    .changed()
                {
                    self.send_cmd(
                        client,
                        "只捕获不渲染",
                        CoreCommand::SetCaptureNoRender(no_render),
                    );
                }

                ui.separator();
                ui.label("预览 FPS:");
                let resp = ui.add(egui::Slider::new(&mut self.fps_draft, 1..=60));
                if !resp.dragged() && !resp.has_focus() {
                    self.fps_draft = self.fps_draft.clamp(1, 60);
                }
                let target_fps = self.fps_draft.clamp(1, 60) as u32;
                if target_fps != snapshot.config.preview_fps
                    && (resp.changed() || resp.drag_stopped() || resp.lost_focus())
                {
                    self.send_cmd(
                        client,
                        "设置抓图 FPS",
                        CoreCommand::SetPreviewFps(target_fps),
                    );
                }
            });
        });

        ui.add_space(10.0);

        theme::card(ui, |ui| {
            if snapshot.config.capture_only_no_render {
                let st = &snapshot.capture_stats;
                ui.label(
                    RichText::new(format!(
                        "仅抓图不渲染模式 | 累计 {} 帧 | 实测 {:.1} FPS | 分辨率 {}x{} | 耗时 {:.2} ms",
                        st.captured_frames,
                        st.measured_fps,
                        st.source_width,
                        st.source_height,
                        st.last_capture_ms,
                    ))
                    .color(theme::ACCENT_SKY),
                );
            } else if let Some(frame) = client.latest_preview() {
                ui.label(
                    RichText::new(format!(
                        "帧 #{} | 实测 {:.1} FPS (目标 {} FPS) | 原图 {}x{} -> 预览 {}x{} | 抓图耗时 {:.2} ms",
                        frame.seq,
                        snapshot.capture_stats.measured_fps,
                        snapshot.config.preview_fps,
                        frame.source_width,
                        frame.source_height,
                        frame.width,
                        frame.height,
                        frame.capture_ms
                    ))
                    .size(12.5)
                    .color(theme::TEXT_SECONDARY),
                );
                ui.add_space(6.0);
                if let Some(tex) = &self.preview_texture {
                    let avail = ui.available_size();
                    let tex_size = tex.size_vec2();
                    if tex_size.x > 0.0 && tex_size.y > 0.0 {
                        let scale = (avail.x / tex_size.x)
                            .min((avail.y - 12.0).max(160.0) / tex_size.y)
                            .min(1.0);
                        ui.centered_and_justified(|ui| {
                            ui.image((tex.id(), tex_size * scale));
                        });
                    }
                }
            } else {
                ui.centered_and_justified(|ui| {
                    ui.label(
                        RichText::new("尚未获取画面。绑定窗口后点击「单帧抓图测试」或「开启实时预览」。")
                            .color(theme::TEXT_MUTED),
                    );
                });
            }
        });
    }

    fn render_input_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "热键与输入",
            "自定义全局快捷键；若游戏以管理员权限运行，请同步以管理员运行本程序",
        );

        if snapshot.raw_input_active {
            theme::accent_card(ui, theme::ACCENT_GREEN, |ui| {
                ui.label(
                    RichText::new("全局热键监听运行中（已自动过滤程序自身模拟按键）")
                        .color(theme::ACCENT_GREEN),
                );
            });
        } else {
            let err = snapshot.raw_input_error.as_deref().unwrap_or("未启动");
            theme::accent_card(ui, theme::ACCENT_RED, |ui| {
                ui.label(
                    RichText::new(format!("热键监听未就绪: {err}"))
                        .color(Color32::from_rgb(248, 113, 113)),
                );
            });
        }

        if let Some(action) = snapshot.capturing_hotkey_for {
            ui.add_space(8.0);
            theme::accent_card(ui, theme::ACCENT_AMBER, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "正在录制「{}」的新快捷键，请按下任意组合键...",
                            action.label()
                        ))
                        .strong()
                        .color(theme::ACCENT_AMBER),
                    );
                    if ui.button("取消录制").clicked() {
                        self.send_cmd(client, "取消录制", CoreCommand::BeginHotkeyCapture(None));
                    }
                });
            });
        }

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::card_title(ui, "全局快捷键");
            ui.add_space(6.0);
            egui::Grid::new("hotkey_grid")
                .striped(true)
                .spacing([24.0, 8.0])
                .show(ui, |ui| {
                    ui.label(RichText::new("功能").color(theme::TEXT_SECONDARY));
                    ui.label(RichText::new("当前快捷键").color(theme::TEXT_SECONDARY));
                    ui.label(RichText::new("操作").color(theme::TEXT_SECONDARY));
                    ui.end_row();

                    for hk in &snapshot.config.hotkeys {
                        ui.label(hk.action.label());
                        ui.label(
                            RichText::new(hk.display_combo())
                                .monospace()
                                .color(theme::ACCENT_SKY),
                        );
                        if ui.button("修改").clicked() {
                            self.send_cmd(
                                client,
                                "开始录制热键",
                                CoreCommand::BeginHotkeyCapture(Some(hk.action)),
                            );
                        }
                        ui.end_row();
                    }
                });
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            theme::card_title(ui, "键鼠宏录制与回放（KeyMouseScript）");
            ui.label(
                RichText::new("录制全局键盘与游戏内鼠标操作，自动保存到 User/KeyMouseScript/*.json，可在配置组或此处直接回放。")
                    .size(12.0)
                    .color(theme::TEXT_SECONDARY),
            );
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.km_record_name_draft)
                        .hint_text("录制文件名(留空自动命名)")
                        .desired_width(220.0),
                );
                if snapshot.key_mouse_recording {
                    if ui.add(theme::danger_button("停止并保存录制")).clicked() {
                        let name = if self.km_record_name_draft.trim().is_empty() {
                            None
                        } else {
                            Some(self.km_record_name_draft.trim().to_string())
                        };
                        self.send_cmd(
                            client,
                            "保存键鼠录制",
                            CoreCommand::StopKeyMouseRecording { name },
                        );
                    }
                } else if ui.add(theme::primary_button("开始录制键鼠")).clicked() {
                    self.send_cmd(
                        client,
                        "开始录制键鼠",
                        CoreCommand::StartKeyMouseRecording,
                    );
                }
            });
            if !snapshot.key_mouse_scripts.is_empty() {
                ui.add_space(6.0);
                let task_active = snapshot.task_state.is_task_active();
                for km in &snapshot.key_mouse_scripts {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(km).monospace().size(12.0));
                        if ui.add_enabled(!task_active, egui::Button::new("回放")).clicked() {
                            self.send_cmd(
                                client,
                                &format!("回放「{km}」"),
                                CoreCommand::StartKeyMouseScript { name: km.clone() },
                            );
                        }
                    });
                }
            }
        });

        ui.add_space(10.0);
        theme::card(ui, |ui| {
            egui::CollapsingHeader::new("按键诊断与回环测试（高级）")
                .default_open(false)
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        if ui.button("发送模拟按键 F12").clicked() {
                            self.send_cmd(
                                client,
                                "发送测试按键",
                                CoreCommand::TestInputKey { vk: self.test_vk },
                            );
                        }
                        ui.label(
                            RichText::new("正常情况下下方物理按键流水不会出现 F12")
                                .size(12.0)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .max_height(180.0)
                        .show(ui, |ui| {
                            for line in self.raw_keys.iter().rev() {
                                ui.label(RichText::new(line).monospace().size(12.0));
                            }
                        });
                });
        });
    }

    fn render_logs_tab(&mut self, ui: &mut egui::Ui, client: &ControlClient) {
        theme::page_header(
            ui,
            "运行日志",
            "按级别筛选或搜索运行记录，磁盘日志自动按天保存在 log 目录",
        );

        let needle = self.log_filter.trim().to_ascii_lowercase();
        let min_rank = self.log_min_level.rank();

        let format_entry = |log: &LogEntry| {
            let ts = if log.timestamp.is_empty() {
                format!("{:>7}ms", log.elapsed_ms)
            } else {
                log.timestamp.clone()
            };
            format!(
                "[{ts}][{}][{}] {}",
                log.level.tag(),
                log.target,
                log.message
            )
        };

        let visible_lines: Vec<(LogLevel, String)> = self
            .logs
            .iter()
            .filter(|log| {
                log.level.rank() >= min_rank
                    && (needle.is_empty()
                        || log.target.to_ascii_lowercase().contains(&needle)
                        || log.message.to_ascii_lowercase().contains(&needle))
            })
            .map(|log| (log.level, format_entry(log)))
            .collect();

        theme::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("级别:");
                ui.selectable_value(&mut self.log_min_level, LogLevel::Debug, "Debug+");
                ui.selectable_value(&mut self.log_min_level, LogLevel::Info, "Info+");
                ui.selectable_value(&mut self.log_min_level, LogLevel::Warn, "Warn+");
                ui.selectable_value(&mut self.log_min_level, LogLevel::Error, "Error");
                ui.separator();
                ui.add(
                    egui::TextEdit::singleline(&mut self.log_filter)
                        .desired_width(180.0)
                        .hint_text("搜索模块或关键字..."),
                );
                ui.checkbox(&mut self.log_auto_scroll, "自动滚动");

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("清空").clicked() {
                        self.logs.clear();
                    }
                    if ui.button("打开日志目录").clicked() {
                        self.send_cmd(client, "打开日志目录", CoreCommand::OpenLogDir);
                    }
                    if ui.button("复制").clicked() {
                        let text = visible_lines
                            .iter()
                            .map(|(_, line)| line.as_str())
                            .collect::<Vec<_>>()
                            .join("\n");
                        let count = visible_lines.len();
                        ui.ctx().copy_text(text);
                        self.status_toast = Some((format!("已复制 {count} 条日志"), false));
                    }
                });
            });
        });

        ui.add_space(8.0);
        theme::card(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "显示 {} / 共 {} 条",
                    visible_lines.len(),
                    self.logs.len()
                ))
                .size(12.0)
                .color(theme::TEXT_MUTED),
            );
            ui.add_space(4.0);
            egui::ScrollArea::vertical()
                .stick_to_bottom(self.log_auto_scroll)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (level, line) in &visible_lines {
                        let color = match level {
                            LogLevel::Debug => theme::TEXT_MUTED,
                            LogLevel::Info => theme::TEXT_PRIMARY,
                            LogLevel::Warn => theme::ACCENT_AMBER,
                            LogLevel::Error => Color32::from_rgb(248, 113, 113),
                        };
                        ui.label(RichText::new(line).monospace().size(12.5).color(color));
                    }
                });
        });
    }

    fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "系统设置",
            "配置路径与资源目录、画面捕获偏好以及任务超时安全边界",
        );

        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. 目录配置
                theme::card(ui, |ui| {
                    theme::card_title(ui, "目录与资源路径");
                    ui.add_space(6.0);
                    egui::Grid::new("settings_dirs_grid")
                        .spacing([12.0, 8.0])
                        .show(ui, |ui| {
                            ui.label("路径脚本目录:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.pathing_dir_draft)
                                    .desired_width(360.0),
                            );
                            ui.horizontal(|ui| {
                                if ui.button("浏览...").clicked() {
                                    self.send_cmd(
                                        client,
                                        "选择路径目录",
                                        CoreCommand::BrowsePathingDir,
                                    );
                                }
                                if ui.button("打开").clicked() {
                                    self.send_cmd(
                                        client,
                                        "打开路径目录",
                                        CoreCommand::OpenPathingDir,
                                    );
                                }
                                if ui.add(theme::primary_button("应用并扫描")).clicked() {
                                    let dir = self.pathing_dir_draft.clone();
                                    self.send_cmd(
                                        client,
                                        "设置路径目录",
                                        CoreCommand::SetPathingDir(dir),
                                    );
                                }
                            });
                            ui.end_row();

                            ui.label("Assets 资源目录:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.assets_dir_draft)
                                    .desired_width(420.0),
                            );
                            if ui.add(theme::primary_button("应用")).clicked() {
                                let dir = self.assets_dir_draft.clone();
                                self.send_cmd(
                                    client,
                                    "设置 Assets 目录",
                                    CoreCommand::SetAssetsDir(dir),
                                );
                            }
                            ui.end_row();
                        });
                });

                ui.add_space(10.0);

                // 2. 窗口与抓图偏好
                theme::card(ui, |ui| {
                    theme::card_title(ui, "窗口与抓图设置");
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("优先匹配进程名:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.preferred_proc_draft)
                                .desired_width(220.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("抓图预览帧率 (FPS):");
                        let resp = ui.add(egui::Slider::new(&mut self.fps_draft, 1..=60));
                        let target_fps = self.fps_draft.clamp(1, 60) as u32;
                        if target_fps != snapshot.config.preview_fps
                            && (resp.changed() || resp.drag_stopped() || resp.lost_focus())
                        {
                            self.send_cmd(
                                client,
                                "设置预览 FPS",
                                CoreCommand::SetPreviewFps(target_fps),
                            );
                        }
                    });
                });

                ui.add_space(10.0);

                // 3. 烹饪与任务安全边界
                theme::card(ui, |ui| {
                    theme::card_title(ui, "烹饪与任务安全限制");
                    ui.add_space(6.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label("烹饪检查间隔:");
                        let response = ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut self.auto_cook_interval_ms_draft)
                                .range(1..=10_000)
                                .speed(5.0)
                                .suffix(" ms"),
                        );
                        if response.drag_stopped() || (response.changed() && !response.dragged()) {
                            self.send_cmd(
                                client,
                                "设置烹饪检查间隔",
                                CoreCommand::SetAutoCookIntervalMs(
                                    self.auto_cook_interval_ms_draft,
                                ),
                            );
                        }
                        ui.label("烹饪总超时:");
                        let response = ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut self.auto_cook_timeout_ms_draft)
                                .range(1..=3_600_000)
                                .speed(1000.0)
                                .suffix(" ms"),
                        );
                        if response.drag_stopped() || (response.changed() && !response.dragged()) {
                            self.send_cmd(
                                client,
                                "设置烹饪总超时",
                                CoreCommand::SetAutoCookTimeoutMs(self.auto_cook_timeout_ms_draft),
                            );
                        }
                    });

                    ui.add_space(6.0);
                    egui::CollapsingHeader::new("任务安全边界（点击上限与超时，保存后持久生效）")
                        .default_open(false)
                        .show(ui, |ui| {
                            egui::Grid::new("task_limits_grid")
                                .spacing([16.0, 6.0])
                                .show(ui, |ui| {
                                    fn row_ms(
                                        ui: &mut egui::Ui,
                                        enabled: bool,
                                        label: &str,
                                        val: &mut u64,
                                        min: u64,
                                        max: u64,
                                        speed: f64,
                                    ) {
                                        ui.label(label);
                                        ui.add_enabled(
                                            enabled,
                                            egui::DragValue::new(val)
                                                .range(min..=max)
                                                .speed(speed)
                                                .suffix(" ms"),
                                        );
                                        ui.end_row();
                                    }

                                    let limits = &mut self.task_limits_draft;
                                    ui.label("领取点击上限:");
                                    ui.add_enabled(
                                        !task_active,
                                        egui::DragValue::new(&mut limits.reward_claim_max_clicks)
                                            .range(1..=100)
                                            .suffix(" 次"),
                                    );
                                    ui.end_row();
                                    row_ms(ui, !task_active, "领取总超时:", &mut limits.reward_claim_timeout_ms, 1000, 600_000, 1000.0);
                                    row_ms(ui, !task_active, "开箱总超时:", &mut limits.auto_open_chest_timeout_ms, 1000, 3_600_000, 1000.0);
                                    row_ms(ui, !task_active, "开箱目标丢失超时:", &mut limits.auto_open_chest_target_lost_timeout_ms, 500, 10_000, 100.0);
                                    row_ms(ui, !task_active, "开箱验证超时:", &mut limits.auto_open_chest_verify_timeout_ms, 500, 30_000, 100.0);
                                    row_ms(ui, !task_active, "砍树总超时:", &mut limits.auto_wood_total_timeout_ms, 1000, 3_600_000, 1000.0);
                                    row_ms(ui, !task_active, "砍树收益验证超时:", &mut limits.auto_wood_gain_timeout_ms, 1000, 600_000, 1000.0);
                                    row_ms(ui, !task_active, "砍树登录超时:", &mut limits.auto_wood_login_timeout_ms, 1000, 600_000, 1000.0);
                                    row_ms(ui, !task_active, "砍树菜单超时:", &mut limits.auto_wood_menu_timeout_ms, 1000, 60_000, 1000.0);
                                    row_ms(ui, !task_active, "砍树退出确认超时:", &mut limits.auto_wood_logout_confirm_timeout_ms, 1000, 60_000, 1000.0);
                                    ui.label("砍树空 OCR 上限:");
                                    ui.add_enabled(
                                        !task_active,
                                        egui::DragValue::new(&mut limits.auto_wood_empty_ocr_limit)
                                            .range(1..=10)
                                            .suffix(" 次"),
                                    );
                                    ui.end_row();
                                    row_ms(ui, !task_active, "钓鱼总超时:", &mut limits.fishing_total_timeout_ms, 1000, 3_600_000, 1000.0);
                                    ui.label("采矿射击上限:");
                                    ui.add_enabled(
                                        !task_active,
                                        egui::DragValue::new(&mut limits.mining_max_shots)
                                            .range(1..=20)
                                            .suffix(" 次"),
                                    );
                                    ui.end_row();
                                    row_ms(ui, !task_active, "采矿总超时:", &mut limits.mining_total_timeout_ms, 1000, 3_600_000, 1000.0);
                                });
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                if ui
                                    .add_enabled(!task_active, theme::primary_button("保存安全限制"))
                                    .clicked()
                                {
                                    self.send_cmd(
                                        client,
                                        "保存任务安全限制",
                                        CoreCommand::SetTaskLimits(self.task_limits_draft.clone()),
                                    );
                                }
                                if ui.button("恢复默认值").clicked() {
                                    self.task_limits_draft = TaskLimitsConfig::default();
                                }
                            });
                        });
                });

                ui.add_space(10.0);

                // 3.5. JS 网络权限、服务器时区与外部通知推送
                theme::card(ui, |ui| {
                    theme::card_title(ui, "JS 网络 / 服务器时区与外部通知推送");
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut self.notification_draft.allow_js_http, "允许 JS HTTP 请求");
                        ui.checkbox(&mut self.notification_draft.js_notification_enabled, "允许 JS 发送外部通知");
                        ui.checkbox(&mut self.notification_draft.include_task_events, "配置组完成时发送通知");
                    });
                    ui.horizontal(|ui| {
                        ui.label("服务器时区偏移:");
                        ui.add(
                            egui::DragValue::new(&mut self.notification_draft.server_time_offset_minutes)
                                .range(-720..=840)
                                .speed(60)
                                .suffix(" 分钟"),
                        );
                        if ui.small_button("亚/国/台服 UTC+8").clicked() {
                            self.notification_draft.server_time_offset_minutes = 480;
                        }
                        if ui.small_button("美服 UTC-5").clicked() {
                            self.notification_draft.server_time_offset_minutes = -300;
                        }
                        if ui.small_button("欧服 UTC+1").clicked() {
                            self.notification_draft.server_time_offset_minutes = 60;
                        }
                    });
                    ui.add_space(4.0);
                    egui::CollapsingHeader::new("展开配置推送渠道（Webhook / Discord / TG / 飞书 / 企微 / 钉钉 / Server酱 / Bark / OneBot / Gotify / MeoW / xxtui）")
                        .default_open(false)
                        .show(ui, |ui| {
                            egui::Grid::new("notify_channels_grid").spacing([10.0, 6.0]).show(ui, |ui| {
                                ui.checkbox(&mut self.notification_draft.webhook_enabled, "Webhook");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.webhook_endpoint).hint_text("Endpoint URL").desired_width(240.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.webhook_send_to).hint_text("send_to(可选)").desired_width(120.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.discord_enabled, "Discord");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.discord_webhook_url).hint_text("Webhook URL").desired_width(240.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.discord_username).hint_text("用户名").desired_width(120.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.telegram_enabled, "Telegram");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.telegram_bot_token).hint_text("Bot Token").desired_width(180.0));
                                ui.horizontal(|ui| {
                                    ui.add(egui::TextEdit::singleline(&mut self.notification_draft.telegram_chat_id).hint_text("Chat ID").desired_width(90.0));
                                    ui.add(egui::TextEdit::singleline(&mut self.notification_draft.telegram_api_base_url).hint_text("反代URL(可选)").desired_width(130.0));
                                });
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.feishu_enabled, "飞书");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.feishu_webhook_url).hint_text("Webhook URL").desired_width(240.0));
                                ui.label("");
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.workweixin_enabled, "企业微信");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.workweixin_webhook_url).hint_text("Webhook URL").desired_width(240.0));
                                ui.label("");
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.dingding_enabled, "钉钉");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.dingding_webhook_url).hint_text("Webhook URL").desired_width(240.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.dingding_secret).hint_text("加签 Secret(可选)").desired_width(140.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.serverchan_enabled, "Server 酱");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.serverchan_send_key).hint_text("SendKey").desired_width(240.0));
                                ui.label("");
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.bark_enabled, "Bark");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.bark_device_keys).hint_text("Device Keys(逗号分隔)").desired_width(240.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.bark_api_endpoint).hint_text("服务器(空=官方)").desired_width(140.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.onebot_enabled, "OneBot");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.onebot_endpoint).hint_text("http://127.0.0.1:3000").desired_width(200.0));
                                ui.horizontal(|ui| {
                                    ui.add(egui::TextEdit::singleline(&mut self.notification_draft.onebot_user_id).hint_text("QQ").desired_width(80.0));
                                    ui.add(egui::TextEdit::singleline(&mut self.notification_draft.onebot_group_id).hint_text("群号").desired_width(80.0));
                                    ui.add(egui::TextEdit::singleline(&mut self.notification_draft.onebot_token).hint_text("Token").desired_width(80.0));
                                });
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.gotify_enabled, "Gotify");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.gotify_url).hint_text("服务地址").desired_width(200.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.gotify_app_token).hint_text("App Token").desired_width(140.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.meow_enabled, "MeoW");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.meow_nickname).hint_text("昵称").desired_width(160.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.meow_title).hint_text("标题(可选)").desired_width(140.0));
                                ui.end_row();

                                ui.checkbox(&mut self.notification_draft.xxtui_enabled, "xxtui");
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.xxtui_api_key).hint_text("API Key").desired_width(180.0));
                                ui.add(egui::TextEdit::singleline(&mut self.notification_draft.xxtui_channels).hint_text("WX_MP,...").desired_width(140.0));
                                ui.end_row();
                            });
                        });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui.add(theme::primary_button("保存通知与网络设置")).clicked() {
                            self.send_cmd(
                                client,
                                "保存通知配置",
                                CoreCommand::SetNotificationConfig(self.notification_draft.clone()),
                            );
                        }
                        if ui.button("发送测试通知").clicked() {
                            self.send_cmd(
                                client,
                                "测试外部通知",
                                CoreCommand::TestNotification {
                                    channel: "all".to_string(),
                                },
                            );
                        }
                    });
                });

                ui.add_space(10.0);

                // 4. 运行提示
                theme::card(ui, |ui| {
                    theme::card_title(ui, "使用提示");
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("• 若游戏以管理员权限运行，请同步以管理员身份运行 BetterGI-RS，否则热键与模拟输入会被系统拦截。")
                            .size(12.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                    ui.label(
                        RichText::new("• 点击「退回托盘」或关闭主窗口时，将释放主界面渲染上下文以降低内存占用，后台任务与游戏遮罩保持运行。")
                            .size(12.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                });
            });
    }

    fn render_cv_debug_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "视觉与 OCR 调试",
            "测试小地图定位、大地图 SIFT、OCR 与只读界面识别状态",
        );

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    theme::card_title(ui, "快速识别测试");
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(theme::primary_button("小地图定位 + 朝向")).clicked() {
                            self.send_cmd(client, "小地图定位", CoreCommand::ProbeMiniMapCv);
                        }
                        if ui.add(theme::primary_button("大地图 SIFT 定位")).clicked() {
                            self.send_cmd(client, "大地图 SIFT 定位", CoreCommand::ProbeBigMapSift);
                        }
                        if ui.add(theme::primary_button("全屏 PaddleOCR")).clicked() {
                            self.send_cmd(client, "PaddleOCR 识别", CoreCommand::ProbeOcrScreen);
                        }
                    });
                    ui.add_space(6.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("只读界面测试:").color(theme::TEXT_SECONDARY));
                        if ui
                            .button("武器详情")
                            .on_hover_text("停留在武器详情页测试：仅识别名称与等级，不点击")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "武器详情只读识别",
                                CoreCommand::ProbeWeaponDetails,
                            );
                        }
                        if ui
                            .button("天赋详情")
                            .on_hover_text("停留在天赋详情页测试：仅识别名称、类型与等级，不点击")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "天赋详情只读识别",
                                CoreCommand::ProbeTalentDetails,
                            );
                        }
                        if ui
                            .button("角色属性等级")
                            .on_hover_text("停留在角色属性页测试：仅识别当前与上限等级，不点击")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "角色属性等级只读识别",
                                CoreCommand::ProbeCharacterAttributes,
                            );
                        }
                        if ui
                            .button("奖励结果页卡片")
                            .on_hover_text("停留在 1920x1080 奖励结果页测试卡片名称与数量")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "奖励结果页卡片只读识别",
                                CoreCommand::ProbeRewardResultCards,
                            );
                        }
                        if ui
                            .button("派遣页面状态")
                            .on_hover_text("停留在派遣页面测试识别全部领取或再次派遣状态")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "派遣页面状态只读识别",
                                CoreCommand::ProbeExpeditionStatus,
                            );
                        }
                    });
                });

                ui.add_space(10.0);

                theme::card(ui, |ui| {
                    theme::card_title(ui, "识别结果与调度指标");
                    ui.add_space(4.0);
                    let metrics = &snapshot.runtime_metrics;
                    ui.label(
                        RichText::new(format!(
                            "触发调度：提交 {} / 完成 {} / 丢弃 {} · 准点率 {:.1}% · 均值 抓图 {:.2} / 识别 {:.2} / 决策 {:.2} / 输入 {:.2} ms",
                            metrics.submitted,
                            metrics.completed,
                            metrics.dropped,
                            metrics.deadline_hit_rate * 100.0,
                            metrics.capture.total_ms / metrics.capture.samples.max(1) as f32,
                            metrics.recognition.total_ms / metrics.recognition.samples.max(1) as f32,
                            metrics.decision.total_ms / metrics.decision.samples.max(1) as f32,
                            metrics.input.total_ms / metrics.input.samples.max(1) as f32,
                        ))
                        .size(12.0)
                        .color(theme::TEXT_SECONDARY),
                    );

                    ui.add_space(6.0);
                    let dbg = &snapshot.cv_debug;
                    if dbg.updated_seq == 0 {
                        ui.label(
                            RichText::new("尚未执行识别测试。请绑定窗口后点击上方测试按钮。")
                                .color(theme::TEXT_MUTED),
                        );
                    } else {
                        ui.label(
                            RichText::new(format!(
                                "结果 #{} [{}] · 耗时 {:.2} ms",
                                dbg.updated_seq,
                                dbg.source_label,
                                dbg.elapsed_ms.unwrap_or(0.0)
                            ))
                            .strong()
                            .color(theme::ACCENT_SKY),
                        );
                        egui::Grid::new("cv_dbg_grid")
                            .striped(true)
                            .spacing([20.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("世界坐标 (X, Y):");
                                let coord_str = match (dbg.game_x, dbg.game_y) {
                                    (Some(x), Some(y)) => format!("({x:.2}, {y:.2})"),
                                    _ => "未匹配".to_string(),
                                };
                                ui.label(RichText::new(coord_str).monospace());
                                ui.end_row();

                                ui.label("匹配置信度 / 层级:");
                                ui.label(format!(
                                    "{:.4} / Floor {:?}",
                                    dbg.match_confidence.unwrap_or(0.0),
                                    dbg.floor
                                ));
                                ui.end_row();

                                ui.label("摄像机朝向:");
                                let cam_str = match (dbg.camera_angle, dbg.camera_confidence) {
                                    (Some(a), Some(c)) => format!("{a:.1}° (conf={c:.3})"),
                                    _ => "-".to_string(),
                                };
                                ui.label(RichText::new(cam_str).monospace());
                                ui.end_row();

                                ui.label("角色箭头朝向:");
                                ui.label(
                                    dbg.character_angle
                                        .map(|a| format!("{a}°"))
                                        .unwrap_or_else(|| "-".to_string()),
                                );
                                ui.end_row();
                            });

                        if let Some(text) = &dbg.ocr_text {
                            ui.add_space(6.0);
                            ui.label(RichText::new("OCR 文本输出:").strong());
                            egui::ScrollArea::vertical()
                                .max_height(220.0)
                                .show(ui, |ui| {
                                    ui.label(RichText::new(text).monospace().size(12.0));
                                });
                        }
                    }
                });

                ui.add_space(10.0);
                theme::card(ui, |ui| {
                    ui.set_width(ui.available_width());
                    egui::CollapsingHeader::new(format!(
                        "当前任务触发器租约 ({})",
                        snapshot.trigger_leases.len()
                    ))
                    .default_open(false)
                    .show(ui, |ui| {
                        if snapshot.trigger_leases.is_empty() {
                            ui.label(
                                RichText::new("当前没有活动租约。")
                                    .color(theme::TEXT_MUTED),
                            );
                        } else {
                            for lease in &snapshot.trigger_leases {
                                ui.label(format!("#{} {} · {}", lease.id, lease.name, lease.options));
                            }
                        }
                    });
                });
            });
    }

    fn push_log_entry(&mut self, entry: LogEntry) {
        if entry.seq <= self.last_log_seq {
            return;
        }
        self.last_log_seq = entry.seq;
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }

    fn drain_events(&mut self, client: &mut ControlClient) {
        if !self.logs_hydrated {
            self.logs_hydrated = true;
            for entry in client.recent_logs() {
                self.push_log_entry(entry);
            }
        }

        for _ in 0..MAX_EVENTS_PER_FRAME {
            let Some(ev) = client.try_recv_event() else {
                break;
            };
            match ev {
                CoreEvent::Log(entry) => self.push_log_entry(entry),
                CoreEvent::HotkeyTriggered { action, combo } => {
                    self.status_toast =
                        Some((format!("触发热键 [{combo}] -> {}", action.label()), false));
                }
                CoreEvent::RawKeyObserved {
                    vk,
                    scan_code,
                    extended,
                    pressed,
                    combo,
                } => {
                    if self.raw_keys.len() >= MAX_RAW_KEY_HISTORY {
                        self.raw_keys.pop_front();
                    }
                    let dir = if pressed { "DOWN" } else { "UP" };
                    let ext = if extended { " E0" } else { "" };
                    self.raw_keys.push_back(format!(
                        "{dir:<4} {combo:<16} VK=0x{vk:02X} Scan=0x{scan_code:02X}{ext}"
                    ));
                }
            }
        }
    }

    fn poll_replies(&mut self) {
        let mut i = 0;
        while i < self.pending_replies.len() {
            match self.pending_replies[i].1.try_recv() {
                Ok(res) => {
                    let (label, _) = self.pending_replies.swap_remove(i);
                    match res {
                        Ok(()) => self.status_toast = Some((format!("{label}: 完成"), false)),
                        Err(e) => self.status_toast = Some((format!("{label}失败: {e}"), true)),
                    }
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    i += 1;
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    let (label, _) = self.pending_replies.swap_remove(i);
                    self.status_toast = Some((format!("{label}: 核心未响应"), true));
                }
            }
        }
    }

    fn sync_preview_texture(&mut self, ctx: &egui::Context, client: &ControlClient) {
        let Some(frame) = client.latest_preview() else {
            self.preview_texture = None;
            self.last_preview_seq = 0;
            return;
        };
        if frame.seq == self.last_preview_seq {
            return;
        }
        let img = egui::ColorImage::from_rgba_unmultiplied(
            [frame.width as usize, frame.height as usize],
            &frame.rgba,
        );
        match &mut self.preview_texture {
            Some(tex) => tex.set(img, TextureOptions::LINEAR),
            None => {
                self.preview_texture =
                    Some(ctx.load_texture("capture_preview", img, TextureOptions::LINEAR));
            }
        }
        self.last_preview_seq = frame.seq;
    }

    fn send_cmd(&mut self, client: &ControlClient, label: &str, cmd: CoreCommand) {
        match client.send_cmd(cmd) {
            Ok(rx) => self.pending_replies.push((label.to_string(), rx)),
            Err(e) => self.status_toast = Some((format!("{label}: {e}"), true)),
        }
    }

    fn render_pip_view(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot_color, status_text) = Self::status_summary(snapshot);
                    theme::status_pill(ui, dot_color, &status_text);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.button("还原窗口").clicked() {
                            self.send_cmd(
                                client,
                                "退出画中画",
                                CoreCommand::SetPictureInPictureEnabled(false),
                            );
                        }
                        if ui.add(theme::danger_button("急停")).clicked() {
                            self.send_cmd(client, "急停", CoreCommand::EmergencyStop);
                        }
                        let cap_label = if snapshot.capturer_active {
                            "停捕"
                        } else {
                            "开捕"
                        };
                        if ui.button(cap_label).clicked() {
                            self.send_cmd(
                                client,
                                "切换捕获",
                                CoreCommand::SetCapturerActive(!snapshot.capturer_active),
                            );
                        }
                    });
                });
                ui.add_space(6.0);
                let avail = ui.available_size();
                if let Some(tex) = &self.preview_texture {
                    let aspect = 16.0 / 9.0;
                    let w = avail.x.max(120.0);
                    let h = (w / aspect).min(avail.y.max(80.0));
                    ui.centered_and_justified(|ui| {
                        ui.image((tex.id(), Vec2::new(h * aspect, h)));
                    });
                } else {
                    theme::card(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(28.0);
                            ui.label(
                                RichText::new(if snapshot.capturer_active {
                                    "等待画面预览帧（请在设置或主页启用实时预览）"
                                } else {
                                    "点击右上角“开捕”开启游戏画面捕获与置顶监控"
                                })
                                .size(12.5)
                                .color(theme::TEXT_MUTED),
                            );
                        });
                    });
                }
            });
    }

    fn render_one_dragon_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "一键一条龙 (OneDragon)",
            "自定义日常任务编排顺序、启停、断点续跑，并可穿插配置组与结束后消息推送",
        );

        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("配置名称:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.one_dragon_draft.profile_name)
                                .desired_width(140.0),
                        );
                        ui.checkbox(&mut self.one_dragon_draft.notify_on_complete, "完成后推送通知");
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("立即启动一条龙"))
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "启动一条龙",
                                    CoreCommand::StartOneDragon(self.one_dragon_draft.clone()),
                                );
                            }
                            if ui.button("保存一条龙配置").clicked() {
                                self.send_cmd(
                                    client,
                                    "保存一条龙配置",
                                    CoreCommand::SetOneDragonConfig(self.one_dragon_draft.clone()),
                                );
                            }
                            if ui.button("重置默认列表").clicked() {
                                self.one_dragon_draft = OneDragonConfig::default();
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        ui.label("追加配置组步骤:");
                        if self.one_dragon_group_pick.is_empty()
                            && let Some(first) = snapshot.script_groups.first()
                        {
                            self.one_dragon_group_pick = first.name.clone();
                        }
                        egui::ComboBox::from_id_salt("onedragon_add_group_combo")
                            .width(180.0)
                            .selected_text(if self.one_dragon_group_pick.is_empty() {
                                "（无可用配置组）"
                            } else {
                                &self.one_dragon_group_pick
                            })
                            .show_ui(ui, |ui| {
                                for g in &snapshot.script_groups {
                                    if ui
                                        .selectable_label(self.one_dragon_group_pick == g.name, &g.name)
                                        .clicked()
                                    {
                                        self.one_dragon_group_pick = g.name.clone();
                                    }
                                }
                            });
                        if ui
                            .add_enabled(
                                !self.one_dragon_group_pick.is_empty(),
                                egui::Button::new("+ 加入任务流"),
                            )
                            .clicked()
                        {
                            let g = self.one_dragon_group_pick.clone();
                            let id = format!("group_{}_{}", g, self.one_dragon_draft.steps.len());
                            self.one_dragon_draft.steps.push(OneDragonStepItem {
                                id,
                                name: format!("配置组：{g}"),
                                kind: OneDragonStepKind::ScriptGroup(g),
                                enabled: true,
                            });
                        }
                        if !self.one_dragon_draft.resume_from_id.is_empty()
                            && ui.button("清除续跑断点").clicked()
                        {
                            self.one_dragon_draft.resume_from_id.clear();
                        }
                    });
                });

                ui.add_space(10.0);

                theme::card(ui, |ui| {
                    theme::card_title(ui, "执行步骤队列");
                    ui.add_space(4.0);
                    let len = self.one_dragon_draft.steps.len();
                    let mut move_up: Option<usize> = None;
                    let mut move_down: Option<usize> = None;
                    let mut remove_idx: Option<usize> = None;

                    for (idx, step) in self.one_dragon_draft.steps.iter_mut().enumerate() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!("{:>2}.", idx + 1))
                                    .size(12.0)
                                    .color(theme::TEXT_MUTED),
                            );
                            ui.checkbox(&mut step.enabled, &step.name);
                            if self.one_dragon_draft.resume_from_id == step.id {
                                theme::badge(
                                    ui,
                                    "从此处开始",
                                    theme::ACCENT_AMBER,
                                    Color32::from_rgba_unmultiplied(245, 158, 11, 28),
                                );
                            }
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if matches!(step.kind, OneDragonStepKind::ScriptGroup(_))
                                    && ui.button("删").clicked()
                                {
                                    remove_idx = Some(idx);
                                }
                                if ui
                                    .add_enabled(idx + 1 < len, egui::Button::new("↓"))
                                    .clicked()
                                {
                                    move_down = Some(idx);
                                }
                                if ui.add_enabled(idx > 0, egui::Button::new("↑")).clicked() {
                                    move_up = Some(idx);
                                }
                                if ui.button("设为起点").clicked() {
                                    self.one_dragon_draft.resume_from_id = step.id.clone();
                                }
                            });
                        });
                    }
                    if let Some(i) = move_up {
                        self.one_dragon_draft.steps.swap(i, i - 1);
                    }
                    if let Some(i) = move_down {
                        self.one_dragon_draft.steps.swap(i, i + 1);
                    }
                    if let Some(i) = remove_idx {
                        self.one_dragon_draft.steps.remove(i);
                    }
                });
            });
    }
}

fn split_pathing_folder_and_name(file_path: &str) -> (String, String) {
    let normalized = file_path.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    match trimmed.rsplit_once('/') {
        Some((folder, name)) => (folder.to_string(), name.to_string()),
        None => (String::new(), trimmed.to_string()),
    }
}

fn paths_fingerprint(paths: &[PathSummary]) -> (usize, u64) {
    let mut hash: u64 = 0xcbf29ce484222325;
    for p in paths {
        for &b in p.file_path.as_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= (p.waypoint_count as u64).wrapping_mul(0x9e3779b97f4a7c15);
        hash = hash.rotate_left(7);
    }
    (paths.len(), hash)
}

fn folder_matches_filter(entry_folder: &str, filter: &str, direct_only: bool) -> bool {
    if filter.is_empty() {
        return true;
    }
    if filter == "__ROOT__" {
        return entry_folder.is_empty();
    }
    if direct_only {
        return entry_folder == filter;
    }
    entry_folder == filter
        || (entry_folder.starts_with(filter) && entry_folder.as_bytes().get(filter.len()) == Some(&b'/'))
}

#[derive(Default)]
struct TempFolderNode {
    direct_count: usize,
    children: BTreeMap<String, TempFolderNode>,
}

fn finalize_folder_nodes(
    map: BTreeMap<String, TempFolderNode>,
    prefix: &str,
    depth: usize,
    folder_count: &mut usize,
    picker_options: &mut Vec<PickerFolderOption>,
) -> Vec<PathFolderNode> {
    let mut out = Vec::with_capacity(map.len());
    for (name, temp) in map {
        let full_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        *folder_count += 1;
        let picker_idx = picker_options.len();
        picker_options.push(PickerFolderOption {
            full_path: full_path.clone(),
            label: String::new(),
        });
        let children = finalize_folder_nodes(
            temp.children,
            &full_path,
            depth + 1,
            folder_count,
            picker_options,
        );
        let children_sum: usize = children.iter().map(|c| c.total_count).sum();
        let total_count = temp.direct_count + children_sum;
        let indent = "  ".repeat(depth);
        picker_options[picker_idx].label = format!("{indent}{name} ({total_count})");
        out.push(PathFolderNode {
            name,
            full_path,
            total_count,
            children,
        });
    }
    out
}

fn insert_folder_segments(
    children: &mut BTreeMap<String, TempFolderNode>,
    mut segments: std::str::Split<'_, char>,
    count: usize,
) {
    while let Some(seg) = segments.next() {
        if seg.is_empty() {
            continue;
        }
        let child = children.entry(seg.to_string()).or_default();
        if segments.clone().all(|s| s.is_empty()) {
            child.direct_count += count;
        } else {
            insert_folder_segments(&mut child.children, segments, count);
        }
        return;
    }
}

fn build_path_folder_tree(
    entries: &[IndexedPathEntry],
) -> (Vec<PathFolderNode>, usize, usize, Vec<PickerFolderOption>) {
    let mut direct_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut root_direct_count = 0usize;
    for entry in entries {
        if entry.folder.is_empty() {
            root_direct_count += 1;
        } else {
            *direct_counts.entry(entry.folder.as_str()).or_insert(0) += 1;
        }
    }

    let mut root_map: BTreeMap<String, TempFolderNode> = BTreeMap::new();
    for (folder, count) in direct_counts {
        insert_folder_segments(&mut root_map, folder.split('/'), count);
    }

    let mut folder_count = 0usize;
    let mut picker_options = Vec::new();
    if root_direct_count > 0 {
        picker_options.push(PickerFolderOption {
            full_path: "__ROOT__".to_string(),
            label: format!("根目录 ({root_direct_count})"),
        });
    }
    let tree_roots = finalize_folder_nodes(
        root_map,
        "",
        0,
        &mut folder_count,
        &mut picker_options,
    );
    (tree_roots, root_direct_count, folder_count, picker_options)
}

impl PathingUiCache {
    fn sync(&mut self, snapshot: &Arc<UiSnapshot>) {
        let ptr = Arc::as_ptr(snapshot) as usize;
        if ptr == self.last_snapshot_ptr && self.revision > 0 {
            return;
        }
        let fp = paths_fingerprint(&snapshot.paths);
        if fp == self.last_fingerprint && self.revision > 0 {
            self.last_snapshot_ptr = ptr;
            return;
        }

        self.last_snapshot_ptr = ptr;
        self.last_fingerprint = fp;
        self.revision = self.revision.wrapping_add(1).max(1);
        self.entries = snapshot
            .paths
            .iter()
            .map(|p| {
                let (folder, file_name) = split_pathing_folder_and_name(&p.file_path);
                let mut search_lower =
                    String::with_capacity(p.name.len() + p.file_path.len() + 1);
                search_lower.push_str(&p.name.to_ascii_lowercase());
                search_lower.push('\n');
                search_lower.push_str(&p.file_path.to_ascii_lowercase());
                IndexedPathEntry {
                    folder,
                    file_name,
                    search_lower,
                }
            })
            .collect();
        let (tree_roots, root_direct_count, folder_count, picker_options) =
            build_path_folder_tree(&self.entries);
        self.tree_roots = tree_roots;
        self.root_direct_count = root_direct_count;
        self.folder_count = folder_count;
        self.picker_folder_options = picker_options;
        self.main_filter_revision = 0;
        self.picker_filter_revision = 0;
    }

    fn ensure_main_filtered(&mut self, filter: &str, folder: &str, direct_only: bool) {
        let filter_trim = filter.trim();
        if self.main_filter_revision == self.revision
            && self.main_filter_text == filter_trim
            && self.main_filter_folder == folder
            && self.main_filter_direct_only == direct_only
        {
            return;
        }
        self.main_filter_revision = self.revision;
        self.main_filter_text = filter_trim.to_string();
        self.main_filter_folder = folder.to_string();
        self.main_filter_direct_only = direct_only;
        let query = filter_trim.to_ascii_lowercase();
        self.main_filtered.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !folder_matches_filter(&entry.folder, folder, direct_only) {
                continue;
            }
            if !query.is_empty() && !entry.search_lower.contains(&query) {
                continue;
            }
            self.main_filtered.push(idx);
        }
    }

    fn ensure_picker_filtered(&mut self, filter: &str, folder: &str) {
        let filter_trim = filter.trim();
        if self.picker_filter_revision == self.revision
            && self.picker_filter_text == filter_trim
            && self.picker_filter_folder == folder
        {
            return;
        }
        self.picker_filter_revision = self.revision;
        self.picker_filter_text = filter_trim.to_string();
        self.picker_filter_folder = folder.to_string();
        let query = filter_trim.to_ascii_lowercase();
        self.picker_filtered.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !folder_matches_filter(&entry.folder, folder, false) {
                continue;
            }
            if !query.is_empty() && !entry.search_lower.contains(&query) {
                continue;
            }
            self.picker_filtered.push(idx);
        }
    }
}

fn default_values_from_controls(controls: &[JsSettingControlSummary]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for ctrl in controls {
        if ctrl.name.is_empty() {
            continue;
        }
        let val = match ctrl.control_type.as_str() {
            "input-text" => ctrl
                .default
                .clone()
                .unwrap_or_else(|| serde_json::Value::String(String::new())),
            "select" => {
                let fallback = ctrl.options.first().cloned().unwrap_or_default();
                match &ctrl.default {
                    Some(serde_json::Value::String(s))
                        if ctrl.options.is_empty() || ctrl.options.contains(s) =>
                    {
                        serde_json::Value::String(s.clone())
                    }
                    Some(other) if ctrl.options.is_empty() => other.clone(),
                    _ => serde_json::Value::String(fallback),
                }
            }
            "checkbox" => serde_json::Value::Bool(
                ctrl.default
                    .as_ref()
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            ),
            "multi-checkbox" => ctrl
                .default
                .clone()
                .filter(|v| v.is_array())
                .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
            "separator" => continue,
            _ => ctrl
                .default
                .clone()
                .unwrap_or_else(|| serde_json::Value::String(String::new())),
        };
        map.insert(ctrl.name.clone(), val);
    }
    serde_json::Value::Object(map)
}

fn render_settings_ui_controls(
    ui: &mut egui::Ui,
    controls: &[JsSettingControlSummary],
    values: &mut serde_json::Value,
) {
    if !values.is_object() {
        *values = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(map) = values.as_object_mut() else {
        return;
    };

    for (idx, ctrl) in controls.iter().enumerate() {
        let label = if ctrl.label.is_empty() {
            ctrl.name.as_str()
        } else {
            ctrl.label.as_str()
        };
        match ctrl.control_type.as_str() {
            "separator" => {
                ui.add_space(4.0);
                ui.separator();
                if !label.is_empty() {
                    ui.label(
                        RichText::new(label)
                            .strong()
                            .size(12.5)
                            .color(theme::TEXT_SECONDARY),
                    );
                }
            }
            "checkbox" => {
                let mut checked = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_bool)
                    .or_else(|| ctrl.default.as_ref().and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                if ui.checkbox(&mut checked, label).changed() {
                    map.insert(ctrl.name.clone(), serde_json::Value::Bool(checked));
                }
            }
            "select" => {
                let fallback = ctrl.options.first().cloned().unwrap_or_default();
                let mut current = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        ctrl.default
                            .as_ref()
                            .and_then(serde_json::Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .unwrap_or(fallback);
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(("js_ctrl_select", idx, &ctrl.name))
                        .width(220.0)
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            for opt in &ctrl.options {
                                ui.selectable_value(&mut current, opt.clone(), opt);
                            }
                        });
                });
                map.insert(ctrl.name.clone(), serde_json::Value::String(current));
            }
            "multi-checkbox" => {
                let mut selected: BTreeSet<String> = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_array)
                    .or_else(|| ctrl.default.as_ref().and_then(serde_json::Value::as_array))
                    .map(|arr| {
                        arr.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                ui.label(RichText::new(label).strong());
                ui.horizontal_wrapped(|ui| {
                    let mut changed = false;
                    for opt in &ctrl.options {
                        let mut has = selected.contains(opt);
                        if ui.checkbox(&mut has, opt).changed() {
                            if has {
                                selected.insert(opt.clone());
                            } else {
                                selected.remove(opt);
                            }
                            changed = true;
                        }
                    }
                    if changed || !map.contains_key(&ctrl.name) {
                        let arr = selected
                            .into_iter()
                            .map(serde_json::Value::String)
                            .collect();
                        map.insert(ctrl.name.clone(), serde_json::Value::Array(arr));
                    }
                });
            }
            _ => {
                let mut text = map
                    .get(&ctrl.name)
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .or_else(|| {
                        ctrl.default.as_ref().map(|v| match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                    })
                    .unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label(label);
                    if ui
                        .add(egui::TextEdit::singleline(&mut text).desired_width(240.0))
                        .changed()
                    {
                        map.insert(ctrl.name.clone(), serde_json::Value::String(text));
                    }
                });
            }
        }
        ui.add_space(4.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_pathing_folder_and_name_cleanly() {
        assert_eq!(
            split_pathing_folder_and_name(r"璃月\采集\101.json"),
            ("璃月/采集".to_string(), "101.json".to_string())
        );
        assert_eq!(
            split_pathing_folder_and_name("single.json"),
            (String::new(), "single.json".to_string())
        );
    }

    #[test]
    fn builds_default_values_for_js_controls() {
        let controls = vec![
            JsSettingControlSummary {
                name: "mode".into(),
                control_type: "select".into(),
                label: "模式".into(),
                default: Some(serde_json::json!("fast")),
                options: vec!["safe".into(), "fast".into()],
            },
            JsSettingControlSummary {
                name: "enabled".into(),
                control_type: "checkbox".into(),
                label: "开启".into(),
                default: None,
                options: vec![],
            },
        ];
        let defaults = default_values_from_controls(&controls);
        assert_eq!(defaults["mode"], "fast");
        assert_eq!(defaults["enabled"], false);
    }

    #[test]
    fn folder_tree_groups_hierarchy_and_matches_prefixes() {
        let snapshot = Arc::new(UiSnapshot {
            paths: vec![
                PathSummary {
                    name: "路线1".into(),
                    file_path: r"矿物\紫晶块\鸣神岛.json".into(),
                    waypoint_count: 5,
                    supported_count: 5,
                    skipped_actions: vec![],
                },
                PathSummary {
                    name: "路线2".into(),
                    file_path: r"矿物\魔晶矿\蒙德.json".into(),
                    waypoint_count: 4,
                    supported_count: 4,
                    skipped_actions: vec![],
                },
                PathSummary {
                    name: "根路线".into(),
                    file_path: "root.json".into(),
                    waypoint_count: 2,
                    supported_count: 2,
                    skipped_actions: vec![],
                },
            ],
            ..Default::default()
        });
        let mut cache = PathingUiCache::default();
        cache.sync(&snapshot);
        assert_eq!(cache.root_direct_count, 1);
        assert_eq!(cache.tree_roots.len(), 1);
        assert_eq!(cache.tree_roots[0].name, "矿物");
        assert_eq!(cache.tree_roots[0].total_count, 2);
        assert_eq!(cache.tree_roots[0].children.len(), 2);

        cache.ensure_main_filtered("", "矿物", false);
        assert_eq!(cache.main_filtered, vec![0, 1]);

        cache.ensure_main_filtered("", "矿物", true);
        assert!(cache.main_filtered.is_empty());

        cache.ensure_main_filtered("", "__ROOT__", false);
        assert_eq!(cache.main_filtered, vec![2]);

        assert!(folder_matches_filter("蒙德/收集", "蒙德", false));
        assert!(!folder_matches_filter("蒙德2/收集", "蒙德", false));
    }
}
