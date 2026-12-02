#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_capture_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        theme::segmented_tabs(
            ui,
            &mut self.capture_sub_tab,
            &[
                (CaptureSubTab::Preview, "画面捕获与预览"),
                (CaptureSubTab::CvDebug, "视觉与 OCR 调试"),
            ],
        );
        ui.add_space(6.0);
        if self.capture_sub_tab == CaptureSubTab::CvDebug {
            self.render_cv_debug_tab(ui, client, snapshot);
            return;
        }
        let p = theme::palette(ui.ctx());

        egui::ScrollArea::vertical()
            .id_salt("capture_preview_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("目标窗口:").strong());
                        let picker_w = (ui.available_width() * 0.45).clamp(130.0, 260.0);
                        self.render_window_picker(
                            ui,
                            client,
                            snapshot,
                            picker_w,
                            "capture_window_selector",
                        );

                        ui.separator();
                        ui.label(RichText::new("模式:").strong());
                        for mode in [
                            CaptureMode::BitBlt,
                            CaptureMode::Wgc,
                            CaptureMode::DwmSharedSurface,
                        ] {
                            let checked = snapshot.config.capture_mode == mode;
                            if ui.selectable_label(checked, mode.label()).clicked() {
                                self.send_cmd(
                                    client,
                                    "切换截图模式",
                                    CoreCommand::SetCaptureMode(mode),
                                );
                            }
                        }
                    });

                    ui.add_space(5.0);
                    theme::hairline_divider(ui);
                    ui.add_space(5.0);

                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(theme::subtle_button(ui.ctx(), "单帧抓图测试"))
                            .clicked()
                        {
                            self.send_cmd(client, "单帧抓图", CoreCommand::CaptureSingleFrame);
                        }
                        let preview_label = if snapshot.preview_enabled {
                            "停止实时预览"
                        } else {
                            "开启实时预览"
                        };
                        let preview_btn = if snapshot.preview_enabled {
                            theme::danger_button(preview_label)
                        } else {
                            theme::primary_button(preview_label)
                        };
                        if ui.add(preview_btn).clicked() {
                            self.send_cmd(
                                client,
                                "切换抓图",
                                CoreCommand::SetPreviewEnabled(!snapshot.preview_enabled),
                            );
                        }

                        let mut no_render = snapshot.config.capture_only_no_render;
                        if ui
                            .checkbox(&mut no_render, "仅后台抓图（不渲染预览）")
                            .on_hover_text(
                                "开启后只执行抓图与计数统计，跳过纹理上传以测试纯抓图性能",
                            )
                            .changed()
                        {
                            self.send_cmd(
                                client,
                                "只捕获不渲染",
                                CoreCommand::SetCaptureNoRender(no_render),
                            );
                        }

                        ui.separator();
                        ui.label("预览 FPS:");
                        let resp = ui.add(egui::Slider::new(&mut self.fps_draft, 1..=60));
                        if !resp.dragged() && !resp.has_focus() {
                            self.fps_draft = self.fps_draft.clamp(1, 60);
                        }
                        let target_fps = self.fps_draft.clamp(1, 60) as u32;
                        if target_fps != snapshot.config.preview_fps
                            && (resp.changed() || resp.drag_stopped() || resp.lost_focus())
                        {
                            self.send_cmd(
                                client,
                                "设置抓图 FPS",
                                CoreCommand::SetPreviewFps(target_fps),
                            );
                        }
                    });
                });

                ui.add_space(8.0);

                theme::card(ui, |ui| {
                    if snapshot.config.capture_only_no_render {
                        let st = &snapshot.capture_stats;
                        ui.label(
                            RichText::new(format!(
                                "仅抓图不渲染模式 | 累计 {} 帧 | 实测 {:.1} FPS | 分辨率 {}x{} | 耗时 {:.2} ms",
                                st.captured_frames,
                                st.measured_fps,
                                st.source_width,
                                st.source_height,
                                st.last_capture_ms,
                            ))
                            .color(p.accent_sky),
                        );
                    } else if let Some(frame) = client.latest_preview() {
                        ui.horizontal_wrapped(|ui| {
                            theme::badge(
                                ui,
                                &format!("帧 #{}", frame.seq),
                                p.accent_sky,
                                p.soft_tint(p.accent_sky),
                            );
                            theme::badge(
                                ui,
                                &format!(
                                    "实测 {:.1} / 目标 {} FPS",
                                    snapshot.capture_stats.measured_fps, snapshot.config.preview_fps
                                ),
                                p.accent_green,
                                p.soft_tint(p.accent_green),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "原图 {}x{} -> 预览 {}x{} · 耗时 {:.2} ms",
                                    frame.source_width,
                                    frame.source_height,
                                    frame.width,
                                    frame.height,
                                    frame.capture_ms
                                ))
                                .size(12.0)
                                .color(p.text_secondary),
                            );
                        });
                        ui.add_space(6.0);
                        if let Some(tex) = &self.preview_texture {
                            let avail = ui.available_size();
                            let tex_size = tex.size_vec2();
                            if tex_size.x > 0.0 && tex_size.y > 0.0 {
                                let scale = (avail.x / tex_size.x)
                                    .min((avail.y - 12.0).max(160.0) / tex_size.y)
                                    .min(1.0);
                                ui.centered_and_justified(|ui| {
                                    ui.image((tex.id(), tex_size * scale));
                                });
                            }
                        }
                    } else {
                        ui.vertical_centered(|ui| {
                            ui.add_space(28.0);
                            ui.label(
                                RichText::new("尚未获取画面")
                                    .size(14.5)
                                    .strong()
                                    .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("绑定游戏窗口后，点击「单帧抓图测试」或「开启实时预览」。")
                                    .size(12.0)
                                    .color(p.text_muted),
                            );
                            ui.add_space(28.0);
                        });
                    }
                });
            });
    }

    pub(crate) fn render_input_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        egui::ScrollArea::vertical()
            .id_salt("input_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                if snapshot.raw_input_active {
                    theme::accent_card(ui, p.accent_green, |ui| {
                        ui.label(
                            RichText::new("全局热键监听运行中（已自动过滤程序自身模拟按键）")
                                .size(12.5)
                                .strong()
                                .color(p.accent_green),
                        );
                    });
                } else {
                    let err = snapshot.raw_input_error.as_deref().unwrap_or("未启动");
                    theme::accent_card(ui, p.accent_red, |ui| {
                        ui.label(
                            RichText::new(format!("热键监听未就绪: {err}"))
                                .size(12.5)
                                .color(p.error_text()),
                        );
                    });
                }

                if let Some(action) = snapshot.capturing_hotkey_for {
                    ui.add_space(6.0);
                    theme::accent_card(ui, p.accent_amber, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "正在录制「{}」的新快捷键，请按下任意组合键...",
                                    action.label()
                                ))
                                .strong()
                                .color(p.accent_amber),
                            );
                            if ui.add(theme::subtle_button(ui.ctx(), "取消录制")).clicked() {
                                self.send_cmd(
                                    client,
                                    "取消录制",
                                    CoreCommand::BeginHotkeyCapture(None),
                                );
                            }
                        });
                    });
                }

                ui.add_space(6.0);
                theme::section_card(
                    ui,
                    "全局快捷键",
                    "点击右侧「修改」后按下新的组合键即可绑定",
                    |ui| {
                        egui::Grid::new("hotkey_grid")
                            .striped(true)
                            .spacing([28.0, 8.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("功能").color(p.text_secondary));
                                ui.label(RichText::new("当前快捷键").color(p.text_secondary));
                                ui.label(RichText::new("操作").color(p.text_secondary));
                                ui.end_row();

                                for hk in &snapshot.config.hotkeys {
                                    ui.label(hk.action.label());
                                    theme::keycap_badge(ui, &hk.display_combo());
                                    if ui.add(theme::subtle_button(ui.ctx(), "修改")).clicked() {
                                        self.send_cmd(
                                            client,
                                            "开始录制热键",
                                            CoreCommand::BeginHotkeyCapture(Some(hk.action)),
                                        );
                                    }
                                    ui.end_row();
                                }
                            });
                    },
                );

                ui.add_space(10.0);
                theme::section_card(
                    ui,
                    "键鼠宏录制与回放（KeyMouseScript）",
                    "录制全局键盘与游戏内鼠标操作，自动保存到 User/KeyMouseScript/*.json，可在配置组或此处直接回放",
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.km_record_name_draft)
                                    .hint_text("录制文件名(留空自动命名)")
                                    .desired_width(220.0),
                            );
                            if snapshot.key_mouse_recording {
                                if ui.add(theme::danger_button("停止并保存录制")).clicked() {
                                    let name = if self.km_record_name_draft.trim().is_empty() {
                                        None
                                    } else {
                                        Some(self.km_record_name_draft.trim().to_string())
                                    };
                                    self.send_cmd(
                                        client,
                                        "保存键鼠录制",
                                        CoreCommand::StopKeyMouseRecording { name },
                                    );
                                }
                            } else if ui.add(theme::primary_button("开始录制键鼠")).clicked() {
                                self.send_cmd(
                                    client,
                                    "开始录制键鼠",
                                    CoreCommand::StartKeyMouseRecording,
                                );
                            }
                        });
                        if !snapshot.key_mouse_scripts.is_empty() {
                            ui.add_space(8.0);
                            theme::hairline_divider(ui);
                            ui.add_space(8.0);
                            let task_active = snapshot.task_state.is_task_active();
                            for km in &snapshot.key_mouse_scripts {
                                theme::card_alt(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        theme::badge(
                                            ui,
                                            "KeyMouse",
                                            p.accent_purple,
                                            p.soft_tint(p.accent_purple),
                                        );
                                        ui.label(RichText::new(km).monospace().size(12.5));
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if ui
                                                    .add_enabled(
                                                        !task_active,
                                                        theme::subtle_button(ui.ctx(), "回放"),
                                                    )
                                                    .clicked()
                                                {
                                                    self.send_cmd(
                                                        client,
                                                        &format!("回放「{km}」"),
                                                        CoreCommand::StartKeyMouseScript {
                                                            name: km.clone(),
                                                        },
                                                    );
                                                }
                                            },
                                        );
                                    });
                                });
                                ui.add_space(4.0);
                            }
                        }
                    },
                );

                ui.add_space(10.0);
                theme::card(ui, |ui| {
                    egui::CollapsingHeader::new("按键诊断与回环测试（高级）")
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                if ui
                                    .add(theme::subtle_button(ui.ctx(), "发送模拟按键 F12"))
                                    .clicked()
                                {
                                    self.send_cmd(
                                        client,
                                        "发送测试按键",
                                        CoreCommand::TestInputKey { vk: self.test_vk },
                                    );
                                }
                                ui.label(
                                    RichText::new("正常情况下下方物理按键流水不会出现 F12")
                                        .size(12.0)
                                        .color(p.text_muted),
                                );
                            });
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for line in self.raw_keys.iter().rev() {
                                        ui.label(RichText::new(line).monospace().size(12.0));
                                    }
                                });
                        });
                });
            });
    }

    pub(crate) fn render_logs_tab(&mut self, ui: &mut egui::Ui, client: &ControlClient) {
        let p = theme::palette(ui.ctx());

        let needle = self.log_filter.trim().to_ascii_lowercase();
        let min_rank = self.log_min_level.rank();

        let format_entry = |log: &LogEntry| {
            let ts = if log.timestamp.is_empty() {
                format!("{:>7}ms", log.elapsed_ms)
            } else {
                log.timestamp.clone()
            };
            format!(
                "[{ts}][{}][{}] {}",
                log.level.tag(),
                log.target,
                log.message
            )
        };

        let visible_lines: Vec<(LogLevel, String)> = self
            .logs
            .iter()
            .filter(|log| {
                log.level.rank() >= min_rank
                    && (needle.is_empty()
                        || log.target.to_ascii_lowercase().contains(&needle)
                        || log.message.to_ascii_lowercase().contains(&needle))
            })
            .map(|log| (log.level, format_entry(log)))
            .collect();

        ui.horizontal_wrapped(|ui| {
            ui.selectable_value(&mut self.log_min_level, LogLevel::Debug, "Debug+");
            ui.selectable_value(&mut self.log_min_level, LogLevel::Info, "Info+");
            ui.selectable_value(&mut self.log_min_level, LogLevel::Warn, "Warn+");
            ui.selectable_value(&mut self.log_min_level, LogLevel::Error, "Error");
            ui.add(
                egui::TextEdit::singleline(&mut self.log_filter)
                    .desired_width(145.0)
                    .hint_text("搜索关键字..."),
            );
            ui.checkbox(&mut self.log_auto_scroll, "自动滚动");
            if ui
                .checkbox(&mut self.telemetry_jsonl_draft, "遥测JSONL")
                .on_hover_text(
                    "默认关闭（仅失败时自动导出黑匣子因果树到 log/traces/failures/）。开启后实时写入全量 trace-*.jsonl。",
                )
                .changed()
            {
                self.send_cmd(
                    client,
                    "切换全量因果遥测",
                    CoreCommand::SetTelemetryJsonlEnabled(self.telemetry_jsonl_draft),
                );
            }
            if ui.add(theme::primary_button("复制")).clicked() {
                let text = visible_lines
                    .iter()
                    .map(|(_, line)| line.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
                let count = visible_lines.len();
                ui.ctx().copy_text(text);
                self.set_toast(format!("已复制 {count} 条日志"), false);
            }
            if ui.add(theme::subtle_button(ui.ctx(), "日志目录")).clicked() {
                self.send_cmd(client, "打开日志目录", CoreCommand::OpenLogDir);
            }
            if ui.add(theme::subtle_button(ui.ctx(), "遥测目录")).clicked() {
                self.send_cmd(client, "打开遥测目录", CoreCommand::OpenTracesDir);
            }
            if ui.add(theme::subtle_button(ui.ctx(), "清空")).clicked() {
                self.logs.clear();
            }
        });

        ui.add_space(6.0);
        theme::card(ui, |ui| {
            ui.label(
                RichText::new(format!(
                    "显示 {} / 共 {} 条",
                    visible_lines.len(),
                    self.logs.len()
                ))
                .size(11.5)
                .color(p.text_muted),
            );
            ui.add_space(4.0);
            let scroll_h = (ui.available_height() - 8.0).max(120.0);
            egui::ScrollArea::vertical()
                .id_salt("logs_list_scroll")
                .max_height(scroll_h)
                .stick_to_bottom(self.log_auto_scroll)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (level, line) in &visible_lines {
                        let color = match level {
                            LogLevel::Debug => p.text_muted,
                            LogLevel::Info => p.text_primary,
                            LogLevel::Warn => p.accent_amber,
                            LogLevel::Error => p.error_text(),
                        };
                        ui.label(RichText::new(line).monospace().size(12.0).color(color));
                    }
                });
        });
    }
}
