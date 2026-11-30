mod theme;

use std::collections::VecDeque;
use std::sync::Arc;

use bgi_control::{
    CaptureMode, ControlClient, CoreCommand, CoreEvent, LogEntry, LogLevel, MAX_LOG_HISTORY,
    PathSummary, TaskLimitsConfig, TaskState, UiSnapshot,
};
use egui::{Color32, CornerRadius, Margin, RichText, Stroke, TextureHandle, TextureOptions, Vec2};
use tokio::sync::oneshot;

const MISANS_REGULAR: &[u8] = include_bytes!("../../../assets/MiSans-Regular.ttf");
const MAX_LOGS: usize = MAX_LOG_HISTORY;
const MAX_EVENTS_PER_FRAME: usize = 64;
const MAX_RAW_KEY_HISTORY: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Home,
    Triggers,
    Tasks,
    ScriptGroup,
    Pathing,
    Capture,
    Input,
    Logs,
    Settings,
    CvDebug,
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
    pathing_dir_draft: String,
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
    new_project_name: String,
    new_project_folder: String,
    new_project_type: String,
    assets_dir_draft: String,
    preferred_proc_draft: String,
    fps_draft: i32,
    drafts_initialized: bool,
    test_vk: u16,
    home_capture_expanded: bool,
    trigger_pick_expanded: bool,
    trigger_skip_expanded: bool,
    trigger_eat_expanded: bool,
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
            pathing_dir_draft: String::new(),
            pathing_runs_draft: 1,
            pathing_loop_delay_ms_draft: 1000,
            pathing_wait_for_loading_draft: false,
            pathing_auto_pick_draft: false,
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
            new_project_name: String::new(),
            new_project_folder: String::new(),
            new_project_type: "Pathing".to_string(),
            assets_dir_draft: String::new(),
            preferred_proc_draft: String::new(),
            fps_draft: 10,
            drafts_initialized: false,
            test_vk: 0x7B, // F12
            home_capture_expanded: false,
            trigger_pick_expanded: false,
            trigger_skip_expanded: false,
            trigger_eat_expanded: false,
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
        if self.selected_script_group.is_empty()
            && let Some(first) = snapshot.script_groups.first()
        {
            self.selected_script_group = first.name.clone();
        }

        self.drain_events(client);
        self.poll_replies();
        self.sync_preview_texture(&ctx, client);

        let mut shell_action = UiShellAction::None;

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
                NavTab::Triggers => self.render_triggers_tab(ui, client, &snapshot),
                NavTab::Tasks => self.render_tasks_tab(ui, client, &snapshot),
                NavTab::ScriptGroup => self.render_script_group_tab(ui, client, &snapshot),
                NavTab::Pathing => self.render_pathing_tab(ui, client, &snapshot),
                NavTab::Capture => self.render_capture_tab(ui, client, &snapshot),
                NavTab::Input => self.render_input_tab(ui, client, &snapshot),
                NavTab::Logs => self.render_logs_tab(ui, client),
                NavTab::Settings => self.render_settings_tab(ui, client, &snapshot),
                NavTab::CvDebug => self.render_cv_debug_tab(ui, client, &snapshot),
            });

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
        self.auto_skip_draft = snapshot.config.auto_skip;
        self.auto_eat_draft = snapshot.config.auto_eat;
        self.auto_cook_interval_ms_draft = snapshot.config.auto_cook_interval_ms;
        self.auto_cook_stop_on_recover_draft = snapshot.config.auto_cook_stop_on_recover;
        self.auto_cook_timeout_ms_draft = snapshot.config.auto_cook_timeout_ms;
        self.task_limits_draft = snapshot.config.task_limits.clone();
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
            | TaskState::Mining { task_name, .. } => (theme::ACCENT_AMBER, task_name.clone()),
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
                    (NavTab::Triggers, "实时触发"),
                    (NavTab::Tasks, "独立任务"),
                    (NavTab::ScriptGroup, "配置组"),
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
        if !(snapshot.task_state.is_task_active() || snapshot.script_group_progress.is_some()) {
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
                                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                                    let target_fps = this.fps_draft.clamp(1, 60) as u32;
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
                ]
                .into_iter()
                .filter(|v| *v)
                .count();

                ui.columns(3, |cols| {
                    theme::card(&mut cols[0], |ui| {
                        theme::card_title(ui, "实时触发");
                        ui.label(
                            RichText::new(format!(
                                "自动拾取 · 自动剧情 · 自动吃药\n当前已启用 {enabled_triggers}/3 项"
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
        detail: &str,
        enabled: bool,
        value: &mut bool,
        expanded: &mut bool,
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
                    let exp_text = if *expanded { "收起" } else { "说明" };
                    if ui.button(exp_text).clicked() {
                        *expanded = !*expanded;
                    }
                });
            });

            if *expanded {
                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);
                ui.label(
                    RichText::new(detail)
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                );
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
            "截图器启动后实时监控游戏画面并自动触发交互；可随时开关对应功能",
        );

        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. 截图器联动状态条（对应 C# 提示在启动页开启截图器，或直接此处一键启动）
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
                                    RichText::new("自动剧情与自动吃药可即时切换，自动拾取需在任务空闲时调整。")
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
                                    RichText::new("下方开关已可随时配置；启动截图器后实时触发与游戏遮罩才会工作。")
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

                // 2. 实时触发 CardExpander 列表（对应 C# TriggerSettingsPage）
                let mut auto_pick = self.pathing_auto_pick_draft;
                if Self::render_trigger_expander(
                    ui,
                    "自动拾取",
                    "识别游戏内拾取图标与物品列表并自动按 F（命中白名单后触发）",
                    "开启后会在连续帧确认拾取图标且处于白名单命中状态时发送 F 键。为避免与寻路任务状态冲突，任务运行期间锁定只读。",
                    !task_active,
                    &mut auto_pick,
                    &mut self.trigger_pick_expanded,
                ) {
                    self.pathing_auto_pick_draft = auto_pick;
                    self.send_cmd(
                        client,
                        "自动拾取",
                        CoreCommand::SetPathingAutoPick(auto_pick),
                    );
                }

                ui.add_space(8.0);

                let mut auto_skip = self.auto_skip_draft;
                if Self::render_trigger_expander(
                    ui,
                    "自动剧情",
                    "检测到剧情对话界面且游戏位于前台时自动按空格推进对话",
                    "仅在识别到典型对话 UI 且游戏窗口处于前台时按空格快进，内置冷却防抖，切换到其他窗口或菜单会自动停用。",
                    true,
                    &mut auto_skip,
                    &mut self.trigger_skip_expanded,
                ) {
                    self.auto_skip_draft = auto_skip;
                    self.send_cmd(
                        client,
                        "自动剧情",
                        CoreCommand::SetAutoSkipEnabled(auto_skip),
                    );
                }

                ui.add_space(8.0);

                let mut auto_eat = self.auto_eat_draft;
                if Self::render_trigger_expander(
                    ui,
                    "自动吃药 / 复活",
                    "检测到角色低血量或倒下且游戏位于前台时按 Z 使用便携营养袋",
                    "请先在游戏中装备小道具「便携营养袋」并配置回复/复活料理；触发条件基于画面主界面状态识别，不占用菜单操作。",
                    true,
                    &mut auto_eat,
                    &mut self.trigger_eat_expanded,
                ) {
                    self.auto_eat_draft = auto_eat;
                    self.send_cmd(
                        client,
                        "自动吃药",
                        CoreCommand::SetAutoEatEnabled(auto_eat),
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
                    // 左列：领取、烹饪、砍树、钓鱼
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
                        theme::card_title(ui, "自动钓鱼（手动入竿）");
                        ui.label(
                            RichText::new("游戏内手动抛竿后使用；自动识别咬钩并控制张力条。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(!task_active, theme::primary_button("尝试一次钓鱼"))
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
                        theme::card_title(ui, "圣遗物分解预览");
                        ui.label(
                            RichText::new("打开分解界面后只读扫描并统计候选，不会点击分解。")
                                .size(12.0)
                                .color(theme::TEXT_SECONDARY),
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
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
                        });
                    });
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

    /// 配置组页：左列表 + 右详情（支持一键启停、行内断点续跑与添加/移除项目）。
    fn render_script_group_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::page_header(
            ui,
            "配置组管理",
            "读取 User/ScriptGroup/*.json，支持多路线串联执行、断点续跑与项目管理（当前支持 Pathing 路线执行）",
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
                                            .desired_width(56.0)
                                            .hint_text("序号"),
                                        )
                                        .on_hover_text("可选：输入起始项目序号用于断点续跑，留空从头执行");
                                    }
                                },
                            );
                        });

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

                    // 项目列表
                    theme::card(ui, |ui| {
                        theme::card_title(ui, "包含项目");
                        ui.add_space(4.0);
                        let list_h = (avail.y - 265.0).max(160.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_projects_scroll")
                            .max_height(list_h)
                            .show(ui, |ui| {
                                if group.projects.is_empty() {
                                    ui.label(
                                        RichText::new("此配置组还没有项目，可在下方添加。")
                                            .size(12.5)
                                            .color(theme::TEXT_MUTED),
                                    );
                                }
                                for project in &group.projects {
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
                                                if !project.enabled {
                                                    theme::badge(
                                                        ui,
                                                        "禁用",
                                                        theme::TEXT_MUTED,
                                                        theme::BG_INPUT,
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
                                                    },
                                                );
                                            });
                                        });
                                    ui.add_space(4.0);
                                }
                            });
                    });

                    ui.add_space(8.0);

                    // 添加项目表单
                    theme::card(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("添加项目:").strong());
                            egui::ComboBox::from_id_salt("sg_new_proj_type")
                                .width(105.0)
                                .selected_text(&self.new_project_type)
                                .show_ui(ui, |ui| {
                                    for kind in ["Pathing", "Javascript", "KeyMouse", "Shell"] {
                                        ui.selectable_value(
                                            &mut self.new_project_type,
                                            kind.to_string(),
                                            kind,
                                        );
                                    }
                                });
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_project_folder)
                                    .desired_width(140.0)
                                    .hint_text("相对文件夹（可选）"),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.new_project_name)
                                    .desired_width(170.0)
                                    .hint_text("脚本 / 路线文件名"),
                            );
                            if ui.add(theme::primary_button("添加")).clicked() {
                                let pname = self.new_project_name.trim().to_string();
                                if !pname.is_empty() {
                                    self.send_cmd(
                                        client,
                                        "添加项目",
                                        CoreCommand::AddScriptGroupProject {
                                            group: group.name.clone(),
                                            project_type: self.new_project_type.trim().to_string(),
                                            folder_name: self.new_project_folder.trim().to_string(),
                                            name: pname,
                                        },
                                    );
                                    self.new_project_name.clear();
                                }
                            }
                        });
                    });
                },
            );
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
            "选择一条路径脚本并一键启动；支持大地图自动传送、小地图移动纠偏与常见交互动作",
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
                            RichText::new("请在下方列表中点击任意一条路径脚本。")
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

        ui.add_space(10.0);

        // 路线列表卡片
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("路线列表").strong());
                ui.add(
                    egui::TextEdit::singleline(&mut self.path_filter)
                        .desired_width(260.0)
                        .hint_text("搜索路线名称或目录关键字..."),
                );
                if ui.button("刷新路线").clicked() {
                    self.send_cmd(client, "刷新路径", CoreCommand::RefreshPaths);
                }
                if ui.button("目录设置").clicked() {
                    self.active_tab = NavTab::Settings;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(
                        RichText::new(format!("共 {} 条", snapshot.paths.len()))
                            .size(12.0)
                            .color(theme::TEXT_SECONDARY),
                    );
                });
            });

            ui.add_space(6.0);
            let filter_lower = self.path_filter.to_ascii_lowercase();
            egui::ScrollArea::vertical()
                .id_salt("path_list_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for path in &snapshot.paths {
                        if !filter_lower.is_empty()
                            && !path.name.to_ascii_lowercase().contains(&filter_lower)
                            && !path.file_path.to_ascii_lowercase().contains(&filter_lower)
                        {
                            continue;
                        }
                        self.render_path_row(ui, client, snapshot, path);
                    }
                });
        });
    }

    fn render_path_row(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        path: &PathSummary,
    ) {
        let selected = snapshot
            .active_path_file
            .as_deref()
            .is_some_and(|p| p == path.file_path);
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
        let resp = egui::Frame::new()
            .fill(fill)
            .stroke(stroke)
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(&path.name)
                            .strong()
                            .color(theme::TEXT_PRIMARY),
                    );
                    theme::badge(
                        ui,
                        &format!("{} 点位", path.waypoint_count),
                        theme::ACCENT_SKY,
                        Color32::from_rgba_unmultiplied(56, 189, 248, 25),
                    );
                    if !path.skipped_actions.is_empty() {
                        theme::badge(
                            ui,
                            &format!("跳过: {}", path.skipped_actions.join(", ")),
                            theme::ACCENT_AMBER,
                            Color32::from_rgba_unmultiplied(245, 158, 11, 25),
                        );
                    }
                });
                ui.label(
                    RichText::new(&path.file_path)
                        .size(11.5)
                        .color(theme::TEXT_MUTED),
                );
            })
            .response
            .interact(egui::Sense::click());
        if resp.clicked() {
            self.send_cmd(
                client,
                "选择路径",
                CoreCommand::SelectPath {
                    file_path: path.file_path.clone(),
                },
            );
        }
        ui.add_space(4.0);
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
                if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                    let target_fps = self.fps_draft.clamp(1, 60) as u32;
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
                        "帧 #{} | 原图 {}x{} -> 预览 {}x{} | 抓图耗时 {:.2} ms",
                        frame.seq,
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
                                    .desired_width(420.0),
                            );
                            if ui.add(theme::primary_button("应用并扫描")).clicked() {
                                let dir = self.pathing_dir_draft.clone();
                                self.send_cmd(
                                    client,
                                    "设置路径目录",
                                    CoreCommand::SetPathingDir(dir),
                                );
                            }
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
                        if resp.drag_stopped() || (resp.changed() && !resp.dragged()) {
                            let target_fps = self.fps_draft.clamp(1, 60) as u32;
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
}
