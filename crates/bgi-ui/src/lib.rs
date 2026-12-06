#! [allow(unused_imports)]
mod pages;
mod path_cache;
mod settings_controls;
mod shell;
mod theme;
#[cfg(test)]
mod tests;

use pages::pathing::PathPreviewCache;
use path_cache::*;
use settings_controls::*;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;

use bgi_control::{
    AutoBossConfig, AutoDomainConfig, AutoFightConfig, AutoLeyLineConfig, AutoMusicGameConfig,
    AutoPickListMode, AutoSkipOptionMode, AutoStygianConfig, BatchScriptGroupProject, CaptureMode,
    ControlClient, CoreCommand, CoreEvent, DomainCategory, GenshinStartConfig, HtmlMaskConfig,
    JsScriptSummary,
    JsSettingControlSummary, LogEntry, LogLevel, MAX_LOG_HISTORY, MacroConfig, MapMaskConfig,
    NotificationConfig, OneDragonStepKind, PathSummary, RepoEntrySummary,
    ScriptGroupProjectSummary, ScriptRepoConfig, SkillCdConfig, TaskLimitsConfig, TaskState,
    UiSnapshot, UseRedeemCodeConfig,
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
    Triggers,
    Tasks,
    Repo,
    ScriptGroup,
    Scripts,
    Pathing,
    Capture,
    Input,
    Logs,
    Settings,
    CvDebug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CaptureSubTab {
    #[default]
    Preview,
    CvDebug,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RepoCategoryFilter {
    #[default]
    All,
    Pathing,
    Js,
    Combat,
    Tcg,
    Subscribed,
    Updatable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TriggersSubTab {
    #[default]
    Basic,
    Overlay,
    Leases,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum TasksSubTab {
    #[default]
    Combat,
    Daily,
    LifeMacro,
    Growth,
    Results,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum ScriptsSubTab {
    #[default]
    JsScripts,
    KeyMouse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SettingsSubTab {
    #[default]
    General,
    Performance,
    Notify,
    About,
}

#[derive(Debug, Clone)]
enum SettingsModalTarget {
    StandaloneJs {
        folder_name: String,
    },
    GroupProject {
        group: String,
        index: i32,
        has_params: bool,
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
    toast_timestamp: Option<std::time::Instant>,
    theme_mode: theme::ThemeMode,
    triggers_sub_tab: TriggersSubTab,
    tasks_sub_tab: TasksSubTab,
    scripts_sub_tab: ScriptsSubTab,
    settings_sub_tab: SettingsSubTab,
    capture_sub_tab: CaptureSubTab,
    repo_category_filter: RepoCategoryFilter,
    repo_folder_filter: String,
    repo_search: String,
    repo_uri_draft: String,
    repo_uri_modal_open: bool,
    repo_delete_local_on_unsub: bool,
    repo_cfg_draft: ScriptRepoConfig,
    genshin_start_draft: GenshinStartConfig,
    last_synced_genshin_path: String,
    restore_focus_on_lost_draft: bool,
    map_gray_mode_draft: String,
    enable_e_skill_classify_draft: bool,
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
    pathing_options_expanded: bool,
    pathing_preview_expanded: bool,
    pathing_preview_cache: Option<PathPreviewCache>,
    repo_tools_expanded: bool,
    sg_create_expanded: bool,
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
    auto_fight_draft: AutoFightConfig,
    telemetry_jsonl_draft: bool,
    macro_cfg_draft: MacroConfig,
    auto_domain_draft: AutoDomainConfig,
    domain_category_filter: Option<DomainCategory>,
    domain_search_filter: String,
    auto_ley_line_draft: AutoLeyLineConfig,
    auto_music_draft: AutoMusicGameConfig,
    auto_boss_draft: AutoBossConfig,
    auto_stygian_draft: AutoStygianConfig,
    redeem_codes_draft: UseRedeemCodeConfig,
    sg_expanded_children: std::collections::HashSet<String>,
    map_mask_draft: MapMaskConfig,
    html_mask_draft: HtmlMaskConfig,
    trigger_map_expanded: bool,
    trigger_html_expanded: bool,
    km_record_name_draft: String,
    frame_record_path_draft: String,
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
            toast_timestamp: None,
            theme_mode: theme::ThemeMode::Dark,
            triggers_sub_tab: TriggersSubTab::default(),
            tasks_sub_tab: TasksSubTab::default(),
            scripts_sub_tab: ScriptsSubTab::default(),
            settings_sub_tab: SettingsSubTab::default(),
            capture_sub_tab: CaptureSubTab::default(),
            repo_category_filter: RepoCategoryFilter::default(),
            repo_folder_filter: String::new(),
            repo_search: String::new(),
            repo_uri_draft: String::new(),
            repo_uri_modal_open: false,
            repo_delete_local_on_unsub: true,
            repo_cfg_draft: ScriptRepoConfig::default(),
            genshin_start_draft: GenshinStartConfig::default(),
            last_synced_genshin_path: String::new(),
            restore_focus_on_lost_draft: false,
            map_gray_mode_draft: "lazy".to_string(),
            enable_e_skill_classify_draft: false,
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
            pathing_options_expanded: false,
            pathing_preview_expanded: false,
            pathing_preview_cache: None,
            repo_tools_expanded: false,
            sg_create_expanded: false,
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
            auto_fight_draft: AutoFightConfig::default(),
            telemetry_jsonl_draft: false,
            macro_cfg_draft: MacroConfig::default(),
            auto_domain_draft: AutoDomainConfig::default(),
            domain_category_filter: None,
            domain_search_filter: String::new(),
            auto_ley_line_draft: AutoLeyLineConfig::default(),
            auto_music_draft: AutoMusicGameConfig::default(),
            auto_boss_draft: AutoBossConfig::default(),
            auto_stygian_draft: AutoStygianConfig::default(),
            redeem_codes_draft: UseRedeemCodeConfig::default(),
            sg_expanded_children: std::collections::HashSet::new(),
            map_mask_draft: MapMaskConfig::default(),
            html_mask_draft: HtmlMaskConfig::default(),
            trigger_map_expanded: false,
            trigger_html_expanded: false,
            km_record_name_draft: String::new(),
            frame_record_path_draft: "log/replay/frames.bgi".to_string(),
            notification_draft: NotificationConfig::default(),
        }
    }

    pub fn set_active_tab(&mut self, tab: NavTab) {
        if tab == NavTab::CvDebug {
            self.active_tab = NavTab::Capture;
            self.capture_sub_tab = CaptureSubTab::CvDebug;
        } else {
            self.active_tab = tab;
        }
    }

    /// 离屏预览 / 自动化 UI 测试入口：直接定位到某页的第 `sub` 个子标签。
    ///
    /// `sub` 越界时回落到第 0 个子标签；无子标签的页面忽略该参数。
    /// 与 [`Self::set_active_tab`] 的区别是**不会**改写 `NavTab::CvDebug`
    /// 的语义，便于按 `(页面, 子标签)` 全量遍历截图。
    pub fn set_preview_route(&mut self, tab: NavTab, sub: usize) {
        self.set_active_tab(tab);
        match tab {
            NavTab::Triggers => {
                self.triggers_sub_tab = match sub % 3 {
                    0 => TriggersSubTab::Basic,
                    1 => TriggersSubTab::Overlay,
                    _ => TriggersSubTab::Leases,
                };
            }
            NavTab::Tasks => {
                self.tasks_sub_tab = match sub % 5 {
                    0 => TasksSubTab::Combat,
                    1 => TasksSubTab::Daily,
                    2 => TasksSubTab::LifeMacro,
                    3 => TasksSubTab::Growth,
                    _ => TasksSubTab::Results,
                };
            }
            NavTab::Scripts => {
                self.scripts_sub_tab = if sub % 2 == 0 {
                    ScriptsSubTab::JsScripts
                } else {
                    ScriptsSubTab::KeyMouse
                };
            }
            NavTab::Settings => {
                self.settings_sub_tab = match sub % 4 {
                    0 => SettingsSubTab::General,
                    1 => SettingsSubTab::Performance,
                    2 => SettingsSubTab::Notify,
                    _ => SettingsSubTab::About,
                };
            }
            NavTab::Capture => {
                self.capture_sub_tab = if sub % 2 == 0 {
                    CaptureSubTab::Preview
                } else {
                    CaptureSubTab::CvDebug
                };
            }
            _ => {}
        }
    }

    /// 离屏预览 / 自动化 UI 测试入口：切换深浅主题并立即重建样式。
    pub fn set_preview_theme(&mut self, ctx: &egui::Context, dark: bool) {
        self.theme_mode = if dark {
            theme::ThemeMode::Dark
        } else {
            theme::ThemeMode::Light
        };
        theme::apply_theme_mode(ctx, self.theme_mode);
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
                NavTab::Repo => {
                    let zip_path = dropped_paths
                        .iter()
                        .find(|p| p.to_ascii_lowercase().ends_with(".zip"))
                        .or_else(|| dropped_paths.first())
                        .cloned();
                    if let Some(path) = zip_path {
                        self.send_cmd(
                            client,
                            "拖拽导入离线仓库 ZIP",
                            CoreCommand::ImportRepoZip { path },
                        );
                    }
                }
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

        if let Some((_, is_err)) = &self.status_toast
            && !*is_err
            && self
                .toast_timestamp
                .is_some_and(|t| t.elapsed() >= std::time::Duration::from_secs(5))
        {
            self.status_toast = None;
            self.toast_timestamp = None;
        }

        let p = theme::palette(&ctx);
        let mut shell_action = UiShellAction::None;

        if snapshot.pip_active {
            self.render_pip_view(ui, client, &snapshot);
            return shell_action;
        }

        self.render_top_bar(ui, client, &snapshot, &mut shell_action);
        self.render_top_nav(ui, &snapshot);
        self.render_status_footer(ui);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_canvas)
                    .inner_margin(Margin::symmetric(14, 10)),
            )
            .show(ui, |ui| match self.active_tab {
                NavTab::Home => self.render_home_tab(ui, client, &snapshot),
                NavTab::Triggers => self.render_triggers_tab(ui, client, &snapshot),
                NavTab::Tasks => self.render_tasks_tab(ui, client, &snapshot),
                NavTab::Repo => self.render_repo_tab(ui, client, &snapshot),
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
        self.auto_fight_draft = snapshot.config.auto_fight.clone();
        self.telemetry_jsonl_draft = snapshot.config.telemetry_jsonl_enabled;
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
        self.map_mask_draft = snapshot.config.map_mask.clone();
        self.html_mask_draft = snapshot.config.html_mask.clone();
        self.fishing_dry_run_draft = snapshot.config.fishing_dry_run;
        self.assets_dir_draft = snapshot.config.assets_dir.clone();
        self.preferred_proc_draft = snapshot.config.preferred_process.clone();
        self.fps_draft = snapshot.config.preview_fps as i32;
        self.restore_focus_on_lost_draft = snapshot.config.restore_focus_on_lost;
        self.map_gray_mode_draft = snapshot.config.map_gray_mode.clone();
        self.enable_e_skill_classify_draft = snapshot.config.enable_e_skill_classify;
        self.repo_cfg_draft = snapshot.config.script_repo.clone();
        self.genshin_start_draft = snapshot.config.genshin_start.clone();
        self.last_synced_genshin_path = snapshot.config.genshin_start.install_path.clone();
        self.drafts_initialized = true;
    }

    fn status_summary(ctx: &egui::Context, snapshot: &UiSnapshot) -> (Color32, String) {
        let p = theme::palette(ctx);
        if let Some(p_prog) = &snapshot.script_group_progress {
            let idx = (p_prog.project_index + 1).min(p_prog.project_total.max(1));
            return (
                p.accent_amber,
                format!("配置组「{}」({idx}/{})", p_prog.group_name, p_prog.project_total),
            );
        }
        if let Some(script) = &snapshot.active_script_name {
            return (p.accent_amber, format!("运行脚本：{script}"));
        }
        match &snapshot.task_state {
            TaskState::Idle => {
                if snapshot.capturer_active {
                    (p.accent_green, "截图器运行中".to_string())
                } else {
                    (p.text_secondary, "待机中".to_string())
                }
            }
            TaskState::Previewing => (
                p.accent_sky,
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
                p.accent_amber,
                format!("寻路「{task_name}」({current_index}/{total_points})"),
            ),
            TaskState::Cooking { task_name, .. }
            | TaskState::ClaimingRewards { task_name, .. }
            | TaskState::OpeningChest { task_name, .. }
            | TaskState::AutoWood { task_name, .. }
            | TaskState::OneKeyExpedition { task_name, .. }
            | TaskState::Fishing { task_name, .. }
            | TaskState::Mining { task_name, .. }
            | TaskState::Fighting { task_name, .. } => (p.accent_amber, task_name.clone()),
            TaskState::SalvagePreview { task_name, .. } => (p.accent_sky, task_name.clone()),
            TaskState::Stopping {
                task_name,
                current_index,
                total_points,
                ..
            } => (
                p.accent_red,
                format!("正在停止「{task_name}」({current_index}/{total_points})"),
            ),
            TaskState::Error(e) => (p.accent_red, format!("异常: {e}")),
        }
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
                    self.set_toast(
                        format!("触发热键 [{combo}] -> {}", action.label()),
                        false,
                    );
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
                        Ok(()) => self.set_toast(format!("{label}: 完成"), false),
                        Err(e) => self.set_toast(format!("{label}失败: {e}"), true),
                    }
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    i += 1;
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    let (label, _) = self.pending_replies.swap_remove(i);
                    self.set_toast(format!("{label}: 核心未响应"), true);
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

    pub(crate) fn set_toast(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status_toast = Some((msg.into(), is_err));
        self.toast_timestamp = Some(std::time::Instant::now());
    }

    fn send_cmd(&mut self, client: &ControlClient, label: &str, cmd: CoreCommand) {
        match client.send_cmd(cmd) {
            Ok(rx) => self.pending_replies.push((label.to_string(), rx)),
            Err(e) => self.set_toast(format!("{label}: {e}"), true),
        }
    }

    fn render_pip_view(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(p.bg_canvas)
                    .inner_margin(Margin::same(8)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    let (dot_color, status_text) = Self::status_summary(ui.ctx(), snapshot);
                    // 先给右侧按钮留出固定宽度，状态文案再长也只截断自己，不会把按钮挤出窗口
                    let pill_max = (ui.available_width() - 206.0).max(96.0);
                    theme::status_pill_fit(ui, dot_color, &status_text, pill_max);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(theme::subtle_button(ui.ctx(), "还原窗口")).clicked() {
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
                        if ui.add(theme::subtle_button(ui.ctx(), cap_label)).clicked() {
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
                    // 占位块按 16:9 撑开，和真正出帧时保持同一块画面区域，避免布局跳动
                    let box_h = (avail.x * 9.0 / 16.0).min(avail.y.max(60.0));
                    ui.allocate_ui_with_layout(
                        Vec2::new(avail.x, box_h),
                        egui::Layout::centered_and_justified(egui::Direction::TopDown),
                        |ui| {
                            theme::card(ui, |ui| {
                                ui.centered_and_justified(|ui| {
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(if snapshot.capturer_active {
                                                "等待画面预览帧（请在设置或主页启用实时预览）"
                                            } else {
                                                "点击右上角“开捕”开启游戏画面捕获与置顶监控"
                                            })
                                            .size(theme::text::BODY)
                                            .color(p.text_muted),
                                        )
                                        .wrap(),
                                    );
                                });
                            });
                        },
                    );
                }
            });
    }

}
