#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_scripts_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let busy = snapshot.task_state.is_task_active()
            || snapshot.script_group_progress.is_some()
            || snapshot.active_script_name.is_some();

        // 紧凑单行顶栏：分页切换 + 搜索 + 去仓库订阅 + 导入/打开/刷新 + 入组目标
        ui.horizontal_wrapped(|ui| {
            theme::segmented_tabs(
                ui,
                &mut self.scripts_sub_tab,
                &[
                    (ScriptsSubTab::JsScripts, "JS 脚本"),
                    (ScriptsSubTab::KeyMouse, "键鼠宏"),
                ],
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.script_filter)
                    .desired_width(150.0)
                    .hint_text("搜索脚本或宏..."),
            );
            if ui
                .add(theme::primary_button("去仓库订阅"))
                .clicked()
            {
                self.repo_category_filter = RepoCategoryFilter::Js;
                self.repo_folder_filter.clear();
                self.active_tab = NavTab::Repo;
            }
            if ui.add(theme::subtle_button(ui.ctx(), "导入目录")).clicked() {
                self.send_cmd(
                    client,
                    "导入 JS 脚本目录",
                    CoreCommand::BrowseImportJsScriptDir,
                );
            }
            if ui.add(theme::subtle_button(ui.ctx(), "打开目录")).clicked() {
                self.send_cmd(client, "打开 JS 目录", CoreCommand::OpenJsScriptDir);
            }
            if ui.add(theme::subtle_button(ui.ctx(), "刷新")).clicked() {
                self.send_cmd(client, "刷新脚本库", CoreCommand::RefreshJsScripts);
            }
            egui::ComboBox::from_id_salt("scripts_target_group")
                .width(120.0)
                .selected_text(if self.path_target_group.is_empty() {
                    "入组: 无".to_string()
                } else {
                    format!("入组: {}", self.path_target_group)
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

        ui.add_space(6.0);
        let filter_lower = self.script_filter.trim().to_ascii_lowercase();

        egui::ScrollArea::vertical()
            .id_salt("scripts_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if !snapshot.invalid_js_scripts.is_empty() {
                    theme::accent_card(ui, p.accent_amber, |ui| {
                        ui.label(
                            RichText::new(format!(
                                "发现 {} 个无法加载的 JS 脚本目录：",
                                snapshot.invalid_js_scripts.len()
                            ))
                            .strong()
                            .color(p.accent_amber),
                        );
                        for bad in &snapshot.invalid_js_scripts {
                            ui.label(
                                RichText::new(format!("• {} — {}", bad.folder_name, bad.error))
                                    .size(12.0)
                                    .color(p.text_secondary),
                            );
                        }
                    });
                    ui.add_space(6.0);
                }

                match self.scripts_sub_tab {
                ScriptsSubTab::JsScripts => {
                    let filtered: Vec<&JsScriptSummary> = snapshot
                        .js_scripts
                        .iter()
                        .filter(|js| {
                            filter_lower.is_empty()
                                || js.name.to_ascii_lowercase().contains(&filter_lower)
                                || js.folder_name.to_ascii_lowercase().contains(&filter_lower)
                                || js.description.to_ascii_lowercase().contains(&filter_lower)
                        })
                        .collect();

                    if filtered.is_empty() {
                        theme::empty_state(
                            ui,
                            "暂无匹配的 JS 脚本",
                            "可点击上方「去仓库订阅」直接从脚本仓库订阅，或拖入包含 manifest.json 的文件夹。",
                        );
                        return;
                    }

                    for js in filtered {
                        let right_w = if js.has_settings && !self.path_target_group.is_empty() {
                            195.0
                        } else if js.has_settings || !self.path_target_group.is_empty() {
                            135.0
                        } else {
                            70.0
                        };
                        theme::card_alt(ui, |ui| {
                            theme::split_row(
                                ui,
                                right_w,
                                |ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&js.name)
                                                        .strong()
                                                        .size(13.5)
                                                        .color(p.text_primary),
                                                )
                                                .truncate(),
                                            );
                                            if !js.version.is_empty() {
                                                theme::badge(
                                                    ui,
                                                    &format!("v{}", js.version),
                                                    p.accent_sky,
                                                    p.soft_tint(p.accent_sky),
                                                );
                                            }
                                            if js.has_settings {
                                                theme::badge(
                                                    ui,
                                                    &format!("{} 参数", js.controls.len()),
                                                    p.accent_amber,
                                                    p.soft_tint(p.accent_amber),
                                                );
                                            }
                                        });
                                        let desc = if js.description.trim().is_empty() {
                                            format!("目录: {}", js.folder_name)
                                        } else {
                                            format!("{} · {}", js.description, js.folder_name)
                                        };
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(desc)
                                                    .size(11.5)
                                                    .color(p.text_secondary),
                                            )
                                            .truncate(),
                                        );
                                    });
                                },
                                |ui| {
                                    if ui
                                        .add_enabled(!busy, theme::success_button("运行"))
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
                                        && ui
                                            .add(theme::subtle_button(ui.ctx(), "+ 配置组"))
                                            .clicked()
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
                                    if js.has_settings
                                        && ui
                                            .add(theme::subtle_button(ui.ctx(), "参数"))
                                            .clicked()
                                    {
                                        self.open_standalone_js_settings(js);
                                    }
                                },
                            );
                        });
                        ui.add_space(4.0);
                    }
                }
                ScriptsSubTab::KeyMouse => {
                    let filtered: Vec<&String> = snapshot
                        .key_mouse_scripts
                        .iter()
                        .filter(|km| {
                            filter_lower.is_empty()
                                || km.to_ascii_lowercase().contains(&filter_lower)
                        })
                        .collect();

                    if filtered.is_empty() {
                        theme::empty_state(
                            ui,
                            "暂无键鼠脚本",
                            "可在「热键与输入」页面录制键鼠宏，录制完成后将自动保存在 User/KeyMouseScript 目录。",
                        );
                        return;
                    }

                    for km in filtered {
                        let right_w = if self.path_target_group.is_empty() {
                            70.0
                        } else {
                            135.0
                        };
                        theme::card_alt(ui, |ui| {
                            theme::split_row(
                                ui,
                                right_w,
                                |ui| {
                                    theme::badge(
                                        ui,
                                        "KeyMouse",
                                        p.accent_purple,
                                        p.soft_tint(p.accent_purple),
                                    );
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(km).strong().color(p.text_primary),
                                        )
                                        .truncate(),
                                    );
                                },
                                |ui| {
                                    if ui
                                        .add_enabled(!busy, theme::primary_button("回放"))
                                        .clicked()
                                    {
                                        self.send_cmd(
                                            client,
                                            &format!("回放键鼠「{km}」"),
                                            CoreCommand::StartKeyMouseScript { name: km.clone() },
                                        );
                                    }
                                    if !self.path_target_group.is_empty()
                                        && ui
                                            .add(theme::subtle_button(ui.ctx(), "+ 配置组"))
                                            .clicked()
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
                        ui.add_space(4.0);
                    }
                }
            }
            });
    }
}
