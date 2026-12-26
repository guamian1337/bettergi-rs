use std::rc::Rc;

use bgi_control::{AutoPickListMode, AutoSkipOptionMode, CaptureMode, CoreConfig};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{AppWindow, HomeStore, PathingStore, RepoStore, CaptureStore, SettingsStore, TasksStore, TriggersStore};

pub(super) fn repo_channel_to_idx(channel: &str) -> i32 {
    match channel.trim() {
        "CNB" => 0,
        "GitHub" => 1,
        "Custom" | "自定义" => 2,
        _ => 2,
    }
}

pub(super) fn ui_render_mode_to_idx(mode: &str) -> i32 {
    match mode.trim().to_ascii_lowercase().as_str() {
        "auto" => 0,
        _ => 1,
    }
}

pub(super) fn wgc_readback_mode_to_idx(mode: &str) -> i32 {
    match mode.trim().to_ascii_lowercase().as_str() {
        "sync" => 1,
        "pingpong" => 2,
        _ => 0,
    }
}

pub(super) fn ocr_backend_to_idx(backend: &str) -> i32 {
    match backend.trim().to_ascii_lowercase().as_str() {
        "opencv" | "opencv_dnn" | "opencv-dnn" | "dnn" => 1,
        _ => 0,
    }
}

pub(super) fn opencv_threads_to_idx(threads: i32) -> i32 {
    match threads {
        1 => 1,
        2 => 2,
        4 => 3,
        _ => 0,
    }
}

pub(super) fn map_zoom_wheel_speed_to_idx(interval_ms: u64) -> i32 {
    match interval_ms {
        0..=2 => 4,
        3..=6 => 3,
        7..=11 => 2,
        12..=17 => 1,
        _ => 0,
    }
}

macro_rules! sync_field {
    ($prev:expr, $cond:expr, $body:block) => {
        if $prev.is_none_or(|p| $cond(p)) {
            $body
        }
    };
}

