use std::rc::Rc;

use bgi_control::{
    AutoPickListMode, AutoSkipOptionMode, CaptureMode, HotkeyAction, LogLevel, TaskOutcome,
    TaskState, UiSnapshot,
};
use slint::{Color, ModelRc, SharedString, VecModel};

use crate::{
    AppWindow, GroupProjectItem, HotkeyItem, JsScriptItem, LeaseItem, LogItem, OneDragonStepRow,
    PathItem, RepoItem, ScriptGroupItem, UiState,
};

pub(crate) fn apply_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    first_hydrate: bool,
) {
    // Status summary & top bar
    let task_busy = snap.task_state.is_task_active()
        || snap.script_group_progress.is_some()
        || snap.active_script_name.is_some();
    w.set_pip_active(snap.pip_active);
    w.set_capturer_active(snap.capturer_active);
    w.set_triggers_active(snap.triggers_active);
    w.set_task_busy(task_busy);
    w.set_raw_input_active(snap.raw_input_active);
    w.set_raw_input_error(SharedString::from(
        snap.raw_input_error.as_deref().unwrap_or(""),
    ));
    w.set_last_raw_key(SharedString::from(
        snap.last_raw_key.as_deref().unwrap_or(""),
    ));
    w.set_preview_enabled(snap.preview_enabled);
    w.set_frame_recording(snap.frame_recording);
    w.set_frame_replaying(snap.frame_replaying);
    w.set_key_mouse_recording(snap.key_mouse_recording);

    let (status_text, dot_color) = format_status_summary(snap);
    w.set_status_summary(SharedString::from(status_text));
    w.set_status_dot_color(dot_color);

    let win_label = snap
        .selected_window
        .as_ref()
        .map(|win| format!("{} ({}x{})", win.title, win.width, win.height))
        .unwrap_or_else(|| "未选择窗口".to_string());
    w.set_selected_window_label(SharedString::from(win_label));
    w.set_active_task_label(SharedString::from(format_task_label(snap)));
    w.set_capture_fps_text(SharedString::from(format!(
        "{:.1} FPS ({:.1}ms)",
        snap.capture_stats.measured_fps, snap.capture_stats.last_capture_ms
    )));
    w.set_capture_stats_text(SharedString::from(format!(
        "{}x{} · {:.1} FPS · {:.1}ms · 共 {} 帧",
        snap.capture_stats.source_width,
        snap.capture_stats.source_height,
        snap.capture_stats.measured_fps,
        snap.capture_stats.last_capture_ms,
        snap.capture_stats.captured_frames
    )));

    // Badges
    let cfg = &snap.config;
    let enabled_triggers = [
        cfg.pathing_auto_pick,
        cfg.auto_skip,
        cfg.auto_eat,
        cfg.quick_teleport,
        cfg.auto_fishing_trigger,
    ]
    .into_iter()
    .filter(|v| *v)
    .count();
    w.set_trigger_badge(SharedString::from(format!("{enabled_triggers}/5")));
    w.set_group_badge(SharedString::from(snap.script_groups.len().to_string()));
    w.set_path_badge(SharedString::from(snap.paths.len().to_string()));
    w.set_path_count(snap.paths.len() as i32);
    w.set_group_count(snap.script_groups.len() as i32);
    w.set_js_script_count(snap.js_scripts.len() as i32);

    let repo_badge = if snap.repo_catalog.updatable_count > 0 {
        format!("+{}", snap.repo_catalog.updatable_count)
    } else if !snap.repo_catalog.subscribed_paths.is_empty() {
        snap.repo_catalog.subscribed_paths.len().to_string()
    } else {
        String::new()
    };
    w.set_repo_badge(SharedString::from(repo_badge));
    w.set_repo_has_dot(snap.repo_catalog.updating || snap.repo_catalog.updatable_count > 0);

    // Window selector options
    let mut win_opts = vec![SharedString::from("(自动/未选择)")];
    st.window_hwnds.clear();
    st.window_hwnds.push(None);
    let mut selected_idx = 0i32;
    let sel_hwnd = snap.selected_window.as_ref().map(|x| x.hwnd);
    for (i, cand) in snap.available_windows.iter().enumerate() {
        win_opts.push(SharedString::from(format!(
            "{} [{}]",
            cand.title, cand.process_name
        )));
        st.window_hwnds.push(Some(cand.hwnd));
        if sel_hwnd == Some(cand.hwnd) {
            selected_idx = (i + 1) as i32;
        }
    }
    w.set_window_options(ModelRc::from(Rc::new(VecModel::from(win_opts))));
    w.set_selected_window_idx(selected_idx);

    // Trigger leases
    let leases: Vec<LeaseItem> = snap
        .trigger_leases
        .iter()
        .map(|l| LeaseItem {
            id: l.id as i32,
            name: SharedString::from(l.name.as_str()),
            options_text: SharedString::from(l.options.to_string()),
        })
        .collect();
    w.set_trigger_leases(ModelRc::from(Rc::new(VecModel::from(leases))));

    // Fight strategies & domains
    let mut strat_opts = vec![SharedString::from("(自动按队伍选择)")];
    let mut strat_idx = 0i32;
    for (i, name) in snap.fight_strategies.iter().enumerate() {
        strat_opts.push(SharedString::from(name.as_str()));
        if !cfg.auto_fight.strategy_name.is_empty() && cfg.auto_fight.strategy_name == *name {
            strat_idx = (i + 1) as i32;
        }
    }
    w.set_fight_strategy_names(ModelRc::from(Rc::new(VecModel::from(strat_opts))));
    if first_hydrate {
        w.set_fight_strategy_idx(strat_idx);
    }

    let dom_opts: Vec<SharedString> = snap
        .domain_names
        .iter()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    let dom_idx = snap
        .domain_names
        .iter()
        .position(|d| *d == cfg.auto_domain.domain_name)
        .unwrap_or(0) as i32;
    w.set_domain_names(ModelRc::from(Rc::new(VecModel::from(dom_opts))));
    if first_hydrate {
        w.set_domain_idx(dom_idx);
    }

    // OneDragon steps
    let od_steps: Vec<OneDragonStepRow> = cfg
        .one_dragon
        .steps
        .iter()
        .map(|s| OneDragonStepRow {
            id: SharedString::from(s.id.as_str()),
            name: SharedString::from(s.name.as_str()),
            kind_label: SharedString::from(s.kind.default_name()),
            enabled: s.enabled,
        })
        .collect();
    w.set_one_dragon_steps(ModelRc::from(Rc::new(VecModel::from(od_steps))));

    // Character profile
    if let Some(prof) = &snap.last_character_profile {
        w.set_profile_captured_at(SharedString::from(prof.captured_at.as_str()));
        w.set_profile_summary(SharedString::from(prof.summary.as_str()));
        let details: Vec<SharedString> = prof
            .details
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect();
        w.set_profile_details(ModelRc::from(Rc::new(VecModel::from(details))));
    }

    // Task report & salvage preview report
    if let Some(rep) = &snap.last_task_report {
        let outcome = match rep.outcome {
            TaskOutcome::Success => "成功",
            TaskOutcome::Partial => "部分完成",
            TaskOutcome::Failed => "失败",
            TaskOutcome::Cancelled => "已取消",
        };
        let fail = rep
            .failure
            .as_deref()
            .map(|f| format!("\n错误原因: {f}"))
            .unwrap_or_default();
        w.set_last_report_summary(SharedString::from(format!(
            "任务: {} (#{}) | 结果: {} | 轮次: {}/{} | 阶段: {} | 耗时: {} ms{}",
            rep.task_name,
            rep.task_id,
            outcome,
            rep.runs_completed,
            rep.runs_requested,
            rep.stage,
            rep.elapsed_ms,
            fail
        )));
    }
    if let Some(salv) = &snap.last_salvage_preview_report {
        w.set_last_salvage_summary(SharedString::from(format!(
            "扫描页数: {} | 候选分解: {} 件 | 跳过(锁:{}, 五星:{}, 空:{}) | 停止原因: {:?}",
            salv.pages_seen,
            salv.candidates.len(),
            salv.skipped.locked,
            salv.skipped.five_star,
            salv.skipped.empty,
            salv.stop_reason
        )));
    }

    // Repo status & entries
    w.set_repo_ready(snap.repo_catalog.repo_ready);
    w.set_repo_updating(snap.repo_catalog.updating);
    w.set_repo_folder_name(SharedString::from(snap.repo_catalog.repo_folder_name.as_str()));
    w.set_repo_time(SharedString::from(snap.repo_catalog.repo_time.as_str()));
    w.set_repo_progress_text(SharedString::from(snap.repo_catalog.progress_text.as_str()));
    w.set_repo_updatable_count(snap.repo_catalog.updatable_count as i32);
    w.set_repo_subscribed_count(snap.repo_catalog.subscribed_paths.len() as i32);
    sync_repo_entries_to_window(w, snap);

    // Script groups
    if st.selected_group_name.is_empty()
        && let Some(first) = snap.script_groups.first()
    {
        st.selected_group_name = first.name.clone();
    } else if !st.selected_group_name.is_empty()
        && !snap
            .script_groups
            .iter()
            .any(|g| g.name == st.selected_group_name)
    {
        st.selected_group_name = snap
            .script_groups
            .first()
            .map(|g| g.name.clone())
            .unwrap_or_default();
    }
    sync_script_groups_to_window(w, st, snap);

    // Scripts
    let active_script = snap.active_script_name.as_deref().unwrap_or("");
    w.set_active_script_name(SharedString::from(active_script));
    let js_items: Vec<JsScriptItem> = snap
        .js_scripts
        .iter()
        .map(|s| JsScriptItem {
            folder_name: SharedString::from(s.folder_name.as_str()),
            name: SharedString::from(s.name.as_str()),
            version: SharedString::from(s.version.as_str()),
            description: SharedString::from(s.description.as_str()),
            has_settings: s.has_settings,
            running: active_script == s.folder_name || active_script == s.name,
        })
        .collect();
    w.set_js_scripts(ModelRc::from(Rc::new(VecModel::from(js_items))));

    let km_items: Vec<SharedString> = snap
        .key_mouse_scripts
        .iter()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    w.set_key_mouse_scripts(ModelRc::from(Rc::new(VecModel::from(km_items))));

    // Pathing
    w.set_active_path_file(SharedString::from(
        snap.active_path_file.as_deref().unwrap_or(""),
    ));
    w.set_pathing_running(matches!(
        snap.task_state,
        TaskState::Pathing { .. } | TaskState::Stopping { .. }
    ));
    sync_paths_to_window(w, snap);

    // CV Debug
    let cv = &snap.cv_debug;
    if cv.updated_seq > 0 {
        w.set_cv_debug_summary(SharedString::from(format!(
            "来源: {} | 坐标: ({:?}, {:?}) | 置信度: {:?} | 视角: {:?} | 朝向: {:?} | 耗时: {:?} ms",
            cv.source_label,
            cv.game_x,
            cv.game_y,
            cv.match_confidence,
            cv.camera_angle,
            cv.character_angle,
            cv.elapsed_ms
        )));
        w.set_cv_ocr_text(SharedString::from(cv.ocr_text.as_deref().unwrap_or("")));
    }

    // Hotkeys
    let hk_items: Vec<HotkeyItem> = cfg
        .hotkeys
        .iter()
        .map(|hk| HotkeyItem {
            action_id: SharedString::from(hotkey_action_id(hk.action)),
            label: SharedString::from(hk.action.label()),
            combo: SharedString::from(hk.display_combo()),
            capturing: snap.capturing_hotkey_for == Some(hk.action),
        })
        .collect();
    w.set_hotkeys(ModelRc::from(Rc::new(VecModel::from(hk_items))));

    // Runtime metrics
    let rm = &snap.runtime_metrics;
    w.set_runtime_metrics_summary(SharedString::from(format!(
        "提交: {} | 完成: {} | 丢弃: {} | 截止命中率: {:.1}% | 队列平均延迟: {} us\n抓帧均值: {:.2}ms | 识别均值: {:.2}ms | 决策均值: {:.2}ms | 输入均值: {:.2}ms",
        rm.submitted,
        rm.completed,
        rm.dropped,
        rm.deadline_hit_rate * 100.0,
        rm.average_queue_delay_us,
        avg_ms(rm.capture.total_ms, rm.capture.samples),
        avg_ms(rm.recognition.total_ms, rm.recognition.samples),
        avg_ms(rm.decision.total_ms, rm.decision.samples),
        avg_ms(rm.input.total_ms, rm.input.samples),
    )));

    // Hydrate editable draft fields on first load (don't overwrite mid-typing)
    if first_hydrate {
        hydrate_config_drafts(w, cfg);
    }
}

