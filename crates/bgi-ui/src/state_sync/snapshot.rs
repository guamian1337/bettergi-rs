use crate::ShellStore;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{
    CvDebugResult, HotkeyAction, HotkeyBinding, SalvagePreviewStopReason, ScriptGroupSummary,
    TaskState, UiSnapshot, WindowCandidate,
};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{
    AddProjectCandidateItem, AddProjectSelection, AppWindow, CaptureStore, HomeStore, HotkeyItem,
    LeaseItem, ModalStore, OneDragonStepRow, PathingStore, RepoStore, ScriptsStore, SettingsStore,
    TasksStore, TriggersStore, UiState,
};
use super::{
    avg_ms, compute_task_progress, format_compact_timestamp, format_js_display_and_desc,
    format_mask_overlay_status, format_repo_display_name, format_repo_version,
    format_status_summary, format_task_label, hotkey_action_id, hydrate_config_drafts,
    lists::{format_skipped_actions, split_relative_pathing_folder_and_name, strip_pathing_root},
    matches_all_tokens, path_parent_dir, sync_js_scripts_to_window, sync_paths_to_window,
    sync_repo_entries_to_window, sync_script_groups_to_window, ProjectKind, BUILTIN_DAILY_ITEMS,
};

fn format_window_title(selected: Option<&WindowCandidate>) -> String {
    match selected {
        Some(win) => format!(
            "BetterGI-RS — {} [{}]（HWND 0x{:X}）",
            win.title, win.process_name, win.hwnd
        ),
        None => "BetterGI-RS".to_string(),
    }
}

fn format_selected_window_label(snap: &UiSnapshot) -> String {
    snap.selected_window
        .as_ref()
        .map(|win| format!("{}（{}×{}）", win.title, win.width, win.height))
        .unwrap_or_else(|| "未选择窗口".to_string())
}

fn format_capture_fps_text(snap: &UiSnapshot) -> String {
    if snap.capturer_active && snap.capture_stats.measured_fps < 0.05 {
        "待机中（等待触发）".to_string()
    } else {
        format!(
            "{:.1} FPS · {:.1}ms",
            snap.capture_stats.measured_fps, snap.capture_stats.last_capture_ms
        )
    }
}

fn format_capture_stats_text(snap: &UiSnapshot) -> String {
    format!(
        "{}×{} · {:.1} FPS · {:.1}ms · 已采集 {} 帧",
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
    let mut win_opts = vec!["自动选择（未绑定）".to_string()];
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
        "来源：{} · 坐标：{} · 置信度：{} · 视角：{} · 朝向：{} · 耗时：{}",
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
        let mut strat_opts = vec![SharedString::from("自动按队伍选择")];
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
    _prev: Option<&UiSnapshot>,
) {
    set_str_if_changed!(w.global::<ShellStore>(), get_active_task_label, set_active_task_label, format_task_label(snap));

    // Task progress ratio & detail
    let (progress_ratio, progress_detail) = compute_task_progress(snap);
    set_if_changed!(w.global::<ShellStore>(), get_task_progress_ratio, set_task_progress_ratio, progress_ratio);
    set_str_if_changed!(w.global::<ShellStore>(), get_task_progress_detail, set_task_progress_detail, progress_detail);

    if let Some(salv) = &snap.last_salvage_preview_report {
        let failure_suffix = salv
            .failure
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|msg| format!(" · 异常：{msg}"))
            .unwrap_or_default();
        w.set_last_salvage_summary(SharedString::from(format!(
            "已扫描 {} 页 · 可分解 {} 件 · 跳过：锁定 {} / 五星 {} / 空位 {} · 停止原因：{}{}",
            salv.pages_seen,
            salv.candidates.len(),
            salv.skipped.locked,
            salv.skipped.five_star,
            salv.skipped.empty,
            format_salvage_stop_reason(salv.stop_reason),
            failure_suffix
        )));
    }
}

