use std::collections::{BTreeSet, VecDeque};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use bgi_control::ScriptRepoConfig;
use regex::Regex;
use serde_json::Value;

use super::index::{
    add_subscribed_paths, cleanup_subscribed_paths, clear_has_update_for_paths,
    normalize_repo_rel_path, path_mapper_target_dir, read_subscribed_paths, write_subscribed_paths,
};
use super::updater::{run_hidden_cmd, update_center_repo};
use super::{active_repo_dir, is_git_repo_mode};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RepoObjKind {
    Blob,
    Tree,
    Missing,
}

fn git_object_kind(repo_dir: &Path, git_spec: &str) -> RepoObjKind {
    let Ok(out) = run_hidden_cmd(
        "git",
        &["-c", "safe.directory=*", "cat-file", "-t", git_spec],
        Some(repo_dir),
    ) else {
        return RepoObjKind::Missing;
    };
    if !out.status.success() {
        return RepoObjKind::Missing;
    }
    match String::from_utf8_lossy(&out.stdout).trim() {
        "blob" => RepoObjKind::Blob,
        "tree" => RepoObjKind::Tree,
        _ => RepoObjKind::Missing,
    }
}

fn git_read_blob(repo_dir: &Path, git_spec: &str) -> Option<Vec<u8>> {
    let out = run_hidden_cmd(
        "git",
        &["-c", "safe.directory=*", "show", git_spec],
        Some(repo_dir),
    )
    .ok()?;
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

fn git_extract_tree(repo_dir: &Path, git_spec: &str, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("创建目标目录失败 ({}): {e}", dest_dir.display()))?;
    let archive_out = run_hidden_cmd(
        "git",
        &["-c", "safe.directory=*", "archive", "--format=tar", git_spec],
        Some(repo_dir),
    )?;
    if !archive_out.status.success() {
        return Err(format!(
            "git archive {git_spec} 失败: {}",
            String::from_utf8_lossy(&archive_out.stderr).trim()
        ));
    }

    let tar_bin = if Path::new(r"C:\Windows\System32\tar.exe").is_file() {
        r"C:\Windows\System32\tar.exe"
    } else {
        "tar"
    };
    let mut child = Command::new(tar_bin)
        .args(["-xf", "-", "-C"])
        .arg(dest_dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("启动 tar 解包失败: {e}"))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&archive_out.stdout)
            .map_err(|e| format!("写入 tar 数据流失败: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("等待 tar 解包失败: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "tar 解包失败: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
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

fn checkout_repo_rel_path(
    repo_dir: &Path,
    repo_rel_under_repo: &str,
    dest_path: &Path,
    from_root_tree: bool,
) -> Result<bool, String> {
    let rel = normalize_repo_rel_path(repo_rel_under_repo);
    if is_git_repo_mode(repo_dir) {
        let git_spec = if from_root_tree {
            format!("HEAD:{rel}")
        } else {
            format!("HEAD:repo/{rel}")
        };
        match git_object_kind(repo_dir, &git_spec) {
            RepoObjKind::Blob => {
                let bytes = git_read_blob(repo_dir, &git_spec)
                    .ok_or_else(|| format!("读取 Git 文件失败: {git_spec}"))?;
                if let Some(parent) = dest_path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                std::fs::write(dest_path, bytes).map_err(|e| e.to_string())?;
                Ok(true)
            }
            RepoObjKind::Tree => {
                git_extract_tree(repo_dir, &git_spec, dest_path)?;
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

fn read_manifest_saved_files(repo_dir: &Path, script_path: &str) -> Vec<String> {
    let manifest_text = if is_git_repo_mode(repo_dir) {
        let spec = format!("HEAD:repo/{script_path}/manifest.json");
        git_read_blob(repo_dir, &spec).and_then(|b| String::from_utf8(b).ok())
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
    script_path: &str,
    dest_script_dir: &Path,
) -> Option<PathBuf> {
    let saved_files = read_manifest_saved_files(repo_dir, script_path);
    if saved_files.is_empty() || !dest_script_dir.is_dir() {
        return None;
    }
    let backup_dir = user_dir.join("Temp").join(script_path);
    let _ = std::fs::remove_dir_all(&backup_dir);
    let mut backed_any = false;
    for raw in saved_files {
        let trimmed = raw.trim().trim_start_matches(['/', '\\']);
        if trimmed.is_empty() {
            continue;
        }
        let clean = trimmed.trim_end_matches(['/', '\\']);
        let src = dest_script_dir.join(clean);
        let dst = backup_dir.join(clean);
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
        None
    }
}

fn restore_saved_files(backup_dir: &Path, dest_script_dir: &Path) {
    if backup_dir.is_dir() {
        let _ = copy_dir(backup_dir, dest_script_dir);
        let _ = std::fs::remove_dir_all(backup_dir);
    }
}

/// 对齐 C# `ResolveScriptDependencies`：扫描 JS 文件中的 `packages/...` 引用并从仓库补齐。
pub fn resolve_js_dependencies(repo_dir: &Path, dest_script_dir: &Path) {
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
            } else if p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("js")) {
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
            } else if orig.starts_with('.') && file_path.starts_with(&target_packages)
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

            let Some(pkg) = pkg_rel else {
                continue;
            };
            let dest_pkg = dest_script_dir.join(&pkg);
            if dest_pkg.exists() {
                if dest_pkg.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("js")) {
                    queue.push_back(dest_pkg);
                }
                continue;
            }
            let downloaded = checkout_repo_rel_path(repo_dir, &pkg, &dest_pkg, true).unwrap_or(false)
                || (!pkg.to_ascii_lowercase().ends_with(".js")
                    && checkout_repo_rel_path(
                        repo_dir,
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

fn expand_top_level_paths(paths: &[String], repo_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for raw in paths {
        let p = normalize_repo_rel_path(raw);
        if !matches!(p.as_str(), "pathing" | "js" | "combat" | "tcg") {
            if !p.is_empty() {
                out.push(p);
            }
            continue;
        }
        if is_git_repo_mode(repo_dir) {
            let spec = format!("HEAD:repo/{p}");
            if let Ok(ls_out) = run_hidden_cmd(
                "git",
                &["-c", "safe.directory=*", "ls-tree", "--name-only", "-d", &spec],
                Some(repo_dir),
            ) && ls_out.status.success()
            {
                for line in String::from_utf8_lossy(&ls_out.stdout).lines() {
                    let name = line.trim();
                    if !name.is_empty() {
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

fn path_exists_in_repo(repo_dir: &Path, rel_path: &str) -> bool {
    if is_git_repo_mode(repo_dir) {
        let spec = format!("HEAD:repo/{rel_path}");
        git_object_kind(repo_dir, &spec) != RepoObjKind::Missing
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
    let expanded = expand_top_level_paths(paths, repo_dir);
    let mut ok_count = 0usize;
    let mut fail_count = 0usize;

    for path in expanded {
        if !path_exists_in_repo(repo_dir, &path) {
            fail_count += 1;
            continue;
        }
        let Some((category, rest)) = path.split_once('/') else {
            continue;
        };
        let Some(base_user_dir) = path_mapper_target_dir(user_dir, category) else {
            continue;
        };
        let dest_path = base_user_dir.join(rest);

        let backup = if category.eq_ignore_ascii_case("js") {
            backup_saved_files(user_dir, repo_dir, &path, &dest_path)
        } else {
            None
        };

        if dest_path.is_dir() {
            let _ = std::fs::remove_dir_all(&dest_path);
        } else if dest_path.is_file() {
            let _ = std::fs::remove_file(&dest_path);
        }

        match checkout_repo_rel_path(repo_dir, &path, &dest_path, false) {
            Ok(true) => {
                if let Some(bdir) = backup {
                    restore_saved_files(&bdir, &dest_path);
                }
                if category.eq_ignore_ascii_case("js") && dest_path.is_dir() {
                    resolve_js_dependencies(repo_dir, &dest_path);
                }
                ok_count += 1;
            }
            Ok(false) | Err(_) => {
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
            {
                let local = base.join(rest);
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
    let valid: Vec<String> = expand_top_level_paths(&subscribed, &repo_dir)
        .into_iter()
        .filter(|p| path_exists_in_repo(&repo_dir, p))
        .collect();
    let (ok, fail) = checkout_paths_to_user(user_dir, &repo_dir, &valid)?;
    clear_has_update_for_paths(&repo_dir, &valid);
    let _ = cleanup_subscribed_paths(user_dir, &repo_dir, &repo_folder_name);
    Ok((ok, fail))
}