fn hydrate_config_drafts(w: &AppWindow, cfg: &bgi_control::CoreConfig) {
    // Home / GenshinStart
    w.set_linked_start_enabled(cfg.genshin_start.linked_start_enabled);
    w.set_auto_enter_game_enabled(cfg.genshin_start.auto_enter_game_enabled);
    w.set_auto_disable_hdr(cfg.genshin_start.auto_disable_hdr);
    w.set_genshin_install_path(SharedString::from(cfg.genshin_start.install_path.as_str()));
    w.set_genshin_start_args(SharedString::from(cfg.genshin_start.start_args.as_str()));

    // Triggers
    w.set_auto_pick_enabled(cfg.pathing_auto_pick);
    w.set_auto_pick_mode_idx(match cfg.auto_pick_mode {
        AutoPickListMode::Whitelist => 0,
        AutoPickListMode::Blacklist => 1,
    });
    w.set_auto_pick_fuzzy(cfg.auto_pick_fuzzy);
    w.set_auto_pick_rec_only(cfg.auto_pick_rec_only);
    w.set_auto_pick_key(SharedString::from(cfg.auto_pick_key.as_str()));
    w.set_auto_pick_custom_words(SharedString::from(cfg.auto_pick_custom_words.as_str()));

    w.set_auto_skip_enabled(cfg.auto_skip);
    w.set_auto_skip_quick_advance(cfg.auto_skip_quick_advance);
    w.set_auto_skip_interval_ms(SharedString::from(cfg.auto_skip_interval_ms.to_string()));
    w.set_auto_skip_option_mode_idx(match cfg.auto_skip_option_mode {
        AutoSkipOptionMode::Disabled => 0,
        AutoSkipOptionMode::First => 1,
        AutoSkipOptionMode::Last => 2,
    });
    w.set_auto_skip_option_delay_ms(SharedString::from(cfg.auto_skip_option_delay_ms.to_string()));
    w.set_auto_skip_submit_goods(cfg.auto_skip_submit_goods);
    w.set_auto_skip_custom_options(SharedString::from(cfg.auto_skip_custom_options.as_str()));

    w.set_auto_eat_enabled(cfg.auto_eat);
    w.set_auto_eat_recover_ms(SharedString::from(cfg.auto_eat_recover_cooldown_ms.to_string()));
    w.set_auto_eat_revive_ms(SharedString::from(cfg.auto_eat_revive_cooldown_ms.to_string()));

    w.set_quick_tp_enabled(cfg.quick_teleport);
    w.set_quick_tp_list_delay_ms(SharedString::from(
        cfg.quick_teleport_list_click_delay_ms.to_string(),
    ));
    w.set_quick_tp_panel_delay_ms(SharedString::from(
        cfg.quick_teleport_wait_panel_delay_ms.to_string(),
    ));
    w.set_quick_tp_require_alt(cfg.quick_teleport_require_alt);
    w.set_auto_fishing_trigger_enabled(cfg.auto_fishing_trigger);

    w.set_skill_cd_enabled(cfg.skill_cd.enabled);
    w.set_skill_cd_trigger_on_use(cfg.skill_cd.trigger_on_skill_use);
    w.set_skill_cd_hide_zero(cfg.skill_cd.hide_when_zero);
    w.set_skill_cd_px(SharedString::from(cfg.skill_cd.px.to_string()));
    w.set_skill_cd_py(SharedString::from(cfg.skill_cd.py.to_string()));
    w.set_skill_cd_gap(SharedString::from(cfg.skill_cd.gap.to_string()));
    w.set_skill_cd_scale(SharedString::from(cfg.skill_cd.scale.to_string()));
    w.set_skill_cd_rules(SharedString::from(cfg.skill_cd.custom_cd_rules.as_str()));

    w.set_map_mask_enabled(cfg.map_mask.enabled);
    w.set_map_mask_waypoints(cfg.map_mask.show_waypoints);
    w.set_map_mask_domains(cfg.map_mask.show_domains);
    w.set_map_mask_custom_json(SharedString::from(cfg.map_mask.custom_markers_json.as_str()));

    w.set_html_mask_enabled(cfg.html_mask.enabled);
    w.set_html_mask_click_through(cfg.html_mask.click_through);
    w.set_html_mask_template(SharedString::from(cfg.html_mask.template_text.as_str()));

    // Tasks
    w.set_fight_team_names(SharedString::from(cfg.auto_fight.team_names.as_str()));
    w.set_fight_timeout_secs(SharedString::from(cfg.auto_fight.timeout_secs.to_string()));
    w.set_fight_finish_detect(cfg.auto_fight.finish_detect_enabled);
    w.set_fight_fast_check(cfg.auto_fight.fast_check_enabled);
    w.set_fight_kazuha_pickup(cfg.auto_fight.kazuha_pickup_enabled);
    w.set_fight_pick_drops(cfg.auto_fight.pick_drops_after_fight_enabled);
    w.set_fight_guardian_slot(SharedString::from(cfg.auto_fight.guardian_slot.to_string()));

    w.set_domain_rounds(SharedString::from(cfg.auto_domain.rounds.to_string()));
    w.set_domain_party_name(SharedString::from(cfg.auto_domain.party_name.as_str()));
    w.set_domain_prefer_condensed(cfg.auto_domain.prefer_condensed);
    w.set_domain_use_transient(cfg.auto_domain.use_transient_resin);
    w.set_domain_use_fragile(cfg.auto_domain.use_fragile_resin);
    w.set_domain_auto_salvage(cfg.auto_domain.auto_salvage);

    w.set_boss_country(SharedString::from(cfg.auto_boss.country.as_str()));
    w.set_boss_name(SharedString::from(cfg.auto_boss.boss_name.as_str()));
    w.set_boss_rounds(SharedString::from(cfg.auto_boss.rounds.to_string()));
    w.set_boss_return_statue(cfg.auto_boss.return_to_statue_after_each);
    w.set_stygian_rounds(SharedString::from(cfg.auto_stygian.rounds.to_string()));
    w.set_stygian_prefer_condensed(cfg.auto_stygian.prefer_condensed);

    w.set_one_dragon_profile(SharedString::from(cfg.one_dragon.profile_name.as_str()));
    w.set_one_dragon_notify(cfg.one_dragon.notify_on_complete);

    w.set_leyline_country(SharedString::from(cfg.auto_ley_line.country.as_str()));
    w.set_leyline_type(SharedString::from(cfg.auto_ley_line.ley_line_type.as_str()));
    w.set_leyline_count(SharedString::from(cfg.auto_ley_line.count.to_string()));
    w.set_leyline_prefer_condensed(cfg.auto_ley_line.prefer_condensed);
    w.set_redeem_codes_text(SharedString::from(cfg.redeem_codes.codes_text.as_str()));

    w.set_fishing_dry_run(cfg.fishing_dry_run);
    w.set_auto_cook_interval_ms(SharedString::from(cfg.auto_cook_interval_ms.to_string()));
    w.set_auto_cook_timeout_ms(SharedString::from(cfg.auto_cook_timeout_ms.to_string()));
    w.set_auto_cook_stop_on_recover(cfg.auto_cook_stop_on_recover);
    w.set_music_use_capture(cfg.auto_music.use_capture_pipeline);
    w.set_music_hold_min_ms(SharedString::from(cfg.auto_music.hold_min_ms.to_string()));
    w.set_macro_enhance_delay_ms(SharedString::from(
        cfg.macro_cfg.enhance_wait_delay_ms.to_string(),
    ));
    w.set_macro_turn_dx(SharedString::from(cfg.macro_cfg.turn_around_mouse_dx.to_string()));
    w.set_macro_salvage_max_star(SharedString::from(
        cfg.macro_cfg.salvage_max_star.to_string(),
    ));

    // Repo
    let ch_idx = match cfg.script_repo.selected_channel.as_str() {
        "CNB" => 0,
        "GitHub" => 1,
        "Gitee" => 2,
        _ => 3,
    };
    w.set_repo_channel_idx(ch_idx);
    w.set_repo_custom_url(SharedString::from(cfg.script_repo.custom_repo_url.as_str()));

    // Pathing
    w.set_pathing_dir(SharedString::from(cfg.pathing_dir.as_str()));
    w.set_pathing_runs(SharedString::from(cfg.pathing_runs.to_string()));
    w.set_pathing_loop_delay_ms(SharedString::from(cfg.pathing_loop_delay_ms.to_string()));
    w.set_pathing_wait_loading(cfg.pathing_wait_for_loading);
    w.set_pathing_auto_pick(cfg.pathing_auto_pick);

    // Capture
    w.set_capture_mode_idx(match cfg.capture_mode {
        CaptureMode::BitBlt => 0,
        CaptureMode::Wgc => 1,
        CaptureMode::DwmSharedSurface => 2,
    });
    w.set_capture_no_render(cfg.capture_only_no_render);
    w.set_preview_fps(SharedString::from(cfg.preview_fps.to_string()));

    // Settings
    w.set_preferred_process(SharedString::from(cfg.preferred_process.as_str()));
    w.set_assets_dir(SharedString::from(cfg.assets_dir.as_str()));
    w.set_restore_focus_on_lost(cfg.restore_focus_on_lost);
    w.set_map_gray_mode_idx(if cfg.map_gray_mode == "resident" { 1 } else { 0 });
    w.set_enable_e_skill_classify(cfg.enable_e_skill_classify);
    w.set_telemetry_jsonl_enabled(cfg.telemetry_jsonl_enabled);

    w.set_limit_reward_clicks(SharedString::from(
        cfg.task_limits.reward_claim_max_clicks.to_string(),
    ));
    w.set_limit_reward_timeout(SharedString::from(
        cfg.task_limits.reward_claim_timeout_ms.to_string(),
    ));
    w.set_limit_chest_timeout(SharedString::from(
        cfg.task_limits.auto_open_chest_timeout_ms.to_string(),
    ));
    w.set_limit_wood_timeout(SharedString::from(
        cfg.task_limits.auto_wood_total_timeout_ms.to_string(),
    ));
    w.set_limit_fishing_timeout(SharedString::from(
        cfg.task_limits.fishing_total_timeout_ms.to_string(),
    ));
    w.set_limit_mining_timeout(SharedString::from(
        cfg.task_limits.mining_total_timeout_ms.to_string(),
    ));
    w.set_limit_mining_shots(SharedString::from(
        cfg.task_limits.mining_max_shots.to_string(),
    ));

    let n = &cfg.notification;
    w.set_notify_allow_js_http(n.allow_js_http);
    w.set_notify_js_enabled(n.js_notification_enabled);
    w.set_notify_include_task_events(n.include_task_events);
    w.set_notify_server_tz_offset(SharedString::from(n.server_time_offset_minutes.to_string()));
    w.set_notify_webhook_enabled(n.webhook_enabled);
    w.set_notify_webhook_url(SharedString::from(n.webhook_endpoint.as_str()));
    w.set_notify_discord_enabled(n.discord_enabled);
    w.set_notify_discord_url(SharedString::from(n.discord_webhook_url.as_str()));
    w.set_notify_feishu_enabled(n.feishu_enabled);
    w.set_notify_feishu_url(SharedString::from(n.feishu_webhook_url.as_str()));
    w.set_notify_bark_enabled(n.bark_enabled);
    w.set_notify_bark_endpoint(SharedString::from(n.bark_api_endpoint.as_str()));
    w.set_notify_bark_keys(SharedString::from(n.bark_device_keys.as_str()));
    w.set_notify_telegram_enabled(n.telegram_enabled);
    w.set_notify_telegram_token(SharedString::from(n.telegram_bot_token.as_str()));
    w.set_notify_telegram_chat_id(SharedString::from(n.telegram_chat_id.as_str()));
}

