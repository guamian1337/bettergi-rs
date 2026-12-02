#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_tasks_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let task_active = snapshot.task_state.is_task_active();

        theme::segmented_tabs(
            ui,
            &mut self.tasks_sub_tab,
            &[
                (TasksSubTab::Combat, "战斗与刷本"),
                (TasksSubTab::Daily, "日常与采集"),
                (TasksSubTab::LifeMacro, "快捷宏与生活"),
                (TasksSubTab::Growth, "角色与圣遗物"),
                (TasksSubTab::Results, "最近结果"),
            ],
        );
        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("tasks_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if snapshot.selected_window.is_none() {
                    theme::accent_card(ui, p.accent_amber, |ui| {
                        ui.label(
                            RichText::new("尚未绑定游戏窗口：请先在顶部工具栏选择目标游戏窗口。")
                                .size(theme::text::BODY)
                                .color(p.accent_amber),
                        );
                    });
                    ui.add_space(6.0);
                }

                self.render_active_task_banner(ui, client, snapshot);

                match self.tasks_sub_tab {
                    TasksSubTab::Combat => {
                        self.render_tasks_combat(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::Daily => {
                        self.render_tasks_daily(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::LifeMacro => self.render_tasks_life_macro(ui, client, task_active),
                    TasksSubTab::Growth => {
                        self.render_tasks_growth(ui, client, snapshot, task_active)
                    }
                    TasksSubTab::Results => self.render_tasks_results(ui, snapshot),
                }
            });
    }

    fn render_tasks_combat(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        task_active: bool,
    ) {
        let p = theme::palette(ui.ctx());

        // 1. 自动战斗
        theme::section_card(
            ui,
            "自动战斗 (AutoFight)",
            "自动识别队伍角色并执行对应战斗策略（支持 .txt 与 .json），支持结束检测与战后拾取",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("战斗策略:");
                    let selected_label = if self.auto_fight_strategy_draft.trim().is_empty() {
                        "自动匹配队伍策略".to_string()
                    } else {
                        self.auto_fight_strategy_draft.clone()
                    };
                    egui::ComboBox::from_id_salt("tasks_fight_strategy")
                        .width(210.0)
                        .selected_text(selected_label)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut self.auto_fight_strategy_draft,
                                String::new(),
                                "自动匹配队伍策略",
                            );
                            for name in &snapshot.fight_strategies {
                                ui.selectable_value(
                                    &mut self.auto_fight_strategy_draft,
                                    name.clone(),
                                    name,
                                );
                            }
                        });
                    if ui.add(theme::subtle_button(ui.ctx(), "刷新策略")).clicked() {
                        self.send_cmd(
                            client,
                            "刷新战斗策略",
                            CoreCommand::RefreshFightStrategies,
                        );
                    }
                    ui.add_space(6.0);
                    ui.label(RichText::new("超时(秒):").size(theme::text::BODY).color(p.text_muted));
                    ui.add(
                        egui::DragValue::new(&mut self.auto_fight_timeout_secs_draft)
                            .range(10..=1800)
                            .speed(5),
                    );
                });
                ui.add_space(6.0);
                egui::CollapsingHeader::new("高级战斗配置（结束检测 / CD跳过 / 盾奶位 / 战后拾取）")
                    .id_salt("tasks_auto_fight_advanced")
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label("强制队伍(逗号分隔):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.auto_fight_draft.team_names)
                                    .desired_width(180.0)
                                    .hint_text("留空则自动识别"),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.auto_fight_draft.finish_detect_enabled,
                                "结束检测",
                            );
                            ui.checkbox(
                                &mut self.auto_fight_draft.fast_check_enabled,
                                "快速结束检测",
                            );
                            ui.checkbox(
                                &mut self.auto_fight_draft.paimon_end_check_enabled,
                                "派蒙辅助检测",
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .checkbox(
                                    &mut self.auto_fight_draft.rotate_find_enemy_enabled,
                                    "旋转寻敌",
                                )
                                .changed()
                                && self.auto_fight_draft.rotate_find_enemy_enabled
                            {
                                self.auto_fight_draft.skip_when_enemy_visible = false;
                            }
                            if ui
                                .checkbox(
                                    &mut self.auto_fight_draft.skip_when_enemy_visible,
                                    "见血条跳过检测",
                                )
                                .changed()
                                && self.auto_fight_draft.skip_when_enemy_visible
                            {
                                self.auto_fight_draft.rotate_find_enemy_enabled = false;
                            }
                            ui.label("旋转因子:");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_fight_draft.rotary_factor)
                                    .range(1..=13),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("按CD跳过:");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.auto_fight_draft.action_scheduler_by_cd,
                                )
                                .desired_width(150.0)
                                .hint_text("例: 白术;钟离,12;"),
                            );
                            ui.label("检测延时:");
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.auto_fight_draft.check_end_delay,
                                )
                                .desired_width(120.0),
                            );
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.label("盾奶槽位(0关/1-4):");
                            ui.add(
                                egui::DragValue::new(&mut self.auto_fight_draft.guardian_slot)
                                    .range(0..=4),
                            );
                            ui.checkbox(&mut self.auto_fight_draft.guardian_hold, "盾奶长按E");
                            ui.checkbox(
                                &mut self.auto_fight_draft.guardian_combat_skip,
                                "盾奶跳过普攻",
                            );
                            ui.checkbox(&mut self.auto_fight_draft.burst_enabled, "仅大招");
                        });
                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(
                                &mut self.auto_fight_draft.kazuha_pickup_enabled,
                                "战后万叶/琴聚怪",
                            );
                            ui.checkbox(
                                &mut self.auto_fight_draft.pick_drops_after_fight_enabled,
                                "战后光柱拾取",
                            );
                            ui.label("秒:");
                            ui.add(
                                egui::DragValue::new(
                                    &mut self.auto_fight_draft.pick_drops_after_fight_secs,
                                )
                                .range(1..=60),
                            );
                            ui.label("人次阈值:");
                            ui.add(
                                egui::DragValue::new(
                                    &mut self.auto_fight_draft.battle_threshold_for_loot,
                                )
                                .range(-1..=20),
                            );
                        });
                    });
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!task_active, theme::primary_button("开始战斗"))
                        .clicked()
                    {
                        self.auto_fight_draft.strategy_name =
                            self.auto_fight_strategy_draft.clone();
                        self.auto_fight_draft.timeout_secs = self.auto_fight_timeout_secs_draft;
                        self.send_cmd(
                            client,
                            "保存自动战斗配置",
                            CoreCommand::SetAutoFightConfig(self.auto_fight_draft.clone()),
                        );
                        self.send_cmd(
                            client,
                            "开始自动战斗",
                            CoreCommand::StartAutoFight {
                                strategy: self.auto_fight_strategy_draft.clone(),
                                timeout_secs: self.auto_fight_timeout_secs_draft,
                            },
                        );
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "保存配置")).clicked() {
                        self.auto_fight_draft.strategy_name =
                            self.auto_fight_strategy_draft.clone();
                        self.auto_fight_draft.timeout_secs = self.auto_fight_timeout_secs_draft;
                        self.send_cmd(
                            client,
                            "保存自动战斗配置",
                            CoreCommand::SetAutoFightConfig(self.auto_fight_draft.clone()),
                        );
                    }
                });
            },
        );

        ui.add_space(10.0);

        // 2. 自动秘境 & 自动地脉花
        theme::responsive_columns_with(
            ui,
            760.0,
            self,
            |ui, this| {
            theme::section_card(
                ui,
                "自动秘境 (AutoDomain)",
                "自动传送到秘境门口进本、清怪、领石化古树并连续刷取",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("分类:");
                        ui.selectable_value(&mut this.domain_category_filter, None, "全部");
                        ui.selectable_value(
                            &mut this.domain_category_filter,
                            Some(DomainCategory::Bless),
                            "圣遗物",
                        );
                        ui.selectable_value(
                            &mut this.domain_category_filter,
                            Some(DomainCategory::Mastery),
                            "天赋",
                        );
                        ui.selectable_value(
                            &mut this.domain_category_filter,
                            Some(DomainCategory::Forgery),
                            "武器",
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut this.domain_search_filter)
                                .desired_width(130.0)
                                .hint_text("搜秘境/国家/掉落..."),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("秘境:");
                        let selected_entry = snapshot
                            .domain_catalog
                            .iter()
                            .find(|d| d.name == this.auto_domain_draft.domain_name);
                        let dom_label = if this.auto_domain_draft.domain_name.trim().is_empty() {
                            "原地直接开刷".to_string()
                        } else if let Some(entry) = selected_entry {
                            format!(
                                "[{}·{}] {}",
                                entry.category.label(),
                                entry.country,
                                entry.name
                            )
                        } else {
                            this.auto_domain_draft.domain_name.clone()
                        };
                        let needle = this.domain_search_filter.trim().to_ascii_lowercase();
                        egui::ComboBox::from_id_salt("tasks_auto_domain_name")
                            .width(220.0)
                            .selected_text(dom_label)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut this.auto_domain_draft.domain_name,
                                    String::new(),
                                    "原地直接开刷",
                                );
                                if !snapshot.domain_catalog.is_empty() {
                                    for entry in &snapshot.domain_catalog {
                                        if let Some(cat) = this.domain_category_filter
                                            && entry.category != cat
                                        {
                                            continue;
                                        }
                                        if !needle.is_empty() {
                                            let hit = entry
                                                .name
                                                .to_ascii_lowercase()
                                                .contains(&needle)
                                                || entry
                                                    .country
                                                    .to_ascii_lowercase()
                                                    .contains(&needle)
                                                || entry
                                                    .category
                                                    .label()
                                                    .to_ascii_lowercase()
                                                    .contains(&needle)
                                                || entry.rewards.iter().any(|r| {
                                                    r.to_ascii_lowercase().contains(&needle)
                                                });
                                            if !hit {
                                                continue;
                                            }
                                        }
                                        let rewards_desc = if entry.rewards.is_empty() {
                                            String::new()
                                        } else {
                                            format!(" — {}", entry.rewards.join(" / "))
                                        };
                                        let label = format!(
                                            "[{}·{}] {}{}",
                                            entry.category.label(),
                                            entry.country,
                                            entry.name,
                                            rewards_desc
                                        );
                                        ui.selectable_value(
                                            &mut this.auto_domain_draft.domain_name,
                                            entry.name.clone(),
                                            label,
                                        );
                                    }
                                } else {
                                    for name in &snapshot.domain_names {
                                        ui.selectable_value(
                                            &mut this.auto_domain_draft.domain_name,
                                            name.clone(),
                                            name,
                                        );
                                    }
                                }
                            });
                        ui.label("轮数(0=耗尽):");
                        ui.add(
                            egui::DragValue::new(&mut this.auto_domain_draft.rounds)
                                .range(0..=99)
                                .speed(0.2),
                        );
                    });
                    if let Some(entry) = snapshot
                        .domain_catalog
                        .iter()
                        .find(|d| d.name == this.auto_domain_draft.domain_name)
                    {
                        let desc = if entry.rewards.is_empty() {
                            format!("{} · {}", entry.country, entry.category.label())
                        } else {
                            format!(
                                "{} · {}｜掉落：{}",
                                entry.country,
                                entry.category.label(),
                                entry.rewards.join(" / ")
                            )
                        };
                        ui.label(RichText::new(desc).size(theme::text::BODY).color(p.text_muted));
                    }
                    ui.horizontal_wrapped(|ui| {
                        ui.label("队伍:");
                        ui.add(
                            egui::TextEdit::singleline(&mut this.auto_domain_draft.party_name)
                                .desired_width(105.0)
                                .hint_text("留空不切队"),
                        );
                        ui.label("周日奖励:");
                        egui::ComboBox::from_id_salt("tasks_auto_domain_sunday")
                            .width(64.0)
                            .selected_text(
                                if this.auto_domain_draft.sunday_selected_value.is_empty() {
                                    "默认"
                                } else {
                                    &this.auto_domain_draft.sunday_selected_value
                                },
                            )
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut this.auto_domain_draft.sunday_selected_value,
                                    String::new(),
                                    "默认",
                                );
                                for v in ["1", "2", "3"] {
                                    ui.selectable_value(
                                        &mut this.auto_domain_draft.sunday_selected_value,
                                        v.to_string(),
                                        format!("第 {v} 项"),
                                    );
                                }
                            });
                    });
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .checkbox(&mut this.auto_domain_draft.prefer_condensed, "优先浓缩")
                            .changed()
                        {
                            this.auto_domain_draft.resin_priority_list =
                                if this.auto_domain_draft.prefer_condensed {
                                    vec!["浓缩树脂".to_string(), "原粹树脂".to_string()]
                                } else {
                                    vec!["原粹树脂".to_string(), "浓缩树脂".to_string()]
                                };
                        }
                        ui.checkbox(
                            &mut this.auto_domain_draft.use_transient_resin,
                            "须臾树脂",
                        );
                        ui.checkbox(&mut this.auto_domain_draft.use_fragile_resin, "脆弱树脂");
                        ui.label("策略:");
                        egui::ComboBox::from_id_salt("tasks_auto_domain_strat")
                            .width(120.0)
                            .selected_text(if this.auto_domain_draft.strategy.is_empty() {
                                "自动匹配队伍"
                            } else {
                                &this.auto_domain_draft.strategy
                            })
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut this.auto_domain_draft.strategy,
                                    String::new(),
                                    "自动匹配队伍",
                                );
                                for s in &snapshot.fight_strategies {
                                    ui.selectable_value(
                                        &mut this.auto_domain_draft.strategy,
                                        s.clone(),
                                        s,
                                    );
                                }
                            });
                    });
                    egui::CollapsingHeader::new("高级秘境配置（寻树 / 重试 / 战后分解）")
                        .id_salt("tasks_auto_domain_advanced")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label("战后延时(ms):");
                                ui.add(
                                    egui::DragValue::new(
                                        &mut this.auto_domain_draft.fight_end_delay_ms,
                                    )
                                    .range(500..=15000)
                                    .speed(100),
                                );
                                ui.checkbox(
                                    &mut this.auto_domain_draft.short_movement,
                                    "低配短步寻树",
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label("左右试探次数:");
                                ui.add(
                                    egui::DragValue::new(
                                        &mut this.auto_domain_draft.left_right_move_times,
                                    )
                                    .range(0..=6),
                                );
                                ui.label("战败重试次数:");
                                ui.add(
                                    egui::DragValue::new(
                                        &mut this.auto_domain_draft.revive_retry_count,
                                    )
                                    .range(0..=10),
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.checkbox(
                                    &mut this.auto_domain_draft.auto_salvage,
                                    "战后自动分解圣遗物",
                                );
                                ui.label("最高星级:");
                                ui.add(
                                    egui::DragValue::new(
                                        &mut this.auto_domain_draft.salvage_max_star,
                                    )
                                    .range(1..=4),
                                );
                            });
                        });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始自动秘境"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "启动自动秘境",
                                CoreCommand::StartAutoDomain(this.auto_domain_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存配置")).clicked() {
                            this.send_cmd(
                                client,
                                "保存自动秘境配置",
                                CoreCommand::SetAutoDomainConfig(this.auto_domain_draft.clone()),
                            );
                        }
                    });
                },
            );
            },
            |ui, this| {
            theme::section_card(
                ui,
                "自动地脉花 (AutoLeyLine)",
                "按国家与花型自动跑地脉路线、清怪开树领取奖励",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("国家:");
                        egui::ComboBox::from_id_salt("tasks_leyline_country")
                            .width(95.0)
                            .selected_text(&this.auto_ley_line_draft.country)
                            .show_ui(ui, |ui| {
                                for c in [
                                    "蒙德",
                                    "璃月",
                                    "稻妻",
                                    "须弥",
                                    "枫丹",
                                    "纳塔",
                                    "挪德卡莱",
                                ] {
                                    ui.selectable_value(
                                        &mut this.auto_ley_line_draft.country,
                                        c.to_string(),
                                        c,
                                    );
                                }
                            });
                        ui.label("类型:");
                        egui::ComboBox::from_id_salt("tasks_leyline_type")
                            .width(105.0)
                            .selected_text(&this.auto_ley_line_draft.ley_line_type)
                            .show_ui(ui, |ui| {
                                for t in ["启示之花", "藏金之花"] {
                                    ui.selectable_value(
                                        &mut this.auto_ley_line_draft.ley_line_type,
                                        t.to_string(),
                                        t,
                                    );
                                }
                            });
                        ui.label("次数:");
                        ui.add(
                            egui::DragValue::new(&mut this.auto_ley_line_draft.count)
                                .range(1..=40)
                                .speed(0.2),
                        );
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(
                            &mut this.auto_ley_line_draft.prefer_condensed,
                            "优先浓缩树脂",
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始地脉花"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "启动自动地脉花",
                                CoreCommand::StartAutoLeyLineOutcrop(
                                    this.auto_ley_line_draft.clone(),
                                ),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存配置")).clicked() {
                            this.send_cmd(
                                client,
                                "保存地脉花配置",
                                CoreCommand::SetAutoLeyLineConfig(this.auto_ley_line_draft.clone()),
                            );
                        }
                    });
                },
            );
            },
        );

        ui.add_space(10.0);

        // 3. 自动首领讨伐 & 幽境危战
        theme::responsive_columns_with(
            ui,
            760.0,
            self,
            |ui, this| {
            theme::section_card(
                ui,
                "自动首领讨伐 (AutoBoss)",
                "自动传送并循环挑战世界首领 Boss",
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label("地区:");
                        egui::ComboBox::from_id_salt("boss_country_combo")
                            .width(88.0)
                            .selected_text(&this.auto_boss_draft.country)
                            .show_ui(ui, |ui| {
                                for (c, bosses) in BOSS_GROUPS {
                                    if ui
                                        .selectable_label(this.auto_boss_draft.country == *c, *c)
                                        .clicked()
                                    {
                                        this.auto_boss_draft.country = (*c).to_string();
                                        if let Some(first) = bosses.first() {
                                            this.auto_boss_draft.boss_name = (*first).to_string();
                                        }
                                    }
                                }
                            });
                        ui.label("Boss:");
                        let bosses = BOSS_GROUPS
                            .iter()
                            .find(|(c, _)| *c == this.auto_boss_draft.country)
                            .map(|(_, b)| *b)
                            .unwrap_or(BOSS_GROUPS[0].1);
                        egui::ComboBox::from_id_salt("boss_name_combo")
                            .width(145.0)
                            .selected_text(&this.auto_boss_draft.boss_name)
                            .show_ui(ui, |ui| {
                                for b in bosses {
                                    if ui
                                        .selectable_label(this.auto_boss_draft.boss_name == *b, *b)
                                        .clicked()
                                    {
                                        this.auto_boss_draft.boss_name = (*b).to_string();
                                    }
                                }
                            });
                    });
                    ui.horizontal(|ui| {
                        ui.checkbox(&mut this.auto_boss_draft.specify_run_count, "限次数");
                        ui.add(
                            egui::DragValue::new(&mut this.auto_boss_draft.rounds)
                                .range(1..=40)
                                .speed(0.5),
                        );
                        ui.checkbox(
                            &mut this.auto_boss_draft.return_to_statue_after_each,
                            "回神像等待",
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始讨伐"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "启动首领讨伐",
                                CoreCommand::StartAutoBoss(this.auto_boss_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存")).clicked() {
                            this.send_cmd(
                                client,
                                "保存首领配置",
                                CoreCommand::SetAutoBossConfig(this.auto_boss_draft.clone()),
                            );
                        }
                    });
                },
            );
            },
            |ui, this| {
            theme::section_card(
                ui,
                "幽境危战 (AutoStygian)",
                "自动循环挑战幽境危战并领取奖励",
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label("轮数:");
                        ui.add(
                            egui::DragValue::new(&mut this.auto_stygian_draft.rounds)
                                .range(1..=30)
                                .speed(0.5),
                        );
                        ui.checkbox(
                            &mut this.auto_stygian_draft.prefer_condensed,
                            "优先浓缩树脂",
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label("战斗策略:");
                        egui::ComboBox::from_id_salt("stygian_strat_combo")
                            .width(160.0)
                            .selected_text(if this.auto_stygian_draft.strategy.is_empty() {
                                "自动默认策略"
                            } else {
                                &this.auto_stygian_draft.strategy
                            })
                            .show_ui(ui, |ui| {
                                if ui
                                    .selectable_label(
                                        this.auto_stygian_draft.strategy.is_empty(),
                                        "自动默认策略",
                                    )
                                    .clicked()
                                {
                                    this.auto_stygian_draft.strategy.clear();
                                }
                                for s in &snapshot.fight_strategies {
                                    if ui
                                        .selectable_label(
                                            this.auto_stygian_draft.strategy == *s,
                                            s,
                                        )
                                        .clicked()
                                    {
                                        this.auto_stygian_draft.strategy = s.clone();
                                    }
                                }
                            });
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始幽境危战"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "启动幽境危战",
                                CoreCommand::StartAutoStygian(this.auto_stygian_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存")).clicked() {
                            this.send_cmd(
                                client,
                                "保存幽境危战配置",
                                CoreCommand::SetAutoStygianConfig(this.auto_stygian_draft.clone()),
                            );
                        }
                    });
                },
            );
            },
        );
    }

    fn render_tasks_daily(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        task_active: bool,
    ) {
        let p = theme::palette(ui.ctx());
        theme::responsive_columns_with(
            ui,
            760.0,
            self,
            |ui, this| {
            theme::section_card(
                ui,
                "一键领取奖励",
                "从上到下自动点击当前界面中的可领取图标",
                |ui| {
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
                            this.send_cmd(
                                client,
                                "领取当前页",
                                CoreCommand::ClaimCurrentPageRewards,
                            );
                        }
                        if ui
                            .add_enabled(
                                !task_active,
                                theme::subtle_button(ui.ctx(), "持续领取可见页"),
                            )
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "持续领取可见页",
                                CoreCommand::ClaimVisiblePageRewards,
                            );
                        }
                    });
                },
            );
            ui.add_space(8.0);

            theme::section_card(
                ui,
                "自动烹饪",
                "手动开始烹饪后，自动识别最佳熟度条并按空格",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始烹饪"))
                            .clicked()
                        {
                            this.send_cmd(client, "开始烹饪", CoreCommand::StartAutoCook);
                        }
                        let mut stop_on_recover = this.auto_cook_stop_on_recover_draft;
                        if ui
                            .add_enabled(
                                !task_active,
                                egui::Checkbox::new(
                                    &mut stop_on_recover,
                                    "再次烹饪按钮出现后结束",
                                ),
                            )
                            .changed()
                        {
                            this.auto_cook_stop_on_recover_draft = stop_on_recover;
                            this.send_cmd(
                                client,
                                "烹饪结束条件",
                                CoreCommand::SetAutoCookStopOnRecover(stop_on_recover),
                            );
                        }
                    });
                },
            );
            ui.add_space(8.0);

            theme::section_card(
                ui,
                "自动砍树（王树瑞佑）",
                "检测到已装备王树瑞佑后按 Z，可选重登刷新",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始砍树"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "自动砍树",
                                CoreCommand::StartAutoWood {
                                    verify_gain: this.auto_wood_verify_gain,
                                },
                            );
                        }
                        let mut verify_gain = this.auto_wood_verify_gain;
                        if ui
                            .add_enabled(
                                !task_active,
                                egui::Checkbox::new(&mut verify_gain, "验证收益后重登刷新"),
                            )
                            .changed()
                        {
                            this.auto_wood_verify_gain = verify_gain;
                        }
                    });
                },
            );
            ui.add_space(8.0);

            theme::section_card(
                ui,
                "自动钓鱼（单竿 / 连续抛竿）",
                "单次适合手动抛竿后接管；连续钓鱼支持自动长按抛竿并循环多条鱼",
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("单次钓鱼"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "自动钓鱼",
                                CoreCommand::StartFishing {
                                    dry_run: this.fishing_dry_run_draft,
                                },
                            );
                        }
                        if ui
                            .add_enabled(
                                !task_active,
                                theme::subtle_button(ui.ctx(), "连续自动钓鱼"),
                            )
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "连续自动钓鱼",
                                CoreCommand::StartContinuousFishing {
                                    dry_run: this.fishing_dry_run_draft,
                                },
                            );
                        }
                        let mut dry_run = this.fishing_dry_run_draft;
                        if ui
                            .add_enabled(
                                !task_active,
                                egui::Checkbox::new(&mut dry_run, "预演（不发按键）"),
                            )
                            .changed()
                        {
                            this.fishing_dry_run_draft = dry_run;
                            this.send_cmd(
                                client,
                                "钓鱼预演",
                                CoreCommand::SetFishingDryRun(dry_run),
                            );
                        }
                    });
                },
            );
            },
            |ui, this| {
            // 右列
            theme::section_card(
                ui,
                "一键探索派遣",
                "打开派遣界面后，自动点击「全部领取」并「再次派遣」",
                |ui| {
                    if ui
                        .add_enabled(!task_active, theme::primary_button("一键派遣"))
                        .on_hover_text("最多各点击一次，窗口失焦或取消时立即停止")
                        .clicked()
                    {
                        this.send_cmd(
                            client,
                            "一键派遣",
                            CoreCommand::StartOneKeyExpedition,
                        );
                    }
                },
            );
            ui.add_space(8.0);

            theme::section_card(
                ui,
                "自动开箱",
                "开启当前视野中的单个宝箱，失焦或切菜单立即停止",
                |ui| {
                    if ui
                        .add_enabled(!task_active, theme::primary_button("开启当前目标"))
                        .clicked()
                    {
                        this.send_cmd(client, "自动开箱", CoreCommand::OpenCurrentChest);
                    }
                },
            );
            ui.add_space(8.0);

            theme::section_card(
                ui,
                "自动采矿（莉奈娅）",
                "需切换角色莉奈娅；瞄准开元素视野并自动锁定矿石挖掘",
                |ui| {
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始采矿"))
                            .clicked()
                        {
                            this.send_cmd(client, "自动采矿", CoreCommand::StartMining);
                        }
                        if ui
                            .add_enabled(
                                !task_active,
                                theme::subtle_button(ui.ctx(), "只读探测目标"),
                            )
                            .on_hover_text("只识别矿石坐标，不移动鼠标也不发送按键")
                            .clicked()
                        {
                            this.send_cmd(client, "采矿只读探测", CoreCommand::ProbeMining);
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
                            .size(theme::text::BODY)
                            .color(p.accent_sky),
                        );
                        if let Some(text) = &snapshot.cv_debug.ocr_text {
                            ui.label(RichText::new(text).monospace().size(theme::text::BODY));
                        }
                    }
                },
            );
            },
        );
    }

    fn render_tasks_life_macro(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        task_active: bool,
    ) {
        theme::section_card(
            ui,
            "快捷生活辅助与操作宏",
            "常用界面快捷自动化与操作宏参数",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .add_enabled(!task_active, theme::primary_button("一键进出尘歌壶"))
                        .clicked()
                    {
                        self.send_cmd(
                            client,
                            "一键进出尘歌壶",
                            CoreCommand::StartQuickSereniteaPot,
                        );
                    }
                    if ui
                        .add_enabled(!task_active, theme::subtle_button(ui.ctx(), "快速购买/买空"))
                        .clicked()
                    {
                        self.send_cmd(client, "快速购买", CoreCommand::StartQuickBuy);
                    }
                    if ui
                        .add_enabled(!task_active, theme::subtle_button(ui.ctx(), "快速锻造领取"))
                        .clicked()
                    {
                        self.send_cmd(client, "快速锻造", CoreCommand::StartQuickForge);
                    }
                    if ui
                        .add_enabled(!task_active, theme::subtle_button(ui.ctx(), "圣遗物快捷强化"))
                        .clicked()
                    {
                        self.send_cmd(
                            client,
                            "圣遗物快捷强化",
                            CoreCommand::RunQuickEnhanceArtifact,
                        );
                    }
                    if ui
                        .add_enabled(!task_active, theme::subtle_button(ui.ctx(), "一键转身"))
                        .clicked()
                    {
                        self.send_cmd(client, "一键转身", CoreCommand::RunTurnAroundMacro);
                    }
                });
                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("强化等待(ms):");
                    let d_resp = ui.add(
                        egui::DragValue::new(&mut self.macro_cfg_draft.enhance_wait_delay_ms)
                            .range(0..=2000)
                            .speed(10),
                    );
                    ui.label("转身偏移(dx):");
                    let t_resp = ui.add(
                        egui::DragValue::new(&mut self.macro_cfg_draft.turn_around_mouse_dx)
                            .range(-2000..=2000)
                            .speed(10),
                    );
                    if d_resp.drag_stopped()
                        || t_resp.drag_stopped()
                        || ui.add(theme::primary_button("保存宏参数")).clicked()
                    {
                        self.send_cmd(
                            client,
                            "保存宏参数",
                            CoreCommand::SetMacroConfig(self.macro_cfg_draft.clone()),
                        );
                    }
                });
            },
        );

        ui.add_space(10.0);

        theme::responsive_columns_with(
            ui,
            760.0,
            self,
            |ui, this| {
            theme::section_card(
                ui,
                "自动音游 (AutoMusicGame)",
                "检测 6 轨音符按键区域（A/S/D/J/K/L）蓝色通道实现点按/长按",
                |ui| {
                    ui.horizontal(|ui| {
                        ui.label("最短按住(ms):");
                        ui.add(
                            egui::DragValue::new(&mut this.auto_music_draft.hold_min_ms)
                                .range(40..=300)
                                .speed(5),
                        );
                    });
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("启动自动演奏"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "启动自动音游",
                                CoreCommand::StartAutoMusicGame(this.auto_music_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存参数")).clicked() {
                            this.send_cmd(
                                client,
                                "保存音游配置",
                                CoreCommand::SetAutoMusicGameConfig(this.auto_music_draft.clone()),
                            );
                        }
                    });
                },
            );
            },
            |ui, this| {
            theme::section_card(
                ui,
                "批量使用兑换码 (UseRedeemCode)",
                "自动在设置-账户兑换页面逐条输入并兑换礼包码",
                |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut this.redeem_codes_draft.codes_text)
                            .hint_text("每行或逗号分隔输入多个兑换码，如 GENSHINGIFT")
                            .desired_rows(3)
                            .desired_width(f32::INFINITY),
                    );
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(!task_active, theme::primary_button("开始批量兑换"))
                            .clicked()
                        {
                            this.send_cmd(
                                client,
                                "使用兑换码",
                                CoreCommand::StartUseRedeemCode(this.redeem_codes_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "保存列表")).clicked() {
                            this.send_cmd(
                                client,
                                "保存兑换码",
                                CoreCommand::SetUseRedeemCodeConfig(
                                    this.redeem_codes_draft.clone(),
                                ),
                            );
                        }
                    });
                },
            );
            },
        );
    }

    fn render_tasks_growth(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        task_active: bool,
    ) {
        let p = theme::palette(ui.ctx());

        theme::section_card(
            ui,
            "圣遗物分解（预览与执行）",
            "支持只读统计预览，或按 1~4 星上限自动快速选择并点击分解",
            |ui| {
                ui.horizontal_wrapped(|ui| {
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
                    ui.add_space(6.0);
                    ui.label("最高星级:");
                    for star in 1..=4u8 {
                        if ui
                            .selectable_label(
                                self.macro_cfg_draft.salvage_max_star == star,
                                format!("{star} 星"),
                            )
                            .clicked()
                        {
                            self.macro_cfg_draft.salvage_max_star = star;
                            self.send_cmd(
                                client,
                                "保存分解星级",
                                CoreCommand::SetMacroConfig(self.macro_cfg_draft.clone()),
                            );
                        }
                    }
                    ui.add_space(6.0);
                    if ui
                        .add_enabled(!task_active, theme::danger_button("执行自动分解"))
                        .clicked()
                    {
                        self.send_cmd(
                            client,
                            "执行圣遗物分解",
                            CoreCommand::StartArtifactSalvageExecute {
                                max_star: self.macro_cfg_draft.salvage_max_star.clamp(1, 4),
                            },
                        );
                    }
                });
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "角色养成识别与每日刷本规划",
            "打开游戏角色属性/武器/天赋界面后点击识别，汇总属性、武器与天赋信息",
            |ui| {
                if ui
                    .add_enabled(!task_active, theme::primary_button("识别当前角色面板"))
                    .clicked()
                {
                    self.send_cmd(
                        client,
                        "识别角色养成信息",
                        CoreCommand::ProbeCharacterProfile,
                    );
                }
                ui.add_space(6.0);
                if let Some(profile) = &snapshot.last_character_profile {
                    ui.label(
                        RichText::new(&profile.summary)
                            .size(theme::text::UI)
                            .color(p.text_secondary),
                    );
                } else {
                    ui.label(
                        RichText::new("秘境与周本刷取可直接在一键一条龙中编排。")
                            .size(theme::text::BODY)
                            .color(p.text_muted),
                    );
                }
            },
        );

        if let Some(preview) = &snapshot.last_salvage_preview_report {
            ui.add_space(10.0);
            self.render_salvage_preview_report(ui, preview);
        }
    }

    fn render_tasks_results(&self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        if snapshot.last_task_report.is_none() && snapshot.last_salvage_preview_report.is_none() {
            theme::empty_state(
                ui,
                "暂无最近任务执行报告",
                "运行任意独立任务或圣遗物分解预览后，详细结果与耗时统计会显示在此处。",
            );
            return;
        }
        if let Some(report) = &snapshot.last_task_report {
            self.render_last_task_report(ui, report);
        }
        if let Some(preview) = &snapshot.last_salvage_preview_report {
            ui.add_space(10.0);
            self.render_salvage_preview_report(ui, preview);
        }
    }

    pub(crate) fn render_last_task_report(&self, ui: &mut egui::Ui, report: &bgi_control::TaskReport) {
        let p = theme::palette(ui.ctx());
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                theme::card_title(ui, "最近任务结果");
                theme::badge(
                    ui,
                    &format!("{:?}", report.outcome),
                    p.accent_sky,
                    p.soft_tint(p.accent_sky),
                );
                ui.label(
                    RichText::new(format!(
                        "「{}」· 完成 {} 轮 · {} ms · 阶段 {}",
                        report.task_name, report.runs_completed, report.elapsed_ms, report.stage
                    ))
                    .size(theme::text::UI)
                    .color(p.text_secondary),
                );
            });
            if let Some(index) = report.current_index {
                ui.label(
                    RichText::new(format!("停止/失败点位: {}/{}", index, report.total_points))
                        .size(theme::text::BODY)
                        .color(p.text_muted),
                );
            }
            if let Some(failure) = &report.failure {
                ui.label(
                    RichText::new(failure)
                        .size(theme::text::UI)
                        .color(p.error_text()),
                );
            }
        });
    }

    pub(crate) fn render_salvage_preview_report(
        &self,
        ui: &mut egui::Ui,
        preview: &bgi_control::SalvagePreviewReport,
    ) {
        let p = theme::palette(ui.ctx());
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
                .size(theme::text::BODY)
                .color(p.text_secondary),
            );
            if let Some(failure) = &preview.failure {
                ui.label(RichText::new(failure).color(p.error_text()));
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
                                .size(theme::text::BODY),
                            );
                        }
                    });
            }
        });
    }
}
