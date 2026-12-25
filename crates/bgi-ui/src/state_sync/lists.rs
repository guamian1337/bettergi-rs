use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use bgi_control::{JsScriptSummary, UiSnapshot};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{
    AppWindow, GroupProjectItem, JsScriptItem, KeyMouseScriptItem, PathItem, PathingStore,
    ScriptGroupItem, ScriptGroupStore, ScriptsStore, UiState,
};
use super::{
    format_js_display_and_desc, format_repo_display_name, matches_all_tokens, path_parent_dir,
    repo_parent_group, PathingSkipKind, ProjectKind,
};

pub(crate) fn sync_script_groups_to_window(w: &AppWindow, st: &mut UiState, snap: &UiSnapshot) {
    let mut sg_hasher = DefaultHasher::new();
    for g in &snap.script_groups {
        g.name.hash(&mut sg_hasher);
        g.project_count.hash(&mut sg_hasher);
        g.enabled_count.hash(&mut sg_hasher);
        g.notify_on_complete.hash(&mut sg_hasher);
        for p in &g.projects {
            p.index.hash(&mut sg_hasher);
            p.name.hash(&mut sg_hasher);
            p.project_type.hash(&mut sg_hasher);
            p.folder_name.hash(&mut sg_hasher);
            p.enabled.hash(&mut sg_hasher);
            p.run_num.hash(&mut sg_hasher);
        }
    }
    for js in &snap.js_scripts {
        js.folder_name.hash(&mut sg_hasher);
        js.name.hash(&mut sg_hasher);
        js.description.hash(&mut sg_hasher);
    }
    if let Some(prog) = &snap.script_group_progress {
        prog.group_name.hash(&mut sg_hasher);
        prog.project_index.hash(&mut sg_hasher);
    }
    let sg_key = ScriptGroupsKey { hash: sg_hasher.finish(), selected_group_name: st.selected_group_name.clone() };
    let sg_models_changed = st.last_script_groups_key.as_ref() != Some(&sg_key);
    if sg_models_changed {
        st.last_script_groups_key = Some(sg_key);
    let groups: Vec<ScriptGroupItem> = snap
        .script_groups
        .iter()
        .map(|g| ScriptGroupItem {
            name: SharedString::from(g.name.as_str()),
            project_count: g.project_count as i32,
            enabled_count: g.enabled_count as i32,
            notify_on_complete: g.notify_on_complete,
            selected: g.name == st.selected_group_name,
        })
        .collect();
    let group_names: Vec<SharedString> = snap
        .script_groups
        .iter()
        .map(|g| SharedString::from(g.name.as_str()))
        .collect();
    let cur_target = w.global::<PathingStore>().get_path_target_group().to_string();
    if !group_names.is_empty()
        && !st.selected_group_name.is_empty()
        && group_names.iter().any(|g| g.as_str() == st.selected_group_name)
        && cur_target != st.selected_group_name
    {
        w.global::<PathingStore>().set_path_target_group(SharedString::from(st.selected_group_name.as_str()));
    } else if !group_names.is_empty()
        && (cur_target.is_empty() || !group_names.iter().any(|g| g.as_str() == cur_target))
    {
        let fallback = group_names[0].as_str();
        w.global::<PathingStore>().set_path_target_group(SharedString::from(fallback));
    } else if group_names.is_empty() && !cur_target.is_empty() {
        w.global::<PathingStore>().set_path_target_group(SharedString::new());
    }
    w.global::<ScriptGroupStore>().set_group_names(ModelRc::from(Rc::new(VecModel::from(group_names))));
    w.global::<ScriptGroupStore>().set_script_groups(ModelRc::from(Rc::new(VecModel::from(groups))));
    w.global::<ScriptGroupStore>().set_selected_group_name(SharedString::from(st.selected_group_name.as_str()));

    if let Some(sel) = snap
        .script_groups
        .iter()
        .find(|g| g.name == st.selected_group_name)
    {
        w.global::<ScriptGroupStore>().set_selected_group_notify(sel.notify_on_complete);
        let js_by_folder: HashMap<&str, &bgi_control::JsScriptSummary> = snap
            .js_scripts
            .iter()
            .map(|js| (js.folder_name.as_str(), js))
            .collect();
        let js_by_name: HashMap<&str, &bgi_control::JsScriptSummary> = snap
            .js_scripts
            .iter()
            .map(|js| (js.name.as_str(), js))
            .collect();
        let projs: Vec<GroupProjectItem> = sel
            .projects
            .iter()
            .map(|p| {
                let is_js = ProjectKind::parse(&p.project_type) == ProjectKind::Javascript;
                let display_name = if is_js {
                    js_by_folder
                        .get(p.folder_name.as_str())
                        .or_else(|| js_by_name.get(p.name.as_str()))
                        .map(|js| format_js_display_and_desc(js.name.as_str(), js.description.as_str()).0)
                        .unwrap_or_else(|| format_repo_display_name(p.name.as_str()).to_string())
                } else {
                    format_repo_display_name(p.name.as_str()).to_string()
                };
                let running = snap.script_group_progress.as_ref().is_some_and(|prog| {
                    prog.group_name == sel.name && prog.project_index == p.index as usize
                });
                GroupProjectItem {
                    index: p.index,
                    name: SharedString::from(display_name),
                    project_type: SharedString::from(p.project_type.as_str()),
                    folder_name: SharedString::from(p.folder_name.as_str()),
                    enabled: p.enabled,
                    run_num: p.run_num,
                    running,
                    failed: false,
                    task_id: SharedString::new(),
                }
            })
            .collect();
        w.global::<ScriptGroupStore>().set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(projs))));
    } else {
        w.global::<ScriptGroupStore>().set_selected_group_projects(ModelRc::from(Rc::new(VecModel::from(Vec::new()))));
    }
    }

    if let Some(prog) = &snap.script_group_progress {
        set_if_changed!(&w.global::<ScriptGroupStore>(), get_script_group_running, set_script_group_running, true);
        set_str_if_changed!(&w.global::<ScriptGroupStore>(), get_script_group_progress_text, set_script_group_progress_text,
            format!(
                "正在运行任务合集「{}」 [{}/{}] · {} (第 {} 次)",
                prog.group_name,
                prog.project_index,
                prog.project_total,
                prog.project_name,
                prog.run_num
            )
        );
    } else {
        set_if_changed!(&w.global::<ScriptGroupStore>(), get_script_group_running, set_script_group_running, false);
        set_str_if_changed!(&w.global::<ScriptGroupStore>(), get_script_group_progress_text, set_script_group_progress_text, "");
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ScriptGroupsKey {
    pub(crate) hash: u64,
    pub(crate) selected_group_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PathFoldersKey {
    pub(crate) paths_hash: u64,
    pub(crate) group_idx: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JsFilterKey {
    pub total_count: usize,
    pub content_hash: u64,
    pub query: String,
    pub only_unadded: bool,
    pub only_has_settings: bool,
    pub active_script: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathsFilterKey {
    pub total_count: usize,
    pub paths_hash: u64,
    pub group_hash: u64,
    pub query: String,
    pub group_idx: i32,
    pub folder_idx: i32,
    pub only_unadded: bool,
    pub active_path: String,
}

pub(crate) fn sync_js_scripts_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    force: bool,
) {
    let query = if !force && st.js_filter_due_at.is_some() {
        st.last_js_key
            .as_ref()
            .map(|k| k.query.clone())
            .unwrap_or_default()
    } else {
        w.global::<ScriptsStore>().get_js_search_filter().to_lowercase()
    };
    let active_script = snap.active_script_name.as_deref().unwrap_or("");
    let target_group_name = w.global::<PathingStore>().get_path_target_group().to_string();
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let mut hasher = DefaultHasher::new();
    target_group_name.hash(&mut hasher);
    if let Some(g) = target_group {
        for p in &g.projects {
            p.project_type.hash(&mut hasher);
            p.folder_name.hash(&mut hasher);
            p.name.hash(&mut hasher);
        }
    }
    for s in &snap.js_scripts {
        s.folder_name.hash(&mut hasher);
        s.name.hash(&mut hasher);
        s.description.hash(&mut hasher);
        s.version.hash(&mut hasher);
        s.has_settings.hash(&mut hasher);
    }
    let only_unadded = w.global::<ScriptsStore>().get_js_only_unadded();
    let only_has_settings = w.global::<ScriptsStore>().get_js_only_has_settings();
    let key = JsFilterKey {
        total_count: snap.js_scripts.len(),
        content_hash: hasher.finish(),
        query: query.clone(),
        only_unadded,
        only_has_settings,
        active_script: active_script.to_string(),
    };
    if !force && st.last_js_key.as_ref() == Some(&key) {
        return;
    }
    st.last_js_key = Some(key);

    let mut group_js_folders = std::collections::HashSet::new();
    let mut group_js_names = std::collections::HashSet::new();
    if let Some(g) = target_group {
        for p in &g.projects {
            if ProjectKind::parse(&p.project_type) == ProjectKind::Javascript {
                if !p.folder_name.is_empty() {
                    group_js_folders.insert(p.folder_name.as_str());
                }
                if !p.name.is_empty() {
                    group_js_names.insert(p.name.as_str());
                }
            }
        }
    }
    let js_items: Vec<JsScriptItem> = snap
        .js_scripts
        .iter()
        .filter_map(|s| {
            let (display_name, clean_desc) =
                format_js_display_and_desc(s.name.as_str(), s.description.as_str());
            let in_group = group_js_folders.contains(s.folder_name.as_str())
                || group_js_names.contains(s.name.as_str());
            if !js_script_matches_filter(
                s,
                &display_name,
                &clean_desc,
                in_group,
                only_unadded,
                only_has_settings,
                &query,
            ) {
                return None;
            }
            Some(JsScriptItem {
                folder_name: SharedString::from(s.folder_name.as_str()),
                name: SharedString::from(display_name),
                version: SharedString::from(s.version.as_str()),
                description: SharedString::from(clean_desc),
                has_settings: s.has_settings,
                running: active_script == s.folder_name || active_script == s.name,
                in_target_group: in_group,
            })
        })
        .collect();
    let shown = js_items.len();
    w.global::<ScriptsStore>().set_js_count_text(SharedString::from(format!(
        "共 {} / {} 个脚本",
        shown,
        snap.js_scripts.len()
    )));
    w.global::<ScriptsStore>().set_js_scripts(ModelRc::from(Rc::new(VecModel::from(js_items))));
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KmFilterKey {
    pub content_hash: u64,
    pub target_group: String,
    pub query: String,
}

pub(crate) fn sync_key_mouse_scripts_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    force: bool,
) {
    let query = w
        .global::<ScriptsStore>()
        .get_km_search_filter()
        .to_lowercase();
    let target_group_name = w
        .global::<PathingStore>()
        .get_path_target_group()
        .to_string();
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);
    let mut hasher = DefaultHasher::new();
    for name in &snap.key_mouse_scripts {
        name.hash(&mut hasher);
    }
    if let Some(g) = target_group {
        for p in &g.projects {
            if ProjectKind::parse(&p.project_type) == ProjectKind::KeyMouse {
                p.name.hash(&mut hasher);
            }
        }
    }
    let key = KmFilterKey {
        content_hash: hasher.finish(),
        target_group: target_group_name,
        query: query.clone(),
    };
    if !force && st.last_km_key.as_ref() == Some(&key) {
        return;
    }
    st.last_km_key = Some(key);

    let mut in_group_set = HashSet::new();
    if let Some(g) = target_group {
        for p in &g.projects {
            if ProjectKind::parse(&p.project_type) == ProjectKind::KeyMouse {
                in_group_set.insert(p.name.as_str());
                if let Some(stem) = p.name.strip_suffix(".json") {
                    in_group_set.insert(stem);
                }
            }
        }
    }

    let items: Vec<KeyMouseScriptItem> = snap
        .key_mouse_scripts
        .iter()
        .filter_map(|name| {
            if !query.is_empty() && !matches_all_tokens(name, &query) {
                return None;
            }
            let in_group = in_group_set.contains(name.as_str())
                || name
                    .strip_suffix(".json")
                    .is_some_and(|stem| in_group_set.contains(stem));
            Some(KeyMouseScriptItem {
                name: SharedString::from(name.as_str()),
                in_target_group: in_group,
            })
        })
        .collect();
    w.global::<ScriptsStore>()
        .set_key_mouse_items(ModelRc::from(Rc::new(VecModel::from(items))));
}

pub(crate) fn sync_paths_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &UiSnapshot,
    force: bool,
) {
    let query = if !force && st.path_filter_due_at.is_some() {
        st.last_paths_key
            .as_ref()
            .map(|k| k.query.clone())
            .unwrap_or_default()
    } else {
        w.global::<PathingStore>().get_path_search_filter().to_lowercase()
    };
    let raw_group_idx = w.global::<PathingStore>().get_path_group_idx();
    let raw_folder_idx = w.global::<PathingStore>().get_path_folder_idx();
    let only_unadded = w.global::<PathingStore>().get_path_only_unadded();
    let active = snap.active_path_file.as_deref().unwrap_or("");
    let target_group_name = w.global::<PathingStore>().get_path_target_group().to_string();
    let target_group = snap
        .script_groups
        .iter()
        .find(|g| g.name == target_group_name);

    let mut group_hasher = DefaultHasher::new();
    target_group_name.hash(&mut group_hasher);
    if let Some(g) = target_group {
        for pr in &g.projects {
            pr.project_type.hash(&mut group_hasher);
            pr.name.hash(&mut group_hasher);
            pr.folder_name.hash(&mut group_hasher);
        }
    }
    let group_hash = group_hasher.finish();

    let mut paths_hasher = DefaultHasher::new();
    for p in &snap.paths {
        p.file_path.hash(&mut paths_hasher);
        p.name.hash(&mut paths_hasher);
        p.skipped_actions.hash(&mut paths_hasher);
    }
    let paths_hash = paths_hasher.finish();
    let folders_cache_key = PathFoldersKey { paths_hash, group_idx: raw_group_idx };
    if force || st.last_path_folders_key != Some(folders_cache_key) {
        let mut groups = BTreeSet::new();
        for p in &snap.paths {
            let dir = path_parent_dir(&p.file_path);
            let grp = repo_parent_group(dir);
            if !grp.is_empty() {
                groups.insert(grp.to_string());
            }
        }
        st.path_groups_cache = groups.into_iter().collect();
        let clamped_grp = raw_group_idx.clamp(0, st.path_groups_cache.len() as i32);
        if clamped_grp != raw_group_idx {
            w.global::<PathingStore>().set_path_group_idx(clamped_grp);
        }
        let mut grp_opts = Vec::with_capacity(st.path_groups_cache.len() + 1);
        grp_opts.push(SharedString::from("全部大类"));
        for g in &st.path_groups_cache {
            grp_opts.push(SharedString::from(g.as_str()));
        }
        w.global::<PathingStore>().set_path_group_options(ModelRc::from(Rc::new(VecModel::from(grp_opts))));

        let selected_grp = if clamped_grp > 0 {
            st.path_groups_cache.get((clamped_grp - 1) as usize).map(String::as_str)
        } else {
            None
        };
        let mut folders = BTreeSet::new();
        for p in &snap.paths {
            let dir = path_parent_dir(&p.file_path);
            if dir.is_empty() {
                continue;
            }
            if let Some(target_grp) = selected_grp
                && repo_parent_group(dir) != target_grp
            {
                continue;
            }
            folders.insert(dir.to_string());
        }
        st.path_folders_cache = folders.into_iter().collect();
        let mut folder_opts = Vec::with_capacity(st.path_folders_cache.len() + 1);
        folder_opts.push(SharedString::from("全部目录"));
        for f in &st.path_folders_cache {
            folder_opts.push(SharedString::from(f.as_str()));
        }
        w.global::<PathingStore>().set_path_folder_options(ModelRc::from(Rc::new(VecModel::from(folder_opts))));
        st.last_path_folders_key = Some(PathFoldersKey { paths_hash, group_idx: clamped_grp });
    }

    let group_idx = raw_group_idx.clamp(0, st.path_groups_cache.len() as i32);
    let folder_idx = raw_folder_idx.clamp(0, st.path_folders_cache.len() as i32);
    if folder_idx != raw_folder_idx {
        w.global::<PathingStore>().set_path_folder_idx(folder_idx);
    }
    let key = PathsFilterKey {
        total_count: snap.paths.len(),
        paths_hash,
        group_hash,
        query: query.clone(),
        group_idx,
        folder_idx,
        only_unadded,
        active_path: active.to_string(),
    };
    if !force && st.last_paths_key.as_ref() == Some(&key) {
        return;
    }
    st.last_paths_key = Some(key);
    st.last_path_target_group = target_group_name.clone();

    let selected_group = if group_idx > 0 {
        st.path_groups_cache.get((group_idx - 1) as usize).map(String::as_str)
    } else {
        None
    };
    let selected_folder = if folder_idx > 0 {
        st.path_folders_cache.get((folder_idx - 1) as usize).map(String::as_str)
    } else {
        None
    };

    let mut group_path_exact = HashSet::new();
    let mut group_path_any_dir = HashSet::new();
    if let Some(g) = target_group {
        for pr in &g.projects {
            if ProjectKind::parse(&pr.project_type) == ProjectKind::Pathing {
                if pr.folder_name.is_empty() {
                    group_path_any_dir.insert(pr.name.as_str());
                } else {
                    group_path_exact.insert((pr.folder_name.as_str(), pr.name.as_str()));
                }
            }
        }
    }
    let items: Vec<PathItem> = snap
        .paths
        .iter()
        .filter_map(|p| {
            let dir = path_parent_dir(&p.file_path);
            if let Some(target_grp) = selected_group
                && repo_parent_group(dir) != target_grp
            {
                return None;
            }
            if let Some(target_dir) = selected_folder
                && dir != target_dir
            {
                return None;
            }
            let display_name = format_repo_display_name(p.name.as_str());
            let in_group = path_in_target_group(
                dir,
                p.name.as_str(),
                display_name,
                &group_path_any_dir,
                &group_path_exact,
            );
            if only_unadded && in_group {
                return None;
            }
            if !query.is_empty() {
                let hay = format!("{} {}", p.name, p.file_path);
                if !matches_all_tokens(&hay, &query) {
                    return None;
                }
            }
            Some(PathItem {
            name: SharedString::from(display_name),
            file_path: SharedString::from(p.file_path.as_str()),
            folder: SharedString::from(dir),
            in_target_group: in_group,
            skipped_text: SharedString::from(format_skipped_actions(&p.skipped_actions)),
            active: p.file_path == active,
        })
        })
        .collect();
    let shown = items.len();
    w.global::<PathingStore>().set_path_count_text(SharedString::from(format!(
        "共 {} / {} 条",
        shown,
        snap.paths.len()
    )));
    w.global::<PathingStore>().set_path_items(ModelRc::from(Rc::new(VecModel::from(items))));
}

pub(super) fn path_in_target_group(
    dir: &str,
    name: &str,
    display_name: &str,
    group_path_any_dir: &HashSet<&str>,
    group_path_exact: &HashSet<(&str, &str)>,
) -> bool {
    group_path_any_dir.contains(name)
        || group_path_any_dir.contains(display_name)
        || group_path_exact.contains(&(dir, name))
        || group_path_exact.contains(&(dir, display_name))
}

pub(super) fn format_skipped_actions(actions: &[String]) -> String {
    actions
        .iter()
        .map(|a| PathingSkipKind::parse(a.as_str()).zh_label().unwrap_or(a.as_str()))
        .collect::<Vec<_>>()
        .join("、")
}

pub(super) fn js_script_matches_filter(
    s: &JsScriptSummary,
    display_name: &str,
    clean_desc: &str,
    in_group: bool,
    only_unadded: bool,
    only_has_settings: bool,
    query_lower: &str,
) -> bool {
    if only_unadded && in_group {
        return false;
    }
    if only_has_settings && !s.has_settings {
        return false;
    }
    if !query_lower.is_empty() {
        let hay = format!("{} {} {} {}", display_name, s.name, s.folder_name, clean_desc);
        if !matches_all_tokens(&hay, query_lower) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_in_target_group_matches_exact_and_any_dir() {
        let mut any_dir = HashSet::new();
        any_dir.insert("route_a");
        let mut exact = HashSet::new();
        exact.insert(("蒙德/风龙废墟", "route_b.json"));

        assert!(path_in_target_group("任意", "route_a.json", "route_a", &any_dir, &exact));
        assert!(path_in_target_group(
            "蒙德/风龙废墟",
            "route_b.json",
            "route_b",
            &any_dir,
            &exact
        ));
        assert!(!path_in_target_group(
            "璃月/层岩",
            "route_b.json",
            "route_b",
            &any_dir,
            &exact
        ));
    }

    #[test]
    fn format_skipped_actions_maps_known_and_unknown_aliases() {
        let actions = vec![
            "fight".to_string(),
            "Mine".to_string(),
            "collect".to_string(),
            "CustomSkip".to_string(),
        ];
        assert_eq!(format_skipped_actions(&actions), "战斗、采矿、拾取、CustomSkip");
    }

    #[test]
    fn js_script_filter_respects_flags_and_tokens() {
        let s = JsScriptSummary {
            folder_name: "AutoDaily".to_string(),
            name: "AutoDaily".to_string(),
            version: "1.0.0".to_string(),
            description: "自动日常脚本".to_string(),
            has_settings: true,
            controls: Vec::new(),
            user_settings: serde_json::Value::Null,
        };
        assert!(js_script_matches_filter(&s, "自动日常", "自动日常脚本", false, true, true, ""));
        assert!(!js_script_matches_filter(&s, "自动日常", "自动日常脚本", true, true, false, ""));
        assert!(js_script_matches_filter(
            &s,
            "自动日常",
            "自动日常脚本",
            false,
            false,
            false,
            "autodaily 日常"
        ));
        assert!(!js_script_matches_filter(
            &s,
            "自动日常",
            "自动日常脚本",
            false,
            false,
            false,
            "不存在"
        ));
    }
}