pub(crate) fn sync_script_groups_to_window(w: &AppWindow, st: &UiState, snap: &UiSnapshot) {
    let groups: Vec<ScriptGroupItem> = snap
        .script_groups
        .iter()
        .map(|g| ScriptGroupItem {
            name: SharedString::from(g.name.as_str()),
            project_count: g.project_count as i32,
            enabled_count: g.enabled_count as i32,
            notify_on_complete: g.notify_on_complete,
            selected: g.name == st.selected_group_name,
        })
        .collect();
    w.set_script_groups(ModelRc::from(Rc::new(VecModel::from(groups))));
    w.set_selected_group_name(SharedString::from(st.selected_group_name.as_str()));

    if let Some(sel) = snap
        .script_groups
        .iter()
        .find(|g| g.name == st.selected_group_name)
    {
        w.set_selected_group_notify(sel.notify_on_complete);
        let projs: Vec<GroupProjectItem> = sel
            .projects
            .iter()
            .map(|p| GroupProjectItem {
                index: p.index,
                name: SharedString::from(p.name.as_str()),
                project_type: SharedString::from(p.project_type.as_str()),
                folder_name: SharedString::from(p.folder_name.as_str()),
                enabled: p.enabled,
                run_num: p.run_num,
                has_settings: p.project_type == "Javascript",
            })
            .collect();
        w.set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(projs))));
    } else {
        w.set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(Vec::new()))));
    }

    if let Some(prog) = &snap.script_group_progress {
        w.set_script_group_running(true);
        w.set_script_group_progress_text(SharedString::from(format!(
            "正在运行配置组「{}」 [{}/{}] · {} (第 {} 次)",
            prog.group_name,
            prog.project_index + 1,
            prog.project_total,
            prog.project_name,
            prog.run_num
        )));
    } else {
        w.set_script_group_running(false);
        w.set_script_group_progress_text(SharedString::new());
    }
}

