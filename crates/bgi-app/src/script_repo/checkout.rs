use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

use bgi_control::ScriptRepoConfig;
use git2::{ObjectType, Repository, TreeWalkMode, TreeWalkResult};
use regex::Regex;
use serde_json::Value;

use super::index::{
    add_subscribed_paths, cleanup_subscribed_paths, clear_has_update_for_paths,
    normalize_repo_rel_path, path_mapper_target_dir, read_subscribed_paths, safe_repo_rel_path,
    write_subscribed_paths,
};
use super::updater::update_center_repo;
use super::{active_repo_dir, is_git_repo_mode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoObjKind {
    Blob,
    Tree,
    Missing,
}

fn open_git_repo(repo_dir: &Path) -> Result<Repository, String> {
    Repository::open(repo_dir)
        .map_err(|e| format!("打开本地 Git 仓库失败 ({}): {e}", repo_dir.display()))
}

fn git_object_kind(repo: &Repository, git_spec: &str) -> RepoObjKind {
    match repo.revparse_single(git_spec).ok().and_then(|o| o.kind()) {
        Some(ObjectType::Blob) => RepoObjKind::Blob,
        Some(ObjectType::Tree) => RepoObjKind::Tree,
        _ => RepoObjKind::Missing,
    }
}

fn git_read_blob(repo: &Repository, git_spec: &str) -> Option<Vec<u8>> {
    let obj = repo.revparse_single(git_spec).ok()?;
    let blob = obj.peel_to_blob().ok()?;
    Some(blob.content().to_vec())
}

fn is_safe_rel_component(raw: &str) -> bool {
    !raw.is_empty() && raw != "." && raw != ".." && !raw.contains(['/', '\\', '\0'])
}

/// 通过内置 `git2`（libgit2）直接遍历 tree 并以 UTF-8 路径落盘，
/// 彻底摆脱 `tar.exe` 和 Windows CP936/GBK 代码页乱码问题。
fn git_extract_tree(repo: &Repository, git_spec: &str, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("创建目标目录失败 ({}): {e}", dest_dir.display()))?;
    let tree = repo
        .revparse_single(git_spec)
        .map_err(|e| format!("定位 Git 目录对象失败 ({git_spec}): {e}"))?
        .peel_to_tree()
        .map_err(|e| format!("解析 Git tree 失败 ({git_spec}): {e}"))?;

    let mut walk_err: Option<String> = None;
    let res = tree.walk(TreeWalkMode::PreOrder, |root, entry| {
        let name = match std::str::from_utf8(entry.name_bytes()) {
            Ok(s) => s,
            Err(e) => {
                walk_err = Some(format!("非 UTF-8 文件名 ({root}): {e}"));
                return TreeWalkResult::Abort;
            }
        };
        if !is_safe_rel_component(name) {
            walk_err = Some(format!("检测到不安全的路径片段: {root}{name}"));
            return TreeWalkResult::Abort;
        }
        let mut target = dest_dir.to_path_buf();
        for seg in root.split('/').filter(|s| !s.is_empty()) {
            if !is_safe_rel_component(seg) {
                walk_err = Some(format!("检测到不安全的目录片段: {seg}"));
                return TreeWalkResult::Abort;
            }
            target.push(seg);
        }
        target.push(name);

        match entry.kind() {
            Some(ObjectType::Tree) => {
                if let Err(e) = std::fs::create_dir_all(&target) {
                    walk_err = Some(format!("创建目录失败 ({}): {e}", target.display()));
                    return TreeWalkResult::Abort;
                }
            }
            Some(ObjectType::Blob) => {
                if let Some(parent) = target.parent()
                    && let Err(e) = std::fs::create_dir_all(parent)
                {
                    walk_err = Some(format!("创建父目录失败 ({}): {e}", parent.display()));
                    return TreeWalkResult::Abort;
                }
                let blob = match repo.find_blob(entry.id()) {
                    Ok(b) => b,
                    Err(e) => {
                        walk_err = Some(format!("读取 Git blob 失败 ({root}{name}): {e}"));
                        return TreeWalkResult::Abort;
                    }
                };
                if let Err(e) = std::fs::write(&target, blob.content()) {
                    walk_err = Some(format!("写入文件失败 ({}): {e}", target.display()));
                    return TreeWalkResult::Abort;
                }
            }
            _ => {}
        }
        TreeWalkResult::Ok
    });

    if let Some(err) = walk_err {
        return Err(err);
    }
    res.map_err(|e| format!("遍历 Git tree 失败 ({git_spec}): {e}"))
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("创建目录失败 ({}): {e}", dst.display()))?;
    for entry in std::fs::read_dir(src)
        .map_err(|e| format!("读取目录失败 ({}): {e}", src.display()))?
        .filter_map(Result::ok)
    {
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir(&s, &d)?;
        } else {
            std::fs::copy(&s, &d)
                .map_err(|e| format!("复制文件失败 ({}): {e}", s.display()))?;
        }
    }
    Ok(())
}

