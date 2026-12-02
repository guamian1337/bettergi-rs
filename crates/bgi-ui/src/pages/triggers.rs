#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_triggers_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let task_active = snapshot.task_state.is_task_active();

        theme::segmented_tabs(
            ui,
            &mut self.triggers_sub_tab,
            &[
                (TriggersSubTab::Basic, "基础触发器"),
                (TriggersSubTab::Overlay, "游戏内悬浮遮罩"),
                (TriggersSubTab::Leases, "活动租约"),
            ],
        );
        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("triggers_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.triggers_sub_tab {
                TriggersSubTab::Basic => self.render_triggers_basic(ui, client, task_active),
                TriggersSubTab::Overlay => self.render_triggers_overlay(ui, client),
                TriggersSubTab::Leases => self.render_triggers_leases(ui, snapshot),
            });
    }

    fn render_triggers_basic(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        task_active: bool,
    ) {
        let p = theme::palette(ui.ctx());

        // 自动拾取
        let mut auto_pick = self.pathing_auto_pick_draft;
        let mut pick_opts_changed = false;
        let mut expanded = self.trigger_pick_expanded;
        if theme::expander_card(
            ui,
            "自动拾取",
            "根据白名单或黑名单模式识别拾取文本，并自动按拾取键（独立截图器与寻路期间均生效）",
            !task_active,
            Some(&mut auto_pick),
            &mut expanded,
            |ui| {
                ui.add_enabled_ui(!task_active, |ui| {
                    theme::setting_row(
                        ui,
                        "黑白名单模式",
                        "白名单模式仅拾取命中条目；黑名单模式除屏蔽词外全部拾取",
                        |ui| {
                            for mode in [AutoPickListMode::Whitelist, AutoPickListMode::Blacklist] {
                                if ui
                                    .selectable_label(self.auto_pick_mode_draft == mode, mode.label())
                                    .clicked()
                                {
                                    self.auto_pick_mode_draft = mode;
                                    pick_opts_changed = true;
                                }
                            }
                        },
                    );

                    ui.add_space(6.0);
                    theme::hairline_divider(ui);
                    ui.add_space(6.0);

                    theme::setting_row(
                        ui,
                        "拾取按键与模糊匹配",
                        "自定义触发拾取/交互的键盘按键；模糊匹配可容忍少量 OCR 错字",
                        |ui| {
                            if ui
                                .checkbox(&mut self.auto_pick_fuzzy_draft, "模糊匹配")
                                .changed()
                            {
                                pick_opts_changed = true;
                            }
                            ui.add_space(8.0);
                            for key in ["F", "E", "G"] {
                                if ui
                                    .selectable_label(
                                        self.auto_pick_key_draft.eq_ignore_ascii_case(key),
                                        key,
                                    )
                                    .clicked()
                                {
                                    self.auto_pick_key_draft = key.to_string();
                                    pick_opts_changed = true;
                                }
                            }
                        },
                    );

                    ui.add_space(6.0);
                    theme::hairline_divider(ui);
                    ui.add_space(6.0);

                    theme::setting_row(
                        ui,
                        "快速识别模式 (rec-only)",
                        "直接裁剪交互白字行并跳过文字检测以降低延迟；若遇错字或误识别可关闭并回退经典 det+rec",
                        |ui| {
                            if ui
                                .checkbox(&mut self.auto_pick_rec_only_draft, "启用 rec-only 直识")
                                .changed()
                            {
                                pick_opts_changed = true;
                            }
                        },
                    );

                    ui.add_space(6.0);
                    theme::hairline_divider(ui);
                    ui.add_space(6.0);

                    theme::setting_row(
                        ui,
                        "附加词条（白名单追加 / 黑名单屏蔽）",
                        "使用分号或逗号分隔多个词条，将与默认名单和 User/*.txt 合并",
                        |ui| {
                            if ui.add(theme::primary_button("应用规则")).clicked() {
                                pick_opts_changed = true;
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut self.auto_pick_custom_words_draft)
                                    .desired_width(220.0)
                                    .hint_text("例如: 调查;晶蝶"),
                            );
                        },
                    );
                });
            },
        ) {
            self.pathing_auto_pick_draft = auto_pick;
            self.send_cmd(
                client,
                "自动拾取",
                CoreCommand::SetPathingAutoPick(auto_pick),
            );
        }
        self.trigger_pick_expanded = expanded;
        if pick_opts_changed {
            self.send_cmd(
                client,
                "更新自动拾取设置",
                CoreCommand::SetAutoPickOptions {
                    mode: self.auto_pick_mode_draft,
                    fuzzy: self.auto_pick_fuzzy_draft,
                    key: self.auto_pick_key_draft.clone(),
                    custom_words: self.auto_pick_custom_words_draft.clone(),
                    rec_only: self.auto_pick_rec_only_draft,
                },
            );
        }

        ui.add_space(8.0);

        // 自动剧情
        let mut auto_skip = self.auto_skip_draft;
        let mut skip_opts_changed = false;
        let mut skip_expanded = self.trigger_skip_expanded;
        if theme::expander_card(
            ui,
            "自动剧情",
            "快速跳过对话文本、自动选择对话选项并点击黑屏过场（仅游戏位于前台时触发）",
            true,
            Some(&mut auto_skip),
            &mut skip_expanded,
            |ui| {
                theme::setting_row(
                    ui,
                    "快速跳过对话文本",
                    "对话播放期间按设定间隔自动按空格推进；关闭后仅保留自动选选项",
                    |ui| {
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        let resp = ui.add(
                            egui::DragValue::new(&mut self.auto_skip_interval_ms_draft)
                                .range(80..=2000)
                                .speed(10),
                        );
                        if resp.changed() && !resp.has_focus() {
                            skip_opts_changed = true;
                        }
                        ui.label(RichText::new("推进间隔").size(theme::text::BODY).color(p.text_muted));
                        ui.add_space(8.0);
                        if ui
                            .checkbox(&mut self.auto_skip_quick_advance_draft, "快速跳过对话")
                            .changed()
                        {
                            skip_opts_changed = true;
                        }
                    },
                );

                ui.add_space(6.0);
                theme::hairline_divider(ui);
                ui.add_space(6.0);

                theme::setting_row(
                    ui,
                    "对话选项选择策略",
                    "识别气泡/感叹号选项后等待延迟并点击；有自定义优先文本时优先匹配",
                    |ui| {
                        for mode in [
                            AutoSkipOptionMode::First,
                            AutoSkipOptionMode::Last,
                            AutoSkipOptionMode::Disabled,
                        ] {
                            if ui
                                .selectable_label(
                                    self.auto_skip_option_mode_draft == mode,
                                    mode.label(),
                                )
                                .clicked()
                            {
                                self.auto_skip_option_mode_draft = mode;
                                skip_opts_changed = true;
                            }
                        }
                    },
                );

                ui.add_space(6.0);
                theme::hairline_divider(ui);
                ui.add_space(6.0);

                theme::setting_row(
                    ui,
                    "自动提交物品",
                    "检测到剧情交付物品弹窗时自动放入并确认提交",
                    |ui| {
                        if ui
                            .checkbox(&mut self.auto_skip_submit_goods_draft, "启用自动提交物品")
                            .changed()
                        {
                            skip_opts_changed = true;
                        }
                    },
                );

                ui.add_space(6.0);
                theme::hairline_divider(ui);
                ui.add_space(6.0);

                theme::setting_row(
                    ui,
                    "选项延迟与自定义优先选项",
                    "延迟点击避免错过台词；优先文本可用分号分隔（如: 每日委托;探索派遣）",
                    |ui| {
                        if ui.add(theme::primary_button("应用设置")).clicked() {
                            skip_opts_changed = true;
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.auto_skip_custom_options_draft)
                                .desired_width(180.0)
                                .hint_text("优先关键词(分号分隔)"),
                        );
                        ui.add_space(6.0);
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        let resp = ui.add(
                            egui::DragValue::new(&mut self.auto_skip_option_delay_ms_draft)
                                .range(0..=3000)
                                .speed(20),
                        );
                        if resp.changed() && !resp.has_focus() {
                            skip_opts_changed = true;
                        }
                        ui.label(RichText::new("选前延迟").size(theme::text::BODY).color(p.text_muted));
                    },
                );
            },
        ) {
            self.auto_skip_draft = auto_skip;
            self.send_cmd(
                client,
                "自动剧情",
                CoreCommand::SetAutoSkipEnabled(auto_skip),
            );
        }
        self.trigger_skip_expanded = skip_expanded;
        if skip_opts_changed {
            self.send_cmd(
                client,
                "更新自动剧情设置",
                CoreCommand::SetAutoSkipOptions {
                    quick_advance: self.auto_skip_quick_advance_draft,
                    interval_ms: self.auto_skip_interval_ms_draft,
                    option_mode: self.auto_skip_option_mode_draft,
                    option_delay_ms: self.auto_skip_option_delay_ms_draft,
                    custom_options: self.auto_skip_custom_options_draft.clone(),
                    submit_goods: self.auto_skip_submit_goods_draft,
                },
            );
        }

        ui.add_space(8.0);

        // 自动吃药 / 复活
        let mut auto_eat = self.auto_eat_draft;
        let mut eat_opts_changed = false;
        let mut eat_expanded = self.trigger_eat_expanded;
        if theme::expander_card(
            ui,
            "自动吃药 / 复活",
            "检测到角色低血量或倒下且游戏位于前台时按 Z 使用便携营养袋",
            true,
            Some(&mut auto_eat),
            &mut eat_expanded,
            |ui| {
                theme::setting_row(
                    ui,
                    "吃药与复活冷却间隔",
                    "防止连续误触浪费料理；请提前在游戏内装备小道具「便携营养袋」",
                    |ui| {
                        if ui.add(theme::primary_button("应用设置")).clicked() {
                            eat_opts_changed = true;
                        }
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        ui.add(
                            egui::DragValue::new(&mut self.auto_eat_revive_cooldown_ms_draft)
                                .range(500..=15_000)
                                .speed(50),
                        );
                        ui.label(RichText::new("复活冷却").size(theme::text::BODY).color(p.text_muted));
                        ui.add_space(8.0);
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        ui.add(
                            egui::DragValue::new(&mut self.auto_eat_recover_cooldown_ms_draft)
                                .range(300..=10_000)
                                .speed(50),
                        );
                        ui.label(RichText::new("吃药冷却").size(theme::text::BODY).color(p.text_muted));
                    },
                );
            },
        ) {
            self.auto_eat_draft = auto_eat;
            self.send_cmd(
                client,
                "自动吃药",
                CoreCommand::SetAutoEatEnabled(auto_eat),
            );
        }
        self.trigger_eat_expanded = eat_expanded;
        if eat_opts_changed {
            self.send_cmd(
                client,
                "更新自动吃药设置",
                CoreCommand::SetAutoEatOptions {
                    recover_cooldown_ms: self.auto_eat_recover_cooldown_ms_draft,
                    revive_cooldown_ms: self.auto_eat_revive_cooldown_ms_draft,
                },
            );
        }

        ui.add_space(8.0);

        // 快速传送
        let mut quick_tp = self.quick_teleport_draft;
        let mut tp_opts_changed = false;
        let mut tp_expanded = self.trigger_tp_expanded;
        if theme::expander_card(
            ui,
            "快速传送",
            "在大地图点击传送点或弹出候选列表时，自动点击右侧「传送」按钮",
            true,
            Some(&mut quick_tp),
            &mut tp_expanded,
            |ui| {
                theme::setting_row(
                    ui,
                    "按住 Alt 才触发快速传送",
                    "开启后平时查看地图不会自动传送，按住 Alt 点击图标才一键确认传送",
                    |ui| {
                        if ui
                            .checkbox(&mut self.quick_teleport_require_alt_draft, "仅按住 Alt 时触发")
                            .changed()
                        {
                            tp_opts_changed = true;
                        }
                    },
                );

                ui.add_space(6.0);
                theme::hairline_divider(ui);
                ui.add_space(6.0);

                theme::setting_row(
                    ui,
                    "候选列表与弹出等待延迟",
                    "适当延后点击可避免列表未展开导致漏点传送按钮",
                    |ui| {
                        if ui.add(theme::primary_button("应用设置")).clicked() {
                            tp_opts_changed = true;
                        }
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        ui.add(
                            egui::DragValue::new(&mut self.quick_teleport_wait_panel_delay_ms_draft)
                                .range(40..=1500)
                                .speed(10),
                        );
                        ui.label(RichText::new("弹出等待").size(theme::text::BODY).color(p.text_muted));
                        ui.add_space(8.0);
                        ui.label(RichText::new("ms").size(theme::text::BODY).color(p.text_muted));
                        ui.add(
                            egui::DragValue::new(
                                &mut self.quick_teleport_list_click_delay_ms_draft,
                            )
                            .range(0..=1500)
                            .speed(10),
                        );
                        ui.label(RichText::new("列表延迟").size(theme::text::BODY).color(p.text_muted));
                    },
                );
            },
        ) {
            self.quick_teleport_draft = quick_tp;
            self.send_cmd(
                client,
                "快速传送",
                CoreCommand::SetQuickTeleportEnabled(quick_tp),
            );
        }
        self.trigger_tp_expanded = tp_expanded;
        if tp_opts_changed {
            self.send_cmd(
                client,
                "更新快速传送设置",
                CoreCommand::SetQuickTeleportOptions {
                    list_click_delay_ms: self.quick_teleport_list_click_delay_ms_draft,
                    wait_panel_delay_ms: self.quick_teleport_wait_panel_delay_ms_draft,
                    require_alt: self.quick_teleport_require_alt_draft,
                },
            );
        }

        ui.add_space(8.0);

        // 自动钓鱼实时触发器
        let mut fish_trigger = self.auto_fishing_trigger_draft;
        theme::card(ui, |ui| {
            theme::setting_row(
                ui,
                "自动钓鱼实时触发器",
                "捕获开启期间检测到游戏进入钓鱼界面后自动接管提竿与张力条控制",
                |ui| {
                    let resp = ui
                        .add_enabled_ui(!task_active, |ui| {
                            theme::toggle_switch(ui, &mut fish_trigger)
                        })
                        .inner;
                    if resp.changed() {
                        self.auto_fishing_trigger_draft = fish_trigger;
                        self.send_cmd(
                            client,
                            "自动钓鱼触发器",
                            CoreCommand::SetAutoFishingTriggerEnabled(fish_trigger),
                        );
                    }
                },
            );
        });
    }

    fn render_triggers_overlay(&mut self, ui: &mut egui::Ui, client: &ControlClient) {
        let p = theme::palette(ui.ctx());

        // 后台技能 CD 悬浮提示
        let mut cd_enabled = self.skill_cd_draft.enabled;
        let mut cd_expanded = self.trigger_cd_expanded;
        let mut cd_opts_changed = false;
        if theme::expander_card(
            ui,
            "后台技能 CD 悬浮提示",
            "切出后台时在透明遮罩上显示 1~4 号位角色 E 技能剩余冷却时间",
            true,
            Some(&mut cd_enabled),
            &mut cd_expanded,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(
                            &mut self.skill_cd_draft.trigger_on_skill_use,
                            "按 E 放技能立即记录",
                        )
                        .changed()
                    {
                        cd_opts_changed = true;
                    }
                    if ui
                        .checkbox(&mut self.skill_cd_draft.hide_when_zero, "冷却为 0 秒时隐藏")
                        .changed()
                    {
                        cd_opts_changed = true;
                    }
                });
                ui.add_space(6.0);
                theme::hairline_divider(ui);
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("X:");
                    ui.add(
                        egui::DragValue::new(&mut self.skill_cd_draft.px)
                            .range(0.0..=1920.0)
                            .speed(2.0),
                    );
                    ui.label("Y:");
                    ui.add(
                        egui::DragValue::new(&mut self.skill_cd_draft.py)
                            .range(0.0..=1080.0)
                            .speed(2.0),
                    );
                    ui.label("间距:");
                    ui.add(
                        egui::DragValue::new(&mut self.skill_cd_draft.gap)
                            .range(0.0..=200.0)
                            .speed(0.5),
                    );
                    ui.label("缩放:");
                    ui.add(
                        egui::DragValue::new(&mut self.skill_cd_draft.scale)
                            .range(0.4..=3.0)
                            .speed(0.05),
                    );
                    if ui.add(theme::primary_button("应用坐标/样式")).clicked() {
                        cd_opts_changed = true;
                    }
                });
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    ui.label("自定义 CD 覆盖:");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.skill_cd_draft.custom_cd_rules)
                            .hint_text("如 钟离:12,纳西妲:5")
                            .desired_width(260.0),
                    );
                    if ui.add(theme::subtle_button(ui.ctx(), "应用规则")).clicked() {
                        cd_opts_changed = true;
                    }
                });
            },
        ) {
            self.skill_cd_draft.enabled = cd_enabled;
            cd_opts_changed = true;
        }
        self.trigger_cd_expanded = cd_expanded;
        if cd_opts_changed {
            self.send_cmd(
                client,
                "更新技能 CD 配置",
                CoreCommand::SetSkillCdConfig(self.skill_cd_draft.clone()),
            );
        }

        ui.add_space(8.0);

        // 大地图点位遮罩 (MapMask)
        let mut map_enabled = self.map_mask_draft.enabled;
        let mut map_exp = self.trigger_map_expanded;
        let mut map_changed = false;
        if theme::expander_card(
            ui,
            "地图点位遮罩 (MapMask)",
            "在大地图画面实时计算视口并投射锚点、秘境与自定义标记到透明遮罩层",
            true,
            Some(&mut map_enabled),
            &mut map_exp,
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .checkbox(&mut self.map_mask_draft.show_waypoints, "显示传送锚点")
                        .changed()
                    {
                        map_changed = true;
                    }
                    if ui
                        .checkbox(&mut self.map_mask_draft.show_domains, "显示秘境图标")
                        .changed()
                    {
                        map_changed = true;
                    }
                });
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "自定义标记 JSON（可选数组：[{\"name\":\"晶蝶\",\"x\":120,\"y\":-340}]）：",
                    )
                    .size(theme::text::BODY)
                    .color(p.text_muted),
                );
                ui.add(
                    egui::TextEdit::multiline(&mut self.map_mask_draft.custom_markers_json)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                ui.add_space(4.0);
                if ui.add(theme::primary_button("应用地图遮罩设置")).clicked() {
                    map_changed = true;
                }
            },
        ) {
            self.map_mask_draft.enabled = map_enabled;
            map_changed = true;
        }
        self.trigger_map_expanded = map_exp;
        if map_changed {
            self.send_cmd(
                client,
                "更新地图遮罩",
                CoreCommand::SetMapMaskConfig(self.map_mask_draft.clone()),
            );
        }

        ui.add_space(8.0);

        // 自定义 HUD 文本/HTML 遮罩 (CustomHtmlMask)
        let mut html_enabled = self.html_mask_draft.enabled;
        let mut html_exp = self.trigger_html_expanded;
        let mut html_changed = false;
        if theme::expander_card(
            ui,
            "自定义悬浮文本遮罩 (HtmlMask)",
            "在透明置顶遮罩渲染自定义提示面板（自动剥离 HTML 标签或渲染文本）与 JS 脚本图层",
            true,
            Some(&mut html_enabled),
            &mut html_exp,
            |ui| {
                ui.horizontal(|ui| {
                    if ui
                        .checkbox(&mut self.html_mask_draft.click_through, "鼠标穿透")
                        .changed()
                    {
                        html_changed = true;
                    }
                    if ui.add(theme::primary_button("应用遮罩内容")).clicked() {
                        html_changed = true;
                    }
                });
                ui.add_space(4.0);
                ui.add(
                    egui::TextEdit::multiline(&mut self.html_mask_draft.template_text)
                        .desired_rows(3)
                        .desired_width(f32::INFINITY),
                );
            },
        ) {
            self.html_mask_draft.enabled = html_enabled;
            html_changed = true;
        }
        self.trigger_html_expanded = html_exp;
        if html_changed {
            self.send_cmd(
                client,
                "更新自定义遮罩",
                CoreCommand::SetHtmlMaskConfig(self.html_mask_draft.clone()),
            );
        }
    }

    fn render_triggers_leases(&self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        let p = theme::palette(ui.ctx());
        if snapshot.trigger_leases.is_empty() {
            theme::empty_state(
                ui,
                "当前没有活动任务触发器租约",
                "当自动战斗、自动秘境或地图追踪等任务运行时，它们动态申请的触发器租约会显示在此处。",
            );
            return;
        }
        theme::section_card(
            ui,
            &format!("活动触发器租约 ({})", snapshot.trigger_leases.len()),
            "由当前正在运行的任务持有，任务结束时自动释放",
            |ui| {
                for lease in &snapshot.trigger_leases {
                    theme::card_alt(ui, |ui| {
                        ui.horizontal(|ui| {
                            theme::badge(
                                ui,
                                &format!("#{}", lease.id),
                                p.accent_sky,
                                p.soft_tint(p.accent_sky),
                            );
                            ui.label(RichText::new(&lease.name).strong().color(p.text_primary));
                            ui.label(
                                RichText::new(lease.options.to_string())
                                    .size(theme::text::BODY)
                                    .color(p.text_secondary),
                            );
                        });
                    });
                    ui.add_space(4.0);
                }
            },
        );
    }
}
