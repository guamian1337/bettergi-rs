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

        // 工具栏：左侧「分类 + 搜索」是筛选，右侧「订阅 / 刷新 / 更多 / 入组」是操作。
        // 之前 7 个控件平铺一行、视觉权重相同，窄窗先把搜索框压成一条缝。
        let mut sub_tab = self.scripts_sub_tab;
        let mut filter = self.script_filter.clone();
        let mut target_group = self.path_target_group.clone();
        let mut goto_repo = false;
        let mut pending: Option<(&'static str, CoreCommand)> = None;

        theme::toolbar(
            ui,
            |ui| {
                theme::segmented_tabs(
                    ui,
                    &mut sub_tab,
                    &[
                        (ScriptsSubTab::JsScripts, "JS 脚本"),
                        (ScriptsSubTab::KeyMouse, "键鼠宏"),
                    ],
                );
                ui.add(
                    egui::TextEdit::singleline(&mut filter)
                        .desired_width(if ui.available_width() < 240.0 {
                            120.0
                        } else {
                            180.0
                        })
                        .hint_text("搜索脚本或宏…"),
                );
            },
            |ui| {
                if ui.add(theme::primary_button("去仓库订阅")).clicked() {
                    goto_repo = true;
                }
                if ui.add(theme::subtle_button(ui.ctx(), "刷新")).clicked() {
                    pending = Some(("刷新脚本库", CoreCommand::RefreshJsScripts));
                }
                let more = ui.add(theme::subtle_button(ui.ctx(), "更多 ▾"));
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(140.0);
                    if ui.button("导入脚本目录…").clicked() {
                        pending = Some(("导入 JS 脚本目录", CoreCommand::BrowseImportJsScriptDir));
                        ui.close();
                    }
                    if ui.button("打开脚本目录").clicked() {
                        pending = Some(("打开 JS 目录", CoreCommand::OpenJsScriptDir));
                        ui.close();
                    }
                });
                theme::toolbar_sep(ui);
                egui::ComboBox::from_id_salt("scripts_target_group")
                    .width(132.0)
                    .selected_text(if target_group.is_empty() {
                        "入组: 无".to_string()
                    } else {
                        format!("入组: {target_group}")
                    })
                    .show_ui(ui, |ui| {
                        if ui
                            .selectable_value(&mut target_group, String::new(), "不入组")
                            .clicked()
                        {
                            ui.close();
                        }
                        for g in &snapshot.script_groups {
                            if ui
                                .selectable_value(&mut target_group, g.name.clone(), &g.name)
                                .clicked()
                            {
                                ui.close();
                            }
                        }
                    });
            },
        );

        self.scripts_sub_tab = sub_tab;
        self.script_filter = filter;
        self.path_target_group = target_group;
        if goto_repo {
            self.repo_category_filter = RepoCategoryFilter::Js;
            self.repo_folder_filter.clear();
            self.active_tab = NavTab::Repo;
        }
        if let Some((label, cmd)) = pending {
            self.send_cmd(client, label, cmd);
        }

        ui.add_space(theme::space::M);
        let filter_lower = self.script_filter.trim().to_ascii_lowercase();
        // 动作列固定宽：按钮不再贴着窗口右缘漂，也不会把左侧文字挤扁。
        let compact = ui.available_width() < 720.0;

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
                            .size(theme::text::BODY)
                            .strong()
                            .color(p.accent_amber),
                        );
                        for bad in &snapshot.invalid_js_scripts {
                            ui.label(
                                RichText::new(format!("• {} — {}", bad.folder_name, bad.error))
                                    .size(theme::text::BODY)
                                    .color(p.text_secondary),
                            );
                        }
                    });
                    ui.add_space(theme::space::M);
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
                                "可点击上方「去仓库订阅」直接从脚本仓库订阅，或把包含 manifest.json 的文件夹拖进脚本目录。",
                            );
                            return;
                        }

                        // 窄窗只收「+ 配置组」——它是一次性操作；「参数」是常改的，留着。
                        let with_group = !self.path_target_group.is_empty() && !compact;
                        let with_settings = true;
                        let right_w = 64.0
                            + if with_group { 106.0 } else { 0.0 }
                            + if with_settings { 62.0 } else { 0.0 };
                        let count = filtered.len();

                        theme::list_card(ui, |ui| {
                            for (idx, js) in filtered.iter().enumerate() {
                                let last = idx + 1 == count;
                                theme::list_row(
                                    ui,
                                    right_w,
                                    last,
                                    |ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&js.name)
                                                        .size(theme::text::UI)
                                                        .strong()
                                                        .color(p.text_primary),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(&js.name);
                                            if !js.version.is_empty() {
                                                theme::badge(
                                                    ui,
                                                    &format!("v{}", js.version),
                                                    p.accent_sky,
                                                    p.soft_tint(p.accent_sky),
                                                );
                                            }
                                            if js.has_settings && !js.controls.is_empty() {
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
                                                    .size(theme::text::BODY)
                                                    .color(p.text_secondary),
                                            )
                                            .truncate(),
                                        );
                                    },
                                    |ui| {
                                        if ui
                                            .add_enabled(!busy, theme::success_button("运行"))
                                            .on_disabled_hover_text("任务运行中，先停止当前任务")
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
                                        if with_group
                                            && ui
                                                .add(theme::subtle_button(ui.ctx(), "+ 配置组"))
                                                .on_hover_text(format!(
                                                    "加入配置组「{}」",
                                                    self.path_target_group
                                                ))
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
                                        if with_settings
                                            && js.has_settings
                                            && ui
                                                .add(theme::subtle_button(ui.ctx(), "参数"))
                                                .clicked()
                                        {
                                            self.open_standalone_js_settings(js);
                                        }
                                    },
                                );
                            }
                        });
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
                                "可在「热键与输入」页面录制键鼠宏，录制完成后自动保存到 User/KeyMouseScript 目录。",
                            );
                            return;
                        }

                        let with_group = !self.path_target_group.is_empty() && !compact;
                        let right_w = 64.0 + if with_group { 106.0 } else { 0.0 };
                        let count = filtered.len();

                        theme::list_card(ui, |ui| {
                            for (idx, km) in filtered.iter().enumerate() {
                                let last = idx + 1 == count;
                                theme::list_row(
                                    ui,
                                    right_w,
                                    last,
                                    |ui| {
                                        ui.spacing_mut().item_spacing.y = 2.0;
                                        ui.horizontal(|ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(*km)
                                                        .size(theme::text::UI)
                                                        .color(p.text_primary),
                                                )
                                                .truncate(),
                                            )
                                            .on_hover_text(*km);
                                            theme::badge(
                                                ui,
                                                "键鼠宏",
                                                p.accent_purple,
                                                p.soft_tint(p.accent_purple),
                                            );
                                        });
                                        ui.label(
                                            RichText::new(
                                                "录制于「热键与输入」· 回放时按键序列原样重放",
                                            )
                                            .size(theme::text::BODY)
                                            .color(p.text_secondary),
                                        );
                                    },
                                    |ui| {
                                        if ui
                                            .add_enabled(!busy, theme::primary_button("回放"))
                                            .on_disabled_hover_text("任务运行中，先停止当前任务")
                                            .clicked()
                                        {
                                            self.send_cmd(
                                                client,
                                                &format!("回放键鼠「{km}」"),
                                                CoreCommand::StartKeyMouseScript { name: (*km).clone() },
                                            );
                                        }
                                        if with_group
                                            && ui
                                                .add(theme::subtle_button(ui.ctx(), "+ 配置组"))
                                                .on_hover_text(format!(
                                                    "加入配置组「{}」",
                                                    self.path_target_group
                                                ))
                                                .clicked()
                                        {
                                            self.send_cmd(
                                                client,
                                                "添加键鼠宏到配置组",
                                                CoreCommand::BatchAddScriptGroupProjects {
                                                    group: self.path_target_group.clone(),
                                                    items: vec![BatchScriptGroupProject {
                                                        project_type: "KeyMouse".to_string(),
                                                        folder_name: (*km).clone(),
                                                        name: (*km).clone(),
                                                        js_script_settings: None,
                                                    }],
                                                },
                                            );
                                        }
                                    },
                                );
                            }
                        });
                    }
                }
            });
    }
}