pub(crate) fn sync_paths_to_window(w: &AppWindow, snap: &UiSnapshot) {
    let query = w.get_path_search_filter().to_lowercase();
    let active = snap.active_path_file.as_deref().unwrap_or("");
    let items: Vec<PathItem> = snap
        .paths
        .iter()
        .filter(|p| {
            query.is_empty()
                || p.name.to_lowercase().contains(&query)
                || p.file_path.to_lowercase().contains(&query)
        })
        .take(300)
        .map(|p| PathItem {
            name: SharedString::from(p.name.as_str()),
            file_path: SharedString::from(p.file_path.as_str()),
            folder: SharedString::from(
                p.file_path
                    .rsplit_once('/')
                    .or_else(|| p.file_path.rsplit_once('\\'))
                    .map(|(dir, _)| dir)
                    .unwrap_or(""),
            ),
            waypoint_count: p.waypoint_count as i32,
            supported_count: p.supported_count as i32,
            skipped_text: SharedString::from(p.skipped_actions.join(", ")),
            selected: false,
            active: p.file_path == active,
        })
        .collect();
    w.set_path_items(ModelRc::from(Rc::new(VecModel::from(items))));
}

pub(crate) fn sync_repo_entries_to_window(w: &AppWindow, snap: &UiSnapshot) {
    let cat = w.get_repo_category_filter();
    let query = w.get_repo_search_text().to_lowercase();
    let items: Vec<RepoItem> = snap
        .repo_catalog
        .entries
        .iter()
        .filter(|e| {
            let cat_ok = match cat {
                1 => e.category.eq_ignore_ascii_case("Pathing"),
                2 => e.category.eq_ignore_ascii_case("Javascript"),
                3 => e.category.eq_ignore_ascii_case("Combat"),
                4 => e.category.eq_ignore_ascii_case("Tcg"),
                5 => e.subscribed,
                6 => e.has_update,
                _ => true,
            };
            if !cat_ok {
                return false;
            }
            query.is_empty()
                || e.name.to_lowercase().contains(&query)
                || e.author.to_lowercase().contains(&query)
                || e.description.to_lowercase().contains(&query)
                || e.rel_path.to_lowercase().contains(&query)
        })
        .take(300)
        .map(|e| RepoItem {
            rel_path: SharedString::from(e.rel_path.as_str()),
            category: SharedString::from(e.category.as_str()),
            parent_folder: SharedString::from(e.parent_folder.as_str()),
            name: SharedString::from(e.name.as_str()),
            version: SharedString::from(e.version.as_str()),
            author: SharedString::from(e.author.as_str()),
            description: SharedString::from(e.description.as_str()),
            last_updated: SharedString::from(e.last_updated.as_str()),
            has_update: e.has_update,
            subscribed: e.subscribed,
        })
        .collect();
    w.set_repo_entries(ModelRc::from(Rc::new(VecModel::from(items))));
}

