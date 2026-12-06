#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(super) fn render_tasks_life_macro(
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

    pub(super) fn render_tasks_growth(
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

}
