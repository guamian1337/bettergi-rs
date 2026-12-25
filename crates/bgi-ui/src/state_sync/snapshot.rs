use crate::ShellStore;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{
    CvDebugResult, HotkeyAction, HotkeyBinding, ScriptGroupSummary, TaskOutcome, TaskReport,
    TaskState, UiSnapshot, WindowCandidate,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{AppWindow, HomeStore, HotkeyItem, LeaseItem, OneDragonStepRow, PathingStore, RepoStore, ScriptsStore, UiState, CaptureStore, SettingsStore, TasksStore, TriggersStore};
use super::{
    avg_ms, compute_task_progress, format_compact_timestamp, format_mask_overlay_status,
    format_status_summary, format_task_label, hotkey_action_id, hydrate_config_drafts,
    sync_js_scripts_to_window, sync_key_mouse_scripts_to_window, sync_paths_to_window,
    sync_repo_entries_to_window, sync_script_groups_to_window,
};

fn format_window_title(selected: Option<&WindowCandidate>) -> String {
    match selected {
        Some(win) => format!(
            "BetterGI-RS — {} [{}] (HWND 0x{:X})",
            win.title, win.process_name, win.hwnd
        ),
        None => "BetterGI-RS".to_string(),
    }
}

fn format_selected_window_label(snap: &UiSnapshot) -> String {
    snap.selected_window
        .as_ref()
        .map(|win| format!("{} ({}x{})", win.title, win.width, win.height))
        .unwrap_or_else(|| "未选择窗口".to_string())
}

fn format_capture_fps_text(snap: &UiSnapshot) -> String {
    if snap.capturer_active && snap.capture_stats.measured_fps < 0.05 {
        "待机中（等待触发）".to_string()
    } else {
        format!(
            "{:.1} FPS ({:.1}ms)",
            snap.capture_stats.measured_fps, snap.capture_stats.last_capture_ms
        )
    }
}

fn format_capture_stats_text(snap: &UiSnapshot) -> String {
    format!(
        "{}x{} · {:.1} FPS · {:.1}ms · 共 {} 帧",
        snap.capture_stats.source_width,
        snap.capture_stats.source_height,
        snap.capture_stats.measured_fps,
        snap.capture_stats.last_capture_ms,
        snap.capture_stats.captured_frames
    )
}

fn format_trigger_badge(snap: &UiSnapshot) -> String {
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
    format!("{enabled_triggers}/5")
}

fn format_repo_badge(snap: &UiSnapshot) -> (String, bool) {
    let text = if snap.repo_catalog.updatable_count > 0 {
        format!("+{}", snap.repo_catalog.updatable_count)
    } else if !snap.repo_catalog.subscribed_paths.is_empty() {
        snap.repo_catalog.subscribed_paths.len().to_string()
    } else {
        String::new()
    };
    let has_dot = snap.repo_catalog.updating || snap.repo_catalog.updatable_count > 0;
    (text, has_dot)
}

fn build_window_selector_options(snap: &UiSnapshot) -> (Vec<String>, Vec<Option<isize>>, i32) {
    let mut win_opts = vec!["(自动/未选择)".to_string()];
    let mut hwnds = vec![None];
    let mut selected_idx = 0i32;
    let sel_hwnd = snap.selected_window.as_ref().map(|x| x.hwnd);
    for (i, cand) in snap.available_windows.iter().enumerate() {
        win_opts.push(format!("{} [{}]", cand.title, cand.process_name));
        hwnds.push(Some(cand.hwnd));
        if sel_hwnd == Some(cand.hwnd) {
            selected_idx = (i + 1) as i32;
        }
    }
    (win_opts, hwnds, selected_idx)
}

fn format_task_report_summary(rep: &TaskReport) -> String {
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
    format!(
        "任务：{}（#{}）  ·  结果：{}  ·  轮次：{}/{}  ·  阶段：{}  ·  耗时：{}{}",
        rep.task_name,
        rep.task_id,
        outcome,
        rep.runs_completed,
        rep.runs_requested,
        rep.stage,
        elapsed_str,
        fail
    )
}

fn apply_shell_and_window_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    // Status summary & top bar
    let task_busy = snap.task_state.is_task_active()
        || snap.script_group_progress.is_some()
        || snap.active_script_name.is_some();
    set_if_changed!(w.global::<ShellStore>(), get_pip_active, set_pip_active, snap.pip_active);
    set_if_changed!(w.global::<ShellStore>(), get_capturer_active, set_capturer_active, snap.capturer_active);
    set_if_changed!(w.global::<ShellStore>(), get_triggers_active, set_triggers_active, snap.triggers_active);
    set_if_changed!(w.global::<ShellStore>(), get_task_busy, set_task_busy, task_busy);
    set_if_changed!(w.global::<ShellStore>(), get_raw_input_active, set_raw_input_active, snap.raw_input_active);
    set_str_if_changed!(w.global::<ShellStore>(), get_raw_input_error, set_raw_input_error, snap.raw_input_error.as_deref().unwrap_or(""));
    set_str_if_changed!(w.global::<ShellStore>(), get_last_raw_key, set_last_raw_key, snap.last_raw_key.as_deref().unwrap_or(""));

    let (status_text, dot_color) = format_status_summary(snap);
    set_str_if_changed!(w.global::<ShellStore>(), get_status_summary, set_status_summary, status_text);
    set_if_changed!(w.global::<ShellStore>(), get_status_dot_color, set_status_dot_color, dot_color);

    // Dynamic window title (field-compare before formatting)
    let title_changed = match (&st.last_window_title_key, &snap.selected_window) {
        (None, None) => prev.is_none(),
        (Some(prev_win), Some(win)) => {
            prev_win.hwnd != win.hwnd
                || prev_win.title != win.title
                || prev_win.process_name != win.process_name
        }
        _ => true,
    };
    if title_changed {
        st.last_window_title_key = snap
            .selected_window
            .as_ref()
            .map(|win| WindowTitleKey { hwnd: win.hwnd, title: win.title.clone(), process_name: win.process_name.clone() });
        let win_title = format_window_title(snap.selected_window.as_ref());
        set_str_if_changed!(w, get_window_title, set_window_title, win_title);
    }

    // Window selector options (only rebuild when list or selection changes so open dropdowns aren't dismissed)
    let windows_changed = prev.is_none_or(|p| {
        p.available_windows != snap.available_windows || p.selected_window != snap.selected_window
    });
    if windows_changed {
        let win_label = format_selected_window_label(snap);
        set_str_if_changed!(w.global::<ShellStore>(), get_selected_window_label, set_selected_window_label, win_label);
        let (opts, hwnds, selected_idx) = build_window_selector_options(snap);
        st.window_hwnds = hwnds;
        let win_opts: Vec<SharedString> = opts.into_iter().map(SharedString::from).collect();
        w.global::<ShellStore>().set_window_options(ModelRc::from(Rc::new(VecModel::from(win_opts))));
        w.global::<ShellStore>().set_selected_window_idx(selected_idx);
    }
}