pub(crate) fn sync_logs_to_window(w: &AppWindow, st: &UiState) {
    // Recent 8 logs for Home
    let recent: Vec<LogItem> = st
        .logs
        .iter()
        .rev()
        .filter(|e| e.level.rank() >= LogLevel::Info.rank())
        .take(8)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(to_log_item)
        .collect();
    w.set_recent_logs(ModelRc::from(Rc::new(VecModel::from(recent))));

    // Filtered logs for LogsPage
    let min_rank = w.get_log_min_level_idx().clamp(0, 3) as u8;
    let query = w.get_log_filter_text().to_lowercase();
    let filtered: Vec<LogItem> = st
        .logs
        .iter()
        .rev()
        .filter(|e| {
            e.level.rank() >= min_rank
                && (query.is_empty()
                    || e.target.to_lowercase().contains(&query)
                    || e.message.to_lowercase().contains(&query))
        })
        .take(250)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(to_log_item)
        .collect();
    w.set_filtered_logs(ModelRc::from(Rc::new(VecModel::from(filtered))));
}

pub(crate) fn sync_raw_keys_to_window(w: &AppWindow, st: &UiState) {
    let keys: Vec<SharedString> = st
        .raw_keys
        .iter()
        .rev()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    w.set_raw_key_history(ModelRc::from(Rc::new(VecModel::from(keys))));
}

