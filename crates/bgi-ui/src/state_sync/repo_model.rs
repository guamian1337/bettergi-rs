use std::any::Any;
use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{RepoEntrySummary, UiSnapshot};
use slint::{ComponentHandle, Model, ModelNotify, ModelRc, ModelTracker, SharedString, VecModel};

use crate::{AppWindow, RepoItem, RepoStore, UiState};
use super::{
    format_compact_timestamp, format_js_display_and_desc, format_repo_description,
    format_repo_display_name, format_repo_version, matches_all_tokens_lower, repo_category_label,
    repo_matches_category, repo_parent_group, ProjectKind,
};

struct RepoModelInner {
    snapshot: Arc<UiSnapshot>,
    indices: Vec<usize>,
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
            for (row, &idx) in inner.indices.iter().enumerate() {
                if let Some(e) = inner.snapshot.repo_catalog.entries.get(idx)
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
        indices: Vec<usize>,
        pending_paths: HashSet<String>,
        selected_paths: HashSet<String>,
    ) {
        {
            let Ok(mut inner) = self.inner.try_borrow_mut() else {
                crate::callbacks::warn_reentrant_borrow("repo_model.replace_contents");
                return;
            };
            inner.snapshot = snapshot;
            inner.indices = indices;
            inner.pending_paths = pending_paths;
            inner.selected_paths = selected_paths;
        }
        self.notify.reset();
    }
}

impl Model for RepoFilteredModel {
    type Data = RepoItem;

