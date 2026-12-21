use std::any::Any;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{
    AutoPickListMode, AutoSkipOptionMode, CaptureMode, CoreConfig, HotkeyAction, LogLevel,
    TaskOutcome, TaskState, UiSnapshot,
};
use slint::{Color, ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::{
    AppWindow, GroupProjectItem, HotkeyItem, JsScriptItem, LeaseItem, LogItem, OneDragonStepRow,
    PathItem, RepoItem, ScriptGroupItem, Theme, UiState,
};

pub(crate) fn apply_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    prev: Option<&UiSnapshot>,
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

    // Dynamic window title (only update when changed)
    let win_title = match &snap.selected_window {
        Some(win) => format!(
            "BetterGI-RS — {} [{}] (HWND 0x{:X})",
            win.title, win.process_name, win.hwnd
        ),
        None => "BetterGI-RS".to_string(),
    };
    if st.last_window_title != win_title {
        st.last_window_title = win_title.clone();
        w.set_window_title(SharedString::from(win_title));
    }

    let win_label = snap
        .selected_window
        .as_ref()
        .map(|win| format!("{} ({}x{})", win.title, win.width, win.height))
        .unwrap_or_else(|| "未选择窗口".to_string());
    w.set_selected_window_label(SharedString::from(win_label));
    w.set_active_task_label(SharedString::from(format_task_label(snap)));

    // Task progress ratio & detail
    let (progress_ratio, progress_detail) = compute_task_progress(snap);
    w.set_task_progress_ratio(progress_ratio);
    w.set_task_progress_detail(SharedString::from(progress_detail));

    let fps_text = if snap.capturer_active && snap.capture_stats.measured_fps < 0.05 {
        "待机中（等待触发）".to_string()
    } else {
        format!(
            "{:.1} FPS ({:.1}ms)",
            snap.capture_stats.measured_fps, snap.capture_stats.last_capture_ms
        )
    };
    w.set_capture_fps_text(SharedString::from(fps_text));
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

    // Mask overlay live status summary
    w.set_mask_overlay_status(SharedString::from(format_mask_overlay_status(snap)));

    let repo_badge = if snap.repo_catalog.updatable_count > 0 {
        format!("+{}", snap.repo_catalog.updatable_count)
    } else if !snap.repo_catalog.subscribed_paths.is_empty() {
        snap.repo_catalog.subscribed_paths.len().to_string()
    } else {
        String::new()
    };
    w.set_repo_badge(SharedString::from(repo_badge));
    w.set_repo_has_dot(snap.repo_catalog.updating || snap.repo_catalog.updatable_count > 0);

    // Window selector options (only rebuild when list or selection changes so open dropdowns aren't dismissed)
    let windows_changed = prev.is_none_or(|p| {
        p.available_windows != snap.available_windows || p.selected_window != snap.selected_window
    });
    if windows_changed {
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
    }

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

    // Fight strategies & domains (diff-based sync instead of first_hydrate)
    let mut strat_opts = vec![SharedString::from("(自动按队伍选择)")];
    let mut strat_idx = 0i32;
    for (i, name) in snap.fight_strategies.iter().enumerate() {
        strat_opts.push(SharedString::from(name.as_str()));
        if !cfg.auto_fight.strategy_name.is_empty() && cfg.auto_fight.strategy_name == *name {
            strat_idx = (i + 1) as i32;
        }
    }
    w.set_fight_strategy_names(ModelRc::from(Rc::new(VecModel::from(strat_opts))));
    let strat_changed = prev.is_none_or(|p| {
        p.config.auto_fight.strategy_name != cfg.auto_fight.strategy_name
            || p.fight_strategies != snap.fight_strategies
    });
    if strat_changed {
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
    let dom_changed = prev.is_none_or(|p| {
        p.config.auto_domain.domain_name != cfg.auto_domain.domain_name
            || p.domain_names != snap.domain_names
    });
    if dom_changed {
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
        let elapsed_str = if rep.elapsed_ms >= 60_000 {
            let secs = rep.elapsed_ms / 1000;
            format!("{}分{:02}秒", secs / 60, secs % 60)
        } else if rep.elapsed_ms >= 1000 {
            format!("{:.1} 秒", rep.elapsed_ms as f64 / 1000.0)
        } else {
            format!("{} 毫秒", rep.elapsed_ms)
        };
        w.set_last_report_summary(SharedString::from(format!(
            "任务：{}（#{}）  ·  结果：{}  ·  轮次：{}/{}  ·  阶段：{}  ·  耗时：{}{}",
            rep.task_name,
            rep.task_id,
            outcome,
            rep.runs_completed,
            rep.runs_requested,
            rep.stage,
            elapsed_str,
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

    // Repo status & cached entries
    w.set_repo_ready(snap.repo_catalog.repo_ready);
    w.set_repo_updating(snap.repo_catalog.updating);
    w.set_repo_folder_name(SharedString::from(snap.repo_catalog.repo_folder_name.as_str()));
    w.set_repo_time(SharedString::from(format_compact_timestamp(snap.repo_catalog.repo_time.as_str())));
    w.set_repo_progress_text(SharedString::from(snap.repo_catalog.progress_text.as_str()));
    w.set_repo_updatable_count(snap.repo_catalog.updatable_count as i32);
    w.set_repo_subscribed_count(snap.repo_catalog.subscribed_paths.len() as i32);
    sync_repo_entries_to_window(w, st, snap, prev.is_none());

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

    // Scripts (cached + search filter)
    let active_script = snap.active_script_name.as_deref().unwrap_or("");
    w.set_active_script_name(SharedString::from(active_script));
    sync_js_scripts_to_window(w, st, snap, prev.is_none());

    let km_items: Vec<SharedString> = snap
        .key_mouse_scripts
        .iter()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    w.set_key_mouse_scripts(ModelRc::from(Rc::new(VecModel::from(km_items))));

    // Pathing (cached + folder filter + count text)
    w.set_active_path_file(SharedString::from(
        snap.active_path_file.as_deref().unwrap_or(""),
    ));
    w.set_pathing_running(matches!(
        snap.task_state,
        TaskState::Pathing { .. } | TaskState::Stopping { .. }
    ));
    sync_paths_to_window(w, st, snap, prev.is_none());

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

    // Hotkeys + conflict detection + emergency stop shortcut + capturing state
    let mut combo_owners: HashMap<(bool, bool, bool, bool, u16), Vec<&'static str>> =
        HashMap::new();
    let mut emergency_combo = String::new();
    for hk in &cfg.hotkeys {
        if hk.action == HotkeyAction::EmergencyStop {
            emergency_combo = hk.display_combo();
        }
        if hk.vk != 0 {
            let key = (
                hk.modifiers.ctrl,
                hk.modifiers.alt,
                hk.modifiers.shift,
                hk.modifiers.win,
                hk.vk,
            );
            combo_owners.entry(key).or_default().push(hk.action.label());
        }
    }
    w.set_emergency_stop_hotkey(SharedString::from(emergency_combo));
    w.set_any_hotkey_capturing(snap.capturing_hotkey_for.is_some());

    let hk_items: Vec<HotkeyItem> = cfg
        .hotkeys
        .iter()
        .map(|hk| {
            let conflict_with = if hk.vk != 0 {
                let key = (
                    hk.modifiers.ctrl,
                    hk.modifiers.alt,
                    hk.modifiers.shift,
                    hk.modifiers.win,
                    hk.vk,
                );
                combo_owners
                    .get(&key)
                    .map(|owners| {
                        owners
                            .iter()
                            .copied()
                            .filter(|lbl| *lbl != hk.action.label())
                            .collect::<Vec<_>>()
                            .join("、")
                    })
                    .unwrap_or_default()
            } else {
                String::new()
            };
            HotkeyItem {
                action_id: SharedString::from(hotkey_action_id(hk.action)),
                label: SharedString::from(hk.action.label()),
                combo: SharedString::from(hk.display_combo()),
                capturing: snap.capturing_hotkey_for == Some(hk.action),
                conflict_with: SharedString::from(conflict_with),
            }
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

    // Diff-based hydration of editable draft fields:
    // Only overwrite a UI field when backend config actually changed relative to `prev`,
    // so DetectGenshinInstallPath / BrowseGenshinInstallPath / BrowsePathingDir write back
    // without clobbering unsaved user edits in unrelated fields.
    hydrate_config_drafts(w, cfg, prev.map(|p| &p.config));

    // Update salvage execution gating: require valid star limit AND a completed preview report
    let preview_ready = snap.last_salvage_preview_report.is_some();
    let prev_preview_ready = prev.is_some_and(|p| p.last_salvage_preview_report.is_some());
    if prev.is_none_or(|p| {
        p.config.macro_cfg.salvage_max_star != cfg.macro_cfg.salvage_max_star
            || prev_preview_ready != preview_ready
    }) {
        let star_text = w.get_macro_salvage_max_star();
        match star_text.trim().parse::<u8>() {
            Ok(v) if (1..=4).contains(&v) => {
                w.set_salvage_can_execute(preview_ready);
                if !w.get_salvage_validation_error().is_empty() {
                    w.set_salvage_validation_error(SharedString::new());
                }
            }
            _ => {
                w.set_salvage_can_execute(false);
                w.set_salvage_validation_error(SharedString::from(
                    "分解最高星级必须为 1 到 4 的整数",
                ));
            }
        }
    }
}

fn hydrate_config_drafts(w: &AppWindow, cfg: &CoreConfig, prev: Option<&CoreConfig>) {
    macro_rules! sync_field {
        ($cond:expr, $body:block) => {
            if prev.is_none_or(|p| $cond(p)) {
                $body
            }
        };
    }

    // Theme
    sync_field!(|p: &CoreConfig| p.dark_theme != cfg.dark_theme, {
        w.set_dark_theme(cfg.dark_theme);
        w.global::<Theme>().set_dark(cfg.dark_theme);
    });

    // Home / GenshinStart
    sync_field!(
        |p: &CoreConfig| p.genshin_start.linked_start_enabled
            != cfg.genshin_start.linked_start_enabled,
        {
            w.set_linked_start_enabled(cfg.genshin_start.linked_start_enabled);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.genshin_start.auto_enter_game_enabled
            != cfg.genshin_start.auto_enter_game_enabled,
        {
            w.set_auto_enter_game_enabled(cfg.genshin_start.auto_enter_game_enabled);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.genshin_start.auto_disable_hdr != cfg.genshin_start.auto_disable_hdr,
        {
            w.set_auto_disable_hdr(cfg.genshin_start.auto_disable_hdr);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.genshin_start.install_path != cfg.genshin_start.install_path,
        {
            w.set_genshin_install_path(SharedString::from(cfg.genshin_start.install_path.as_str()));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.genshin_start.start_args != cfg.genshin_start.start_args,
        {
            w.set_genshin_start_args(SharedString::from(cfg.genshin_start.start_args.as_str()));
        }
    );

    // Triggers
    sync_field!(|p: &CoreConfig| p.pathing_auto_pick != cfg.pathing_auto_pick, {
        w.set_auto_pick_enabled(cfg.pathing_auto_pick);
        w.set_pathing_auto_pick(cfg.pathing_auto_pick);
    });
    sync_field!(|p: &CoreConfig| p.auto_pick_mode != cfg.auto_pick_mode, {
        w.set_auto_pick_mode_idx(match cfg.auto_pick_mode {
            AutoPickListMode::Whitelist => 0,
            AutoPickListMode::Blacklist => 1,
        });
    });
    sync_field!(|p: &CoreConfig| p.auto_pick_fuzzy != cfg.auto_pick_fuzzy, {
        w.set_auto_pick_fuzzy(cfg.auto_pick_fuzzy);
    });
    sync_field!(|p: &CoreConfig| p.auto_pick_rec_only != cfg.auto_pick_rec_only, {
        w.set_auto_pick_rec_only(cfg.auto_pick_rec_only);
    });
    sync_field!(|p: &CoreConfig| p.auto_pick_key != cfg.auto_pick_key, {
        w.set_auto_pick_key(SharedString::from(cfg.auto_pick_key.as_str()));
    });
    sync_field!(
        |p: &CoreConfig| p.auto_pick_custom_words != cfg.auto_pick_custom_words,
        {
            w.set_auto_pick_custom_words(SharedString::from(cfg.auto_pick_custom_words.as_str()));
        }
    );

    sync_field!(|p: &CoreConfig| p.auto_skip != cfg.auto_skip, {
        w.set_auto_skip_enabled(cfg.auto_skip);
    });
    sync_field!(
        |p: &CoreConfig| p.auto_skip_quick_advance != cfg.auto_skip_quick_advance,
        {
            w.set_auto_skip_quick_advance(cfg.auto_skip_quick_advance);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_skip_interval_ms != cfg.auto_skip_interval_ms,
        {
            w.set_auto_skip_interval_ms(SharedString::from(cfg.auto_skip_interval_ms.to_string()));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_skip_option_mode != cfg.auto_skip_option_mode,
        {
            w.set_auto_skip_option_mode_idx(match cfg.auto_skip_option_mode {
                AutoSkipOptionMode::Disabled => 0,
                AutoSkipOptionMode::First => 1,
                AutoSkipOptionMode::Last => 2,
            });
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_skip_option_delay_ms != cfg.auto_skip_option_delay_ms,
        {
            w.set_auto_skip_option_delay_ms(SharedString::from(
                cfg.auto_skip_option_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_skip_submit_goods != cfg.auto_skip_submit_goods,
        {
            w.set_auto_skip_submit_goods(cfg.auto_skip_submit_goods);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_skip_custom_options != cfg.auto_skip_custom_options,
        {
            w.set_auto_skip_custom_options(SharedString::from(
                cfg.auto_skip_custom_options.as_str(),
            ));
        }
    );

    sync_field!(|p: &CoreConfig| p.auto_eat != cfg.auto_eat, {
        w.set_auto_eat_enabled(cfg.auto_eat);
    });
    sync_field!(
        |p: &CoreConfig| p.auto_eat_recover_cooldown_ms != cfg.auto_eat_recover_cooldown_ms,
        {
            w.set_auto_eat_recover_ms(SharedString::from(
                cfg.auto_eat_recover_cooldown_ms.to_string(),
            ));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_eat_revive_cooldown_ms != cfg.auto_eat_revive_cooldown_ms,
        {
            w.set_auto_eat_revive_ms(SharedString::from(
                cfg.auto_eat_revive_cooldown_ms.to_string(),
            ));
        }
    );

    sync_field!(|p: &CoreConfig| p.quick_teleport != cfg.quick_teleport, {
        w.set_quick_tp_enabled(cfg.quick_teleport);
    });
    sync_field!(
        |p: &CoreConfig| p.quick_teleport_list_click_delay_ms
            != cfg.quick_teleport_list_click_delay_ms,
        {
            w.set_quick_tp_list_delay_ms(SharedString::from(
                cfg.quick_teleport_list_click_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.quick_teleport_wait_panel_delay_ms
            != cfg.quick_teleport_wait_panel_delay_ms,
        {
            w.set_quick_tp_panel_delay_ms(SharedString::from(
                cfg.quick_teleport_wait_panel_delay_ms.to_string(),
            ));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.quick_teleport_require_alt != cfg.quick_teleport_require_alt,
        {
            w.set_quick_tp_require_alt(cfg.quick_teleport_require_alt);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_fishing_trigger != cfg.auto_fishing_trigger,
        {
            w.set_auto_fishing_trigger_enabled(cfg.auto_fishing_trigger);
        }
    );

    sync_field!(|p: &CoreConfig| p.skill_cd != cfg.skill_cd, {
        w.set_skill_cd_enabled(cfg.skill_cd.enabled);
        w.set_skill_cd_trigger_on_use(cfg.skill_cd.trigger_on_skill_use);
        w.set_skill_cd_hide_zero(cfg.skill_cd.hide_when_zero);
        w.set_skill_cd_px(SharedString::from(cfg.skill_cd.px.to_string()));
        w.set_skill_cd_py(SharedString::from(cfg.skill_cd.py.to_string()));
        w.set_skill_cd_gap(SharedString::from(cfg.skill_cd.gap.to_string()));
        w.set_skill_cd_scale(SharedString::from(cfg.skill_cd.scale.to_string()));
        w.set_skill_cd_rules(SharedString::from(cfg.skill_cd.custom_cd_rules.as_str()));
    });

    sync_field!(|p: &CoreConfig| p.map_mask != cfg.map_mask, {
        w.set_map_mask_enabled(cfg.map_mask.enabled);
        w.set_map_mask_waypoints(cfg.map_mask.show_waypoints);
        w.set_map_mask_domains(cfg.map_mask.show_domains);
        w.set_map_mask_custom_json(SharedString::from(
            cfg.map_mask.custom_markers_json.as_str(),
        ));
    });

    sync_field!(|p: &CoreConfig| p.html_mask != cfg.html_mask, {
        w.set_html_mask_enabled(cfg.html_mask.enabled);
        w.set_html_mask_click_through(cfg.html_mask.click_through);
        w.set_html_mask_template(SharedString::from(cfg.html_mask.template_text.as_str()));
    });

    // Tasks
    sync_field!(|p: &CoreConfig| p.auto_fight != cfg.auto_fight, {
        w.set_fight_team_names(SharedString::from(cfg.auto_fight.team_names.as_str()));
        w.set_fight_timeout_secs(SharedString::from(cfg.auto_fight.timeout_secs.to_string()));
        w.set_fight_finish_detect(cfg.auto_fight.finish_detect_enabled);
        w.set_fight_fast_check(cfg.auto_fight.fast_check_enabled);
        w.set_fight_kazuha_pickup(cfg.auto_fight.kazuha_pickup_enabled);
        w.set_fight_pick_drops(cfg.auto_fight.pick_drops_after_fight_enabled);
        w.set_fight_guardian_slot(SharedString::from(cfg.auto_fight.guardian_slot.to_string()));
    });

    sync_field!(|p: &CoreConfig| p.auto_domain != cfg.auto_domain, {
        w.set_domain_rounds(SharedString::from(cfg.auto_domain.rounds.to_string()));
        w.set_domain_party_name(SharedString::from(cfg.auto_domain.party_name.as_str()));
        w.set_domain_prefer_condensed(cfg.auto_domain.prefer_condensed);
        w.set_domain_use_transient(cfg.auto_domain.use_transient_resin);
        w.set_domain_use_fragile(cfg.auto_domain.use_fragile_resin);
        w.set_domain_auto_salvage(cfg.auto_domain.auto_salvage);
    });

    sync_field!(|p: &CoreConfig| p.auto_boss != cfg.auto_boss, {
        if !cfg.auto_boss.country.is_empty() {
            w.set_boss_country(SharedString::from(cfg.auto_boss.country.as_str()));
        }
        if !cfg.auto_boss.boss_name.is_empty() {
            w.set_boss_name(SharedString::from(cfg.auto_boss.boss_name.as_str()));
        }
        w.set_boss_rounds(SharedString::from(cfg.auto_boss.rounds.to_string()));
        w.set_boss_return_statue(cfg.auto_boss.return_to_statue_after_each);
    });
    sync_field!(|p: &CoreConfig| p.auto_stygian != cfg.auto_stygian, {
        w.set_stygian_rounds(SharedString::from(cfg.auto_stygian.rounds.to_string()));
        w.set_stygian_prefer_condensed(cfg.auto_stygian.prefer_condensed);
    });

    sync_field!(
        |p: &CoreConfig| p.one_dragon.profile_name != cfg.one_dragon.profile_name
            || p.one_dragon.notify_on_complete != cfg.one_dragon.notify_on_complete,
        {
            w.set_one_dragon_profile(SharedString::from(cfg.one_dragon.profile_name.as_str()));
            w.set_one_dragon_notify(cfg.one_dragon.notify_on_complete);
        }
    );

    sync_field!(|p: &CoreConfig| p.auto_ley_line != cfg.auto_ley_line, {
        if !cfg.auto_ley_line.country.is_empty() {
            w.set_leyline_country(SharedString::from(cfg.auto_ley_line.country.as_str()));
        }
        if !cfg.auto_ley_line.ley_line_type.is_empty() {
            w.set_leyline_type(SharedString::from(cfg.auto_ley_line.ley_line_type.as_str()));
        }
        w.set_leyline_count(SharedString::from(cfg.auto_ley_line.count.to_string()));
        w.set_leyline_prefer_condensed(cfg.auto_ley_line.prefer_condensed);
    });
    sync_field!(|p: &CoreConfig| p.redeem_codes != cfg.redeem_codes, {
        w.set_redeem_codes_text(SharedString::from(cfg.redeem_codes.codes_text.as_str()));
    });

    sync_field!(|p: &CoreConfig| p.fishing_dry_run != cfg.fishing_dry_run, {
        w.set_fishing_dry_run(cfg.fishing_dry_run);
    });
    sync_field!(
        |p: &CoreConfig| p.auto_cook_interval_ms != cfg.auto_cook_interval_ms,
        {
            w.set_auto_cook_interval_ms(SharedString::from(cfg.auto_cook_interval_ms.to_string()));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_cook_timeout_ms != cfg.auto_cook_timeout_ms,
        {
            w.set_auto_cook_timeout_ms(SharedString::from(cfg.auto_cook_timeout_ms.to_string()));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.auto_cook_stop_on_recover != cfg.auto_cook_stop_on_recover,
        {
            w.set_auto_cook_stop_on_recover(cfg.auto_cook_stop_on_recover);
        }
    );
    sync_field!(|p: &CoreConfig| p.auto_music != cfg.auto_music, {
        w.set_music_use_capture(cfg.auto_music.use_capture_pipeline);
        w.set_music_hold_min_ms(SharedString::from(cfg.auto_music.hold_min_ms.to_string()));
    });
    sync_field!(|p: &CoreConfig| p.macro_cfg != cfg.macro_cfg, {
        w.set_macro_enhance_delay_ms(SharedString::from(
            cfg.macro_cfg.enhance_wait_delay_ms.to_string(),
        ));
        w.set_macro_turn_dx(SharedString::from(
            cfg.macro_cfg.turn_around_mouse_dx.to_string(),
        ));
        w.set_macro_salvage_max_star(SharedString::from(
            cfg.macro_cfg.salvage_max_star.to_string(),
        ));
    });

    // Repo
    sync_field!(|p: &CoreConfig| p.script_repo != cfg.script_repo, {
        let ch_idx = match cfg.script_repo.selected_channel.as_str() {
            "CNB" => 0,
            "GitHub" => 1,
            "Gitee" => 2,
            _ => 3,
        };
        w.set_repo_channel_idx(ch_idx);
        w.set_repo_custom_url(SharedString::from(cfg.script_repo.custom_repo_url.as_str()));
    });

    // Pathing
    sync_field!(|p: &CoreConfig| p.pathing_dir != cfg.pathing_dir, {
        w.set_pathing_dir(SharedString::from(cfg.pathing_dir.as_str()));
    });
    sync_field!(|p: &CoreConfig| p.pathing_runs != cfg.pathing_runs, {
        w.set_pathing_runs(SharedString::from(cfg.pathing_runs.to_string()));
    });
    sync_field!(
        |p: &CoreConfig| p.pathing_loop_delay_ms != cfg.pathing_loop_delay_ms,
        {
            w.set_pathing_loop_delay_ms(SharedString::from(cfg.pathing_loop_delay_ms.to_string()));
        }
    );
    sync_field!(
        |p: &CoreConfig| p.pathing_wait_for_loading != cfg.pathing_wait_for_loading,
        {
            w.set_pathing_wait_loading(cfg.pathing_wait_for_loading);
        }
    );

    // Capture
    sync_field!(|p: &CoreConfig| p.capture_mode != cfg.capture_mode, {
        w.set_capture_mode_idx(match cfg.capture_mode {
            CaptureMode::BitBlt => 0,
            CaptureMode::Wgc => 1,
            CaptureMode::DwmSharedSurface => 2,
        });
    });
    sync_field!(
        |p: &CoreConfig| p.capture_only_no_render != cfg.capture_only_no_render,
        {
            w.set_capture_no_render(cfg.capture_only_no_render);
        }
    );
    sync_field!(|p: &CoreConfig| p.preview_fps != cfg.preview_fps, {
        w.set_preview_fps(SharedString::from(cfg.preview_fps.to_string()));
    });

    // Settings
    sync_field!(|p: &CoreConfig| p.preferred_process != cfg.preferred_process, {
        w.set_preferred_process(SharedString::from(cfg.preferred_process.as_str()));
    });
    sync_field!(|p: &CoreConfig| p.assets_dir != cfg.assets_dir, {
        w.set_assets_dir(SharedString::from(cfg.assets_dir.as_str()));
    });
    sync_field!(
        |p: &CoreConfig| p.restore_focus_on_lost != cfg.restore_focus_on_lost,
        {
            w.set_restore_focus_on_lost(cfg.restore_focus_on_lost);
        }
    );
    sync_field!(|p: &CoreConfig| p.map_gray_mode != cfg.map_gray_mode, {
        w.set_map_gray_mode_idx(if cfg.map_gray_mode == "resident" { 1 } else { 0 });
    });
    sync_field!(|p: &CoreConfig| p.ui_render_mode != cfg.ui_render_mode, {
        w.set_ui_render_mode_idx(match cfg.ui_render_mode.trim().to_ascii_lowercase().as_str() {
            "gpu" => 1,
            "cpu" => 2,
            _ => 0,
        });
    });
    sync_field!(
        |p: &CoreConfig| p.wgc_readback_mode != cfg.wgc_readback_mode,
        {
            w.set_wgc_readback_mode_idx(
                match cfg.wgc_readback_mode.trim().to_ascii_lowercase().as_str() {
                    "sync" => 1,
                    "pingpong" => 2,
                    _ => 0,
                },
            );
        }
    );
    sync_field!(|p: &CoreConfig| p.ocr_backend != cfg.ocr_backend, {
        w.set_ocr_backend_idx(
            match cfg.ocr_backend.trim().to_ascii_lowercase().as_str() {
                "opencv" | "opencv_dnn" | "opencv-dnn" | "dnn" => 1,
                _ => 0,
            },
        );
    });
    sync_field!(|p: &CoreConfig| p.teleport_mode != cfg.teleport_mode, {
        w.set_teleport_mode_idx(
            match cfg.teleport_mode.trim().to_ascii_lowercase().as_str() {
                "gemini" => 1,
                _ => 0,
            },
        );
    });
    sync_field!(
        |p: &CoreConfig| (p.gemini_tp_op_delay_scale - cfg.gemini_tp_op_delay_scale).abs() > 1e-3,
        {
            let idx = ((cfg.gemini_tp_op_delay_scale.clamp(0.2, 3.0) / 0.2).round() as i32 - 1)
                .clamp(0, 14);
            w.set_gemini_tp_op_delay_idx(idx);
        }
    );
    sync_field!(
        |p: &CoreConfig| (p.gemini_tp_recog_delay_scale - cfg.gemini_tp_recog_delay_scale).abs()
            > 1e-3,
        {
            let idx = ((cfg.gemini_tp_recog_delay_scale.clamp(0.2, 3.0) / 0.2).round() as i32 - 1)
                .clamp(0, 14);
            w.set_gemini_tp_recog_delay_idx(idx);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.enable_e_skill_classify != cfg.enable_e_skill_classify,
        {
            w.set_enable_e_skill_classify(cfg.enable_e_skill_classify);
        }
    );
    sync_field!(
        |p: &CoreConfig| p.telemetry_jsonl_enabled != cfg.telemetry_jsonl_enabled,
        {
            w.set_telemetry_jsonl_enabled(cfg.telemetry_jsonl_enabled);
        }
    );

    sync_field!(|p: &CoreConfig| p.task_limits != cfg.task_limits, {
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
    });

    sync_field!(|p: &CoreConfig| p.notification != cfg.notification, {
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
    });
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
    let group_names: Vec<SharedString> = snap
        .script_groups
        .iter()
        .map(|g| SharedString::from(g.name.as_str()))
        .collect();
    let cur_target = w.get_path_target_group().to_string();
    if !group_names.is_empty()
        && (cur_target.is_empty() || !group_names.iter().any(|g| g.as_str() == cur_target))
    {
        let fallback = if !st.selected_group_name.is_empty()
            && group_names.iter().any(|g| g.as_str() == st.selected_group_name)
        {
            st.selected_group_name.as_str()
        } else {
            group_names[0].as_str()
        };
        w.set_path_target_group(SharedString::from(fallback));
    }
    w.set_group_names(ModelRc::from(Rc::new(VecModel::from(group_names))));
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
            .map(|p| {
                let display_name = if p.project_type == "Javascript" {
                    snap.js_scripts
                        .iter()
                        .find(|js| js.folder_name == p.folder_name || js.name == p.name)
                        .map(|js| format_js_display_and_desc(js.name.as_str(), js.description.as_str()).0)
                        .unwrap_or_else(|| format_repo_display_name(p.name.as_str()).to_string())
                } else {
                    format_repo_display_name(p.name.as_str()).to_string()
                };
                GroupProjectItem {
                    index: p.index,
                    name: SharedString::from(display_name),
                    project_type: SharedString::from(p.project_type.as_str()),
                    folder_name: SharedString::from(p.folder_name.as_str()),
                    enabled: p.enabled,
                    run_num: p.run_num,
                    has_settings: p.project_type == "Javascript",
                }
            })
            .collect();
        w.set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(projs))));
    } else {
        w.set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(Vec::new()))));
    }

    if let Some(prog) = &snap.script_group_progress {
        w.set_script_group_running(true);
        w.set_script_group_progress_text(SharedString::from(format!(
            "正在运行任务合集「{}」 [{}/{}] · {} (第 {} 次)",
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

pub(crate) fn sync_js_scripts_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    force: bool,
) {
    let query = w.get_js_search_filter().to_lowercase();
    let active_script = snap.active_script_name.as_deref().unwrap_or("");
    let target_group_name = w.get_path_target_group().to_string();
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let mut hasher = DefaultHasher::new();
    target_group_name.hash(&mut hasher);
    if let Some(g) = target_group {
        for p in &g.projects {
            p.project_type.hash(&mut hasher);
            p.folder_name.hash(&mut hasher);
            p.name.hash(&mut hasher);
        }
    }
    for s in &snap.js_scripts {
        s.folder_name.hash(&mut hasher);
        s.name.hash(&mut hasher);
        s.version.hash(&mut hasher);
        s.has_settings.hash(&mut hasher);
    }
    let key = (
        snap.js_scripts.len(),
        hasher.finish(),
        query.clone(),
        active_script.to_string(),
    );
    if !force && st.last_js_key.as_ref() == Some(&key) {
        return;
    }
    st.last_js_key = Some(key);

    let js_items: Vec<JsScriptItem> = snap
        .js_scripts
        .iter()
        .filter_map(|s| {
            let (display_name, clean_desc) =
                format_js_display_and_desc(s.name.as_str(), s.description.as_str());
            let matched = query.is_empty()
                || display_name.to_lowercase().contains(&query)
                || s.name.to_lowercase().contains(&query)
                || s.folder_name.to_lowercase().contains(&query)
                || clean_desc.to_lowercase().contains(&query);
            if !matched {
                return None;
            }
            let in_group = target_group.is_some_and(|g| {
                g.projects.iter().any(|p| {
                    p.project_type == "Javascript"
                        && (p.folder_name == s.folder_name || p.name == s.name)
                })
            });
            Some(JsScriptItem {
                folder_name: SharedString::from(s.folder_name.as_str()),
                name: SharedString::from(display_name),
                version: SharedString::from(s.version.as_str()),
                description: SharedString::from(clean_desc),
                has_settings: s.has_settings,
                running: active_script == s.folder_name || active_script == s.name,
                in_target_group: in_group,
            })
        })
        .collect();
    w.set_js_scripts(ModelRc::from(Rc::new(VecModel::from(js_items))));
}

pub(crate) fn sync_paths_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    force: bool,
) {
    let query = w.get_path_search_filter().to_lowercase();
    let folder_idx = w.get_path_folder_idx();
    let active = snap.active_path_file.as_deref().unwrap_or("");
    let target_group_name = w.get_path_target_group().to_string();
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);

    let mut hasher = DefaultHasher::new();
    target_group_name.hash(&mut hasher);
    if let Some(g) = target_group {
        for pr in &g.projects {
            pr.project_type.hash(&mut hasher);
            pr.name.hash(&mut hasher);
            pr.folder_name.hash(&mut hasher);
        }
    }
    for p in &snap.paths {
        p.file_path.hash(&mut hasher);
        p.name.hash(&mut hasher);
        p.waypoint_count.hash(&mut hasher);
    }
    let key = (
        snap.paths.len(),
        hasher.finish(),
        query.clone(),
        folder_idx,
        active.to_string(),
    );
    if !force && st.last_paths_key.as_ref() == Some(&key) {
        return;
    }
    st.last_paths_key = Some(key);

    // Build sorted unique folder list
    let mut folders = BTreeSet::new();
    for p in &snap.paths {
        let dir = path_parent_dir(&p.file_path);
        if !dir.is_empty() {
            folders.insert(dir.to_string());
        }
    }
    let mut folder_opts = Vec::with_capacity(folders.len() + 1);
    folder_opts.push(SharedString::from("全部目录"));
    for f in &folders {
        folder_opts.push(SharedString::from(f.as_str()));
    }
    w.set_path_folder_options(ModelRc::from(Rc::new(VecModel::from(folder_opts))));

    let selected_folder = if folder_idx > 0 {
        folders.iter().nth((folder_idx - 1) as usize).map(String::as_str)
    } else {
        None
    };

    let items: Vec<PathItem> = snap
        .paths
        .iter()
        .filter(|p| {
            if let Some(target_dir) = selected_folder
                && path_parent_dir(&p.file_path) != target_dir
            {
                return false;
            }
            query.is_empty()
                || p.name.to_lowercase().contains(&query)
                || p.file_path.to_lowercase().contains(&query)
        })
        .map(|p| {
            let dir = path_parent_dir(&p.file_path);
            let display_name = format_repo_display_name(p.name.as_str());
            let in_group = target_group.is_some_and(|g| {
                g.projects.iter().any(|pr| {
                    pr.project_type == "Pathing"
                        && (pr.name == p.name || pr.name == display_name)
                        && (pr.folder_name.is_empty() || pr.folder_name == dir)
                })
            });
            PathItem {
            name: SharedString::from(display_name),
            file_path: SharedString::from(p.file_path.as_str()),
            folder: SharedString::from(dir),
            in_target_group: in_group,
            waypoint_count: p.waypoint_count as i32,
            supported_count: p.supported_count as i32,
            skipped_text: SharedString::from(
                p.skipped_actions
                    .iter()
                    .map(|a| match a.as_str() {
                        "Combat" | "fight" => "战斗",
                        "Pick" | "pick_around" => "拾取",
                        "Mining" | "mining" => "采矿",
                        "HydroCollect" => "水元素采集",
                        "ElectroCollect" => "雷元素采集",
                        "AnemoCollect" => "风元素采集",
                        other => other,
                    })
                    .collect::<Vec<_>>()
                    .join("、"),
            ),
            selected: false,
            active: p.file_path == active,
        }
        })
        .collect();
    let shown = items.len();
    w.set_path_count_text(SharedString::from(format!(
        "共 {} / {} 条",
        shown,
        snap.paths.len()
    )));
    w.set_path_items(ModelRc::from(Rc::new(VecModel::from(items))));
}

/// Data-layer virtualized model for the script repository ListView.
/// Holds only the shared snapshot Arc and matched entry indices; each `RepoItem`
/// is materialized lazily in `row_data` only for the ~6-10 rows visible in the viewport.
struct RepoFilteredModel {
    snapshot: Arc<UiSnapshot>,
    indices: Vec<usize>,
    pending_paths: HashSet<String>,
    notify: ModelNotify,
}

impl Model for RepoFilteredModel {
    type Data = RepoItem;

    fn row_count(&self) -> usize {
        self.indices.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let idx = *self.indices.get(row)?;
        let e = self.snapshot.repo_catalog.entries.get(idx)?;
        let mut meta_parts: Vec<String> = Vec::with_capacity(3);
        if !e.author.is_empty() {
            meta_parts.push(format!("作者: {}", e.author));
        }
        if !e.last_updated.is_empty() {
            meta_parts.push(format!(
                "更新: {}",
                format_compact_timestamp(e.last_updated.as_str())
            ));
        }
        if !e.parent_folder.is_empty() {
            meta_parts.push(e.parent_folder.clone());
        }
        Some(RepoItem {
            rel_path: SharedString::from(e.rel_path.as_str()),
            category: SharedString::from(repo_category_label(e.category.as_str())),
            parent_folder: SharedString::from(meta_parts.join("  ·  ")),
            name: SharedString::from(format_repo_display_name(e.name.as_str())),
            version: SharedString::from(format_repo_version(e.version.as_str())),
            author: SharedString::from(e.author.as_str()),
            description: SharedString::from(format_repo_description(e.description.as_str())),
            last_updated: SharedString::from(e.last_updated.as_str()),
            has_update: e.has_update,
            subscribed: e.subscribed,
            pending: self.pending_paths.contains(&e.rel_path),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(crate) fn sync_repo_entries_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    force: bool,
) {
    // O(1) catalog change check: skip O(N) hashing and index rebuild on unrelated FPS/task ticks.
    let meta = (
        snap.repo_catalog.entries.len(),
        snap.repo_catalog.repo_time.clone(),
        snap.repo_catalog.subscribed_paths.len(),
        snap.repo_catalog.updatable_count,
        snap.repo_catalog.updating,
    );
    let catalog_changed = st.repo_catalog_meta.as_ref() != Some(&meta)
        || st.repo_search_index.len() != snap.repo_catalog.entries.len();
    if catalog_changed {
        st.repo_catalog_meta = Some(meta);
        st.repo_data_version = st.repo_data_version.wrapping_add(1);
        st.repo_search_index = snap
            .repo_catalog
            .entries
            .iter()
            .map(|e| {
                format!(
                    "{}\t{}\t{}\t{}\t{}\t{}",
                    e.name,
                    e.author,
                    e.description,
                    e.rel_path,
                    e.parent_folder,
                    repo_category_label(e.category.as_str())
                )
                .to_lowercase()
            })
            .collect();
    }

    let cat = w.get_repo_category_filter();

    // Rebuild sorted unique top-level group list when catalog version or category changes.
    let prev_folders_key = st.last_repo_folders_key;
    let prev_cat = prev_folders_key.map(|(_, c, _)| c);
    let prev_group_idx = prev_folders_key.map(|(_, _, g)| g);
    let cat_changed = prev_cat.is_some() && prev_cat != Some(cat);
    let groups_need_rebuild = prev_folders_key
        .map(|(v, c, _)| (v, c))
        != Some((st.repo_data_version, cat));
    if groups_need_rebuild {
        if cat_changed {
            if w.get_repo_group_idx() != 0 {
                w.set_repo_group_idx(0);
            }
            if w.get_repo_folder_idx() != 0 {
                w.set_repo_folder_idx(0);
            }
        }
        let mut groups = BTreeSet::new();
        for e in &snap.repo_catalog.entries {
            if repo_matches_category(e, cat) && !e.parent_folder.is_empty() {
                let g = repo_parent_group(&e.parent_folder);
                if !g.is_empty() {
                    groups.insert(g.to_string());
                }
            }
        }
        st.repo_groups_cache = groups.into_iter().collect();
        let mut group_opts = Vec::with_capacity(st.repo_groups_cache.len() + 1);
        group_opts.push(SharedString::from("全部大类"));
        for g in &st.repo_groups_cache {
            group_opts.push(SharedString::from(g.as_str()));
        }
        w.set_repo_group_options(ModelRc::from(Rc::new(VecModel::from(group_opts))));
    }

    let raw_group_idx = w.get_repo_group_idx();
    let clamped_group_idx = if st.repo_groups_cache.len() >= 2 {
        raw_group_idx.clamp(0, st.repo_groups_cache.len() as i32)
    } else {
        0
    };
    if clamped_group_idx != raw_group_idx {
        w.set_repo_group_idx(clamped_group_idx);
    }

    let selected_group = if clamped_group_idx > 0 && st.repo_groups_cache.len() >= 2 {
        st.repo_groups_cache
            .get((clamped_group_idx - 1) as usize)
            .map(String::as_str)
    } else {
        None
    };

    // Rebuild sorted unique folder list ONLY when catalog version, category, or group changes.
    let folders_key = (st.repo_data_version, cat, clamped_group_idx);
    if st.last_repo_folders_key != Some(folders_key) {
        st.last_repo_folders_key = Some(folders_key);
        if (cat_changed || (prev_group_idx.is_some() && prev_group_idx != Some(clamped_group_idx)))
            && w.get_repo_folder_idx() != 0
        {
            w.set_repo_folder_idx(0);
        }
        let mut folders = BTreeSet::new();
        for e in &snap.repo_catalog.entries {
            if repo_matches_category(e, cat) && !e.parent_folder.is_empty() {
                if let Some(target_group) = selected_group
                    && repo_parent_group(&e.parent_folder) != target_group
                {
                    continue;
                }
                folders.insert(e.parent_folder.clone());
            }
        }
        st.repo_folders_cache = folders.into_iter().collect();
        let mut folder_opts = Vec::with_capacity(st.repo_folders_cache.len() + 1);
        folder_opts.push(SharedString::from("全部目录"));
        for f in &st.repo_folders_cache {
            let label = if let Some(target_group) = selected_group {
                f.strip_prefix(target_group)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or(f.as_str())
            } else {
                f.as_str()
            };
            folder_opts.push(SharedString::from(label));
        }
        w.set_repo_folder_options(ModelRc::from(Rc::new(VecModel::from(folder_opts))));
    }

    let folder_idx = w.get_repo_folder_idx();
    let clamped_folder_idx = folder_idx.clamp(0, st.repo_folders_cache.len() as i32);
    if clamped_folder_idx != folder_idx {
        w.set_repo_folder_idx(clamped_folder_idx);
    }

    // Preserve active search debounce on unrelated snapshot ticks.
    let query = if !force && st.repo_filter_due_at.is_some() {
        st.last_repo_key
            .as_ref()
            .map(|k| k.5.clone())
            .unwrap_or_default()
    } else {
        w.get_repo_search_text().to_lowercase()
    };

    let key = (
        st.repo_data_version,
        st.repo_pending_version,
        cat,
        clamped_group_idx,
        clamped_folder_idx,
        query.clone(),
    );
    if !force && st.last_repo_key.as_ref() == Some(&key) {
        return;
    }
    st.last_repo_key = Some(key);
    let selected_folder = if clamped_folder_idx > 0 {
        st.repo_folders_cache
            .get((clamped_folder_idx - 1) as usize)
            .map(String::as_str)
    } else {
        None
    };

    let indices: Vec<usize> = snap
        .repo_catalog
        .entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            if !repo_matches_category(e, cat) {
                return None;
            }
            if let Some(target_group) = selected_group
                && repo_parent_group(&e.parent_folder) != target_group
            {
                return None;
            }
            if let Some(target_dir) = selected_folder
                && e.parent_folder != target_dir
            {
                return None;
            }
            if !query.is_empty()
                && !st
                    .repo_search_index
                    .get(idx)
                    .is_some_and(|hay| hay.contains(&query))
            {
                return None;
            }
            Some(idx)
        })
        .collect();
    let shown = indices.len();
    w.set_repo_count_text(SharedString::from(format!(
        "共 {} / {} 项",
        shown,
        snap.repo_catalog.entries.len()
    )));
    let model = RepoFilteredModel {
        snapshot: Arc::clone(snap),
        indices,
        pending_paths: st.pending_repo_paths.clone(),
        notify: ModelNotify::default(),
    };
    w.set_repo_entries(ModelRc::from(Rc::new(model)));
}

pub(crate) fn sync_logs_to_window(w: &AppWindow, st: &mut UiState, force: bool) {
    let min_rank = w.get_log_min_level_idx().clamp(0, 3) as u8;
    let query = w.get_log_filter_text().to_lowercase();
    let key = (st.last_log_seq, st.logs.len(), min_rank as i32, query.clone());
    if !force && st.last_logs_key.as_ref() == Some(&key) {
        return;
    }
    st.last_logs_key = Some(key);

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

    // All matching logs for virtualized LogsPage ListView (no 250 cap)
    let filtered: Vec<LogItem> = st
        .logs
        .iter()
        .filter(|e| {
            e.level.rank() >= min_rank
                && (query.is_empty()
                    || e.target.to_lowercase().contains(&query)
                    || e.message.to_lowercase().contains(&query))
        })
        .cloned()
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

fn path_parent_dir(file_path: &str) -> &str {
    file_path
        .rsplit_once('/')
        .or_else(|| file_path.rsplit_once('\\'))
        .map(|(dir, _)| dir)
        .unwrap_or("")
}

fn repo_category_label(raw: &str) -> &str {
    if raw.eq_ignore_ascii_case("Pathing") {
        "地图追踪"
    } else if raw.eq_ignore_ascii_case("Javascript") || raw.eq_ignore_ascii_case("js") {
        "自动化脚本"
    } else if raw.eq_ignore_ascii_case("Combat") {
        "战斗策略"
    } else if raw.eq_ignore_ascii_case("Tcg") {
        "七圣召唤"
    } else if raw.eq_ignore_ascii_case("OneDragon") || raw.eq_ignore_ascii_case("one_dragon") {
        "一条龙"
    } else {
        raw
    }
}

fn format_repo_display_name(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if bytes.len() > 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b".json") {
        &raw[..raw.len() - 5]
    } else if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".txt") {
        &raw[..raw.len() - 4]
    } else {
        raw
    }
}

fn repo_parent_group(parent_folder: &str) -> &str {
    if parent_folder.is_empty() {
        ""
    } else {
        parent_folder.split('/').next().unwrap_or(parent_folder)
    }
}

fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

fn format_repo_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.split_once("~|~") {
        let head = head.trim();
        let tail_clean = tail
            .replace("~|~", " — ")
            .replace("&&&", " · ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if head.is_empty() {
            return tail_clean;
        }
        if tail_clean.is_empty() {
            return head.to_string();
        }
        // 避免形如 "Foo~|~Foo&&&说明" 拼出 "Foo — Foo · 说明"
        if tail_clean.starts_with(head) {
            let after = tail_clean[head.len()..].trim_start_matches([' ', '·', '—', '-', ':', '：']);
            if after.is_empty() {
                return head.to_string();
            }
            return format!("{head} — {after}");
        }
        return format!("{head} — {tail_clean}");
    }
    let normalized = trimmed.replace("&&&", " · ");
    normalized.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 从 JS 脚本名称与简介中提取更适合中文玩家阅读的主标题与精简简介：
/// 当 `raw_name` 为纯英文目录名且 `raw_desc` 以 `<中文名>~|~<正文>` 开头时，
/// 将中文名提升为主标题，正文作为简介，避免主标题全是英文且简介重复标题。
fn format_js_display_and_desc(raw_name: &str, raw_desc: &str) -> (String, String) {
    let name = raw_name.trim();
    let desc = raw_desc.trim();
    if let Some((head, tail)) = desc.split_once("~|~") {
        let head = head.trim();
        let tail_clean = tail
            .replace("~|~", " — ")
            .replace("&&&", " · ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let dedup_tail = if !head.is_empty() && tail_clean.starts_with(head) {
            tail_clean[head.len()..]
                .trim_start_matches([' ', '·', '—', '-', ':', '：'])
                .to_string()
        } else {
            tail_clean
        };
        if !head.is_empty() {
            // 英文目录名 + 中文前缀 -> 提升中文前缀为主标题
            if !contains_cjk(name) && contains_cjk(head) {
                return (head.to_string(), dedup_tail);
            }
            // 前缀与名称相同，或名称已含中文且前缀仅为英文别名（且正文不为空）-> 不把英文别名塞进简介开头
            if head.eq_ignore_ascii_case(name)
                || (contains_cjk(name) && !contains_cjk(head) && !dedup_tail.is_empty())
            {
                return (name.to_string(), dedup_tail);
            }
        }
    }
    (name.to_string(), format_repo_description(desc))
}

fn format_compact_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 14 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        format!(
            "{}-{}-{} {}:{}",
            &trimmed[0..4],
            &trimmed[4..6],
            &trimmed[6..8],
            &trimmed[8..10],
            &trimmed[10..12]
        )
    } else {
        trimmed.to_string()
    }
}

fn format_repo_version(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.len() == 14 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &trimmed[0..4], &trimmed[4..6], &trimmed[6..8])
    } else if trimmed.starts_with('v') || trimmed.starts_with('V') {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

fn repo_matches_category(e: &bgi_control::RepoEntrySummary, cat: i32) -> bool {
    match cat {
        1 => e.category.eq_ignore_ascii_case("Pathing"),
        2 => e.category.eq_ignore_ascii_case("js") || e.category.eq_ignore_ascii_case("Javascript"),
        3 => e.category.eq_ignore_ascii_case("Combat"),
        4 => e.category.eq_ignore_ascii_case("Tcg"),
        5 => e.subscribed,
        6 => e.has_update,
        _ => true,
    }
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

fn compute_task_progress(snap: &UiSnapshot) -> (f32, String) {
    if let Some(prog) = &snap.script_group_progress {
        let total = prog.project_total.max(1);
        let ratio = (prog.project_index as f32 / total as f32).clamp(0.0, 1.0);
        return (
            ratio,
            format!(
                "任务合集「{}」 {}/{} · {} (第 {} 次)",
                prog.group_name,
                prog.project_index + 1,
                prog.project_total,
                prog.project_name,
                prog.run_num
            ),
        );
    }
    match &snap.task_state {
        TaskState::Pathing {
            task_name,
            current_index,
            total_points,
            ..
        }
        | TaskState::Stopping {
            task_name,
            current_index,
            total_points,
            ..
        } => {
            let ratio = if *total_points > 0 {
                (*current_index as f32 / *total_points as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (ratio, format!("{task_name} ({current_index}/{total_points})"))
        }
        TaskState::Idle | TaskState::Previewing | TaskState::Error(_) => (0.0, String::new()),
        other => (0.0, format_task_label_inner(other)),
    }
}

fn format_mask_overlay_status(snap: &UiSnapshot) -> String {
    let cfg = &snap.config;
    let mut parts = Vec::new();
    if cfg.skill_cd.enabled {
        parts.push("技能CD悬浮");
    }
    if cfg.map_mask.enabled {
        parts.push("地图点位遮罩");
    }
    if cfg.html_mask.enabled {
        parts.push("HTML HUD遮罩");
    }
    if parts.is_empty() {
        if snap.capturer_active {
            "截图已激活 · 当前无启用的遮罩图层".to_string()
        } else {
            "未启用任何遮罩图层".to_string()
        }
    } else if snap.capturer_active {
        format!("已激活（截图运行中）：{}", parts.join(" / "))
    } else {
        format!("已勾选（待启动截图后生效）：{}", parts.join(" / "))
    }
}

fn format_status_summary(snap: &UiSnapshot) -> (String, Color) {
    if let Some(prog) = &snap.script_group_progress {
        return (
            format!(
                "任务合集 · {} [{}/{}]",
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
        return format!(
            "{} ({}/{})",
            prog.project_name,
            prog.project_index + 1,
            prog.project_total
        );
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

#[cfg(test)]
mod js_format_tests {
    use super::*;

    #[test]
    fn promotes_chinese_title_from_desc_prefix() {
        let (title, desc) = format_js_display_and_desc(
            "1Remote_RDP_Autoreconnection",
            "1Remote RDP 自动重连~|~用于自动重连远程桌面连接的脚本。\n在连接断开时自动尝试重新连接。",
        );
        assert_eq!(title, "1Remote RDP 自动重连");
        assert_eq!(
            desc,
            "用于自动重连远程桌面连接的脚本。 在连接断开时自动尝试重新连接。"
        );
    }

    #[test]
    fn deduplicates_repeated_prefix_in_desc() {
        let (title, desc) = format_js_display_and_desc(
            "AIPC珍贵宝箱无限刷",
            "AutoInfinitePreciousChest~|~AutoInfinitePreciousChest&&&默认按键检测",
        );
        assert_eq!(title, "AIPC珍贵宝箱无限刷");
        assert_eq!(desc, "默认按键检测");

        let (t2, d2) = format_js_display_and_desc(
            "AutoInfinitePreciousChest",
            "AutoInfinitePreciousChest~|~AutoInfinitePreciousChest&&&默认按键检测",
        );
        assert_eq!(t2, "AutoInfinitePreciousChest");
        assert_eq!(d2, "默认按键检测");
    }
}
