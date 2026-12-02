#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        shell_action: &mut UiShellAction,
    ) {
        let p = theme::palette(ui.ctx());
        egui::Panel::top("bgi_top_bar")
            .frame(
                egui::Frame::new()
                    .fill(p.bg_topbar)
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .inner_margin(Margin::symmetric(10, 6)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    // Geometric vector emblem
                    let (logo_rect, _) =
                        ui.allocate_exact_size(Vec2::splat(22.0), egui::Sense::hover());
                    if ui.is_rect_visible(logo_rect) {
                        let painter = ui.painter();
                        painter.rect_filled(logo_rect, CornerRadius::same(6), p.accent_blue);
                        let c = logo_rect.center();
                        let diamond = vec![
                            egui::pos2(c.x, c.y - 6.0),
                            egui::pos2(c.x + 6.0, c.y),
                            egui::pos2(c.x, c.y + 6.0),
                            egui::pos2(c.x - 6.0, c.y),
                        ];
                        painter.add(egui::Shape::convex_polygon(
                            diamond,
                            Color32::WHITE,
                            Stroke::NONE,
                        ));
                    }

                    ui.label(
                        RichText::new("BetterGI")
                            .size(theme::text::DISPLAY)
                            .strong()
                            .color(p.text_primary),
                    );
                    theme::badge(ui, "RS", p.accent_sky, p.soft_tint(p.accent_sky));

                    let (dot_color, status_text) = Self::status_summary(ui.ctx(), snapshot);
                    if ui.available_width() > 600.0 {
                        theme::status_pill(ui, dot_color, &status_text);
                    }

                    let picker_w = (ui.available_width() - 220.0).clamp(95.0, 200.0);
                    self.render_window_picker(
                        ui,
                        client,
                        snapshot,
                        picker_w,
                        "top_window_selector",
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.add(theme::subtle_button(ui.ctx(), "退出")).clicked() {
                            *shell_action = UiShellAction::QuitApp;
                        }
                        let pip_label = if snapshot.pip_active {
                            "还原"
                        } else {
                            "画中画"
                        };
                        if ui
                            .add(theme::subtle_button(ui.ctx(), pip_label))
                            .on_hover_text("切换置顶紧凑预览与状态小窗")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "切换画中画",
                                CoreCommand::SetPictureInPictureEnabled(!snapshot.pip_active),
                            );
                        }

                        let task_busy = snapshot.task_state.is_task_active()
                            || snapshot.script_group_progress.is_some()
                            || snapshot.active_script_name.is_some();
                        if task_busy {
                            if ui
                                .add(theme::danger_button("停止"))
                                .on_hover_text("立即中断当前任务并释放所有按键")
                                .clicked()
                            {
                                self.send_cmd(client, "停止任务", CoreCommand::EmergencyStop);
                            }
                        } else if snapshot.capturer_active {
                            if ui
                                .add(theme::danger_button("停止"))
                                .on_hover_text("停止截图器与实时触发")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "停止截图器",
                                    CoreCommand::SetCapturerActive(false),
                                );
                            }
                        } else if ui
                            .add(theme::success_button("启动"))
                            .on_hover_text("启动截图器与实时触发")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "启动截图器",
                                CoreCommand::SetCapturerActive(true),
                            );
                        }
                    });
                });
            });
    }

    pub(crate) fn render_window_picker(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        width: f32,
        id_salt: &str,
    ) {
        let p = theme::palette(ui.ctx());
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            let cur_title = snapshot
                .selected_window
                .as_ref()
                .map(|w| format!("{} ({}x{})", w.title, w.width, w.height))
                .unwrap_or_else(|| "未绑定窗口".to_string());

            egui::ComboBox::from_id_salt(id_salt)
                .width(width)
                .selected_text(cur_title)
                .show_ui(ui, |ui| {
                    if snapshot.available_windows.is_empty() {
                        ui.label(
                            RichText::new("暂无候选窗口，请先打开游戏后点刷新")
                                .color(p.text_secondary),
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
                .add(theme::subtle_button(ui.ctx(), "刷新"))
                .on_hover_text("重新扫描桌面窗口列表")
                .clicked()
            {
                self.send_cmd(client, "刷新窗口", CoreCommand::RefreshWindows);
            }
        });
    }

    pub(crate) fn render_sidebar(&mut self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        let p = theme::palette(ui.ctx());
        let enabled_triggers = [
            self.pathing_auto_pick_draft,
            self.auto_skip_draft,
            self.auto_eat_draft,
            self.quick_teleport_draft,
            self.auto_fishing_trigger_draft,
        ]
        .into_iter()
        .filter(|v| *v)
        .count();
        let trigger_badge = format!("{enabled_triggers}/5");
        let group_badge = snapshot.script_groups.len().to_string();
        let path_badge = snapshot.paths.len().to_string();
        let repo_updatable = snapshot.repo_catalog.updatable_count;
        let repo_subscribed = snapshot.repo_catalog.subscribed_paths.len();
        let repo_badge_str = if repo_updatable > 0 {
            format!("+{repo_updatable}")
        } else if repo_subscribed > 0 {
            repo_subscribed.to_string()
        } else {
            String::new()
        };
        let repo_badge_opt = (!repo_badge_str.is_empty()).then_some(repo_badge_str.as_str());
        let repo_dot = if snapshot.repo_catalog.updating {
            Some(p.accent_sky)
        } else if repo_updatable > 0 {
            Some(p.accent_amber)
        } else {
            None
        };

        egui::Panel::left("bgi_nav")
            .resizable(false)
            .default_size(160.0)
            .frame(
                egui::Frame::new()
                    .fill(p.bg_sidebar)
                    .stroke(Stroke::new(1.0, p.border_subtle))
                    .inner_margin(Margin::symmetric(8, 8)),
            )
            .show(ui, |ui| {
                // 侧栏布局：导航用 `ScrollArea::max_height` 显式限高，状态卡用 `Area` 定位到
                // 底部。同一层 Ui 上连续 `Panel::bottom` + `CentralPanel` 不会互相让位
                //（两者都读 `available_rect_before_wrap`），矮窗口下状态卡会盖住「系统设置」。
                let full = ui.max_rect();
                // 状态卡贴窗口底边：用 `screen_rect` 而不是侧栏自己的 rect——后者在不同
                // 窗口高度下拿到的 bottom 并不等于可视区底部（曾导致卡片压住导航末项）。
                let card_h = 70.0;
                let card_top = ui.ctx().content_rect().bottom() - 8.0 - card_h;
                // 导航 12 项约 500px + 卡片 70px：工作区不足约 570px 时状态卡会和导航抢位置，直接隐藏
                //（这几项信息在顶栏状态胶囊里也看得到）。
                let show_status = (card_top - full.top()) >= 570.0;
                let nav_h = if show_status {
                    (card_top - 8.0 - full.top()).max(80.0)
                } else {
                    full.height()
                };

                egui::ScrollArea::vertical()
                    .id_salt("sidebar_nav_scroll")
                    .max_height(nav_h)
                    // 高度方向允许收缩：`auto_shrink[1]=false` 会把最小高度顶到
                    // `available_height`，从而无视 `max_height`，内容就溢出到状态卡上。
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                                ui.label(
                                    RichText::new("日常运行")
                                        .size(theme::text::CAPTION)
                                        .strong()
                                        .color(p.text_muted),
                                );
                                ui.add_space(2.0);
                                for (tab, icon, label, badge_opt, dot_opt) in [
                                    (
                                        NavTab::Home,
                                        theme::NavIcon::Home,
                                        "启动主页",
                                        None,
                                        snapshot.capturer_active.then_some(p.accent_green),
                                    ),
                                    (
                                        NavTab::OneDragon,
                                        theme::NavIcon::OneDragon,
                                        "一条龙",
                                        None,
                                        None,
                                    ),
                                    (
                                        NavTab::Triggers,
                                        theme::NavIcon::Triggers,
                                        "实时触发",
                                        Some(trigger_badge.as_str()),
                                        None,
                                    ),
                                    (
                                        NavTab::Tasks,
                                        theme::NavIcon::Tasks,
                                        "独立任务",
                                        None,
                                        snapshot
                                            .task_state
                                            .is_task_active()
                                            .then_some(p.accent_amber),
                                    ),
                                ] {
                                    if theme::nav_button(
                                        ui,
                                        self.active_tab == tab,
                                        icon,
                                        label,
                                        badge_opt,
                                        dot_opt,
                                    )
                                    .clicked()
                                    {
                                        self.active_tab = tab;
                                    }
                                }

                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("仓库与编排")
                                        .size(theme::text::CAPTION)
                                        .strong()
                                        .color(p.text_muted),
                                );
                                ui.add_space(2.0);
                                for (tab, icon, label, badge_opt, dot_opt) in [
                                    (
                                        NavTab::Repo,
                                        theme::NavIcon::Repo,
                                        "脚本仓库",
                                        repo_badge_opt,
                                        repo_dot,
                                    ),
                                    (
                                        NavTab::ScriptGroup,
                                        theme::NavIcon::ScriptGroup,
                                        "配置组",
                                        Some(group_badge.as_str()),
                                        snapshot
                                            .script_group_progress
                                            .as_ref()
                                            .map(|_| p.accent_amber),
                                    ),
                                    (
                                        NavTab::Pathing,
                                        theme::NavIcon::Pathing,
                                        "地图追踪",
                                        Some(path_badge.as_str()),
                                        None,
                                    ),
                                    (
                                        NavTab::Scripts,
                                        theme::NavIcon::Scripts,
                                        "脚本与宏",
                                        None,
                                        snapshot
                                            .active_script_name
                                            .as_ref()
                                            .map(|_| p.accent_amber),
                                    ),
                                ] {
                                    if theme::nav_button(
                                        ui,
                                        self.active_tab == tab,
                                        icon,
                                        label,
                                        badge_opt,
                                        dot_opt,
                                    )
                                    .clicked()
                                    {
                                        self.active_tab = tab;
                                    }
                                }

                                ui.add_space(10.0);
                                ui.label(
                                    RichText::new("系统与诊断")
                                        .size(theme::text::CAPTION)
                                        .strong()
                                        .color(p.text_muted),
                                );
                                ui.add_space(2.0);
                                for (tab, icon, label) in [
                                    (NavTab::Capture, theme::NavIcon::Capture, "捕获与诊断"),
                                    (NavTab::Input, theme::NavIcon::Input, "热键与输入"),
                                    (NavTab::Logs, theme::NavIcon::Logs, "运行日志"),
                                    (NavTab::Settings, theme::NavIcon::Settings, "系统设置"),
                                ] {
                                    if theme::nav_button(
                                        ui,
                                        self.active_tab == tab,
                                        icon,
                                        label,
                                        None,
                                        None,
                                    )
                                    .clicked()
                                    {
                                        self.active_tab = tab;
                                    }
                                }
                                ui.add_space(6.0);
                    });

                if show_status {
                    let (cap_line, cap_color) = if snapshot.capturer_active {
                        ("截图器: 运行中", p.accent_green)
                    } else {
                        ("截图器: 未启动", p.text_muted)
                    };
                    let win_line = snapshot
                        .selected_window
                        .as_ref()
                        .map(|w| format!("窗口: {}x{}", w.width, w.height))
                        .unwrap_or_else(|| "窗口: 未绑定".to_string());
                    let (hk_line, hk_color) = if snapshot.raw_input_active {
                        ("热键: 监听中", p.accent_green)
                    } else {
                        ("热键: 未就绪", p.accent_amber)
                    };
                    egui::Area::new(egui::Id::new("bgi_nav_status"))
                        .fixed_pos(egui::pos2(full.left(), card_top))
                        .order(egui::Order::Middle)
                        .show(ui.ctx(), |ui| {
                            ui.set_width(full.width());
                            egui::Frame::new()
                                .fill(p.bg_card)
                                .stroke(Stroke::new(1.0, p.border_subtle))
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::symmetric(8, 5))
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.5;
                                        ui.label(
                                            RichText::new(cap_line)
                                                .size(theme::text::CAPTION)
                                                .strong()
                                                .color(cap_color),
                                        );
                                        ui.label(
                                            RichText::new(win_line)
                                                .size(theme::text::CAPTION)
                                                .color(p.text_primary),
                                        );
                                        ui.label(
                                            RichText::new(hk_line).size(theme::text::CAPTION).color(hk_color),
                                        );
                                    });
                                });
                        });
                }
            });
    }

    pub(crate) fn render_status_footer(&mut self, ui: &mut egui::Ui) {
        if let Some((msg, is_err)) = self.status_toast.clone() {
            let p = theme::palette(ui.ctx());
            let accent = if is_err { p.accent_red } else { p.accent_green };
            let text_color = if is_err {
                p.error_text()
            } else {
                p.accent_green
            };
            egui::Panel::bottom("bgi_status_footer")
                .frame(
                    egui::Frame::new()
                        .fill(p.bg_topbar)
                        .stroke(Stroke::new(1.0, p.border_tint(accent)))
                        .inner_margin(Margin::symmetric(14, 6)),
                )
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let (dot_r, _) =
                            ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 3.5, accent);
                        ui.add(
                            egui::Label::new(RichText::new(msg).size(theme::text::UI).color(text_color))
                                .truncate(),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("关闭").clicked() {
                                self.status_toast = None;
                                self.toast_timestamp = None;
                            }
                        });
                    });
                });
        }
    }

    pub(crate) fn render_active_task_banner(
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
        let p = theme::palette(ui.ctx());
        theme::accent_card(ui, p.accent_sky, |ui| {
            theme::split_row(
                ui,
                110.0,
                |ui| {
                    let (_, text) = Self::status_summary(ui.ctx(), snapshot);
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("当前执行：{text}"))
                                .size(theme::text::TITLE)
                                .strong()
                                .color(p.text_primary),
                        )
                        .truncate(),
                    );
                },
                |ui| {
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
                },
            );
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

    pub(crate) fn render_home_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let (status_color, status_text) = Self::status_summary(ui.ctx(), snapshot);

        egui::ScrollArea::vertical()
            .id_salt("home_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 1. 紧凑顶部总览 + 截图器控制卡（原 Hero + 截图器二合一）
                let launcher_body = |ui: &mut egui::Ui, this: &mut Self| {
                    let p = theme::palette(ui.ctx());
                    let title_block = |ui: &mut egui::Ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 3.0;
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new("BetterGI · 更好的原神")
                                            .size(theme::text::DISPLAY)
                                            .strong()
                                            .color(p.text_primary),
                                    );
                                    if let Some(win) = &snapshot.selected_window {
                                        theme::badge(
                                            ui,
                                            &format!("{} ({}x{})", win.title, win.width, win.height),
                                            p.accent_sky,
                                            p.soft_tint(p.accent_sky),
                                        );
                                    } else {
                                        theme::badge(
                                            ui,
                                            &format!("匹配: {}", snapshot.config.preferred_process),
                                            p.text_secondary,
                                            p.bg_card_alt,
                                        );
                                    }
                                    theme::badge(
                                        ui,
                                        snapshot.config.capture_mode.label(),
                                        p.text_secondary,
                                        p.bg_card_alt,
                                    );
                                });
                                ui.label(
                                    RichText::new("启动截图器后，实时触发器与游戏内悬浮遮罩即可生效")
                                        .size(theme::text::BODY)
                                        .color(p.text_secondary),
                                );
                            });
                    };
                    let control_block = |ui: &mut egui::Ui, this: &mut Self| {
                            theme::status_pill(ui, status_color, &status_text);
                            if snapshot.capturer_active {
                                if ui.add(theme::danger_button("停止")).clicked() {
                                    this.send_cmd(
                                        client,
                                        "停止截图器",
                                        CoreCommand::SetCapturerActive(false),
                                    );
                                }
                            } else if ui.add(theme::success_button("启动")).clicked() {
                                this.send_cmd(
                                    client,
                                    "启动截图器",
                                    CoreCommand::SetCapturerActive(true),
                                );
                            }
                            let exp_label = if this.home_capture_expanded {
                                "收起"
                            } else {
                                "配置"
                            };
                            if ui.add(theme::subtle_button(ui.ctx(), exp_label)).clicked() {
                                this.home_capture_expanded = !this.home_capture_expanded;
                            }
                    };
                    // 窄窗口（真机 1120×740@140% ≈ 800×528 逻辑像素）里「左标题 + 右控件」
                    // 会把徽标挤成竖排单字，改为上下排布：标题占整行，控件另起一行。
                    if ui.available_width() < 640.0 {
                        ui.vertical(|ui| {
                            title_block(ui);
                            ui.add_space(6.0);
                            ui.horizontal_wrapped(|ui| control_block(ui, this));
                        });
                    } else {
                        theme::split_row(
                            ui,
                            250.0,
                            |ui| title_block(ui),
                            |ui| control_block(ui, this),
                        );
                    }

                    if this.home_capture_expanded {
                        ui.add_space(6.0);
                        theme::hairline_divider(ui);
                        ui.add_space(6.0);

                        theme::setting_row(
                            ui,
                            "截图模式",
                            "推荐 WGC（Win10/11）或 BitBlt",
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

                        ui.add_space(4.0);
                        theme::setting_row(ui, "抓图预览帧率 (FPS)", "1~60 FPS", |ui| {
                            let resp = ui.add(egui::Slider::new(&mut this.fps_draft, 1..=60));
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
                        });
                    }
                };

                if snapshot.capturer_active {
                    theme::accent_card(ui, p.accent_green, |ui| launcher_body(ui, self));
                } else {
                    theme::card(ui, |ui| launcher_body(ui, self));
                }

                ui.add_space(6.0);
                self.render_active_task_banner(ui, client, snapshot);

                // 2. 常用触发器快捷开关（轻量单行卡片）
                theme::card(ui, |ui| {
                    let task_active = snapshot.task_state.is_task_active();
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        ui.label(
                            RichText::new("实时触发")
                                .size(theme::text::UI)
                                .strong()
                                .color(p.text_primary),
                        );
                        ui.add_enabled_ui(!task_active, |ui| {
                            ui.horizontal(|ui| {
                                ui.label("自动拾取");
                                if theme::toggle_switch(ui, &mut self.pathing_auto_pick_draft)
                                    .changed()
                                {
                                    self.send_cmd(
                                        client,
                                        "自动拾取",
                                        CoreCommand::SetPathingAutoPick(
                                            self.pathing_auto_pick_draft,
                                        ),
                                    );
                                }
                            });
                        });
                        ui.horizontal(|ui| {
                            ui.label("自动剧情");
                            if theme::toggle_switch(ui, &mut self.auto_skip_draft).changed() {
                                self.send_cmd(
                                    client,
                                    "自动剧情",
                                    CoreCommand::SetAutoSkipEnabled(self.auto_skip_draft),
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("自动吃药");
                            if theme::toggle_switch(ui, &mut self.auto_eat_draft).changed() {
                                self.send_cmd(
                                    client,
                                    "自动吃药",
                                    CoreCommand::SetAutoEatEnabled(self.auto_eat_draft),
                                );
                            }
                        });
                        ui.horizontal(|ui| {
                            ui.label("快速传送");
                            if theme::toggle_switch(ui, &mut self.quick_teleport_draft)
                                .changed()
                            {
                                self.send_cmd(
                                    client,
                                    "快速传送",
                                    CoreCommand::SetQuickTeleportEnabled(
                                        self.quick_teleport_draft,
                                    ),
                                );
                            }
                        });
                        if ui
                            .add(theme::subtle_button(ui.ctx(), "详细参数"))
                            .clicked()
                        {
                            self.active_tab = NavTab::Triggers;
                        }
                    });
                });

                ui.add_space(6.0);

                // 3. 响应式功能动线直达 (宽度 < 680px 自动单列)
                theme::responsive_columns_with(
                    ui,
                    680.0,
                    self,
                    |ui, this| {
                        theme::card(ui, |ui| {
                            theme::card_title(ui, "脚本仓库与订阅");
                            ui.label(
                                RichText::new(format!(
                                    "已订阅 {} 项 · 待更新 {} 项 · 独立保存在 User/",
                                    snapshot.repo_catalog.subscribed_paths.len(),
                                    snapshot.repo_catalog.updatable_count
                                ))
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            if ui.add(theme::primary_button("打开脚本仓库")).clicked() {
                                this.active_tab = NavTab::Repo;
                            }
                        });
                        ui.add_space(6.0);
                        theme::card(ui, |ui| {
                            theme::card_title(ui, "一键一条龙");
                            ui.label(
                                RichText::new(format!(
                                    "已启用 {} 个日常编排步骤，支持断点续跑",
                                    this.one_dragon_draft
                                        .steps
                                        .iter()
                                        .filter(|s| s.enabled)
                                        .count()
                                ))
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            if ui.add(theme::primary_button("进入一条龙")).clicked() {
                                this.active_tab = NavTab::OneDragon;
                            }
                        });
                    },
                    |ui, this| {
                        theme::card(ui, |ui| {
                            theme::card_title(ui, "配置组与地图追踪");
                            ui.label(
                                RichText::new(format!(
                                    "配置组 {} 个 · 已订阅/自建路线 {} 条",
                                    snapshot.script_groups.len(),
                                    snapshot.paths.len()
                                ))
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            ui.horizontal_wrapped(|ui| {
                                if ui.add(theme::primary_button("管理配置组")).clicked() {
                                    this.active_tab = NavTab::ScriptGroup;
                                }
                                if ui.add(theme::subtle_button(ui.ctx(), "地图追踪")).clicked()
                                {
                                    this.active_tab = NavTab::Pathing;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        theme::card(ui, |ui| {
                            theme::card_title(ui, "独立任务中心");
                            ui.label(
                                RichText::new(
                                    "自动战斗、秘境、地脉花、首领讨伐、烹饪、砍树与钓鱼",
                                )
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            if ui.add(theme::primary_button("前往执行")).clicked() {
                                this.active_tab = NavTab::Tasks;
                            }
                        });
                    },
                );

                // 4. 大窗口补充区：窗口还有富余高度时才出现（默认 1120×740 刚好不触发，
                //    1440×900 以上才展开），用来吃掉首页下方的大片空白，同时给出
                //    「刚才发生了什么 / 现在跑得怎么样」这两个用户最常问的信息。
                let spare = (ui.clip_rect().bottom() - ui.cursor().top()).max(0.0);
                if spare >= 170.0 {
                    ui.add_space(6.0);
                    theme::responsive_columns_with(
                        ui,
                        680.0,
                        self,
                        |ui, this| {
                            theme::card(ui, |ui| {
                                theme::card_title(ui, "最近动态");
                                ui.add_space(3.0);
                                let mut recent: Vec<&LogEntry> = this
                                    .logs
                                    .iter()
                                    .rev()
                                    .filter(|l| l.level != LogLevel::Debug)
                                    .take(5)
                                    .collect();
                                recent.reverse();
                                if recent.is_empty() {
                                    ui.label(
                                        RichText::new("暂无日志，启动截图器后这里会显示实时动态")
                                            .size(theme::text::BODY)
                                            .color(p.text_muted),
                                    );
                                }
                                for entry in recent {
                                    let color = match entry.level {
                                        LogLevel::Error => p.error_text(),
                                        LogLevel::Warn => p.accent_amber,
                                        _ => p.text_secondary,
                                    };
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(format!(
                                                "{} · {}",
                                                entry.target, entry.message
                                            ))
                                            .size(theme::text::BODY)
                                            .color(color),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(format!(
                                        "[{}] {} {}",
                                        entry.timestamp, entry.target, entry.message
                                    ));
                                }
                            });
                        },
                        |ui, _this| {
                            let m = &snapshot.runtime_metrics;
                            theme::card(ui, |ui| {
                                theme::card_title(ui, "运行概览");
                                ui.add_space(3.0);
                                let fps = snapshot.capture_stats.measured_fps;
                                let qdelay = m.average_queue_delay_us as f32 / 1000.0;
                                let rec_ms = if m.recognition.samples > 0 {
                                    m.recognition.total_ms / m.recognition.samples as f32
                                } else {
                                    0.0
                                };
                                egui::Grid::new("home_metrics")
                                    .num_columns(2)
                                    .spacing([18.0, 2.0])
                                    .show(ui, |ui| {
                                        let rows = [
                                            ("捕获帧率", format!("{fps:.1} FPS"), p.accent_sky),
                                            (
                                                "已捕获帧",
                                                format!("{}", snapshot.capture_stats.captured_frames),
                                                p.accent_blue,
                                            ),
                                            (
                                                "识别耗时",
                                                if rec_ms > 0.0 {
                                                    format!("{rec_ms:.0} ms")
                                                } else {
                                                    "—".to_string()
                                                },
                                                p.accent_green,
                                            ),
                                            (
                                                "队列延迟",
                                                if qdelay > 0.0 {
                                                    format!("{qdelay:.2} ms")
                                                } else {
                                                    "—".to_string()
                                                },
                                                p.accent_amber,
                                            ),
                                        ];
                                        for (label, value, accent) in rows {
                                            let (bar, _) = ui.allocate_exact_size(
                                                Vec2::new(3.0, 16.0),
                                                egui::Sense::hover(),
                                            );
                                            ui.painter().rect_filled(
                                                bar,
                                                CornerRadius::same(2),
                                                accent,
                                            );
                                            ui.horizontal(|ui| {
                                                ui.label(
                                                    RichText::new(label)
                                                        .size(theme::text::BODY)
                                                        .color(p.text_muted),
                                                );
                                                ui.label(
                                                    RichText::new(value)
                                                        .size(theme::text::BODY)
                                                        .strong()
                                                        .color(p.text_primary),
                                                );
                                            });
                                            ui.end_row();
                                        }
                                    });
                            });
                        },
                    );
                }
            });
    }
}
