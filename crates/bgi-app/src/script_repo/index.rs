use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bgi_control::{RepoCatalogSnapshot, RepoEntrySummary, ScriptRepoConfig};
use serde_json::Value;

use super::{active_repo_dir, find_repo_json};

pub fn subscription_file_path(user_dir: &Path, repo_folder_name: &str) -> PathBuf {
    user_dir
        .join("Subscriptions")
        .join(format!("{repo_folder_name}.json"))
}

pub fn read_subscribed_paths(user_dir: &Path, repo_folder_name: &str) -> Vec<String> {
    let path = subscription_file_path(user_dir, repo_folder_name);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<String>>(&text).unwrap_or_default()
}

pub fn write_subscribed_paths(
    user_dir: &Path,
    repo_folder_name: &str,
    paths: &[String],
) -> Result<(), String> {
    let subs_dir = user_dir.join("Subscriptions");
    std::fs::create_dir_all(&subs_dir)
        .map_err(|e| format!("创建订阅目录失败 ({}): {e}", subs_dir.display()))?;
    let path = subscription_file_path(user_dir, repo_folder_name);
    if paths.is_empty() {
        if path.exists() {
            let _ = std::fs::remove_file(&path);
        }
        return Ok(());
    }
    let json = serde_json::to_string_pretty(paths).map_err(|e| e.to_string())?;
    std::fs::write(&path, json)
        .map_err(|e| format!("写入订阅文件失败 ({}): {e}", path.display()))
}

pub fn add_subscribed_paths(
    user_dir: &Path,
    repo_folder_name: &str,
    new_paths: &[String],
) -> Result<Vec<String>, String> {
    let mut set: BTreeSet<String> = read_subscribed_paths(user_dir, repo_folder_name)
        .into_iter()
        .map(|s| normalize_repo_rel_path(&s))
        .filter(|s| !s.is_empty())
        .collect();
    for p in new_paths {
        let norm = normalize_repo_rel_path(p);
        if !norm.is_empty() {
            set.insert(norm);
        }
    }
    let merged: Vec<String> = set.into_iter().collect();
    write_subscribed_paths(user_dir, repo_folder_name, &merged)?;
    Ok(merged)
}

/// 校验并归一化仓库相对路径，拒绝 `..`、盘符/冒号、NUL 字节及空路径。
pub fn safe_repo_rel_path(raw: &str) -> Option<String> {
    if raw.contains('\0') {
        return None;
    }
    let trimmed = raw.trim().replace('\\', "/");
    let trimmed = trimmed.trim_matches('/');
    if trimmed.is_empty() || trimmed.contains(':') {
        return None;
    }
    let mut parts = Vec::new();
    for seg in trimmed.split('/') {
        match seg {
            "" | "." => {}
            ".." => return None,
            _ => parts.push(seg),
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("/"))
    }
}

pub fn normalize_repo_rel_path(raw: &str) -> String {
    safe_repo_rel_path(raw).unwrap_or_default()
}

pub fn path_mapper_target_dir(user_dir: &Path, category: &str) -> Option<PathBuf> {
    match category.to_ascii_lowercase().as_str() {
        "pathing" => Some(user_dir.join("AutoPathing")),
        "js" => Some(user_dir.join("JsScript")),
        "combat" => Some(user_dir.join("AutoFight")),
        "tcg" => Some(user_dir.join("AutoGeniusInvokation")),
        _ => None,
    }
}