fn format_cv_debug_summary(cv: &CvDebugResult) -> String {
    let fmt_f = |v: Option<f64>, digits: usize| -> String {
        match v {
            Some(x) => format!("{:.*}", digits, x),
            None => "-".to_string(),
        }
    };
    let coord = match (cv.game_x, cv.game_y) {
        (Some(x), Some(y)) => format!("({:.1}, {:.1})", x, y),
        _ => "-".to_string(),
    };
    let elapsed = match cv.elapsed_ms {
        Some(ms) => format!("{ms} ms"),
        None => "-".to_string(),
    };
    format!(
        "来源: {} | 坐标: {} | 置信度: {} | 视角: {} | 朝向: {} | 耗时: {}",
        cv.source_label,
        coord,
        fmt_f(cv.match_confidence, 2),
        fmt_f(cv.camera_angle.map(f64::from), 1),
        cv.character_angle
            .map_or_else(|| "-".to_string(), |a| format!("{a}")),
        elapsed
    )
}

fn apply_capture_and_cv_snapshot(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    set_if_changed!(&w.global::<CaptureStore>(), get_preview_enabled, set_preview_enabled, snap.preview_enabled);
    set_if_changed!(&w.global::<CaptureStore>(), get_frame_recording, set_frame_recording, snap.frame_recording);
    set_if_changed!(&w.global::<CaptureStore>(), get_frame_replaying, set_frame_replaying, snap.frame_replaying);
    set_if_changed!(&w.global::<ScriptsStore>(), get_key_mouse_recording, set_key_mouse_recording, snap.key_mouse_recording);

    let fps_text = format_capture_fps_text(snap);
    set_str_if_changed!(w.global::<ShellStore>(), get_capture_fps_text, set_capture_fps_text, fps_text);
    let stats_text = format_capture_stats_text(snap);
    set_str_if_changed!(&w.global::<CaptureStore>(), get_capture_stats_text, set_capture_stats_text, stats_text);

    // CV Debug (diff-guarded by updated_seq)
    let cv = &snap.cv_debug;
    if prev.is_none_or(|p| p.cv_debug.updated_seq != cv.updated_seq) {
        if cv.updated_seq > 0 {
            set_str_if_changed!(
                &w.global::<CaptureStore>(),
                get_cv_debug_summary,
                set_cv_debug_summary,
                format_cv_debug_summary(cv)
            );
            set_str_if_changed!(&w.global::<CaptureStore>(), get_cv_ocr_text, set_cv_ocr_text,
                cv.ocr_text.as_deref().unwrap_or("")
            );
        } else {
            set_str_if_changed!(&w.global::<CaptureStore>(), get_cv_debug_summary, set_cv_debug_summary, "");
            set_str_if_changed!(&w.global::<CaptureStore>(), get_cv_ocr_text, set_cv_ocr_text, "");
        }
    }
}

