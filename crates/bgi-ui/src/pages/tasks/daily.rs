#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(super) fn render_tasks_daily(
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

}
