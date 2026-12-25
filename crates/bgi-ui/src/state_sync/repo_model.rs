use std::any::Any;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{RepoEntrySummary, UiSnapshot};
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString};

use crate::{AppWindow, RepoStore, RepoTreeRow, UiState};
use super::{
    format_compact_timestamp, format_js_display_and_desc, format_repo_description,
    format_repo_display_name, format_repo_version, matches_all_tokens_lower, repo_category_label,
    repo_matches_category, ProjectKind,
};

#[derive(Default)]
struct RepoTreeNode {
    subdirs: BTreeMap<String, RepoTreeNode>,
    leaves: Vec<usize>,
    total_leaves: usize,
    subscribed_leaves: usize,
}

impl RepoTreeNode {
    fn insert_leaf(&mut self, folder_parts: &[&str], entry_idx: usize, subscribed: bool) {
        self.total_leaves += 1;
        if subscribed {
            self.subscribed_leaves += 1;
        }
        if let Some((first, rest)) = folder_parts.split_first() {
            self.subdirs
                .entry((*first).to_string())
                .or_default()
                .insert_leaf(rest, entry_idx, subscribed);
        } else {
            self.leaves.push(entry_idx);
        }
    }
}

#[derive(Clone, Debug)]
enum RepoFlatItem {
    Dir {
        depth: i32,
        expanded: bool,
        child_count: usize,
        subscribed_count: usize,
        path_key: String,
        name: String,
    },
    Leaf {
        depth: i32,
        entry_idx: usize,
    },
}

fn repo_category_group(raw: &str) -> (u8, &'static str, String) {
    match ProjectKind::parse(raw) {
        ProjectKind::Pathing => (0, "cat:pathing", "地图追踪".to_string()),
        ProjectKind::Javascript => (1, "cat:js", "自动化脚本".to_string()),
        ProjectKind::Combat => (2, "cat:combat", "战斗策略".to_string()),
        ProjectKind::Tcg => (3, "cat:tcg", "七圣召唤".to_string()),
        _ => (4, "cat:other", repo_category_label(raw).to_string()),
    }
}

pub(crate) fn repo_entry_matches_dir_key(
    e: &RepoEntrySummary,
    cat_filter: i32,
    dir_key: &str,
) -> bool {
    if !repo_matches_category(e, cat_filter) {
        return false;
    }
    let norm_folder = e.parent_folder.replace('\\', "/");
    if let Some(rest) = dir_key.strip_prefix("cat:") {
        let (_, e_cat_key, _) = repo_category_group(e.category.as_str());
        let (target_cat_slug, sub) = match rest.split_once('/') {
            Some((c, s)) => (c, Some(s)),
            None => (rest, None),
        };
        if format!("cat:{target_cat_slug}") != e_cat_key {
            return false;
        }
        match sub {
            None => true,
            Some(sub_dir) => {
                norm_folder == sub_dir || norm_folder.starts_with(&format!("{sub_dir}/"))
            }
        }
    } else {
        norm_folder == dir_key || norm_folder.starts_with(&format!("{dir_key}/"))
    }
}