fn apply_triggers_and_tasks_badges(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    // Badges
    set_str_if_changed!(w.global::<ShellStore>(), get_trigger_badge, set_trigger_badge, format_trigger_badge(snap));
    set_str_if_changed!(w.global::<ShellStore>(), get_group_badge, set_group_badge, snap.script_groups.len().to_string());
    set_str_if_changed!(w.global::<ShellStore>(), get_path_badge, set_path_badge, snap.paths.len().to_string());
    set_if_changed!(&w.global::<HomeStore>(), get_path_count, set_path_count, snap.paths.len() as i32);
    set_if_changed!(&w.global::<HomeStore>(), get_group_count, set_group_count, snap.script_groups.len() as i32);

    // Mask overlay live status summary
    set_str_if_changed!(&w.global::<TriggersStore>(), get_mask_overlay_status, set_mask_overlay_status, format_mask_overlay_status(snap));

    let (repo_badge, repo_has_dot) = format_repo_badge(snap);
    set_str_if_changed!(w.global::<ShellStore>(), get_repo_badge, set_repo_badge, repo_badge);
    set_if_changed!(w.global::<ShellStore>(), get_repo_has_dot, set_repo_has_dot, repo_has_dot);

    // Trigger leases (diff-guarded to avoid unnecessary VecModel rebuilds)
    let leases_changed = prev.is_none_or(|p| {
        p.trigger_leases.len() != snap.trigger_leases.len()
            || p.trigger_leases
                .iter()
                .zip(snap.trigger_leases.iter())
                .any(|(a, b)| a.id != b.id || a.name != b.name || a.options != b.options)
    });
    if leases_changed {
        let leases: Vec<LeaseItem> = snap
            .trigger_leases
            .iter()
            .map(|l| LeaseItem {
                id: l.id as i32,
                name: SharedString::from(l.name.as_str()),
                options_text: SharedString::from(l.options.to_string()),
            })
            .collect();
        w.global::<TriggersStore>().set_trigger_leases(ModelRc::from(Rc::new(VecModel::from(leases))));
    }
}

fn apply_task_options_snapshot(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    let cfg = &snap.config;
    // Fight strategies & domains (rebuild options ONLY when changed so open ComboBoxes aren't dismissed)
    let strat_changed = prev.is_none_or(|p| {
        p.config.auto_fight.strategy_name != cfg.auto_fight.strategy_name
            || p.fight_strategies != snap.fight_strategies
    });
    if strat_changed {
        let mut strat_opts = vec![SharedString::from("(自动按队伍选择)")];
        let mut strat_idx = 0i32;
        for (i, name) in snap.fight_strategies.iter().enumerate() {
            strat_opts.push(SharedString::from(name.as_str()));
            if !cfg.auto_fight.strategy_name.is_empty() && cfg.auto_fight.strategy_name == *name {
                strat_idx = (i + 1) as i32;
            }
        }
        w.global::<TasksStore>().set_fight_strategy_names(ModelRc::from(Rc::new(VecModel::from(strat_opts))));
        w.global::<TasksStore>().set_fight_strategy_idx(strat_idx);
    }

    let dom_changed = prev.is_none_or(|p| {
        p.config.auto_domain.domain_name != cfg.auto_domain.domain_name
            || p.domain_names != snap.domain_names
    });
    if dom_changed {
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
        w.global::<TasksStore>().set_domain_names(ModelRc::from(Rc::new(VecModel::from(dom_opts))));
        w.global::<TasksStore>().set_domain_idx(dom_idx);
    }

    // OneDragon steps (diff-guarded so drag-to-reorder isn't interrupted by unrelated ticks)
    let od_changed = prev.is_none_or(|p| {
        p.config.one_dragon.steps.len() != cfg.one_dragon.steps.len()
            || p.config
                .one_dragon
                .steps
                .iter()
                .zip(cfg.one_dragon.steps.iter())
                .any(|(a, b)| {
                    a.id != b.id || a.name != b.name || a.kind != b.kind || a.enabled != b.enabled
                })
    });
    if od_changed {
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
        w.global::<TasksStore>().set_one_dragon_steps(ModelRc::from(Rc::new(VecModel::from(od_steps))));
    }
}

fn apply_task_state_and_report_snapshot(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    set_str_if_changed!(w.global::<ShellStore>(), get_active_task_label, set_active_task_label, format_task_label(snap));

    // Task progress ratio & detail
    let (progress_ratio, progress_detail) = compute_task_progress(snap);
    set_if_changed!(w.global::<ShellStore>(), get_task_progress_ratio, set_task_progress_ratio, progress_ratio);
    set_str_if_changed!(w.global::<ShellStore>(), get_task_progress_detail, set_task_progress_detail, progress_detail);

    // Character profile (diff-guarded so VecModel isn't rebuilt every 100ms tick)
    if prev.is_none_or(|p| p.last_character_profile != snap.last_character_profile) {
        if let Some(prof) = &snap.last_character_profile {
            set_str_if_changed!(&w.global::<TasksStore>(), get_profile_captured_at, set_profile_captured_at, prof.captured_at.as_str());
            set_str_if_changed!(&w.global::<TasksStore>(), get_profile_summary, set_profile_summary, prof.summary.as_str());
            let details: Vec<SharedString> = prof
                .details
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect();
            w.global::<TasksStore>().set_profile_details(ModelRc::from(Rc::new(VecModel::from(details))));
        } else {
            set_str_if_changed!(&w.global::<TasksStore>(), get_profile_captured_at, set_profile_captured_at, "");
            set_str_if_changed!(&w.global::<TasksStore>(), get_profile_summary, set_profile_summary, "");
            w.global::<TasksStore>().set_profile_details(ModelRc::from(Rc::new(VecModel::from(Vec::new()))));
        }
    }

    // Task report & salvage preview report (diff-guarded)
    if prev.is_none_or(|p| p.last_task_report != snap.last_task_report) {
        if let Some(rep) = &snap.last_task_report {
            set_str_if_changed!(
                &w.global::<TasksStore>(),
                get_last_report_summary,
                set_last_report_summary,
                format_task_report_summary(rep)
            );
        } else {
            set_str_if_changed!(&w.global::<TasksStore>(), get_last_report_summary, set_last_report_summary, "");
        }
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
}

fn apply_repo_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    prev: Option<&UiSnapshot>,
) {
    set_if_changed!(&w.global::<RepoStore>(), get_repo_ready, set_repo_ready, snap.repo_catalog.repo_ready);
    set_if_changed!(&w.global::<RepoStore>(), get_repo_updating, set_repo_updating, snap.repo_catalog.updating);
    set_str_if_changed!(&w.global::<RepoStore>(), get_repo_time, set_repo_time, format_compact_timestamp(snap.repo_catalog.repo_time.as_str()));
    set_str_if_changed!(&w.global::<RepoStore>(), get_repo_progress_text, set_repo_progress_text, snap.repo_catalog.progress_text.as_str());
    set_if_changed!(&w.global::<RepoStore>(), get_repo_updatable_count, set_repo_updatable_count, i32::try_from(snap.repo_catalog.updatable_count).unwrap_or(i32::MAX));
    set_if_changed!(&w.global::<RepoStore>(), get_repo_subscribed_count, set_repo_subscribed_count, i32::try_from(snap.repo_catalog.subscribed_paths.len()).unwrap_or(i32::MAX));
    sync_repo_entries_to_window(w, st, snap, prev.is_none());
}