fn to_log_item(e: bgi_control::LogEntry) -> LogItem {
    LogItem {
        seq: e.seq as i32,
        timestamp: SharedString::from(e.timestamp),
        level: SharedString::from(e.level.tag()),
        level_rank: e.level.rank() as i32,
        target: SharedString::from(e.target),
        message: SharedString::from(e.message),
    }
}

fn format_status_summary(snap: &UiSnapshot) -> (String, Color) {
    if let Some(prog) = &snap.script_group_progress {
        return (
            format!(
                "配置组 · {} [{}/{}]",
                prog.group_name,
                prog.project_index + 1,
                prog.project_total
            ),
            Color::from_rgb_u8(56, 189, 248),
        );
    }
    if let Some(script) = &snap.active_script_name {
        return (
            format!("脚本 · {script}"),
            Color::from_rgb_u8(34, 197, 94),
        );
    }
    match &snap.task_state {
        TaskState::Idle => {
            if snap.capturer_active {
                ("截图与触发活跃".to_string(), Color::from_rgb_u8(34, 197, 94))
            } else {
                ("空闲".to_string(), Color::from_rgb_u8(100, 116, 139))
            }
        }
        TaskState::Previewing => ("实时预览中".to_string(), Color::from_rgb_u8(56, 189, 248)),
        TaskState::Error(e) => (format!("错误: {e}"), Color::from_rgb_u8(220, 56, 56)),
        other => (format_task_label_inner(other), Color::from_rgb_u8(245, 158, 11)),
    }
}