fn build_repo_flat_items(
    entries: &[RepoEntrySummary],
    indices: &[usize],
    cat_filter: i32,
    expanded_dirs: &HashSet<String>,
    auto_expand: bool,
) -> Vec<RepoFlatItem> {
    fn flatten(
        node: &RepoTreeNode,
        prefix: &str,
        depth: i32,
        expanded_dirs: &HashSet<String>,
        auto_expand: bool,
        out: &mut Vec<RepoFlatItem>,
    ) {
        for (dir_name, child) in &node.subdirs {
            let path_key = if prefix.is_empty() {
                dir_name.clone()
            } else {
                format!("{prefix}/{dir_name}")
            };
            let expanded = auto_expand || expanded_dirs.contains(&path_key);
            out.push(RepoFlatItem::Dir {
                depth,
                expanded,
                child_count: child.total_leaves,
                subscribed_count: child.subscribed_leaves,
                path_key: path_key.clone(),
                name: dir_name.clone(),
            });
            if expanded {
                flatten(child, &path_key, depth + 1, expanded_dirs, auto_expand, out);
            }
        }
        for &entry_idx in &node.leaves {
            out.push(RepoFlatItem::Leaf { depth, entry_idx });
        }
    }

    let group_by_category = !matches!(cat_filter, 1..=4);
    if group_by_category {
        let mut cat_buckets: BTreeMap<(u8, String, String), RepoTreeNode> = BTreeMap::new();
        for &idx in indices {
            if let Some(e) = entries.get(idx) {
                let (order, key, label) = repo_category_group(e.category.as_str());
                let parts: Vec<&str> = e
                    .parent_folder
                    .split(['/', '\\'])
                    .filter(|s| !s.is_empty())
                    .collect();
                cat_buckets
                    .entry((order, key.to_string(), label))
                    .or_default()
                    .insert_leaf(&parts, idx, e.subscribed);
            }
        }
        let mut out = Vec::with_capacity(cat_buckets.len());
        for ((_, cat_key, cat_label), node) in cat_buckets {
            let expanded = auto_expand || expanded_dirs.contains(&cat_key);
            out.push(RepoFlatItem::Dir {
                depth: 0,
                expanded,
                child_count: node.total_leaves,
                subscribed_count: node.subscribed_leaves,
                path_key: cat_key.clone(),
                name: cat_label,
            });
            if expanded {
                flatten(&node, &cat_key, 1, expanded_dirs, auto_expand, &mut out);
            }
        }
        return out;
    }

    let mut root = RepoTreeNode::default();
    for &idx in indices {
        if let Some(e) = entries.get(idx) {
            let parts: Vec<&str> = e
                .parent_folder
                .split(['/', '\\'])
                .filter(|s| !s.is_empty())
                .collect();
            root.insert_leaf(&parts, idx, e.subscribed);
        }
    }

    let mut out = Vec::with_capacity(root.subdirs.len() + root.leaves.len());
    flatten(&root, "", 0, expanded_dirs, auto_expand, &mut out);
    out
}

struct RepoModelInner {
    snapshot: Arc<UiSnapshot>,
    rows: Vec<RepoFlatItem>,
    pending_paths: HashSet<String>,
    selected_paths: HashSet<String>,
}

pub(crate) struct RepoFilteredModel {
    inner: RefCell<RepoModelInner>,
    notify: ModelNotify,
}

impl RepoFilteredModel {
    fn update_in_place(
        &self,
        snapshot: Arc<UiSnapshot>,
        pending_paths: HashSet<String>,
        selected_paths: HashSet<String>,
        notify_rows_only: bool,
    ) {
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            crate::callbacks::warn_reentrant_borrow("repo_model.update_in_place");
            return;
        };
        let old_pending = std::mem::replace(&mut inner.pending_paths, pending_paths);
        let old_selected = std::mem::replace(&mut inner.selected_paths, selected_paths);
        inner.snapshot = snapshot;
        if notify_rows_only {
            let mut changed_rows = Vec::new();
            for (row, item) in inner.rows.iter().enumerate() {
                if let RepoFlatItem::Leaf { entry_idx, .. } = item
                    && let Some(e) = inner.snapshot.repo_catalog.entries.get(*entry_idx)
                    && (old_pending.contains(&e.rel_path) != inner.pending_paths.contains(&e.rel_path)
                        || old_selected.contains(&e.rel_path)
                            != inner.selected_paths.contains(&e.rel_path))
                {
                    changed_rows.push(row);
                }
            }
            drop(inner);
            for row in changed_rows {
                self.notify.row_changed(row);
            }
        } else {
            drop(inner);
            self.notify.reset();
        }
    }

    fn replace_contents(
        &self,
        snapshot: Arc<UiSnapshot>,
        rows: Vec<RepoFlatItem>,
        pending_paths: HashSet<String>,
        selected_paths: HashSet<String>,
    ) {
        {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                crate::callbacks::warn_reentrant_borrow("repo_model.replace_contents");
                return;
            };
            inner.snapshot = snapshot;
            inner.rows = rows;
            inner.pending_paths = pending_paths;
            inner.selected_paths = selected_paths;
        }
        self.notify.reset();
    }
}

