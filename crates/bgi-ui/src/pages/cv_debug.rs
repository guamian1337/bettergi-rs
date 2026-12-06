#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_cv_debug_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let metrics = &snapshot.runtime_metrics;
        let cap_ms = metrics.capture.total_ms / metrics.capture.samples.max(1) as f32;
        let rec_ms = metrics.recognition.total_ms / metrics.recognition.samples.max(1) as f32;
        let dec_ms = metrics.decision.total_ms / metrics.decision.samples.max(1) as f32;
        let inp_ms = metrics.input.total_ms / metrics.input.samples.max(1) as f32;

        egui::ScrollArea::vertical()
            .id_salt("cv_debug_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if ui.available_width() >= 760.0 {
                    ui.columns(4, |cols| {
                        theme::metric_tile(
                            &mut cols[0],
                            "调度提交 / 完成",
                            &format!("{} / {}", metrics.submitted, metrics.completed),
                            &format!("丢弃 {} 帧", metrics.dropped),
                            p.accent_blue,
                        );
                        theme::metric_tile(
                            &mut cols[1],
                            "调度准点率",
                            &format!("{:.1}%", metrics.deadline_hit_rate * 100.0),
                            "实时触发器帧周期",
                            p.accent_green,
                        );
                        theme::metric_tile(
                            &mut cols[2],
                            "抓图 / 识别均值",
                            &format!("{cap_ms:.2} / {rec_ms:.2} ms"),
                            "Capture + CV/OCR",
                            p.accent_sky,
                        );
                        theme::metric_tile(
                            &mut cols[3],
                            "决策 / 输入均值",
                            &format!("{dec_ms:.2} / {inp_ms:.2} ms"),
                            "Decision + Input",
                            p.accent_purple,
                        );
                    });
                } else {
                    ui.columns(2, |cols| {
                        theme::metric_tile(
                            &mut cols[0],
                            "调度提交 / 完成",
                            &format!("{} / {}", metrics.submitted, metrics.completed),
                            &format!("丢弃 {} 帧", metrics.dropped),
                            p.accent_blue,
                        );
                        theme::metric_tile(
                            &mut cols[1],
                            "调度准点率",
                            &format!("{:.1}%", metrics.deadline_hit_rate * 100.0),
                            "实时触发器帧周期",
                            p.accent_green,
                        );
                    });
                    ui.add_space(6.0);
                    ui.columns(2, |cols| {
                        theme::metric_tile(
                            &mut cols[0],
                            "抓图 / 识别均值",
                            &format!("{cap_ms:.2} / {rec_ms:.2} ms"),
                            "Capture + CV/OCR",
                            p.accent_sky,
                        );
                        theme::metric_tile(
                            &mut cols[1],
                            "决策 / 输入均值",
                            &format!("{dec_ms:.2} / {inp_ms:.2} ms"),
                            "Decision + Input",
                            p.accent_purple,
                        );
                    });
                }

                ui.add_space(8.0);
                theme::section_card(
                    ui,
                    "快速识别测试",
                    "绑定游戏窗口后可立即对当前帧执行定位、OCR 与只读 UI 探测",
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if ui.add(theme::primary_button("小地图定位 + 朝向")).clicked() {
                                self.send_cmd(client, "小地图定位", CoreCommand::ProbeMiniMapCv);
                            }
                            if ui.add(theme::primary_button("大地图 SIFT 定位")).clicked() {
                                self.send_cmd(
                                    client,
                                    "大地图 SIFT 定位",
                                    CoreCommand::ProbeBigMapSift,
                                );
                            }
                            if ui.add(theme::primary_button("全屏 PaddleOCR")).clicked() {
                                self.send_cmd(client, "PaddleOCR 识别", CoreCommand::ProbeOcrScreen);
                            }
                        });
                        ui.add_space(8.0);
                        theme::hairline_divider(ui);
                        ui.add_space(8.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("只读界面测试:").color(p.text_secondary));
                            if ui
                                .add(theme::subtle_button(ui.ctx(), "武器详情"))
                                .on_hover_text("停留在武器详情页测试：仅识别名称与等级，不点击")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "武器详情只读识别",
                                    CoreCommand::ProbeWeaponDetails,
                                );
                            }
                            if ui
                                .add(theme::subtle_button(ui.ctx(), "天赋详情"))
                                .on_hover_text("停留在天赋详情页测试：仅识别名称、类型与等级，不点击")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "天赋详情只读识别",
                                    CoreCommand::ProbeTalentDetails,
                                );
                            }
                            if ui
                                .add(theme::subtle_button(ui.ctx(), "角色属性等级"))
                                .on_hover_text("停留在角色属性页测试：仅识别当前与上限等级，不点击")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "角色属性等级只读识别",
                                    CoreCommand::ProbeCharacterAttributes,
                                );
                            }
                            if ui
                                .add(theme::subtle_button(ui.ctx(), "奖励结果页卡片"))
                                .on_hover_text("停留在 1920x1080 奖励结果页测试卡片名称与数量")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "奖励结果页卡片只读识别",
                                    CoreCommand::ProbeRewardResultCards,
                                );
                            }
                            if ui
                                .add(theme::subtle_button(ui.ctx(), "派遣页面状态"))
                                .on_hover_text("停留在派遣页面测试识别全部领取或再次派遣状态")
                                .clicked()
                            {
                                self.send_cmd(
                                    client,
                                    "派遣页面状态只读识别",
                                    CoreCommand::ProbeExpeditionStatus,
                                );
                            }
                        });
                    },
                );

                ui.add_space(10.0);

                theme::section_card(
                    ui,
                    "识别输出详情",
                    "展示最近一次探测返回的坐标、朝向与 OCR 文本结果",
                    |ui| {
                        let dbg = &snapshot.cv_debug;
                        if dbg.updated_seq == 0 {
                            ui.label(
                                RichText::new("尚未执行识别测试。请绑定窗口后点击上方测试按钮。")
                                    .color(p.text_muted),
                            );
                        } else {
                            ui.label(
                                RichText::new(format!(
                                    "结果 #{} [{}] · 耗时 {:.2} ms",
                                    dbg.updated_seq,
                                    dbg.source_label,
                                    dbg.elapsed_ms.unwrap_or(0.0)
                                ))
                                .strong()
                                .color(p.accent_sky),
                            );
                            ui.add_space(6.0);
                            egui::Grid::new("cv_dbg_grid")
                                .striped(true)
                                .spacing([20.0, 6.0])
                                .show(ui, |ui| {
                                    ui.label("世界坐标 (X, Y):");
                                    let coord_str = match (dbg.game_x, dbg.game_y) {
                                        (Some(x), Some(y)) => format!("({x:.2}, {y:.2})"),
                                        _ => "未匹配".to_string(),
                                    };
                                    ui.label(RichText::new(coord_str).monospace());
                                    ui.end_row();

                                    ui.label("匹配置信度 / 层级:");
                                    ui.label(format!(
                                        "{:.4} / Floor {:?}",
                                        dbg.match_confidence.unwrap_or(0.0),
                                        dbg.floor
                                    ));
                                    ui.end_row();

                                    ui.label("摄像机朝向:");
                                    let cam_str = match (dbg.camera_angle, dbg.camera_confidence) {
                                        (Some(a), Some(c)) => format!("{a:.1}° (conf={c:.3})"),
                                        _ => "-".to_string(),
                                    };
                                    ui.label(RichText::new(cam_str).monospace());
                                    ui.end_row();

                                    ui.label("角色箭头朝向:");
                                    ui.label(
                                        dbg.character_angle
                                            .map(|a| format!("{a}°"))
                                            .unwrap_or_else(|| "-".to_string()),
                                    );
                                    ui.end_row();
                                });

                            if let Some(text) = &dbg.ocr_text {
                                ui.add_space(6.0);
                                ui.label(RichText::new("OCR 文本输出:").strong());
                                egui::ScrollArea::vertical()
                                    .max_height(220.0)
                                    .show(ui, |ui| {
                                        ui.label(RichText::new(text).monospace().size(theme::text::BODY));
                                    });
                            }
                        }
                    },
                );

                ui.add_space(10.0);
                theme::card(ui, |ui| {
                    egui::CollapsingHeader::new(format!(
                        "当前任务触发器租约 ({})",
                        snapshot.trigger_leases.len()
                    ))
                    .default_open(false)
                    .show(ui, |ui| {
                        if snapshot.trigger_leases.is_empty() {
                            ui.label(
                                RichText::new("当前没有活动租约。").color(p.text_muted),
                            );
                        } else {
                            for lease in &snapshot.trigger_leases {
                                ui.label(format!(
                                    "#{} {} · {}",
                                    lease.id, lease.name, lease.options
                                ));
                            }
                        }
                    });
                });
            });
    }
}
