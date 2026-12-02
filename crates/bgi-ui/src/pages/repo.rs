#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_repo_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let catalog = &snapshot.repo_catalog;
        let updating = catalog.updating;
        let mut pending_cmd: Option<(&'static str, CoreCommand)> = None;
        let outer_scroll = ui.available_height() < 360.0;

        let mut body = |ui: &mut egui::Ui| {
            // 1. 顶部紧凑工具栏卡片
            theme::card(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("渠道").size(theme::text::BODY).color(p.text_secondary));
                    let channel_label = match self.repo_cfg_draft.selected_channel.as_str() {
                        "CNB" => "CNB 国内镜像",
                        "GitHub" => "GitHub",
                        _ => "自定义仓库",
                    };
                    let mut channel_changed = false;
                    egui::ComboBox::from_id_salt("repo_channel_combo")
                        .width(118.0)
                        .selected_text(channel_label)
                        .show_ui(ui, |ui| {
                            for (val, label) in [
                                ("CNB", "CNB 国内镜像"),
                                ("GitHub", "GitHub"),
                                ("自定义", "自定义仓库"),
                            ] {
                                if ui
                                    .selectable_label(
                                        self.repo_cfg_draft.selected_channel == val,
                                        label,
                                    )
                                    .clicked()
                                    && self.repo_cfg_draft.selected_channel != val
                                {
                                    self.repo_cfg_draft.selected_channel = val.to_string();
                                    channel_changed = true;
                                }
                            }
                        });
                    if channel_changed {
                        pending_cmd = Some((
                            "切换仓库渠道",
                            CoreCommand::SetScriptRepoConfig(self.repo_cfg_draft.clone()),
                        ));
                    }

                    if self.repo_cfg_draft.selected_channel == "自定义" {
                        ui.add(
                            egui::TextEdit::singleline(&mut self.repo_cfg_draft.custom_repo_url)
                                .desired_width(180.0)
                                .hint_text("https://.../repo.git"),
                        );
                        if ui.button("保存").clicked() {
                            pending_cmd = Some((
                                "保存自定义仓库地址",
                                CoreCommand::SetScriptRepoConfig(self.repo_cfg_draft.clone()),
                            ));
                        }
                    }

                    if ui
                        .add_enabled(!updating, theme::primary_button("更新仓库"))
                        .clicked()
                    {
                        pending_cmd = Some(("更新脚本仓库", CoreCommand::UpdateScriptRepo));
                    }

                    let sub_count = catalog.subscribed_paths.len();
                    let update_all_label = if catalog.updatable_count > 0 {
                        format!("更新已订阅 ({} / +{})", sub_count, catalog.updatable_count)
                    } else {
                        format!("更新已订阅 ({sub_count})")
                    };
                    let update_all_btn = if catalog.updatable_count > 0 {
                        theme::success_button(&update_all_label)
                    } else {
                        theme::subtle_button(ui.ctx(), &update_all_label)
                    };
                    if ui
                        .add_enabled(sub_count > 0 && !updating, update_all_btn)
                        .clicked()
                    {
                        pending_cmd = Some((
                            "一键更新已订阅脚本",
                            CoreCommand::UpdateAllSubscribedScripts,
                        ));
                    }

                    let more_label = if self.repo_tools_expanded {
                        "收起"
                    } else {
                        "更多"
                    };
                    if ui.add(theme::subtle_button(ui.ctx(), more_label)).clicked() {
                        self.repo_tools_expanded = !self.repo_tools_expanded;
                    }
                });

                if self.repo_tools_expanded {
                    ui.add_space(4.0);
                    theme::hairline_divider(ui);
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui.add(theme::subtle_button(ui.ctx(), "导入离线 ZIP")).clicked() {
                            pending_cmd =
                                Some(("导入离线仓库 ZIP", CoreCommand::BrowseImportRepoZip));
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "订阅链接")).clicked() {
                            self.repo_uri_modal_open = true;
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "打开仓库目录")).clicked() {
                            pending_cmd = Some(("打开 Repos 目录", CoreCommand::OpenReposDir));
                        }
                        if ui
                            .add_enabled(!updating, egui::Button::new("重置仓库"))
                            .clicked()
                        {
                            pending_cmd = Some(("重置脚本仓库", CoreCommand::ResetScriptRepo));
                        }
                        if ui
                            .checkbox(
                                &mut self.repo_cfg_draft.auto_update_subscribed,
                                "启动时自动更新",
                            )
                            .changed()
                        {
                            pending_cmd = Some((
                                "设置启动自动更新",
                                CoreCommand::SetScriptRepoConfig(self.repo_cfg_draft.clone()),
                            ));
                        }
                        ui.checkbox(
                            &mut self.repo_delete_local_on_unsub,
                            "取消订阅删本地",
                        );
                        ui.label(RichText::new("入组").size(theme::text::BODY).color(p.text_secondary));
                        egui::ComboBox::from_id_salt("repo_target_group")
                            .width(120.0)
                            .selected_text(if self.path_target_group.is_empty() {
                                "仅订阅不入组".to_string()
                            } else {
                                self.path_target_group.clone()
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.path_target_group,
                                    String::new(),
                                    "仅订阅不入组",
                                );
                                for g in &snapshot.script_groups {
                                    ui.selectable_value(
                                        &mut self.path_target_group,
                                        g.name.clone(),
                                        &g.name,
                                    );
                                }
                            });
                        if ui.button("管理配置组").clicked() {
                            self.active_tab = NavTab::ScriptGroup;
                        }
                    });
                }

                if updating || !catalog.progress_text.is_empty() || catalog.repo_ready {
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        if updating {
                            ui.spinner();
                        }
                        if !catalog.progress_text.is_empty() {
                            ui.label(
                                RichText::new(&catalog.progress_text)
                                    .size(theme::text::BODY)
                                    .color(if updating {
                                        p.accent_sky
                                    } else {
                                        p.text_secondary
                                    }),
                            );
                        }
                        if catalog.repo_ready {
                            let meta = format!(
                                "{} · {} · 总 {} · 订阅 {} · 待更 {}",
                                if catalog.repo_folder_name.is_empty() {
                                    "repo"
                                } else {
                                    &catalog.repo_folder_name
                                },
                                if catalog.repo_time.is_empty() {
                                    "未知"
                                } else {
                                    &catalog.repo_time
                                },
                                catalog.entries.len(),
                                catalog.subscribed_paths.len(),
                                catalog.updatable_count
                            );
                            ui.label(RichText::new(meta).size(theme::text::BODY).color(p.text_muted));
                        }
                    });
                }
            });

            ui.add_space(6.0);

            // 2. 轻量无外框筛选条：分类标签 + 搜索
            ui.horizontal_wrapped(|ui| {
                let tab_changed = theme::segmented_tabs(
                    ui,
                    &mut self.repo_category_filter,
                    &[
                        (RepoCategoryFilter::All, "全部"),
                        (RepoCategoryFilter::Pathing, "地图追踪"),
                        (RepoCategoryFilter::Js, "JS 脚本"),
                        (RepoCategoryFilter::Combat, "战斗策略"),
                        (RepoCategoryFilter::Tcg, "七圣召唤"),
                        (RepoCategoryFilter::Subscribed, "已订阅"),
                        (RepoCategoryFilter::Updatable, "有更新"),
                    ],
                );
                if tab_changed {
                    self.repo_folder_filter.clear();
                }

                ui.add(
                    egui::TextEdit::singleline(&mut self.repo_search)
                        .desired_width(175.0)
                        .hint_text("搜索名称、作者或路径..."),
                );
                if !self.repo_search.is_empty() && ui.small_button("清空").clicked() {
                    self.repo_search.clear();
                }
            });

            ui.add_space(6.0);

            // 3. 主内容区
            if !catalog.repo_ready {
                egui::ScrollArea::vertical()
                    .id_salt("repo_empty_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        theme::card(ui, |ui| {
                            ui.vertical_centered(|ui| {
                                ui.add_space(16.0);
                                ui.label(
                                    RichText::new("本地 Repos/ 尚未拉取脚本仓库索引")
                                        .size(theme::text::TITLE)
                                        .strong()
                                        .color(p.text_primary),
                                );
                                ui.add_space(4.0);
                                ui.label(
                                    RichText::new("仓库索引与订阅文件独立保存在 BetterGI-RS 目录中，支持在线拉取或拖入 .zip。")
                                        .size(theme::text::BODY)
                                        .color(p.text_secondary),
                                );
                                ui.add_space(12.0);
                                ui.horizontal(|ui| {
                                    if ui
                                        .add_enabled(
                                            !updating,
                                            theme::primary_button("立即拉取脚本仓库 (推荐 CNB 镜像)"),
                                        )
                                        .clicked()
                                    {
                                        pending_cmd =
                                            Some(("更新脚本仓库", CoreCommand::UpdateScriptRepo));
                                    }
                                    if ui.button("导入离线仓库压缩包 (.zip)").clicked() {
                                        pending_cmd = Some((
                                            "导入离线仓库 ZIP",
                                            CoreCommand::BrowseImportRepoZip,
                                        ));
                                    }
                                });
                                ui.add_space(16.0);
                            });
                        });
                    });
            } else {
                let cat_entries: Vec<&RepoEntrySummary> = catalog
                    .entries
                    .iter()
                    .filter(|e| match self.repo_category_filter {
                        RepoCategoryFilter::All => true,
                        RepoCategoryFilter::Pathing => e.category == "pathing",
                        RepoCategoryFilter::Js => e.category == "js",
                        RepoCategoryFilter::Combat => e.category == "combat",
                        RepoCategoryFilter::Tcg => e.category == "tcg",
                        RepoCategoryFilter::Subscribed => e.subscribed,
                        RepoCategoryFilter::Updatable => e.has_update,
                    })
                    .collect();

                let mut folder_counts: BTreeMap<String, usize> = BTreeMap::new();
                for e in &cat_entries {
                    if let Some(top) = e
                        .parent_folder
                        .split('/')
                        .map(str::trim)
                        .find(|s| !s.is_empty())
                    {
                        *folder_counts.entry(top.to_string()).or_insert(0) += 1;
                    }
                }
                if !self.repo_folder_filter.is_empty()
                    && !folder_counts.contains_key(&self.repo_folder_filter)
                {
                    self.repo_folder_filter.clear();
                }

                let search_q = self.repo_search.trim().to_lowercase();
                let folder_filter = self.repo_folder_filter.as_str();
                let filtered: Vec<&RepoEntrySummary> = cat_entries
                    .iter()
                    .copied()
                    .filter(|e| {
                        if !folder_filter.is_empty() {
                            let matches_folder = e.parent_folder == folder_filter
                                || e.parent_folder.starts_with(&format!("{folder_filter}/"));
                            if !matches_folder {
                                return false;
                            }
                        }
                        if !search_q.is_empty() {
                            let hit = e.name.to_lowercase().contains(&search_q)
                                || e.author.to_lowercase().contains(&search_q)
                                || e.description.to_lowercase().contains(&search_q)
                                || e.rel_path.to_lowercase().contains(&search_q)
                                || e.tags.iter().any(|t| t.to_lowercase().contains(&search_q));
                            if !hit {
                                return false;
                            }
                        }
                        true
                    })
                    .collect();

                let cat_prefix = match self.repo_category_filter {
                    RepoCategoryFilter::Pathing => Some("pathing"),
                    RepoCategoryFilter::Js => Some("js"),
                    RepoCategoryFilter::Combat => Some("combat"),
                    RepoCategoryFilter::Tcg => Some("tcg"),
                    _ => None,
                };

                let avail = ui.available_size();
                let wide = avail.x >= 800.0;
                let list_avail_h = if outer_scroll {
                    260.0
                } else {
                    (avail.y - 4.0).max(120.0)
                };

                let render_list = |ui: &mut egui::Ui,
                                   avail_h: f32,
                                   repo_folder_filter: &mut String,
                                   pending_cmd: &mut Option<(&'static str, CoreCommand)>| {
                    theme::card(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            theme::card_title(
                                ui,
                                &format!("仓库条目 ({} / {})", filtered.len(), cat_entries.len()),
                            );
                            if !wide && !folder_counts.is_empty() {
                                let sel_text = if repo_folder_filter.is_empty() {
                                    format!("全部目录 ({})", cat_entries.len())
                                } else {
                                    let c = folder_counts
                                        .get(repo_folder_filter.as_str())
                                        .copied()
                                        .unwrap_or(0);
                                    format!("{repo_folder_filter} ({c})")
                                };
                                egui::ComboBox::from_id_salt("repo_folder_combo_narrow")
                                    .width(150.0)
                                    .selected_text(sel_text)
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            repo_folder_filter,
                                            String::new(),
                                            format!("全部分类 ({})", cat_entries.len()),
                                        );
                                        for (folder, cnt) in &folder_counts {
                                            ui.selectable_value(
                                                repo_folder_filter,
                                                folder.clone(),
                                                format!("{folder} ({cnt})"),
                                            );
                                        }
                                    });
                                if let (Some(cat), false) = (cat_prefix, repo_folder_filter.is_empty())
                                    && ui
                                        .add(theme::primary_button("订阅目录"))
                                        .clicked()
                                {
                                    *pending_cmd = Some((
                                        "订阅仓库目录",
                                        CoreCommand::SubscribeRepoPaths {
                                            paths: vec![format!("{cat}/{repo_folder_filter}")],
                                            add_to_group: None,
                                        },
                                    ));
                                }
                            }
                        });
                        ui.add_space(4.0);
                        let scroll_h = if outer_scroll {
                            220.0
                        } else {
                            (avail_h - 46.0).max(90.0)
                        };
                        egui::ScrollArea::vertical()
                            .id_salt("repo_entries_scroll")
                            .max_height(scroll_h)
                            .auto_shrink([false, false])
                            .show_rows(ui, 48.0, filtered.len(), |ui, row_range| {
                                ui.set_width(ui.available_width());
                                if filtered.is_empty() {
                                    theme::empty_state(
                                        ui,
                                        "当前筛选条件下没有条目",
                                        "可切换顶部分类标签或清空搜索关键词。",
                                    );
                                    return;
                                }
                                for idx in row_range {
                                    let Some(entry) = filtered.get(idx).copied() else {
                                        continue;
                                    };
                                    Self::render_repo_entry_row(
                                        ui,
                                        entry,
                                        &self.path_target_group,
                                        self.repo_delete_local_on_unsub,
                                        pending_cmd,
                                    );
                                    ui.add_space(theme::space::XS);
                                }
                            });
                    });
                };

                if wide {
                    let left_w = 190.0;
                    let right_w = (avail.x - left_w - 10.0).max(320.0);
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(
                            Vec2::new(left_w, list_avail_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                theme::card(ui, |ui| {
                                    // 与右侧列表卡等高：否则左侧只包住内容，
                                    // 右侧拖到窗口底部，两块卡片底边不齐。
                                    ui.set_min_height((list_avail_h - 20.0).max(120.0));
                                    theme::card_title(ui, "目录分类");
                                    if let (Some(cat), false) =
                                        (cat_prefix, self.repo_folder_filter.is_empty())
                                    {
                                        ui.add_space(4.0);
                                        if ui
                                            .add(theme::primary_button("订阅当前目录"))
                                            .clicked()
                                        {
                                            pending_cmd = Some((
                                                "订阅仓库目录",
                                                CoreCommand::SubscribeRepoPaths {
                                                    paths: vec![format!(
                                                        "{cat}/{}",
                                                        self.repo_folder_filter
                                                    )],
                                                    add_to_group: None,
                                                },
                                            ));
                                        }
                                    }
                                    ui.add_space(4.0);
                                    let tree_h = (list_avail_h - 56.0).max(90.0);
                                    egui::ScrollArea::vertical()
                                        .id_salt("repo_folder_scroll")
                                        .max_height(tree_h)
                                        .show(ui, |ui| {
                                            if ui
                                                .selectable_label(
                                                    self.repo_folder_filter.is_empty(),
                                                    format!("全部 ({})", cat_entries.len()),
                                                )
                                                .clicked()
                                            {
                                                self.repo_folder_filter.clear();
                                            }
                                            for (folder, cnt) in &folder_counts {
                                                if ui
                                                    .selectable_label(
                                                        self.repo_folder_filter == *folder,
                                                        format!("{folder} ({cnt})"),
                                                    )
                                                    .clicked()
                                                {
                                                    self.repo_folder_filter = folder.clone();
                                                }
                                            }
                                        });
                                });
                            },
                        );
                        ui.allocate_ui_with_layout(
                            Vec2::new(right_w, list_avail_h),
                            egui::Layout::top_down(egui::Align::Min),
                            |ui| {
                                render_list(
                                    ui,
                                    list_avail_h,
                                    &mut self.repo_folder_filter,
                                    &mut pending_cmd,
                                );
                            },
                        );
                    });
                } else {
                    render_list(
                        ui,
                        list_avail_h,
                        &mut self.repo_folder_filter,
                        &mut pending_cmd,
                    );
                }
            }
        };

        if outer_scroll {
            egui::ScrollArea::vertical()
                .id_salt("repo_outer_scroll")
                .auto_shrink([false, false])
                .show(ui, |ui| body(ui));
        } else {
            body(ui);
        }

        // 4. 订阅链接导入弹窗
        if self.repo_uri_modal_open {
            let mut open = self.repo_uri_modal_open;
            let mut close_modal = false;
            egui::Window::new("通过订阅链接导入")
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .max_width(460.0)
                .show(ui.ctx(), |ui| {
                    ui.label(
                        RichText::new("粘贴 bettergi://script?import=... 订阅链接或 Base64 JSON 数组：")
                            .size(theme::text::UI)
                            .color(p.text_secondary),
                    );
                    ui.add_space(6.0);
                    ui.add(
                        egui::TextEdit::multiline(&mut self.repo_uri_draft)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY)
                            .hint_text("bettergi://script?import=..."),
                    );
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let trimmed = self.repo_uri_draft.trim().to_string();
                        if ui
                            .add_enabled(!trimmed.is_empty(), theme::primary_button("解析并订阅"))
                            .clicked()
                        {
                            pending_cmd = Some((
                                "导入订阅链接",
                                CoreCommand::ImportSubscriptionUri { uri: trimmed },
                            ));
                            self.repo_uri_draft.clear();
                            close_modal = true;
                        }
                        if ui.button("取消").clicked() {
                            close_modal = true;
                        }
                    });
                });
            if close_modal || !open {
                self.repo_uri_modal_open = false;
            }
        }

        if let Some((label, cmd)) = pending_cmd {
            self.send_cmd(client, label, cmd);
        }
    }

    fn render_repo_entry_row(
        ui: &mut egui::Ui,
        entry: &RepoEntrySummary,
        target_group: &str,
        delete_local_on_unsub: bool,
        pending_cmd: &mut Option<(&'static str, CoreCommand)>,
    ) {
        let p = theme::palette(ui.ctx());
        let (cat_label, cat_fg) = match entry.category.as_str() {
            "pathing" => ("地图", p.accent_sky),
            "js" => ("JS", p.accent_amber),
            "combat" => ("战斗", p.accent_purple),
            "tcg" => ("七圣", p.accent_green),
            _ => ("其他", p.text_secondary),
        };
        let can_add_to_group =
            !target_group.is_empty() && (entry.category == "pathing" || entry.category == "js");

        egui::Frame::new()
            .fill(p.bg_card_alt)
            .stroke(Stroke::new(
                1.0,
                if entry.has_update {
                    p.border_tint(p.accent_amber)
                } else if entry.subscribed {
                    p.border_tint(p.accent_green)
                } else {
                    p.border_subtle
                },
            ))
            .corner_radius(CornerRadius::same(theme::radius::BLOCK))
            .inner_margin(Margin::symmetric(
                theme::PAD_CARD_ALT.0,
                theme::PAD_CARD_ALT.1,
            ))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                theme::split_row(
                    ui,
                    230.0,
                    |ui| {
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 2.0;
                            ui.horizontal(|ui| {
                                theme::badge(ui, cat_label, cat_fg, p.soft_tint(cat_fg));
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(&entry.name)
                                            .size(theme::text::UI)
                                            .strong()
                                            .color(p.text_primary),
                                    )
                                    .truncate(),
                                )
                                .on_hover_text(&entry.rel_path);
                                if !entry.version.is_empty() {
                                    ui.label(
                                        RichText::new(format!("v{}", entry.version))
                                            .size(theme::text::CAPTION)
                                            .color(p.text_muted),
                                    );
                                }
                                if entry.subscribed {
                                    theme::badge(
                                        ui,
                                        "已订阅",
                                        p.accent_green,
                                        p.soft_tint(p.accent_green),
                                    );
                                }
                                if entry.has_update {
                                    theme::badge(
                                        ui,
                                        "有更新",
                                        p.accent_amber,
                                        p.soft_tint(p.accent_amber),
                                    );
                                }
                            });

                            let mut meta_parts = Vec::new();
                            if !entry.author.is_empty() {
                                meta_parts.push(format!("作者: {}", entry.author));
                            }
                            if !entry.parent_folder.is_empty() {
                                meta_parts.push(entry.parent_folder.clone());
                            }
                            if !entry.description.is_empty() {
                                meta_parts.push(entry.description.clone());
                            }
                            let meta_line = if meta_parts.is_empty() {
                                entry.rel_path.clone()
                            } else {
                                meta_parts.join(" · ")
                            };
                            let desc_resp = ui.add(
                                egui::Label::new(
                                    RichText::new(&meta_line).size(theme::text::BODY).color(p.text_secondary),
                                )
                                .truncate(),
                            );
                            if !entry.description.is_empty() {
                                desc_resp.on_hover_text(&entry.description);
                            }
                        });
                    },
                    |ui| {
                        if entry.subscribed {
                            if ui.button("取消订阅").clicked() {
                                *pending_cmd = Some((
                                    "取消订阅脚本",
                                    CoreCommand::UnsubscribeRepoPaths {
                                        paths: vec![entry.rel_path.clone()],
                                        delete_local: delete_local_on_unsub,
                                    },
                                ));
                            }
                            if entry.has_update
                                && ui.add(theme::primary_button("更新")).clicked()
                            {
                                *pending_cmd = Some((
                                    "更新订阅脚本",
                                    CoreCommand::SubscribeRepoPaths {
                                        paths: vec![entry.rel_path.clone()],
                                        add_to_group: None,
                                    },
                                ));
                            }
                            if can_add_to_group && ui.button("+ 入组").clicked() {
                                *pending_cmd = Some((
                                    "订阅并加入配置组",
                                    CoreCommand::SubscribeRepoPaths {
                                        paths: vec![entry.rel_path.clone()],
                                        add_to_group: Some(target_group.to_string()),
                                    },
                                ));
                            }
                        } else if can_add_to_group {
                            if ui.add(theme::primary_button("订阅并入组")).clicked() {
                                *pending_cmd = Some((
                                    "订阅并加入配置组",
                                    CoreCommand::SubscribeRepoPaths {
                                        paths: vec![entry.rel_path.clone()],
                                        add_to_group: Some(target_group.to_string()),
                                    },
                                ));
                            }
                            if ui.button("订阅").clicked() {
                                *pending_cmd = Some((
                                    "订阅脚本",
                                    CoreCommand::SubscribeRepoPaths {
                                        paths: vec![entry.rel_path.clone()],
                                        add_to_group: None,
                                    },
                                ));
                            }
                        } else if ui.add(theme::primary_button("订阅")).clicked() {
                            *pending_cmd = Some((
                                "订阅脚本",
                                CoreCommand::SubscribeRepoPaths {
                                    paths: vec![entry.rel_path.clone()],
                                    add_to_group: None,
                                },
                            ));
                        }
                    },
                );
            });
    }
}
