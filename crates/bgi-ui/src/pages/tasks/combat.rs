#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(super) fn render_tasks_combat(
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

}
