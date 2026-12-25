use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::CoreCommand;
use slint::{ComponentHandle, Model};

use crate::state_sync::ProjectKind;
use crate::{AppWindow, PathingStore, ScriptsStore, UiState};
use super::{open_standalone_js_modal, resolve_target_group};


pub(super) fn wire_scripts(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Scripts ---
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_refresh_js_scripts(move || {
            let mut st = super::try_borrow_state!(st, "scripts.refresh_js_scripts");
            st
                .send_cmd("刷新 JS 脚本", CoreCommand::RefreshJsScripts);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_open_js_dir(move || {
            let mut st = super::try_borrow_state!(st, "scripts.open_js_dir");
            st
                .send_cmd("打开 JS 目录", CoreCommand::OpenJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_browse_import_js(move || {
            let mut st = super::try_borrow_state!(st, "scripts.browse_import_js");
            st
                .send_cmd("导入 JS 目录", CoreCommand::BrowseImportJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_start_js_script(move |folder| {
            let mut st = super::try_borrow_state!(st, "scripts.start_js_script");
            st.send_cmd(
                "运行 JS 脚本",
                CoreCommand::StartJsScript {
                    folder_name: folder.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_stop_active_script(move || {
            let mut st = super::try_borrow_state!(st, "scripts.stop_active_script");
            st
                .send_cmd("停止脚本", CoreCommand::StopActiveScript);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_open_js_settings(move |folder| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "scripts.open_js_settings");
                open_standalone_js_modal(&w, &mut st, &folder);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_add_js_to_group(move |folder| {
            let mut st = super::try_borrow_state!(st, "scripts.add_js_to_group");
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
            let name = st
                .last_snapshot
                .js_scripts
                .iter()
                .find(|s| s.folder_name == folder.as_str())
                .map(|s| s.name.clone())
                .unwrap_or_else(|| folder.to_string());
            st.send_cmd(
                "加入任务合集",
                CoreCommand::AddScriptGroupProject {
                    group,
                    project_type: ProjectKind::Javascript.as_str().to_string(),
                    folder_name: folder.to_string(),
                    name,
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_add_all_filtered_js_to_group(move || {
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "scripts.add_all_filtered_js_to_group");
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
            let model = w.global::<ScriptsStore>().get_js_scripts();
            let mut batch_items = Vec::new();
            for i in 0..model.row_count() {
                if let Some(item) = model.row_data(i)
                    && !item.in_target_group
                {
                    let folder = item.folder_name.to_string();
                    let raw_name = st
                        .last_snapshot
                        .js_scripts
                        .iter()
                        .find(|s| s.folder_name == folder)
                        .map(|s| s.name.clone())
                        .unwrap_or_else(|| item.name.to_string());
                    batch_items.push(bgi_control::BatchScriptGroupProject {
                        project_type: ProjectKind::Javascript.as_str().to_string(),
                        folder_name: folder,
                        name: raw_name,
                        js_script_settings: None,
                    });
                }
            }
            let added = batch_items.len();
            if added > 0 {
                st.send_cmd_silent(
                    "批量加入任务合集",
                    CoreCommand::BatchAddScriptGroupProjects {
                        group: group.clone(),
                        items: batch_items,
                    },
                );
            }
            st.set_toast(format_batch_add_js_toast(added, &group), false);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_start_key_mouse_script(move |name| {
            let mut st = super::try_borrow_state!(st, "scripts.start_key_mouse_script");
            st.send_cmd(
                "运行键鼠脚本",
                CoreCommand::StartKeyMouseScript {
                    name: name.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_start_key_mouse_recording(move || {
            let mut st = super::try_borrow_state!(st, "scripts.start_key_mouse_recording");
            st
                .send_cmd("开始键鼠录制", CoreCommand::StartKeyMouseRecording);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_stop_key_mouse_recording(move |name| {
            let opt = normalize_recording_name(&name);
            let mut st = super::try_borrow_state!(st, "scripts.stop_key_mouse_recording");
            st.send_cmd(
                "停止键鼠录制",
                CoreCommand::StopKeyMouseRecording { name: opt },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_km_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "scripts.km_filter_changed");
                let snap = st.last_snapshot.clone();
                crate::state_sync::sync_key_mouse_scripts_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_add_km_to_group(move |name| {
            let mut st = super::try_borrow_state!(st, "scripts.add_km_to_group");
            let ui_target = w_weak
                .upgrade()
                .map(|w| w.global::<PathingStore>().get_path_target_group().trim().to_string())
                .unwrap_or_default();
            let group = resolve_target_group(
                &ui_target,
                &st.selected_group_name,
                st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
            );
            let exists = st.last_snapshot.script_groups.iter().any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建任务合集",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            st.send_cmd(
                "键鼠宏加入合集",
                CoreCommand::AddScriptGroupProject {
                    group,
                    project_type: ProjectKind::KeyMouse.as_str().to_string(),
                    folder_name: String::new(),
                    name: name.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_rename_km_script(move |old_name, new_name| {
            let mut st = super::try_borrow_state!(st, "scripts.rename_km_script");
            let trimmed = new_name.trim();
            if trimmed.is_empty() {
                st.set_toast("请输入新的键鼠宏名称", true);
                return;
            }
            st.send_cmd(
                "重命名键鼠宏",
                CoreCommand::RenameKeyMouseScript {
                    old_name: old_name.to_string(),
                    new_name: trimmed.to_string(),
                },
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ScriptsStore>().on_delete_km_script(move |name| {
            let km_name = name.to_string();
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "scripts.delete_km_script");
                super::open_confirm_dialog(
                    &w,
                    &mut st,
                    crate::PendingConfirmAction::DeleteKeyMouseScript {
                        name: km_name.clone(),
                    },
                    "确认删除键鼠宏",
                    &format!("即将删除键鼠录制文件「{km_name}」，此操作不可撤销。确定继续吗？"),
                    "确认删除",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<crate::ModalStore>().on_submit_km_rename_modal(move |old_name, new_name| {
            let trimmed = new_name.trim();
            let mut st = super::try_borrow_state!(st, "scripts.submit_km_rename_modal");
            if trimmed.is_empty() {
                st.set_toast("请输入新的键鼠宏名称", true);
                return;
            }
            st.send_cmd(
                "重命名键鼠宏",
                CoreCommand::RenameKeyMouseScript {
                    old_name: old_name.to_string(),
                    new_name: trimmed.to_string(),
                },
            );
            if let Some(w) = w_weak.upgrade() {
                w.global::<crate::ModalStore>().set_km_rename_modal_open(false);
            }
        });
    }


}

fn normalize_recording_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn format_batch_add_js_toast(added: usize, group: &str) -> String {
    if added > 0 {
        format!("已将 {added} 个脚本批量加入合集「{group}」")
    } else {
        format!("当前筛选的脚本已全部在合集「{group}」中")
    }
}

#[cfg(test)]
mod tests {
    use super::{format_batch_add_js_toast, normalize_recording_name};

    #[test]
    fn normalize_recording_name_trims_and_maps_blank_to_none() {
        assert_eq!(normalize_recording_name(""), None);
        assert_eq!(normalize_recording_name("   \t "), None);
        assert_eq!(
            normalize_recording_name("  macro_01  "),
            Some("macro_01".to_string())
        );
    }

    #[test]
    fn format_batch_add_js_toast_distinguishes_added_and_empty() {
        assert_eq!(
            format_batch_add_js_toast(3, "日常"),
            "已将 3 个脚本批量加入合集「日常」"
        );
        assert_eq!(
            format_batch_add_js_toast(0, "日常"),
            "当前筛选的脚本已全部在合集「日常」中"
        );
    }
}


