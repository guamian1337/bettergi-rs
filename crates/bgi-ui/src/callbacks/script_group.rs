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
                .send_cmd("刷新自由清单", CoreCommand::RefreshScriptGroups);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_select_group(move |name| {
            let mut st = super::try_borrow_state!(st, "script_group.select_group");
            st.selected_group_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                w.global::<crate::PathingStore>().set_path_target_group(name);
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
                st.set_toast("请先输入自由清单名称", true);
                return;
            };
            let mut st = super::try_borrow_state!(st, "script_group.create_group");
            st.send_cmd_select_group_on_ok(
                "新建自由清单",
                CoreCommand::CreateScriptGroup {
                    name: trimmed.clone(),
                },
                trimmed,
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
                st.set_toast("请先输入新的名称", true);
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "script_group.rename_group");
                st.send_cmd(
                    "重命名自由清单",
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
                st.set_toast("请先输入副本名称", true);
                return;
            };
            let mut st = super::try_borrow_state!(st, "script_group.duplicate_group");
            st.send_cmd(
                "复制自由清单",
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
                    "确认删除自由清单",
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
                "启动自由清单",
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
                .send_cmd("停止自由清单", CoreCommand::StopScriptGroup);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_set_group_notify(move |group, notify| {
            let mut st = super::try_borrow_state!(st, "script_group.set_group_notify");
            st.send_cmd_silent(
                "保存完成通知",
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
            st.send_cmd_silent(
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
            st.send_cmd_silent(
                "调整项目顺序",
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
            let changed = st
                .last_snapshot
                .script_groups
                .iter()
                .find(|g| g.name == group_name)
                .map(|g| g.projects.iter().filter(|p| p.enabled != enabled).count())
                .unwrap_or(0);
            if changed == 0 {
                st.set_toast(format_batch_toggle_toast(&group_name, enabled, 0), false);
                return;
            }
            st.send_cmd_with_ok_toast(
                "批量切换清单项目",
                CoreCommand::SetAllScriptGroupProjectsEnabled {
                    group: group_name.clone(),
                    enabled,
                },
                format_batch_toggle_toast(&group_name, enabled, changed),
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptGroupStore>().on_remove_project(move |group, index| {
            let mut st = super::try_borrow_state!(st, "script_group.remove_project");
            let group_name = group.to_string();
            let item_name = st
                .last_snapshot
                .script_groups
                .iter()
                .find(|g| g.name == group_name)
                .and_then(|g| g.projects.iter().find(|p| p.index == index))
                .map(|p| p.name.clone())
                .unwrap_or_else(|| format!("第 {index} 项"));
            st.send_cmd_with_ok_toast(
                "移除清单项目",
                CoreCommand::RemoveScriptGroupProject {
                    group: group_name.clone(),
                    index,
                },
                format!("已从「{group_name}」移除「{item_name}」（本地文件未删除）"),
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptGroupStore>().on_open_project_logs(move |task_id| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "script_group.open_project_logs");
                w.set_active_tab(crate::NavTab::Logs.index());
                let logs = w.global::<crate::LogsStore>();
                logs.set_log_min_level_idx(0);
                logs.set_log_filter_text(task_id);
                st.log_filter_due_at = None;
                crate::state_sync::sync_logs_to_window(&w, &mut st, true);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<crate::ModalStore>().on_submit_group_name_modal(move |mode, target, draft| {
            let Some(trimmed) = normalize_group_name(&draft) else {
                let mut st = super::try_borrow_state!(st, "script_group.submit_group_name_modal");
                st.set_toast("请输入自由清单名称", true);
                return;
            };
            let mut st = super::try_borrow_state!(st, "script_group.submit_group_name_modal");
            match mode.as_str() {
                "rename" => st.send_cmd(
                    "重命名自由清单",
                    CoreCommand::RenameScriptGroup {
                        old_name: target.to_string(),
                        new_name: trimmed,
                    },
                ),
                "duplicate" => st.send_cmd(
                    "复制自由清单",
                    CoreCommand::DuplicateScriptGroup {
                        source_name: target.to_string(),
                        new_name: trimmed,
                    },
                ),
                _ => st.send_cmd_select_group_on_ok(
                    "新建自由清单",
                    CoreCommand::CreateScriptGroup {
                        name: trimmed.clone(),
                    },
                    trimmed,
                ),
            }
            if let Some(w) = w_weak.upgrade() {
                w.global::<crate::ModalStore>().set_group_name_modal_open(false);
            }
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
    format!("即将删除自由清单「{group_name}」，此操作不可撤销。确定继续吗？")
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
        format_batch_toggle_toast, format_delete_group_confirm_msg, normalize_group_name,
        normalize_start_index,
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
    fn format_batch_toggle_toast_handles_changes_and_noop() {
        assert_eq!(
            format_batch_toggle_toast("日常", true, 2),
            "已全部启用「日常」的 2 个项目"
        );
        assert_eq!(
            format_batch_toggle_toast("日常", false, 0),
            "「日常」所有项目均已禁用"
        );
        assert!(format_delete_group_confirm_msg("周常").contains("周常"));
    }
}