    fn row_count(&self) -> usize {
        let Ok(inner) = self.inner.try_borrow() else {
            crate::callbacks::warn_reentrant_borrow("repo_model.row_count");
            return 0;
        };
        inner.indices.len()
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let Ok(inner) = self.inner.try_borrow() else {
            crate::callbacks::warn_reentrant_borrow("repo_model.row_data");
            return None;
        };
        let idx = *inner.indices.get(row)?;
        let e = inner.snapshot.repo_catalog.entries.get(idx)?;
        let mut meta_parts: Vec<String> = Vec::with_capacity(3);
        if !e.author.is_empty() {
            meta_parts.push(format!("作者: {}", e.author));
        }
        if !e.last_updated.is_empty() {
            meta_parts.push(format!(
                "更新: {}",
                format_compact_timestamp(e.last_updated.as_str())
            ));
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
        Some(RepoItem {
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
    selected_group: Option<&str>,
    selected_folder: Option<&str>,
    query_lower: &str,
) -> Vec<usize> {
    entries
        .iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            if !repo_matches_category(e, cat) || !repo_matches_status(e, status) {
                return None;
            }
            if let Some(target_group) = selected_group
                && repo_parent_group(&e.parent_folder) != target_group
            {
                return None;
            }
            if let Some(target_dir) = selected_folder
                && e.parent_folder != target_dir
            {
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

pub(super) fn clamp_repo_group_idx(raw_idx: i32, group_count: usize) -> usize {
    if group_count >= 2 {
        raw_idx.clamp(0, group_count as i32) as usize
    } else {
        0
    }
}

pub(super) fn should_compute_alt_matches(shown: usize, query: &str, has_filter: bool) -> bool {
    shown == 0 && !query.is_empty() && has_filter
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RepoFoldersKey {
    pub(crate) data_version: u64,
    pub(crate) category: i32,
    pub(crate) group_idx: i32,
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
    pub category: i32,
    pub status: i32,
    pub group_idx: i32,
    pub folder_idx: i32,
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
                && prev_k.category == new_key.category
                && prev_k.status == new_key.status
                && prev_k.group_idx == new_key.group_idx
                && prev_k.folder_idx == new_key.folder_idx
                && prev_k.query == new_key.query
        })
}

pub(crate) fn sync_repo_entries_to_window(
    w: &AppWindow,
    st: &mut UiState,
    snap: &Arc<UiSnapshot>,
    force: bool,
) {
    // True O(1) entries check via entries_rev; decoupled from updating/updatable_count flips.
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

    // Separate O(1) subscription check via sub_rev (falls back to dual hash only for unversioned mock snapshots).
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

    // Rebuild sorted unique top-level group list when catalog version or category changes.
    let prev_folders_key = st.last_repo_folders_key;
    let prev_cat = prev_folders_key.map(|k| k.category);
    let prev_group_idx = prev_folders_key.map(|k| k.group_idx);
    let cat_changed = prev_cat.is_some() && prev_cat != Some(cat);
    let groups_need_rebuild = prev_folders_key
        .map(|k| (k.data_version, k.category))
        != Some((st.repo_data_version, cat));
    if groups_need_rebuild {
        if cat_changed {
            if w.global::<RepoStore>().get_repo_group_idx() != 0 {
                w.global::<RepoStore>().set_repo_group_idx(0);
            }
            if w.global::<RepoStore>().get_repo_folder_idx() != 0 {
                w.global::<RepoStore>().set_repo_folder_idx(0);
            }
        }
        let mut groups = BTreeSet::new();
        for e in snap.repo_catalog.entries.iter() {
            if repo_matches_category(e, cat) && !e.parent_folder.is_empty() {
                let g = repo_parent_group(&e.parent_folder);
                if !g.is_empty() {
                    groups.insert(g.to_string());
                }
            }
        }
        st.repo_groups_cache = groups.into_iter().collect();
        let mut group_opts = Vec::with_capacity(st.repo_groups_cache.len() + 1);
        group_opts.push(SharedString::from("全部大类"));
        for g in &st.repo_groups_cache {
            group_opts.push(SharedString::from(g.as_str()));
        }
        w.global::<RepoStore>().set_repo_group_options(ModelRc::from(Rc::new(VecModel::from(group_opts))));
    }

    let raw_group_idx = w.global::<RepoStore>().get_repo_group_idx();
    let clamped_group_idx = clamp_repo_group_idx(raw_group_idx, st.repo_groups_cache.len()) as i32;
    if clamped_group_idx != raw_group_idx {
        w.global::<RepoStore>().set_repo_group_idx(clamped_group_idx);
    }

    let selected_group = if clamped_group_idx > 0 && st.repo_groups_cache.len() >= 2 {
        st.repo_groups_cache
            .get((clamped_group_idx - 1) as usize)
            .map(String::as_str)
    } else {
        None
    };

    // Rebuild sorted unique folder list ONLY when catalog version, category, or group changes.
    let folders_key = RepoFoldersKey { data_version: st.repo_data_version, category: cat, group_idx: clamped_group_idx };
    if st.last_repo_folders_key != Some(folders_key) {
        st.last_repo_folders_key = Some(folders_key);
        if (cat_changed || (prev_group_idx.is_some() && prev_group_idx != Some(clamped_group_idx)))
            && w.global::<RepoStore>().get_repo_folder_idx() != 0
        {
            w.global::<RepoStore>().set_repo_folder_idx(0);
        }
        let mut folders = BTreeSet::new();
        for e in snap.repo_catalog.entries.iter() {
            if repo_matches_category(e, cat) && !e.parent_folder.is_empty() {
                if let Some(target_group) = selected_group
                    && repo_parent_group(&e.parent_folder) != target_group
                {
                    continue;
                }
                folders.insert(e.parent_folder.clone());
            }
        }
        st.repo_folders_cache = folders.into_iter().collect();
        let mut folder_opts = Vec::with_capacity(st.repo_folders_cache.len() + 1);
        folder_opts.push(SharedString::from("全部目录"));
        for f in &st.repo_folders_cache {
            let label = if let Some(target_group) = selected_group {
                f.strip_prefix(target_group)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .filter(|rest| !rest.is_empty())
                    .unwrap_or(f.as_str())
            } else {
                f.as_str()
            };
            folder_opts.push(SharedString::from(label));
        }
        w.global::<RepoStore>().set_repo_folder_options(ModelRc::from(Rc::new(VecModel::from(folder_opts))));
    }

    let folder_idx = w.global::<RepoStore>().get_repo_folder_idx();
    let clamped_folder_idx = folder_idx.clamp(0, st.repo_folders_cache.len() as i32);
    if clamped_folder_idx != folder_idx {
        w.global::<RepoStore>().set_repo_folder_idx(clamped_folder_idx);
    }

    // Preserve active search debounce on unrelated snapshot ticks.
    let query = if !force && st.repo_filter_due_at.is_some() {
        st.last_repo_key
            .as_ref()
            .map(|k| k.query.clone())
            .unwrap_or_default()
    } else {
        w.global::<RepoStore>().get_repo_search_text().to_lowercase()
    };

    let status = w.global::<RepoStore>().get_repo_status_filter();
    w.global::<RepoStore>()
        .set_repo_selected_count(st.selected_repo_paths.len() as i32);
    let key = RepoFilterKey {
        data_version: st.repo_data_version,
        sub_version: st.repo_sub_version,
        pending_version: st.repo_pending_version,
        selection_version: st.repo_selection_version,
        category: cat,
        status,
        group_idx: clamped_group_idx,
        folder_idx: clamped_folder_idx,
        query: query.clone(),
    };
    if !force && st.last_repo_key.as_ref() == Some(&key) {
        return;
    }

    // Fast path: if only pending_paths / selected_paths changed (same filter & entries & sub state),
    // mutate RepoFilteredModel in-place so ListView preserves exact scroll position!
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
    let selected_folder = if clamped_folder_idx > 0 {
        st.repo_folders_cache
            .get((clamped_folder_idx - 1) as usize)
            .map(String::as_str)
    } else {
        None
    };

    let indices = filter_repo_indices(
        &snap.repo_catalog.entries,
        &st.repo_search_index,
        cat,
        status,
        selected_group,
        selected_folder,
        &query,
    );
    let shown = indices.len();
    let alt_matches = if should_compute_alt_matches(
        shown,
        &query,
        cat != 0 || status != 0 || selected_group.is_some() || selected_folder.is_some(),
    ) {
        st.repo_search_index
            .iter()
            .filter(|hay| matches_all_tokens_lower(hay, &query))
            .count()
    } else {
        0
    };
    w.global::<RepoStore>().set_repo_alt_match_count(alt_matches as i32);
    w.global::<RepoStore>().set_repo_count_text(SharedString::from(format!(
        "共 {} / {} 项",
        shown,
        snap.repo_catalog.entries.len()
    )));
    if let Some(model) = &st.repo_model {
        model.replace_contents(
            Arc::clone(snap),
            indices,
            st.pending_repo_paths.clone(),
            st.selected_repo_paths.clone(),
        );
    } else {
        let model = Rc::new(RepoFilteredModel {
            inner: RefCell::new(RepoModelInner {
                snapshot: Arc::clone(snap),
                indices,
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
                "pathing/蒙德/清心.json",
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
                "效率/秘境",
                "AutoDomain",
                "自动秘境~|~AutoDomain&&&支持浓缩树脂",
                true,
                true,
                &["Resin", "秘境"],
            ),
            mk_entry(
                "combat/neuvillette.txt",
                "Combat",
                "战斗/水系",
                "neuvillette.txt",
                "那维莱特单通策略",
                false,
                false,
                &["combat"],
            ),
            mk_entry(
                "tcg/ayaka.json",
                "Tcg",
                "七圣/快攻",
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
    fn filters_by_category_subscribed_and_updatable() {
        let snap = sample_snapshot();
        let idx = build_repo_search_index(&snap.repo_catalog.entries);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, None, None, ""), vec![0, 1, 2, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 1, 0, None, None, ""), vec![0]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 2, 0, None, None, ""), vec![1]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 3, 0, None, None, ""), vec![2]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 4, 0, None, None, ""), vec![3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 5, 0, None, None, ""), vec![0, 1]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 6, 0, None, None, ""), vec![1, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 7, 0, None, None, ""), vec![2, 3]);
        // status filter: 0=全部, 1=已订阅, 2=未订阅, 3=可更新
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 1, None, None, ""), vec![0, 1]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 2, None, None, ""), vec![2, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 3, None, None, ""), vec![1, 3]);
        assert_eq!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 2, 3, None, None, ""), vec![1]);
    }

    #[test]
    fn filters_by_group_folder_and_keywords_case_insensitive_cjk_en() {
        let snap = sample_snapshot();
        let idx = build_repo_search_index(&snap.repo_catalog.entries);
        assert_eq!(
            filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, Some("效率"), None, ""),
            vec![1]
        );
        assert_eq!(
            filter_repo_indices(
                &snap.repo_catalog.entries,
                &idx,
                0,
                0,
                Some("蒙德"),
                Some("蒙德/采集"),
                ""
            ),
            vec![0]
        );
        // 大小写不敏感 + 中英文混合关键词 + 分类标签匹配
        assert_eq!(
            filter_repo_indices(
                &snap.repo_catalog.entries,
                &idx,
                0,
                0,
                None,
                None,
                &"AutoDomain 自动化脚本 resin".to_lowercase()
            ),
            vec![1]
        );
        assert_eq!(
            filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, None, None, "那维莱特"),
            vec![2]
        );
        assert!(filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, None, None, "无此条目").is_empty());
        // 空搜索重置为当前分类全部结果
        assert_eq!(
            filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, None, None, ""),
            vec![0, 1, 2, 3]
        );
    }

    #[test]
    fn repo_filtered_model_row_count_data_and_out_of_bounds() {
        let snap = sample_snapshot();
        let idx = build_repo_search_index(&snap.repo_catalog.entries);
        let indices = filter_repo_indices(&snap.repo_catalog.entries, &idx, 0, 0, None, None, "");
        let model = RepoFilteredModel {
            inner: RefCell::new(RepoModelInner {
                snapshot: Arc::clone(&snap),
                indices,
                pending_paths: HashSet::new(),
                selected_paths: HashSet::new(),
            }),
            notify: ModelNotify::default(),
        };
        assert_eq!(model.row_count(), 4);
        assert!(model.row_data(4).is_none());
        assert!(model.row_data(usize::MAX).is_none());

        let js_row = model.row_data(1).expect("JS entry should exist");
        assert_eq!(js_row.category.as_str(), "自动化脚本");
        assert_eq!(js_row.name.as_str(), "自动秘境");
        assert_eq!(js_row.description.as_str(), "AutoDomain · 支持浓缩树脂");
        assert_eq!(js_row.version.as_str(), "v1.0.0");
        assert!(!js_row.pending);
        assert!(!js_row.selected);
        assert!(js_row.subscribed);
        assert!(js_row.has_update);

        // 验证 update_in_place 与 replace_contents
        let mut pending = HashSet::new();
        pending.insert("js/AutoDomain".to_string());
        let mut selected = HashSet::new();
        selected.insert("js/AutoDomain".to_string());
        model.update_in_place(Arc::clone(&snap), pending, selected, true);
        assert!(model.row_data(1).unwrap().pending);
        assert!(model.row_data(1).unwrap().selected);

        let only_combat = filter_repo_indices(&snap.repo_catalog.entries, &idx, 3, 0, None, None, "");
        model.replace_contents(snap, only_combat, HashSet::new(), HashSet::new());
        assert_eq!(model.row_count(), 1);
        assert_eq!(model.row_data(0).unwrap().name.as_str(), "neuvillette");
        assert!(model.row_data(1).is_none());
    }

    #[test]
    fn clamp_repo_group_idx_handles_bounds_and_small_lists() {
        assert_eq!(clamp_repo_group_idx(0, 0), 0);
        assert_eq!(clamp_repo_group_idx(2, 0), 0);
        assert_eq!(clamp_repo_group_idx(1, 1), 0);
        assert_eq!(clamp_repo_group_idx(-1, 3), 0);
        assert_eq!(clamp_repo_group_idx(0, 3), 0);
        assert_eq!(clamp_repo_group_idx(2, 3), 2);
        assert_eq!(clamp_repo_group_idx(3, 3), 3);
        assert_eq!(clamp_repo_group_idx(9, 3), 3);
    }

    #[test]
    fn should_compute_alt_matches_requires_zero_shown_query_and_filter() {
        assert!(should_compute_alt_matches(0, "resin", true));
        assert!(!should_compute_alt_matches(1, "resin", true));
        assert!(!should_compute_alt_matches(0, "", true));
        assert!(!should_compute_alt_matches(0, "resin", false));
    }

    #[test]
    fn is_only_pending_changed_detects_pending_version_only_deltas() {
        let base = RepoFilterKey {
            data_version: 1,
            sub_version: 2,
            pending_version: 10,
            selection_version: 0,
            category: 0,
            status: 0,
            group_idx: 1,
            folder_idx: 2,
            query: "abc".to_string(),
        };
        let pending_only = RepoFilterKey { pending_version: 11, ..base.clone() };
        let data_changed = RepoFilterKey { data_version: 2, ..pending_only.clone() };
        let sub_changed = RepoFilterKey { sub_version: 3, ..pending_only.clone() };
        let cat_changed = RepoFilterKey { category: 1, ..pending_only.clone() };
        let group_changed = RepoFilterKey { group_idx: 2, ..pending_only.clone() };
        let folder_changed = RepoFilterKey { folder_idx: 3, ..pending_only.clone() };
        let query_changed = RepoFilterKey { query: "xyz".to_string(), ..pending_only.clone() };

        assert!(is_only_pending_changed(false, Some(&base), &pending_only));
        assert!(!is_only_pending_changed(true, Some(&base), &pending_only));
        assert!(!is_only_pending_changed(false, None, &pending_only));
        assert!(!is_only_pending_changed(false, Some(&base), &data_changed));
        assert!(!is_only_pending_changed(false, Some(&base), &sub_changed));
        assert!(!is_only_pending_changed(false, Some(&base), &cat_changed));
        assert!(!is_only_pending_changed(false, Some(&base), &group_changed));
        assert!(!is_only_pending_changed(false, Some(&base), &folder_changed));
        assert!(!is_only_pending_changed(false, Some(&base), &query_changed));
    }
}