/// 对齐 C# `ScriptRepoUpdater.UpdateSubscribedScriptPaths`：
/// 校验本地存在性、归并被父路径覆盖的子路径，并在父节点所有直接子节点都订阅时自动提升父节点。
pub fn cleanup_subscribed_paths(
    user_dir: &Path,
    repo_dir: &Path,
    repo_folder_name: &str,
) -> Vec<String> {
    let all_paths: BTreeSet<String> = read_subscribed_paths(user_dir, repo_folder_name)
        .into_iter()
        .map(|p| normalize_repo_rel_path(&p))
        .filter(|p| !p.is_empty())
        .collect();

    let mut kept: BTreeSet<String> = BTreeSet::new();
    for path in all_paths {
        let Some((root, rest)) = path.split_once('/') else {
            continue;
        };
        let Some(base) = path_mapper_target_dir(user_dir, root) else {
            continue;
        };
        let local_target = base.join(rest);
        if !local_target.exists() {
            continue;
        }
        let covered = kept
            .iter()
            .any(|p| p == &path || path.starts_with(&format!("{p}/")));
        if !covered {
            kept.insert(path);
        }
    }

    // 父节点自动提升
    if let Some(repo_json_path) = load_effective_repo_json_path(repo_dir)
        && let Ok(text) = std::fs::read_to_string(repo_json_path)
        && let Ok(Value::Object(root_obj)) = serde_json::from_str::<Value>(&text)
        && let Some(Value::Array(indexes)) = root_obj.get("indexes")
    {
        let mut parent_child: BTreeMap<String, Vec<String>> = BTreeMap::new();
        fn collect_pc(
            nodes: &[Value],
            prefix: &str,
            map: &mut BTreeMap<String, Vec<String>>,
        ) {
            for n in nodes {
                let Some(obj) = n.as_object() else { continue };
                let Some(name) = obj.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if name.is_empty() {
                    continue;
                }
                let full = if prefix.is_empty() {
                    name.to_string()
                } else {
                    format!("{prefix}/{name}")
                };
                if !prefix.is_empty() {
                    map.entry(prefix.to_string()).or_default().push(full.clone());
                }
                if let Some(Value::Array(children)) = obj.get("children") {
                    collect_pc(children, &full, map);
                }
            }
        }
        collect_pc(indexes, "", &mut parent_child);

        loop {
            let mut added = false;
            for (parent, children) in &parent_child {
                if !children.is_empty()
                    && children.iter().all(|c| kept.contains(c))
                    && !kept.contains(parent)
                {
                    kept.insert(parent.clone());
                    added = true;
                }
            }
            if !added {
                break;
            }
        }
    }

    let result: Vec<String> = kept.into_iter().collect();
    let _ = write_subscribed_paths(user_dir, repo_folder_name, &result);
    result
}

pub fn load_effective_repo_json_path(repo_dir: &Path) -> Option<PathBuf> {
    let updated = repo_dir.join("repo_updated.json");
    if updated.is_file() {
        return Some(updated);
    }
    find_repo_json(repo_dir)
}

/// 计算两个 `repo.json` 目录结构重合度 (Overlap Coefficient: `intersection / min(|A|, |B|)`).
pub fn calculate_repo_overlap_ratio(old_content: &str, new_content: &str) -> f64 {
    let Ok(old_val) = serde_json::from_str::<Value>(old_content) else {
        return -1.0;
    };
    let Ok(new_val) = serde_json::from_str::<Value>(new_content) else {
        return -1.0;
    };

    fn collect_dirs(nodes: Option<&Vec<Value>>, prefix: &str, out: &mut BTreeSet<String>) {
        let Some(arr) = nodes else { return };
        for n in arr {
            let Some(obj) = n.as_object() else { continue };
            let Some(name) = obj.get("name").and_then(Value::as_str) else {
                continue;
            };
            if obj.get("type").and_then(Value::as_str) != Some("directory") {
                continue;
            }
            let full = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            out.insert(full.clone());
            collect_dirs(obj.get("children").and_then(Value::as_array), &full, out);
        }
    }

    let mut old_dirs = BTreeSet::new();
    let mut new_dirs = BTreeSet::new();
    collect_dirs(
        old_val.get("indexes").and_then(Value::as_array),
        "",
        &mut old_dirs,
    );
    collect_dirs(
        new_val.get("indexes").and_then(Value::as_array),
        "",
        &mut new_dirs,
    );

    if old_dirs.is_empty() && new_dirs.is_empty() {
        return 1.0;
    }
    if old_dirs.is_empty() || new_dirs.is_empty() {
        return 0.0;
    }
    let inter = old_dirs.intersection(&new_dirs).count();
    let min_len = old_dirs.len().min(new_dirs.len());
    inter as f64 / min_len as f64
}