fn format_salvage_stop_reason(reason: Option<SalvagePreviewStopReason>) -> &'static str {
    match reason {
        None => "未记录",
        Some(SalvagePreviewStopReason::Complete) => "已完成",
        Some(SalvagePreviewStopReason::EmptyPage) => "当前页为空",
        Some(SalvagePreviewStopReason::PageLimit) => "达到页数上限",
        Some(SalvagePreviewStopReason::NoProgress) => "连续未发现新候选",
        Some(SalvagePreviewStopReason::InteractionBudget) => "达到操作次数上限",
        Some(SalvagePreviewStopReason::Failed) => "识别或操作失败",
        Some(SalvagePreviewStopReason::Cancelled) => "已取消",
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

    // Pathing (cached + tree + count text)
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
            || p.config.pathing_dir != snap.config.pathing_dir
    }) {
        sync_paths_to_window(w, st, snap, prev.is_none());
    }

    if w.global::<ModalStore>().get_add_project_modal_open()
        && prev.is_none_or(|p| {
            p.paths != snap.paths
                || p.js_scripts != snap.js_scripts
                || p.script_groups != snap.script_groups
                || p.config.pathing_dir != snap.config.pathing_dir
        })
    {
        sync_add_project_modal_items(w, st, snap);
    }
}

pub(crate) fn is_script_group_type(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "scriptgroup" | "group" | "配置组" | "子配置组"
    )
}

pub(crate) struct TargetGroupIndex<'a> {
    pub(crate) path_any_dir: HashSet<&'a str>,
    pub(crate) path_exact_norm: HashSet<(String, &'a str)>,
    pub(crate) path_exact_raw: HashSet<(&'a str, &'a str)>,
    pub(crate) js_folders: HashSet<&'a str>,
    pub(crate) js_names: HashSet<&'a str>,
    pub(crate) builtins: HashSet<&'a str>,
    pub(crate) child_groups: HashSet<&'a str>,
}

impl<'a> TargetGroupIndex<'a> {
    pub(crate) fn from_group(group: Option<&'a ScriptGroupSummary>, pathing_dir: &str) -> Self {
        let mut idx = Self {
            path_any_dir: HashSet::new(),
            path_exact_norm: HashSet::new(),
            path_exact_raw: HashSet::new(),
            js_folders: HashSet::new(),
            js_names: HashSet::new(),
            builtins: HashSet::new(),
            child_groups: HashSet::new(),
        };
        let Some(g) = group else {
            return idx;
        };
        for p in &g.projects {
            if is_script_group_type(&p.project_type) {
                if !p.name.is_empty() {
                    idx.child_groups.insert(p.name.as_str());
                }
                continue;
            }
            match ProjectKind::parse(&p.project_type) {
                ProjectKind::Pathing => {
                    let display_name = format_repo_display_name(p.name.as_str());
                    if p.folder_name.is_empty() {
                        idx.path_any_dir.insert(p.name.as_str());
                        idx.path_any_dir.insert(display_name);
                    } else {
                        let norm_folder = strip_pathing_root(p.folder_name.as_str(), pathing_dir);
                        idx.path_exact_norm.insert((norm_folder.clone(), p.name.as_str()));
                        idx.path_exact_norm.insert((norm_folder, display_name));
                        idx.path_exact_raw.insert((p.folder_name.as_str(), p.name.as_str()));
                        idx.path_exact_raw.insert((p.folder_name.as_str(), display_name));
                    }
                }
                ProjectKind::Javascript => {
                    if !p.folder_name.is_empty() {
                        idx.js_folders.insert(p.folder_name.as_str());
                    }
                    if !p.name.is_empty() {
                        idx.js_names.insert(p.name.as_str());
                    }
                }
                ProjectKind::Builtin => {
                    if !p.folder_name.is_empty() {
                        idx.builtins.insert(p.folder_name.as_str());
                    }
                }
                _ => {}
            }
        }
        idx
    }

    pub(crate) fn is_path_added(&self, file_path: &str, name: &str, pathing_dir: &str) -> bool {
        let raw_dir = path_parent_dir(file_path);
        let (rel_dir, raw_fname) = split_relative_pathing_folder_and_name(file_path, pathing_dir);
        let display_fname = format_repo_display_name(&raw_fname);
        let display_name = format_repo_display_name(name);
        if self.path_any_dir.contains(raw_fname.as_str())
            || self.path_any_dir.contains(display_fname)
            || self.path_any_dir.contains(name)
            || self.path_any_dir.contains(display_name)
        {
            return true;
        }
        if self.path_exact_raw.contains(&(raw_dir, raw_fname.as_str()))
            || self.path_exact_raw.contains(&(raw_dir, display_fname))
            || self.path_exact_raw.contains(&(raw_dir, name))
            || self.path_exact_raw.contains(&(raw_dir, display_name))
        {
            return true;
        }
        self.path_exact_norm.contains(&(rel_dir.clone(), raw_fname.as_str()))
            || self.path_exact_norm.contains(&(rel_dir.clone(), display_fname))
            || self.path_exact_norm.contains(&(rel_dir.clone(), name))
            || self.path_exact_norm.contains(&(rel_dir, display_name))
    }

