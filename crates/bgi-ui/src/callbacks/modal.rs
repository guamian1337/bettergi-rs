use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::CoreCommand;
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::state_sync::ProjectKind;
use crate::{AppWindow, JsSettingField, ModalStore, SettingsEditModal, SettingsModalTarget, UiState};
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
        title: format!("JS 脚本参数 · {}", js.name),
        target: SettingsModalTarget::StandaloneJs {
            folder_name: js.folder_name.clone(),
        },
        controls: js.controls,
        values,
        run_num: 1,
    });
    w.global::<ModalStore>().set_settings_modal_title(SharedString::from(format!("JS 脚本参数 · {}", js.name)));
    w.global::<ModalStore>().set_settings_modal_show_run_num(false);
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
    let title = if ProjectKind::parse(&proj.project_type) == ProjectKind::Javascript && !has_params {
        format!("编辑任务合集项目 · {}（未找到本地脚本定义，仅可改循环次数）", proj.name)
    } else {
        format!("编辑任务合集项目 · {}", proj.name)
    };
    st.settings_modal = Some(SettingsEditModal {
        title: title.clone(),
        target: SettingsModalTarget::GroupProject {
            group: group.to_string(),
            index,
            has_params,
        },
        controls,
        values,
        run_num: proj.run_num,
    });
    w.global::<ModalStore>().set_settings_modal_title(SharedString::from(title));
    w.global::<ModalStore>().set_settings_modal_show_run_num(true);
    w.global::<ModalStore>().set_settings_modal_run_num(SharedString::from(proj.run_num.to_string()));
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
                name: SharedString::from(c.name.as_str()),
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