fn is_truthy(val: Option<&Value>) -> bool {
    match val {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn mark_node_updates(new_node: &mut Value, old_nodes: &[Value]) -> bool {
    let Some(new_obj) = new_node.as_object_mut() else {
        return false;
    };
    let Some(new_name) = new_obj
        .get("name")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
    else {
        return false;
    };

    let old_obj = old_nodes
        .iter()
        .find_map(|n| n.as_object().filter(|o| o.get("name").and_then(Value::as_str) == Some(new_name.as_str())));

    let mut has_direct_update = false;
    let mut has_child_update = false;

    if let Some(old) = old_obj {
        if is_truthy(old.get("hasUpdate")) {
            new_obj.insert("hasUpdate".to_string(), Value::Bool(true));
            has_direct_update = true;
        }
        let old_time = old
            .get("lastUpdated")
            .and_then(Value::as_str)
            .unwrap_or("");
        let new_time = new_obj
            .get("lastUpdated")
            .and_then(Value::as_str)
            .unwrap_or("");
        if !new_time.is_empty() && new_time > old_time {
            new_obj.insert("hasUpdate".to_string(), Value::Bool(true));
            has_direct_update = true;
        }
    } else {
        new_obj.insert("hasUpdate".to_string(), Value::Bool(true));
        has_direct_update = true;
    }

    let old_children_owned: Vec<Value> = old_obj
        .and_then(|o| o.get("children"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if let Some(Value::Array(new_children)) = new_obj.get_mut("children") {
        let mut newest_child_time: Option<String> = None;
        for child in new_children.iter_mut() {
            if mark_node_updates(child, &old_children_owned) {
                has_child_update = true;
                let is_leaf = child
                    .get("children")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty);
                if is_leaf && is_truthy(child.get("hasUpdate")) {
                    has_direct_update = true;
                    if let Some(ct) = child.get("lastUpdated").and_then(Value::as_str) {
                        let take = newest_child_time
                            .as_deref()
                            .is_none_or(|prev| ct > prev);
                        if take {
                            newest_child_time = Some(ct.to_string());
                        }
                    }
                }
            }
        }
        if has_direct_update {
            new_obj.insert("hasUpdate".to_string(), Value::Bool(true));
        }
        if let Some(ct) = newest_child_time {
            let parent_time = new_obj
                .get("lastUpdated")
                .and_then(Value::as_str)
                .unwrap_or("");
            if ct.as_str() > parent_time {
                new_obj.insert("lastUpdated".to_string(), Value::String(ct));
            }
        }
    }

    has_direct_update || has_child_update
}

/// 对比新旧 `repo.json` 并生成带 `hasUpdate` 标记的新 JSON 内容。
pub fn add_update_markers(old_content: &str, new_content: &str) -> String {
    let Ok(old_val) = serde_json::from_str::<Value>(old_content) else {
        return new_content.to_string();
    };
    let Ok(mut new_val) = serde_json::from_str::<Value>(new_content) else {
        return new_content.to_string();
    };
    let old_indexes = old_val
        .get("indexes")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    if let Some(Value::Array(new_indexes)) = new_val.get_mut("indexes") {
        for item in new_indexes.iter_mut() {
            mark_node_updates(item, &old_indexes);
        }
    }
    serde_json::to_string_pretty(&new_val).unwrap_or_else(|_| new_content.to_string())
}

fn reset_has_update_flag(node: &mut Value) {
    if let Some(obj) = node.as_object_mut() {
        if is_truthy(obj.get("hasUpdate")) {
            obj.insert("hasUpdate".to_string(), Value::Bool(false));
        }
        if let Some(Value::Array(children)) = obj.get_mut("children") {
            for child in children.iter_mut() {
                reset_has_update_flag(child);
            }
        }
    }
}

fn clear_path_recursive(nodes: &mut [Value], parts: &[&str], idx: usize) {
    if idx >= parts.len() {
        return;
    }
    for item in nodes.iter_mut() {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        if obj.get("name").and_then(Value::as_str) != Some(parts[idx]) {
            continue;
        }
        if idx == parts.len() - 1 {
            reset_has_update_flag(item);
        } else if let Some(Value::Array(children)) = obj.get_mut("children") {
            clear_path_recursive(children, parts, idx + 1);
        }
        break;
    }
}

pub fn clear_has_update_for_paths(repo_dir: &Path, paths: &[String]) {
    let Some(json_path) = load_effective_repo_json_path(repo_dir) else {
        return;
    };
    let Ok(text) = std::fs::read_to_string(&json_path) else {
        return;
    };
    let Ok(mut root) = serde_json::from_str::<Value>(&text) else {
        return;
    };
    if let Some(Value::Array(indexes)) = root.get_mut("indexes") {
        for p in paths {
            let norm = normalize_repo_rel_path(p);
            let parts: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
            clear_path_recursive(indexes, &parts, 0);
        }
    }
    let out_path = repo_dir.join("repo_updated.json");
    if let Ok(modified) = serde_json::to_string_pretty(&root) {
        let _ = std::fs::write(out_path, modified);
    }
}

fn compute_sub_rev(subscribed_paths: &[String], updatable_count: usize) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    subscribed_paths.len().hash(&mut h);
    updatable_count.hash(&mut h);
    let mut xor = 0u64;
    let mut sum = 0u64;
    for p in subscribed_paths {
        let mut ph = DefaultHasher::new();
        p.hash(&mut ph);
        let v = ph.finish();
        xor ^= v;
        sum = sum.wrapping_add(v);
    }
    xor.hash(&mut h);
    sum.hash(&mut h);
    h.finish() | 1
}

fn null_to_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::Deserialize<'de> + Default,
{
    Ok(<Option<T> as serde::Deserialize<'de>>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(serde::Deserialize)]
struct RawAuthor {
    #[serde(default, deserialize_with = "null_to_default")]
    name: String,
}

#[derive(serde::Deserialize)]
struct RawRepoNode {
    #[serde(default, deserialize_with = "null_to_default")]
    name: String,
    #[serde(default, rename = "type", deserialize_with = "null_to_default")]
    node_type: String,
    #[serde(default, deserialize_with = "null_to_default")]
    version: String,
    #[serde(default, deserialize_with = "null_to_default")]
    author: String,
    #[serde(default, deserialize_with = "null_to_default")]
    authors: Vec<RawAuthor>,
    #[serde(default, deserialize_with = "null_to_default")]
    description: String,
    #[serde(default, deserialize_with = "null_to_default")]
    tags: Vec<String>,
    #[serde(default, rename = "lastUpdated", deserialize_with = "null_to_default")]
    last_updated: String,
    #[serde(default, rename = "hasUpdate")]
    has_update: Option<Value>,
    #[serde(default, deserialize_with = "null_to_default")]
    children: Vec<RawRepoNode>,
}

#[derive(serde::Deserialize)]
struct RawRepoRoot {
    #[serde(default, deserialize_with = "null_to_default")]
    time: String,
    #[serde(default, deserialize_with = "null_to_default")]
    indexes: Vec<RawRepoNode>,
}

struct SubscribedIndex {
    exact: std::collections::HashSet<String>,
    prefixes: Vec<String>,
}

impl SubscribedIndex {
    fn new(subscribed: &[String]) -> Self {
        let mut exact = std::collections::HashSet::with_capacity(subscribed.len());
        let mut prefixes = Vec::with_capacity(subscribed.len());
        for s in subscribed {
            let norm = normalize_repo_rel_path(s);
            if !norm.is_empty() {
                prefixes.push(format!("{norm}/"));
                exact.insert(norm);
            }
        }
        Self { exact, prefixes }
    }

    fn contains(&self, rel_path: &str) -> bool {
        if self.exact.is_empty() {
            return false;
        }
        let target = normalize_repo_rel_path(rel_path);
        if self.exact.contains(&target) {
            return true;
        }
        self.prefixes.iter().any(|p| target.starts_with(p.as_str()))
    }
}

fn collect_typed_category_entries(
    nodes: Vec<RawRepoNode>,
    category: &str,
    sub_prefix: &str,
    sub_idx: &SubscribedIndex,
    out: &mut Vec<RepoEntrySummary>,
) {
    for node in nodes {
        let name = node.name.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let rel_path = if sub_prefix.is_empty() {
            format!("{category}/{name}")
        } else {
            format!("{category}/{sub_prefix}/{name}")
        };
        let is_dir = node.node_type == "directory";
        if category == "js" {
            if is_dir {
                let author = if !node.author.is_empty() {
                    node.author
                } else {
                    node.authors
                        .into_iter()
                        .next()
                        .map(|a| a.name)
                        .unwrap_or_default()
                };
                let has_update = is_truthy(node.has_update.as_ref());
                let subscribed = sub_idx.contains(&rel_path);
                out.push(RepoEntrySummary {
                    rel_path,
                    category: category.to_string(),
                    parent_folder: sub_prefix.to_string(),
                    name,
                    is_dir: true,
                    version: node.version,
                    author,
                    description: node.description.trim().to_string(),
                    tags: node.tags,
                    last_updated: node.last_updated,
                    has_update,
                    subscribed,
                });
            }
            continue;
        }
        if is_dir {
            let next_prefix = if sub_prefix.is_empty() {
                name
            } else {
                format!("{sub_prefix}/{name}")
            };
            collect_typed_category_entries(node.children, category, &next_prefix, sub_idx, out);
        } else {
            let author = if !node.author.is_empty() {
                node.author
            } else {
                node.authors
                    .into_iter()
                    .next()
                    .map(|a| a.name)
                    .unwrap_or_default()
            };
            let has_update = is_truthy(node.has_update.as_ref());
            let subscribed = sub_idx.contains(&rel_path);
            out.push(RepoEntrySummary {
                rel_path,
                category: category.to_string(),
                parent_folder: sub_prefix.to_string(),
                name,
                is_dir: false,
                version: node.version,
                author,
                description: node.description.trim().to_string(),
                tags: node.tags,
                last_updated: node.last_updated,
                has_update,
                subscribed,
            });
        }
    }
}

fn compute_entries_rev(
    repo_ready: bool,
    repo_folder_name: &str,
    repo_time: &str,
    entries: &[RepoEntrySummary],
) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    repo_ready.hash(&mut h);
    repo_folder_name.hash(&mut h);
    repo_time.hash(&mut h);
    entries.len().hash(&mut h);
    for e in entries {
        e.rel_path.hash(&mut h);
        e.category.hash(&mut h);
        e.parent_folder.hash(&mut h);
        e.name.hash(&mut h);
        e.is_dir.hash(&mut h);
        e.version.hash(&mut h);
        e.author.hash(&mut h);
        e.description.hash(&mut h);
        e.tags.hash(&mut h);
        e.last_updated.hash(&mut h);
        e.has_update.hash(&mut h);
    }
    h.finish() | 1
}

pub fn build_repo_catalog_snapshot(
    repos_dir: &Path,
    user_dir: &Path,
    cfg: &ScriptRepoConfig,
    updating: bool,
    progress_text: String,
) -> RepoCatalogSnapshot {
    let repo_dir = active_repo_dir(repos_dir, cfg);
    let repo_folder_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(super::CENTER_REPO_FOLDER)
        .to_string();
    let subscribed_paths = read_subscribed_paths(user_dir, &repo_folder_name);
    let empty_entries_rev = compute_entries_rev(false, &repo_folder_name, "", &[]);
    let empty_sub_rev = compute_sub_rev(&subscribed_paths, 0);

    let Some(json_path) = load_effective_repo_json_path(&repo_dir) else {
        return RepoCatalogSnapshot {
            repo_ready: false,
            repo_folder_name,
            repo_time: String::new(),
            updating,
            progress_text,
            entries: std::sync::Arc::new(Vec::new()),
            subscribed_paths: std::sync::Arc::new(subscribed_paths),
            updatable_count: 0,
            entries_rev: empty_entries_rev,
            sub_rev: empty_sub_rev,
        };
    };

    let text = match std::fs::read_to_string(&json_path) {
        Ok(text) => text,
        Err(err) => {
            tracing::warn!("读取脚本仓库索引失败 ({}): {err}", json_path.display());
            return RepoCatalogSnapshot {
                repo_ready: false,
                repo_folder_name,
                repo_time: String::new(),
                updating,
                progress_text,
                entries: std::sync::Arc::new(Vec::new()),
                subscribed_paths: std::sync::Arc::new(subscribed_paths),
                updatable_count: 0,
                entries_rev: empty_entries_rev,
                sub_rev: empty_sub_rev,
            };
        }
    };

    let root = match serde_json::from_str::<RawRepoRoot>(&text) {
        Ok(root) => root,
        Err(err) => {
            tracing::warn!("解析脚本仓库索引失败 ({}): {err}", json_path.display());
            return RepoCatalogSnapshot {
                repo_ready: false,
                repo_folder_name,
                repo_time: String::new(),
                updating,
                progress_text,
                entries: std::sync::Arc::new(Vec::new()),
                subscribed_paths: std::sync::Arc::new(subscribed_paths),
                updatable_count: 0,
                entries_rev: empty_entries_rev,
                sub_rev: empty_sub_rev,
            };
        }
    };

    let repo_time = root.time;
    let sub_idx = SubscribedIndex::new(&subscribed_paths);
    let mut entries = Vec::with_capacity(6000);
    for top in root.indexes {
        if !matches!(top.name.as_str(), "pathing" | "js" | "combat" | "tcg") {
            continue;
        }
        collect_typed_category_entries(top.children, &top.name, "", &sub_idx, &mut entries);
    }

    let updatable_count = entries
        .iter()
        .filter(|e| e.subscribed && e.has_update)
        .count();

    let entries_rev = compute_entries_rev(true, &repo_folder_name, &repo_time, &entries);
    let sub_rev = compute_sub_rev(&subscribed_paths, updatable_count);
    RepoCatalogSnapshot {
        repo_ready: true,
        repo_folder_name,
        repo_time,
        updating,
        progress_text,
        entries: std::sync::Arc::new(entries),
        subscribed_paths: std::sync::Arc::new(subscribed_paths),
        updatable_count,
        entries_rev,
        sub_rev,
    }
}

fn base64_decode(input: &str) -> Result<Vec<u8>, String> {
    let cleaned: String = input
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Ok(Vec::new());
    }
    let val = |b: u8| -> Result<u8, String> {
        match b {
            b'A'..=b'Z' => Ok(b - b'A'),
            b'a'..=b'z' => Ok(b - b'a' + 26),
            b'0'..=b'9' => Ok(b - b'0' + 52),
            b'+' | b'-' => Ok(62),
            b'/' | b'_' => Ok(63),
            _ => Err(format!("无效的 Base64 字符: {}", b as char)),
        }
    };
    let bytes = cleaned.as_bytes();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return Err("Base64 长度无效".to_string());
        }
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk.len() > 2 && chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk.len() > 3 && chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(v) = u8::from_str_radix(hex, 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        if bytes[i] == b'+' {
            out.push(b' ');
        } else {
            out.push(bytes[i]);
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 解析 `bettergi://script?import=<base64>` 或直接的 JSON 数组 `["pathing/..."]`。
pub fn parse_subscription_uri(raw: &str) -> Result<Vec<String>, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("订阅链接或路径为空".to_string());
    }
    if trimmed.starts_with('[') {
        let list: Vec<String> =
            serde_json::from_str(trimmed).map_err(|e| format!("解析路径数组失败: {e}"))?;
        let norm: Vec<String> = list
            .into_iter()
            .map(|s| normalize_repo_rel_path(&s))
            .filter(|s| !s.is_empty())
            .collect();
        if norm.is_empty() {
            return Err("订阅路径列表为空".to_string());
        }
        return Ok(norm);
    }

    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("bettergi://") {
        return Err("仅支持 bettergi://script?import=... 订阅链接或 JSON 路径数组".to_string());
    }
    let query = trimmed
        .split_once('?')
        .map(|(_, q)| q)
        .ok_or_else(|| "订阅链接缺少 query 参数".to_string())?;
    let import_val = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case("import"))
        .map(|(_, v)| percent_decode(v))
        .ok_or_else(|| "订阅链接缺少 import 参数".to_string())?;

    let decoded_bytes = base64_decode(&import_val)?;
    let decoded_str = String::from_utf8(decoded_bytes)
        .map_err(|e| format!("订阅参数 UTF-8 解码失败: {e}"))?;
    let json_text = percent_decode(&decoded_str);
    let list: Vec<String> =
        serde_json::from_str(&json_text).map_err(|e| format!("订阅内容 JSON 解析失败: {e}"))?;
    let norm: Vec<String> = list
        .into_iter()
        .map(|s| normalize_repo_rel_path(&s))
        .filter(|s| !s.is_empty())
        .collect();
    if norm.is_empty() {
        return Err("订阅路径列表为空".to_string());
    }
    Ok(norm)
}

#[cfg(test)]
mod path_safety_tests {
    use super::*;

    #[test]
    fn safe_repo_rel_path_rejects_traversal_and_absolute_inputs() {
        for bad in [
            "",
            "   ",
            ".",
            "..",
            "../evil",
            "js/../evil",
            "a/../../b",
            "C:/Windows/System32",
            "C:\\Windows",
            "js/foo:bar",
            "js/bad\0name",
            "js\\..\\outside",
        ] {
            assert_eq!(safe_repo_rel_path(bad), None, "expected reject for {bad:?}");
            assert_eq!(normalize_repo_rel_path(bad), "", "expected empty for {bad:?}");
        }
        assert_eq!(
            safe_repo_rel_path("/js\\my_script/"),
            Some("js/my_script".to_string())
        );
        assert_eq!(
            safe_repo_rel_path("pathing/蒙德/./route.json"),
            Some("pathing/蒙德/route.json".to_string())
        );
    }
}