fn format_task_label(snap: &UiSnapshot) -> String {
    if let Some(prog) = &snap.script_group_progress {
        return format!("{} ({}/{})", prog.project_name, prog.project_index + 1, prog.project_total);
    }
    if let Some(script) = &snap.active_script_name {
        return format!("JS: {script}");
    }
    format_task_label_inner(&snap.task_state)
}

fn format_task_label_inner(ts: &TaskState) -> String {
    match ts {
        TaskState::Idle => "空闲".to_string(),
        TaskState::Previewing => "预览中".to_string(),
        TaskState::Pathing {
            task_name,
            current_index,
            total_points,
            ..
        } => format!("寻路「{task_name}」[{current_index}/{total_points}]"),
        TaskState::Stopping {
            task_name,
            current_index,
            total_points,
            ..
        } => format!("正在停止「{task_name}」[{current_index}/{total_points}]"),
        TaskState::Cooking { task_name, .. }
        | TaskState::ClaimingRewards { task_name, .. }
        | TaskState::OpeningChest { task_name, .. }
        | TaskState::AutoWood { task_name, .. }
        | TaskState::OneKeyExpedition { task_name, .. }
        | TaskState::SalvagePreview { task_name, .. }
        | TaskState::Fishing { task_name, .. }
        | TaskState::Mining { task_name, .. }
        | TaskState::Fighting { task_name, .. } => task_name.clone(),
        TaskState::Error(e) => format!("错误: {e}"),
    }
}

pub(crate) fn hotkey_action_id(a: HotkeyAction) -> &'static str {
    match a {
        HotkeyAction::StartStopPathing => "StartStopPathing",
        HotkeyAction::EmergencyStop => "EmergencyStop",
        HotkeyAction::TogglePreview => "TogglePreview",
        HotkeyAction::TestPing => "TestPing",
    }
}

pub(crate) fn parse_hotkey_action(id: &str) -> Option<HotkeyAction> {
    match id {
        "StartStopPathing" => Some(HotkeyAction::StartStopPathing),
        "EmergencyStop" => Some(HotkeyAction::EmergencyStop),
        "TogglePreview" => Some(HotkeyAction::TogglePreview),
        "TestPing" => Some(HotkeyAction::TestPing),
        _ => None,
    }
}

fn avg_ms(total: f32, samples: u64) -> f32 {
    if samples == 0 {
        0.0
    } else {
        total / samples as f32
    }
}