fn file_repo_content_root(repo_dir: &Path) -> PathBuf {
    let sub = repo_dir.join("repo");
    if sub.is_dir() {
        sub
    } else {
        repo_dir.to_path_buf()
    }
}

fn resolve_safe_under(root: &Path, raw: &str) -> Option<PathBuf> {
    let rel = safe_repo_rel_path(raw)?;
    let dest = root.join(rel);
    dest.starts_with(root).then_some(dest)
}

fn prune_empty_ancestors(mut dir: &Path, stop_at: &Path) {
    while dir.starts_with(stop_at) {
        match std::fs::remove_dir(dir) {
            Ok(()) => {
                if dir == stop_at {
                    break;
                }
                let Some(parent) = dir.parent() else {
                    break;
                };
                dir = parent;
            }
            Err(_) => break,
        }
    }
}

fn checkout_repo_rel_path(
    repo_dir: &Path,
    git_repo: Option<&Repository>,
    repo_rel_under_repo: &str,
    dest_path: &Path,
    from_root_tree: bool,
) -> Result<bool, String> {
    let Some(rel) = safe_repo_rel_path(repo_rel_under_repo) else {
        return Err(format!("非法仓库相对路径: {repo_rel_under_repo}"));
    };
    if let Some(repo) = git_repo {
        let git_spec = if from_root_tree {
            format!("HEAD:{rel}")
        } else {
            format!("HEAD:repo/{rel}")
        };
        match git_object_kind(repo, &git_spec) {
            RepoObjKind::Blob => {
                let bytes = git_read_blob(repo, &git_spec)
                    .ok_or_else(|| format!("读取 Git 文件失败: {git_spec}"))?;
                if let Some(parent) = dest_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(dest_path, bytes).map_err(|e| e.to_string())?;
                Ok(true)
            }
            RepoObjKind::Tree => {
                git_extract_tree(repo, &git_spec, dest_path)?;
                Ok(true)
            }
            RepoObjKind::Missing => Ok(false),
        }
    } else {
        let base = if from_root_tree {
            repo_dir.to_path_buf()
        } else {
            file_repo_content_root(repo_dir)
        };
        let src = base.join(&rel);
        if src.is_dir() {
            copy_dir(&src, dest_path)?;
            Ok(true)
        } else if src.is_file() {
            if let Some(parent) = dest_path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::copy(&src, dest_path).map_err(|e| e.to_string())?;
            Ok(true)
        } else {
            Ok(false)
        }
    }
}

