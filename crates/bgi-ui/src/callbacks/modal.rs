use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use bgi_control::{BatchScriptGroupProject, CoreCommand, UiSnapshot};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::state_sync::{
    matches_all_tokens, path_parent_dir, select_all_visible_add_projects_in_selection,
    split_relative_pathing_folder_and_name, strip_pathing_root, sync_add_project_modal_items,
    toggle_add_project_dir_selection, ProjectKind, TargetGroupIndex, BUILTIN_DAILY_ITEMS,
};
use crate::{
    AddProjectCandidateItem, AddProjectKey, AddProjectSelection, AppWindow, JsSettingField,
    ModalStore, NavTab, SettingsEditModal, SettingsModalTarget, UiState,
};
use super::parse_i32;

const ADD_PROJECT_SEARCH_DEBOUNCE: Duration = Duration::from_millis(120);

pub(super) fn wire_modal(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Settings Modal ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_str(move |idx, val| {
            let Ok(vis_idx) = usize::try_from(idx) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_str");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(&orig_idx) = modal.visible_indices.get(vis_idx)
                    && let Some(ctrl) = modal.controls.get(orig_idx)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::String(val.to_string()));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, vis_idx) {
                    row.str_val = val;
                    slint::Model::set_row_data(&model, vis_idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_bool(move |idx, val| {
            let Ok(vis_idx) = usize::try_from(idx) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_bool");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(&orig_idx) = modal.visible_indices.get(vis_idx)
                    && let Some(ctrl) = modal.controls.get(orig_idx)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::Bool(val));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, vis_idx) {
                    row.bool_val = val;
                    slint::Model::set_row_data(&model, vis_idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_opt(move |idx, opt_idx| {
            let (Ok(vis_idx), Ok(opt_idx_u)) = (usize::try_from(idx), usize::try_from(opt_idx)) else {
                return;
            };
            {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_opt");
                if let Some(modal) = &mut st.settings_modal
                    && let Some(&orig_idx) = modal.visible_indices.get(vis_idx)
                    && let Some(ctrl) = modal.controls.get(orig_idx)
                    && let Some(opt) = ctrl.options.get(opt_idx_u)
                    && let Some(obj) = modal.values.as_object_mut()
                {
                    obj.insert(ctrl.name.clone(), serde_json::Value::String(opt.clone()));
                }
            }
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, vis_idx) {
                    row.selected_option = opt_idx;
                    slint::Model::set_row_data(&model, vis_idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_update_modal_field_multi(move |idx, opt_idx, checked| {
            let (Ok(vis_idx), Ok(opt_idx_u)) = (usize::try_from(idx), usize::try_from(opt_idx)) else {
                return;
            };
            let new_flags = {
                let mut st = super::try_borrow_state!(st, "modal.update_modal_field_multi");
                let Some(modal) = &mut st.settings_modal else { return };
                let Some(&orig_idx) = modal.visible_indices.get(vis_idx) else { return };
                let Some(ctrl) = modal.controls.get(orig_idx) else { return };
                let Some(target_opt) = ctrl.options.get(opt_idx_u) else { return };
                let cur_val = modal.values.as_object().and_then(|m| m.get(&ctrl.name));
                let mut selected = parse_multi_selected(cur_val.or(ctrl.default.as_ref()), &ctrl.options);
                if checked {
                    if !selected.iter().any(|s| s == target_opt) {
                        selected.push(target_opt.clone());
                    }
                } else {
                    selected.retain(|s| s != target_opt);
                }
                // Preserve canonical option order
                let ordered: Vec<String> = ctrl
                    .options
                    .iter()
                    .filter(|opt| selected.iter().any(|s| s == *opt))
                    .cloned()
                    .collect();
                let flags: Vec<bool> = ctrl
                    .options
                    .iter()
                    .map(|opt| ordered.iter().any(|s| s == opt))
                    .collect();
                if let Some(obj) = modal.values.as_object_mut() {
                    obj.insert(
                        ctrl.name.clone(),
                        serde_json::Value::Array(
                            ordered.into_iter().map(serde_json::Value::String).collect(),
                        ),
                    );
                }
                flags
            };
            if let Some(w) = w_weak.upgrade() {
                let model = w.global::<ModalStore>().get_settings_modal_fields();
                if let Some(mut row) = slint::Model::row_data(&model, vis_idx) {
                    row.multi_selected = ModelRc::from(Rc::new(VecModel::from(new_flags)));
                    slint::Model::set_row_data(&model, vis_idx, row);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_settings_modal_search_changed(move |query| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.settings_modal_search_changed");
                let Some(modal) = &mut st.settings_modal else { return };
                let (fields, vis) = build_modal_fields_filtered(&modal.controls, &mut modal.values, &query);
                modal.visible_indices = vis;
                w.global::<ModalStore>()
                    .set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_reset_settings_modal_defaults(move || {
            let mut st = super::try_borrow_state!(st, "modal.reset_settings_modal_defaults");
            let Some(modal) = &mut st.settings_modal else { return };
            let mut reset_map = serde_json::Map::new();
            for c in &modal.controls {
                if c.control_type.eq_ignore_ascii_case("separator") {
                    continue;
                }
                if let Some(def) = &c.default {
                    reset_map.insert(c.name.clone(), def.clone());
                }
            }
            modal.values = serde_json::Value::Object(reset_map);
            let query = w_weak
                .upgrade()
                .map(|w| w.global::<ModalStore>().get_settings_modal_search().to_string())
                .unwrap_or_default();
            let (fields, vis) = build_modal_fields_filtered(&modal.controls, &mut modal.values, &query);
            modal.visible_indices = vis;
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>()
                    .set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
            }
            st.set_toast("已恢复默认参数，点击「保存」后生效", false);
        });
    }
    {
        let st_cancel = state.clone();
        window.global::<ModalStore>().on_cancel_settings_modal(move || {
            let mut st = super::try_borrow_state!(st_cancel, "modal.cancel_settings_modal");
            st.settings_modal = None;
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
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
                        "保存脚本参数",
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
                        "更新清单项目",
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
                st.set_toast("当前项目未记录脚本目录，无法自动修复", true);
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
                    format!("在线仓库中未找到脚本「{folder}」，请先前往「下载资源 → 在线仓库」检查更新"),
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
    // --- Add Project Modal (0=采集路线, 1=自动化脚本, 2=内置日常, 3=子合集) ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_open_add_project_modal(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.open_add_project_modal");
                let ui_target = w
                    .global::<crate::PathingStore>()
                    .get_path_target_group()
                    .trim()
                    .to_string();
                let target_group = super::resolve_target_group(
                    &st.selected_group_name,
                    &ui_target,
                    st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
                );
                st.add_project_selected.clear();
                st.add_project_modal_tab = 0;
                st.add_project_target_group = target_group.clone();
                st.add_project_only_unadded = false;
                st.add_project_expanded_dirs.clear();
                st.add_project_filter_due_at = None;
                let modal = w.global::<ModalStore>();
                modal.set_add_project_modal_tab(0);
                modal.set_add_project_modal_search(SharedString::new());
                modal.set_add_project_target_group(SharedString::from(target_group.as_str()));
                modal.set_add_project_only_unadded(false);
                sync_add_project_counts(&modal, &st.add_project_selected);
                let snap = st.last_snapshot.clone();
                sync_add_project_modal_items(&w, &st, &snap);
                modal.set_add_project_modal_open(true);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_close_add_project_modal(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.close_add_project_modal");
                reset_and_close_add_project_modal(&w, &mut st);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ModalStore>()
            .on_open_resources_from_add_project_modal(move || {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "modal.open_resources_from_add_project_modal");
                    reset_and_close_add_project_modal(&w, &mut st);
                    w.set_active_tab(NavTab::Repo.index());
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_add_project_modal_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.add_project_modal_filter_changed");
                let modal = w.global::<ModalStore>();
                let tab = modal.get_add_project_modal_tab();
                let tab_changed = st.add_project_modal_tab != tab;
                if tab_changed {
                    st.add_project_modal_tab = tab;
                    st.add_project_filter_due_at = None;
                    let snap = st.last_snapshot.clone();
                    sync_add_project_modal_items(&w, &st, &snap);
                    return;
                }
                if modal.get_add_project_modal_search().is_empty() {
                    st.add_project_filter_due_at = None;
                    let snap = st.last_snapshot.clone();
                    sync_add_project_modal_items(&w, &st, &snap);
                } else {
                    st.add_project_filter_due_at =
                        Some(Instant::now() + ADD_PROJECT_SEARCH_DEBOUNCE);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ModalStore>()
            .on_toggle_add_project_only_unadded(move || {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "modal.toggle_add_project_only_unadded");
                    st.add_project_only_unadded = !st.add_project_only_unadded;
                    st.add_project_filter_due_at = None;
                    w.global::<ModalStore>()
                        .set_add_project_only_unadded(st.add_project_only_unadded);
                    let snap = st.last_snapshot.clone();
                    sync_add_project_modal_items(&w, &st, &snap);
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_toggle_add_project_dir(move |id| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "modal.toggle_add_project_dir");
                let key = id.to_string();
                if !st.add_project_expanded_dirs.remove(&key) {
                    st.add_project_expanded_dirs.insert(key);
                }
                st.add_project_filter_due_at = None;
                let snap = st.last_snapshot.clone();
                sync_add_project_modal_items(&w, &st, &snap);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ModalStore>()
            .on_toggle_add_project_dir_select(move |id| {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "modal.toggle_add_project_dir_select");
                    let modal = w.global::<ModalStore>();
                    let query_lower = modal.get_add_project_modal_search().to_lowercase();
                    let target_group = active_add_project_target_group(&w, &st);
                    let snap = st.last_snapshot.clone();
                    let only_unadded = st.add_project_only_unadded;
                    match toggle_add_project_dir_selection(
                        &snap,
                        id.as_str(),
                        &query_lower,
                        &target_group,
                        only_unadded,
                        &mut st.add_project_selected,
                    ) {
                        Some(_) => {
                            sync_add_project_counts(&modal, &st.add_project_selected);
                            sync_add_project_modal_items(&w, &st, &snap);
                        }
                        None => {
                            st.set_toast(format!("目录「{id}」下没有可勾选的未添加路线"), false);
                        }
                    }
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ModalStore>()
            .on_select_all_visible_add_projects(move || {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "modal.select_all_visible_add_projects");
                    let modal = w.global::<ModalStore>();
                    let tab = modal.get_add_project_modal_tab();
                    let model = modal.get_add_project_modal_items();
                    let mut visible = Vec::with_capacity(model.row_count());
                    for i in 0..model.row_count() {
                        if let Some(row) = model.row_data(i) {
                            visible.push(row);
                        }
                    }
                    let has_visible_leaf = visible.iter().any(|r| !r.is_dir);
                    let has_unadded_leaf = visible.iter().any(|r| !r.is_dir && !r.already_added);
                    let added = select_all_visible_add_projects_in_selection(
                        tab,
                        &visible,
                        &mut st.add_project_selected,
                    );
                    if !has_visible_leaf {
                        st.set_toast("当前列表没有可勾选的项目，请先展开目录或直接勾选文件夹", false);
                        return;
                    }
                    if !has_unadded_leaf {
                        st.set_toast("当前可见项均已在目标自由清单中", false);
                        return;
                    }
                    if added > 0 {
                        sync_add_project_counts(&modal, &st.add_project_selected);
                        let snap = st.last_snapshot.clone();
                        sync_add_project_modal_items(&w, &st, &snap);
                    }
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ModalStore>()
            .on_clear_add_project_selection(move || {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "modal.clear_add_project_selection");
                    if st.add_project_selected.is_empty() {
                        return;
                    }
                    st.add_project_selected.clear();
                    let modal = w.global::<ModalStore>();
                    sync_add_project_counts(&modal, &st.add_project_selected);
                    let snap = st.last_snapshot.clone();
                    sync_add_project_modal_items(&w, &st, &snap);
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_toggle_add_project_item(move |id, checked| {
            let key = id.to_string();
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "modal.toggle_add_project_item");
            let modal = w.global::<ModalStore>();
            let tab = modal.get_add_project_modal_tab();
            let target_group = active_add_project_target_group(&w, &st);
            let already_added = {
                let g = st
                    .last_snapshot
                    .script_groups
                    .iter()
                    .find(|g| g.name == target_group);
                let index = TargetGroupIndex::from_group(g, &st.last_snapshot.config.pathing_dir);
                index.is_item_added(tab, &key, &st.last_snapshot)
            };
            if checked && already_added {
                st.set_toast("该项目已在目标自由清单中，无需重复勾选", false);
                let model = modal.get_add_project_modal_items();
                if let Some(row_idx) = (0..model.row_count()).find(|&i| {
                    model
                        .row_data(i)
                        .is_some_and(|r| !r.is_dir && r.id.as_str() == key)
                }) && let Some(mut row) = model.row_data(row_idx)
                    && row.selected
                {
                    row.selected = false;
                    model.set_row_data(row_idx, row);
                }
                return;
            }
            let changed = if checked {
                st.add_project_selected.insert(tab, key.clone())
            } else {
                st.add_project_selected.remove(tab, &key)
            };
            if !changed {
                return;
            }
            sync_add_project_counts(&modal, &st.add_project_selected);
            let model = modal.get_add_project_modal_items();
            if let Some(row_idx) = (0..model.row_count()).find(|&i| {
                model
                    .row_data(i)
                    .is_some_and(|r| !r.is_dir && r.id.as_str() == key)
            }) && let Some(mut row) = model.row_data(row_idx)
            {
                row.selected = checked;
                model.set_row_data(row_idx, row);
                if tab == 0 {
                    let rel_dir = strip_pathing_root(
                        path_parent_dir(&key),
                        &st.last_snapshot.config.pathing_dir,
                    );
                    let delta = if checked { 1 } else { -1 };
                    for i in 0..model.row_count() {
                        if let Some(mut dir_row) = model.row_data(i)
                            && dir_row.is_dir
                            && is_ancestor_dir(dir_row.id.as_str(), &rel_dir)
                        {
                            dir_row.selected_count =
                                (dir_row.selected_count + delta).clamp(0, dir_row.child_count);
                            let selectable = (dir_row.child_count - dir_row.added_count).max(0);
                            dir_row.selected =
                                selectable > 0 && dir_row.selected_count >= selectable;
                            model.set_row_data(i, dir_row);
                        }
                    }
                }
            } else {
                let snap = st.last_snapshot.clone();
                sync_add_project_modal_items(&w, &st, &snap);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_submit_add_project_modal(move || {
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "modal.submit_add_project_modal");
            if st.add_project_selected.is_empty() {
                st.set_toast("请先勾选至少一项任务", false);
                return;
            }
            let group = active_add_project_target_group(&w, &st);
            let (items, skipped_existing) = build_batch_items_from_selection(
                st.add_project_selected.ordered(),
                &st.last_snapshot,
                &group,
            );
            if items.is_empty() {
                if skipped_existing > 0 {
                    st.set_toast(
                        format!("所选 {skipped_existing} 项均已在自由清单「{group}」中，无需重复添加"),
                        false,
                    );
                } else {
                    st.set_toast("没有可添加的有效任务项", false);
                }
                return;
            }
            let _ = st.add_project_selected.drain_ordered();
            let exists = st.last_snapshot.script_groups.iter().any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建自由清单",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            let added_count = items.len();
            let ok_toast = if skipped_existing > 0 {
                format!(
                    "已加入 {added_count} 项到自由清单「{group}」（跳过 {skipped_existing} 项已存在）"
                )
            } else {
                format!("已加入 {added_count} 项到自由清单「{group}」")
            };
            st.send_cmd_with_ok_toast(
                "批量添加项目到自由清单",
                CoreCommand::BatchAddScriptGroupProjects { group, items },
                ok_toast,
            );
            reset_and_close_add_project_modal(&w, &mut st);
        });
    }
}

fn is_ancestor_dir(dir_key: &str, leaf_rel_dir: &str) -> bool {
    if dir_key.is_empty() || leaf_rel_dir.is_empty() {
        return false;
    }
    leaf_rel_dir == dir_key
        || leaf_rel_dir
            .strip_prefix(dir_key)
            .is_some_and(|rest| rest.starts_with('/'))
}

fn active_add_project_target_group(w: &AppWindow, st: &UiState) -> String {
    if !st.add_project_target_group.is_empty() {
        return st.add_project_target_group.clone();
    }
    super::resolve_target_group(
        &st.selected_group_name,
        w.global::<crate::PathingStore>().get_path_target_group().trim(),
        st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
    )
}

fn sync_add_project_counts(modal: &ModalStore, selection: &AddProjectSelection) {
    let counts = selection.tab_counts();
    modal.set_add_project_modal_selected_count(selection.len() as i32);
    modal.set_add_project_tab0_selected_count(counts[0]);
    modal.set_add_project_tab1_selected_count(counts[1]);
    modal.set_add_project_tab2_selected_count(counts[2]);
    modal.set_add_project_tab3_selected_count(counts[3]);
}

fn reset_and_close_add_project_modal(w: &AppWindow, st: &mut UiState) {
    st.add_project_selected.clear();
    st.add_project_modal_tab = 0;
    st.add_project_target_group.clear();
    st.add_project_only_unadded = false;
    st.add_project_expanded_dirs.clear();
    st.add_project_filter_due_at = None;
    let modal = w.global::<ModalStore>();
    modal.set_add_project_modal_open(false);
    modal.set_add_project_modal_tab(0);
    modal.set_add_project_modal_search(SharedString::new());
    modal.set_add_project_target_group(SharedString::new());
    modal.set_add_project_only_unadded(false);
    modal.set_add_project_result_text(SharedString::new());
    modal.set_add_project_modal_selected_count(0);
    modal.set_add_project_tab0_selected_count(0);
    modal.set_add_project_tab1_selected_count(0);
    modal.set_add_project_tab2_selected_count(0);
    modal.set_add_project_tab3_selected_count(0);
    modal.set_add_project_modal_items(ModelRc::from(Rc::new(VecModel::<AddProjectCandidateItem>::default())));
}

fn build_batch_items_from_selection(
    selection: &[AddProjectKey],
    snap: &UiSnapshot,
    target_group_name: &str,
) -> (Vec<BatchScriptGroupProject>, usize) {
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let index = TargetGroupIndex::from_group(target_group, &snap.config.pathing_dir);
    let mut items = Vec::with_capacity(selection.len());
    let mut skipped_existing = 0usize;
    for entry in selection {
        if entry.tab == 3 && entry.id == target_group_name {
            continue;
        }
        if index.is_item_added(entry.tab, &entry.id, snap) {
            skipped_existing += 1;
            continue;
        }
        match entry.tab {
            1 => {
                let raw_name = snap
                    .js_scripts
                    .iter()
                    .find(|s| s.folder_name == entry.id)
                    .map(|s| s.name.clone())
                    .unwrap_or_else(|| entry.id.clone());
                items.push(BatchScriptGroupProject {
                    project_type: ProjectKind::Javascript.as_str().to_string(),
                    folder_name: entry.id.clone(),
                    name: raw_name,
                    js_script_settings: None,
                });
            }
            2 => {
                let label = BUILTIN_DAILY_ITEMS
                    .iter()
                    .find(|(k, _)| *k == entry.id)
                    .map(|(_, v)| (*v).to_string())
                    .unwrap_or_else(|| entry.id.clone());
                items.push(BatchScriptGroupProject {
                    project_type: ProjectKind::Builtin.as_str().to_string(),
                    folder_name: entry.id.clone(),
                    name: label,
                    js_script_settings: None,
                });
            }
            3 => {
                items.push(BatchScriptGroupProject {
                    project_type: "ScriptGroup".to_string(),
                    folder_name: String::new(),
                    name: entry.id.clone(),
                    js_script_settings: None,
                });
            }
            _ => {
                let (folder_name, name) = split_relative_pathing_folder_and_name(
                    &entry.id,
                    &snap.config.pathing_dir,
                );
                items.push(BatchScriptGroupProject {
                    project_type: ProjectKind::Pathing.as_str().to_string(),
                    folder_name,
                    name,
                    js_script_settings: None,
                });
            }
        }
    }
    (items, skipped_existing)
}

pub(super) fn open_standalone_js_modal(w: &AppWindow, st: &mut UiState, folder: &str) {
    let Some(js) = st
        .last_snapshot
        .js_scripts
        .iter()
        .find(|s| s.folder_name == folder)
        .cloned()
    else {
        st.set_toast("未找到该脚本，请刷新列表后重试", true);
        return;
    };
    let mut values = if js.user_settings.is_object() {
        js.user_settings.clone()
    } else {
        serde_json::json!({})
    };
    let (fields, visible_indices) = build_modal_fields_filtered(&js.controls, &mut values, "");
    st.settings_modal = Some(SettingsEditModal {
        target: SettingsModalTarget::StandaloneJs {
            folder_name: js.folder_name.clone(),
        },
        controls: js.controls,
        visible_indices,
        values,
        run_num: 1,
    });
    let modal = w.global::<ModalStore>();
    modal.set_settings_modal_search(SharedString::new());
    modal.set_settings_modal_title(SharedString::from(format!("脚本参数 · {}", js.name)));
    modal.set_settings_modal_show_run_num(false);
    modal.set_settings_modal_missing_script(false);
    modal.set_settings_modal_missing_hint(SharedString::new());
    modal.set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    modal.set_settings_modal_open(true);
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
        st.set_toast("未找到该项目，请刷新列表后重试", true);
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
    let (fields, visible_indices) = build_modal_fields_filtered(&controls, &mut values, "");
    let is_missing_js =
        ProjectKind::parse(&proj.project_type) == ProjectKind::Javascript && !has_params;
    let missing_hint = if is_missing_js {
        format!(
            "未找到本地脚本「{}」，可尝试从在线仓库修复或仅修改循环次数。",
            proj.folder_name
        )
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
        visible_indices,
        values,
        run_num: proj.run_num,
    });
    let modal = w.global::<ModalStore>();
    modal.set_settings_modal_search(SharedString::new());
    modal.set_settings_modal_title(SharedString::from(format!("编辑自由清单项目 · {}", proj.name)));
    modal.set_settings_modal_show_run_num(true);
    modal.set_settings_modal_run_num(SharedString::from(proj.run_num.to_string()));
    modal.set_settings_modal_missing_script(is_missing_js);
    modal.set_settings_modal_missing_hint(SharedString::from(missing_hint));
    modal.set_settings_modal_fields(ModelRc::from(Rc::new(VecModel::from(fields))));
    modal.set_settings_modal_open(true);
}

fn clean_label_and_description(raw_label: &str, fallback_name: &str) -> (String, String) {
    let trimmed = raw_label.trim();
    if trimmed.is_empty() {
        return (fallback_name.to_string(), String::new());
    }
    let lines: Vec<&str> = trimmed
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        (fallback_name.to_string(), String::new())
    } else if lines.len() == 1 {
        (lines[0].to_string(), String::new())
    } else {
        (lines[0].to_string(), lines[1..].join("\n"))
    }
}

fn parse_multi_selected(val: Option<&serde_json::Value>, options: &[String]) -> Vec<String> {
    let Some(val) = val else { return Vec::new() };
    let raw: Vec<String> = match val {
        serde_json::Value::Array(arr) => arr
            .iter()
            .filter_map(|v| v.as_str().map(ToString::to_string))
            .collect(),
        serde_json::Value::String(s) => s
            .split([',', '，'])
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty())
            .collect(),
        _ => Vec::new(),
    };
    if options.is_empty() {
        raw
    } else {
        raw.into_iter()
            .filter(|item| options.iter().any(|o| o == item))
            .collect()
    }
}

pub(super) fn build_modal_fields_filtered(
    controls: &[bgi_control::JsSettingControlSummary],
    values: &mut serde_json::Value,
    query: &str,
) -> (Vec<JsSettingField>, Vec<usize>) {
    let query_lower = query.trim().to_lowercase();
    let obj = values.as_object_mut();
    let mut fields = Vec::new();
    let mut visible_indices = Vec::new();

    for (orig_idx, c) in controls.iter().enumerate() {
        let raw_kind = c.control_type.trim().to_ascii_lowercase();
        let (label, description) = clean_label_and_description(&c.label, &c.name);
        if !query_lower.is_empty() {
            if raw_kind == "separator" {
                continue;
            }
            if !matches_all_tokens(&format!("{} {} {}", label, description, c.name), &query_lower) {
                continue;
            }
        }
        let ui_kind = match raw_kind.as_str() {
            "separator" => "separator",
            "checkbox" => "checkbox",
            "select" => "select",
            "multi-checkbox" => "multi-checkbox",
            "cascade-select" if !c.options.is_empty() => "select",
            _ => "input-text",
        };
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
        let multi_sel = if ui_kind == "multi-checkbox" {
            let active = parse_multi_selected(cur, &c.options);
            c.options
                .iter()
                .map(|o| active.iter().any(|s| s == o))
                .collect()
        } else {
            Vec::new()
        };
        let opts: Vec<SharedString> = c
            .options
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect();

        visible_indices.push(orig_idx);
        fields.push(JsSettingField {
            control_type: SharedString::from(ui_kind),
            label: SharedString::from(label),
            description: SharedString::from(description),
            str_val: SharedString::from(str_val),
            bool_val,
            options: ModelRc::from(Rc::new(VecModel::from(opts))),
            multi_selected: ModelRc::from(Rc::new(VecModel::from(multi_sel))),
            selected_option: sel_opt,
        });
    }
    (fields, visible_indices)
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::{
        build_batch_items_from_selection, build_modal_fields_filtered,
        clean_label_and_description, is_ancestor_dir, parse_multi_selected,
    };
    use crate::state_sync::{
        build_add_project_candidate_items, select_all_visible_add_projects_in_selection,
        toggle_add_project_dir_selection, TargetGroupIndex,
    };
    use crate::AddProjectSelection;
    use bgi_control::{
        JsScriptSummary, JsSettingControlSummary, PathSummary, ScriptGroupProjectSummary,
        ScriptGroupSummary, UiSnapshot,
    };
    use serde_json::json;
    use slint::Model;

    fn sample_snapshot() -> UiSnapshot {
        let mut snap = UiSnapshot::default();
        snap.config.pathing_dir = r"D:\bgiprro\bettergi-rs\User\AutoPathing".to_string();
        snap.paths = std::sync::Arc::new(vec![
            PathSummary {
                name: "01.json".to_string(),
                file_path: r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\01.json".to_string(),
                waypoint_count: 3,
                supported_count: 3,
                skipped_actions: vec!["fight".to_string()],
            },
            PathSummary {
                name: "02.json".to_string(),
                file_path: r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json".to_string(),
                waypoint_count: 4,
                supported_count: 4,
                skipped_actions: vec![],
            },
            PathSummary {
                name: "03.json".to_string(),
                file_path: "璃月/水晶/03.json".to_string(),
                waypoint_count: 5,
                supported_count: 5,
                skipped_actions: vec![],
            },
        ]);
        snap.js_scripts = std::sync::Arc::new(vec![JsScriptSummary {
            folder_name: "AutoDemo".to_string(),
            name: "AutoDemo".to_string(),
            version: "1.2.3".to_string(),
            description: "自动演示~|~自动演示&&&详细说明".to_string(),
            has_settings: false,
            controls: vec![],
            user_settings: serde_json::Value::Null,
        }]);
        snap.script_groups = std::sync::Arc::new(vec![
            ScriptGroupSummary {
                name: "日常合集".to_string(),
                index: 1,
                project_count: 2,
                enabled_count: 2,
                notify_on_complete: false,
                task_overrides: Default::default(),
                projects: vec![
                    ScriptGroupProjectSummary {
                        index: 1,
                        name: "01.json".to_string(),
                        project_type: "Pathing".to_string(),
                        folder_name: "蒙德/铁矿".to_string(),
                        enabled: true,
                        run_num: 1,
                        js_script_settings: None,
                    },
                    ScriptGroupProjectSummary {
                        index: 2,
                        name: "03".to_string(),
                        project_type: "Pathing".to_string(),
                        folder_name: r"D:\bgiprro\bettergi-rs\User\AutoPathing\璃月\水晶".to_string(),
                        enabled: true,
                        run_num: 1,
                        js_script_settings: None,
                    },
                ],
            },
            ScriptGroupSummary {
                name: "子合集A".to_string(),
                index: 2,
                project_count: 5,
                enabled_count: 5,
                notify_on_complete: false,
                task_overrides: Default::default(),
                projects: vec![],
            },
        ]);
        snap
    }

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
    fn clean_label_strips_markdown_hashes_and_splits_description() {
        let (lbl, desc) = clean_label_and_description("##### 战斗设置\n请填写配队\n支持多人", "fallback");
        assert_eq!(lbl, "战斗设置");
        assert_eq!(desc, "请填写配队\n支持多人");
        assert_eq!(clean_label_and_description("", "delay_ms"), ("delay_ms".into(), "".into()));
    }

    #[test]
    fn separator_and_multi_checkbox_and_search_filter_work() {
        let controls = vec![
            sample_control("sep1", "### 基础", "separator", None, vec![]),
            sample_control(
                "targets",
                "目标列表",
                "multi-checkbox",
                Some(json!(["A", "C"])),
                vec!["A", "B", "C"],
            ),
            sample_control("mode", "模式", "select", Some(json!("X")), vec!["X", "Y"]),
        ];
        let mut values = json!({});
        let (fields, vis) = build_modal_fields_filtered(&controls, &mut values, "");
        assert_eq!(vis, vec![0, 1, 2]);
        assert_eq!(fields[0].control_type.as_str(), "separator");
        assert_eq!(fields[0].label.as_str(), "基础");
        assert_eq!(fields[1].control_type.as_str(), "multi-checkbox");
        assert_eq!(fields[1].multi_selected.row_data(0), Some(true));
        assert_eq!(fields[1].multi_selected.row_data(1), Some(false));
        assert_eq!(fields[1].multi_selected.row_data(2), Some(true));

        let (filtered, fvis) = build_modal_fields_filtered(&controls, &mut values, "模式");
        assert_eq!(fvis, vec![2]);
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered[0].label.as_str(), "模式");
    }

    #[test]
    fn parse_multi_selected_accepts_json_array_and_csv() {
        let opts = vec!["蒙德".into(), "璃月".into(), "稻妻".into()];
        assert_eq!(
            parse_multi_selected(Some(&json!(["璃月", "不存在"])), &opts),
            vec!["璃月"]
        );
        assert_eq!(
            parse_multi_selected(Some(&json!("蒙德，稻妻")), &opts),
            vec!["蒙德", "稻妻"]
        );
    }

    #[test]
    fn add_project_path_already_added_matches_relative_and_absolute_paths() {
        let snap = sample_snapshot();
        let target = snap.script_groups.iter().find(|g| g.name == "日常合集");
        let index = TargetGroupIndex::from_group(target, &snap.config.pathing_dir);

        // Stored relative folder_name matches absolute candidate file_path
        assert!(index.is_path_added(
            r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\01.json",
            "01.json",
            &snap.config.pathing_dir
        ));
        // Unadded sibling in the same folder
        assert!(!index.is_path_added(
            r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json",
            "02.json",
            &snap.config.pathing_dir
        ));
        // Stored legacy absolute folder_name without .json matches relative candidate file_path
        assert!(index.is_path_added(
            "璃月/水晶/03.json",
            "03.json",
            &snap.config.pathing_dir
        ));

        // Verify candidate items strip .json and raw disk path from subtitle
        let expanded = HashSet::from(["蒙德".to_string(), "蒙德/铁矿".to_string()]);
        let sel = AddProjectSelection::default();
        let (rows, result_text) =
            build_add_project_candidate_items(&snap, 0, "", "日常合集", false, &expanded, &sel);
        assert_eq!(result_text, "共 3 条路线");
        let leaf_01 = rows
            .iter()
            .find(|r| !r.is_dir && r.name.as_str() == "01")
            .expect("01 leaf present");
        assert!(leaf_01.already_added);
        assert_eq!(leaf_01.subtitle.as_str(), "蒙德/铁矿 · 跳过：战斗");
        let leaf_02 = rows
            .iter()
            .find(|r| !r.is_dir && r.name.as_str() == "02")
            .expect("02 leaf present");
        assert!(!leaf_02.already_added);
        assert_eq!(leaf_02.subtitle.as_str(), "蒙德/铁矿");
    }

    #[test]
    fn add_project_selection_preserves_insertion_order() {
        let mut sel = AddProjectSelection::default();
        assert!(sel.insert(0, "p3"));
        assert!(sel.insert(0, "p1"));
        assert!(sel.insert(0, "p2"));
        assert!(!sel.insert(0, "p1")); // duplicate ignored, order unchanged
        assert!(sel.remove(0, "p1"));
        assert!(sel.insert(0, "p1"));

        let ids: Vec<&str> = sel.ordered().iter().map(|k| k.id.as_str()).collect();
        assert_eq!(ids, vec!["p3", "p2", "p1"]);
    }

    #[test]
    fn add_project_selection_keeps_cross_tab_items_and_counts() {
        let snap = sample_snapshot();
        let mut sel = AddProjectSelection::default();
        assert!(sel.insert(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json"));
        assert!(sel.insert(1, "AutoDemo"));
        assert!(sel.insert(2, "ClaimMail"));
        assert!(sel.insert(3, "子合集A"));

        assert_eq!(sel.len(), 4);
        assert_eq!(sel.tab_counts(), [1, 1, 1, 1]);
        assert_eq!(sel.tab_count(0), 1);
        assert_eq!(sel.tab_count(1), 1);
        assert_eq!(sel.tab_count(2), 1);
        assert_eq!(sel.tab_count(3), 1);

        // Switching tabs / rebuilding candidate items preserves all selections
        let (js_rows, _) =
            build_add_project_candidate_items(&snap, 1, "", "日常合集", false, &HashSet::new(), &sel);
        assert_eq!(js_rows.len(), 1);
        assert!(js_rows[0].selected);
        assert_eq!(js_rows[0].name.as_str(), "自动演示");
        assert_eq!(js_rows[0].subtitle.as_str(), "v1.2.3 · 详细说明");

        let (child_rows, _) =
            build_add_project_candidate_items(&snap, 3, "", "日常合集", false, &HashSet::new(), &sel);
        assert_eq!(child_rows.len(), 1); // excludes target group "日常合集"
        assert_eq!(child_rows[0].name.as_str(), "子合集A");
        assert_eq!(child_rows[0].subtitle.as_str(), "共 5 项");
        assert!(child_rows[0].selected);

        let (batch, skipped) = build_batch_items_from_selection(sel.ordered(), &snap, "日常合集");
        assert_eq!(skipped, 0);
        let types: Vec<&str> = batch.iter().map(|i| i.project_type.as_str()).collect();
        assert_eq!(types, vec!["Pathing", "Javascript", "Builtin", "ScriptGroup"]);
        assert_eq!(batch[0].folder_name, "蒙德/铁矿");
        assert_eq!(batch[0].name, "02.json");
        assert_eq!(batch[3].folder_name, "");
        assert_eq!(batch[3].name, "子合集A");
    }

    #[test]
    fn add_project_dir_select_skips_already_added_and_toggles_off() {
        let snap = sample_snapshot();
        let mut sel = AddProjectSelection::default();

        // "蒙德" contains 01.json (already added) and 02.json (unadded)
        let first = toggle_add_project_dir_selection(&snap, "蒙德", "", "日常合集", false, &mut sel);
        assert_eq!(first, Some((true, 1)));
        assert_eq!(sel.len(), 1);
        assert!(sel.contains(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json"));
        assert!(!sel.contains(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\01.json"));

        // "璃月" only contains 03.json which is already added -> None
        assert_eq!(
            toggle_add_project_dir_selection(&snap, "璃月", "", "日常合集", false, &mut sel),
            None
        );

        // Calling again on "蒙德" when all selectable leaves are already selected toggles them off
        let second = toggle_add_project_dir_selection(&snap, "蒙德", "", "日常合集", false, &mut sel);
        assert_eq!(second, Some((false, 1)));
        assert!(sel.is_empty());

        // Ancestor matching does not falsely match sibling prefix
        assert!(is_ancestor_dir("蒙德", "蒙德/铁矿"));
        assert!(!is_ancestor_dir("蒙", "蒙德/铁矿"));
    }

    #[test]
    fn add_project_select_all_visible_skips_already_added_and_dirs() {
        let snap = sample_snapshot();
        let expanded = HashSet::from(["蒙德".to_string(), "蒙德/铁矿".to_string()]);
        let mut sel = AddProjectSelection::default();
        let (rows, _) =
            build_add_project_candidate_items(&snap, 0, "", "日常合集", false, &expanded, &sel);

        // Visible rows: dir 璃月, dir 蒙德, dir 蒙德/铁矿, leaf 01 (already added), leaf 02 (unadded)
        let added = select_all_visible_add_projects_in_selection(0, &rows, &mut sel);
        assert_eq!(added, 1);
        assert_eq!(sel.len(), 1);
        assert!(sel.contains(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json"));
    }

    #[test]
    fn add_project_submit_filters_already_added_and_self_group() {
        let snap = sample_snapshot();
        let mut sel = AddProjectSelection::default();
        sel.insert(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\01.json"); // already added
        sel.insert(3, "日常合集"); // self-reference
        sel.insert(2, "Expedition");
        sel.insert(0, r"D:\bgiprro\bettergi-rs\User\AutoPathing\蒙德\铁矿\02.json");

        let (batch, skipped) = build_batch_items_from_selection(sel.ordered(), &snap, "日常合集");
        assert_eq!(skipped, 1);
        assert_eq!(batch.len(), 2);
        assert_eq!(batch[0].project_type, "Builtin");
        assert_eq!(batch[0].folder_name, "Expedition");
        assert_eq!(batch[1].project_type, "Pathing");
        assert_eq!(batch[1].name, "02.json");
    }
}