    pub(crate) fn is_js_added(&self, folder_name: &str, name: &str) -> bool {
        self.js_folders.contains(folder_name) || self.js_names.contains(name)
    }

    pub(crate) fn is_builtin_added(&self, key: &str) -> bool {
        self.builtins.contains(key)
    }

    pub(crate) fn is_child_group_added(&self, group_name: &str) -> bool {
        self.child_groups.contains(group_name)
    }

    pub(crate) fn is_item_added(&self, tab: i32, id: &str, snap: &UiSnapshot) -> bool {
        match tab {
            1 => {
                let js_name = snap
                    .js_scripts
                    .iter()
                    .find(|s| s.folder_name == id)
                    .map(|s| s.name.as_str())
                    .unwrap_or(id);
                self.is_js_added(id, js_name)
            }
            2 => self.is_builtin_added(id),
            3 => self.is_child_group_added(id),
            _ => {
                let path_name = snap
                    .paths
                    .iter()
                    .find(|p| p.file_path == id)
                    .map(|p| p.name.as_str())
                    .unwrap_or(id);
                self.is_path_added(id, path_name, &snap.config.pathing_dir)
            }
        }
    }
}

#[derive(Default)]
struct AddProjectPathTreeNode {
    subdirs: BTreeMap<String, AddProjectPathTreeNode>,
    leaves: Vec<AddProjectCandidateItem>,
    total_leaves: i32,
    added_leaves: i32,
    selected_leaves: i32,
}

impl AddProjectPathTreeNode {
    fn insert_leaf(&mut self, parts: &[&str], row: AddProjectCandidateItem) {
        self.total_leaves += 1;
        if row.already_added {
            self.added_leaves += 1;
        }
        if row.selected && !row.already_added {
            self.selected_leaves += 1;
        }
        if let Some((first, rest)) = parts.split_first() {
            self.subdirs
                .entry((*first).to_string())
                .or_default()
                .insert_leaf(rest, row);
        } else {
            self.leaves.push(row);
        }
    }

    fn collect_selectable_leaves(&self, out: &mut Vec<String>) {
        for child in self.subdirs.values() {
            child.collect_selectable_leaves(out);
        }
        for leaf in &self.leaves {
            if !leaf.already_added {
                out.push(leaf.id.to_string());
            }
        }
    }

    fn find_dir(&self, parts: &[&str]) -> Option<&Self> {
        if let Some((first, rest)) = parts.split_first() {
            self.subdirs.get(*first).and_then(|c| c.find_dir(rest))
        } else {
            Some(self)
        }
    }
}

fn build_add_project_path_tree(
    snap: &UiSnapshot,
    query_lower: &str,
    index: &TargetGroupIndex<'_>,
    only_unadded: bool,
    selection: &AddProjectSelection,
) -> (AddProjectPathTreeNode, usize, usize) {
    let mut root = AddProjectPathTreeNode::default();
    let total = snap.paths.len();
    let mut shown = 0usize;
    let pathing_dir = snap.config.pathing_dir.as_str();
    for p in &snap.paths {
        let rel_dir = strip_pathing_root(path_parent_dir(&p.file_path), pathing_dir);
        let display_name = format_repo_display_name(p.name.as_str());
        let already = index.is_path_added(&p.file_path, &p.name, pathing_dir);
        if only_unadded && already {
            continue;
        }
        if !query_lower.is_empty() {
            let hay = format!("{} {} {} {}", display_name, p.name, rel_dir, p.file_path);
            if !matches_all_tokens(&hay, query_lower) {
                continue;
            }
        }
        let skipped = format_skipped_actions(&p.skipped_actions);
        let subtitle = match (rel_dir.is_empty(), skipped.is_empty()) {
            (false, false) => format!("{rel_dir} · 跳过：{skipped}"),
            (false, true) => rel_dir.clone(),
            (true, false) => format!("跳过：{skipped}"),
            (true, true) => String::new(),
        };
        let parts: Vec<&str> = rel_dir.split('/').filter(|s| !s.is_empty()).collect();
        root.insert_leaf(
            &parts,
            AddProjectCandidateItem {
                id: SharedString::from(p.file_path.as_str()),
                name: SharedString::from(display_name),
                subtitle: SharedString::from(subtitle),
                category: SharedString::from("采集路线"),
                selected: selection.contains(0, p.file_path.as_str()),
                already_added: already,
                is_dir: false,
                depth: 0,
                expanded: false,
                child_count: 0,
                selected_count: 0,
                added_count: 0,
            },
        );
        shown += 1;
    }
    (root, shown, total)
}

