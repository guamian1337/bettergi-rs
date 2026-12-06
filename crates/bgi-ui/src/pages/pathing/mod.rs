mod browser;
mod preview;

pub(crate) use preview::{PathPreviewCache, PreviewWaypoint};

#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_pathing_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let task_active = snapshot.task_state.is_task_active();
        let active_summary = snapshot
            .active_path_file
            .as_deref()
            .and_then(|f| snapshot.paths.iter().find(|p| p.file_path == f));
        let p = theme::palette(ui.ctx());
        let outer_scroll = ui.available_height() < 360.0;

        let mut body = |ui: &mut egui::Ui| {
            // 1. 顶部超紧凑控制卡（当前路线 + 折叠策略/目录 + 启动）
            theme::card(ui, |ui| {
                theme::split_row(
                    ui,
                    210.0,
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            if let Some(path_item) = active_summary {
                                let rel = relative_pathing_path(
                                    &path_item.file_path,
                                    &snapshot.config.pathing_dir,
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!("当前路线：{}", path_item.name))
                                            .size(theme::text::TITLE)
                                            .strong()
                                            .color(p.text_primary),
                                    )
                                    .truncate(),
                                );
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(format!(
                                            "点位 {} · 可执行 {} · {}",
                                            path_item.waypoint_count,
                                            path_item.supported_count,
                                            rel
                                        ))
                                        .size(theme::text::BODY)
                                        .color(p.text_secondary),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&path_item.file_path);
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("尚未选择路线 · 请在下方选择或去仓库订阅")
                                            .size(theme::text::UI)
                                            .strong()
                                            .color(p.text_secondary),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    },
                    |ui| {
                        let preview_label = if self.pathing_preview_expanded {
                            "收起预览"
                        } else {
                            "路线预览"
                        };
                        if ui
                            .add_enabled(
                                active_summary.is_some(),
                                theme::subtle_button(ui.ctx(), preview_label),
                            )
                            .clicked()
                        {
                            self.pathing_preview_expanded = !self.pathing_preview_expanded;
                        }
                        let opt_label = if self.pathing_options_expanded {
                            "收起"
                        } else {
                            "策略/目录"
                        };
                        if ui.add(theme::subtle_button(ui.ctx(), opt_label)).clicked() {
                            self.pathing_options_expanded = !self.pathing_options_expanded;
                        }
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
                            self.send_cmd(
                                client,
                                "启动基础寻路",
                                CoreCommand::StartBasicPathing,
                            );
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
                    ui.add_space(4.0);
                    let total = (*total_points).max(1);
                    let frac = (*current_index as f32 / total as f32).clamp(0.0, 1.0);
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .text(format!(
                                "正在执行「{task_name}」: 点位 {current_index}/{total_points}"
                            ))
                            .animate(true),
                    );
                }

                if self.pathing_preview_expanded
                    && let Some(active) = active_summary
                {
                    ui.add_space(4.0);
                    theme::hairline_divider(ui);
                    ui.add_space(4.0);
                    let current_wp = match &snapshot.task_state {
                        TaskState::Pathing { current_index, .. } => Some(*current_index),
                        _ => None,
                    };
                    self.render_path_preview_panel(ui, &active.file_path, current_wp);
                }

                if self.pathing_options_expanded {
                    ui.add_space(4.0);
                    theme::hairline_divider(ui);
                    ui.add_space(4.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("连续轮数").size(theme::text::BODY).color(p.text_secondary));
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
                        if runs_resp.drag_stopped()
                            || (runs_resp.changed() && !runs_resp.dragged())
                        {
                            self.send_cmd(
                                client,
                                "设置连续轮数",
                                CoreCommand::SetPathingRuns(self.pathing_runs_draft),
                            );
                        }

                        ui.label(RichText::new("轮间延迟").size(theme::text::BODY).color(p.text_secondary));
                        let delay_resp = ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut self.pathing_loop_delay_ms_draft)
                                .range(0..=u64::MAX)
                                .speed(25.0)
                                .suffix(" ms"),
                        );
                        if delay_resp.drag_stopped()
                            || (delay_resp.changed() && !delay_resp.dragged())
                        {
                            self.send_cmd(
                                client,
                                "设置轮间延迟",
                                CoreCommand::SetPathingLoopDelayMs(
                                    self.pathing_loop_delay_ms_draft,
                                ),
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

                        ui.separator();

                        if ui.add(theme::primary_button("去仓库订阅")).clicked() {
                            self.repo_category_filter = RepoCategoryFilter::Pathing;
                            self.active_tab = NavTab::Repo;
                        }
                        if ui.button("导入 .json").clicked() {
                            self.send_cmd(
                                client,
                                "导入地图路线",
                                CoreCommand::BrowseImportPathingFiles,
                            );
                        }
                        let dir_hint = if snapshot.config.pathing_dir.is_empty() {
                            "当前未设置自定义路线目录（默认使用 User/AutoPathing）"
                        } else {
                            snapshot.config.pathing_dir.as_str()
                        };
                        if ui.button("选目录").on_hover_text(dir_hint).clicked() {
                            self.send_cmd(
                                client,
                                "选择路径目录",
                                CoreCommand::BrowsePathingDir,
                            );
                        }
                        if ui.button("打开目录").on_hover_text(dir_hint).clicked() {
                            self.send_cmd(
                                client,
                                "打开路径目录",
                                CoreCommand::OpenPathingDir,
                            );
                        }
                        if ui.button("刷新").clicked() {
                            self.send_cmd(client, "刷新路径", CoreCommand::RefreshPaths);
                        }
                    });
                }
            });

            ui.add_space(6.0);

            if snapshot.paths.is_empty() {
                egui::ScrollArea::vertical()
                    .id_salt("pathing_empty_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        theme::card(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(14.0);
                                ui.label(
                                    RichText::new("当前本地还没有地图追踪路线")
                                        .size(theme::text::TITLE)
                                        .strong()
                                        .color(p.text_primary),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("可以从脚本仓库订阅路线，或直接导入 / 拖入本地 .json 路线文件。")
                                        .size(theme::text::BODY)
                                        .color(p.text_secondary),
                                );
                                ui.add_space(10.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add(theme::primary_button("前往脚本仓库订阅路线"))
                                        .clicked()
                                    {
                                        self.repo_category_filter = RepoCategoryFilter::Pathing;
                                        self.active_tab = NavTab::Repo;
                                    }
                                    if ui.button("导入本地 .json 路线").clicked() {
                                        self.send_cmd(
                                            client,
                                            "导入地图路线",
                                            CoreCommand::BrowseImportPathingFiles,
                                        );
                                    }
                                });
                                ui.add_space(14.0);
                            });
                        });
                    });
                return;
            }


            self.render_pathing_browser(ui, client, snapshot, outer_scroll);
        };

        if outer_scroll {
            egui::ScrollArea::vertical()
                .id_salt("pathing_outer_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| body(ui));
        } else {
            body(ui);
        }
    }

}
