#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_sg_picker_modal(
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
                                                        .size(theme::text::BODY)
                                                        .color(theme::palette(ui.ctx()).text_muted),
                                                    );
                                                    ui.add(
                                                        egui::Label::new(
                                                            RichText::new(&p.name)
                                                                .color(theme::palette(ui.ctx()).text_primary),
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
                                        let rel = relative_pathing_path(
                                            fp,
                                            &snapshot.config.pathing_dir,
                                        );
                                        let (folder_name, name) =
                                            split_pathing_folder_and_name(&rel);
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
                                            .size(theme::text::BODY)
                                            .color(theme::palette(ui.ctx()).text_muted),
                                        );
                                        if js.has_settings {
                                            theme::badge(
                                                ui,
                                                "可配参",
                                                theme::palette(ui.ctx()).accent_amber,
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
                                .size(theme::text::UI)
                                .color(theme::palette(ui.ctx()).text_secondary),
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

    pub(crate) fn open_standalone_js_settings(&mut self, js: &JsScriptSummary) {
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

    pub(crate) fn open_group_project_settings(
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

    pub(crate) fn render_settings_modal(&mut self, ctx: &egui::Context, client: &ControlClient) {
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
                                    .size(theme::text::UI)
                                    .color(theme::palette(ui.ctx()).text_muted),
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

}