fn read_manifest_saved_files(
    repo_dir: &Path,
    git_repo: Option<&Repository>,
    script_path: &str,
) -> Vec<String> {
    let manifest_text = if let Some(repo) = git_repo {
        let spec = format!("HEAD:repo/{script_path}/manifest.json");
        git_read_blob(repo, &spec).and_then(|b| String::from_utf8(b).ok())
    } else {
        let p = file_repo_content_root(repo_dir)
            .join(script_path)
            .join("manifest.json");
        std::fs::read_to_string(p).ok()
    };
    let Some(text) = manifest_text else {
        return Vec::new();
    };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    map.get("saved_files")
        .or_else(|| map.get("savedFiles"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn backup_saved_files(
    user_dir: &Path,
    repo_dir: &Path,
    git_repo: Option<&Repository>,
    script_path: &str,
    dest_script_dir: &Path,
) -> Option<PathBuf> {
    let safe_script_path = safe_repo_rel_path(script_path)?;
    let saved_files = read_manifest_saved_files(repo_dir, git_repo, &safe_script_path);
    if saved_files.is_empty() || !dest_script_dir.is_dir() {
        return None;
    }
    let temp_root = user_dir.join("Temp");
    let backup_dir = temp_root.join(&safe_script_path);
    let _ = std::fs::remove_dir_all(&backup_dir);
    let mut backed_any = false;
    for raw in saved_files {
        let Some(clean) = bgi_script::safe_relative(&raw) else {
            continue;
        };
        let src = dest_script_dir.join(&clean);
        let dst = backup_dir.join(&clean);
        if !src.starts_with(dest_script_dir) || !dst.starts_with(&backup_dir) {
            continue;
        }
        if src.is_dir() {
            if copy_dir(&src, &dst).is_ok() {
                backed_any = true;
            }
        } else if src.is_file() {
            if let Some(p) = dst.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            if std::fs::copy(&src, &dst).is_ok() {
                backed_any = true;
            }
        }
    }
    if backed_any {
        Some(backup_dir)
    } else {
        if let Some(parent) = backup_dir.parent() {
            prune_empty_ancestors(parent, &temp_root);
        }
        None
    }
}

fn restore_saved_files(user_dir: &Path, backup_dir: &Path, dest_script_dir: &Path) {
    if backup_dir.is_dir() {
        let _ = copy_dir(backup_dir, dest_script_dir);
        let _ = std::fs::remove_dir_all(backup_dir);
    }
    let temp_root = user_dir.join("Temp");
    if let Some(parent) = backup_dir.parent() {
        prune_empty_ancestors(parent, &temp_root);
    }
}

fn resolve_js_dependencies_inner(
    repo_dir: &Path,
    git_repo: Option<&Repository>,
    dest_script_dir: &Path,
) {
    let target_packages = dest_script_dir.join("packages");
    if target_packages.exists() {
        let _ = std::fs::remove_dir_all(&target_packages);
    }

    let mut queue: VecDeque<PathBuf> = VecDeque::new();
    let mut visited: BTreeSet<PathBuf> = BTreeSet::new();

    fn collect_js(dir: &Path, q: &mut VecDeque<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let p = entry.path();
            if p.is_dir() {
                collect_js(&p, q);
            } else if p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("js"))
            {
                q.push_back(p);
            }
        }
    }
    if dest_script_dir.is_dir() {
        collect_js(dest_script_dir, &mut queue);
    }

    let Ok(re) = Regex::new(
        r#"(?:import\s+(?:[\w\s{},*$]*?\s+from\s+)?['"]|export\s+(?:[\w\s{},*]*?\s+from\s+)?['"]|require\s*\(\s*['"])([^'"\r\n]+)['"]"#,
    ) else {
        return;
    };

    while let Some(file_path) = queue.pop_front() {
        if !visited.insert(file_path.clone()) {
            continue;
        }
        let Ok(content) = std::fs::read_to_string(&file_path) else {
            continue;
        };
        for cap in re.captures_iter(&content) {
            let Some(orig) = cap.get(1).map(|m| m.as_str()) else {
                continue;
            };
            let mut pkg_rel: Option<String> = None;
            let lower = orig.to_ascii_lowercase();
            if let Some(idx) = lower.find("packages/") {
                pkg_rel = Some(orig[idx..].replace('\\', "/"));
            } else if orig.starts_with('.')
                && file_path.starts_with(&target_packages)
                && let Ok(rel_to_base) = file_path.strip_prefix(dest_script_dir)
                && let Some(parent_rel) = rel_to_base.parent()
            {
                let joined = parent_rel.join(orig);
                let mut parts: Vec<String> = Vec::new();
                for comp in joined.components() {
                    match comp {
                        std::path::Component::Normal(s) => {
                            parts.push(s.to_string_lossy().into_owned())
                        }
                        std::path::Component::ParentDir => {
                            parts.pop();
                        }
                        _ => {}
                    }
                }
                let joined_str = parts.join("/");
                if joined_str.to_ascii_lowercase().starts_with("packages/") {
                    pkg_rel = Some(joined_str);
                }
            }

            let Some(pkg) = pkg_rel.and_then(|p| safe_repo_rel_path(&p)) else {
                continue;
            };
            let dest_pkg = dest_script_dir.join(&pkg);
            if !dest_pkg.starts_with(dest_script_dir) {
                continue;
            }
            if dest_pkg.exists() {
                if dest_pkg
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|e| e.eq_ignore_ascii_case("js"))
                {
                    queue.push_back(dest_pkg);
                }
                continue;
            }
            let downloaded =
                checkout_repo_rel_path(repo_dir, git_repo, &pkg, &dest_pkg, true).unwrap_or(false)
                    || (!pkg.to_ascii_lowercase().ends_with(".js")
                        && checkout_repo_rel_path(
                            repo_dir,
                            git_repo,
                            &format!("{pkg}.js"),
                            &dest_script_dir.join(format!("{pkg}.js")),
                            true,
                        )
                        .unwrap_or(false));
            if downloaded {
                let candidate_js = if dest_pkg.is_file() {
                    dest_pkg
                } else {
                    dest_script_dir.join(format!("{pkg}.js"))
                };
                if candidate_js.is_file() {
                    queue.push_back(candidate_js);
                }
            }
        }
    }
}