pub(super) fn hydrate_config_drafts(w: &AppWindow, cfg: &CoreConfig, prev: Option<&CoreConfig>) {
    // Theme (app.slint handles `changed dark-theme =>` to sync Theme.dark and Palette.color-scheme)
    sync_field!(prev, |p: &CoreConfig| p.dark_theme != cfg.dark_theme, {
        w.set_dark_theme(cfg.dark_theme);
    });

    // Home / GenshinStart
    sync_field!(
        prev,
        |p: &CoreConfig| p.genshin_start.linked_start_enabled
            != cfg.genshin_start.linked_start_enabled,
        {
            w.global::<HomeStore>().set_linked_start_enabled(cfg.genshin_start.linked_start_enabled);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.genshin_start.auto_enter_game_enabled
            != cfg.genshin_start.auto_enter_game_enabled,
        {
            w.global::<HomeStore>().set_auto_enter_game_enabled(cfg.genshin_start.auto_enter_game_enabled);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.genshin_start.auto_disable_hdr != cfg.genshin_start.auto_disable_hdr,
        {
            w.global::<HomeStore>().set_auto_disable_hdr(cfg.genshin_start.auto_disable_hdr);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.genshin_start.install_path != cfg.genshin_start.install_path,
        {
            w.global::<HomeStore>().set_genshin_install_path(SharedString::from(cfg.genshin_start.install_path.as_str()));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.genshin_start.start_args != cfg.genshin_start.start_args,
        {
            w.global::<HomeStore>().set_genshin_start_args(SharedString::from(cfg.genshin_start.start_args.as_str()));
        }
    );

    // Triggers: auto-pick & auto-skip
    sync_field!(prev, |p: &CoreConfig| p.pathing_auto_pick != cfg.pathing_auto_pick, {
        w.global::<TriggersStore>().set_auto_pick_enabled(cfg.pathing_auto_pick);
        w.global::<PathingStore>().set_pathing_auto_pick(cfg.pathing_auto_pick);
    });
    sync_field!(prev, |p: &CoreConfig| p.auto_pick_mode != cfg.auto_pick_mode, {
        w.global::<TriggersStore>().set_auto_pick_mode_idx(match cfg.auto_pick_mode {
            AutoPickListMode::Whitelist => 0,
            AutoPickListMode::Blacklist => 1,
        });
    });
    sync_field!(prev, |p: &CoreConfig| p.auto_pick_fuzzy != cfg.auto_pick_fuzzy, {
        w.global::<TriggersStore>().set_auto_pick_fuzzy(cfg.auto_pick_fuzzy);
    });
    sync_field!(prev, |p: &CoreConfig| p.auto_pick_rec_only != cfg.auto_pick_rec_only, {
        w.global::<TriggersStore>().set_auto_pick_rec_only(cfg.auto_pick_rec_only);
    });
    sync_field!(prev, |p: &CoreConfig| p.auto_pick_key != cfg.auto_pick_key, {
        w.global::<TriggersStore>().set_auto_pick_key(SharedString::from(cfg.auto_pick_key.as_str()));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_pick_custom_words != cfg.auto_pick_custom_words,
        {
            w.global::<TriggersStore>().set_auto_pick_custom_words(SharedString::from(cfg.auto_pick_custom_words.as_str()));
        }
    );

    sync_field!(prev, |p: &CoreConfig| p.auto_skip != cfg.auto_skip, {
        w.global::<TriggersStore>().set_auto_skip_enabled(cfg.auto_skip);
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_quick_advance != cfg.auto_skip_quick_advance,
        {
            w.global::<TriggersStore>().set_auto_skip_quick_advance(cfg.auto_skip_quick_advance);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_interval_ms != cfg.auto_skip_interval_ms,
        {
            w.global::<TriggersStore>().set_auto_skip_interval_ms(SharedString::from(cfg.auto_skip_interval_ms.to_string()));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_option_mode != cfg.auto_skip_option_mode,
        {
            w.global::<TriggersStore>().set_auto_skip_option_mode_idx(match cfg.auto_skip_option_mode {
                AutoSkipOptionMode::Disabled => 0,
                AutoSkipOptionMode::First => 1,
                AutoSkipOptionMode::Last => 2,
            });
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_option_delay_ms != cfg.auto_skip_option_delay_ms,
        {
            w.global::<TriggersStore>().set_auto_skip_option_delay_ms(SharedString::from(
                cfg.auto_skip_option_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_submit_goods != cfg.auto_skip_submit_goods,
        {
            w.global::<TriggersStore>().set_auto_skip_submit_goods(cfg.auto_skip_submit_goods);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_skip_custom_options != cfg.auto_skip_custom_options,
        {
            w.global::<TriggersStore>().set_auto_skip_custom_options(SharedString::from(
                cfg.auto_skip_custom_options.as_str(),
            ));
        }
    );

    // Triggers: auto-eat, quick teleport & overlays
    sync_field!(prev, |p: &CoreConfig| p.auto_eat != cfg.auto_eat, {
        w.global::<TriggersStore>().set_auto_eat_enabled(cfg.auto_eat);
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_eat_recover_cooldown_ms != cfg.auto_eat_recover_cooldown_ms,
        {
            w.global::<TriggersStore>().set_auto_eat_recover_ms(SharedString::from(
                cfg.auto_eat_recover_cooldown_ms.to_string(),
            ));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_eat_revive_cooldown_ms != cfg.auto_eat_revive_cooldown_ms,
        {
            w.global::<TriggersStore>().set_auto_eat_revive_ms(SharedString::from(
                cfg.auto_eat_revive_cooldown_ms.to_string(),
            ));
        }
    );

    sync_field!(prev, |p: &CoreConfig| p.quick_teleport != cfg.quick_teleport, {
        w.global::<TriggersStore>().set_quick_tp_enabled(cfg.quick_teleport);
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.quick_teleport_list_click_delay_ms
            != cfg.quick_teleport_list_click_delay_ms,
        {
            w.global::<TriggersStore>().set_quick_tp_list_delay_ms(SharedString::from(
                cfg.quick_teleport_list_click_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.quick_teleport_wait_panel_delay_ms
            != cfg.quick_teleport_wait_panel_delay_ms,
        {
            w.global::<TriggersStore>().set_quick_tp_panel_delay_ms(SharedString::from(
                cfg.quick_teleport_wait_panel_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.quick_teleport_require_alt != cfg.quick_teleport_require_alt,
        {
            w.global::<TriggersStore>().set_quick_tp_require_alt(cfg.quick_teleport_require_alt);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_fishing_trigger != cfg.auto_fishing_trigger,
        {
            w.set_auto_fishing_trigger_enabled(cfg.auto_fishing_trigger);
        }
    );

    sync_field!(prev, |p: &CoreConfig| p.skill_cd != cfg.skill_cd, {
        w.global::<TriggersStore>().set_skill_cd_enabled(cfg.skill_cd.enabled);
        w.global::<TriggersStore>().set_skill_cd_trigger_on_use(cfg.skill_cd.trigger_on_skill_use);
        w.global::<TriggersStore>().set_skill_cd_hide_zero(cfg.skill_cd.hide_when_zero);
        w.global::<TriggersStore>().set_skill_cd_px(SharedString::from(cfg.skill_cd.px.to_string()));
        w.global::<TriggersStore>().set_skill_cd_py(SharedString::from(cfg.skill_cd.py.to_string()));
        w.global::<TriggersStore>().set_skill_cd_gap(SharedString::from(cfg.skill_cd.gap.to_string()));
        w.global::<TriggersStore>().set_skill_cd_scale(SharedString::from(cfg.skill_cd.scale.to_string()));
        w.global::<TriggersStore>().set_skill_cd_rules(SharedString::from(cfg.skill_cd.custom_cd_rules.as_str()));
    });

    sync_field!(prev, |p: &CoreConfig| p.map_mask != cfg.map_mask, {
        w.global::<TriggersStore>().set_map_mask_enabled(cfg.map_mask.enabled);
        w.global::<TriggersStore>().set_map_mask_waypoints(cfg.map_mask.show_waypoints);
        w.global::<TriggersStore>().set_map_mask_domains(cfg.map_mask.show_domains);
        w.global::<TriggersStore>().set_map_mask_custom_json(SharedString::from(
            cfg.map_mask.custom_markers_json.as_str(),
        ));
    });

    sync_field!(prev, |p: &CoreConfig| p.html_mask != cfg.html_mask, {
        w.global::<TriggersStore>().set_html_mask_enabled(cfg.html_mask.enabled);
        w.global::<TriggersStore>().set_html_mask_click_through(cfg.html_mask.click_through);
        w.global::<TriggersStore>().set_html_mask_template(SharedString::from(cfg.html_mask.template_text.as_str()));
    });

    // Tasks: combat & domain
    sync_field!(prev, |p: &CoreConfig| p.auto_fight != cfg.auto_fight, {
        w.global::<TasksStore>().set_fight_team_names(SharedString::from(cfg.auto_fight.team_names.as_str()));
        w.global::<TasksStore>().set_fight_timeout_secs(SharedString::from(cfg.auto_fight.timeout_secs.to_string()));
        w.global::<TasksStore>().set_fight_finish_detect(cfg.auto_fight.finish_detect_enabled);
        w.global::<TasksStore>().set_fight_fast_check(cfg.auto_fight.fast_check_enabled);
        w.global::<TasksStore>().set_fight_kazuha_pickup(cfg.auto_fight.kazuha_pickup_enabled);
        w.global::<TasksStore>().set_fight_pick_drops(cfg.auto_fight.pick_drops_after_fight_enabled);
        w.global::<TasksStore>().set_fight_guardian_slot(SharedString::from(cfg.auto_fight.guardian_slot.to_string()));
    });

    sync_field!(prev, |p: &CoreConfig| p.auto_domain != cfg.auto_domain, {
        w.global::<TasksStore>().set_domain_rounds(SharedString::from(cfg.auto_domain.rounds.to_string()));
        w.global::<TasksStore>().set_domain_party_name(SharedString::from(cfg.auto_domain.party_name.as_str()));
        w.global::<TasksStore>().set_domain_prefer_condensed(cfg.auto_domain.prefer_condensed);
        w.global::<TasksStore>().set_domain_use_transient(cfg.auto_domain.use_transient_resin);
        w.global::<TasksStore>().set_domain_use_fragile(cfg.auto_domain.use_fragile_resin);
        w.set_domain_auto_salvage(cfg.auto_domain.auto_salvage);
    });

    // Tasks: boss, stygian, one-dragon & daily
    sync_field!(prev, |p: &CoreConfig| p.auto_boss != cfg.auto_boss, {
        if !cfg.auto_boss.country.is_empty() {
            w.global::<TasksStore>().set_boss_country(SharedString::from(cfg.auto_boss.country.as_str()));
        }
        if !cfg.auto_boss.boss_name.is_empty() {
            w.global::<TasksStore>().set_boss_name(SharedString::from(cfg.auto_boss.boss_name.as_str()));
        }
        w.global::<TasksStore>().set_boss_rounds(SharedString::from(cfg.auto_boss.rounds.to_string()));
        w.global::<TasksStore>().set_boss_return_statue(cfg.auto_boss.return_to_statue_after_each);
    });
    sync_field!(prev, |p: &CoreConfig| p.auto_stygian != cfg.auto_stygian, {
        w.global::<TasksStore>().set_stygian_rounds(SharedString::from(cfg.auto_stygian.rounds.to_string()));
        w.global::<TasksStore>().set_stygian_prefer_condensed(cfg.auto_stygian.prefer_condensed);
    });

    sync_field!(
        prev,
        |p: &CoreConfig| one_dragon_profile_names_changed(p, cfg),
        {
            let (names, idx) = build_one_dragon_profile_options(cfg);
            let model: Vec<SharedString> = names.into_iter().map(SharedString::from).collect();
            w.global::<TasksStore>()
                .set_one_dragon_profile_names(ModelRc::from(Rc::new(VecModel::from(model))));
            w.global::<TasksStore>().set_one_dragon_profile_idx(idx);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.one_dragon.profile_name != cfg.one_dragon.profile_name
            || p.one_dragon.notify_on_complete != cfg.one_dragon.notify_on_complete,
        {
            w.global::<TasksStore>().set_one_dragon_profile(SharedString::from(cfg.one_dragon.profile_name.as_str()));
            w.global::<TasksStore>().set_one_dragon_notify(cfg.one_dragon.notify_on_complete);
        }
    );

    sync_field!(prev, |p: &CoreConfig| p.auto_ley_line != cfg.auto_ley_line, {
        if !cfg.auto_ley_line.country.is_empty() {
            w.global::<TasksStore>().set_leyline_country(SharedString::from(cfg.auto_ley_line.country.as_str()));
        }
        if !cfg.auto_ley_line.ley_line_type.is_empty() {
            w.global::<TasksStore>().set_leyline_type(SharedString::from(cfg.auto_ley_line.ley_line_type.as_str()));
        }
        w.global::<TasksStore>().set_leyline_count(SharedString::from(cfg.auto_ley_line.count.to_string()));
        w.global::<TasksStore>().set_leyline_prefer_condensed(cfg.auto_ley_line.prefer_condensed);
    });
    sync_field!(prev, |p: &CoreConfig| p.redeem_codes != cfg.redeem_codes, {
        w.global::<TasksStore>().set_redeem_codes_text(SharedString::from(cfg.redeem_codes.codes_text.as_str()));
    });

    sync_field!(prev, |p: &CoreConfig| p.fishing_dry_run != cfg.fishing_dry_run, {
        w.set_fishing_dry_run(cfg.fishing_dry_run);
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_cook_interval_ms != cfg.auto_cook_interval_ms,
        {
            w.global::<TasksStore>().set_auto_cook_interval_ms(SharedString::from(cfg.auto_cook_interval_ms.to_string()));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_cook_timeout_ms != cfg.auto_cook_timeout_ms,
        {
            w.global::<TasksStore>().set_auto_cook_timeout_ms(SharedString::from(cfg.auto_cook_timeout_ms.to_string()));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.auto_cook_stop_on_recover != cfg.auto_cook_stop_on_recover,
        {
            w.global::<TasksStore>().set_auto_cook_stop_on_recover(cfg.auto_cook_stop_on_recover);
        }
    );
    sync_field!(prev, |p: &CoreConfig| p.auto_music != cfg.auto_music, {
        w.global::<TasksStore>().set_music_use_capture(cfg.auto_music.use_capture_pipeline);
        w.global::<TasksStore>().set_music_hold_min_ms(SharedString::from(cfg.auto_music.hold_min_ms.to_string()));
    });
    sync_field!(prev, |p: &CoreConfig| p.macro_cfg != cfg.macro_cfg, {
        w.global::<TasksStore>().set_macro_enhance_delay_ms(SharedString::from(
            cfg.macro_cfg.enhance_wait_delay_ms.to_string(),
        ));
        w.global::<TasksStore>().set_macro_turn_dx(SharedString::from(
            cfg.macro_cfg.turn_around_mouse_dx.to_string(),
        ));
        w.set_macro_salvage_max_star(SharedString::from(
            cfg.macro_cfg.salvage_max_star.to_string(),
        ));
    });

    // Repo & Pathing
    // Repo
    sync_field!(prev, |p: &CoreConfig| p.script_repo != cfg.script_repo, {
        let ch_idx = repo_channel_to_idx(cfg.script_repo.selected_channel.as_str());
        w.global::<RepoStore>().set_repo_channel_idx(ch_idx);
        w.global::<RepoStore>().set_repo_custom_url(SharedString::from(cfg.script_repo.custom_repo_url.as_str()));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.repo_delete_local_on_unsub != cfg.repo_delete_local_on_unsub,
        {
            w.global::<RepoStore>()
                .set_repo_delete_local_on_unsub(cfg.repo_delete_local_on_unsub);
        }
    );

    // Pathing
    sync_field!(prev, |p: &CoreConfig| p.pathing_dir != cfg.pathing_dir, {
        w.global::<PathingStore>().set_pathing_dir(SharedString::from(cfg.pathing_dir.as_str()));
    });
    sync_field!(prev, |p: &CoreConfig| p.pathing_runs != cfg.pathing_runs, {
        w.global::<PathingStore>().set_pathing_runs(SharedString::from(cfg.pathing_runs.to_string()));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.pathing_loop_delay_ms != cfg.pathing_loop_delay_ms,
        {
            w.global::<PathingStore>().set_pathing_loop_delay_ms(SharedString::from(cfg.pathing_loop_delay_ms.to_string()));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.pathing_wait_for_loading != cfg.pathing_wait_for_loading,
        {
            w.global::<PathingStore>().set_pathing_wait_loading(cfg.pathing_wait_for_loading);
        }
    );

    // Capture
    sync_field!(prev, |p: &CoreConfig| p.capture_mode != cfg.capture_mode, {
        w.global::<CaptureStore>().set_capture_mode_idx(match cfg.capture_mode {
            CaptureMode::BitBlt => 0,
            CaptureMode::Wgc => 1,
            CaptureMode::DwmSharedSurface => 2,
        });
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.capture_only_no_render != cfg.capture_only_no_render,
        {
            w.global::<CaptureStore>().set_capture_no_render(cfg.capture_only_no_render);
        }
    );
    sync_field!(prev, |p: &CoreConfig| p.preview_fps != cfg.preview_fps, {
        w.global::<CaptureStore>().set_preview_fps(SharedString::from(cfg.preview_fps.to_string()));
    });

    // Settings
    sync_field!(prev, |p: &CoreConfig| p.preferred_process != cfg.preferred_process, {
        w.global::<SettingsStore>().set_preferred_process(SharedString::from(cfg.preferred_process.as_str()));
    });
    sync_field!(prev, |p: &CoreConfig| p.assets_dir != cfg.assets_dir, {
        w.global::<SettingsStore>().set_assets_dir(SharedString::from(cfg.assets_dir.as_str()));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.restore_focus_on_lost != cfg.restore_focus_on_lost,
        {
            w.global::<SettingsStore>().set_restore_focus_on_lost(cfg.restore_focus_on_lost);
        }
    );
    sync_field!(prev, |p: &CoreConfig| p.ui_render_mode != cfg.ui_render_mode, {
        w.global::<SettingsStore>().set_ui_render_mode_idx(ui_render_mode_to_idx(&cfg.ui_render_mode));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.wgc_readback_mode != cfg.wgc_readback_mode,
        {
            w.global::<SettingsStore>().set_wgc_readback_mode_idx(wgc_readback_mode_to_idx(&cfg.wgc_readback_mode));
        }
    );
    sync_field!(prev, |p: &CoreConfig| p.ocr_backend != cfg.ocr_backend, {
        w.global::<SettingsStore>().set_ocr_backend_idx(ocr_backend_to_idx(&cfg.ocr_backend));
    });
    sync_field!(prev, |p: &CoreConfig| p.opencv_threads != cfg.opencv_threads, {
        w.global::<SettingsStore>()
            .set_opencv_threads_idx(opencv_threads_to_idx(cfg.opencv_threads));
    });
    sync_field!(
        prev,
        |p: &CoreConfig| p.map_zoom_wheel_interval_ms != cfg.map_zoom_wheel_interval_ms,
        {
            w.global::<SettingsStore>()
                .set_map_zoom_wheel_speed_idx(map_zoom_wheel_speed_to_idx(
                    cfg.map_zoom_wheel_interval_ms,
                ));
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.enable_e_skill_classify != cfg.enable_e_skill_classify,
        {
            w.global::<SettingsStore>().set_enable_e_skill_classify(cfg.enable_e_skill_classify);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.telemetry_jsonl_enabled != cfg.telemetry_jsonl_enabled,
        {
            w.global::<SettingsStore>().set_telemetry_jsonl_enabled(cfg.telemetry_jsonl_enabled);
        }
    );
    sync_field!(
        prev,
        |p: &CoreConfig| p.debug_save_waypoint_screenshots != cfg.debug_save_waypoint_screenshots,
        {
            w.global::<SettingsStore>()
                .set_debug_save_waypoint_screenshots(cfg.debug_save_waypoint_screenshots);
        }
    );

    sync_field!(prev, |p: &CoreConfig| p.task_limits != cfg.task_limits, {
        w.global::<SettingsStore>().set_limit_reward_clicks(SharedString::from(
            cfg.task_limits.reward_claim_max_clicks.to_string(),
        ));
        w.global::<SettingsStore>().set_limit_reward_timeout(SharedString::from(
            cfg.task_limits.reward_claim_timeout_ms.to_string(),
        ));
        w.global::<SettingsStore>().set_limit_chest_timeout(SharedString::from(
            cfg.task_limits.auto_open_chest_timeout_ms.to_string(),
        ));
        w.global::<SettingsStore>().set_limit_wood_timeout(SharedString::from(
            cfg.task_limits.auto_wood_total_timeout_ms.to_string(),
        ));
        w.set_limit_fishing_timeout(SharedString::from(
            cfg.task_limits.fishing_total_timeout_ms.to_string(),
        ));
        w.global::<SettingsStore>().set_limit_mining_timeout(SharedString::from(
            cfg.task_limits.mining_total_timeout_ms.to_string(),
        ));
        w.global::<SettingsStore>().set_limit_mining_shots(SharedString::from(
            cfg.task_limits.mining_max_shots.to_string(),
        ));
    });

    sync_field!(prev, |p: &CoreConfig| p.notification != cfg.notification, {
        let n = &cfg.notification;
        w.global::<SettingsStore>().set_notify_allow_js_http(n.allow_js_http);
        w.global::<SettingsStore>().set_notify_js_enabled(n.js_notification_enabled);
        w.global::<SettingsStore>().set_notify_include_task_events(n.include_task_events);
        w.global::<SettingsStore>().set_notify_server_tz_offset(SharedString::from(n.server_time_offset_minutes.to_string()));
        w.global::<SettingsStore>().set_notify_webhook_enabled(n.webhook_enabled);
        w.global::<SettingsStore>().set_notify_webhook_url(SharedString::from(n.webhook_endpoint.as_str()));
        w.global::<SettingsStore>().set_notify_discord_enabled(n.discord_enabled);
        w.global::<SettingsStore>().set_notify_discord_url(SharedString::from(n.discord_webhook_url.as_str()));
        w.global::<SettingsStore>().set_notify_feishu_enabled(n.feishu_enabled);
        w.global::<SettingsStore>().set_notify_feishu_url(SharedString::from(n.feishu_webhook_url.as_str()));
        w.global::<SettingsStore>().set_notify_bark_enabled(n.bark_enabled);
        w.global::<SettingsStore>().set_notify_bark_endpoint(SharedString::from(n.bark_api_endpoint.as_str()));
        w.global::<SettingsStore>().set_notify_bark_keys(SharedString::from(n.bark_device_keys.as_str()));
        w.global::<SettingsStore>().set_notify_telegram_enabled(n.telegram_enabled);
        w.global::<SettingsStore>().set_notify_telegram_token(SharedString::from(n.telegram_bot_token.as_str()));
        w.global::<SettingsStore>().set_notify_telegram_chat_id(SharedString::from(n.telegram_chat_id.as_str()));
    });
}

fn one_dragon_profile_names_changed(prev: &CoreConfig, cur: &CoreConfig) -> bool {
    prev.one_dragon.profile_name != cur.one_dragon.profile_name
        || prev.one_dragon_profiles.len() != cur.one_dragon_profiles.len()
        || prev
            .one_dragon_profiles
            .iter()
            .zip(cur.one_dragon_profiles.iter())
            .any(|(a, b)| a.profile_name != b.profile_name)
}

fn build_one_dragon_profile_options(cfg: &CoreConfig) -> (Vec<String>, i32) {
    if cfg.one_dragon_profiles.is_empty() {
        return (vec![cfg.one_dragon.profile_name.clone()], 0);
    }
    let names: Vec<String> = cfg
        .one_dragon_profiles
        .iter()
        .map(|p| p.profile_name.clone())
        .collect();
    let idx = names
        .iter()
        .position(|n| n == &cfg.one_dragon.profile_name)
        .unwrap_or(0) as i32;
    (names, idx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_and_mode_index_mappings_match_aliases_and_defaults() {
        assert_eq!(repo_channel_to_idx("CNB"), 0);
        assert_eq!(repo_channel_to_idx("GitHub"), 1);
        assert_eq!(repo_channel_to_idx("Custom"), 2);
        assert_eq!(repo_channel_to_idx("自定义"), 2);

        assert_eq!(ui_render_mode_to_idx(" GPU "), 1);
        assert_eq!(ui_render_mode_to_idx("cpu"), 1);
        assert_eq!(ui_render_mode_to_idx("auto"), 0);

        assert_eq!(wgc_readback_mode_to_idx("Sync"), 1);
        assert_eq!(wgc_readback_mode_to_idx("pingpong"), 2);
        assert_eq!(wgc_readback_mode_to_idx("default"), 0);

        assert_eq!(ocr_backend_to_idx("opencv"), 1);
        assert_eq!(ocr_backend_to_idx("opencv-dnn"), 1);
        assert_eq!(ocr_backend_to_idx("DNN"), 1);
        assert_eq!(ocr_backend_to_idx("ort"), 0);
    }

    #[test]
    fn map_zoom_wheel_speed_round_trips_for_all_presets() {
        for idx in 0..=4 {
            let ms = crate::callbacks::map_zoom_wheel_interval_from_idx(idx);
            assert_eq!(
                map_zoom_wheel_speed_to_idx(ms),
                idx,
                "round-trip failed for idx={idx} (ms={ms})"
            );
        }
    }

    #[test]
    fn opencv_threads_round_trips_for_all_presets() {
        for idx in 0..=3 {
            let threads = crate::callbacks::opencv_threads_from_idx(idx);
            assert_eq!(
                opencv_threads_to_idx(threads),
                idx,
                "round-trip failed for idx={idx} (threads={threads})"
            );
        }
    }
}

