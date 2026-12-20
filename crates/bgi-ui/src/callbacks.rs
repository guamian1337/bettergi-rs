use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{
    AutoBossConfig, AutoDomainConfig, AutoFightConfig, AutoLeyLineConfig, AutoMusicGameConfig,
    AutoPickListMode, AutoSkipOptionMode, AutoStygianConfig, CaptureMode, CoreCommand,
    GenshinStartConfig, HtmlMaskConfig, MacroConfig, MapMaskConfig, NotificationConfig,
    OneDragonConfig, ScriptRepoConfig, SkillCdConfig, TaskLimitsConfig, UseRedeemCodeConfig,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::state_sync::{
    parse_hotkey_action, sync_js_scripts_to_window, sync_logs_to_window, sync_paths_to_window,
    sync_repo_entries_to_window, sync_script_groups_to_window,
};
use crate::{
    AppWindow, CommandPaletteItem, JsSettingField, NavTab, PendingConfirmAction, SettingsEditModal,
    SettingsModalTarget, Theme, UiState,
};

pub(crate) fn wire_callbacks(
    window: &AppWindow,
    state: Rc<RefCell<UiState>>,
    on_quit: Box<dyn Fn()>,
) {
    let on_quit: Rc<dyn Fn()> = Rc::from(on_quit);

    // --- Top bar & shell ---
    {
        let st = state.clone();
        window.on_refresh_windows(move || {
            st.borrow_mut()
                .send_cmd("刷新窗口列表", CoreCommand::RefreshWindows);
        });
    }
    {
        let st = state.clone();
        window.on_select_window(move |idx| {
            let mut st = st.borrow_mut();
            let hwnd = st.window_hwnds.get(idx as usize).copied().flatten();
            st.send_cmd("选择目标窗口", CoreCommand::SelectWindow { hwnd });
        });
    }
    {
        let st = state.clone();
        window.on_toggle_capturer(move || {
            let mut st = st.borrow_mut();
            let next = !st.last_snapshot.capturer_active;
            st.send_cmd(
                if next { "启动截图器" } else { "停止截图器" },
                CoreCommand::SetCapturerActive(next),
            );
        });
    }
    {
        let st = state.clone();
        window.on_emergency_stop(move || {
            st.borrow_mut()
                .send_cmd("全局急停", CoreCommand::EmergencyStop);
        });
    }
    {
        let st = state.clone();
        window.on_toggle_pip(move || {
            let mut st = st.borrow_mut();
            let next = !st.last_snapshot.pip_active;
            st.send_cmd("切换画中画", CoreCommand::SetPictureInPictureEnabled(next));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        let on_quit_cb = on_quit.clone();
        window.on_quit_app(move || {
            let busy = {
                let snap = &st.borrow().last_snapshot;
                snap.task_state.is_task_active()
                    || snap.script_group_progress.is_some()
                    || snap.active_script_name.is_some()
            };
            if busy {
                if let Some(w) = w_weak.upgrade() {
                    let mut st = st.borrow_mut();
                    open_confirm_dialog(
                        &w,
                        &mut st,
                        PendingConfirmAction::QuitApp,
                        "确认退出应用",
                        "当前有任务正在运行中，退出将会中断任务。确定仍要退出吗？",
                        "强制退出",
                        true,
                    );
                }
            } else {
                on_quit_cb();
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_toggle_theme(move |dark| {
            let mut st = st.borrow_mut();
            if let Some(w) = w_weak.upgrade() {
                w.global::<Theme>().set_dark(dark);
                w.set_dark_theme(dark);
            }
            st.send_cmd("切换深浅主题", CoreCommand::SetDarkTheme { dark });
            if let Some(hook) = st.on_theme_changed.borrow().as_ref() {
                hook(dark);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_dismiss_toast(move || {
            st.borrow_mut().dismiss_toast();
            if let Some(w) = w_weak.upgrade() {
                w.set_toast_text(SharedString::new());
                w.set_toast_is_error(false);
            }
        });
    }
    {
        let w_weak = window.as_weak();
        window.on_open_error_logs(move || {
            if let Some(w) = w_weak.upgrade() {
                w.set_active_tab(NavTab::Logs.index());
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        let on_quit_cb = on_quit.clone();
        window.on_confirm_dialog_accept(move || {
            let action = {
                let mut st = st.borrow_mut();
                st.pending_confirm.take()
            };
            if let Some(w) = w_weak.upgrade() {
                w.set_confirm_dialog_open(false);
            }
            let Some(action) = action else {
                return;
            };
            match action {
                PendingConfirmAction::DeleteGroup { name } => {
                    st.borrow_mut().send_cmd(
                        "删除配置组",
                        CoreCommand::DeleteScriptGroup { name },
                    );
                }
                PendingConfirmAction::ResetRepo => {
                    st.borrow_mut()
                        .send_cmd("重置脚本仓库", CoreCommand::ResetScriptRepo);
                }
                PendingConfirmAction::ArtifactSalvageExecute { max_star } => {
                    st.borrow_mut().send_cmd(
                        "执行圣遗物分解",
                        CoreCommand::StartArtifactSalvageExecute { max_star },
                    );
                }
                PendingConfirmAction::QuitApp => {
                    on_quit_cb();
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_confirm_dialog_cancel(move || {
            st.borrow_mut().pending_confirm = None;
            if let Some(w) = w_weak.upgrade() {
                w.set_confirm_dialog_open(false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_command_palette_filter_changed(move |query| {
            if let Some(w) = w_weak.upgrade() {
                let st = st.borrow();
                let items = build_command_palette_items(&st, &query);
                w.set_command_palette_items(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_command_palette_execute(move |id| {
            if let Some(w) = w_weak.upgrade() {
                w.set_command_palette_open(false);
                execute_command_palette(&w, &mut st.borrow_mut(), &id);
            }
        });
    }

    // --- Home / Genshin start ---
    {
        let st = state.clone();
        window.on_capture_single_frame(move || {
            st.borrow_mut()
                .send_cmd("单帧抓图", CoreCommand::CaptureSingleFrame);
        });
    }
    {
        let st = state.clone();
        window.on_launch_genshin(move || {
            st.borrow_mut()
                .send_cmd("启动原神", CoreCommand::LaunchGenshinGame);
        });
    }
    {
        let st = state.clone();
        window.on_detect_genshin_path(move || {
            st.borrow_mut()
                .send_cmd("探测原神路径", CoreCommand::DetectGenshinInstallPath);
        });
    }
    {
        let st = state.clone();
        window.on_browse_genshin_path(move || {
            st.borrow_mut()
                .send_cmd("浏览原神路径", CoreCommand::BrowseGenshinInstallPath);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_genshin_start_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = GenshinStartConfig {
                    linked_start_enabled: w.get_linked_start_enabled(),
                    auto_enter_game_enabled: w.get_auto_enter_game_enabled(),
                    install_path: w.get_genshin_install_path().to_string(),
                    start_args: w.get_genshin_start_args().to_string(),
                    auto_disable_hdr: w.get_auto_disable_hdr(),
                };
                st.borrow_mut()
                    .send_cmd("保存启动配置", CoreCommand::SetGenshinStartConfig(cfg));
            }
        });
    }

    // --- Triggers ---
    {
        let st = state.clone();
        window.on_toggle_auto_pick(move |v| {
            st.borrow_mut()
                .send_cmd("自动拾取开关", CoreCommand::SetPathingAutoPick(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_pick_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mode = if w.get_auto_pick_mode_idx() == 1 {
                    AutoPickListMode::Blacklist
                } else {
                    AutoPickListMode::Whitelist
                };
                st.borrow_mut().send_cmd(
                    "保存拾取选项",
                    CoreCommand::SetAutoPickOptions {
                        mode,
                        fuzzy: w.get_auto_pick_fuzzy(),
                        key: w.get_auto_pick_key().to_string(),
                        custom_words: w.get_auto_pick_custom_words().to_string(),
                        rec_only: w.get_auto_pick_rec_only(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_auto_skip(move |v| {
            st.borrow_mut()
                .send_cmd("自动剧情开关", CoreCommand::SetAutoSkipEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_skip_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let option_mode = match w.get_auto_skip_option_mode_idx() {
                    0 => AutoSkipOptionMode::Disabled,
                    2 => AutoSkipOptionMode::Last,
                    _ => AutoSkipOptionMode::First,
                };
                st.borrow_mut().send_cmd(
                    "保存剧情选项",
                    CoreCommand::SetAutoSkipOptions {
                        quick_advance: w.get_auto_skip_quick_advance(),
                        interval_ms: parse_u64(&w.get_auto_skip_interval_ms(), 200),
                        option_mode,
                        option_delay_ms: parse_u64(&w.get_auto_skip_option_delay_ms(), 300),
                        custom_options: w.get_auto_skip_custom_options().to_string(),
                        submit_goods: w.get_auto_skip_submit_goods(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_auto_eat(move |v| {
            st.borrow_mut()
                .send_cmd("自动吃药开关", CoreCommand::SetAutoEatEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_eat_options(move || {
            if let Some(w) = w_weak.upgrade() {
                st.borrow_mut().send_cmd(
                    "保存自动吃药选项",
                    CoreCommand::SetAutoEatOptions {
                        recover_cooldown_ms: parse_u64(&w.get_auto_eat_recover_ms(), 1000),
                        revive_cooldown_ms: parse_u64(&w.get_auto_eat_revive_ms(), 2000),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_quick_tp(move |v| {
            st.borrow_mut()
                .send_cmd("快速传送开关", CoreCommand::SetQuickTeleportEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_quick_tp_options(move || {
            if let Some(w) = w_weak.upgrade() {
                st.borrow_mut().send_cmd(
                    "保存快速传送选项",
                    CoreCommand::SetQuickTeleportOptions {
                        list_click_delay_ms: parse_u64(&w.get_quick_tp_list_delay_ms(), 150),
                        wait_panel_delay_ms: parse_u64(&w.get_quick_tp_panel_delay_ms(), 120),
                        require_alt: w.get_quick_tp_require_alt(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_auto_fishing_trigger(move |v| {
            st.borrow_mut().send_cmd(
                "自动钓鱼触发开关",
                CoreCommand::SetAutoFishingTriggerEnabled(v),
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_skill_cd_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = SkillCdConfig {
                    enabled: w.get_skill_cd_enabled(),
                    trigger_on_skill_use: w.get_skill_cd_trigger_on_use(),
                    hide_when_zero: w.get_skill_cd_hide_zero(),
                    px: parse_f32(&w.get_skill_cd_px(), 1520.0),
                    py: parse_f32(&w.get_skill_cd_py(), 245.0),
                    gap: parse_f32(&w.get_skill_cd_gap(), 91.2),
                    scale: parse_f32(&w.get_skill_cd_scale(), 1.0),
                    custom_cd_rules: w.get_skill_cd_rules().to_string(),
                };
                st.borrow_mut()
                    .send_cmd("保存技能 CD 配置", CoreCommand::SetSkillCdConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_map_mask_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let raw_json = w.get_map_mask_custom_json().to_string();
                let trimmed = raw_json.trim();
                if !trimmed.is_empty()
                    && let Err(err) = serde_json::from_str::<serde_json::Value>(trimmed)
                {
                    let msg = format!("自定义点位 JSON 格式无效: {err}");
                    w.set_map_markers_json_error(SharedString::from(msg.as_str()));
                    st.borrow_mut().set_toast(msg, true);
                    return;
                }
                w.set_map_markers_json_error(SharedString::new());
                let cfg = MapMaskConfig {
                    enabled: w.get_map_mask_enabled(),
                    show_waypoints: w.get_map_mask_waypoints(),
                    show_domains: w.get_map_mask_domains(),
                    custom_markers_json: raw_json,
                };
                st.borrow_mut()
                    .send_cmd("保存地图遮罩配置", CoreCommand::SetMapMaskConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_html_mask_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = HtmlMaskConfig {
                    enabled: w.get_html_mask_enabled(),
                    click_through: w.get_html_mask_click_through(),
                    template_text: w.get_html_mask_template().to_string(),
                };
                st.borrow_mut()
                    .send_cmd("保存 HTML 遮罩配置", CoreCommand::SetHtmlMaskConfig(cfg));
            }
        });
    }

    // --- Tasks ---
    {
        let st = state.clone();
        window.on_refresh_fight_strategies(move || {
            st.borrow_mut()
                .send_cmd("刷新战斗策略", CoreCommand::RefreshFightStrategies);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_fight(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_fight_config(&w, &st);
                st.send_cmd("保存自动战斗配置", CoreCommand::SetAutoFightConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_auto_fight(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_fight_config(&w, &st);
                let strategy = cfg.strategy_name.clone();
                let timeout_secs = cfg.timeout_secs;
                st.send_cmd(
                    "启动自动战斗",
                    CoreCommand::StartAutoFight {
                        strategy,
                        timeout_secs,
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_domain(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_domain_config(&w, &st);
                st.send_cmd("保存秘境配置", CoreCommand::SetAutoDomainConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_auto_domain(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_domain_config(&w, &st);
                st.send_cmd("启动自动秘境", CoreCommand::StartAutoDomain(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_boss(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_boss_config(&w, &st);
                st.send_cmd("保存首领讨伐配置", CoreCommand::SetAutoBossConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_auto_boss(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_boss_config(&w, &st);
                st.send_cmd("启动首领讨伐", CoreCommand::StartAutoBoss(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_stygian(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_stygian_config(&w, &st);
                st.send_cmd("保存幽境危战配置", CoreCommand::SetAutoStygianConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_auto_stygian(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_auto_stygian_config(&w, &st);
                st.send_cmd("启动幽境危战", CoreCommand::StartAutoStygian(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_toggle_one_dragon_step(move |id, enabled| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let mut cfg = build_one_dragon_config(&w, &st);
                for s in &mut cfg.steps {
                    if s.id == id.as_str() {
                        s.enabled = enabled;
                    }
                }
                st.send_cmd("更新一条龙步骤", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_move_one_dragon_step(move |from, to| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let mut cfg = build_one_dragon_config(&w, &st);
                let f = from as usize;
                let t = to as usize;
                if f < cfg.steps.len() && t < cfg.steps.len() {
                    cfg.steps.swap(f, t);
                    st.send_cmd("调整一条龙顺序", CoreCommand::SetOneDragonConfig(cfg));
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_one_dragon(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_one_dragon_config(&w, &st);
                st.send_cmd("保存一条龙配置", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_one_dragon(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_one_dragon_config(&w, &st);
                st.send_cmd("启动一条龙", CoreCommand::StartOneDragon(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_leyline(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_leyline_config(&w, &st);
                st.send_cmd("保存地脉花配置", CoreCommand::SetAutoLeyLineConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_leyline(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let cfg = build_leyline_config(&w, &st);
                st.send_cmd("启动自动地脉花", CoreCommand::StartAutoLeyLineOutcrop(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.on_start_one_key_expedition(move || {
            st.borrow_mut()
                .send_cmd("一键探索派遣", CoreCommand::StartOneKeyExpedition);
        });
    }
    {
        let st = state.clone();
        window.on_claim_current_rewards(move || {
            st.borrow_mut()
                .send_cmd("领取当前页奖励", CoreCommand::ClaimCurrentPageRewards);
        });
    }
    {
        let st = state.clone();
        window.on_claim_visible_rewards(move || {
            st.borrow_mut()
                .send_cmd("领取可见奖励", CoreCommand::ClaimVisiblePageRewards);
        });
    }
    {
        let st = state.clone();
        window.on_start_serenitea_pot(move || {
            st.borrow_mut()
                .send_cmd("尘歌壶领宝钱", CoreCommand::StartQuickSereniteaPot);
        });
    }
    {
        let st = state.clone();
        window.on_start_quick_buy(move || {
            st.borrow_mut()
                .send_cmd("快捷购买", CoreCommand::StartQuickBuy);
        });
    }
    {
        let st = state.clone();
        window.on_start_quick_forge(move || {
            st.borrow_mut()
                .send_cmd("快捷锻造", CoreCommand::StartQuickForge);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_redeem_codes(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = UseRedeemCodeConfig {
                    codes_text: w.get_redeem_codes_text().to_string(),
                };
                st.borrow_mut()
                    .send_cmd("批量使用兑换码", CoreCommand::StartUseRedeemCode(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.on_start_auto_cook(move || {
            st.borrow_mut()
                .send_cmd("启动自动烹饪", CoreCommand::StartAutoCook);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_auto_cook(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                st.send_cmd(
                    "设置烹饪间隔",
                    CoreCommand::SetAutoCookIntervalMs(parse_u64(
                        &w.get_auto_cook_interval_ms(),
                        10,
                    )),
                );
                st.send_cmd(
                    "设置烹饪超时",
                    CoreCommand::SetAutoCookTimeoutMs(parse_u64(
                        &w.get_auto_cook_timeout_ms(),
                        120_000,
                    )),
                );
                st.send_cmd(
                    "设置烹饪停止策略",
                    CoreCommand::SetAutoCookStopOnRecover(w.get_auto_cook_stop_on_recover()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_start_auto_wood(move |verify_gain| {
            st.borrow_mut()
                .send_cmd("启动自动伐木", CoreCommand::StartAutoWood { verify_gain });
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_fishing(move || {
            let dry_run = w_weak.upgrade().map(|w| w.get_fishing_dry_run()).unwrap_or(true);
            st.borrow_mut()
                .send_cmd("单次自动钓鱼", CoreCommand::StartFishing { dry_run });
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_continuous_fishing(move || {
            let dry_run = w_weak.upgrade().map(|w| w.get_fishing_dry_run()).unwrap_or(true);
            st.borrow_mut().send_cmd(
                "连续自动钓鱼",
                CoreCommand::StartContinuousFishing { dry_run },
            );
        });
    }
    {
        let st = state.clone();
        window.on_toggle_fishing_dry_run(move |v| {
            st.borrow_mut()
                .send_cmd("钓鱼演练模式", CoreCommand::SetFishingDryRun(v));
        });
    }
    {
        let st = state.clone();
        window.on_start_mining(move || {
            st.borrow_mut()
                .send_cmd("启动自动采矿", CoreCommand::StartMining);
        });
    }
    {
        let st = state.clone();
        window.on_open_current_chest(move || {
            st.borrow_mut()
                .send_cmd("自动开箱", CoreCommand::OpenCurrentChest);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_auto_music(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = AutoMusicGameConfig {
                    use_capture_pipeline: w.get_music_use_capture(),
                    hold_min_ms: parse_u64(&w.get_music_hold_min_ms(), 80),
                };
                st.borrow_mut()
                    .send_cmd("启动自动音游", CoreCommand::StartAutoMusicGame(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_macro_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let raw_star = w.get_macro_salvage_max_star().to_string();
                let max_star = match parse_salvage_max_star(&raw_star) {
                    Ok(v) => {
                        w.set_salvage_validation_error(SharedString::new());
                        w.set_salvage_can_execute(true);
                        v
                    }
                    Err(msg) => {
                        w.set_salvage_validation_error(SharedString::from(msg));
                        w.set_salvage_can_execute(false);
                        st.borrow_mut().set_toast(msg, true);
                        return;
                    }
                };
                let cfg = MacroConfig {
                    enhance_wait_delay_ms: parse_u64(&w.get_macro_enhance_delay_ms(), 100),
                    turn_around_mouse_dx: parse_i32(&w.get_macro_turn_dx(), 200),
                    salvage_max_star: max_star,
                };
                st.borrow_mut()
                    .send_cmd("保存宏配置", CoreCommand::SetMacroConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.on_run_enhance_artifact(move || {
            st.borrow_mut()
                .send_cmd("一键强化圣遗物", CoreCommand::RunQuickEnhanceArtifact);
        });
    }
    {
        let st = state.clone();
        window.on_run_turn_around(move || {
            st.borrow_mut()
                .send_cmd("快速转身宏", CoreCommand::RunTurnAroundMacro);
        });
    }
    {
        let st = state.clone();
        window.on_start_salvage_preview(move || {
            st.borrow_mut()
                .send_cmd("圣遗物分解预览", CoreCommand::StartArtifactSalvagePreview);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_salvage_execute(move || {
            let Some(w) = w_weak.upgrade() else {
                return;
            };
            let raw_star = w.get_macro_salvage_max_star().to_string();
            let max_star = match parse_salvage_max_star(&raw_star) {
                Ok(v) => {
                    w.set_salvage_validation_error(SharedString::new());
                    w.set_salvage_can_execute(true);
                    v
                }
                Err(msg) => {
                    w.set_salvage_validation_error(SharedString::from(msg));
                    w.set_salvage_can_execute(false);
                    st.borrow_mut().set_toast(msg, true);
                    return;
                }
            };
            let mut st = st.borrow_mut();
            open_confirm_dialog(
                &w,
                &mut st,
                PendingConfirmAction::ArtifactSalvageExecute { max_star },
                "确认执行圣遗物分解",
                &format!("即将执行圣遗物自动分解，最大星级为 {max_star}★（不可撤销）。确定继续吗？"),
                "确认分解",
                true,
            );
        });
    }
    {
        let st = state.clone();
        window.on_probe_character_profile(move || {
            st.borrow_mut()
                .send_cmd("识别角色总览", CoreCommand::ProbeCharacterProfile);
        });
    }
    {
        let st = state.clone();
        window.on_probe_weapon_details(move || {
            st.borrow_mut()
                .send_cmd("识别武器详情", CoreCommand::ProbeWeaponDetails);
        });
    }
    {
        let st = state.clone();
        window.on_probe_talent_details(move || {
            st.borrow_mut()
                .send_cmd("识别天赋详情", CoreCommand::ProbeTalentDetails);
        });
    }
    {
        let st = state.clone();
        window.on_probe_character_attributes(move || {
            st.borrow_mut()
                .send_cmd("识别角色属性", CoreCommand::ProbeCharacterAttributes);
        });
    }

    // --- Repo ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_repo_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let mut cfg: ScriptRepoConfig = st.last_snapshot.config.script_repo.clone();
                cfg.selected_channel = match w.get_repo_channel_idx() {
                    0 => "CNB",
                    1 => "GitHub",
                    2 => "Gitee",
                    _ => "Custom",
                }
                .to_string();
                cfg.custom_repo_url = w.get_repo_custom_url().to_string();
                st.send_cmd("保存仓库配置", CoreCommand::SetScriptRepoConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.on_update_repo(move || {
            st.borrow_mut()
                .send_cmd("更新仓库索引", CoreCommand::UpdateScriptRepo);
        });
    }
    {
        let st = state.clone();
        window.on_update_all_subscribed(move || {
            st.borrow_mut()
                .send_cmd("更新已订阅脚本", CoreCommand::UpdateAllSubscribedScripts);
        });
    }
    {
        let st = state.clone();
        window.on_browse_import_zip(move || {
            st.borrow_mut()
                .send_cmd("导入仓库 ZIP", CoreCommand::BrowseImportRepoZip);
        });
    }
    {
        let st = state.clone();
        window.on_import_repo_uri(move |uri| {
            st.borrow_mut().send_cmd(
                "导入订阅链接",
                CoreCommand::ImportSubscriptionUri {
                    uri: uri.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_open_repos_dir(move || {
            st.borrow_mut()
                .send_cmd("打开仓库目录", CoreCommand::OpenReposDir);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_reset_repo(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::ResetRepo,
                    "确认重置脚本仓库",
                    "将重置本地脚本仓库索引与缓存。确定要继续吗？",
                    "确认重置",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_repo_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, true);
            }
        });
    }
    {
        let w_weak = window.as_weak();
        window.on_repo_delete_local_toggled(move |delete_local| {
            if let Some(w) = w_weak.upgrade() {
                w.set_repo_delete_local_on_unsub(delete_local);
            }
        });
    }
    {
        let st = state.clone();
        window.on_subscribe_entry(move |rel_path| {
            st.borrow_mut().send_cmd(
                "订阅仓库条目",
                CoreCommand::SubscribeRepoPaths {
                    paths: vec![rel_path.to_string()],
                    add_to_group: None,
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_unsubscribe_entry(move |rel_path| {
            let delete_local = w_weak
                .upgrade()
                .map(|w| w.get_repo_delete_local_on_unsub())
                .unwrap_or(false);
            st.borrow_mut().send_cmd(
                "取消订阅",
                CoreCommand::UnsubscribeRepoPaths {
                    paths: vec![rel_path.to_string()],
                    delete_local,
                },
            );
        });
    }

    // --- ScriptGroup ---
    {
        let st = state.clone();
        window.on_refresh_groups(move || {
            st.borrow_mut()
                .send_cmd("刷新配置组", CoreCommand::RefreshScriptGroups);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_select_group(move |name| {
            let mut st = st.borrow_mut();
            st.selected_group_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_script_groups_to_window(&w, &st, &snap);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_create_group(move |name| {
            let trimmed = name.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            st.borrow_mut().send_cmd(
                "新建配置组",
                CoreCommand::CreateScriptGroup { name: trimmed },
            );
            if let Some(w) = w_weak.upgrade() {
                w.set_new_group_name(SharedString::new());
            }
        });
    }
    {
        let st = state.clone();
        window.on_rename_group(move |old_name, new_name| {
            let trimmed = new_name.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            st.borrow_mut().send_cmd(
                "重命名配置组",
                CoreCommand::RenameScriptGroup {
                    old_name: old_name.to_string(),
                    new_name: trimmed,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_duplicate_group(move |src, new_name| {
            let trimmed = new_name.trim().to_string();
            if trimmed.is_empty() {
                return;
            }
            st.borrow_mut().send_cmd(
                "复制配置组",
                CoreCommand::DuplicateScriptGroup {
                    source_name: src.to_string(),
                    new_name: trimmed,
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_delete_group(move |name| {
            let group_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::DeleteGroup {
                        name: group_name.clone(),
                    },
                    "确认删除配置组",
                    &format!("即将删除配置组「{group_name}」，此操作不可撤销。确定继续吗？"),
                    "确认删除",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_start_group(move |name, idx| {
            let from_index = if idx < 0 { None } else { Some(idx) };
            st.borrow_mut().send_cmd(
                "启动配置组",
                CoreCommand::StartScriptGroup {
                    name: name.to_string(),
                    from_index,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_stop_group(move || {
            st.borrow_mut()
                .send_cmd("停止配置组", CoreCommand::StopScriptGroup);
        });
    }
    {
        let st = state.clone();
        window.on_set_group_notify(move |group, notify| {
            st.borrow_mut().send_cmd(
                "更新配置组通知",
                CoreCommand::UpdateScriptGroupOptions {
                    group: group.to_string(),
                    notify_on_complete: notify,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_toggle_project(move |group, index, enabled| {
            st.borrow_mut().send_cmd(
                "切换项目启用",
                CoreCommand::ToggleScriptGroupProject {
                    group: group.to_string(),
                    index,
                    enabled,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_move_project(move |group, index, target_index| {
            st.borrow_mut().send_cmd(
                "移动项目顺序",
                CoreCommand::MoveScriptGroupProject {
                    group: group.to_string(),
                    index,
                    target_index,
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_edit_project(move |group, index| {
            if let Some(w) = w_weak.upgrade() {
                open_group_project_modal(&w, &mut st.borrow_mut(), &group, index);
            }
        });
    }
    {
        let st = state.clone();
        window.on_remove_project(move |group, index| {
            st.borrow_mut().send_cmd(
                "移除项目",
                CoreCommand::RemoveScriptGroupProject {
                    group: group.to_string(),
                    index,
                },
            );
        });
    }

    // --- Scripts ---
    {
        let st = state.clone();
        window.on_refresh_js_scripts(move || {
            st.borrow_mut()
                .send_cmd("刷新 JS 脚本", CoreCommand::RefreshJsScripts);
        });
    }
    {
        let st = state.clone();
        window.on_open_js_dir(move || {
            st.borrow_mut()
                .send_cmd("打开 JS 目录", CoreCommand::OpenJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.on_browse_import_js(move || {
            st.borrow_mut()
                .send_cmd("导入 JS 目录", CoreCommand::BrowseImportJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.on_start_js_script(move |folder| {
            st.borrow_mut().send_cmd(
                "运行 JS 脚本",
                CoreCommand::StartJsScript {
                    folder_name: folder.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_stop_active_script(move || {
            st.borrow_mut()
                .send_cmd("停止脚本", CoreCommand::StopActiveScript);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_open_js_settings(move |folder| {
            if let Some(w) = w_weak.upgrade() {
                open_standalone_js_modal(&w, &mut st.borrow_mut(), &folder);
            }
        });
    }
    {
        let st = state.clone();
        window.on_add_js_to_group(move |folder| {
            let mut st = st.borrow_mut();
            let group = if !st.selected_group_name.is_empty() {
                st.selected_group_name.clone()
            } else if let Some(g) = st.last_snapshot.script_groups.first() {
                g.name.clone()
            } else {
                st.set_toast("请先在「配置组」页面创建一个配置组", true);
                return;
            };
            let name = st
                .last_snapshot
                .js_scripts
                .iter()
                .find(|s| s.folder_name == folder.as_str())
                .map(|s| s.name.clone())
                .unwrap_or_else(|| folder.to_string());
            st.send_cmd(
                "加入配置组",
                CoreCommand::AddScriptGroupProject {
                    group,
                    project_type: "Javascript".to_string(),
                    folder_name: folder.to_string(),
                    name,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_start_key_mouse_script(move |name| {
            st.borrow_mut().send_cmd(
                "运行键鼠脚本",
                CoreCommand::StartKeyMouseScript {
                    name: name.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_start_key_mouse_recording(move || {
            st.borrow_mut()
                .send_cmd("开始键鼠录制", CoreCommand::StartKeyMouseRecording);
        });
    }
    {
        let st = state.clone();
        window.on_stop_key_mouse_recording(move |name| {
            let trimmed = name.trim();
            let opt = (!trimmed.is_empty()).then(|| trimmed.to_string());
            st.borrow_mut().send_cmd(
                "停止键鼠录制",
                CoreCommand::StopKeyMouseRecording { name: opt },
            );
        });
    }

    // --- Pathing ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_pathing_dir(move || {
            if let Some(w) = w_weak.upgrade() {
                st.borrow_mut().send_cmd(
                    "设置寻路目录",
                    CoreCommand::SetPathingDir(w.get_pathing_dir().to_string()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_browse_pathing_dir(move || {
            st.borrow_mut()
                .send_cmd("浏览寻路目录", CoreCommand::BrowsePathingDir);
        });
    }
    {
        let st = state.clone();
        window.on_open_pathing_dir(move || {
            st.borrow_mut()
                .send_cmd("打开寻路目录", CoreCommand::OpenPathingDir);
        });
    }
    {
        let st = state.clone();
        window.on_browse_import_paths(move || {
            st.borrow_mut()
                .send_cmd("导入追踪路线", CoreCommand::BrowseImportPathingFiles);
        });
    }
    {
        let st = state.clone();
        window.on_refresh_paths(move || {
            st.borrow_mut()
                .send_cmd("刷新路线列表", CoreCommand::RefreshPaths);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_pathing_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                st.send_cmd(
                    "设置寻路次数",
                    CoreCommand::SetPathingRuns(parse_u32(&w.get_pathing_runs(), 1)),
                );
                st.send_cmd(
                    "设置寻路间隔",
                    CoreCommand::SetPathingLoopDelayMs(parse_u64(
                        &w.get_pathing_loop_delay_ms(),
                        1000,
                    )),
                );
                st.send_cmd(
                    "设置等待加载",
                    CoreCommand::SetPathingWaitForLoading(w.get_pathing_wait_loading()),
                );
                st.send_cmd(
                    "设置自动拾取",
                    CoreCommand::SetPathingAutoPick(w.get_pathing_auto_pick()),
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_path_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let snap = st.last_snapshot.clone();
                sync_paths_to_window(&w, &mut st, &snap, true);
            }
        });
    }
    {
        let st = state.clone();
        window.on_select_path(move |file_path| {
            st.borrow_mut().send_cmd(
                "选择追踪路线",
                CoreCommand::SelectPath {
                    file_path: file_path.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_add_path_to_group(move |file_path| {
            let mut st = st.borrow_mut();
            let group = if !st.selected_group_name.is_empty() {
                st.selected_group_name.clone()
            } else if let Some(g) = st.last_snapshot.script_groups.first() {
                g.name.clone()
            } else {
                st.set_toast("请先在「配置组」页面创建一个配置组", true);
                return;
            };
            let (folder_name, name) = file_path
                .rsplit_once('/')
                .or_else(|| file_path.rsplit_once('\\'))
                .map(|(d, f)| (d.to_string(), f.to_string()))
                .unwrap_or_else(|| (String::new(), file_path.to_string()));
            st.send_cmd(
                "路线加入配置组",
                CoreCommand::AddScriptGroupProject {
                    group,
                    project_type: "Pathing".to_string(),
                    folder_name,
                    name,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.on_start_pathing(move || {
            st.borrow_mut()
                .send_cmd("启动基础寻路", CoreCommand::StartBasicPathing);
        });
    }
    {
        let st = state.clone();
        window.on_stop_pathing(move || {
            st.borrow_mut()
                .send_cmd("停止寻路", CoreCommand::StopPathing);
        });
    }
    {
        let st = state.clone();
        window.on_start_single_path(move |file_path| {
            let mut st = st.borrow_mut();
            st.send_cmd(
                "选择追踪路线",
                CoreCommand::SelectPath {
                    file_path: file_path.to_string(),
                },
            );
            st.send_cmd("启动单条路线", CoreCommand::StartBasicPathing);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_js_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let snap = st.last_snapshot.clone();
                sync_js_scripts_to_window(&w, &mut st, &snap, true);
            }
        });
    }

    // --- Capture / CV / Input / Logs ---
    {
        let st = state.clone();
        window.on_set_capture_mode(move |idx| {
            let mode = match idx {
                1 => CaptureMode::Wgc,
                2 => CaptureMode::DwmSharedSurface,
                _ => CaptureMode::BitBlt,
            };
            st.borrow_mut()
                .send_cmd("切换抓图模式", CoreCommand::SetCaptureMode(mode));
        });
    }
    {
        let st = state.clone();
        window.on_set_preview_enabled(move |v| {
            st.borrow_mut()
                .send_cmd("切换实时预览", CoreCommand::SetPreviewEnabled(v));
        });
    }
    {
        let st = state.clone();
        window.on_set_capture_no_render(move |v| {
            st.borrow_mut()
                .send_cmd("无渲染抓帧开关", CoreCommand::SetCaptureNoRender(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_set_preview_fps(move || {
            if let Some(w) = w_weak.upgrade() {
                let fps = parse_u32(&w.get_preview_fps(), 10).clamp(1, 120);
                st.borrow_mut()
                    .send_cmd("设置预览帧率", CoreCommand::SetPreviewFps(fps));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_toggle_frame_recording(move || {
            let mut st = st.borrow_mut();
            if st.last_snapshot.frame_recording {
                st.send_cmd("停止帧录制", CoreCommand::StopFrameRecording);
            } else if let Some(w) = w_weak.upgrade() {
                st.send_cmd(
                    "开始帧录制",
                    CoreCommand::StartFrameRecording(w.get_record_dir_draft().to_string()),
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_toggle_frame_replaying(move || {
            let mut st = st.borrow_mut();
            if st.last_snapshot.frame_replaying {
                st.send_cmd("停止帧回放", CoreCommand::StopFrameReplay);
            } else if let Some(w) = w_weak.upgrade() {
                st.send_cmd(
                    "开始帧回放",
                    CoreCommand::StartFrameReplay(w.get_record_dir_draft().to_string()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_probe_minimap(move || {
            st.borrow_mut()
                .send_cmd("小地图 CV 探测", CoreCommand::ProbeMiniMapCv);
        });
    }
    {
        let st = state.clone();
        window.on_probe_bigmap(move || {
            st.borrow_mut()
                .send_cmd("大地图 SIFT 探测", CoreCommand::ProbeBigMapSift);
        });
    }
    {
        let st = state.clone();
        window.on_probe_ocr(move || {
            st.borrow_mut()
                .send_cmd("全屏 OCR 探测", CoreCommand::ProbeOcrScreen);
        });
    }
    {
        let st = state.clone();
        window.on_probe_reward_cards(move || {
            st.borrow_mut()
                .send_cmd("奖励结算探测", CoreCommand::ProbeRewardResultCards);
        });
    }
    {
        let st = state.clone();
        window.on_probe_expedition(move || {
            st.borrow_mut()
                .send_cmd("探索派遣探测", CoreCommand::ProbeExpeditionStatus);
        });
    }
    {
        let st = state.clone();
        window.on_probe_mining(move || {
            st.borrow_mut()
                .send_cmd("采矿探测", CoreCommand::ProbeMining);
        });
    }
    {
        let st = state.clone();
        window.on_begin_hotkey_capture(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                st.borrow_mut()
                    .send_cmd("开始捕获热键", CoreCommand::BeginHotkeyCapture(Some(action)));
            }
        });
    }
    {
        let st = state.clone();
        window.on_cancel_hotkey_capture(move || {
            st.borrow_mut()
                .send_cmd("取消热键捕获", CoreCommand::BeginHotkeyCapture(None));
        });
    }
    {
        let st = state.clone();
        window.on_reset_hotkey(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                st.borrow_mut()
                    .send_cmd("重置热键", CoreCommand::ResetHotkey { action });
            }
        });
    }
    {
        let st = state.clone();
        window.on_clear_hotkey(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                st.borrow_mut()
                    .send_cmd("清空热键", CoreCommand::ClearHotkey { action });
            }
        });
    }
    {
        let st = state.clone();
        window.on_reset_all_hotkeys(move || {
            st.borrow_mut()
                .send_cmd("全部恢复默认热键", CoreCommand::ResetAllHotkeys);
        });
    }
    {
        let st = state.clone();
        window.on_test_input_key(move |vk| {
            st.borrow_mut()
                .send_cmd("测试按键输入", CoreCommand::TestInputKey { vk: vk as u16 });
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_log_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                sync_logs_to_window(&w, &mut st.borrow_mut(), true);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_clear_logs(move || {
            let mut st = st.borrow_mut();
            st.logs.clear();
            if let Some(w) = w_weak.upgrade() {
                sync_logs_to_window(&w, &mut st, true);
            }
        });
    }
    {
        let st = state.clone();
        window.on_open_log_dir(move || {
            st.borrow_mut()
                .send_cmd("打开日志目录", CoreCommand::OpenLogDir);
        });
    }
    {
        let st = state.clone();
        window.on_export_diagnostic_bundle(move || {
            st.borrow_mut()
                .send_cmd("导出诊断包", CoreCommand::ExportDiagnosticBundle);
        });
    }

    // --- Settings ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_general_settings(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                st.send_cmd(
                    "设置首选进程",
                    CoreCommand::SetPreferredProcess(w.get_preferred_process().to_string()),
                );
                st.send_cmd(
                    "设置资源目录",
                    CoreCommand::SetAssetsDir(w.get_assets_dir().to_string()),
                );
                st.send_cmd(
                    "设置失焦恢复",
                    CoreCommand::SetRestoreFocusOnLost(w.get_restore_focus_on_lost()),
                );
                let gray_mode = if w.get_map_gray_mode_idx() == 1 {
                    "resident"
                } else {
                    "lazy"
                };
                st.send_cmd(
                    "设置灰度缓存模式",
                    CoreCommand::SetMapGrayMode(gray_mode.to_string()),
                );
                st.send_cmd(
                    "设置 E 技能分类",
                    CoreCommand::SetEnableESkillClassify(w.get_enable_e_skill_classify()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_telemetry(move |v| {
            st.borrow_mut()
                .send_cmd("遥测录制开关", CoreCommand::SetTelemetryJsonlEnabled(v));
        });
    }
    {
        let st = state.clone();
        window.on_open_traces_dir(move || {
            st.borrow_mut()
                .send_cmd("打开 Traces 目录", CoreCommand::OpenTracesDir);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_task_limits(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let mut lim: TaskLimitsConfig = st.last_snapshot.config.task_limits.clone();
                lim.reward_claim_max_clicks = parse_usize(&w.get_limit_reward_clicks(), 30);
                lim.reward_claim_timeout_ms = parse_u64(&w.get_limit_reward_timeout(), 30_000);
                lim.auto_open_chest_timeout_ms = parse_u64(&w.get_limit_chest_timeout(), 60_000);
                lim.auto_wood_total_timeout_ms = parse_u64(&w.get_limit_wood_timeout(), 120_000);
                lim.fishing_total_timeout_ms = parse_u64(&w.get_limit_fishing_timeout(), 300_000);
                lim.mining_total_timeout_ms = parse_u64(&w.get_limit_mining_timeout(), 180_000);
                lim.mining_max_shots = parse_u8(&w.get_limit_mining_shots(), 3);
                st.send_cmd("保存任务超时与上限", CoreCommand::SetTaskLimits(lim));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_notification_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = st.borrow_mut();
                let mut n: NotificationConfig = st.last_snapshot.config.notification.clone();
                n.allow_js_http = w.get_notify_allow_js_http();
                n.js_notification_enabled = w.get_notify_js_enabled();
                n.include_task_events = w.get_notify_include_task_events();
                n.server_time_offset_minutes = parse_i32(&w.get_notify_server_tz_offset(), 480);
                n.webhook_enabled = w.get_notify_webhook_enabled();
                n.webhook_endpoint = w.get_notify_webhook_url().to_string();
                n.discord_enabled = w.get_notify_discord_enabled();
                n.discord_webhook_url = w.get_notify_discord_url().to_string();
                n.feishu_enabled = w.get_notify_feishu_enabled();
                n.feishu_webhook_url = w.get_notify_feishu_url().to_string();
                n.bark_enabled = w.get_notify_bark_enabled();
                n.bark_api_endpoint = w.get_notify_bark_endpoint().to_string();
                n.bark_device_keys = w.get_notify_bark_keys().to_string();
                n.telegram_enabled = w.get_notify_telegram_enabled();
                n.telegram_bot_token = w.get_notify_telegram_token().to_string();
                n.telegram_chat_id = w.get_notify_telegram_chat_id().to_string();
                st.send_cmd("保存通知配置", CoreCommand::SetNotificationConfig(n));
            }
        });
    }
    {
        let st = state.clone();
        window.on_test_notification(move |ch| {
            st.borrow_mut().send_cmd(
                format!("测试通知 ({ch})"),
                CoreCommand::TestNotification {
                    channel: ch.to_string(),
                },
            );
        });
    }

    // --- Settings Modal ---
    {
        let st = state.clone();
        window.on_update_modal_field_str(move |idx, val| {
            let mut st = st.borrow_mut();
            if let Some(modal) = &mut st.settings_modal
                && let Some(ctrl) = modal.controls.get(idx as usize)
                && let Some(obj) = modal.values.as_object_mut()
            {
                obj.insert(ctrl.name.clone(), serde_json::Value::String(val.to_string()));
            }
        });
    }
    {
        let st = state.clone();
        window.on_update_modal_field_bool(move |idx, val| {
            let mut st = st.borrow_mut();
            if let Some(modal) = &mut st.settings_modal
                && let Some(ctrl) = modal.controls.get(idx as usize)
                && let Some(obj) = modal.values.as_object_mut()
            {
                obj.insert(ctrl.name.clone(), serde_json::Value::Bool(val));
            }
        });
    }
    {
        let st = state.clone();
        window.on_update_modal_field_opt(move |idx, opt_idx| {
            let mut st = st.borrow_mut();
            if let Some(modal) = &mut st.settings_modal
                && let Some(ctrl) = modal.controls.get(idx as usize)
                && let Some(opt) = ctrl.options.get(opt_idx as usize)
                && let Some(obj) = modal.values.as_object_mut()
            {
                obj.insert(ctrl.name.clone(), serde_json::Value::String(opt.clone()));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_save_settings_modal(move || {
            let mut st = st.borrow_mut();
            let Some(modal) = st.settings_modal.take() else {
                return;
            };
            let run_num = w_weak
                .upgrade()
                .map(|w| parse_i32(&w.get_settings_modal_run_num(), modal.run_num).max(1))
                .unwrap_or(modal.run_num);
            match modal.target {
                SettingsModalTarget::StandaloneJs { folder_name } => {
                    st.send_cmd(
                        "保存 JS 参数",
                        CoreCommand::SaveJsStandaloneSettings {
                            folder_name,
                            settings: modal.values,
                        },
                    );
                }
                SettingsModalTarget::GroupProject {
                    group,
                    index,
                    has_params,
                } => {
                    st.send_cmd(
                        "更新配置组项目",
                        CoreCommand::UpdateScriptGroupProject {
                            group,
                            index,
                            run_num,
                            js_script_settings: has_params.then_some(modal.values),
                        },
                    );
                }
            }
        });
    }
}

fn open_standalone_js_modal(w: &AppWindow, st: &mut UiState, folder: &str) {
    let Some(js) = st
        .last_snapshot
        .js_scripts
        .iter()
        .find(|s| s.folder_name == folder)
        .cloned()
    else {
        return;
    };
    let mut values = if js.user_settings.is_object() {
        js.user_settings.clone()
    } else {
        serde_json::json!({})
    };
    let fields = build_modal_fields(&js.controls, &mut values);
    st.settings_modal = Some(SettingsEditModal {
        title: format!("JS 脚本参数 · {}", js.name),
        target: SettingsModalTarget::StandaloneJs {
            folder_name: js.folder_name.clone(),
        },
        controls: js.controls,
        values,
        run_num: 1,
    });
    w.set_settings_modal_title(SharedString::from(format!("JS 脚本参数 · {}", js.name)));
    w.set_settings_modal_show_run_num(false);
    w.set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    w.set_settings_modal_open(true);
}

fn open_group_project_modal(w: &AppWindow, st: &mut UiState, group: &str, index: i32) {
    let Some(proj) = st
        .last_snapshot
        .script_groups
        .iter()
        .find(|g| g.name == group)
        .and_then(|g| g.projects.iter().find(|p| p.index == index))
        .cloned()
    else {
        return;
    };
    let js_opt = if proj.project_type == "Javascript" {
        st.last_snapshot
            .js_scripts
            .iter()
            .find(|s| s.folder_name == proj.folder_name)
            .cloned()
    } else {
        None
    };
    let (controls, mut values, has_params) = if let Some(js) = js_opt {
        let v = proj
            .js_script_settings
            .filter(|v| v.is_object())
            .unwrap_or_else(|| {
                if js.user_settings.is_object() {
                    js.user_settings.clone()
                } else {
                    serde_json::json!({})
                }
            });
        (js.controls, v, true)
    } else {
        (Vec::new(), serde_json::json!({}), false)
    };
    let fields = build_modal_fields(&controls, &mut values);
    let title = format!("编辑配置组项目 · {}", proj.name);
    st.settings_modal = Some(SettingsEditModal {
        title: title.clone(),
        target: SettingsModalTarget::GroupProject {
            group: group.to_string(),
            index,
            has_params,
        },
        controls,
        values,
        run_num: proj.run_num,
    });
    w.set_settings_modal_title(SharedString::from(title));
    w.set_settings_modal_show_run_num(true);
    w.set_settings_modal_run_num(SharedString::from(proj.run_num.to_string()));
    w.set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    w.set_settings_modal_open(true);
}

fn build_modal_fields(
    controls: &[bgi_control::JsSettingControlSummary],
    values: &mut serde_json::Value,
) -> Vec<JsSettingField> {
    let obj = values.as_object_mut();
    controls
        .iter()
        .map(|c| {
            let cur = obj
                .as_ref()
                .and_then(|m| m.get(&c.name))
                .or(c.default.as_ref());
            let str_val = cur
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let bool_val = cur.and_then(|v| v.as_bool()).unwrap_or(false);
            let sel_opt = c
                .options
                .iter()
                .position(|o| *o == str_val)
                .unwrap_or(0) as i32;
            let opts: Vec<SharedString> = c
                .options
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect();
            JsSettingField {
                name: SharedString::from(c.name.as_str()),
                control_type: SharedString::from(c.control_type.as_str()),
                label: SharedString::from(if c.label.is_empty() {
                    c.name.as_str()
                } else {
                    c.label.as_str()
                }),
                str_val: SharedString::from(str_val),
                bool_val,
                options: ModelRc::from(Rc::new(VecModel::from(opts))),
                selected_option: sel_opt,
            }
        })
        .collect()
}

fn build_auto_fight_config(w: &AppWindow, st: &UiState) -> AutoFightConfig {
    let mut cfg = st.last_snapshot.config.auto_fight.clone();
    let idx = w.get_fight_strategy_idx();
    cfg.strategy_name = if idx > 0 {
        st.last_snapshot
            .fight_strategies
            .get((idx - 1) as usize)
            .cloned()
            .unwrap_or_default()
    } else {
        String::new()
    };
    cfg.team_names = w.get_fight_team_names().to_string();
    cfg.timeout_secs = parse_u64(&w.get_fight_timeout_secs(), 120);
    cfg.finish_detect_enabled = w.get_fight_finish_detect();
    cfg.fast_check_enabled = w.get_fight_fast_check();
    cfg.kazuha_pickup_enabled = w.get_fight_kazuha_pickup();
    cfg.pick_drops_after_fight_enabled = w.get_fight_pick_drops();
    cfg.guardian_slot = parse_u8(&w.get_fight_guardian_slot(), 0).min(4);
    cfg
}

fn build_auto_domain_config(w: &AppWindow, st: &UiState) -> AutoDomainConfig {
    let mut cfg = st.last_snapshot.config.auto_domain.clone();
    let idx = w.get_domain_idx() as usize;
    if let Some(name) = st.last_snapshot.domain_names.get(idx) {
        cfg.domain_name = name.clone();
    }
    cfg.rounds = parse_u32(&w.get_domain_rounds(), 0);
    cfg.party_name = w.get_domain_party_name().to_string();
    cfg.prefer_condensed = w.get_domain_prefer_condensed();
    cfg.use_transient_resin = w.get_domain_use_transient();
    cfg.use_fragile_resin = w.get_domain_use_fragile();
    cfg.auto_salvage = w.get_domain_auto_salvage();
    cfg
}

fn build_auto_boss_config(w: &AppWindow, st: &UiState) -> AutoBossConfig {
    let mut cfg = st.last_snapshot.config.auto_boss.clone();
    cfg.country = w.get_boss_country().to_string();
    cfg.boss_name = w.get_boss_name().to_string();
    cfg.rounds = parse_u32(&w.get_boss_rounds(), 2);
    cfg.return_to_statue_after_each = w.get_boss_return_statue();
    cfg
}

fn build_auto_stygian_config(w: &AppWindow, st: &UiState) -> AutoStygianConfig {
    let mut cfg = st.last_snapshot.config.auto_stygian.clone();
    cfg.rounds = parse_u32(&w.get_stygian_rounds(), 3);
    cfg.prefer_condensed = w.get_stygian_prefer_condensed();
    cfg
}

fn build_one_dragon_config(w: &AppWindow, st: &UiState) -> OneDragonConfig {
    let mut cfg = st.last_snapshot.config.one_dragon.clone();
    cfg.profile_name = w.get_one_dragon_profile().to_string();
    cfg.notify_on_complete = w.get_one_dragon_notify();
    cfg
}

fn build_leyline_config(w: &AppWindow, st: &UiState) -> AutoLeyLineConfig {
    let mut cfg = st.last_snapshot.config.auto_ley_line.clone();
    cfg.country = w.get_leyline_country().to_string();
    cfg.ley_line_type = w.get_leyline_type().to_string();
    cfg.count = parse_u32(&w.get_leyline_count(), 4);
    cfg.prefer_condensed = w.get_leyline_prefer_condensed();
    cfg
}

fn parse_u64(s: &str, default: u64) -> u64 {
    s.trim().parse().unwrap_or(default)
}
fn parse_u32(s: &str, default: u32) -> u32 {
    s.trim().parse().unwrap_or(default)
}
fn parse_u8(s: &str, default: u8) -> u8 {
    s.trim().parse().unwrap_or(default)
}
fn parse_i32(s: &str, default: i32) -> i32 {
    s.trim().parse().unwrap_or(default)
}
fn parse_usize(s: &str, default: usize) -> usize {
    s.trim().parse().unwrap_or(default)
}
fn parse_f32(s: &str, default: f32) -> f32 {
    s.trim().parse().unwrap_or(default)
}

fn parse_salvage_max_star(s: &str) -> Result<u8, &'static str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("请输入 1 到 4 之间的整数星级");
    }
    match trimmed.parse::<u8>() {
        Ok(v) if (1..=4).contains(&v) => Ok(v),
        _ => Err("分解最大星级必须是 1 到 4 之间的整数（禁止 5 星）"),
    }
}

fn open_confirm_dialog(
    w: &AppWindow,
    st: &mut UiState,
    action: PendingConfirmAction,
    title: &str,
    message: &str,
    confirm_label: &str,
    danger: bool,
) {
    st.pending_confirm = Some(action);
    w.set_confirm_dialog_title(SharedString::from(title));
    w.set_confirm_dialog_message(SharedString::from(message));
    w.set_confirm_dialog_confirm_label(SharedString::from(confirm_label));
    w.set_confirm_dialog_danger(danger);
    w.set_confirm_dialog_open(true);
}

fn build_command_palette_items(st: &UiState, query: &str) -> Vec<CommandPaletteItem> {
    let q = query.trim().to_lowercase();
    let mut entries: Vec<(&str, String, String, &str)> = vec![
        ("nav:home", "前往：主页".into(), "窗口绑定与原神启动".into(), "导航"),
        ("nav:triggers", "前往：触发器".into(), "自动拾取/剧情/技能 CD/遮罩".into(), "导航"),
        ("nav:tasks", "前往：独立任务".into(), "战斗/秘境/首领/音游/宏".into(), "导航"),
        ("nav:repo", "前往：脚本仓库".into(), "索引更新与脚本订阅".into(), "导航"),
        ("nav:script_group", "前往：配置组".into(), "批量调度与任务编排".into(), "导航"),
        ("nav:scripts", "前往：脚本列表".into(), "JS 脚本与键鼠宏".into(), "导航"),
        ("nav:pathing", "前往：追踪路线".into(), "路线筛选与单条/基础寻路".into(), "导航"),
        ("nav:capture", "前往：抓图与 CV".into(), "抓图模式/实时预览/CV 探测".into(), "导航"),
        ("nav:input", "前往：热键与输入".into(), "全局热键与按键测试".into(), "导航"),
        ("nav:logs", "前往：运行日志".into(), "日志筛选与诊断包导出".into(), "导航"),
        ("nav:settings", "前往：设置".into(), "通用设置/任务限制/通知".into(), "导航"),
        ("act:emergency_stop", "全局急停".into(), "立即停止当前运行的任务".into(), "操作"),
        ("act:refresh_windows", "刷新目标窗口".into(), "重新枚举可用窗口".into(), "操作"),
        ("act:export_diag", "导出诊断包".into(), "打包日志与配置用于排查".into(), "操作"),
        ("act:toggle_theme", "切换深浅主题".into(), "在深色与浅色主题间切换".into(), "操作"),
    ];

    for g in &st.last_snapshot.script_groups {
        entries.push((
            "group_start",
            format!("启动配置组：{}", g.name),
            format!("共 {} 个项目", g.projects.len()),
            "配置组",
        ));
    }

    entries
        .into_iter()
        .filter(|(_, title, subtitle, category)| {
            if q.is_empty() {
                return true;
            }
            title.to_lowercase().contains(&q)
                || subtitle.to_lowercase().contains(&q)
                || category.to_lowercase().contains(&q)
        })
        .take(30)
        .map(|(id, title, subtitle, category)| {
            let item_id = if id == "group_start" {
                let name = title.strip_prefix("启动配置组：").unwrap_or(&title);
                format!("group:{name}")
            } else {
                id.to_string()
            };
            CommandPaletteItem {
                id: SharedString::from(item_id),
                title: SharedString::from(title),
                subtitle: SharedString::from(subtitle),
                category: SharedString::from(category),
            }
        })
        .collect()
}

fn execute_command_palette(w: &AppWindow, st: &mut UiState, id: &str) {
    if let Some(tab) = id.strip_prefix("nav:") {
        let nav = match tab {
            "home" => NavTab::Home,
            "triggers" => NavTab::Triggers,
            "tasks" => NavTab::Tasks,
            "repo" => NavTab::Repo,
            "script_group" => NavTab::ScriptGroup,
            "scripts" => NavTab::Scripts,
            "pathing" => NavTab::Pathing,
            "capture" => NavTab::Capture,
            "input" => NavTab::Input,
            "logs" => NavTab::Logs,
            "settings" => NavTab::Settings,
            _ => return,
        };
        w.set_active_tab(nav.index());
    } else if let Some(group_name) = id.strip_prefix("group:") {
        st.send_cmd(
            "启动配置组",
            CoreCommand::StartScriptGroup {
                name: group_name.to_string(),
                from_index: None,
            },
        );
    } else {
        match id {
            "act:emergency_stop" => st.send_cmd("全局急停", CoreCommand::EmergencyStop),
            "act:refresh_windows" => st.send_cmd("刷新窗口列表", CoreCommand::RefreshWindows),
            "act:export_diag" => st.send_cmd("导出诊断包", CoreCommand::ExportDiagnosticBundle),
            "act:toggle_theme" => {
                let dark = !w.global::<Theme>().get_dark();
                w.global::<Theme>().set_dark(dark);
                w.set_dark_theme(dark);
                st.send_cmd("切换深浅主题", CoreCommand::SetDarkTheme { dark });
                if let Some(hook) = st.on_theme_changed.borrow().as_ref() {
                    hook(dark);
                }
            }
            _ => {}
        }
    }
}