fn expand_top_level_paths(
    paths: &[String],
    repo_dir: &Path,
    git_repo: Option<&Repository>,
) -> Vec<String> {
    let mut out = Vec::new();
    for raw in paths {
        let p = normalize_repo_rel_path(raw);
        if !matches!(p.as_str(), "pathing" | "js" | "combat" | "tcg") {
            if !p.is_empty() {
                out.push(p);
            }
            continue;
        }
        if let Some(repo) = git_repo {
            let spec = format!("HEAD:repo/{p}");
            if let Ok(obj) = repo.revparse_single(&spec)
                && let Ok(tree) = obj.peel_to_tree()
            {
                for entry in tree.iter() {
                    if entry.kind() == Some(ObjectType::Tree)
                        && let Ok(name) = std::str::from_utf8(entry.name_bytes())
                        && !name.is_empty()
                    {
                        out.push(format!("{p}/{name}"));
                    }
                }
            }
        } else {
            let dir = file_repo_content_root(repo_dir).join(&p);
            if let Ok(entries) = std::fs::read_dir(dir) {
                for entry in entries.filter_map(Result::ok) {
                    if entry.path().is_dir()
                        && let Some(name) = entry.file_name().to_str()
                    {
                        out.push(format!("{p}/{name}"));
                    }
                }
            }
        }
    }
    out
}

fn path_exists_in_repo(repo_dir: &Path, git_repo: Option<&Repository>, rel_path: &str) -> bool {
    if let Some(repo) = git_repo {
        let spec = format!("HEAD:repo/{rel_path}");
        git_object_kind(repo, &spec) != RepoObjKind::Missing
    } else {
        let full = file_repo_content_root(repo_dir).join(rel_path);
        full.exists()
    }
}