fn flatten_add_project_path_tree(
    node: &AddProjectPathTreeNode,
    prefix: &str,
    depth: i32,
    expanded_dirs: &HashSet<String>,
    auto_expand: bool,
    out: &mut Vec<AddProjectCandidateItem>,
) {
    for (dir_name, child) in &node.subdirs {
        let path_key = if prefix.is_empty() {
            dir_name.clone()
        } else {
            format!("{prefix}/{dir_name}")
        };
        let expanded = auto_expand || expanded_dirs.contains(&path_key);
        let selectable = (child.total_leaves - child.added_leaves).max(0);
        let all_selected = selectable > 0 && child.selected_leaves >= selectable;
        let all_added = child.total_leaves > 0 && child.added_leaves >= child.total_leaves;
        out.push(AddProjectCandidateItem {
            id: SharedString::from(path_key.as_str()),
            name: SharedString::from(dir_name.as_str()),
            subtitle: SharedString::from(path_key.as_str()),
            category: SharedString::from("采集路线"),
            selected: all_selected,
            already_added: all_added,
            is_dir: true,
            depth,
            expanded,
            child_count: child.total_leaves,
            selected_count: child.selected_leaves,
            added_count: child.added_leaves,
        });
        if expanded {
            flatten_add_project_path_tree(child, &path_key, depth + 1, expanded_dirs, auto_expand, out);
        }
    }
    for mut leaf in node.leaves.clone() {
        leaf.depth = depth;
        out.push(leaf);
    }
}

pub(crate) fn build_add_project_dir_selectable_leaves(
    snap: &UiSnapshot,
    dir_id: &str,
    query_lower: &str,
    target_group_name: &str,
    only_unadded: bool,
) -> Vec<String> {
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let index = TargetGroupIndex::from_group(target_group, &snap.config.pathing_dir);
    let empty_sel = AddProjectSelection::default();
    let (root, _, _) = build_add_project_path_tree(snap, query_lower, &index, only_unadded, &empty_sel);
    let parts: Vec<&str> = dir_id.split('/').filter(|s| !s.is_empty()).collect();
    let mut leaves = Vec::new();
    if let Some(dir_node) = root.find_dir(&parts) {
        dir_node.collect_selectable_leaves(&mut leaves);
    }
    leaves
}

pub(crate) fn toggle_add_project_dir_selection(
    snap: &UiSnapshot,
    dir_id: &str,
    query_lower: &str,
    target_group_name: &str,
    only_unadded: bool,
    selection: &mut AddProjectSelection,
) -> Option<(bool, usize)> {
    let selectable = build_add_project_dir_selectable_leaves(
        snap,
        dir_id,
        query_lower,
        target_group_name,
        only_unadded,
    );
    if selectable.is_empty() {
        return None;
    }
    let all_selected = selectable.iter().all(|id| selection.contains(0, id));
    let mut affected = 0usize;
    if all_selected {
        for id in &selectable {
            if selection.remove(0, id) {
                affected += 1;
            }
        }
        Some((false, affected))
    } else {
        for id in selectable {
            if selection.insert(0, id) {
                affected += 1;
            }
        }
        Some((true, affected))
    }
}

pub(crate) fn select_all_visible_add_projects_in_selection(
    tab: i32,
    visible_items: &[AddProjectCandidateItem],
    selection: &mut AddProjectSelection,
) -> usize {
    let mut added = 0usize;
    for item in visible_items {
        if !item.is_dir && !item.already_added && selection.insert(tab, item.id.as_str()) {
            added += 1;
        }
    }
    added
}