impl Model for RepoFilteredModel {
    type Data = RepoTreeRow;

    fn row_count(&self) -> usize {
        let Ok(inner) = self.inner.try_borrow() else {
            crate::callbacks::warn_reentrant_borrow("repo_model.row_count");
            return 0;
        };
        inner.rows.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let Ok(inner) = self.inner.try_borrow() else {
            crate::callbacks::warn_reentrant_borrow("repo_model.row_data");
            return None;
        };
        match inner.rows.get(row)? {
            RepoFlatItem::Dir {
                depth,
                expanded,
                child_count,
                subscribed_count,
                path_key,
                name,
            } => Some(RepoTreeRow {
                is_dir: true,
                depth: *depth,
                expanded: *expanded,
                child_count: *child_count as i32,
                subscribed_count: *subscribed_count as i32,
                path_key: SharedString::from(path_key.as_str()),
                rel_path: SharedString::new(),
                category: SharedString::new(),
                parent_folder: SharedString::new(),
                name: SharedString::from(name.as_str()),
                version: SharedString::new(),
                author: SharedString::new(),
                description: SharedString::new(),
                has_update: false,
                subscribed: false,
                pending: false,
                selected: false,
            }),
            RepoFlatItem::Leaf { depth, entry_idx } => {
                let e = inner.snapshot.repo_catalog.entries.get(*entry_idx)?;
                let mut meta_parts: Vec<String> = Vec::with_capacity(3);
                if !e.author.is_empty() {
                    meta_parts.push(e.author.clone());
                }
                if !e.last_updated.is_empty() {
                    meta_parts.push(format_compact_timestamp(e.last_updated.as_str()));
                }
                if !e.parent_folder.is_empty() {
                    meta_parts.push(e.parent_folder.clone());
                }
                let is_js = ProjectKind::parse(&e.category) == ProjectKind::Javascript;
                let (display_name, display_desc) = if is_js {
                    format_js_display_and_desc(
                        format_repo_display_name(e.name.as_str()),
                        e.description.as_str(),
                    )
                } else {
                    (
                        format_repo_display_name(e.name.as_str()).to_string(),
                        format_repo_description(e.description.as_str()),
                    )
                };
                Some(RepoTreeRow {
                    is_dir: false,
                    depth: *depth,
                    expanded: false,
                    child_count: 0,
                    subscribed_count: 0,
                    path_key: SharedString::from(e.rel_path.as_str()),
                    rel_path: SharedString::from(e.rel_path.as_str()),
                    category: SharedString::from(repo_category_label(e.category.as_str())),
                    parent_folder: SharedString::from(meta_parts.join("  ·  ")),
                    name: SharedString::from(display_name),
                    version: SharedString::from(format_repo_version(e.version.as_str())),
                    author: SharedString::from(e.author.as_str()),
                    description: SharedString::from(display_desc),
                    has_update: e.has_update,
                    subscribed: e.subscribed,
                    pending: inner.pending_paths.contains(&e.rel_path),
                    selected: inner.selected_paths.contains(&e.rel_path),
                })
            }
        }
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

pub(super) fn build_repo_search_index(entries: &[RepoEntrySummary]) -> Vec<String> {
    entries
        .iter()
        .map(|e| {
            let clean_desc = format_repo_description(e.description.as_str());
            let tags_joined = e.tags.join(" ");
            format!(
                "{}\t{}\t{}\t{}\t{}\t{}\t{}",
                e.name,
                e.author,
                clean_desc,
                e.rel_path,
                e.parent_folder,
                repo_category_label(e.category.as_str()),
                tags_joined
            )
            .to_lowercase()
        })
        .collect()
}

pub(super) fn repo_matches_status(e: &RepoEntrySummary, status: i32) -> bool {
    match status {
        1 => e.subscribed,
        2 => !e.subscribed,
        3 => e.has_update,
        _ => true,
    }
}

pub(super) fn filter_repo_indices(
    entries: &[RepoEntrySummary],
    search_index: &[String],
    cat: i32,
    status: i32,
    query_lower: &str,
) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            if !repo_matches_category(e, cat) || !repo_matches_status(e, status) {
                return None;
            }
            if !query_lower.is_empty()
                && !search_index
                    .get(idx)
                    .is_some_and(|hay| matches_all_tokens_lower(hay, query_lower))
            {
                return None;
            }
            Some(idx)
        })
        .collect()
}

