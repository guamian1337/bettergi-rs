use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use bgi_control::{JsScriptSummary, UiSnapshot};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{
    AppWindow, GroupProjectItem, JsScriptItem, PathingStore, PathingTreeRow, ScriptGroupItem,
    ScriptGroupStore, ScriptsStore, UiState,
};
use super::{
    format_js_display_and_desc, format_repo_display_name, matches_all_tokens, path_parent_dir,
    PathingSkipKind, ProjectKind,
};

pub(crate) fn sync_group_task_overrides_to_store(
    w: &AppWindow,
    ov: &bgi_control::GroupTaskOverrides,
    snap: &UiSnapshot,
) {
    let sg = w.global::<ScriptGroupStore>();
    sg.set_selected_group_use_custom_tasks(ov.use_custom_tasks);
    let country = if ov.guild_country.trim().is_empty() {
        "蒙德"
    } else {
        ov.guild_country.as_str()
    };
    sg.set_selected_group_guild_country(SharedString::from(country));

    let domain = ov.auto_domain.as_ref().unwrap_or(&snap.config.auto_domain);
    let domain_idx = snap
        .domain_names
        .iter()
        .position(|n| n == &domain.domain_name)
        .unwrap_or(0) as i32;
    sg.set_group_domain_idx(domain_idx);
    sg.set_group_domain_rounds(SharedString::from(domain.rounds.to_string()));
    sg.set_group_domain_party_name(SharedString::from(domain.party_name.as_str()));
    sg.set_group_domain_prefer_condensed(domain.prefer_condensed);
    sg.set_group_domain_use_transient(domain.use_transient_resin);
    sg.set_group_domain_use_fragile(domain.use_fragile_resin);
    sg.set_group_domain_auto_salvage(domain.auto_salvage);

    let boss = ov.auto_boss.as_ref().unwrap_or(&snap.config.auto_boss);
    sg.set_group_boss_country(SharedString::from(boss.country.as_str()));
    sg.set_group_boss_name(SharedString::from(boss.boss_name.as_str()));
    sg.set_group_boss_rounds(SharedString::from(boss.rounds.to_string()));
    sg.set_group_boss_return_statue(boss.return_to_statue_after_each);

    let stygian = ov.auto_stygian.as_ref().unwrap_or(&snap.config.auto_stygian);
    sg.set_group_stygian_rounds(SharedString::from(stygian.rounds.to_string()));
    sg.set_group_stygian_prefer_condensed(stygian.prefer_condensed);

    let leyline = ov.auto_ley_line.as_ref().unwrap_or(&snap.config.auto_ley_line);
    sg.set_group_leyline_country(SharedString::from(leyline.country.as_str()));
    sg.set_group_leyline_type(SharedString::from(leyline.ley_line_type.as_str()));
    sg.set_group_leyline_count(SharedString::from(leyline.count.to_string()));
    sg.set_group_leyline_prefer_condensed(leyline.prefer_condensed);

    let fight = ov.auto_fight.as_ref().unwrap_or(&snap.config.auto_fight);
    let fight_idx = if fight.strategy_name.trim().is_empty() {
        0
    } else {
        snap.fight_strategies
            .iter()
            .position(|s| s == &fight.strategy_name)
            .map(|i| (i + 1) as i32)
            .unwrap_or(0)
    };
    sg.set_group_fight_strategy_idx(fight_idx);
    sg.set_group_fight_team_names(SharedString::from(fight.team_names.as_str()));
    sg.set_group_fight_timeout_secs(SharedString::from(fight.timeout_secs.to_string()));
    sg.set_group_fight_guardian_slot(SharedString::from(fight.guardian_slot.to_string()));
    sg.set_group_fight_finish_detect(fight.finish_detect_enabled);
    sg.set_group_fight_fast_check(fight.fast_check_enabled);
    sg.set_group_fight_kazuha_pickup(fight.kazuha_pickup_enabled);
    sg.set_group_fight_pick_drops(fight.pick_drops_after_fight_enabled);
}