pub fn checkout_paths_to_user(
    user_dir: &Path,
    repo_dir: &Path,
    paths: &[String],
) -> Result<(usize, usize), String> {
    let git_repo = if is_git_repo_mode(repo_dir) {
        Some(open_git_repo(repo_dir)?)
    } else {
        None
    };
    let expanded = expand_top_level_paths(paths, repo_dir, git_repo.as_ref());
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;

    for path in expanded {
        if !path_exists_in_repo(repo_dir, git_repo.as_ref(), &path) {
            fail_count += 1;
            continue;
        }
        let Some((category, rest)) = path.split_once('/') else {
            continue;
        };
        let Some(base_user_dir) = path_mapper_target_dir(user_dir, category) else {
            continue;
        };
        let Some(dest_path) = resolve_safe_under(&base_user_dir, rest) else {
            fail_count += 1;
            continue;
        };

        let backup = if category.eq_ignore_ascii_case("js") {
            backup_saved_files(user_dir, repo_dir, git_repo.as_ref(), &path, &dest_path)
        } else {
            None
        };

        if dest_path.is_dir() {
            let _ = std::fs::remove_dir_all(&dest_path);
        } else if dest_path.is_file() {
            let _ = std::fs::remove_file(&dest_path);
        }

        match checkout_repo_rel_path(repo_dir, git_repo.as_ref(), &path, &dest_path, false) {
            Ok(true) => {
                if let Some(bdir) = backup {
                    restore_saved_files(user_dir, &bdir, &dest_path);
                }
                if category.eq_ignore_ascii_case("js") && dest_path.is_dir() {
                    resolve_js_dependencies_inner(repo_dir, git_repo.as_ref(), &dest_path);
                }
                ok_count += 1;
            }
            Ok(false) | Err(_) => {
                if let Some(bdir) = backup {
                    restore_saved_files(user_dir, &bdir, &dest_path);
                }
                fail_count += 1;
            }
        }
    }
    Ok((ok_count, fail_count))
}

pub fn subscribe_and_checkout(
    repos_dir: &Path,
    user_dir: &Path,
    cfg: &ScriptRepoConfig,
    paths: &[String],
) -> Result<(usize, usize), String> {
    let repo_dir = active_repo_dir(repos_dir, cfg);
    if !repo_dir.exists() {
        return Err("本地脚本仓库尚未拉取，请先点击「更新仓库」".to_string());
    }
    let repo_folder_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(super::CENTER_REPO_FOLDER)
        .to_string();

    let norm_paths: Vec<String> = paths
        .iter()
        .map(|s| normalize_repo_rel_path(s))
        .filter(|s| !s.is_empty())
        .collect();
    if norm_paths.is_empty() {
        return Err("订阅路径为空".to_string());
    }

    add_subscribed_paths(user_dir, &repo_folder_name, &norm_paths)?;
    let (ok, fail) = checkout_paths_to_user(user_dir, &repo_dir, &norm_paths)?;
    clear_has_update_for_paths(&repo_dir, &norm_paths);
    let _ = cleanup_subscribed_paths(user_dir, &repo_dir, &repo_folder_name);
    Ok((ok, fail))
}

pub fn unsubscribe_paths(
    repos_dir: &Path,
    user_dir: &Path,
    cfg: &ScriptRepoConfig,
    paths: &[String],
    delete_local: bool,
) -> Result<usize, String> {
    let repo_dir = active_repo_dir(repos_dir, cfg);
    let repo_folder_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(super::CENTER_REPO_FOLDER)
        .to_string();

    let remove_set: BTreeSet<String> = paths
        .iter()
        .map(|p| normalize_repo_rel_path(p))
        .filter(|p| !p.is_empty())
        .collect();

    let current = read_subscribed_paths(user_dir, &repo_folder_name);
    let mut remaining: Vec<String> = Vec::new();
    for sub in current {
        if remove_set.contains(&sub) {
            continue;
        }
        remaining.push(sub);
    }
    write_subscribed_paths(user_dir, &repo_folder_name, &remaining)?;

    if delete_local {
        for p in &remove_set {
            if let Some((cat, rest)) = p.split_once('/')
                && let Some(base) = path_mapper_target_dir(user_dir, cat)
                && let Some(local) = resolve_safe_under(&base, rest)
            {
                if local.is_dir() {
                    let _ = std::fs::remove_dir_all(&local);
                } else if local.is_file() {
                    let _ = std::fs::remove_file(&local);
                }
            }
        }
    }

    Ok(remove_set.len())
}

