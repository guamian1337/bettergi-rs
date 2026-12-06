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

                    ui.add_space(5.0);
                    theme::hairline_divider(ui);
                    ui.add_space(5.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new("帧录制/回放:").strong());
                        ui.add(
                            egui::TextEdit::singleline(&mut self.frame_record_path_draft)
                                .hint_text("留空自动生成 log/replay/frames_*.bgi")
                                .desired_width(220.0),
                        );
                        if snapshot.frame_recording {
                            if ui.add(theme::danger_button("停止帧录制")).clicked() {
                                self.send_cmd(
                                    client,
                                    "停止帧录制",
                                    CoreCommand::StopFrameRecording,
                                );
                            }
                            theme::badge(
                                ui,
                                "录制中",
                                p.accent_red,
                                p.soft_tint(p.accent_red),
                            );
                        } else if ui
                            .add(theme::subtle_button(ui.ctx(), "开始帧录制"))
                            .on_hover_text(
                                "在开启实时预览或运行任务前点此开始录制；任务/预览期间捕获到的帧会写入文件",
                            )
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "开始帧录制",
                                CoreCommand::StartFrameRecording(
                                    self.frame_record_path_draft.trim().to_string(),
                                ),
                            );
                        }

                        ui.separator();
                        if snapshot.frame_replaying {
                            if ui.add(theme::danger_button("停止回放")).clicked() {
                                self.send_cmd(
                                    client,
                                    "停止帧回放",
                                    CoreCommand::StopFrameReplay,
                                );
                            }
                            theme::badge(
                                ui,
                                "回放中",
                                p.accent_sky,
                                p.soft_tint(p.accent_sky),
                            );
                        } else if ui
                            .add(theme::subtle_button(ui.ctx(), "加载帧回放"))
                            .on_hover_text("从上方路径读取录制文件，代替实时窗口画面供预览与离线测试")
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "开始帧回放",
                                CoreCommand::StartFrameReplay(
                                    self.frame_record_path_draft.trim().to_string(),
                                ),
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
                                .size(theme::text::BODY)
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
                                    .size(theme::text::TITLE)
                                    .strong()
                                    .color(p.text_secondary),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("绑定游戏窗口后，点击「单帧抓图测试」或「开启实时预览」。")
                                    .size(theme::text::BODY)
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
                                .size(theme::text::UI)
                                .strong()
                                .color(p.accent_green),
                        );
                    });
                } else {
                    let err = snapshot.raw_input_error.as_deref().unwrap_or("未启动");
                    theme::accent_card(ui, p.accent_red, |ui| {
                        ui.label(
                            RichText::new(format!("热键监听未就绪: {err}"))
                                .size(theme::text::UI)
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
                                        ui.label(RichText::new(km).monospace().size(theme::text::UI));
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
                                        .size(theme::text::BODY)
                                        .color(p.text_muted),
                                );
                            });
                            ui.add_space(4.0);
                            egui::ScrollArea::vertical()
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    for line in self.raw_keys.iter().rev() {
                                        ui.label(RichText::new(line).monospace().size(theme::text::BODY));
                                    }
                                });
                        });
                });
            });
    }

    pub(crate) fn render_logs_tab(&mut self, ui: &mut egui::Ui, client: &ControlClient) {
        let p = theme::palette(ui.ctx());

        // 先取快照再画：工具栏闭包要改 `self` 上的字段，不能同时持有 `self.logs` 的借用。
        let needle = self.log_filter.trim().to_ascii_lowercase();
        let min_rank = self.log_min_level.rank();
        let rows: Vec<(String, LogLevel, String, String)> = self
            .logs
            .iter()
            .filter(|log| {
                log.level.rank() >= min_rank
                    && (needle.is_empty()
                        || log.target.to_ascii_lowercase().contains(&needle)
                        || log.message.to_ascii_lowercase().contains(&needle))
            })
            .map(|log| {
                let ts = if log.timestamp.is_empty() {
                    format!("{}ms", log.elapsed_ms)
                } else {
                    log.timestamp.clone()
                };
                (
                    ts,
                    log.level,
                    log.target.clone(),
                    log.message.clone(),
                )
            })
            .collect();

        let mut min_level = self.log_min_level;
        let mut filter = self.log_filter.clone();
        let mut auto_scroll = self.log_auto_scroll;
        let mut jsonl = self.telemetry_jsonl_draft;
        let mut copy_lines = false;
        let mut clear = false;
        let mut pending: Option<(&'static str, CoreCommand)> = None;

        theme::toolbar(
            ui,
            |ui| {
                theme::segmented_tabs(
                    ui,
                    &mut min_level,
                    &[
                        (LogLevel::Debug, "Debug+"),
                        (LogLevel::Info, "Info+"),
                        (LogLevel::Warn, "Warn+"),
                        (LogLevel::Error, "Error"),
                    ],
                );
                ui.add(
                    egui::TextEdit::singleline(&mut filter)
                        .desired_width(if ui.available_width() < 240.0 {
                            110.0
                        } else {
                            170.0
                        })
                        .hint_text("搜索关键字…"),
                );
            },
            |ui| {
                if ui.add(theme::primary_button("复制")).clicked() {
                    copy_lines = true;
                }
                if ui.add(theme::subtle_button(ui.ctx(), "清空")).clicked() {
                    clear = true;
                }
                let more = ui.add(theme::subtle_button(ui.ctx(), "更多 ▾"));
                egui::Popup::menu(&more).show(|ui| {
                    ui.set_min_width(150.0);
                    if ui.button("打开日志目录").clicked() {
                        pending = Some(("打开日志目录", CoreCommand::OpenLogDir));
                        ui.close();
                    }
                    if ui.button("打开遥测目录").clicked() {
                        pending = Some(("打开遥测目录", CoreCommand::OpenTracesDir));
                        ui.close();
                    }
                });
                theme::toolbar_sep(ui);
                ui.checkbox(&mut auto_scroll, "自动滚动");
                ui.checkbox(&mut jsonl, "遥测 JSONL")
                    .on_hover_text(
                        "默认关闭（仅失败时自动导出黑匣子因果树到 log/traces/failures/）。开启后实时写入全量 trace-*.jsonl。",
                    );
            },
        );

        self.log_min_level = min_level;
        self.log_filter = filter;
        self.log_auto_scroll = auto_scroll;
        if jsonl != self.telemetry_jsonl_draft {
            self.telemetry_jsonl_draft = jsonl;
            self.send_cmd(
                client,
                "切换全量因果遥测",
                CoreCommand::SetTelemetryJsonlEnabled(jsonl),
            );
        }
        if copy_lines {
            let text = rows
                .iter()
                .map(|(ts, level, target, message)| {
                    format!("[{ts}][{}][{target}] {message}", level.tag())
                })
                .collect::<Vec<_>>()
                .join("\n");
            ui.ctx().copy_text(text);
            self.set_toast(format!("已复制 {} 条日志", rows.len()), false);
        }
        if clear {
            self.logs.clear();
        }
        if let Some((label, cmd)) = pending {
            self.send_cmd(client, label, cmd);
        }

        ui.add_space(theme::space::M);

        // 列宽固定：时间 / 级别 / 目标 / 消息。之前把四段拼成一条字符串，
        // 时间戳一长整行就错位，长消息也没有可读的截断点。
        let full_w = ui.available_width();
        let w_ts = 86.0;
        let w_lv = 52.0;
        let show_target = full_w >= 660.0;
        let w_tg = if show_target { 148.0 } else { 0.0 };
        let w_msg = (full_w - w_ts - w_lv - w_tg - 40.0).max(120.0);

        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("显示 {} / 共 {} 条", rows.len(), self.logs.len()))
                        .size(theme::text::BODY)
                        .color(p.text_muted),
                );
            });
            ui.add_space(theme::space::S);
            theme::hairline_divider(ui);
            ui.add_space(theme::space::S);
            let scroll_h = (ui.available_height() - 4.0).max(120.0);
            egui::ScrollArea::vertical()
                .id_salt("logs_list_scroll")
                .max_height(scroll_h)
                .stick_to_bottom(self.log_auto_scroll)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    for (ts, level, target, message) in &rows {
                        let color = match level {
                            LogLevel::Debug => p.text_muted,
                            LogLevel::Info => p.text_primary,
                            LogLevel::Warn => p.accent_amber,
                            LogLevel::Error => p.error_text(),
                        };
                        let row_h = 19.0;
                        let cell = |ui: &mut egui::Ui, w: f32, text: RichText| {
                            ui.allocate_ui_with_layout(
                                Vec2::new(w, row_h),
                                egui::Layout::left_to_right(egui::Align::Center)
                                    .with_main_align(egui::Align::Min),
                                |ui| {
                                    // `add_sized` 会把 Label 居中；这里撑满宽度但保持左对齐，
                                    // 否则时间/级别/消息三列会在各自格子里居中，看起来忽左忽右。
                                    ui.set_min_width(w);
                                    ui.add(egui::Label::new(text).truncate());
                                },
                            );
                        };
                        let row = ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = theme::space::M;
                            cell(
                                ui,
                                w_ts,
                                RichText::new(ts)
                                    .monospace()
                                    .size(theme::text::CAPTION)
                                    .color(p.text_muted),
                            );
                            cell(
                                ui,
                                w_lv,
                                RichText::new(level.tag())
                                    .monospace()
                                    .size(theme::text::CAPTION)
                                    .strong()
                                    .color(color),
                            );
                            if show_target {
                                cell(
                                    ui,
                                    w_tg,
                                    RichText::new(target)
                                        .monospace()
                                        .size(theme::text::CAPTION)
                                        .color(p.text_secondary),
                                );
                            }
                            cell(
                                ui,
                                w_msg,
                                RichText::new(message)
                                    .monospace()
                                    .size(theme::text::CAPTION)
                                    .color(color),
                            );
                        });
                        row.response.on_hover_text(format!(
                            "[{ts}][{}][{target}] {message}",
                            level.tag()
                        ));
                    }
                });
        });
    }
}
