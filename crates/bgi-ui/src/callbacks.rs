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
    parse_hotkey_action, sync_logs_to_window, sync_paths_to_window, sync_repo_entries_to_window,
    sync_script_groups_to_window,
};
use crate::{AppWindow, JsSettingField, SettingsEditModal, SettingsModalTarget, UiState};

pub(crate) fn wire_callbacks(
    window: &AppWindow,
    state: Rc<RefCell<UiState>>,
    on_quit: Box<dyn Fn()>,
) {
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
    window.on_quit_app(move || {
        on_quit();
    });
    window.on_toggle_theme(|_dark| {});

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
                let cfg = MapMaskConfig {
                    enabled: w.get_map_mask_enabled(),
                    show_waypoints: w.get_map_mask_waypoints(),
                    show_domains: w.get_map_mask_domains(),
                    custom_markers_json: w.get_map_mask_custom_json().to_string(),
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
                let cfg = MacroConfig {
                    enhance_wait_delay_ms: parse_u64(&w.get_macro_enhance_delay_ms(), 100),
                    turn_around_mouse_dx: parse_i32(&w.get_macro_turn_dx(), 200),
                    salvage_max_star: parse_u8(&w.get_macro_salvage_max_star(), 4),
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
            let max_star = w_weak
                .upgrade()
                .map(|w| parse_u8(&w.get_macro_salvage_max_star(), 4))
                .unwrap_or(4);
            st.borrow_mut().send_cmd(
                "执行圣遗物分解",
                CoreCommand::StartArtifactSalvageExecute { max_star },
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
        window.on_reset_repo(move || {
            st.borrow_mut()
                .send_cmd("重置脚本仓库", CoreCommand::ResetScriptRepo);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_repo_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let st = st.borrow();
                sync_repo_entries_to_window(&w, &st.last_snapshot);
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
        window.on_delete_group(move |name| {
            st.borrow_mut().send_cmd(
                "删除配置组",
                CoreCommand::DeleteScriptGroup {
                    name: name.to_string(),
                },
            );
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
                let st = st.borrow();
                sync_paths_to_window(&w, &st.last_snapshot);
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
                sync_logs_to_window(&w, &st.borrow());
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
                sync_logs_to_window(&w, &st);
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