pub(crate) fn sync_script_groups_to_window(w: &AppWindow, st: &mut UiState, snap: &UiSnapshot) {
    let mut sg_hasher = DefaultHasher::new();
    for g in snap.script_groups.iter() {
        g.name.hash(&mut sg_hasher);
        g.project_count.hash(&mut sg_hasher);
        g.enabled_count.hash(&mut sg_hasher);
        g.notify_on_complete.hash(&mut sg_hasher);
        g.task_overrides.hash(&mut sg_hasher);
        for p in &g.projects {
            p.index.hash(&mut sg_hasher);
            p.name.hash(&mut sg_hasher);
            p.project_type.hash(&mut sg_hasher);
            p.folder_name.hash(&mut sg_hasher);
            p.enabled.hash(&mut sg_hasher);
            p.run_num.hash(&mut sg_hasher);
        }
    }
    snap.domain_names.hash(&mut sg_hasher);
    snap.fight_strategies.hash(&mut sg_hasher);
    for js in snap.js_scripts.iter() {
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
            has_custom_tasks: g.task_overrides.use_custom_tasks,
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
        sync_group_task_overrides_to_store(w, &sel.task_overrides, snap);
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
                    prog.group_name == sel.name
                        && (prog.project_name == p.name
                            || prog.project_index == p.index as usize)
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
                "正在运行自由清单「{}」 [{}/{}] · {}（第 {} 次）",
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct JsFilterKey {
    pub total_count: usize,
    pub content_hash: u64,
    pub query: String,
    pub active_script: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PathsFilterKey {
    pub total_count: usize,
    pub paths_hash: u64,
    pub group_hash: u64,
    pub expand_version: u64,
    pub pathing_dir: String,
    pub query: String,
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
    for s in snap.js_scripts.iter() {
        s.folder_name.hash(&mut hasher);
        s.name.hash(&mut hasher);
        s.description.hash(&mut hasher);
        s.version.hash(&mut hasher);
        s.has_settings.hash(&mut hasher);
    }
    let key = JsFilterKey {
        total_count: snap.js_scripts.len(),
        content_hash: hasher.finish(),
        query: query.clone(),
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
                false,
                false,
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

#[derive(Default)]
struct PathTreeNode {
    subdirs: std::collections::BTreeMap<String, PathTreeNode>,
    leaves: Vec<PathingTreeRow>,
    total_leaves: usize,
}

impl PathTreeNode {
    fn insert_leaf(&mut self, parts: &[&str], row: PathingTreeRow) {
        self.total_leaves += 1;
        if let Some((first, rest)) = parts.split_first() {
            self.subdirs
                .entry((*first).to_string())
                .or_default()
                .insert_leaf(rest, row);
        } else {
            self.leaves.push(row);
        }
    }
}

fn normalize_win_path_segments(raw: &str) -> Vec<&str> {
    let trimmed = raw.trim();
    let without_verbatim = trimmed
        .strip_prefix(r"\\?\")
        .or_else(|| trimmed.strip_prefix("//?/"))
        .unwrap_or(trimmed);
    without_verbatim
        .split(['/', '\\'])
        .filter(|s| !s.is_empty() && *s != ".")
        .collect()
}

fn is_windows_drive_segment(seg: &str) -> bool {
    let bytes = seg.as_bytes();
    bytes.len() == 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

fn segments_eq_case_insensitive(a: &str, b: &str) -> bool {
    if a.is_ascii() && b.is_ascii() {
        a.eq_ignore_ascii_case(b)
    } else {
        a.to_lowercase() == b.to_lowercase()
    }
}

/// 剥离 `pathing_dir` 根前缀（大小写、分隔符、`\\?\`、尾斜杠归一化），
/// 返回用于树形展示与 `path_key` 匹配的相对目录（`/` 分隔）。
pub(crate) fn strip_pathing_root(dir: &str, pathing_dir: &str) -> String {
    let dir_parts = normalize_win_path_segments(dir);
    if dir_parts.is_empty() {
        return String::new();
    }
    let root_parts = normalize_win_path_segments(pathing_dir);
    if !root_parts.is_empty() {
        // 1. Exact segment prefix match (e.g. D:\bgiprro\...\User\AutoPathing)
        if dir_parts.len() >= root_parts.len()
            && dir_parts[..root_parts.len()]
                .iter()
                .zip(root_parts.iter())
                .all(|(a, b)| segments_eq_case_insensitive(a, b))
        {
            return dir_parts[root_parts.len()..].join("/");
        }
        // 2. Relative configured root (e.g. User/AutoPathing) inside an absolute file_path
        if !is_windows_drive_segment(root_parts[0]) && dir_parts.len() > root_parts.len() {
            for start in (0..=dir_parts.len() - root_parts.len()).rev() {
                if dir_parts[start..start + root_parts.len()]
                    .iter()
                    .zip(root_parts.iter())
                    .all(|(a, b)| segments_eq_case_insensitive(a, b))
                {
                    return dir_parts[start + root_parts.len()..].join("/");
                }
            }
        }
    }
    // 3. Fallback when pathing_dir is empty or mismatched on an absolute Windows path:
    //    strip up through `User/AutoPathing` so absolute disk prefixes never leak into the tree.
    if is_windows_drive_segment(dir_parts[0]) && dir_parts.len() >= 2 {
        for start in (0..=dir_parts.len() - 2).rev() {
            if segments_eq_case_insensitive(dir_parts[start], "User")
                && segments_eq_case_insensitive(dir_parts[start + 1], "AutoPathing")
            {
                return dir_parts[start + 2..].join("/");
            }
        }
    }
    dir_parts.join("/")
}

/// 将路线文件完整路径拆分为 `(相对 folder_name, 文件名)`，
/// 统一剥离 `pathing_dir` 根前缀并使用 `/` 分隔，与在线仓库及 BetterGI 规范对齐。
pub(crate) fn split_relative_pathing_folder_and_name(
    file_path: &str,
    pathing_dir: &str,
) -> (String, String) {
    let (raw_dir, name) = file_path
        .rsplit_once('/')
        .or_else(|| file_path.rsplit_once('\\'))
        .unwrap_or(("", file_path));
    (strip_pathing_root(raw_dir, pathing_dir), name.to_string())
}

pub(crate) fn build_pathing_tree_rows(
    leaves: Vec<(String, PathingTreeRow)>,
    expanded_dirs: &HashSet<String>,
    auto_expand: bool,
) -> Vec<PathingTreeRow> {
    let mut root = PathTreeNode::default();
    for (dir, row) in leaves {
        let parts: Vec<&str> = dir.split(['/', '\\']).filter(|s| !s.is_empty()).collect();
        root.insert_leaf(&parts, row);
    }

    fn flatten(
        node: &PathTreeNode,
        prefix: &str,
        depth: i32,
        expanded_dirs: &HashSet<String>,
        auto_expand: bool,
        out: &mut Vec<PathingTreeRow>,
    ) {
        for (dir_name, child) in &node.subdirs {
            let path_key = if prefix.is_empty() {
                dir_name.clone()
            } else {
                format!("{prefix}/{dir_name}")
            };
            let expanded = auto_expand || expanded_dirs.contains(&path_key);
            out.push(PathingTreeRow {
                is_dir: true,
                depth,
                expanded,
                child_count: child.total_leaves as i32,
                path_key: SharedString::from(path_key.as_str()),
                name: SharedString::from(dir_name.as_str()),
                file_path: SharedString::new(),
                folder: SharedString::new(),
                skipped_text: SharedString::new(),
                active: false,
                in_target_group: false,
            });
            if expanded {
                flatten(child, &path_key, depth + 1, expanded_dirs, auto_expand, out);
            }
        }
        for mut leaf in node.leaves.clone() {
            leaf.depth = depth;
            out.push(leaf);
        }
    }

    let mut out = Vec::with_capacity(root.subdirs.len() + root.leaves.len());
    flatten(&root, "", 0, expanded_dirs, auto_expand, &mut out);
    out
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
    for p in snap.paths.iter() {
        p.file_path.hash(&mut paths_hasher);
        p.name.hash(&mut paths_hasher);
        p.skipped_actions.hash(&mut paths_hasher);
    }
    let paths_hash = paths_hasher.finish();

    let key = PathsFilterKey {
        total_count: snap.paths.len(),
        paths_hash,
        group_hash,
        expand_version: st.pathing_expand_version,
        pathing_dir: snap.config.pathing_dir.clone(),
        query: query.clone(),
        only_unadded,
        active_path: active.to_string(),
    };
    if !force && st.last_paths_key.as_ref() == Some(&key) {
        return;
    }
    st.last_paths_key = Some(key);
    st.last_path_target_group = target_group_name;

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
    let leaves: Vec<(String, PathingTreeRow)> = snap
        .paths
        .iter()
        .filter_map(|p| {
            let raw_dir = path_parent_dir(&p.file_path);
            let rel_dir = strip_pathing_root(raw_dir, &snap.config.pathing_dir);
            let display_name = format_repo_display_name(p.name.as_str());
            let in_group = path_in_target_group(
                raw_dir,
                p.name.as_str(),
                display_name,
                &group_path_any_dir,
                &group_path_exact,
            ) || path_in_target_group(
                &rel_dir,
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
            Some((
                rel_dir.clone(),
                PathingTreeRow {
                    is_dir: false,
                    depth: 0,
                    expanded: false,
                    child_count: 0,
                    path_key: SharedString::from(p.file_path.as_str()),
                    name: SharedString::from(display_name),
                    file_path: SharedString::from(p.file_path.as_str()),
                    folder: SharedString::from(rel_dir.as_str()),
                    in_target_group: in_group,
                    skipped_text: SharedString::from(format_skipped_actions(&p.skipped_actions)),
                    active: p.file_path == active,
                },
            ))
        })
        .collect();
    let shown = leaves.len();
    let rows = build_pathing_tree_rows(leaves, &st.expanded_pathing_dirs, !query.is_empty());
    w.global::<PathingStore>().set_path_count_text(SharedString::from(format!(
        "共 {} / {} 条",
        shown,
        snap.paths.len()
    )));
    w.global::<PathingStore>()
        .set_path_items(ModelRc::from(Rc::new(VecModel::from(rows))));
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

    fn mk_leaf(dir: &str, name: &str) -> (String, PathingTreeRow) {
        let file_path = if dir.is_empty() {
            format!("{name}.json")
        } else {
            format!("{dir}/{name}.json")
        };
        (
            dir.to_string(),
            PathingTreeRow {
                is_dir: false,
                depth: 0,
                expanded: false,
                child_count: 0,
                path_key: SharedString::from(file_path.as_str()),
                name: SharedString::from(name),
                file_path: SharedString::from(file_path.as_str()),
                folder: SharedString::from(dir),
                skipped_text: SharedString::new(),
                active: false,
                in_target_group: false,
            },
        )
    }

    #[test]
    fn build_pathing_tree_rows_collapses_expands_and_auto_expands_on_search() {
        let leaves = vec![
            mk_leaf("蒙德/风龙废墟", "route_1"),
            mk_leaf("蒙德/风龙废墟", "route_2"),
            mk_leaf("璃月", "route_3"),
        ];

        // 1. Default collapsed: only top-level dirs visible
        let collapsed = build_pathing_tree_rows(leaves.clone(), &HashSet::new(), false);
        assert_eq!(collapsed.len(), 2);
        assert!(collapsed[0].is_dir && collapsed[0].name == "璃月" && collapsed[0].child_count == 1 && !collapsed[0].expanded);
        assert!(collapsed[1].is_dir && collapsed[1].name == "蒙德" && collapsed[1].child_count == 2 && !collapsed[1].expanded);

        // 2. Expanding 蒙德 reveals nested subdir 风龙废墟 (still collapsed)
        let mut expanded = HashSet::new();
        expanded.insert("蒙德".to_string());
        let mid = build_pathing_tree_rows(leaves.clone(), &expanded, false);
        assert_eq!(mid.len(), 3);
        assert_eq!(mid[1].name.as_str(), "蒙德");
        assert!(mid[1].expanded);
        assert_eq!(mid[2].name.as_str(), "风龙废墟");
        assert_eq!(mid[2].depth, 1);
        assert!(!mid[2].expanded);

        // 3. Auto-expand (search active) flattens all ancestors and leaves with depths
        let auto = build_pathing_tree_rows(leaves, &HashSet::new(), true);
        assert_eq!(auto.len(), 6); // 璃月, route_3, 蒙德, 风龙废墟, route_1, route_2
        assert_eq!(auto[0].name.as_str(), "璃月");
        assert_eq!(auto[1].name.as_str(), "route_3");
        assert_eq!(auto[1].depth, 1);
        assert_eq!(auto[4].name.as_str(), "route_1");
        assert_eq!(auto[4].depth, 2);
    }

    #[test]
    fn strip_pathing_root_removes_windows_abs_prefix_and_keeps_relative_tree() {
        // 1. Mixed case, slashes, \\?\ verbatim prefix, trailing slash
        let rel = strip_pathing_root(
            r"\\?\D:\bgiprro\bettergi-rs\User\AutoPathing\地方特产\挪德卡莱\便携轴承",
            "d:/BGIPRRO/bettergi-rs/user/autopathing/",
        );
        assert_eq!(rel, "地方特产/挪德卡莱/便携轴承");

        // 2. Tree root row starts directly at 地方特产 (depth 0), NO D:/bgiprro/bettergi-rs/User/AutoPathing
        let tree = build_pathing_tree_rows(vec![mk_leaf(&rel, "便携轴承-1")], &HashSet::new(), false);
        assert_eq!(tree.len(), 1);
        assert!(tree[0].is_dir);
        assert_eq!(tree[0].depth, 0);
        assert_eq!(tree[0].name.as_str(), "地方特产");
        assert_eq!(tree[0].path_key.as_str(), "地方特产");

        // 3. Relative configured pathing_dir against absolute file path
        assert_eq!(
            strip_pathing_root(
                r"D:\bgiprro\bettergi-rs\User\AutoPathing\地方特产\蒙德",
                "User/AutoPathing"
            ),
            "地方特产/蒙德"
        );

        // 4. Empty pathing_dir fallback strips up through User/AutoPathing
        assert_eq!(
            strip_pathing_root(r"D:\bgiprro\bettergi-rs\User\AutoPathing\敌人与魔物", ""),
            "敌人与魔物"
        );

        // 5. Already relative path unchanged
        assert_eq!(
            strip_pathing_root("璃月\\渌华池", r"D:\bgiprro\bettergi-rs\User\AutoPathing"),
            "璃月/渌华池"
        );

        // 6. Exact root dir becomes empty string (root-level leaf)
        assert_eq!(
            strip_pathing_root(
                r"D:\bgiprro\bettergi-rs\User\AutoPathing",
                r"D:\bgiprro\bettergi-rs\User\AutoPathing\"
            ),
            ""
        );

        // 7. Partial segment name mismatch does NOT wrongly strip AutoPathing2
        assert_eq!(
            strip_pathing_root(r"D:\foo\AutoPathing2\bar", r"D:\foo\AutoPathing"),
            "D:/foo/AutoPathing2/bar"
        );
    }

    #[test]
    fn split_relative_pathing_folder_and_name_normalizes_abs_and_rel_paths() {
        let root = r"D:\bgiprro\bettergi-rs\User\AutoPathing";
        assert_eq!(
            split_relative_pathing_folder_and_name(
                r"D:\bgiprro\bettergi-rs\User\AutoPathing\地方特产\至冬\妖精绿艾\01.json",
                root
            ),
            ("地方特产/至冬/妖精绿艾".to_string(), "01.json".to_string())
        );
        assert_eq!(
            split_relative_pathing_folder_and_name(
                r"D:\bgiprro\bettergi-rs\User\AutoPathing\01.json",
                root
            ),
            (String::new(), "01.json".to_string())
        );
        assert_eq!(
            split_relative_pathing_folder_and_name("蒙德/铁矿/route1.json", root),
            ("蒙德/铁矿".to_string(), "route1.json".to_string())
        );
        assert_eq!(
            split_relative_pathing_folder_and_name(r"璃月\水晶\route2.json", root),
            ("璃月/水晶".to_string(), "route2.json".to_string())
        );
        assert_eq!(
            split_relative_pathing_folder_and_name("bare_route.json", root),
            (String::new(), "bare_route.json".to_string())
        );
    }
}