pub fn update_all_subscribed(
    repos_dir: &Path,
    user_dir: &Path,
    cfg: &ScriptRepoConfig,
) -> Result<(usize, usize), String> {
    let url = super::resolve_repo_url(cfg)
        .ok_or_else(|| "请先在仓库设置中配置有效的仓库地址".to_string())?;
    let (repo_dir, _) = update_center_repo(repos_dir, &url)?;
    let repo_folder_name = repo_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(super::CENTER_REPO_FOLDER)
        .to_string();
    let subscribed = read_subscribed_paths(user_dir, &repo_folder_name);
    if subscribed.is_empty() {
        return Ok((0, 0));
    }
    let git_repo = if is_git_repo_mode(&repo_dir) {
        Some(open_git_repo(&repo_dir)?)
    } else {
        None
    };
    let valid: Vec<String> = expand_top_level_paths(&subscribed, &repo_dir, git_repo.as_ref())
        .into_iter()
        .filter(|p| path_exists_in_repo(&repo_dir, git_repo.as_ref(), p))
        .collect();
    drop(git_repo);
    let (ok, fail) = checkout_paths_to_user(user_dir, &repo_dir, &valid)?;
    clear_has_update_for_paths(&repo_dir, &valid);
    let _ = cleanup_subscribed_paths(user_dir, &repo_dir, &repo_folder_name);
    Ok((ok, fail))
}

#[cfg(test)]
mod path_safety_tests {
    use super::*;

    fn test_dir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("bgi-checkout-safe-{tag}-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn checkout_and_unsubscribe_block_traversal_and_preserve_outside_files() {
        let root = test_dir("traversal");
        let user_dir = root.join("User");
        let repo_dir = root.join("Repo");
        let sentinel = root.join("outside_keep.txt");
        std::fs::create_dir_all(user_dir.join("JsScript")).unwrap();
        std::fs::create_dir_all(repo_dir.join("repo/js")).unwrap();
        std::fs::write(&sentinel, "do-not-touch").unwrap();

        let bad_paths = vec![
            "js/../../outside_keep.txt".to_string(),
            "js/C:/Windows/win.ini".to_string(),
            "js/a/../../outside_keep.txt".to_string(),
        ];
        let (ok, _fail) = checkout_paths_to_user(&user_dir, &repo_dir, &bad_paths).unwrap();
        assert_eq!(ok, 0);
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "do-not-touch");

        // Even if a tampered subscription file already contains traversal paths, unsubscribe must not delete outside.
        write_subscribed_paths(&user_dir, "bettergi-scripts-list", &bad_paths).unwrap();
        let cfg = ScriptRepoConfig::default();
        let _ = unsubscribe_paths(&root, &user_dir, &cfg, &bad_paths, true);
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "do-not-touch");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn backup_and_restore_saved_files_rejects_traversal_and_cleans_temp_dirs() {
        let root = test_dir("backup");
        let user_dir = root.join("User");
        let repo_dir = root.join("Repo");
        let script_dir = user_dir.join("JsScript/demo");
        let outside_secret = user_dir.join("core_config.json");
        std::fs::create_dir_all(&script_dir).unwrap();
        std::fs::create_dir_all(repo_dir.join("repo/js/demo")).unwrap();
        std::fs::write(&outside_secret, "{\"keep\":true}").unwrap();
        std::fs::write(script_dir.join("user_data.json"), "{\"v\":1}").unwrap();
        std::fs::write(
            repo_dir.join("repo/js/demo/manifest.json"),
            r#"{"saved_files":["user_data.json","../../core_config.json"]}"#,
        )
        .unwrap();

        let backup = backup_saved_files(&user_dir, &repo_dir, None, "js/demo", &script_dir)
            .expect("expected valid saved_files backup");
        assert!(backup.join("user_data.json").is_file());
        assert!(!backup.join("core_config.json").exists());
        assert!(!user_dir.join("Temp/core_config.json").exists());

        restore_saved_files(&user_dir, &backup, &script_dir);
        assert!(script_dir.join("user_data.json").is_file());
        assert!(!user_dir.join("Temp").exists(), "empty User/Temp chain should be pruned");
        let _ = std::fs::remove_dir_all(&root);
    }
}
