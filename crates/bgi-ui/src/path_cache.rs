#[allow(unused_imports)]
use crate::*;

#[derive(Debug, Clone)]
pub(crate) struct IndexedPathEntry {
    pub(crate) folder: String,
    pub(crate) file_name: String,
    search_lower: String,
}

#[derive(Debug, Clone)]
pub(crate) struct PathFolderNode {
    pub(crate) name: String,
    pub(crate) full_path: String,
    pub(crate) total_count: usize,
    pub(crate) children: Vec<PathFolderNode>,
}

#[derive(Debug, Clone)]
pub(crate) struct PickerFolderOption {
    pub(crate) full_path: String,
    pub(crate) label: String,
}

#[derive(Debug, Default)]
pub(crate) struct PathingUiCache {
    last_snapshot_ptr: usize,
    last_fingerprint: (usize, u64),
    revision: u64,
    pub(crate) entries: Vec<IndexedPathEntry>,
    pub(crate) tree_roots: Vec<PathFolderNode>,
    pub(crate) root_direct_count: usize,
    pub(crate) folder_count: usize,
    pub(crate) picker_folder_options: Vec<PickerFolderOption>,
    main_filter_revision: u64,
    main_filter_text: String,
    main_filter_folder: String,
    main_filter_direct_only: bool,
    pub(crate) main_filtered: Vec<usize>,
    picker_filter_revision: u64,
    picker_filter_text: String,
    picker_filter_folder: String,
    pub(crate) picker_filtered: Vec<usize>,
}

pub(crate) fn relative_pathing_path(file_path: &str, base_dir: &str) -> String {
    let norm_file = file_path.replace('\\', "/");
    let norm_base = base_dir.replace('\\', "/");
    let trimmed_base = norm_base.trim_end_matches('/');
    if !trimmed_base.is_empty()
        && norm_file.len() > trimmed_base.len()
        && norm_file.as_bytes()[trimmed_base.len()] == b'/'
        && norm_file[..trimmed_base.len()].eq_ignore_ascii_case(trimmed_base)
    {
        return norm_file[trimmed_base.len() + 1..].to_string();
    }
    norm_file
}

pub(crate) fn split_pathing_folder_and_name(file_path: &str) -> (String, String) {
    let normalized = file_path.replace('\\', "/");
    let trimmed = normalized.trim_matches('/');
    match trimmed.rsplit_once('/') {
        Some((folder, name)) => (folder.to_string(), name.to_string()),
        None => (String::new(), trimmed.to_string()),
    }
}

pub(crate) fn paths_fingerprint(paths: &[PathSummary], base_dir: &str) -> (usize, u64) {
    let mut hash: u64 = 0xcbf29ce484222325;
    for &b in base_dir.as_bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    for p in paths {
        for &b in p.file_path.as_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash ^= (p.waypoint_count as u64).wrapping_mul(0x9e3779b97f4a7c15);
        hash = hash.rotate_left(7);
    }
    (paths.len(), hash)
}

pub(crate) fn folder_matches_filter(entry_folder: &str, filter: &str, direct_only: bool) -> bool {
    if filter.is_empty() {
        return true;
    }
    if filter == "__ROOT__" {
        return entry_folder.is_empty();
    }
    if direct_only {
        return entry_folder == filter;
    }
    entry_folder == filter
        || (entry_folder.starts_with(filter) && entry_folder.as_bytes().get(filter.len()) == Some(&b'/'))
}

#[derive(Default)]
struct TempFolderNode {
    pub(crate) direct_count: usize,
    children: BTreeMap<String, TempFolderNode>,
}

fn finalize_folder_nodes(
    map: BTreeMap<String, TempFolderNode>,
    prefix: &str,
    depth: usize,
    folder_count: &mut usize,
    picker_options: &mut Vec<PickerFolderOption>,
) -> Vec<PathFolderNode> {
    let mut out = Vec::with_capacity(map.len());
    for (name, temp) in map {
        let full_path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        *folder_count += 1;
        let picker_idx = picker_options.len();
        picker_options.push(PickerFolderOption {
            full_path: full_path.clone(),
            label: String::new(),
        });
        let children = finalize_folder_nodes(
            temp.children,
            &full_path,
            depth + 1,
            folder_count,
            picker_options,
        );
        let children_sum: usize = children.iter().map(|c| c.total_count).sum();
        let total_count = temp.direct_count + children_sum;
        let indent = "  ".repeat(depth);
        picker_options[picker_idx].label = format!("{indent}{name} ({total_count})");
        out.push(PathFolderNode {
            name,
            full_path,
            total_count,
            children,
        });
    }
    out
}