pub(crate) fn build_add_project_candidate_items(
    snap: &UiSnapshot,
    tab: i32,
    query_lower: &str,
    target_group_name: &str,
    only_unadded: bool,
    expanded_dirs: &HashSet<String>,
    selection: &AddProjectSelection,
) -> (Vec<AddProjectCandidateItem>, String) {
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let index = TargetGroupIndex::from_group(target_group, &snap.config.pathing_dir);
    let mut items: Vec<AddProjectCandidateItem> = Vec::new();
    let result_text = match tab {
        1 => {
            let total = snap.js_scripts.len();
            for s in &snap.js_scripts {
                let (display_name, clean_desc) =
                    format_js_display_and_desc(s.name.as_str(), s.description.as_str());
                let already = index.is_js_added(s.folder_name.as_str(), s.name.as_str());
                if only_unadded && already {
                    continue;
                }
                let ver = format_repo_version(s.version.as_str());
                if !query_lower.is_empty()
                    && !matches_all_tokens(
                        &format!(
                            "{} {} {} {} {}",
                            display_name, s.name, s.folder_name, s.version, clean_desc
                        ),
                        query_lower,
                    )
                {
                    continue;
                }
                let subtitle = match (ver.is_empty(), clean_desc.is_empty()) {
                    (false, false) => format!("{ver} · {clean_desc}"),
                    (false, true) => ver,
                    (true, false) => clean_desc,
                    (true, true) => String::new(),
                };
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(s.folder_name.as_str()),
                    name: SharedString::from(display_name),
                    subtitle: SharedString::from(subtitle),
                    category: SharedString::from("自动化脚本"),
                    selected: selection.contains(1, s.folder_name.as_str()),
                    already_added: already,
                    is_dir: false,
                    depth: 0,
                    expanded: false,
                    child_count: 0,
                    selected_count: 0,
                    added_count: 0,
                });
            }
            let shown = items.len();
            if only_unadded {
                format!("未添加 {shown} / 共 {total} 个脚本")
            } else if !query_lower.is_empty() {
                format!("匹配 {shown} / 共 {total} 个脚本")
            } else {
                format!("共 {total} 个脚本")
            }
        }
        2 => {
            let total = BUILTIN_DAILY_ITEMS.len();
            for &(key, label) in BUILTIN_DAILY_ITEMS {
                let already = index.is_builtin_added(key);
                if only_unadded && already {
                    continue;
                }
                if !query_lower.is_empty()
                    && !matches_all_tokens(&format!("{key} {label}"), query_lower)
                {
                    continue;
                }
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(key),
                    name: SharedString::from(label),
                    subtitle: SharedString::from("内置日常动作"),
                    category: SharedString::from("内置日常"),
                    selected: selection.contains(2, key),
                    already_added: already,
                    is_dir: false,
                    depth: 0,
                    expanded: false,
                    child_count: 0,
                    selected_count: 0,
                    added_count: 0,
                });
            }
            let shown = items.len();
            if only_unadded {
                format!("未添加 {shown} / 共 {total} 项日常")
            } else if !query_lower.is_empty() {
                format!("匹配 {shown} / 共 {total} 项日常")
            } else {
                format!("共 {total} 项日常")
            }
        }
        3 => {
            let eligible: Vec<&ScriptGroupSummary> = snap
                .script_groups
                .iter()
                .filter(|g| g.name != target_group_name)
                .collect();
            let total = eligible.len();
            for g in eligible {
                let already = index.is_child_group_added(g.name.as_str());
                if only_unadded && already {
                    continue;
                }
                if !query_lower.is_empty() && !matches_all_tokens(&g.name, query_lower) {
                    continue;
                }
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(g.name.as_str()),
                    name: SharedString::from(g.name.as_str()),
                    subtitle: SharedString::from(format!("共 {} 项", g.project_count)),
                    category: SharedString::from("子清单"),
                    selected: selection.contains(3, g.name.as_str()),
                    already_added: already,
                    is_dir: false,
                    depth: 0,
                    expanded: false,
                    child_count: 0,
                    selected_count: 0,
                    added_count: 0,
                });
            }
            let shown = items.len();
            if only_unadded {
                format!("未添加 {shown} / 共 {total} 个子清单")
            } else if !query_lower.is_empty() {
                format!("匹配 {shown} / 共 {total} 个子清单")
            } else {
                format!("共 {total} 个子清单")
            }
        }
        _ => {
            let (root, shown, total) =
                build_add_project_path_tree(snap, query_lower, &index, only_unadded, selection);
            flatten_add_project_path_tree(
                &root,
                "",
                0,
                expanded_dirs,
                !query_lower.is_empty(),
                &mut items,
            );
            if only_unadded {
                format!("未添加 {shown} / 共 {total} 条路线")
            } else if !query_lower.is_empty() {
                format!("匹配 {shown} / 共 {total} 条路线")
            } else {
                format!("共 {total} 条路线")
            }
        }
    };
    (items, result_text)
}

