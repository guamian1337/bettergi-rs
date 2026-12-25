use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::CoreCommand;
use slint::{ComponentHandle, Model};

use crate::state_sync::{sync_js_scripts_to_window, sync_paths_to_window, ProjectKind};
use crate::{AppWindow, NavTab, PathingStore, PendingConfirmAction, ScriptsStore, UiState};
use super::{open_confirm_dialog, parse_u32, parse_u64, resolve_target_group};


pub(super) fn wire_pathing(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Pathing ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_save_pathing_dir(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "pathing.save_pathing_dir");
                st.send_cmd_silent("设置寻路目录",
                    CoreCommand::SetPathingDir(w.global::<PathingStore>().get_pathing_dir().to_string()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_browse_pathing_dir(move || {
            let mut st = super::try_borrow_state!(st, "pathing.browse_pathing_dir");
            st
                .send_cmd("浏览寻路目录", CoreCommand::BrowsePathingDir);
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_open_pathing_dir(move || {
            let mut st = super::try_borrow_state!(st, "pathing.open_pathing_dir");
            st
                .send_cmd("打开寻路目录", CoreCommand::OpenPathingDir);
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_browse_import_paths(move || {
            let mut st = super::try_borrow_state!(st, "pathing.browse_import_paths");
            st
                .send_cmd("导入追踪路线", CoreCommand::BrowseImportPathingFiles);
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_refresh_paths(move || {
            let mut st = super::try_borrow_state!(st, "pathing.refresh_paths");
            st
                .send_cmd("刷新路线列表", CoreCommand::RefreshPaths);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_save_pathing_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "pathing.save_pathing_options");
                st.send_cmd_silent("设置寻路次数",
                    CoreCommand::SetPathingRuns(parse_u32(&w.global::<PathingStore>().get_pathing_runs(), 1)),
                );
                st.send_cmd_silent("设置寻路间隔",
                    CoreCommand::SetPathingLoopDelayMs(parse_u64(
                        &w.global::<PathingStore>().get_pathing_loop_delay_ms(),
                        1000,
                    )),
                );
                st.send_cmd_silent(
                    "设置等待加载",
                    CoreCommand::SetPathingWaitForLoading(w.global::<PathingStore>().get_pathing_wait_loading()),
                );
                st.send_cmd_silent("设置自动拾取",
                    CoreCommand::SetPathingAutoPick(w.global::<PathingStore>().get_pathing_auto_pick()),
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_path_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "pathing.path_filter_changed");
                let only_unadded = w.global::<PathingStore>().get_path_only_unadded();
                let target_group = w.global::<PathingStore>().get_path_target_group().to_string();
                let search_cleared = w.global::<PathingStore>().get_path_search_filter().is_empty();
                let filter_changed = st.last_path_target_group != target_group
                    || st
                        .last_paths_key
                        .as_ref()
                        .is_none_or(|k| k.only_unadded != only_unadded);
                if filter_changed || search_cleared {
                    st.path_filter_due_at = None;
                    let snap = st.last_snapshot.clone();
                    sync_paths_to_window(&w, &mut st, &snap, false);
                } else {
                    st.path_filter_due_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_toggle_pathing_dir(move |path_key| {
            let key = path_key.to_string();
            let mut st = super::try_borrow_state!(st, "pathing.toggle_pathing_dir");
            if !st.expanded_pathing_dirs.remove(&key) {
                st.expanded_pathing_dirs.insert(key);
            }
            st.pathing_expand_version = st.pathing_expand_version.wrapping_add(1);
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_paths_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_add_pathing_dir_to_group(move |path_key| {
            let Some(w) = w_weak.upgrade() else { return };
            let key = path_key.to_string();
            let prefix = format!("{key}/");
            let mut st = super::try_borrow_state!(st, "pathing.add_pathing_dir_to_group");
            let ui_target = w.global::<PathingStore>().get_path_target_group().trim().to_string();
            let group = resolve_target_group(
                &ui_target,
                &st.selected_group_name,
                st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
            );
            let batch_items: Vec<bgi_control::BatchScriptGroupProject> = st
                .last_snapshot
                .paths
                .iter()
                .filter_map(|p| {
                    let raw_dir = p
                        .file_path
                        .rsplit_once('/')
                        .or_else(|| p.file_path.rsplit_once('\\'))
                        .map(|(d, _)| d)
                        .unwrap_or("");
                    let norm_dir = crate::state_sync::strip_pathing_root(
                        raw_dir,
                        &st.last_snapshot.config.pathing_dir,
                    );
                    if norm_dir != key && !norm_dir.starts_with(&prefix) {
                        return None;
                    }
                    let (folder_name, name) = split_path_folder_and_name(&p.file_path);
                    Some(bgi_control::BatchScriptGroupProject {
                        project_type: ProjectKind::Pathing.as_str().to_string(),
                        folder_name,
                        name,
                        js_script_settings: None,
                    })
                })
                .collect();
            let added = batch_items.len();
            if added == 0 {
                st.set_toast(format!("目录「{key}」下无可用路线"), false);
                return;
            }
            let exists = st.last_snapshot.script_groups.iter().any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建任务合集",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            if let Some(msg) = format_batch_add_confirm_msg(added, &group) {
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::BatchAddPathsToGroup {
                        group,
                        items: batch_items,
                    },
                    "确认整夹加入路线",
                    &msg,
                    "确认加入",
                    false,
                );
            } else {
                st.send_cmd_silent(
                    "整夹加入采集路线",
                    CoreCommand::BatchAddScriptGroupProjects {
                        group: group.clone(),
                        items: batch_items,
                    },
                );
                st.set_toast(format!("已将目录「{key}」的 {added} 条路线加入合集「{group}」"), false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_add_path_to_group(move |file_path| {
            let mut st = super::try_borrow_state!(st, "pathing.add_path_to_group");
            let ui_target = w_weak
                .upgrade()
                .map(|w| w.global::<PathingStore>().get_path_target_group().trim().to_string())
                .unwrap_or_default();
            let group = resolve_target_group(
                &ui_target,
                &st.selected_group_name,
                st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
            );
            let exists = st
                .last_snapshot
                .script_groups
                .iter()
                .any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建任务合集",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            let (folder_name, name) = split_path_folder_and_name(&file_path);
            st.send_cmd(
                "路线加入任务合集",
                CoreCommand::AddScriptGroupProject {
                    group,
                    project_type: ProjectKind::Pathing.as_str().to_string(),
                    folder_name,
                    name,
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_add_all_filtered_paths_to_group(move || {
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "pathing.add_all_filtered_paths_to_group");
            let ui_target = w.global::<PathingStore>().get_path_target_group().trim().to_string();
            let group = resolve_target_group(
                &ui_target,
                &st.selected_group_name,
                st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
            );
            let exists = st
                .last_snapshot
                .script_groups
                .iter()
                .any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建任务合集",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            let model = w.global::<PathingStore>().get_path_items();
            let mut batch_items = Vec::new();
            for i in 0..model.row_count() {
                if let Some(item) = model.row_data(i)
                    && !item.is_dir
                    && !item.in_target_group
                {
                    let file_path = item.file_path.to_string();
                    let (folder_name, name) = split_path_folder_and_name(&file_path);
                    batch_items.push(bgi_control::BatchScriptGroupProject {
                        project_type: ProjectKind::Pathing.as_str().to_string(),
                        folder_name,
                        name,
                        js_script_settings: None,
                    });
                }
            }
            let added = batch_items.len();
            if added == 0 {
                st.set_toast(format!("当前筛选的路线已全部在合集「{group}」中"), false);
            } else if let Some(msg) = format_batch_add_confirm_msg(added, &group) {
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::BatchAddPathsToGroup {
                        group,
                        items: batch_items,
                    },
                    "确认批量加入路线",
                    &msg,
                    "确认加入",
                    false,
                );
            } else {
                st.send_cmd_silent(
                    "批量加入采集路线",
                    CoreCommand::BatchAddScriptGroupProjects {
                        group: group.clone(),
                        items: batch_items,
                    },
                );
                st.set_toast(format!("已将 {added} 条路线批量加入合集「{group}」"), false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<PathingStore>().on_start_pathing(move || {
            let mut st = super::try_borrow_state!(st, "pathing.start_pathing");
            if st
                .last_snapshot
                .active_path_file
                .as_deref()
                .unwrap_or("")
                .trim()
                .is_empty()
            {
                if let Some(w) = w_weak.upgrade() {
                    w.set_active_tab(NavTab::Pathing.index());
                }
                st.set_toast("请先在「采集路线」选择或下载一条路线", true);
                return;
            }
            st.send_cmd("启动基础寻路", CoreCommand::StartBasicPathing);
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_stop_pathing(move || {
            let mut st = super::try_borrow_state!(st, "pathing.stop_pathing");
            st
                .send_cmd("停止寻路", CoreCommand::StopPathing);
        });
    }
    {
        let st = state.clone();
        window.global::<PathingStore>().on_start_single_path(move |file_path| {
            let mut st = super::try_borrow_state!(st, "pathing.start_single_path");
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
        window.global::<ScriptsStore>().on_js_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "pathing.js_filter_changed");
                let search_cleared = w.global::<ScriptsStore>().get_js_search_filter().is_empty();
                if search_cleared {
                    st.js_filter_due_at = None;
                    let snap = st.last_snapshot.clone();
                    sync_js_scripts_to_window(&w, &mut st, &snap, false);
                } else {
                    st.js_filter_due_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
                }
            }
        });
    }


}

const BATCH_ADD_CONFIRM_THRESHOLD: usize = 20;

fn split_path_folder_and_name(file_path: &str) -> (String, String) {
    file_path
        .rsplit_once('/')
        .or_else(|| file_path.rsplit_once('\\'))
        .map(|(d, f)| (d.to_string(), f.to_string()))
        .unwrap_or_else(|| (String::new(), file_path.to_string()))
}

fn format_batch_add_confirm_msg(added: usize, group: &str) -> Option<String> {
    (added > BATCH_ADD_CONFIRM_THRESHOLD)
        .then(|| format!("即将把当前筛选的 {added} 条路线批量加入合集「{group}」，确定继续吗？"))
}

#[cfg(test)]
mod tests {
    use super::{format_batch_add_confirm_msg, split_path_folder_and_name};

    #[test]
    fn split_path_folder_and_name_handles_unix_windows_and_bare_names() {
        assert_eq!(
            split_path_folder_and_name("蒙德/铁矿/route1.json"),
            ("蒙德/铁矿".to_string(), "route1.json".to_string())
        );
        assert_eq!(
            split_path_folder_and_name("璃月\\水晶\\route2.json"),
            ("璃月\\水晶".to_string(), "route2.json".to_string())
        );
        assert_eq!(
            split_path_folder_and_name("bare_route.json"),
            (String::new(), "bare_route.json".to_string())
        );
    }

    #[test]
    fn format_batch_add_confirm_msg_triggers_only_above_threshold() {
        assert_eq!(format_batch_add_confirm_msg(20, "日常"), None);
        let msg = format_batch_add_confirm_msg(21, "日常").expect("should confirm above 20");
        assert!(msg.contains("21"));
        assert!(msg.contains("日常"));
    }
}


