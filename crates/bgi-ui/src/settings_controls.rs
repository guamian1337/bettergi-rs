#[allow(unused_imports)]
use crate::*;

pub(crate) fn default_values_from_controls(controls: &[JsSettingControlSummary]) -> serde_json::Value {
    let mut map = serde_json::Map::new();
    for ctrl in controls {
        if ctrl.name.is_empty() {
            continue;
        }
        let val = match ctrl.control_type.as_str() {
            "input-text" => ctrl
                .default
                .clone()
                .unwrap_or_else(|| serde_json::Value::String(String::new())),
            "select" => {
                let fallback = ctrl.options.first().cloned().unwrap_or_default();
                match &ctrl.default {
                    Some(serde_json::Value::String(s))
                        if ctrl.options.is_empty() || ctrl.options.contains(s) =>
                    {
                        serde_json::Value::String(s.clone())
                    }
                    Some(other) if ctrl.options.is_empty() => other.clone(),
                    _ => serde_json::Value::String(fallback),
                }
            }
            "checkbox" => serde_json::Value::Bool(
                ctrl.default
                    .as_ref()
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false),
            ),
            "multi-checkbox" => ctrl
                .default
                .clone()
                .filter(|v| v.is_array())
                .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
            "separator" => continue,
            _ => ctrl
                .default
                .clone()
                .unwrap_or_else(|| serde_json::Value::String(String::new())),
        };
        map.insert(ctrl.name.clone(), val);
    }
    serde_json::Value::Object(map)
}

pub(crate) fn render_settings_ui_controls(
    ui: &mut egui::Ui,
    controls: &[JsSettingControlSummary],
    values: &mut serde_json::Value,
) {
    if !values.is_object() {
        *values = serde_json::Value::Object(serde_json::Map::new());
    }
    let Some(map) = values.as_object_mut() else {
        return;
    };

    for (idx, ctrl) in controls.iter().enumerate() {
        let label = if ctrl.label.is_empty() {
            ctrl.name.as_str()
        } else {
            ctrl.label.as_str()
        };
        match ctrl.control_type.as_str() {
            "separator" => {
                ui.add_space(4.0);
                ui.separator();
                if !label.is_empty() {
                    let p = theme::palette(ui.ctx());
                    ui.label(
                        RichText::new(label)
                            .strong()
                            .size(theme::text::UI)
                            .color(p.text_secondary),
                    );
                }
            }
            "checkbox" => {
                let mut checked = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_bool)
                    .or_else(|| ctrl.default.as_ref().and_then(serde_json::Value::as_bool))
                    .unwrap_or(false);
                if ui.checkbox(&mut checked, label).changed() {
                    map.insert(ctrl.name.clone(), serde_json::Value::Bool(checked));
                }
            }
            "select" => {
                let fallback = ctrl.options.first().cloned().unwrap_or_default();
                let mut current = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_str)
                    .map(ToOwned::to_owned)
                    .or_else(|| {
                        ctrl.default
                            .as_ref()
                            .and_then(serde_json::Value::as_str)
                            .map(ToOwned::to_owned)
                    })
                    .unwrap_or(fallback);
                ui.horizontal(|ui| {
                    ui.label(label);
                    egui::ComboBox::from_id_salt(("js_ctrl_select", idx, &ctrl.name))
                        .width(220.0)
                        .selected_text(&current)
                        .show_ui(ui, |ui| {
                            for opt in &ctrl.options {
                                ui.selectable_value(&mut current, opt.clone(), opt);
                            }
                        });
                });
                map.insert(ctrl.name.clone(), serde_json::Value::String(current));
            }
            "multi-checkbox" => {
                let mut selected: BTreeSet<String> = map
                    .get(&ctrl.name)
                    .and_then(serde_json::Value::as_array)
                    .or_else(|| ctrl.default.as_ref().and_then(serde_json::Value::as_array))
                    .map(|arr| {
                        arr.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(ToOwned::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                ui.label(RichText::new(label).strong());
                ui.horizontal_wrapped(|ui| {
                    let mut changed = false;
                    for opt in &ctrl.options {
                        let mut has = selected.contains(opt);
                        if ui.checkbox(&mut has, opt).changed() {
                            if has {
                                selected.insert(opt.clone());
                            } else {
                                selected.remove(opt);
                            }
                            changed = true;
                        }
                    }
                    if changed || !map.contains_key(&ctrl.name) {
                        let arr = selected
                            .into_iter()
                            .map(serde_json::Value::String)
                            .collect();
                        map.insert(ctrl.name.clone(), serde_json::Value::Array(arr));
                    }
                });
            }
            _ => {
                let mut text = map
                    .get(&ctrl.name)
                    .map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    })
                    .or_else(|| {
                        ctrl.default.as_ref().map(|v| match v {
                            serde_json::Value::String(s) => s.clone(),
                            other => other.to_string(),
                        })
                    })
                    .unwrap_or_default();
                ui.horizontal(|ui| {
                    ui.label(label);
                    if ui
                        .add(egui::TextEdit::singleline(&mut text).desired_width(240.0))
                        .changed()
                    {
                        map.insert(ctrl.name.clone(), serde_json::Value::String(text));
                    }
                });
            }
        }
        ui.add_space(4.0);
    }
}