pub(crate) fn sync_add_project_modal_items(w: &AppWindow, st: &UiState, snap: &UiSnapshot) {
    let modal = w.global::<ModalStore>();
    let tab = modal.get_add_project_modal_tab();
    let query_lower = modal.get_add_project_modal_search().to_lowercase();
    let target_group_name = if st.add_project_target_group.is_empty() {
        st.selected_group_name.as_str()
    } else {
        st.add_project_target_group.as_str()
    };
    let (items, result_text) = build_add_project_candidate_items(
        snap,
        tab,
        &query_lower,
        target_group_name,
        st.add_project_only_unadded,
        &st.add_project_expanded_dirs,
        &st.add_project_selected,
    );
    let counts = st.add_project_selected.tab_counts();
    set_str_if_changed!(
        modal,
        get_add_project_target_group,
        set_add_project_target_group,
        target_group_name
    );
    set_if_changed!(
        modal,
        get_add_project_only_unadded,
        set_add_project_only_unadded,
        st.add_project_only_unadded
    );
    set_str_if_changed!(
        modal,
        get_add_project_result_text,
        set_add_project_result_text,
        result_text
    );
    set_if_changed!(
        modal,
        get_add_project_modal_selected_count,
        set_add_project_modal_selected_count,
        st.add_project_selected.len() as i32
    );
    set_if_changed!(modal, get_add_project_tab0_selected_count, set_add_project_tab0_selected_count, counts[0]);
    set_if_changed!(modal, get_add_project_tab1_selected_count, set_add_project_tab1_selected_count, counts[1]);
    set_if_changed!(modal, get_add_project_tab2_selected_count, set_add_project_tab2_selected_count, counts[2]);
    set_if_changed!(modal, get_add_project_tab3_selected_count, set_add_project_tab3_selected_count, counts[3]);
    modal.set_add_project_modal_items(ModelRc::from(Rc::new(VecModel::from(items))));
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
        "提交：{} · 完成：{} · 丢弃：{} · 按时完成率：{:.1}% · 排队平均延迟：{} μs\n抓屏耗时：{:.2}ms · 识别耗时：{:.2}ms · 决策耗时：{:.2}ms · 输入耗时：{:.2}ms",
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
                    "分解最高星级必须是 1 到 4 的整数（不包含 5 星）",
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
            ("辅助运行中".to_string(), Color::from_rgb_u8(34, 197, 94))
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
            ("异常：连接超时".to_string(), Color::from_rgb_u8(220, 56, 56))
        );

        // 活跃脚本优先级高于 task_state
        snap.active_script_name = Some("AutoDomain".to_string());
        assert_eq!(
            format_status_summary(&snap),
            ("脚本 · AutoDomain".to_string(), Color::from_rgb_u8(34, 197, 94))
        );

        // 自由清单进度优先级最高（project_index 为 1-based）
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
                "自由清单 · 每日一条龙 [2/4]".to_string(),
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
        assert_eq!(compute_task_progress(&snap), (0.0, "蒙德路线（3/0）".to_string()));

        // current_index > total_points 钳制到 1.0
        snap.task_state = TaskState::Pathing {
            task_id: 1,
            task_name: "蒙德路线".to_string(),
            current_index: 12,
            total_points: 10,
        };
        assert_eq!(compute_task_progress(&snap), (1.0, "蒙德路线（12/10）".to_string()));

        // Stopping 正常比例
        snap.task_state = TaskState::Stopping {
            task_id: 2,
            task_name: "璃月路线".to_string(),
            current_index: 2,
            total_points: 8,
        };
        let (ratio, detail) = compute_task_progress(&snap);
        assert!((ratio - 0.25).abs() < 1e-6);
        assert_eq!(detail, "璃月路线（2/8）");

        // script_group_progress 中 project_total == 0 安全保护（1-based）
        snap.script_group_progress = Some(ScriptGroupProgress {
            group_name: "清单A".to_string(),
            project_name: "脚本1".to_string(),
            project_index: 1,
            project_total: 0,
            run_num: 1,
        });
        assert_eq!(
            compute_task_progress(&snap),
            (0.0, "自由清单「清单A」 1/0 · 脚本1（第 1 次）".to_string())
        );

        // script_group_progress 正常进度（1-based：第 2/4 项）
        snap.script_group_progress = Some(ScriptGroupProgress {
            group_name: "清单A".to_string(),
            project_name: "脚本2".to_string(),
            project_index: 2,
            project_total: 4,
            run_num: 3,
        });
        let (g_ratio, g_detail) = compute_task_progress(&snap);
        assert!((g_ratio - 0.25).abs() < 1e-6);
        assert_eq!(g_detail, "自由清单「清单A」 2/4 · 脚本2（第 3 次）");
    }

    #[test]
    fn window_title_label_and_selector_options() {
        let mut snap = UiSnapshot::default();
        assert_eq!(format_window_title(None), "BetterGI-RS");
        assert_eq!(format_selected_window_label(&snap), "未选择窗口");
        assert_eq!(
            build_window_selector_options(&snap),
            (vec!["自动选择（未绑定）".to_string()], vec![None], 0)
        );

        let win1 = mk_window(0x1010, "窗口一", "proc_a.exe");
        let win2 = mk_window(0x20A0, "原神", "YuanShen.exe");
        snap.available_windows = vec![win1, win2.clone()];
        snap.selected_window = Some(win2);

        assert_eq!(
            format_window_title(snap.selected_window.as_ref()),
            "BetterGI-RS — 原神 [YuanShen.exe]（HWND 0x20A0）"
        );
        assert_eq!(format_selected_window_label(&snap), "原神（1920×1080）");
        assert_eq!(
            build_window_selector_options(&snap),
            (
                vec![
                    "自动选择（未绑定）".to_string(),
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
        assert_eq!(format_capture_fps_text(&snap), "0.0 FPS · 0.0ms");

        // 已激活截图且 FPS < 0.05 显示待机
        snap.capturer_active = true;
        assert_eq!(format_capture_fps_text(&snap), "待机中（等待触发）");

        // 正常高帧率
        snap.capture_stats.measured_fps = 59.95;
        snap.capture_stats.last_capture_ms = 8.34;
        assert_eq!(format_capture_fps_text(&snap), "60.0 FPS · 8.3ms");
        assert_eq!(
            format_capture_stats_text(&snap),
            "1920×1080 · 60.0 FPS · 8.3ms · 已采集 42 帧"
        );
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
            "来源：小地图 · 坐标：- · 置信度：- · 视角：- · 朝向：- · 耗时：-"
        );

        // game_x Some + game_y None must still format coordinate as "-"
        cv.game_x = Some(123.45);
        cv.game_y = None;
        cv.match_confidence = Some(0.9876);
        cv.camera_angle = Some(45.67);
        assert_eq!(
            format_cv_debug_summary(&cv),
            "来源：小地图 · 坐标：- · 置信度：0.99 · 视角：45.7 · 朝向：- · 耗时：-"
        );

        // Complete fields
        cv.game_y = Some(678.94);
        cv.character_angle = Some(180);
        cv.elapsed_ms = Some(12.5);
        assert_eq!(
            format_cv_debug_summary(&cv),
            "来源：小地图 · 坐标：(123.4, 678.9) · 置信度：0.99 · 视角：45.7 · 朝向：180 · 耗时：12.5 ms"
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
        assert!(idle_text.contains("提交：0 · 完成：0 · 丢弃：0 · 按时完成率：0.0% · 排队平均延迟：0 μs"));
        assert!(idle_text.contains("抓屏耗时：0.00ms · 识别耗时：0.00ms · 决策耗时：0.00ms · 输入耗时：0.00ms"));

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
        assert!(active_text.contains("提交：120 · 完成：118 · 丢弃：2 · 按时完成率：98.5% · 排队平均延迟：450 μs"));
        assert!(active_text.contains("抓屏耗时：2.50ms · 识别耗时：15.00ms · 决策耗时：0.75ms · 输入耗时：2.50ms"));
    }

    #[test]
    fn format_salvage_stop_reason_maps_all_variants_to_chinese() {
        assert_eq!(super::format_salvage_stop_reason(None), "未记录");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::Complete)), "已完成");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::EmptyPage)), "当前页为空");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::PageLimit)), "达到页数上限");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::NoProgress)), "连续未发现新候选");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::InteractionBudget)), "达到操作次数上限");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::Failed)), "识别或操作失败");
        assert_eq!(super::format_salvage_stop_reason(Some(SalvagePreviewStopReason::Cancelled)), "已取消");
    }
}