fn insert_folder_segments(
    children: &mut BTreeMap<String, TempFolderNode>,
    mut segments: std::str::Split<'_, char>,
    count: usize,
) {
    while let Some(seg) = segments.next() {
        if seg.is_empty() {
            continue;
        }
        let child = children.entry(seg.to_string()).or_default();
        if segments.clone().all(|s| s.is_empty()) {
            child.direct_count += count;
        } else {
            insert_folder_segments(&mut child.children, segments, count);
        }
        return;
    }
}

pub(crate) fn build_path_folder_tree(
    entries: &[IndexedPathEntry],
) -> (Vec<PathFolderNode>, usize, usize, Vec<PickerFolderOption>) {
    let mut direct_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut root_direct_count = 0usize;
    for entry in entries {
        if entry.folder.is_empty() {
            root_direct_count += 1;
        } else {
            *direct_counts.entry(entry.folder.as_str()).or_insert(0) += 1;
        }
    }

    let mut root_map: BTreeMap<String, TempFolderNode> = BTreeMap::new();
    for (folder, count) in direct_counts {
        insert_folder_segments(&mut root_map, folder.split('/'), count);
    }

    let mut folder_count = 0usize;
    let mut picker_options = Vec::new();
    if root_direct_count > 0 {
        picker_options.push(PickerFolderOption {
            full_path: "__ROOT__".to_string(),
            label: format!("根目录 ({root_direct_count})"),
        });
    }
    let tree_roots = finalize_folder_nodes(
        root_map,
        "",
        0,
        &mut folder_count,
        &mut picker_options,
    );
    (tree_roots, root_direct_count, folder_count, picker_options)
}

impl PathingUiCache {
    pub(crate) fn sync(&mut self, snapshot: &Arc<UiSnapshot>) {
        let ptr = Arc::as_ptr(snapshot) as usize;
        if ptr == self.last_snapshot_ptr && self.revision > 0 {
            return;
        }
        let fp = paths_fingerprint(&snapshot.paths, &snapshot.config.pathing_dir);
        if fp == self.last_fingerprint && self.revision > 0 {
            self.last_snapshot_ptr = ptr;
            return;
        }

        self.last_snapshot_ptr = ptr;
        self.last_fingerprint = fp;
        self.revision = self.revision.wrapping_add(1).max(1);
        let base_dir = &snapshot.config.pathing_dir;
        self.entries = snapshot
            .paths
            .iter()
            .map(|p| {
                let rel = relative_pathing_path(&p.file_path, base_dir);
                let (folder, file_name) = split_pathing_folder_and_name(&rel);
                let mut search_lower =
                    String::with_capacity(p.name.len() + rel.len() + 1);
                search_lower.push_str(&p.name.to_ascii_lowercase());
                search_lower.push('\n');
                search_lower.push_str(&rel.to_ascii_lowercase());
                IndexedPathEntry {
                    folder,
                    file_name,
                    search_lower,
                }
            })
            .collect();
        let (tree_roots, root_direct_count, folder_count, picker_options) =
            build_path_folder_tree(&self.entries);
        self.tree_roots = tree_roots;
        self.root_direct_count = root_direct_count;
        self.folder_count = folder_count;
        self.picker_folder_options = picker_options;
        self.main_filter_revision = 0;
        self.picker_filter_revision = 0;
    }

    pub(crate) fn ensure_main_filtered(&mut self, filter: &str, folder: &str, direct_only: bool) {
        let filter_trim = filter.trim();
        if self.main_filter_revision == self.revision
            && self.main_filter_text == filter_trim
            && self.main_filter_folder == folder
            && self.main_filter_direct_only == direct_only
        {
            return;
        }
        self.main_filter_revision = self.revision;
        self.main_filter_text = filter_trim.to_string();
        self.main_filter_folder = folder.to_string();
        self.main_filter_direct_only = direct_only;
        let query = filter_trim.to_ascii_lowercase();
        self.main_filtered.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !folder_matches_filter(&entry.folder, folder, direct_only) {
                continue;
            }
            if !query.is_empty() && !entry.search_lower.contains(&query) {
                continue;
            }
            self.main_filtered.push(idx);
        }
    }

    pub(crate) fn ensure_picker_filtered(&mut self, filter: &str, folder: &str) {
        let filter_trim = filter.trim();
        if self.picker_filter_revision == self.revision
            && self.picker_filter_text == filter_trim
            && self.picker_filter_folder == folder
        {
            return;
        }
        self.picker_filter_revision = self.revision;
        self.picker_filter_text = filter_trim.to_string();
        self.picker_filter_folder = folder.to_string();
        let query = filter_trim.to_ascii_lowercase();
        self.picker_filtered.clear();
        for (idx, entry) in self.entries.iter().enumerate() {
            if !folder_matches_filter(&entry.folder, folder, false) {
                continue;
            }
            if !query.is_empty() && !entry.search_lower.contains(&query) {
                continue;
            }
            self.picker_filtered.push(idx);
        }
    }
}