pub(super) fn should_compute_alt_matches(shown: usize, query: &str, has_filter: bool) -> bool {
    shown == 0 && !query.is_empty() && has_filter
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoEntriesMeta {
    pub entries_rev: u64,
    pub entries_len: usize,
    pub repo_time: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoSubMeta {
    pub sub_rev: u64,
    pub subscribed_len: usize,
    pub updatable_count: usize,
    pub sub_xor: u64,
    pub sub_sum: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RepoFilterKey {
    pub data_version: u64,
    pub sub_version: u64,
    pub pending_version: u64,
    pub selection_version: u64,
    pub expand_version: u64,
    pub category: i32,
    pub status: i32,
    pub query: String,
}

pub(super) fn is_only_pending_changed(
    force: bool,
    prev_key: Option<&RepoFilterKey>,
    new_key: &RepoFilterKey,
) -> bool {
    !force
        && prev_key.is_some_and(|prev_k| {
            prev_k.data_version == new_key.data_version
                && prev_k.sub_version == new_key.sub_version
                && prev_k.expand_version == new_key.expand_version
                && prev_k.category == new_key.category
                && prev_k.status == new_key.status
                && prev_k.query == new_key.query
        })
}

pub(crate) fn sync_repo_entries_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    force: bool,
) {
    let entries_meta = RepoEntriesMeta {
        entries_rev: snap.repo_catalog.entries_rev,
        entries_len: snap.repo_catalog.entries.len(),
        repo_time: snap.repo_catalog.repo_time.clone(),
    };
    let entries_changed = st.repo_entries_meta.as_ref() != Some(&entries_meta)
        || st.repo_search_index.len() != snap.repo_catalog.entries.len();
    if entries_changed {
        st.repo_entries_meta = Some(entries_meta);
        st.repo_data_version = st.repo_data_version.wrapping_add(1);
        st.repo_search_index = build_repo_search_index(&snap.repo_catalog.entries);
        let valid: HashSet<&str> = snap
            .repo_catalog
            .entries
            .iter()
            .map(|e| e.rel_path.as_str())
            .collect();
        let before = st.selected_repo_paths.len();
        st.selected_repo_paths.retain(|p| valid.contains(p.as_str()));
        if st.selected_repo_paths.len() != before {
            st.repo_selection_version = st.repo_selection_version.wrapping_add(1);
        }
    }

    let (sub_xor, sub_sum) = if snap.repo_catalog.sub_rev != 0 {
        (0u64, 0u64)
    } else {
        let mut xor = 0u64;
        let mut sum = 0u64;
        for p in snap.repo_catalog.subscribed_paths.iter() {
            let mut h = DefaultHasher::new();
            p.hash(&mut h);
            let hv = h.finish();
            xor ^= hv;
            sum = sum.wrapping_add(hv);
        }
        (xor, sum)
    };
    let sub_meta = RepoSubMeta {
        sub_rev: snap.repo_catalog.sub_rev,
        subscribed_len: snap.repo_catalog.subscribed_paths.len(),
        updatable_count: snap.repo_catalog.updatable_count,
        sub_xor,
        sub_sum,
    };
    if st.repo_sub_meta.as_ref() != Some(&sub_meta) {
        st.repo_sub_meta = Some(sub_meta);
        st.repo_sub_version = st.repo_sub_version.wrapping_add(1);
    }

    let cat = w.global::<RepoStore>().get_repo_category_filter();
    let status = w.global::<RepoStore>().get_repo_status_filter();
    let query = if !force && st.repo_filter_due_at.is_some() {
        st.last_repo_key
            .as_ref()
            .map(|k| k.query.clone())
            .unwrap_or_default()
    } else {
        w.global::<RepoStore>().get_repo_search_text().to_lowercase()
    };

    w.global::<RepoStore>()
        .set_repo_selected_count(st.selected_repo_paths.len() as i32);

    let key = RepoFilterKey {
        data_version: st.repo_data_version,
        sub_version: st.repo_sub_version,
        pending_version: st.repo_pending_version,
        selection_version: st.repo_selection_version,
        expand_version: st.repo_expand_version,
        category: cat,
        status,
        query: query.clone(),
    };
    if !force && st.last_repo_key.as_ref() == Some(&key) {
        return;
    }

    let only_pending_changed = is_only_pending_changed(force, st.last_repo_key.as_ref(), &key);
    st.last_repo_key = Some(key);
    if only_pending_changed
        && let Some(model) = &st.repo_model
    {
        model.update_in_place(
            Arc::clone(snap),
            st.pending_repo_paths.clone(),
            st.selected_repo_paths.clone(),
            true,
        );
        return;
    }

    let indices = filter_repo_indices(
        &snap.repo_catalog.entries,
        &st.repo_search_index,
        cat,
        status,
        &query,
    );
    let shown = indices.len();
    let alt_matches = if should_compute_alt_matches(shown, &query, cat != 0 || status != 0) {
        st.repo_search_index
            .iter()
            .filter(|hay| matches_all_tokens_lower(hay, &query))
            .count()
    } else {
        0
    };
    let rows = build_repo_flat_items(
        &snap.repo_catalog.entries,
        &indices,
        cat,
        &st.expanded_repo_dirs,
        !query.is_empty(),
    );

    w.global::<RepoStore>()
        .set_repo_alt_match_count(alt_matches as i32);
    w.global::<RepoStore>().set_repo_count_text(SharedString::from(format!(
        "共 {} / {} 项",
        shown,
        snap.repo_catalog.entries.len()
    )));
    if let Some(model) = &st.repo_model {
        model.replace_contents(
            Arc::clone(snap),
            rows,
            st.pending_repo_paths.clone(),
            st.selected_repo_paths.clone(),
        );
    } else {
        let model = Rc::new(RepoFilteredModel {
            inner: RefCell::new(RepoModelInner {
                snapshot: Arc::clone(snap),
                rows,
                pending_paths: st.pending_repo_paths.clone(),
                selected_paths: st.selected_repo_paths.clone(),
            }),
            notify: ModelNotify::default(),
        });
        st.repo_model = Some(Rc::clone(&model));
        w.global::<RepoStore>().set_repo_entries(ModelRc::from(model));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_entry(
        rel_path: &str,
        category: &str,
        parent_folder: &str,
        name: &str,
        description: &str,
        subscribed: bool,
        has_update: bool,
        tags: &[&str],
    ) -> RepoEntrySummary {
        RepoEntrySummary {
            rel_path: rel_path.to_string(),
            category: category.to_string(),
            parent_folder: parent_folder.to_string(),
            name: name.to_string(),
            is_dir: ProjectKind::parse(category) == ProjectKind::Javascript,
            version: "1.0.0".to_string(),
            author: "Alice".to_string(),
            description: description.to_string(),
            tags: tags.iter().map(|t| (*t).to_string()).collect(),
            last_updated: "20261222180000".to_string(),
            has_update,
            subscribed,
        }
    }

    fn sample_snapshot() -> Arc<UiSnapshot> {
        let mut snap = UiSnapshot::default();
        snap.repo_catalog.entries = Arc::new(vec![
            mk_entry(
                "pathing/蒙德/采集/清心.json",
                "Pathing",
                "蒙德/采集",
                "清心.json",
                "蒙德采集路线",
                true,
                false,
                &["采集", "日常"],
            ),
            mk_entry(
                "js/AutoDomain",
                "JS",
                "",
                "AutoDomain",
                "自动秘境~|~AutoDomain&&&支持浓缩树脂",
                true,
                true,
                &["Resin", "秘境"],
            ),
            mk_entry(
                "combat/neuvillette.txt",
                "Combat",
                "",
                "neuvillette.txt",
                "那维莱特单通策略",
                false,
                false,
                &["combat"],
            ),
            mk_entry(
                "tcg/惊喜牌组/ayaka.json",
                "Tcg",
                "惊喜牌组",
                "ayaka.json",
                "神里永冻卡组",
                false,
                true,
                &["tcg"],
            ),
        ]);
        Arc::new(snap)
    }

    #[test]
    fn filters_by_category_status_and_keywords() {
        let snap = sample_snapshot();
        let idx = build_repo_search_index(&snap.repo_catalog.entries);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, ""), vec![0, 1, 2, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 1, 0, ""), vec![0]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 2, 0, ""), vec![1]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 3, 0, ""), vec![2]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 4, 0, ""), vec![3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 1, ""), vec![0, 1]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 2, ""), vec![2, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 3, ""), vec![1, 3]);
        assert_eq!(
            filter_repo_indices(
                &snap.repo_catalog.entries,
                &idx,
                0,
                0,
                &"AutoDomain 自动化脚本 resin".to_lowercase()
            ),
            vec![1]
        );
    }

    #[test]
    fn repo_tree_groups_by_category_in_all_view_and_flattens_in_single_category() {
        let snap = sample_snapshot();
        let entries = &snap.repo_catalog.entries;
        let all = vec![0, 1, 2, 3];

        // 1. All-categories view (cat=0), default collapsed:
        //    4 top-level category dirs (地图追踪, 自动化脚本, 战斗策略, 七圣召唤), NO root leaves!
        let collapsed = build_repo_flat_items(entries, &all, 0, &HashSet::new(), false);
        assert_eq!(collapsed.len(), 4);
        assert!(matches!(&collapsed[0], RepoFlatItem::Dir { name, path_key, depth: 0, expanded: false, child_count: 1, subscribed_count: 1 } if name == "地图追踪" && path_key == "cat:pathing"));
        assert!(matches!(&collapsed[1], RepoFlatItem::Dir { name, path_key, depth: 0, expanded: false, child_count: 1, subscribed_count: 1 } if name == "自动化脚本" && path_key == "cat:js"));
        assert!(matches!(&collapsed[2], RepoFlatItem::Dir { name, path_key, depth: 0, expanded: false, child_count: 1, subscribed_count: 0 } if name == "战斗策略" && path_key == "cat:combat"));
        assert!(matches!(&collapsed[3], RepoFlatItem::Dir { name, path_key, depth: 0, expanded: false, child_count: 1, subscribed_count: 0 } if name == "七圣召唤" && path_key == "cat:tcg"));

        // 2. All-categories view, expand 地图追踪 & 自动化脚本 & 战斗策略:
        //    JS & Combat appear as depth-1 leaves inside their category folders; Pathing shows 蒙德 at depth 1
        let mut exp = HashSet::new();
        exp.insert("cat:pathing".to_string());
        exp.insert("cat:js".to_string());
        exp.insert("cat:combat".to_string());
        let step1 = build_repo_flat_items(entries, &all, 0, &exp, false);
        assert_eq!(step1.len(), 7);
        assert!(matches!(&step1[1], RepoFlatItem::Dir { name, path_key, depth: 1, expanded: false, subscribed_count: 1, .. } if name == "蒙德" && path_key == "cat:pathing/蒙德"));
        assert!(matches!(&step1[2], RepoFlatItem::Dir { name, depth: 0, expanded: true, .. } if name == "自动化脚本"));
        assert!(matches!(&step1[3], RepoFlatItem::Leaf { depth: 1, entry_idx: 1 }));
        assert!(matches!(&step1[4], RepoFlatItem::Dir { name, depth: 0, expanded: true, .. } if name == "战斗策略"));
        assert!(matches!(&step1[5], RepoFlatItem::Leaf { depth: 1, entry_idx: 2 }));

        // 3. Single-category view (cat=1 Pathing): starts directly at 蒙德 (no redundant 地图追踪 wrapper)
        let pathing_only = build_repo_flat_items(entries, &[0], 1, &HashSet::new(), false);
        assert_eq!(pathing_only.len(), 1);
        assert!(matches!(&pathing_only[0], RepoFlatItem::Dir { name, path_key, depth: 0, expanded: false, subscribed_count: 1, .. } if name == "蒙德" && path_key == "蒙德"));

        // 4. Single-category view (cat=2 JS): renders flat depth-0 leaves directly
        let js_only = build_repo_flat_items(entries, &[1], 2, &HashSet::new(), false);
        assert_eq!(js_only.len(), 1);
        assert!(matches!(&js_only[0], RepoFlatItem::Leaf { depth: 0, entry_idx: 1 }));

        // 5. Auto-expand on search reveals category + nested subdirs + leaf (depth 3 in cat=0)
        let searched = build_repo_flat_items(entries, &[0], 0, &HashSet::new(), true);
        assert_eq!(searched.len(), 4);
        assert!(matches!(&searched[0], RepoFlatItem::Dir { path_key, depth: 0, expanded: true, .. } if path_key == "cat:pathing"));
        assert!(matches!(&searched[1], RepoFlatItem::Dir { path_key, depth: 1, expanded: true, .. } if path_key == "cat:pathing/蒙德"));
        assert!(matches!(&searched[2], RepoFlatItem::Dir { path_key, depth: 2, expanded: true, .. } if path_key == "cat:pathing/蒙德/采集"));
        assert!(matches!(&searched[3], RepoFlatItem::Leaf { depth: 3, entry_idx: 0 }));

        // 6. Status filter multi-category view (cat=5 已订阅) also groups by category
        let subscribed_view = build_repo_flat_items(entries, &[0, 1], 5, &HashSet::new(), false);
        assert_eq!(subscribed_view.len(), 2);
        assert!(matches!(&subscribed_view[0], RepoFlatItem::Dir { path_key, depth: 0, .. } if path_key == "cat:pathing"));
        assert!(matches!(&subscribed_view[1], RepoFlatItem::Dir { path_key, depth: 0, .. } if path_key == "cat:js"));

        // 7. repo_entry_matches_dir_key scopes accurately across cat:* and plain subdir keys
        assert!(repo_entry_matches_dir_key(&entries[1], 0, "cat:js"));
        assert!(!repo_entry_matches_dir_key(&entries[2], 0, "cat:js"));
        assert!(repo_entry_matches_dir_key(&entries[0], 0, "cat:pathing/蒙德"));
        assert!(!repo_entry_matches_dir_key(&entries[3], 0, "cat:pathing/蒙德"));
        assert!(repo_entry_matches_dir_key(&entries[0], 1, "蒙德"));
        assert!(!repo_entry_matches_dir_key(&entries[1], 2, "蒙德"));
    }

    #[test]
    fn repo_filtered_model_handles_pending_and_selection_in_place() {
        let snap = sample_snapshot();
        let rows = build_repo_flat_items(&snap.repo_catalog.entries, &[1], 2, &HashSet::new(), false);
        let model = RepoFilteredModel {
            inner: RefCell::new(RepoModelInner {
                snapshot: Arc::clone(&snap),
                rows,
                pending_paths: HashSet::new(),
                selected_paths: HashSet::new(),
            }),
            notify: ModelNotify::default(),
        };
        assert_eq!(model.row_count(), 1);
        let row = model.row_data(0).unwrap();
        assert!(!row.is_dir);
        assert_eq!(row.name.as_str(), "自动秘境");
        assert!(!row.pending);
        assert!(!row.selected);

        let mut pending = HashSet::new();
        pending.insert("js/AutoDomain".to_string());
        let mut selected = HashSet::new();
        selected.insert("js/AutoDomain".to_string());
        model.update_in_place(Arc::clone(&snap), pending, selected, true);
        let updated = model.row_data(0).unwrap();
        assert!(updated.pending);
        assert!(updated.selected);
    }

    #[test]
    fn is_only_pending_changed_detects_deltas() {
        let base = RepoFilterKey {
            data_version: 1,
            sub_version: 2,
            pending_version: 10,
            selection_version: 0,
            expand_version: 0,
            category: 0,
            status: 0,
            query: "abc".to_string(),
        };
        let pending_only = RepoFilterKey { pending_version: 11, ..base.clone() };
        let expand_changed = RepoFilterKey { expand_version: 1, ..pending_only.clone() };
        assert!(is_only_pending_changed(false, Some(&base), &pending_only));
        assert!(!is_only_pending_changed(false, Some(&base), &expand_changed));
        assert!(!is_only_pending_changed(true, Some(&base), &pending_only));
    }
}
