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
                .send_cmd("刷新脚本列表", CoreCommand::RefreshJsScripts);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_open_js_dir(move || {
            let mut st = super::try_borrow_state!(st, "scripts.open_js_dir");
            st
                .send_cmd("打开脚本目录", CoreCommand::OpenJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_browse_import_js(move || {
            let mut st = super::try_borrow_state!(st, "scripts.browse_import_js");
            st
                .send_cmd("导入脚本文件夹", CoreCommand::BrowseImportJsScriptDir);
        });
    }
    {
        let st = state.clone();
        window.global::<ScriptsStore>().on_start_js_script(move |folder| {
            let mut st = super::try_borrow_state!(st, "scripts.start_js_script");
            st.send_cmd(
                "运行脚本",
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
                    "新建自由清单",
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
                "加入自由清单",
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
                    "新建自由清单",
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
                st.send_cmd_with_ok_toast(
                    "批量加入自由清单",
                    CoreCommand::BatchAddScriptGroupProjects {
                        group: group.clone(),
                        items: batch_items,
                    },
                    format_batch_add_js_toast(added, &group),
                );
            } else {
                st.set_toast(format_batch_add_js_toast(0, &group), false);
            }
        });
    }
}

fn format_batch_add_js_toast(added: usize, group: &str) -> String {
    if added > 0 {
        format!("已将 {added} 个脚本加入自由清单「{group}」")
    } else {
        format!("当前筛选的脚本已全部在自由清单「{group}」中")
    }
}

#[cfg(test)]
mod tests {
    use super::format_batch_add_js_toast;

    #[test]
    fn format_batch_add_js_toast_distinguishes_added_and_empty() {
        assert_eq!(
            format_batch_add_js_toast(3, "日常"),
            "已将 3 个脚本加入自由清单「日常」"
        );
        assert_eq!(
            format_batch_add_js_toast(0, "日常"),
            "当前筛选的脚本已全部在自由清单「日常」中"
        );
    }
}


