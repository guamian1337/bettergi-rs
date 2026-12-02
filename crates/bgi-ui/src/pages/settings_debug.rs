#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_settings_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let task_active = snapshot.task_state.is_task_active();

        theme::segmented_tabs(
            ui,
            &mut self.settings_sub_tab,
            &[
                (SettingsSubTab::General, "常规与外观"),
                (SettingsSubTab::Performance, "性能与安全"),
                (SettingsSubTab::Notify, "网络与通知"),
                (SettingsSubTab::About, "关于与提示"),
            ],
        );
        ui.add_space(8.0);

        egui::ScrollArea::vertical()
            .id_salt("settings_tab_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| match self.settings_sub_tab {
                SettingsSubTab::General => {
                    self.render_settings_general(ui, client, snapshot, task_active)
                }
                SettingsSubTab::Performance => {
                    self.render_settings_performance(ui, client, task_active)
                }
                SettingsSubTab::Notify => self.render_settings_notify(ui, client),
                SettingsSubTab::About => self.render_settings_about(ui, snapshot),
            });
    }

    fn render_settings_general(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
        task_active: bool,
    ) {
        theme::section_card(
            ui,
            "外观与界面",
            "切换应用整体配色风格，支持 Fluent 深色与浅色主题即时切换",
            |ui| {
                theme::setting_row(
                    ui,
                    "界面主题模式",
                    "深色模式适合夜间与游戏并排使用；浅色模式适合高亮度办公环境",
                    |ui| {
                        let mut mode = self.theme_mode;
                        if theme::segmented_tabs(
                            ui,
                            &mut mode,
                            &[
                                (theme::ThemeMode::Dark, "深色模式"),
                                (theme::ThemeMode::Light, "浅色模式"),
                            ],
                        ) {
                            self.theme_mode = mode;
                            theme::apply_theme_mode(ui.ctx(), mode);
                        }
                    },
                );
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "目录与资源路径",
            "配置地图追踪路线库与视觉/OCR 模型资源根目录",
            |ui| {
                // 输入框宽度由卡片宽度算出，**不能**在 Grid 单元格内取 `available_width()`：
                // Grid 的列宽在第一帧就会被冻结，单元格里算出来的宽度会把输入框永久压成一条缝。
                let card_w = ui.available_width();
                let label_w = 118.0;
                let input_w = (card_w - label_w - 258.0).clamp(130.0, 360.0);
                let label_cell = |ui: &mut egui::Ui, text: &str| {
                    ui.add_sized(
                        Vec2::new(label_w, 22.0),
                        egui::Label::new(RichText::new(text).size(theme::text::UI)),
                    );
                };

                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    label_cell(ui, "路径脚本目录:");
                    ui.add_sized(
                        [input_w, 22.0],
                        egui::TextEdit::singleline(&mut self.pathing_dir_draft)
                            .desired_width(input_w),
                    );
                    if ui.add(theme::subtle_button(ui.ctx(), "浏览...")).clicked() {
                        self.send_cmd(client, "选择路径目录", CoreCommand::BrowsePathingDir);
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "打开")).clicked() {
                        self.send_cmd(client, "打开路径目录", CoreCommand::OpenPathingDir);
                    }
                    if ui.add(theme::primary_button("应用并扫描")).clicked() {
                        let dir = self.pathing_dir_draft.clone();
                        self.send_cmd(client, "设置路径目录", CoreCommand::SetPathingDir(dir));
                    }
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    label_cell(ui, "Assets 资源目录:");
                    ui.add_sized(
                        [input_w, 22.0],
                        egui::TextEdit::singleline(&mut self.assets_dir_draft)
                            .desired_width(input_w),
                    );
                    if ui
                        .add_enabled(!task_active, theme::primary_button("应用"))
                        .clicked()
                    {
                        let dir = self.assets_dir_draft.clone();
                        self.send_cmd(client, "设置 Assets 目录", CoreCommand::SetAssetsDir(dir));
                    }
                });
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "窗口绑定与抓图偏好",
            "控制启动自动匹配的进程关键字、预览帧率以及失焦焦点策略",
            |ui| {
                theme::setting_row(
                    ui,
                    "优先匹配进程名",
                    "国服默认为 YuanShen.exe，国际服可改为 GenshinImpact.exe",
                    |ui| {
                        if ui.add(theme::primary_button("应用")).clicked() {
                            let proc_name = self.preferred_proc_draft.clone();
                            self.send_cmd(
                                client,
                                "设置优先进程名",
                                CoreCommand::SetPreferredProcess(proc_name),
                            );
                        }
                        ui.add(
                            egui::TextEdit::singleline(&mut self.preferred_proc_draft)
                                .desired_width(210.0)
                                .hint_text("例如: YuanShen.exe"),
                        );
                    },
                );

                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);

                theme::setting_row(
                    ui,
                    "抓图预览帧率 (FPS)",
                    "影响画面捕获页与画中画的渲染频率（1~60 FPS）",
                    |ui| {
                        let resp = ui.add(egui::Slider::new(&mut self.fps_draft, 1..=60));
                        let target_fps = self.fps_draft.clamp(1, 60) as u32;
                        if target_fps != snapshot.config.preview_fps
                            && (resp.changed() || resp.drag_stopped() || resp.lost_focus())
                        {
                            self.send_cmd(
                                client,
                                "设置预览 FPS",
                                CoreCommand::SetPreviewFps(target_fps),
                            );
                        }
                    },
                );

                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);

                theme::setting_row(
                    ui,
                    "游戏失焦时自动激活窗口",
                    "开启后在任务运行期间若游戏失去焦点将尝试切回；关闭则保持软暂停等待手动切回",
                    |ui| {
                        if theme::toggle_switch(ui, &mut self.restore_focus_on_lost_draft).changed()
                        {
                            self.send_cmd(
                                client,
                                "设置失焦自动恢复",
                                CoreCommand::SetRestoreFocusOnLost(self.restore_focus_on_lost_draft),
                            );
                        }
                    },
                );
            },
        );
    }

    fn render_settings_performance(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        task_active: bool,
    ) {
        theme::section_card(
            ui,
            "视觉引擎与内存策略",
            "调节大地图灰度缓存内存占用及战斗 E 技能识别开关",
            |ui| {
                theme::setting_row(
                    ui,
                    "小地图精匹配灰度缓存模式",
                    "lazy 按需解码+LRU 缓存（省约 430MB 内存）；resident 全量常驻（下次加载地图生效）",
                    |ui| {
                        let mut is_resident = self.map_gray_mode_draft == "resident";
                        let mut mode_idx = if is_resident { 1u8 } else { 0u8 };
                        if theme::segmented_tabs(
                            ui,
                            &mut mode_idx,
                            &[(0u8, "按需缓存 (lazy)"), (1u8, "全量常驻 (resident)")],
                        ) {
                            is_resident = mode_idx == 1;
                            self.map_gray_mode_draft = if is_resident {
                                "resident".to_string()
                            } else {
                                "lazy".to_string()
                            };
                            self.send_cmd(
                                client,
                                "设置地图缓存模式",
                                CoreCommand::SetMapGrayMode(self.map_gray_mode_draft.clone()),
                            );
                        }
                    },
                );

                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);

                theme::setting_row(
                    ui,
                    "E 技能图标分类识别",
                    "启用后在战斗识别阶段辅助区分角色元素战技图标状态",
                    |ui| {
                        if theme::toggle_switch(ui, &mut self.enable_e_skill_classify_draft)
                            .changed()
                        {
                            self.send_cmd(
                                client,
                                "设置 E 技能分类识别",
                                CoreCommand::SetEnableESkillClassify(
                                    self.enable_e_skill_classify_draft,
                                ),
                            );
                        }
                    },
                );
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "烹饪与任务安全边界",
            "配置自动烹饪采样频率与各独立任务的超时及点击次数上限",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("烹饪检查间隔:");
                    let response = ui.add_enabled(
                        !task_active,
                        egui::DragValue::new(&mut self.auto_cook_interval_ms_draft)
                            .range(1..=10_000)
                            .speed(5.0)
                            .suffix(" ms"),
                    );
                    if response.drag_stopped() || (response.changed() && !response.dragged()) {
                        self.send_cmd(
                            client,
                            "设置烹饪检查间隔",
                            CoreCommand::SetAutoCookIntervalMs(self.auto_cook_interval_ms_draft),
                        );
                    }
                    ui.add_space(10.0);
                    ui.label("烹饪总超时:");
                    let response = ui.add_enabled(
                        !task_active,
                        egui::DragValue::new(&mut self.auto_cook_timeout_ms_draft)
                            .range(1..=3_600_000)
                            .speed(1000.0)
                            .suffix(" ms"),
                    );
                    if response.drag_stopped() || (response.changed() && !response.dragged()) {
                        self.send_cmd(
                            client,
                            "设置烹饪总超时",
                            CoreCommand::SetAutoCookTimeoutMs(self.auto_cook_timeout_ms_draft),
                        );
                    }
                });

                ui.add_space(8.0);
                theme::hairline_divider(ui);
                ui.add_space(8.0);

                egui::Grid::new("task_limits_grid")
                    .spacing([18.0, 6.0])
                    .show(ui, |ui| {
                        fn row_ms(
                            ui: &mut egui::Ui,
                            enabled: bool,
                            label: &str,
                            val: &mut u64,
                            min: u64,
                            max: u64,
                            speed: f64,
                        ) {
                            ui.label(label);
                            ui.add_enabled(
                                enabled,
                                egui::DragValue::new(val)
                                    .range(min..=max)
                                    .speed(speed)
                                    .suffix(" ms"),
                            );
                            ui.end_row();
                        }

                        let limits = &mut self.task_limits_draft;
                        ui.label("领取点击上限:");
                        ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut limits.reward_claim_max_clicks)
                                .range(1..=100)
                                .suffix(" 次"),
                        );
                        ui.end_row();
                        row_ms(ui, !task_active, "领取总超时:", &mut limits.reward_claim_timeout_ms, 1000, 600_000, 1000.0);
                        row_ms(ui, !task_active, "开箱总超时:", &mut limits.auto_open_chest_timeout_ms, 1000, 3_600_000, 1000.0);
                        row_ms(ui, !task_active, "开箱目标丢失超时:", &mut limits.auto_open_chest_target_lost_timeout_ms, 500, 10_000, 100.0);
                        row_ms(ui, !task_active, "开箱验证超时:", &mut limits.auto_open_chest_verify_timeout_ms, 500, 30_000, 100.0);
                        row_ms(ui, !task_active, "砍树总超时:", &mut limits.auto_wood_total_timeout_ms, 1000, 3_600_000, 1000.0);
                        row_ms(ui, !task_active, "砍树收益验证超时:", &mut limits.auto_wood_gain_timeout_ms, 1000, 600_000, 1000.0);
                        row_ms(ui, !task_active, "砍树登录超时:", &mut limits.auto_wood_login_timeout_ms, 1000, 600_000, 1000.0);
                        row_ms(ui, !task_active, "砍树菜单超时:", &mut limits.auto_wood_menu_timeout_ms, 1000, 60_000, 1000.0);
                        row_ms(ui, !task_active, "砍树退出确认超时:", &mut limits.auto_wood_logout_confirm_timeout_ms, 1000, 60_000, 1000.0);
                        ui.label("砍树空 OCR 上限:");
                        ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut limits.auto_wood_empty_ocr_limit)
                                .range(1..=10)
                                .suffix(" 次"),
                        );
                        ui.end_row();
                        row_ms(ui, !task_active, "钓鱼总超时:", &mut limits.fishing_total_timeout_ms, 1000, 3_600_000, 1000.0);
                        ui.label("采矿射击上限:");
                        ui.add_enabled(
                            !task_active,
                            egui::DragValue::new(&mut limits.mining_max_shots)
                                .range(1..=20)
                                .suffix(" 次"),
                        );
                        ui.end_row();
                        row_ms(ui, !task_active, "采矿总超时:", &mut limits.mining_total_timeout_ms, 1000, 3_600_000, 1000.0);
                    });

                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(!task_active, theme::primary_button("保存安全限制"))
                        .clicked()
                    {
                        self.send_cmd(
                            client,
                            "保存任务安全限制",
                            CoreCommand::SetTaskLimits(self.task_limits_draft.clone()),
                        );
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "恢复默认值")).clicked() {
                        self.task_limits_draft = TaskLimitsConfig::default();
                    }
                });
            },
        );
    }

    fn render_settings_notify(&mut self, ui: &mut egui::Ui, client: &ControlClient) {
        theme::section_card(
            ui,
            "JS 脚本权限与服务器时区",
            "控制 JS 脚本的网络请求、外部通知权限及服务器刷新时区基准",
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.checkbox(&mut self.notification_draft.allow_js_http, "允许 JS HTTP 请求");
                    ui.checkbox(
                        &mut self.notification_draft.js_notification_enabled,
                        "允许 JS 发送外部通知",
                    );
                    ui.checkbox(
                        &mut self.notification_draft.include_task_events,
                        "配置组完成时发送通知",
                    );
                });
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label("服务器时区偏移:");
                    ui.add(
                        egui::DragValue::new(&mut self.notification_draft.server_time_offset_minutes)
                            .range(-720..=840)
                            .speed(60)
                            .suffix(" 分钟"),
                    );
                    if ui
                        .add(theme::subtle_button(ui.ctx(), "亚/国/台服 UTC+8"))
                        .clicked()
                    {
                        self.notification_draft.server_time_offset_minutes = 480;
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "美服 UTC-5")).clicked() {
                        self.notification_draft.server_time_offset_minutes = -300;
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "欧服 UTC+1")).clicked() {
                        self.notification_draft.server_time_offset_minutes = 60;
                    }
                });
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "外部通知推送渠道",
            "支持 Webhook、Discord、Telegram、飞书、企微、钉钉、Server酱、Bark、OneBot、Gotify、MeoW 与 xxtui",
            |ui| {
                egui::Grid::new("notify_channels_grid")
                    .spacing([10.0, 7.0])
                    .show(ui, |ui| {
                        ui.checkbox(&mut self.notification_draft.webhook_enabled, "Webhook");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.webhook_endpoint)
                                .hint_text("Endpoint URL")
                                .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.webhook_send_to)
                                .hint_text("send_to(可选)")
                                .desired_width(130.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.discord_enabled, "Discord");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.discord_webhook_url,
                            )
                            .hint_text("Webhook URL")
                            .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.discord_username)
                                .hint_text("用户名")
                                .desired_width(130.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.telegram_enabled, "Telegram");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.telegram_bot_token,
                            )
                            .hint_text("Bot Token")
                            .desired_width(240.0),
                        );
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.notification_draft.telegram_chat_id,
                                )
                                .hint_text("Chat ID")
                                .desired_width(90.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.notification_draft.telegram_api_base_url,
                                )
                                .hint_text("反代URL(可选)")
                                .desired_width(130.0),
                            );
                        });
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.feishu_enabled, "飞书");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.feishu_webhook_url,
                            )
                            .hint_text("Webhook URL")
                            .desired_width(240.0),
                        );
                        ui.label("");
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.workweixin_enabled, "企业微信");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.workweixin_webhook_url,
                            )
                            .hint_text("Webhook URL")
                            .desired_width(240.0),
                        );
                        ui.label("");
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.dingding_enabled, "钉钉");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.dingding_webhook_url,
                            )
                            .hint_text("Webhook URL")
                            .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.dingding_secret)
                                .hint_text("加签 Secret(可选)")
                                .desired_width(140.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.serverchan_enabled, "Server 酱");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.serverchan_send_key,
                            )
                            .hint_text("SendKey")
                            .desired_width(240.0),
                        );
                        ui.label("");
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.bark_enabled, "Bark");
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.bark_device_keys,
                            )
                            .hint_text("Device Keys(逗号分隔)")
                            .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.bark_api_endpoint,
                            )
                            .hint_text("服务器(空=官方)")
                            .desired_width(140.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.onebot_enabled, "OneBot");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.onebot_endpoint)
                                .hint_text("http://127.0.0.1:3000")
                                .desired_width(240.0),
                        );
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.notification_draft.onebot_user_id,
                                )
                                .hint_text("QQ")
                                .desired_width(80.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(
                                    &mut self.notification_draft.onebot_group_id,
                                )
                                .hint_text("群号")
                                .desired_width(80.0),
                            );
                            ui.add(
                                egui::TextEdit::singleline(&mut self.notification_draft.onebot_token)
                                    .hint_text("Token")
                                    .desired_width(80.0),
                            );
                        });
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.gotify_enabled, "Gotify");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.gotify_url)
                                .hint_text("服务地址")
                                .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(
                                &mut self.notification_draft.gotify_app_token,
                            )
                            .hint_text("App Token")
                            .desired_width(140.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.meow_enabled, "MeoW");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.meow_nickname)
                                .hint_text("昵称")
                                .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.meow_title)
                                .hint_text("标题(可选)")
                                .desired_width(140.0),
                        );
                        ui.end_row();

                        ui.checkbox(&mut self.notification_draft.xxtui_enabled, "xxtui");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.xxtui_api_key)
                                .hint_text("API Key")
                                .desired_width(240.0),
                        );
                        ui.add(
                            egui::TextEdit::singleline(&mut self.notification_draft.xxtui_channels)
                                .hint_text("WX_MP,...")
                                .desired_width(140.0),
                        );
                        ui.end_row();
                    });

                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    if ui.add(theme::primary_button("保存通知与网络设置")).clicked() {
                        self.send_cmd(
                            client,
                            "保存通知配置",
                            CoreCommand::SetNotificationConfig(self.notification_draft.clone()),
                        );
                    }
                    if ui.add(theme::subtle_button(ui.ctx(), "发送测试通知")).clicked() {
                        self.send_cmd(
                            client,
                            "测试外部通知",
                            CoreCommand::TestNotification {
                                channel: "all".to_string(),
                            },
                        );
                    }
                });
            },
        );
    }

    fn render_settings_about(&self, ui: &mut egui::Ui, snapshot: &UiSnapshot) {
        let p = theme::palette(ui.ctx());
        theme::section_card(
            ui,
            "使用说明与系统提示",
            "BetterGI-RS 原生桌面端运行环境注意事项",
            |ui| {
                ui.label(
                    RichText::new(
                        "• 若游戏以管理员权限运行，请同步以管理员身份运行 BetterGI-RS，否则全局热键与模拟输入会被系统 UIPI 拦截。",
                    )
                    .size(theme::text::UI)
                    .color(p.text_secondary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new(
                        "• 点击「托盘」或关闭主窗口时，将释放主界面渲染上下文以降低内存占用，后台任务与游戏遮罩保持运行。",
                    )
                    .size(theme::text::UI)
                    .color(p.text_secondary),
                );
                ui.add_space(4.0);
                ui.label(
                    RichText::new("• 战斗策略支持 .txt 文本格式与 .json 策略文件，均自动从 User/AutoFight 扫描加载。")
                        .size(theme::text::UI)
                        .color(p.text_secondary),
                );
            },
        );

        ui.add_space(10.0);

        theme::section_card(
            ui,
            "当前全局热键速查",
            "可在「热键与输入」页面重新录制自定义组合键",
            |ui| {
                egui::Grid::new("about_hotkey_grid")
                    .spacing([20.0, 6.0])
                    .show(ui, |ui| {
                        for hk in &snapshot.config.hotkeys {
                            ui.label(RichText::new(hk.action.label()).color(p.text_primary));
                            theme::keycap_badge(ui, &hk.display_combo());
                            ui.end_row();
                        }
                    });
            },
        );
    }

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

    pub(crate) fn render_one_dragon_tab(
        &mut self,
        ui: &mut egui::Ui,
        client: &ControlClient,
        snapshot: &UiSnapshot,
    ) {
        let p = theme::palette(ui.ctx());
        let task_active = snapshot.task_state.is_task_active();

        egui::ScrollArea::vertical()
            .id_salt("one_dragon_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                theme::card(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("配置名称:");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.one_dragon_draft.profile_name)
                                .desired_width(140.0),
                        );
                        ui.checkbox(
                            &mut self.one_dragon_draft.notify_on_complete,
                            "完成后推送通知",
                        );
                        if ui
                            .add_enabled(!task_active, theme::success_button("立即启动一条龙"))
                            .clicked()
                        {
                            self.send_cmd(
                                client,
                                "启动一条龙",
                                CoreCommand::StartOneDragon(self.one_dragon_draft.clone()),
                            );
                        }
                        if ui.add(theme::primary_button("保存配置")).clicked() {
                            self.send_cmd(
                                client,
                                "保存一条龙配置",
                                CoreCommand::SetOneDragonConfig(self.one_dragon_draft.clone()),
                            );
                        }
                        if ui.add(theme::subtle_button(ui.ctx(), "重置默认")).clicked() {
                            self.one_dragon_draft = OneDragonConfig::default();
                        }
                    });

                    ui.add_space(8.0);
                    theme::hairline_divider(ui);
                    ui.add_space(8.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label("追加配置组步骤:");
                        if self.one_dragon_group_pick.is_empty()
                            && let Some(first) = snapshot.script_groups.first()
                        {
                            self.one_dragon_group_pick = first.name.clone();
                        }
                        egui::ComboBox::from_id_salt("onedragon_add_group_combo")
                            .width(190.0)
                            .selected_text(if self.one_dragon_group_pick.is_empty() {
                                "（无可用配置组）"
                            } else {
                                &self.one_dragon_group_pick
                            })
                            .show_ui(ui, |ui| {
                                for g in &snapshot.script_groups {
                                    if ui
                                        .selectable_label(
                                            self.one_dragon_group_pick == g.name,
                                            &g.name,
                                        )
                                        .clicked()
                                    {
                                        self.one_dragon_group_pick = g.name.clone();
                                    }
                                }
                            });
                        if ui
                            .add_enabled(
                                !self.one_dragon_group_pick.is_empty(),
                                theme::subtle_button(ui.ctx(), "+ 加入任务流"),
                            )
                            .clicked()
                        {
                            let g = self.one_dragon_group_pick.clone();
                            let id = format!("group_{}_{}", g, self.one_dragon_draft.steps.len());
                            self.one_dragon_draft.steps.push(OneDragonStepItem {
                                id,
                                name: format!("配置组：{g}"),
                                kind: OneDragonStepKind::ScriptGroup(g),
                                enabled: true,
                            });
                        }
                        if !self.one_dragon_draft.resume_from_id.is_empty()
                            && ui
                                .add(theme::subtle_button(ui.ctx(), "清除续跑断点"))
                                .clicked()
                        {
                            self.one_dragon_draft.resume_from_id.clear();
                        }
                    });
                });

                ui.add_space(10.0);

                theme::section_card(
                    ui,
                    &format!("执行步骤队列 ({})", self.one_dragon_draft.steps.len()),
                    "可自由调整顺序、开关单个步骤或设置断点起点",
                    |ui| {
                        let len = self.one_dragon_draft.steps.len();
                        let mut move_up: Option<usize> = None;
                        let mut move_down: Option<usize> = None;
                        let mut remove_idx: Option<usize> = None;
                        let mut resume_target: Option<String> = None;

                        for (idx, step) in self.one_dragon_draft.steps.iter_mut().enumerate() {
                            let is_resume = self.one_dragon_draft.resume_from_id == step.id;
                            let step_name = step.name.clone();
                            let step_id = step.id.clone();
                            let is_group = matches!(step.kind, OneDragonStepKind::ScriptGroup(_));
                            let right_w = if is_group { 215.0 } else { 185.0 };
                            theme::card_alt(ui, |ui| {
                                theme::split_row(
                                    ui,
                                    right_w,
                                    |ui| {
                                        theme::badge(
                                            ui,
                                            &format!("{:>2}", idx + 1),
                                            p.text_secondary,
                                            p.bg_card,
                                        );
                                        theme::toggle_switch(ui, &mut step.enabled);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(&step_name).strong().color(
                                                    if step.enabled {
                                                        p.text_primary
                                                    } else {
                                                        p.text_muted
                                                    },
                                                ),
                                            )
                                            .truncate(),
                                        );
                                        if is_group {
                                            theme::badge(
                                                ui,
                                                "配置组",
                                                p.accent_purple,
                                                p.soft_tint(p.accent_purple),
                                            );
                                        }
                                        if is_resume {
                                            theme::badge(
                                                ui,
                                                "起点",
                                                p.accent_amber,
                                                p.soft_tint(p.accent_amber),
                                            );
                                        }
                                    },
                                    |ui| {
                                        if is_group && ui.small_button("删").clicked() {
                                            remove_idx = Some(idx);
                                        }
                                        if ui
                                            .add_enabled(
                                                idx + 1 < len,
                                                egui::Button::new("下移"),
                                            )
                                            .clicked()
                                        {
                                            move_down = Some(idx);
                                        }
                                        if ui
                                            .add_enabled(idx > 0, egui::Button::new("上移"))
                                            .clicked()
                                        {
                                            move_up = Some(idx);
                                        }
                                        if ui.button("设为起点").clicked() {
                                            resume_target = Some(step_id.clone());
                                        }
                                    },
                                );
                            });
                            ui.add_space(4.0);
                        }
                        if let Some(i) = move_up {
                            self.one_dragon_draft.steps.swap(i, i - 1);
                        }
                        if let Some(i) = move_down {
                            self.one_dragon_draft.steps.swap(i, i + 1);
                        }
                        if let Some(i) = remove_idx {
                            self.one_dragon_draft.steps.remove(i);
                        }
                        if let Some(id) = resume_target {
                            self.one_dragon_draft.resume_from_id = id;
                        }
                    },
                );
            });
    }
}
