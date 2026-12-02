#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_script_group_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let avail = ui.available_size();
        let wide = avail.x >= 800.0;
        let outer_scroll = avail.y < 360.0;

        if !wide {
            let mut narrow_body = |ui: &mut egui::Ui| {
                self.render_script_group_detail(ui, client, snapshot, true, outer_scroll);
            };
            if outer_scroll {
                egui::ScrollArea::vertical()
                    .id_salt("sg_outer_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| narrow_body(ui));
            } else {
                narrow_body(ui);
            }
            return;
        }

        let left_w = 215.0;
        let right_w = (avail.x - left_w - 10.0).max(320.0);
        let pane_h = (avail.y - 4.0).max(160.0);

        ui.horizontal_top(|ui| {
            // 左侧：配置组列表
            ui.allocate_ui_with_layout(
                Vec2::new(left_w, pane_h),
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
                                    .desired_width(120.0)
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
                        let list_h = (ui.available_height() - 6.0).max(90.0);
                        egui::ScrollArea::vertical()
                            .id_salt("sg_list_scroll")
                            .max_height(list_h)
                            .show(ui, |ui| {
                                if snapshot.script_groups.is_empty() {
                                    ui.label(
                                        RichText::new("暂无配置组，请在上方新建或点击刷新")
                                            .size(theme::text::BODY)
                                            .color(p.text_muted),
                                    );
                                }
                                for group in &snapshot.script_groups {
                                    let selected = self.selected_script_group == group.name;
                                    let running = snapshot
                                        .script_group_progress
                                        .as_ref()
                                        .is_some_and(|prog| prog.group_name == group.name);
                                    let fill = if selected {
                                        Color32::from_rgba_unmultiplied(59, 130, 246, 48)
                                    } else {
                                        p.bg_card_alt
                                    };
                                    let stroke = if selected {
                                        Stroke::new(1.0, p.accent_sky)
                                    } else {
                                        Stroke::new(1.0, p.border_subtle)
                                    };
                                    let resp = egui::Frame::new()
                                        .fill(fill)
                                        .stroke(stroke)
                                        .corner_radius(CornerRadius::same(6))
                                        .inner_margin(Margin::symmetric(8, 5))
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
                                                        p.accent_green,
                                                    );
                                                }
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(&group.name)
                                                            .strong()
                                                            .color(p.text_primary),
                                                    )
                                                    .truncate(),
                                                );
                                            });
                                            ui.label(
                                                RichText::new(format!(
                                                    "启用 {} / 共 {} 项",
                                                    group.enabled_count, group.project_count
                                                ))
                                                .size(theme::text::CAPTION)
                                                .color(p.text_secondary),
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
                Vec2::new(right_w, pane_h),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    self.render_script_group_detail(ui, client, snapshot, false, outer_scroll);
                },
            );
        });
    }

    fn render_script_group_detail(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        narrow: bool,
        outer_scroll: bool,
    ) {
        let p = theme::palette(ui.ctx());
        let selected_name = self.selected_script_group.clone();
        let group_opt = snapshot
            .script_groups
            .iter()
            .find(|g| g.name == selected_name)
            .cloned();

        if group_opt.is_none() {
            theme::card(ui, |ui| {
                if narrow {
                    ui.horizontal_wrapped(|ui| {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.new_group_name)
                                .desired_width(140.0)
                                .hint_text("输入新配置组名"),
                        );
                        if ui.add(theme::primary_button("新建配置组")).clicked() {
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
                        if ui.button("刷新").clicked() {
                            self.send_cmd(
                                client,
                                "刷新配置组",
                                CoreCommand::RefreshScriptGroups,
                            );
                        }
                    });
                    ui.add_space(4.0);
                }
                ui.label(
                    RichText::new("请先选择或新建一个配置组查看项目并启动。")
                        .size(theme::text::UI)
                        .color(p.text_secondary),
                );
            });
            return;
        }
        let group = group_opt.unwrap();

        let is_running = snapshot.script_group_progress.is_some();

        // 顶部合并操作栏（窄窗口内联配置组下拉 + 新建开关）
        theme::card(ui, |ui| {
            let mut left_header_cmd: Option<(&'static str, CoreCommand)> = None;
            let mut right_header_cmd: Option<(&'static str, CoreCommand)> = None;
            theme::split_row(
                ui,
                210.0,
                |ui| {
                    if narrow {
                        ui.horizontal_wrapped(|ui| {
                            let sel_label = format!(
                                "{} ({}/{})",
                                group.name, group.enabled_count, group.project_count
                            );
                            egui::ComboBox::from_id_salt("sg_group_combo_narrow")
                                .width(155.0)
                                .selected_text(sel_label)
                                .show_ui(ui, |ui| {
                                    for g in &snapshot.script_groups {
                                        let label = format!(
                                            "{} ({}/{})",
                                            g.name, g.enabled_count, g.project_count
                                        );
                                        if ui
                                            .selectable_label(
                                                self.selected_script_group == g.name,
                                                label,
                                            )
                                            .clicked()
                                        {
                                            self.selected_script_group = g.name.clone();
                                            self.sg_rename_open = false;
                                            self.sg_duplicate_open = false;
                                        }
                                    }
                                });
                            if ui.button("刷新").clicked() {
                                left_header_cmd = Some((
                                    "刷新配置组",
                                    CoreCommand::RefreshScriptGroups,
                                ));
                            }
                            let new_btn = if self.sg_create_expanded {
                                "收起"
                            } else {
                                "+ 新建"
                            };
                            if ui.button(new_btn).clicked() {
                                self.sg_create_expanded = !self.sg_create_expanded;
                            }
                        });
                    } else {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&group.name)
                                        .size(theme::text::TITLE)
                                        .strong()
                                        .color(p.text_primary),
                                )
                                .truncate(),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "共 {} 个项目 · {} 个已启用",
                                    group.project_count, group.enabled_count
                                ))
                                .size(theme::text::BODY)
                                .color(p.text_secondary),
                            );
                        });
                    }
                },
                |ui| {
                    if is_running {
                        if ui.add(theme::danger_button("停止配置组")).clicked() {
                            right_header_cmd = Some((
                                "停止配置组",
                                CoreCommand::StopScriptGroup,
                            ));
                        }
                    } else {
                        let from_index = self.script_group_from_index.trim().parse::<i32>().ok();
                        let btn_label = match from_index {
                            Some(idx) => format!("从第 {idx} 项启动"),
                            None => "启动配置组".to_string(),
                        };
                        if ui.add(theme::success_button(&btn_label)).clicked() {
                            right_header_cmd = Some((
                                "启动配置组",
                                CoreCommand::StartScriptGroup {
                                    name: group.name.clone(),
                                    from_index,
                                },
                            ));
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.script_group_from_index)
                                .desired_width(48.0)
                                .hint_text("序号"),
                        )
                        .on_hover_text("可选：输入起始项目序号用于断点续跑，留空从头执行");
                    }
                },
            );
            if let Some((label, cmd)) = left_header_cmd.or(right_header_cmd) {
                self.send_cmd(client, label, cmd);
            }

            if narrow && self.sg_create_expanded {
                ui.add_space(4.0);
                ui.horizontal_wrapped(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut self.new_group_name)
                            .desired_width(150.0)
                            .hint_text("输入新配置组名"),
                    );
                    if ui.add(theme::primary_button("确认新建")).clicked() {
                        let name = self.new_group_name.trim().to_string();
                        if !name.is_empty() {
                            self.selected_script_group = name.clone();
                            self.send_cmd(
                                client,
                                "新建配置组",
                                CoreCommand::CreateScriptGroup { name },
                            );
                            self.new_group_name.clear();
                            self.sg_create_expanded = false;
                        }
                    }
                });
            }

            ui.add_space(4.0);
            theme::hairline_divider(ui);
            ui.add_space(4.0);

            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(!is_running, theme::primary_button("+ 批量添加项目"))
                    .clicked()
                {
                    if self.sg_picker_tab > 3 {
                        self.sg_picker_tab = 0;
                    }
                    self.sg_picker_open = true;
                }
                if ui
                    .add_enabled(!is_running, theme::subtle_button(ui.ctx(), "+ 内置日常"))
                    .clicked()
                {
                    self.sg_picker_tab = 4;
                    self.sg_picker_open = true;
                }
                if ui
                    .add_enabled(!is_running, theme::subtle_button(ui.ctx(), "+ 子配置组"))
                    .clicked()
                {
                    self.sg_picker_tab = 5;
                    self.sg_picker_open = true;
                }
                let mut notify = group.notify_on_complete;
                if ui
                    .add_enabled(
                        !is_running,
                        egui::Checkbox::new(&mut notify, "完成后推送通知"),
                    )
                    .changed()
                {
                    self.send_cmd(
                        client,
                        "更新配置组通知选项",
                        CoreCommand::UpdateScriptGroupOptions {
                            group: group.name.clone(),
                            notify_on_complete: notify,
                        },
                    );
                }
                ui.separator();
                if ui.button("复制").clicked() {
                    self.sg_duplicate_open = !self.sg_duplicate_open;
                    self.sg_rename_open = false;
                    self.sg_duplicate_draft = format!("{}_副本", group.name);
                }
                if ui
                    .add_enabled(!is_running, egui::Button::new("重命名"))
                    .clicked()
                {
                    self.sg_rename_open = !self.sg_rename_open;
                    self.sg_duplicate_open = false;
                    self.sg_rename_draft = group.name.clone();
                }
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
            });

            if self.sg_rename_open && !is_running {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("重命名为:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sg_rename_draft)
                            .desired_width(180.0),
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
                ui.horizontal_wrapped(|ui| {
                    ui.label("复制为新组名:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.sg_duplicate_draft)
                            .desired_width(180.0),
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

        ui.add_space(6.0);

        // 项目列表
        theme::card(ui, |ui| {
            theme::card_title(ui, "包含项目");
            ui.add_space(4.0);
            let list_h = if outer_scroll {
                240.0
            } else {
                (ui.available_height() - 8.0).max(90.0)
            };
            egui::ScrollArea::vertical()
                .id_salt("sg_projects_scroll")
                .max_height(list_h)
                .show(ui, |ui| {
                    if group.projects.is_empty() {
                        ui.label(
                            RichText::new("此配置组还没有项目，可点击上方“+ 批量添加项目”或前往脚本仓库订阅入组。")
                                .size(theme::text::UI)
                                .color(p.text_muted),
                        );
                    }
                    let proj_count = group.projects.len();
                    let mut pending_cmd: Option<(&'static str, CoreCommand)> = None;
                    let mut open_settings_target: Option<(String, ScriptGroupProjectSummary)> =
                        None;
                    let mut jump_to_group: Option<String> = None;
                    for (pos, project) in group.projects.iter().enumerate() {
                        let (type_fg, type_bg) = match project.project_type.as_str() {
                            "Pathing" => (p.accent_sky, p.soft_tint(p.accent_sky)),
                            "Javascript" => (p.accent_amber, p.soft_tint(p.accent_amber)),
                            "KeyMouse" => (p.accent_purple, p.soft_tint(p.accent_purple)),
                            "Builtin" => (p.accent_green, p.soft_tint(p.accent_green)),
                            "ScriptGroup" => (p.accent_blue, p.soft_tint(p.accent_blue)),
                            _ => (p.text_secondary, p.bg_card_alt),
                        };
                        let is_child_group = project.project_type == "ScriptGroup";
                        let expand_key = format!("{}#{}", group.name, project.index);
                        let is_expanded =
                            is_child_group && self.sg_expanded_children.contains(&expand_key);
                        let hover_detail = if project.folder_name.is_empty() {
                            project.name.clone()
                        } else {
                            format!("{} ({})", project.name, project.folder_name)
                        };
                        let right_panel_w = if is_child_group { 320.0 } else { 250.0 };
                        egui::Frame::new()
                            .fill(p.bg_card_alt)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 6))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                let mut left_cmd: Option<(&'static str, CoreCommand)> = None;
                                let mut right_cmd: Option<(&'static str, CoreCommand)> = None;
                                theme::split_row(
                                    ui,
                                    right_panel_w,
                                    |ui| {
                                        let mut enabled = project.enabled;
                                        if ui
                                            .add_enabled(
                                                !is_running,
                                                egui::Checkbox::new(&mut enabled, ""),
                                            )
                                            .on_hover_text("启用 / 禁用此项目")
                                            .changed()
                                        {
                                            left_cmd = Some((
                                                "切换项目启用状态",
                                                CoreCommand::ToggleScriptGroupProject {
                                                    group: group.name.clone(),
                                                    index: project.index,
                                                    enabled,
                                                },
                                            ));
                                        }
                                        ui.label(
                                            RichText::new(format!("#{}", project.index))
                                                .monospace()
                                                .size(theme::text::BODY)
                                                .color(p.text_muted),
                                        );
                                        theme::badge(
                                            ui,
                                            &project.project_type,
                                            type_fg,
                                            type_bg,
                                        );
                                        if project.run_num > 1 {
                                            theme::badge(
                                                ui,
                                                &format!("×{}", project.run_num),
                                                p.accent_green,
                                                p.soft_tint(p.accent_green),
                                            );
                                        }
                                        if project.js_script_settings.is_some() {
                                            theme::badge(
                                                ui,
                                                "已配参",
                                                p.accent_amber,
                                                p.soft_tint(p.accent_amber),
                                            );
                                        }
                                        // JS 项目的 `name` 是入口文件（main.js），对用户没有意义，
                                        // 显示它所在的脚本目录名；路径类项目才用文件名。
                                        let display_name = if project
                                            .project_type
                                            .eq_ignore_ascii_case("Javascript")
                                            && !project.folder_name.is_empty()
                                        {
                                            project.folder_name.as_str()
                                        } else {
                                            project.name.as_str()
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(display_name).color(if project.enabled {
                                                    p.text_primary
                                                } else {
                                                    p.text_muted
                                                }),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&hover_detail);
                                    },
                                    |ui| {
                                        if ui
                                            .add_enabled(!is_running, theme::subtle_button(ui.ctx(), "移除"))
                                            .clicked()
                                        {
                                            right_cmd = Some((
                                                "移除项目",
                                                CoreCommand::RemoveScriptGroupProject {
                                                    group: group.name.clone(),
                                                    index: project.index,
                                                },
                                            ));
                                        }
                                        if ui
                                            .add_enabled(
                                                !is_running && project.enabled,
                                                theme::subtle_button(ui.ctx(), "运行"),
                                            )
                                            .on_hover_text("从此项开始运行配置组")
                                            .clicked()
                                        {
                                            right_cmd = Some((
                                                "从此项运行",
                                                CoreCommand::StartScriptGroup {
                                                    name: group.name.clone(),
                                                    from_index: Some(project.index),
                                                },
                                            ));
                                        }
                                        if is_child_group {
                                            let exp_lbl = if is_expanded { "收起" } else { "展开" };
                                            if ui
                                                .add(theme::subtle_button(ui.ctx(), exp_lbl))
                                                .on_hover_text("展开/收起子配置组内的项目")
                                                .clicked()
                                            {
                                                if is_expanded {
                                                    self.sg_expanded_children.remove(&expand_key);
                                                } else {
                                                    self.sg_expanded_children.insert(expand_key.clone());
                                                }
                                            }
                                            if ui
                                                .add(theme::subtle_button(ui.ctx(), "编辑子组"))
                                                .on_hover_text("跳转到该子配置组进行编排")
                                                .clicked()
                                            {
                                                jump_to_group = Some(project.name.clone());
                                            }
                                        }
                                        if ui
                                            .add_enabled(!is_running, theme::subtle_button(ui.ctx(), "参数"))
                                            .clicked()
                                        {
                                            open_settings_target =
                                                Some((group.name.clone(), project.clone()));
                                        }
                                        let down = ui
                                            .add_enabled(
                                                !is_running,
                                                theme::subtle_button(ui.ctx(), "下移"),
                                            )
                                            .on_hover_text(if is_running {
                                                "配置组运行中，停止后可调整顺序"
                                            } else {
                                                "下移一位"
                                            });
                                        if pos + 1 < proj_count && down.clicked() {
                                            let target_index = group.projects[pos + 1].index;
                                            right_cmd = Some((
                                                "下移项目",
                                                CoreCommand::MoveScriptGroupProject {
                                                    group: group.name.clone(),
                                                    index: project.index,
                                                    target_index,
                                                },
                                            ));
                                        }
                                        let up = ui
                                            .add_enabled(
                                                !is_running,
                                                theme::subtle_button(ui.ctx(), "上移"),
                                            )
                                            .on_hover_text(if is_running {
                                                "配置组运行中，停止后可调整顺序"
                                            } else {
                                                "上移一位"
                                            });
                                        if pos > 0 && up.clicked() {
                                            let target_index = group.projects[pos - 1].index;
                                            right_cmd = Some((
                                                "上移项目",
                                                CoreCommand::MoveScriptGroupProject {
                                                    group: group.name.clone(),
                                                    index: project.index,
                                                    target_index,
                                                },
                                            ));
                                        }
                                    },
                                );
                                if let Some(cmd) = left_cmd.or(right_cmd) {
                                    pending_cmd = Some(cmd);
                                }
                                if is_expanded {
                                    ui.add_space(4.0);
                                    ui.indent(format!("child_indent_{expand_key}"), |ui| {
                                        if let Some(child_group) = snapshot
                                            .script_groups
                                            .iter()
                                            .find(|g| g.name == project.name)
                                        {
                                            if child_group.projects.is_empty() {
                                                ui.label(
                                                    RichText::new("（子配置组暂无项目）")
                                                        .size(theme::text::CAPTION)
                                                        .color(p.text_muted),
                                                );
                                            } else {
                                                for cp in &child_group.projects {
                                                    let cp_name = if cp
                                                        .project_type
                                                        .eq_ignore_ascii_case("Javascript")
                                                        && !cp.folder_name.is_empty()
                                                    {
                                                        cp.folder_name.as_str()
                                                    } else {
                                                        cp.name.as_str()
                                                    };
                                                    ui.horizontal(|ui| {
                                                        ui.label(
                                                            RichText::new(if cp.enabled {
                                                                "●"
                                                            } else {
                                                                "○"
                                                            })
                                                            .size(theme::text::CAPTION)
                                                            .color(if cp.enabled {
                                                                p.accent_green
                                                            } else {
                                                                p.text_muted
                                                            }),
                                                        );
                                                        theme::badge(
                                                            ui,
                                                            &cp.project_type,
                                                            p.text_secondary,
                                                            p.bg_card,
                                                        );
                                                        ui.label(
                                                            RichText::new(cp_name)
                                                                .size(theme::text::BODY)
                                                                .color(if cp.enabled {
                                                                    p.text_primary
                                                                } else {
                                                                    p.text_muted
                                                                }),
                                                        );
                                                        if cp.js_script_settings.is_some() {
                                                            theme::badge(
                                                                ui,
                                                                "已配参",
                                                                p.accent_amber,
                                                                p.soft_tint(p.accent_amber),
                                                            );
                                                        }
                                                        if (cp
                                                            .project_type
                                                            .eq_ignore_ascii_case("Javascript")
                                                            || cp
                                                                .project_type
                                                                .eq_ignore_ascii_case("Builtin"))
                                                            && ui
                                                                .add_enabled(
                                                                    !is_running,
                                                                    theme::subtle_button(
                                                                        ui.ctx(),
                                                                        "独立参数",
                                                                    ),
                                                                )
                                                                .clicked()
                                                        {
                                                            open_settings_target = Some((
                                                                child_group.name.clone(),
                                                                cp.clone(),
                                                            ));
                                                        }
                                                    });
                                                }
                                            }
                                        } else {
                                            ui.label(
                                                RichText::new(format!(
                                                    "找不到子配置组「{}」",
                                                    project.name
                                                ))
                                                .size(theme::text::CAPTION)
                                                .color(p.error_text()),
                                            );
                                        }
                                    });
                                }
                            });
                        ui.add_space(4.0);
                    }
                    if let Some((grp_name, proj)) = open_settings_target {
                        self.open_group_project_settings(&grp_name, &proj, snapshot);
                    }
                    if let Some(target) = jump_to_group {
                        self.selected_script_group = target;
                    }
                    if let Some((label, cmd)) = pending_cmd {
                        self.send_cmd(client, label, cmd);
                    }
                });
        });
    }
}
