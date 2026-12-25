use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::CoreCommand;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::state_sync::{matches_all_tokens, ProjectKind};
use crate::{
    AddProjectCandidateItem, AppWindow, JsSettingField, ModalStore, SettingsEditModal,
    SettingsModalTarget, UiState,
};
use super::parse_i32;


pub(super) fn wire_modal(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Settings Modal ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_str(move |idx, val| {
            let Ok(idx) = usize::try_from(idx) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_str");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(ctrl) = modal.controls.get(idx)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::String(val.to_string()));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, idx) {
                    row.str_val = val;
                    slint::Model::set_row_data(&model, idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_bool(move |idx, val| {
            let Ok(idx) = usize::try_from(idx) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_bool");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(ctrl) = modal.controls.get(idx)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::Bool(val));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, idx) {
                    row.bool_val = val;
                    slint::Model::set_row_data(&model, idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_opt(move |idx, opt_idx| {
            let (Ok(idx), Ok(opt_idx_u)) = (usize::try_from(idx), usize::try_from(opt_idx)) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_opt");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(ctrl) = modal.controls.get(idx)
                    && let Some(opt) = ctrl.options.get(opt_idx_u)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::String(opt.clone()));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, idx) {
                    row.selected_option = opt_idx;
                    slint::Model::set_row_data(&model, idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        {
            let st_cancel = state.clone();
            window.global::<ModalStore>().on_cancel_settings_modal(move || {
                let mut st = super::try_borrow_state!(st_cancel, "modal.cancel_settings_modal");
                st.settings_modal = None;
            });
        }
        window.global::<ModalStore>().on_save_settings_modal(move || {
            let mut st = super::try_borrow_state!(st, "modal.save_settings_modal");
            let Some(modal) = st.settings_modal.take() else {
                return;
            };
            let run_num = w_weak
                .upgrade()
                .map(|w| parse_i32(&w.global::<ModalStore>().get_settings_modal_run_num(), modal.run_num).max(1))
                .unwrap_or(modal.run_num);
            match modal.target {
                SettingsModalTarget::StandaloneJs { folder_name } => {
                    st.send_cmd(
                        "保存 JS 参数",
                        CoreCommand::SaveJsStandaloneSettings {
                            folder_name,
                            settings: modal.values,
                        },
                    );
                }
                SettingsModalTarget::GroupProject {
                    group,
                    index,
                    has_params,
                    ..
                } => {
                    st.send_cmd(
                        "更新任务合集项目",
                        CoreCommand::UpdateScriptGroupProject {
                            group,
                            index,
                            run_num,
                            js_script_settings: has_params.then_some(modal.values),
                        },
                    );
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_repair_missing_script(move || {
            let mut st = super::try_borrow_state!(st, "modal.repair_missing_script");
            let folder = st.settings_modal.as_ref().and_then(|m| match &m.target {
                SettingsModalTarget::GroupProject {
                    missing_script_folder,
                    ..
                } => missing_script_folder.clone(),
                _ => None,
            });
            let Some(folder) = folder else {
                st.set_toast("当前项目没有可修复的脚本目录", true);
                return;
            };
            let matched_rel = st
                .last_snapshot
                .repo_catalog
                .entries
                .iter()
                .find(|e| {
                    ProjectKind::parse(&e.category) == ProjectKind::Javascript
                        && (e.name.eq_ignore_ascii_case(&folder)
                            || e.rel_path
                                .rsplit('/')
                                .next()
                                .is_some_and(|seg| seg.eq_ignore_ascii_case(&folder)))
                })
                .map(|e| e.rel_path.clone());
            let Some(rel_path) = matched_rel else {
                st.set_toast(
                    format!("在线仓库中未找到脚本「{folder}」，请先到资源中心检查更新"),
                    true,
                );
                return;
            };
            st.pending_repo_paths.insert(rel_path.clone());
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd(
                "从仓库修复脚本",
                CoreCommand::SubscribeRepoPaths {
                    paths: vec![rel_path],
                    add_to_group: None,
                },
            );
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>().set_settings_modal_open(false);
            }
            st.settings_modal = None;
        });
    }
    // --- Add Project Modal ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_open_add_project_modal(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.open_add_project_modal");
                st.add_project_selected.clear();
                st.add_project_modal_tab = 0;
                let modal = w.global::<ModalStore>();
                modal.set_add_project_modal_tab(0);
                modal.set_add_project_modal_search(SharedString::new());
                modal.set_add_project_modal_selected_count(0);
                sync_add_project_modal_items(&w, &st);
                modal.set_add_project_modal_open(true);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_add_project_modal_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.add_project_modal_filter_changed");
                let tab = w.global::<ModalStore>().get_add_project_modal_tab();
                if st.add_project_modal_tab != tab {
                    st.add_project_modal_tab = tab;
                    st.add_project_selected.clear();
                    w.global::<ModalStore>().set_add_project_modal_selected_count(0);
                }
                sync_add_project_modal_items(&w, &st);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_toggle_add_project_item(move |id, checked| {
            let key = id.to_string();
            let mut st = super::try_borrow_state!(st, "modal.toggle_add_project_item");
            if checked {
                st.add_project_selected.insert(key);
            } else {
                st.add_project_selected.remove(&key);
            }
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>()
                    .set_add_project_modal_selected_count(st.add_project_selected.len() as i32);
                sync_add_project_modal_items(&w, &st);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_submit_add_project_modal(move || {
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "modal.submit_add_project_modal");
            let selected: Vec<String> = st.add_project_selected.drain().collect();
            let tab = w.global::<ModalStore>().get_add_project_modal_tab();
            w.global::<ModalStore>().set_add_project_modal_selected_count(0);
            if selected.is_empty() {
                w.global::<ModalStore>().set_add_project_modal_open(false);
                return;
            }
            let group = super::resolve_target_group(
                &st.selected_group_name,
                w.global::<crate::PathingStore>().get_path_target_group().trim(),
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
            let mut items = Vec::with_capacity(selected.len());
            for id in selected {
                match tab {
                    1 => {
                        let raw_name = st
                            .last_snapshot
                            .js_scripts
                            .iter()
                            .find(|s| s.folder_name == id)
                            .map(|s| s.name.clone())
                            .unwrap_or_else(|| id.clone());
                        items.push(bgi_control::BatchScriptGroupProject {
                            project_type: ProjectKind::Javascript.as_str().to_string(),
                            folder_name: id,
                            name: raw_name,
                            js_script_settings: None,
                        });
                    }
                    2 => {
                        items.push(bgi_control::BatchScriptGroupProject {
                            project_type: ProjectKind::KeyMouse.as_str().to_string(),
                            folder_name: String::new(),
                            name: id,
                            js_script_settings: None,
                        });
                    }
                    _ => {
                        let (folder_name, name) = id
                            .rsplit_once('/')
                            .or_else(|| id.rsplit_once('\\'))
                            .map(|(d, f)| (d.to_string(), f.to_string()))
                            .unwrap_or_else(|| (String::new(), id));
                        items.push(bgi_control::BatchScriptGroupProject {
                            project_type: ProjectKind::Pathing.as_str().to_string(),
                            folder_name,
                            name,
                            js_script_settings: None,
                        });
                    }
                }
            }
            let count = items.len();
            st.send_cmd_silent(
                "批量加入合集项目",
                CoreCommand::BatchAddScriptGroupProjects {
                    group: group.clone(),
                    items,
                },
            );
            st.set_toast(format!("已将 {count} 项批量加入合集「{group}」"), false);
            w.global::<ModalStore>().set_add_project_modal_open(false);
        });
    }

}

fn sync_add_project_modal_items(w: &AppWindow, st: &UiState) {
    let modal = w.global::<ModalStore>();
    let tab = modal.get_add_project_modal_tab();
    let query = modal.get_add_project_modal_search().to_lowercase();
    let target_group = st
        .last_snapshot
        .script_groups
        .iter()
        .find(|g| g.name == st.selected_group_name);
    let mut items: Vec<AddProjectCandidateItem> = Vec::new();
    match tab {
        1 => {
            for s in &st.last_snapshot.js_scripts {
                if !query.is_empty()
                    && !matches_all_tokens(
                        &format!("{} {} {}", s.name, s.folder_name, s.description),
                        &query,
                    )
                {
                    continue;
                }
                let already = target_group.is_some_and(|g| {
                    g.projects.iter().any(|p| {
                        ProjectKind::parse(&p.project_type) == ProjectKind::Javascript
                            && (p.folder_name == s.folder_name || p.name == s.name)
                    })
                });
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(s.folder_name.as_str()),
                    name: SharedString::from(s.name.as_str()),
                    subtitle: SharedString::from(s.description.as_str()),
                    category: SharedString::from("自动化脚本"),
                    selected: st.add_project_selected.contains(&s.folder_name),
                    already_added: already,
                });
            }
        }
        2 => {
            for name in &st.last_snapshot.key_mouse_scripts {
                if !query.is_empty() && !matches_all_tokens(name, &query) {
                    continue;
                }
                let already = target_group.is_some_and(|g| {
                    g.projects.iter().any(|p| {
                        ProjectKind::parse(&p.project_type) == ProjectKind::KeyMouse
                            && (p.name == *name
                                || p.name.strip_suffix(".json") == name.strip_suffix(".json"))
                    })
                });
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(name.as_str()),
                    name: SharedString::from(name.as_str()),
                    subtitle: SharedString::from("键鼠录制宏"),
                    category: SharedString::from("键鼠宏"),
                    selected: st.add_project_selected.contains(name),
                    already_added: already,
                });
            }
        }
        _ => {
            for p in &st.last_snapshot.paths {
                if !query.is_empty()
                    && !matches_all_tokens(&format!("{} {}", p.name, p.file_path), &query)
                {
                    continue;
                }
                let (folder, fname) = p
                    .file_path
                    .rsplit_once('/')
                    .or_else(|| p.file_path.rsplit_once('\\'))
                    .unwrap_or(("", p.file_path.as_str()));
                let already = target_group.is_some_and(|g| {
                    g.projects.iter().any(|gp| {
                        ProjectKind::parse(&gp.project_type) == ProjectKind::Pathing
                            && (gp.name == fname || gp.name == p.name)
                            && (gp.folder_name.is_empty() || gp.folder_name == folder)
                    })
                });
                items.push(AddProjectCandidateItem {
                    id: SharedString::from(p.file_path.as_str()),
                    name: SharedString::from(p.name.as_str()),
                    subtitle: SharedString::from(folder),
                    category: SharedString::from("采集路线"),
                    selected: st.add_project_selected.contains(&p.file_path),
                    already_added: already,
                });
            }
        }
    }
    modal.set_add_project_modal_items(ModelRc::from(Rc::new(VecModel::from(items))));
}

pub(super) fn open_standalone_js_modal(w: &AppWindow, st: &mut UiState, folder: &str) {
    let Some(js) = st
        .last_snapshot
        .js_scripts
        .iter()
        .find(|s| s.folder_name == folder)
        .cloned()
    else {
        return;
    };
    let mut values = if js.user_settings.is_object() {
        js.user_settings.clone()
    } else {
        serde_json::json!({})
    };
    let fields = build_modal_fields(&js.controls, &mut values);
    st.settings_modal = Some(SettingsEditModal {
        target: SettingsModalTarget::StandaloneJs {
            folder_name: js.folder_name.clone(),
        },
        controls: js.controls,
        values,
        run_num: 1,
    });
    w.global::<ModalStore>().set_settings_modal_title(SharedString::from(format!("JS 脚本参数 · {}", js.name)));
    w.global::<ModalStore>().set_settings_modal_show_run_num(false);
    w.global::<ModalStore>().set_settings_modal_missing_script(false);
    w.global::<ModalStore>().set_settings_modal_missing_hint(SharedString::new());
    w.global::<ModalStore>().set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    w.global::<ModalStore>().set_settings_modal_open(true);
}

pub(super) fn open_group_project_modal(w: &AppWindow, st: &mut UiState, group: &str, index: i32) {
    let Some(proj) = st
        .last_snapshot
        .script_groups
        .iter()
        .find(|g| g.name == group)
        .and_then(|g| g.projects.iter().find(|p| p.index == index))
        .cloned()
    else {
        return;
    };
    let js_opt = if ProjectKind::parse(&proj.project_type) == ProjectKind::Javascript {
        st.last_snapshot
            .js_scripts
            .iter()
            .find(|s| s.folder_name == proj.folder_name)
            .cloned()
    } else {
        None
    };
    let (controls, mut values, has_params) = if let Some(js) = js_opt {
        let v = proj
            .js_script_settings
            .filter(|v| v.is_object())
            .unwrap_or_else(|| {
                if js.user_settings.is_object() {
                    js.user_settings.clone()
                } else {
                    serde_json::json!({})
                }
            });
        (js.controls, v, true)
    } else {
        (Vec::new(), serde_json::json!({}), false)
    };
    let fields = build_modal_fields(&controls, &mut values);
    let is_missing_js =
        ProjectKind::parse(&proj.project_type) == ProjectKind::Javascript && !has_params;
    let title = format!("编辑任务合集项目 · {}", proj.name);
    let missing_hint = if is_missing_js {
        format!("未找到本地脚本「{}」，可尝试从在线仓库修复或仅修改循环次数。", proj.folder_name)
    } else {
        String::new()
    };
    st.settings_modal = Some(SettingsEditModal {
        target: SettingsModalTarget::GroupProject {
            group: group.to_string(),
            index,
            has_params,
            missing_script_folder: is_missing_js.then(|| proj.folder_name.clone()),
        },
        controls,
        values,
        run_num: proj.run_num,
    });
    w.global::<ModalStore>().set_settings_modal_title(SharedString::from(title));
    w.global::<ModalStore>().set_settings_modal_show_run_num(true);
    w.global::<ModalStore>().set_settings_modal_run_num(SharedString::from(proj.run_num.to_string()));
    w.global::<ModalStore>().set_settings_modal_missing_script(is_missing_js);
    w.global::<ModalStore>().set_settings_modal_missing_hint(SharedString::from(missing_hint));
    w.global::<ModalStore>().set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    w.global::<ModalStore>().set_settings_modal_open(true);
}

pub(super) fn build_modal_fields(
    controls: &[bgi_control::JsSettingControlSummary],
    values: &mut serde_json::Value,
) -> Vec<JsSettingField> {
    let obj = values.as_object_mut();
    controls
        .iter()
        .map(|c| {
            let cur = obj
                .as_ref()
                .and_then(|m| m.get(&c.name))
                .or(c.default.as_ref());
            let str_val = cur
                .map(|v| match v {
                    serde_json::Value::String(s) => s.clone(),
                    other => other.to_string(),
                })
                .unwrap_or_default();
            let bool_val = cur.and_then(|v| v.as_bool()).unwrap_or(false);
            let sel_opt = c
                .options
                .iter()
                .position(|o| *o == str_val)
                .and_then(|pos| i32::try_from(pos).ok())
                .unwrap_or(0);
            let opts: Vec<SharedString> = c
                .options
                .iter()
                .map(|s| SharedString::from(s.as_str()))
                .collect();
            JsSettingField {
                control_type: SharedString::from(c.control_type.as_str()),
                label: SharedString::from(if c.label.is_empty() {
                    c.name.as_str()
                } else {
                    c.label.as_str()
                }),
                str_val: SharedString::from(str_val),
                bool_val,
                options: ModelRc::from(Rc::new(VecModel::from(opts))),
                selected_option: sel_opt,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::build_modal_fields;
    use bgi_control::JsSettingControlSummary;
    use serde_json::json;

    fn sample_control(
        name: &str,
        label: &str,
        control_type: &str,
        default: Option<serde_json::Value>,
        options: Vec<&str>,
    ) -> JsSettingControlSummary {
        JsSettingControlSummary {
            name: name.to_string(),
            control_type: control_type.to_string(),
            label: label.to_string(),
            default,
            options: options.into_iter().map(str::to_string).collect(),
        }
    }

    #[test]
    fn build_modal_fields_uses_defaults_and_falls_back_label_to_name() {
        let controls = vec![
            sample_control("delay_ms", "", "input-text", Some(json!("250")), vec![]),
            sample_control("enabled", "启用", "checkbox", Some(json!(true)), vec![]),
        ];
        let mut values = json!({});
        let fields = build_modal_fields(&controls, &mut values);
        assert_eq!(fields.len(), 2);
        assert_eq!(fields[0].label.as_str(), "delay_ms");
        assert_eq!(fields[0].str_val.as_str(), "250");
        assert!(!fields[0].bool_val);
        assert_eq!(fields[1].label.as_str(), "启用");
        assert!(fields[1].bool_val);
    }

    #[test]
    fn build_modal_fields_prefers_user_values_over_defaults() {
        let controls = vec![
            sample_control("mode", "模式", "select", Some(json!("A")), vec!["A", "B", "C"]),
            sample_control("retry", "重试", "input-text", Some(json!(1)), vec![]),
        ];
        let mut values = json!({
            "mode": "C",
            "retry": 5
        });
        let fields = build_modal_fields(&controls, &mut values);
        assert_eq!(fields[0].str_val.as_str(), "C");
        assert_eq!(fields[0].selected_option, 2);
        assert_eq!(fields[1].str_val.as_str(), "5");
    }

    #[test]
    fn build_modal_fields_defaults_unknown_select_option_to_zero() {
        let controls = vec![sample_control(
            "mode",
            "模式",
            "select",
            Some(json!("Z")),
            vec!["A", "B"],
        )];
        let mut values = json!({});
        let fields = build_modal_fields(&controls, &mut values);
        assert_eq!(fields[0].str_val.as_str(), "Z");
        assert_eq!(fields[0].selected_option, 0);
    }
}
