use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::CoreCommand;
use slint::{ComponentHandle, SharedString};

use crate::state_sync::sync_script_groups_to_window;
use crate::{AppWindow, PendingConfirmAction, ScriptGroupStore, UiState};
use super::{open_confirm_dialog, open_group_project_modal};


pub(super) fn wire_script_group(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- ScriptGroup ---
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_refresh_groups(move || {
            let mut st = super::try_borrow_state!(st, "script_group.refresh_groups");
            st
                .send_cmd("刷新任务合集", CoreCommand::RefreshScriptGroups);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_select_group(move |name| {
            let mut st = super::try_borrow_state!(st, "script_group.select_group");
            st.selected_group_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_script_groups_to_window(&w, &mut st, &snap);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_create_group(move |name| {
            let Some(trimmed) = normalize_group_name(&name) else {
                let mut st = super::try_borrow_state!(st, "script_group.create_group");
                st.set_toast("请先输入新的任务合集名称", true);
                return;
            };
            let mut st = super::try_borrow_state!(st, "script_group.create_group");
            st.send_cmd(
                "新建任务合集",
                CoreCommand::CreateScriptGroup { name: trimmed },
            );
            if let Some(w) = w_weak.upgrade() {
                w.global::<ScriptGroupStore>().set_new_group_name(SharedString::new());
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_rename_group(move |old_name, new_name| {
            let Some(trimmed) = normalize_group_name(&new_name) else {
                let mut st = super::try_borrow_state!(st, "script_group.rename_group");
                st.set_toast("请先在输入框填写新的名称", true);
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "script_group.rename_group");
                st.send_cmd(
                    "重命名任务合集",
                    CoreCommand::RenameScriptGroup {
                        old_name: old_name.to_string(),
                        new_name: trimmed,
                    },
                );
            }
            if let Some(w) = w_weak.upgrade() {
                w.global::<ScriptGroupStore>().set_rename_group_draft(SharedString::new());
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_duplicate_group(move |src, new_name| {
            let Some(trimmed) = normalize_group_name(&new_name) else {
                let mut st = super::try_borrow_state!(st, "script_group.duplicate_group");
                st.set_toast("请先输入复制后的新名称", true);
                return;
            };
            let mut st = super::try_borrow_state!(st, "script_group.duplicate_group");
            st.send_cmd(
                "复制任务合集",
                CoreCommand::DuplicateScriptGroup {
                    source_name: src.to_string(),
                    new_name: trimmed,
                },
            );
            if let Some(w) = w_weak.upgrade() {
                w.global::<ScriptGroupStore>().set_rename_group_draft(SharedString::new());
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_delete_group(move |name| {
            let group_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "script_group.delete_group");
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::DeleteGroup {
                        name: group_name.clone(),
                    },
                    "确认删除任务合集",
                    &format_delete_group_confirm_msg(&group_name),
                    "确认删除",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_start_group(move |name, idx| {
            let from_index = normalize_start_index(idx);
            let mut st = super::try_borrow_state!(st, "script_group.start_group");
            st.send_cmd(
                "启动任务合集",
                CoreCommand::StartScriptGroup {
                    name: name.to_string(),
                    from_index,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_stop_group(move || {
            let mut st = super::try_borrow_state!(st, "script_group.stop_group");
            st
                .send_cmd("停止任务合集", CoreCommand::StopScriptGroup);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_set_group_notify(move |group, notify| {
            let mut st = super::try_borrow_state!(st, "script_group.set_group_notify");
            st.send_cmd(
                "更新任务合集通知",
                CoreCommand::UpdateScriptGroupOptions {
                    group: group.to_string(),
                    notify_on_complete: notify,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_toggle_project(move |group, index, enabled| {
            let mut st = super::try_borrow_state!(st, "script_group.toggle_project");
            st.send_cmd(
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
        window.global::<ScriptGroupStore>().on_move_project(move |group, index, target_index| {
            let mut st = super::try_borrow_state!(st, "script_group.move_project");
            st.send_cmd(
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
        window.global::<ScriptGroupStore>().on_edit_project(move |group, index| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "script_group.edit_project");
                open_group_project_modal(&w, &mut st, &group, index);
            }
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_set_all_projects_enabled(move |group, enabled| {
            let mut st = super::try_borrow_state!(st, "script_group.set_all_projects_enabled");
            let group_name = group.to_string();
            let indices: Vec<usize> = st
                .last_snapshot
                .script_groups
                .iter()
                .find(|g| g.name == group_name)
                .map(|g| collect_toggle_indices(g.projects.iter().map(|p| p.enabled), enabled))
                .unwrap_or_default();
            let changed = indices.len();
            for idx in indices {
                st.send_cmd_silent(
                    "批量切换合集项目",
                    CoreCommand::ToggleScriptGroupProject {
                        group: group_name.clone(),
                        index: idx as i32,
                        enabled,
                    },
                );
            }
            st.set_toast(format_batch_toggle_toast(&group_name, enabled, changed), false);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_remove_project(move |group, index| {
            let mut st = super::try_borrow_state!(st, "script_group.remove_project");
            let group_name = group.to_string();
            let idx = index.max(0) as usize;
            let item_name = st
                .last_snapshot
                .script_groups
                .iter()
                .find(|g| g.name == group_name)
                .and_then(|g| g.projects.get(idx))
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("第 {} 项", idx + 1));
            st.send_cmd_silent(
                "移除合集项目",
                CoreCommand::RemoveScriptGroupProject {
                    group: group_name.clone(),
                    index,
                },
            );
            st.set_toast(
                format!("已从「{group_name}」移除「{item_name}」（本地文件未删除）"),
                false,
            );
        });
    }


}

fn normalize_group_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn normalize_start_index(idx: i32) -> Option<i32> {
    if idx < 0 { None } else { Some(idx) }
}

fn format_delete_group_confirm_msg(group_name: &str) -> String {
    format!("即将删除任务合集「{group_name}」，此操作不可撤销。确定继续吗？")
}

fn collect_toggle_indices(
    enabled_states: impl IntoIterator<Item = bool>,
    target_enabled: bool,
) -> Vec<usize> {
    enabled_states
        .into_iter()
        .enumerate()
        .filter(|(_, current)| *current != target_enabled)
        .map(|(i, _)| i)
        .collect()
}

fn format_batch_toggle_toast(group_name: &str, enabled: bool, changed: usize) -> String {
    let verb = if enabled { "启用" } else { "禁用" };
    if changed > 0 {
        format!("已全部{verb}「{group_name}」的 {changed} 个项目")
    } else {
        format!("「{group_name}」所有项目均已{verb}")
    }
}

#[cfg(test)]
mod tests {
    use super::{
        collect_toggle_indices, format_batch_toggle_toast, format_delete_group_confirm_msg,
        normalize_group_name, normalize_start_index,
    };

    #[test]
    fn normalize_group_name_trims_and_rejects_blank() {
        assert_eq!(normalize_group_name(""), None);
        assert_eq!(normalize_group_name("   \t\n "), None);
        assert_eq!(
            normalize_group_name("  日常合集  "),
            Some("日常合集".to_string())
        );
    }

    #[test]
    fn normalize_start_index_maps_negative_to_none() {
        assert_eq!(normalize_start_index(-1), None);
        assert_eq!(normalize_start_index(-42), None);
        assert_eq!(normalize_start_index(0), Some(0));
        assert_eq!(normalize_start_index(5), Some(5));
    }

    #[test]
    fn collect_toggle_indices_and_toasts_handle_changes_and_noop() {
        let indices = collect_toggle_indices([true, false, true, false], true);
        assert_eq!(indices, vec![1, 3]);
        assert_eq!(
            format_batch_toggle_toast("日常", true, indices.len()),
            "已全部启用「日常」的 2 个项目"
        );
        assert!(collect_toggle_indices([false, false], false).is_empty());
        assert_eq!(
            format_batch_toggle_toast("日常", false, 0),
            "「日常」所有项目均已禁用"
        );
        assert!(format_delete_group_confirm_msg("周常").contains("周常"));
    }
}


