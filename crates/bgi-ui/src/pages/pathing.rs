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

            // 左目录树 + 右路线多选列表（响应式：窄窗口将目录选择内联至列表工具条）
            self.path_cache.ensure_main_filtered(
                &self.path_filter,
                &self.path_folder_filter,
                self.path_folder_direct_only,
            );
            let total_filtered = self.path_cache.main_filtered.len();
            let avail = ui.available_size();
            let wide = avail.x >= 800.0;
            let list_avail_h = if outer_scroll {
                260.0
            } else {
                (avail.y - 4.0).max(120.0)
            };
            let mut pending_cmd: Option<(&'static str, CoreCommand)> = None;

            let render_list_card = |ui: &mut egui::Ui,
                                    avail_h: f32,
                                    path_filter: &mut String,
                                    path_folder_filter: &mut String,
                                    path_folder_direct_only: &mut bool,
                                    selected_path_files: &mut BTreeSet<String>,
                                    path_target_group: &mut String,
                                    path_cache: &PathingUiCache,
                                    pending_cmd: &mut Option<(&'static str, CoreCommand)>| {
                theme::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if !wide {
                            let folder_label = match path_folder_filter.as_str() {
                                "" => format!("全部 ({})", snapshot.paths.len()),
                                "__ROOT__" => {
                                    format!("根目录 ({})", path_cache.root_direct_count)
                                }
                                other => other.replace('/', " / "),
                            };
                            egui::ComboBox::from_id_salt("path_folder_combo_narrow")
                                .width(150.0)
                                .selected_text(folder_label)
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(
                                        path_folder_filter,
                                        String::new(),
                                        format!("全部路线 ({})", snapshot.paths.len()),
                                    );
                                    if path_cache.root_direct_count > 0 {
                                        ui.selectable_value(
                                            path_folder_filter,
                                            "__ROOT__".to_string(),
                                            format!("根目录 ({})", path_cache.root_direct_count),
                                        );
                                    }
                                    for opt in &path_cache.picker_folder_options {
                                        ui.selectable_value(
                                            path_folder_filter,
                                            opt.full_path.clone(),
                                            &opt.label,
                                        );
                                    }
                                });
                            ui.checkbox(path_folder_direct_only, "仅本级");
                        }

                        ui.add(
                            egui::TextEdit::singleline(path_filter)
                                .desired_width(155.0)
                                .hint_text("搜索路线或目录..."),
                        );
                        if !path_filter.is_empty() && ui.small_button("清空").clicked() {
                            path_filter.clear();
                        }
                        if ui.button("全选").clicked() {
                            for &idx in &path_cache.main_filtered {
                                if let Some(item) = snapshot.paths.get(idx) {
                                    selected_path_files.insert(item.file_path.clone());
                                }
                            }
                        }
                        if ui.button("清空选择").clicked() {
                            selected_path_files.clear();
                        }
                        egui::ComboBox::from_id_salt("path_target_group_combo")
                            .width(110.0)
                            .selected_text(if path_target_group.is_empty() {
                                "目标配置组".to_string()
                            } else {
                                path_target_group.clone()
                            })
                            .show_ui(ui, |ui| {
                                for g in &snapshot.script_groups {
                                    ui.selectable_value(path_target_group, g.name.clone(), &g.name);
                                }
                            });
                        let sel_count = selected_path_files.len();
                        if ui
                            .add_enabled(
                                sel_count > 0 && !path_target_group.is_empty(),
                                theme::primary_button(&format!("+ 入组 ({sel_count})")),
                            )
                            .clicked()
                        {
                            let items: Vec<BatchScriptGroupProject> = selected_path_files
                                .iter()
                                .map(|fp| {
                                    let rel =
                                        relative_pathing_path(fp, &snapshot.config.pathing_dir);
                                    let (folder_name, name) = split_pathing_folder_and_name(&rel);
                                    BatchScriptGroupProject {
                                        project_type: "Pathing".to_string(),
                                        folder_name,
                                        name,
                                        js_script_settings: None,
                                    }
                                })
                                .collect();
                            *pending_cmd = Some((
                                "批量加入配置组",
                                CoreCommand::BatchAddScriptGroupProjects {
                                    group: path_target_group.clone(),
                                    items,
                                },
                            ));
                            selected_path_files.clear();
                        }
                        ui.label(
                            RichText::new(format!("{total_filtered}/{}", snapshot.paths.len()))
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                        );
                    });

                    ui.add_space(4.0);
                    let list_max_h = if outer_scroll {
                        220.0
                    } else {
                        (avail_h - 62.0).max(90.0)
                    };
                    egui::ScrollArea::vertical()
                        .id_salt("path_list_scroll")
                        .max_height(list_max_h)
                        .auto_shrink([false, false])
                        .show_rows(ui, PATH_ROW_HEIGHT, total_filtered, |ui, row_range| {
                            ui.set_width(ui.available_width());
                            if total_filtered == 0 {
                                ui.label(
                                    RichText::new("当前筛选下没有路线，可调整搜索词或拖拽 .json 到窗口导入。")
                                        .size(theme::text::BODY)
                                        .color(p.text_muted),
                                );
                                return;
                            }
                            let active_path_file = snapshot.active_path_file.as_deref();
                            let row_w = ui.available_width();
                            for filtered_pos in row_range {
                                let Some(&idx) = path_cache.main_filtered.get(filtered_pos) else {
                                    continue;
                                };
                                let Some(path) = snapshot.paths.get(idx) else {
                                    continue;
                                };
                                let Some(entry) = path_cache.entries.get(idx) else {
                                    continue;
                                };
                                Self::render_path_row_fixed(
                                    ui,
                                    row_w,
                                    path,
                                    entry,
                                    active_path_file,
                                    selected_path_files,
                                    path_target_group,
                                    pending_cmd,
                                );
                            }
                        });
                });
            };

            if wide {
                let tree_w = 210.0;
                let list_w = (avail.x - tree_w - 10.0).max(320.0);
                ui.horizontal_top(|ui| {
                    ui.allocate_ui_with_layout(
                        Vec2::new(tree_w, list_avail_h),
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
                                                    .small_button("收起")
                                                    .on_hover_text("折叠所有子目录节点")
                                                    .clicked()
                                            {
                                                self.expanded_path_folders.clear();
                                            }
                                        },
                                    );
                                });
                                ui.checkbox(&mut self.path_folder_direct_only, "仅显示本级路线");
                                ui.add_space(4.0);
                                egui::ScrollArea::vertical()
                                    .id_salt("path_folder_tree_scroll")
                                    .max_height((list_avail_h - 72.0).max(90.0))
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
                        Vec2::new(list_w, list_avail_h),
                        egui::Layout::top_down(egui::Align::Min),
                        |ui| {
                            render_list_card(
                                ui,
                                list_avail_h,
                                &mut self.path_filter,
                                &mut self.path_folder_filter,
                                &mut self.path_folder_direct_only,
                                &mut self.selected_path_files,
                                &mut self.path_target_group,
                                &self.path_cache,
                                &mut pending_cmd,
                            );
                        },
                    );
                });
            } else {
                render_list_card(
                    ui,
                    list_avail_h,
                    &mut self.path_filter,
                    &mut self.path_folder_filter,
                    &mut self.path_folder_direct_only,
                    &mut self.selected_path_files,
                    &mut self.path_target_group,
                    &self.path_cache,
                    &mut pending_cmd,
                );
            }

            if let Some((label, cmd)) = pending_cmd {
                self.send_cmd(client, label, cmd);
            }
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

    pub(crate) fn render_path_folder_nodes(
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
                    let (chev_rect, chev_resp) =
                        ui.allocate_exact_size(Vec2::splat(18.0), egui::Sense::click());
                    if ui.is_rect_visible(chev_rect) {
                        let c = chev_rect.center();
                        let s = Stroke::new(1.5, theme::palette(ui.ctx()).text_secondary);
                        if is_expanded {
                            ui.painter().line_segment(
                                [egui::pos2(c.x - 4.0, c.y - 2.0), egui::pos2(c.x, c.y + 3.0)],
                                s,
                            );
                            ui.painter().line_segment(
                                [egui::pos2(c.x, c.y + 3.0), egui::pos2(c.x + 4.0, c.y - 2.0)],
                                s,
                            );
                        } else {
                            ui.painter().line_segment(
                                [egui::pos2(c.x - 2.0, c.y - 4.0), egui::pos2(c.x + 3.0, c.y)],
                                s,
                            );
                            ui.painter().line_segment(
                                [egui::pos2(c.x + 3.0, c.y), egui::pos2(c.x - 2.0, c.y + 4.0)],
                                s,
                            );
                        }
                    }
                    if chev_resp.clicked() {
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
    pub(crate) fn render_path_row_fixed(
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
            theme::palette(ui.ctx()).bg_card_alt
        };
        let stroke = if selected {
            Stroke::new(1.0, theme::palette(ui.ctx()).accent_sky)
        } else {
            Stroke::new(1.0, theme::palette(ui.ctx()).border_subtle)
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
                                    // 「选中」和左边的勾选框不是一回事：勾选是批量加入配置组，
                                    // 这里是把这条路线设为当前执行路线。文案要区分开，已选中时不再给按钮。
                                    if selected {
                                        ui.add_enabled(
                                            false,
                                            theme::subtle_button(ui.ctx(), "当前路线"),
                                        );
                                    } else if ui
                                        .add(theme::subtle_button(ui.ctx(), "设为当前"))
                                        .on_hover_text("设为当前执行的路线")
                                        .clicked()
                                    {
                                        *pending_cmd = Some((
                                            "设为当前路线",
                                            CoreCommand::SelectPath {
                                                file_path: path.file_path.clone(),
                                            },
                                        ));
                                    }

                                    let p = theme::palette(ui.ctx());
                                    let text_w = ui.available_width().max(120.0);
                                    let title_resp = ui
                                        .allocate_ui_with_layout(
                                            Vec2::new(text_w, 38.0),
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.horizontal(|ui| {
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&path.name)
                                                                .strong()
                                                                .color(p.text_primary),
                                                        )
                                                        .truncate(),
                                                    );
                                                    theme::badge(
                                                        ui,
                                                        &format!("{} 点位", path.waypoint_count),
                                                        p.accent_sky,
                                                        p.soft_tint(p.accent_sky),
                                                    );
                                                    if !path.skipped_actions.is_empty() {
                                                        theme::badge(
                                                            ui,
                                                            &format!(
                                                                "跳过 {}",
                                                                path.skipped_actions.len()
                                                            ),
                                                            p.accent_amber,
                                                            p.soft_tint(p.accent_amber),
                                                        );
                                                    }
                                                });
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&subtitle)
                                                            .size(theme::text::BODY)
                                                            .color(p.text_muted),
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

    pub(crate) fn render_path_preview_panel(
        &mut self,
        ui: &mut egui::Ui,
        file_path: &str,
        current_wp: Option<usize>,
    ) {
        let needs_load = self
            .pathing_preview_cache
            .as_ref()
            .is_none_or(|c| c.file_path != file_path);
        if needs_load {
            self.pathing_preview_cache = Some(PathPreviewCache::load(file_path));
        }
        let Some(cache) = self.pathing_preview_cache.as_ref() else {
            return;
        };
        let p = theme::palette(ui.ctx());

        ui.horizontal_wrapped(|ui| {
            theme::badge(
                ui,
                &format!("地图：{}", cache.map_name),
                p.accent_blue,
                p.soft_tint(p.accent_blue),
            );
            ui.label(
                RichText::new(format!(
                    "点位 {} · 传送 {} · 动作 {}",
                    cache.points.len(),
                    cache.teleport_count,
                    cache.action_count
                ))
                .size(theme::text::BODY)
                .color(p.text_secondary),
            );
            if let Some(err) = &cache.error {
                ui.label(
                    RichText::new(err)
                        .size(theme::text::BODY)
                        .color(p.accent_red),
                );
            }
        });

        if cache.points.is_empty() {
            return;
        }

        ui.add_space(4.0);
        let canvas_h = 180.0;
        let canvas_w = ui.available_width().max(260.0);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::hover());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, egui::CornerRadius::same(6), p.bg_card_alt);
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(6),
            Stroke::new(1.0, p.border_subtle),
            egui::StrokeKind::Inside,
        );

        let pad = 16.0;
        let inner = rect.shrink(pad);
        // Genshin world coords: +x = West, +y = North, so screen_x increases as game_x decreases,
        // screen_y increases as game_y decreases.
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for pt in &cache.points {
            min_x = min_x.min(pt.x);
            max_x = max_x.max(pt.x);
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let scale = (inner.width() as f64 / span_x).min(inner.height() as f64 / span_y);
        let cx = inner.center().x as f64;
        let cy = inner.center().y as f64;
        let mid_x = (min_x + max_x) * 0.5;
        let mid_y = (min_y + max_y) * 0.5;

        let to_screen = |gx: f64, gy: f64| -> egui::Pos2 {
            let sx = cx - (gx - mid_x) * scale;
            let sy = cy - (gy - mid_y) * scale;
            egui::pos2(sx as f32, sy as f32)
        };

        // Draw connecting segments
        for pair in cache.points.windows(2) {
            let a = to_screen(pair[0].x, pair[0].y);
            let b = to_screen(pair[1].x, pair[1].y);
            let (color, width) = if pair[1].wp_type == "teleport" {
                (p.text_muted.gamma_multiply(0.45), 1.0)
            } else if pair[1].move_mode == "fly" {
                (p.accent_amber, 1.5)
            } else {
                (p.accent_blue, 1.8)
            };
            painter.line_segment([a, b], Stroke::new(width, color));
        }

        // Draw waypoint nodes and detect hover
        let hover_pos = response.hover_pos();
        let mut hovered: Option<(usize, &PreviewWaypoint)> = None;
        let mut best_dist = 12.0f32;
        for (idx, pt) in cache.points.iter().enumerate() {
            let pos = to_screen(pt.x, pt.y);
            let is_cur = current_wp == Some(idx);
            let (radius, color) = if pt.wp_type == "teleport" {
                (4.5, p.accent_blue)
            } else if pt.action.is_some() {
                (4.0, p.accent_green)
            } else if pt.wp_type == "orientation" {
                (3.5, p.accent_amber)
            } else {
                (2.6, p.text_secondary)
            };
            painter.circle_filled(pos, radius, color);
            if is_cur {
                painter.circle_stroke(pos, 7.5, Stroke::new(2.0, p.accent_red));
            }
            if let Some(hp) = hover_pos {
                let d = hp.distance(pos);
                if d < best_dist {
                    best_dist = d;
                    hovered = Some((idx, pt));
                }
            }
        }

        if let Some((idx, pt)) = hovered {
            let act = pt
                .action
                .as_deref()
                .map(|a| format!(" · 动作: {a}"))
                .unwrap_or_default();
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                ui.layer_id(),
                ui.make_persistent_id("path_preview_tip"),
                egui::PopupAnchor::Pointer,
            )
            .show(|ui| {
                ui.label(format!(
                    "#{} [{} / {}] ({:.1}, {:.1}){}",
                    idx + 1,
                    pt.wp_type,
                    pt.move_mode,
                    pt.x,
                    pt.y,
                    act
                ));
            });
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PreviewWaypoint {
    pub x: f64,
    pub y: f64,
    pub wp_type: String,
    pub move_mode: String,
    pub action: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct PathPreviewCache {
    pub file_path: String,
    pub map_name: String,
    pub points: Vec<PreviewWaypoint>,
    pub teleport_count: usize,
    pub action_count: usize,
    pub error: Option<String>,
}

impl PathPreviewCache {
    fn load(file_path: &str) -> Self {
        let raw = match std::fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(err) => {
                return Self {
                    file_path: file_path.to_string(),
                    map_name: "Teyvat".to_string(),
                    points: Vec::new(),
                    teleport_count: 0,
                    action_count: 0,
                    error: Some(format!("读取路线失败: {err}")),
                };
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(err) => {
                return Self {
                    file_path: file_path.to_string(),
                    map_name: "Teyvat".to_string(),
                    points: Vec::new(),
                    teleport_count: 0,
                    action_count: 0,
                    error: Some(format!("解析路线 JSON 失败: {err}")),
                };
            }
        };
        let map_name = parsed
            .get("info")
            .and_then(|i| i.get("map_name"))
            .and_then(|m| m.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Teyvat")
            .to_string();
        let mut points = Vec::new();
        let mut teleport_count = 0usize;
        let mut action_count = 0usize;
        if let Some(arr) = parsed.get("positions").and_then(|v| v.as_array()) {
            for item in arr {
                let x = item.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = item.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let wp_type = item
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("path")
                    .to_string();
                let move_mode = item
                    .get("move_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("walk")
                    .to_string();
                let action = item
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if wp_type == "teleport" {
                    teleport_count += 1;
                }
                if action.is_some() {
                    action_count += 1;
                }
                points.push(PreviewWaypoint {
                    x,
                    y,
                    wp_type,
                    move_mode,
                    action,
                });
            }
        }
        Self {
            file_path: file_path.to_string(),
            map_name,
            points,
            teleport_count,
            action_count,
            error: None,
        }
    }
}