fn resolve_selected_group_name(current: &str, groups: &[ScriptGroupSummary]) -> String {
    if current.is_empty() {
        return groups.first().map(|g| g.name.clone()).unwrap_or_default();
    }
    if groups.iter().any(|g| g.name == current) {
        current.to_string()
    } else {
        groups.first().map(|g| g.name.clone()).unwrap_or_default()
    }
}

fn apply_groups_paths_and_scripts_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    prev: Option<&UiSnapshot>,
) {
    // Script groups (skip O(N) re-hash on idle ticks when snapshot slices are unchanged)
    let script_groups_or_js_changed = prev.is_none_or(|p| {
        p.script_groups != snap.script_groups
            || p.js_scripts != snap.js_scripts
            || p.script_group_progress != snap.script_group_progress
    });
    if script_groups_or_js_changed {
        let resolved = resolve_selected_group_name(&st.selected_group_name, &snap.script_groups);
        if resolved != st.selected_group_name {
            st.selected_group_name = resolved;
        }
        sync_script_groups_to_window(w, st, snap);
    }

    // Scripts (cached + search filter)
    let active_script = snap.active_script_name.as_deref().unwrap_or("");
    set_str_if_changed!(&w.global::<ScriptsStore>(), get_active_script_name, set_active_script_name, active_script);
    if prev.is_none_or(|p| {
        p.js_scripts != snap.js_scripts
            || p.script_groups != snap.script_groups
            || p.active_script_name != snap.active_script_name
    }) {
        sync_js_scripts_to_window(w, st, snap, prev.is_none());
    }

    if prev.is_none_or(|p| p.key_mouse_scripts != snap.key_mouse_scripts) {
        let km_items: Vec<SharedString> = snap
            .key_mouse_scripts
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect();
        w.global::<ScriptsStore>().set_key_mouse_scripts(ModelRc::from(Rc::new(VecModel::from(km_items))));
    }
    if prev.is_none_or(|p| {
        p.key_mouse_scripts != snap.key_mouse_scripts || p.script_groups != snap.script_groups
    }) {
        sync_key_mouse_scripts_to_window(w, st, snap, prev.is_none());
    }

    // Pathing (cached + folder filter + count text)
    set_str_if_changed!(&w.global::<PathingStore>(), get_active_path_file, set_active_path_file,
        snap.active_path_file.as_deref().unwrap_or("")
    );
    set_if_changed!(&w.global::<PathingStore>(), get_pathing_running, set_pathing_running,
        matches!(
            snap.task_state,
            TaskState::Pathing { .. } | TaskState::Stopping { .. }
        )
    );
    if prev.is_none_or(|p| {
        p.paths != snap.paths
            || p.script_groups != snap.script_groups
            || p.active_path_file != snap.active_path_file
    }) {
        sync_paths_to_window(w, st, snap, prev.is_none());
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct HotkeyComboKey {
    ctrl: bool,
    alt: bool,
    shift: bool,
    win: bool,
    vk: u16,
}

fn hotkey_combo_key(hk: &HotkeyBinding) -> HotkeyComboKey {
    HotkeyComboKey {
        ctrl: hk.modifiers.ctrl,
        alt: hk.modifiers.alt,
        shift: hk.modifiers.shift,
        win: hk.modifiers.win,
        vk: hk.vk,
    }
}

fn build_hotkey_items(
    hotkeys: &[HotkeyBinding],
    capturing_for: Option<HotkeyAction>,
) -> (String, Vec<HotkeyItem>) {
    let mut combo_owners: HashMap<HotkeyComboKey, Vec<&'static str>> = HashMap::new();
    let mut emergency_combo = String::new();
    for hk in hotkeys {
        if hk.action == HotkeyAction::EmergencyStop {
            emergency_combo = hk.display_combo();
        }
        if hk.vk != 0 {
            combo_owners
                .entry(hotkey_combo_key(hk))
                .or_default()
                .push(hk.action.label());
        }
    }

    let hk_items: Vec<HotkeyItem> = hotkeys
        .iter()
        .map(|hk| {
            let conflict_with = if hk.vk != 0 {
                let key = hotkey_combo_key(hk);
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
                capturing: capturing_for == Some(hk.action),
                conflict_with: SharedString::from(conflict_with),
            }
        })
        .collect();
    (emergency_combo, hk_items)
}

fn apply_hotkeys_snapshot(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    let cfg = &snap.config;
    set_if_changed!(w.global::<ShellStore>(), get_any_hotkey_capturing, set_any_hotkey_capturing, snap.capturing_hotkey_for.is_some());

    let hotkeys_changed = prev.is_none_or(|p| {
        p.capturing_hotkey_for != snap.capturing_hotkey_for
            || p.config.hotkeys.len() != cfg.hotkeys.len()
            || p.config
                .hotkeys
                .iter()
                .zip(cfg.hotkeys.iter())
                .any(|(a, b)| a.action != b.action || a.vk != b.vk || a.modifiers != b.modifiers)
    });
    if hotkeys_changed {
        let (emergency_combo, hk_items) =
            build_hotkey_items(&cfg.hotkeys, snap.capturing_hotkey_for);
        set_str_if_changed!(w.global::<ShellStore>(), get_emergency_stop_hotkey, set_emergency_stop_hotkey, emergency_combo);
        w.global::<CaptureStore>().set_hotkeys(ModelRc::from(Rc::new(VecModel::from(hk_items))));
    }
}

fn format_runtime_metrics_summary(rm: &bgi_control::RuntimeMetricsSnapshot) -> String {
    format!(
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
    )
}

fn apply_runtime_metrics_snapshot(w: &AppWindow, snap: &UiSnapshot, prev: Option<&UiSnapshot>) {
    if prev.is_none_or(|p| p.runtime_metrics != snap.runtime_metrics) {
        let rm_text = format_runtime_metrics_summary(&snap.runtime_metrics);
        set_str_if_changed!(
            w.global::<SettingsStore>(),
            get_runtime_metrics_summary,
            set_runtime_metrics_summary,
            rm_text
        );
    }
}

fn apply_execution_gating(
    w: &AppWindow,
    snap: &UiSnapshot,
    prev: Option<&UiSnapshot>,
) {
    let cfg = &snap.config;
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WindowTitleKey {
    pub(crate) hwnd: isize,
    pub(crate) title: String,
    pub(crate) process_name: String,
}

pub(crate) fn apply_snapshot(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    prev: Option<&UiSnapshot>,
) {
    apply_shell_and_window_snapshot(w, st, snap, prev);
    apply_capture_and_cv_snapshot(w, snap, prev);
    apply_triggers_and_tasks_badges(w, snap, prev);
    apply_task_options_snapshot(w, snap, prev);
    apply_task_state_and_report_snapshot(w, snap, prev);
    apply_repo_snapshot(w, st, snap, prev);
    apply_groups_paths_and_scripts_snapshot(w, st, snap, prev);
    apply_hotkeys_snapshot(w, snap, prev);
    apply_runtime_metrics_snapshot(w, snap, prev);

    // Diff-based hydration of editable draft fields:
    // Only overwrite a UI field when backend config actually changed relative to `prev`,
    // so DetectGenshinInstallPath / BrowseGenshinInstallPath / BrowsePathingDir write back
    // without clobbering unsaved user edits in unrelated fields.
    hydrate_config_drafts(w, &snap.config, prev.map(|p| &p.config));

    apply_execution_gating(w, snap, prev);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::ScriptGroupProgress;
    use slint::Color;

    fn mk_window(hwnd: isize, title: &str, process_name: &str) -> WindowCandidate {
        WindowCandidate {
            hwnd,
            title: title.to_string(),
            process_name: process_name.to_string(),
            width: 1920,
            height: 1080,
        }
    }

    #[test]
    fn status_summary_and_dot_color_cover_priority_and_states() {
        let mut snap = UiSnapshot::default();

        // 空闲 + 截图关闭
        assert_eq!(
            format_status_summary(&snap),
            ("空闲".to_string(), Color::from_rgb_u8(100, 116, 139))
        );

        // 空闲 + 截图活跃
        snap.capturer_active = true;
        assert_eq!(
            format_status_summary(&snap),
            ("截图与触发活跃".to_string(), Color::from_rgb_u8(34, 197, 94))
        );

        // 预览与错误状态
        snap.task_state = TaskState::Previewing;
        assert_eq!(
            format_status_summary(&snap),
            ("实时预览中".to_string(), Color::from_rgb_u8(56, 189, 248))
        );
        snap.task_state = TaskState::Error("连接超时".to_string());
        assert_eq!(
            format_status_summary(&snap),
            ("错误: 连接超时".to_string(), Color::from_rgb_u8(220, 56, 56))
        );

        // 活跃脚本优先级高于 task_state
        snap.active_script_name = Some("AutoDomain".to_string());
        assert_eq!(
            format_status_summary(&snap),
            ("脚本 · AutoDomain".to_string(), Color::from_rgb_u8(34, 197, 94))
        );

        // 任务合集进度优先级最高（project_index 为 1-based）
        snap.script_group_progress = Some(ScriptGroupProgress {
            group_name: "每日一条龙".to_string(),
            project_name: "清心采集".to_string(),
            project_index: 2,
            project_total: 4,
            run_num: 2,
        });
        assert_eq!(
            format_status_summary(&snap),
            (
                "任务合集 · 每日一条龙 [2/4]".to_string(),
                Color::from_rgb_u8(56, 189, 248)
            )
        );
    }

    #[test]
    fn task_progress_ratio_and_detail_cover_boundaries() {
        let mut snap = UiSnapshot::default();
        assert_eq!(compute_task_progress(&snap), (0.0, String::new()));

        // total_points == 0 不除零
        snap.task_state = TaskState::Pathing {
            task_id: 1,
            task_name: "蒙德路线".to_string(),
            current_index: 3,
            total_points: 0,
        };
        assert_eq!(compute_task_progress(&snap), (0.0, "蒙德路线 (3/0)".to_string()));

        // current_index > total_points 钳制到 1.0
        snap.task_state = TaskState::Pathing {
            task_id: 1,
            task_name: "蒙德路线".to_string(),
            current_index: 12,
            total_points: 10,
        };
        assert_eq!(compute_task_progress(&snap), (1.0, "蒙德路线 (12/10)".to_string()));

        // Stopping 正常比例
        snap.task_state = TaskState::Stopping {
            task_id: 2,
            task_name: "璃月路线".to_string(),
            current_index: 2,
            total_points: 8,
        };
        let (ratio, detail) = compute_task_progress(&snap);
        assert!((ratio - 0.25).abs() < 1e-6);
        assert_eq!(detail, "璃月路线 (2/8)");

        // script_group_progress 中 project_total == 0 安全保护（1-based）
        snap.script_group_progress = Some(ScriptGroupProgress {
            group_name: "合集A".to_string(),
            project_name: "脚本1".to_string(),
            project_index: 1,
            project_total: 0,
            run_num: 1,
        });
        assert_eq!(
            compute_task_progress(&snap),
            (0.0, "任务合集「合集A」 1/0 · 脚本1 (第 1 次)".to_string())
        );

        // script_group_progress 正常进度（1-based：第 2/4 项）
        snap.script_group_progress = Some(ScriptGroupProgress {
            group_name: "合集A".to_string(),
            project_name: "脚本2".to_string(),
            project_index: 2,
            project_total: 4,
            run_num: 3,
        });
        let (g_ratio, g_detail) = compute_task_progress(&snap);
        assert!((g_ratio - 0.25).abs() < 1e-6);
        assert_eq!(g_detail, "任务合集「合集A」 2/4 · 脚本2 (第 3 次)");
    }

    #[test]
    fn window_title_label_and_selector_options() {
        let mut snap = UiSnapshot::default();
        assert_eq!(format_window_title(None), "BetterGI-RS");
        assert_eq!(format_selected_window_label(&snap), "未选择窗口");
        assert_eq!(
            build_window_selector_options(&snap),
            (vec!["(自动/未选择)".to_string()], vec![None], 0)
        );

        let win1 = mk_window(0x1010, "窗口一", "proc_a.exe");
        let win2 = mk_window(0x20A0, "原神", "YuanShen.exe");
        snap.available_windows = vec![win1, win2.clone()];
        snap.selected_window = Some(win2);

        assert_eq!(
            format_window_title(snap.selected_window.as_ref()),
            "BetterGI-RS — 原神 [YuanShen.exe] (HWND 0x20A0)"
        );
        assert_eq!(format_selected_window_label(&snap), "原神 (1920x1080)");
        assert_eq!(
            build_window_selector_options(&snap),
            (
                vec![
                    "(自动/未选择)".to_string(),
                    "窗口一 [proc_a.exe]".to_string(),
                    "原神 [YuanShen.exe]".to_string(),
                ],
                vec![None, Some(0x1010), Some(0x20A0)],
                2
            )
        );

        // 已选中窗口不在候选列表时，选中索引回退为 0
        snap.selected_window = Some(mk_window(0x9999, "已关闭", "old.exe"));
        let (_, _, selected_idx) = build_window_selector_options(&snap);
        assert_eq!(selected_idx, 0);
    }

    #[test]
    fn badges_format_trigger_group_path_and_repo_states() {
        let mut snap = UiSnapshot::default();
        // trigger 徽标计数（先全部显式置为 false，再打开 2 项）
        snap.config.pathing_auto_pick = false;
        snap.config.auto_skip = false;
        snap.config.auto_eat = false;
        snap.config.quick_teleport = false;
        let baseline_zero = format_trigger_badge(&snap);
        snap.config.auto_skip = true;
        snap.config.auto_eat = true;
        assert_eq!(baseline_zero.ends_with("/5"), true);
        let base_num: usize = baseline_zero.split('/').next().unwrap().parse().unwrap();
        assert_eq!(format_trigger_badge(&snap), format!("{}/5", base_num + 2));

        // repo 徽标：空/空闲 -> ("", false)
        assert_eq!(format_repo_badge(&snap), (String::new(), false));

        // repo 徽标：更新中无订阅无更新 -> ("", true)
        snap.repo_catalog.updating = true;
        assert_eq!(format_repo_badge(&snap), (String::new(), true));

        // repo 徽标：仅有订阅 -> (订阅数, updating)
        snap.repo_catalog.updating = false;
        snap.repo_catalog.subscribed_paths = vec!["a".to_string(), "b".to_string()].into();
        assert_eq!(format_repo_badge(&snap), ("2".to_string(), false));

        // repo 徽标：有可更新项时优先显示 +N 且红点为 true
        snap.repo_catalog.updatable_count = 3;
        assert_eq!(format_repo_badge(&snap), ("+3".to_string(), true));
    }

    #[test]
    fn capture_fps_and_stats_text_cover_standby_and_active() {
        let mut snap = UiSnapshot::default();
        snap.capture_stats.source_width = 1920;
        snap.capture_stats.source_height = 1080;
        snap.capture_stats.measured_fps = 0.0;
        snap.capture_stats.last_capture_ms = 0.0;
        snap.capture_stats.captured_frames = 42;

        // 未激活截图时即使 FPS=0 也显示数值
        snap.capturer_active = false;
        assert_eq!(format_capture_fps_text(&snap), "0.0 FPS (0.0ms)");

        // 已激活截图且 FPS < 0.05 显示待机
        snap.capturer_active = true;
        assert_eq!(format_capture_fps_text(&snap), "待机中（等待触发）");

        // 正常高帧率
        snap.capture_stats.measured_fps = 59.95;
        snap.capture_stats.last_capture_ms = 8.34;
        assert_eq!(format_capture_fps_text(&snap), "60.0 FPS (8.3ms)");
        assert_eq!(
            format_capture_stats_text(&snap),
            "1920x1080 · 60.0 FPS · 8.3ms · 共 42 帧"
        );
    }

    #[test]
    fn task_report_summary_formats_outcomes_elapsed_and_failure() {
        let mut rep = TaskReport {
            task_id: 7,
            task_name: "自动秘境".to_string(),
            outcome: TaskOutcome::Success,
            runs_completed: 3,
            runs_requested: 3,
            current_index: None,
            total_points: 0,
            failure: None,
            stage: "done".to_string(),
            elapsed_ms: 850,
        };
        assert_eq!(
            format_task_report_summary(&rep),
            "任务：自动秘境（#7）  ·  结果：成功  ·  轮次：3/3  ·  阶段：done  ·  耗时：850 毫秒"
        );

        rep.outcome = TaskOutcome::Partial;
        rep.elapsed_ms = 12_340;
        assert!(format_task_report_summary(&rep).contains("结果：部分完成"));
        assert!(format_task_report_summary(&rep).contains("耗时：12.3 秒"));

        rep.outcome = TaskOutcome::Cancelled;
        rep.elapsed_ms = 125_000;
        assert!(format_task_report_summary(&rep).contains("结果：已取消"));
        assert!(format_task_report_summary(&rep).contains("耗时：2分05秒"));

        rep.outcome = TaskOutcome::Failed;
        rep.failure = Some("画面丢失".to_string());
        let failed = format_task_report_summary(&rep);
        assert!(failed.contains("结果：失败"));
        assert!(failed.ends_with("\n错误原因: 画面丢失"));
    }

    #[test]
    fn default_snapshot_pure_helpers_do_not_panic() {
        let snap = UiSnapshot::default();
        assert_eq!(format_window_title(snap.selected_window.as_ref()), "BetterGI-RS");
        assert_eq!(format_selected_window_label(&snap), "未选择窗口");
        assert_eq!(compute_task_progress(&snap), (0.0, String::new()));
        assert_eq!(format_repo_badge(&snap), (String::new(), false));
        assert!(format_trigger_badge(&snap).ends_with("/5"));
        assert!(!format_capture_stats_text(&snap).is_empty());
        assert_eq!(build_window_selector_options(&snap).2, 0);
    }

    #[test]
    fn build_hotkey_items_handles_conflicts_unbound_and_emergency_combo() {
        use bgi_control::ModifierMask;

        let ctrl_shift = ModifierMask {
            ctrl: true,
            shift: true,
            alt: false,
            win: false,
        };
        let none = ModifierMask::default();

        // 2-way conflict + unbound (vk == 0) never conflicts + EmergencyStop combo extraction
        let two_way = vec![
            HotkeyBinding {
                action: HotkeyAction::StartStopPathing,
                vk: 0x70, // F1
                modifiers: ctrl_shift,
            },
            HotkeyBinding {
                action: HotkeyAction::TogglePreview,
                vk: 0x70, // F1
                modifiers: ctrl_shift,
            },
            HotkeyBinding {
                action: HotkeyAction::EmergencyStop,
                vk: 0x1B, // Esc
                modifiers: none,
            },
            HotkeyBinding {
                action: HotkeyAction::TestPing,
                vk: 0,
                modifiers: none,
            },
        ];
        let (emergency, items) = build_hotkey_items(&two_way, Some(HotkeyAction::TogglePreview));
        assert_eq!(emergency, "Esc");
        assert_eq!(items.len(), 4);
        assert_eq!(items[0].conflict_with.as_str(), HotkeyAction::TogglePreview.label());
        assert_eq!(items[1].conflict_with.as_str(), HotkeyAction::StartStopPathing.label());
        assert!(items[1].capturing);
        assert!(!items[0].capturing);
        assert_eq!(items[2].conflict_with.as_str(), "");
        assert_eq!(items[3].conflict_with.as_str(), "");

        // Unbound entries sharing vk == 0 never conflict with each other
        let both_unbound = vec![
            HotkeyBinding {
                action: HotkeyAction::TogglePreview,
                vk: 0,
                modifiers: none,
            },
            HotkeyBinding {
                action: HotkeyAction::TestPing,
                vk: 0,
                modifiers: none,
            },
        ];
        let (emergency_empty, unbound_items) = build_hotkey_items(&both_unbound, None);
        assert_eq!(emergency_empty, "");
        assert_eq!(unbound_items[0].conflict_with.as_str(), "");
        assert_eq!(unbound_items[1].conflict_with.as_str(), "");

        // 3-way conflict joins other owner labels with "、"
        let three_way = vec![
            HotkeyBinding {
                action: HotkeyAction::StartStopPathing,
                vk: 0x71, // F2
                modifiers: none,
            },
            HotkeyBinding {
                action: HotkeyAction::TogglePreview,
                vk: 0x71, // F2
                modifiers: none,
            },
            HotkeyBinding {
                action: HotkeyAction::TestPing,
                vk: 0x71, // F2
                modifiers: none,
            },
        ];
        let (_, items3) = build_hotkey_items(&three_way, None);
        assert_eq!(
            items3[0].conflict_with.as_str(),
            format!(
                "{}、{}",
                HotkeyAction::TogglePreview.label(),
                HotkeyAction::TestPing.label()
            )
        );
        assert_eq!(
            items3[1].conflict_with.as_str(),
            format!(
                "{}、{}",
                HotkeyAction::StartStopPathing.label(),
                HotkeyAction::TestPing.label()
            )
        );
    }

    #[test]
    fn format_cv_debug_summary_covers_none_partial_coord_and_precision() {
        let mut cv = CvDebugResult {
            updated_seq: 1,
            source_label: "小地图".to_string(),
            game_x: None,
            game_y: None,
            match_confidence: None,
            floor: None,
            camera_angle: None,
            camera_confidence: None,
            character_angle: None,
            ocr_text: None,
            elapsed_ms: None,
        };
        assert_eq!(
            format_cv_debug_summary(&cv),
            "来源: 小地图 | 坐标: - | 置信度: - | 视角: - | 朝向: - | 耗时: -"
        );

        // game_x Some + game_y None must still format coordinate as "-"
        cv.game_x = Some(123.45);
        cv.game_y = None;
        cv.match_confidence = Some(0.9876);
        cv.camera_angle = Some(45.67);
        assert_eq!(
            format_cv_debug_summary(&cv),
            "来源: 小地图 | 坐标: - | 置信度: 0.99 | 视角: 45.7 | 朝向: - | 耗时: -"
        );

        // Complete fields
        cv.game_y = Some(678.94);
        cv.character_angle = Some(180);
        cv.elapsed_ms = Some(12.5);
        assert_eq!(
            format_cv_debug_summary(&cv),
            "来源: 小地图 | 坐标: (123.4, 678.9) | 置信度: 0.99 | 视角: 45.7 | 朝向: 180 | 耗时: 12.5 ms"
        );
    }

    #[test]
    fn resolve_selected_group_name_covers_all_four_transitions() {
        let g = |name: &str| ScriptGroupSummary {
            name: name.to_string(),
            ..Default::default()
        };
        let groups = vec![g("A"), g("B")];

        // 1. empty -> first
        assert_eq!(resolve_selected_group_name("", &groups), "A");
        // 2. deleted -> first
        assert_eq!(resolve_selected_group_name("Deleted", &groups), "A");
        // 3. all deleted -> empty
        assert_eq!(resolve_selected_group_name("A", &[]), "");
        assert_eq!(resolve_selected_group_name("", &[]), "");
        // 4. valid -> preserved
        assert_eq!(resolve_selected_group_name("B", &groups), "B");
    }

    #[test]
    fn format_runtime_metrics_summary_handles_zero_and_active_samples() {
        let idle = bgi_control::RuntimeMetricsSnapshot::default();
        let idle_text = super::format_runtime_metrics_summary(&idle);
        assert!(idle_text.contains("提交: 0 | 完成: 0 | 丢弃: 0 | 截止命中率: 0.0% | 队列平均延迟: 0 us"));
        assert!(idle_text.contains("抓帧均值: 0.00ms | 识别均值: 0.00ms | 决策均值: 0.00ms | 输入均值: 0.00ms"));

        let mut active = bgi_control::RuntimeMetricsSnapshot::default();
        active.submitted = 120;
        active.completed = 118;
        active.dropped = 2;
        active.deadline_hit_rate = 0.985;
        active.average_queue_delay_us = 450;
        active.capture.total_ms = 25.0;
        active.capture.samples = 10;
        active.recognition.total_ms = 120.0;
        active.recognition.samples = 8;
        active.decision.total_ms = 3.0;
        active.decision.samples = 4;
        active.input.total_ms = 5.0;
        active.input.samples = 2;
        let active_text = super::format_runtime_metrics_summary(&active);
        assert!(active_text.contains("提交: 120 | 完成: 118 | 丢弃: 2 | 截止命中率: 98.5% | 队列平均延迟: 450 us"));
        assert!(active_text.contains("抓帧均值: 2.50ms | 识别均值: 15.00ms | 决策均值: 0.75ms | 输入均值: 2.50ms"));
    }
}


