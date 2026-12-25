use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const MAX_ZIP_ENTRIES: usize = 50_000;
const MAX_ZIP_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: u64 = 512 * 1024 * 1024;
const PROGRESS_THROTTLE: Duration = Duration::from_millis(150);
const CANCELLED_MSG: &str = "已取消仓库更新";

use git2::{Direction, FetchOptions, ProxyOptions, RemoteCallbacks, Repository};

use super::index::{add_update_markers, calculate_repo_overlap_ratio, load_effective_repo_json_path};
use super::{
    CENTER_REPO_FOLDER, derive_base_folder_name, find_repo_json, generate_unique_folder_name,
    get_repo_folder_name, is_git_repo_mode, remove_folder_mapping, save_folder_mapping,
};

fn format_transfer_progress(received_objects: usize, total_objects: usize, received_bytes: usize) -> String {
    let mb = received_bytes as f64 / (1024.0 * 1024.0);
    if total_objects > 0 {
        let pct = ((received_objects as f64 / total_objects as f64) * 100.0).clamp(0.0, 100.0);
        format!("下载对象 {received_objects}/{total_objects} ({mb:.1} MB, {pct:.0}%)")
    } else {
        format!("下载对象 {received_objects} ({mb:.1} MB)")
    }
}

fn check_cancelled(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err(CANCELLED_MSG.to_string())
    } else {
        Ok(())
    }
}

fn build_fetch_options<'a>(
    depth: Option<i32>,
    cancel: &'a AtomicBool,
    on_progress: &'a (dyn Fn(&str) + Sync),
) -> FetchOptions<'a> {
    let proxy = ProxyOptions::new();
    let mut callbacks = RemoteCallbacks::new();
    let last_emit = std::sync::Mutex::new(Instant::now() - PROGRESS_THROTTLE);
    callbacks.transfer_progress(move |stats| {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        let received = stats.received_objects();
        let total = stats.total_objects();
        let should_emit = received == total
            || last_emit
                .lock()
                .map(|mut t| {
                    if t.elapsed() >= PROGRESS_THROTTLE {
                        *t = Instant::now();
                        true
                    } else {
                        false
                    }
                })
                .unwrap_or(false);
        if should_emit {
            on_progress(&format_transfer_progress(received, total, stats.received_bytes()));
        }
        true
    });
    callbacks.sideband_progress(move |data| {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        if let Ok(text) = std::str::from_utf8(data) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                on_progress(&format!("远端: {trimmed}"));
            }
        }
        true
    });
    let mut fo = FetchOptions::new();
    fo.proxy_options(proxy);
    fo.remote_callbacks(callbacks);
    fo.download_tags(git2::AutotagOption::None);
    if let Some(d) = depth {
        fo.depth(d);
    }
    fo
}

fn extract_zip_utf8(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("创建解压目录失败 ({}): {e}", dest_dir.display()))?;
    let file =
        File::open(zip_path).map_err(|e| format!("打开压缩包失败 ({}): {e}", zip_path.display()))?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| format!("解析压缩包失败: {e}"))?;
    if archive.len() > MAX_ZIP_ENTRIES {
        return Err(format!(
            "压缩包条目数超出安全上限 ({} > {MAX_ZIP_ENTRIES})",
            archive.len()
        ));
    }

    let mut total_written: u64 = 0;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目 #{i} 失败: {e}"))?;
        let Some(rel_path) = entry.enclosed_name() else {
            continue;
        };
        if entry.size() > MAX_ZIP_ENTRY_BYTES {
            return Err(format!(
                "压缩包条目超出单文件大小上限 ({} > {MAX_ZIP_ENTRY_BYTES} 字节): {}",
                entry.size(),
                rel_path.display()
            ));
        }
        let out_path = dest_dir.join(rel_path);
        if entry.is_dir() {
            std::fs::create_dir_all(&out_path)
                .map_err(|e| format!("创建解压子目录失败 ({}): {e}", out_path.display()))?;
        } else {
            if let Some(parent) = out_path.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|e| format!("创建解压父目录失败 ({}): {e}", parent.display()))?;
            }
            let remaining = MAX_ZIP_TOTAL_BYTES.saturating_sub(total_written);
            let entry_cap = MAX_ZIP_ENTRY_BYTES.min(remaining);
            let mut limited = entry.take(entry_cap.saturating_add(1));
            let mut out_file = File::create(&out_path)
                .map_err(|e| format!("创建解压文件失败 ({}): {e}", out_path.display()))?;
            let written = io::copy(&mut limited, &mut out_file)
                .map_err(|e| format!("写入解压文件失败 ({}): {e}", out_path.display()))?;
            if written > entry_cap {
                drop(out_file);
                let _ = std::fs::remove_file(&out_path);
                if written > MAX_ZIP_ENTRY_BYTES {
                    return Err(format!(
                        "压缩包条目实际解压大小超出单文件上限 ({MAX_ZIP_ENTRY_BYTES} 字节): {}",
                        out_path.display()
                    ));
                }
                return Err(format!(
                    "压缩包总解压大小超出安全上限 ({MAX_ZIP_TOTAL_BYTES} 字节)"
                ));
            }
            total_written = total_written.saturating_add(written);
        }
    }
    Ok(())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst)
        .map_err(|e| format!("创建目录失败 ({}): {e}", dst.display()))?;
    let entries =
        std::fs::read_dir(src).map_err(|e| format!("读取目录失败 ({}): {e}", src.display()))?;
    for entry in entries.filter_map(Result::ok) {
        let s = entry.path();
        let d = dst.join(entry.file_name());
        if s.is_dir() {
            copy_dir_recursive(&s, &d)?;
        } else {
            std::fs::copy(&s, &d)
                .map_err(|e| format!("复制文件失败 ({} -> {}): {e}", s.display(), d.display()))?;
        }
    }
    Ok(())
}

fn find_file_recursive(root: &Path, file_name: &str) -> Option<PathBuf> {
    let direct = root.join(file_name);
    if direct.is_file() {
        return Some(direct);
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return None;
    };
    for entry in entries.filter_map(Result::ok) {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_file_recursive(&p, file_name)
        {
            return Some(found);
        }
    }
    None
}

fn fetch_branch_shallow(
    repo: &Repository,
    branch: &str,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str) + Sync),
) -> Result<git2::Oid, git2::Error> {
    let mut remote = repo.find_remote("origin")?;
    let refspec = format!("+refs/heads/{branch}:refs/remotes/origin/{branch}");
    let mut fo = build_fetch_options(Some(1), cancel, on_progress);
    remote.fetch(&[refspec.as_str()], Some(&mut fo), None)?;
    let remote_ref_name = format!("refs/remotes/origin/{branch}");
    repo.refname_to_id(&remote_ref_name)
}

fn shallow_clone_repo_json_only(
    repo_url: &str,
    repo_dir: &Path,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str) + Sync),
) -> Result<(), String> {
    check_cancelled(cancel)?;
    if repo_dir.exists() {
        let _ = std::fs::remove_dir_all(repo_dir);
    }
    std::fs::create_dir_all(repo_dir)
        .map_err(|e| format!("创建仓库目录失败 ({}): {e}", repo_dir.display()))?;

    let repo = Repository::init(repo_dir).map_err(|e| format!("初始化内置 Git 仓库失败: {e}"))?;
    let _ = repo.remote_delete("origin");
    repo.remote("origin", repo_url)
        .map_err(|e| format!("添加远程仓库失败: {e}"))?;

    on_progress("正在连接并拉取 release 分支...");
    tracing::info!(target: "bgi::repo", url = repo_url, "开始浅拉取脚本仓库 release 分支");
    // 优先拉取 release 分支（C# 默认），若不存在则回退 main
    let (branch, oid) = match fetch_branch_shallow(&repo, "release", cancel, on_progress) {
        Ok(oid) => ("release", oid),
        Err(rel_err) => {
            check_cancelled(cancel)?;
            on_progress("release 分支不可用，正在尝试 main 分支...");
            tracing::info!(target: "bgi::repo", url = repo_url, error = %rel_err, "release 拉取失败，回退 main");
            match fetch_branch_shallow(&repo, "main", cancel, on_progress) {
                Ok(oid) => ("main", oid),
                Err(main_err) => {
                    check_cancelled(cancel)?;
                    return Err(format!(
                        "拉取仓库失败: release=({rel_err}); main=({main_err})"
                    ));
                }
            }
        }
    };

    check_cancelled(cancel)?;
    on_progress(&format!("正在检出 {branch} 分支的 repo.json..."));
    let head_ref = format!("refs/heads/{branch}");
    repo.reference(&head_ref, oid, true, "shallow fetch")
        .map_err(|e| format!("更新本地分支引用失败: {e}"))?;
    repo.set_head(&head_ref)
        .map_err(|e| format!("设置 HEAD 失败: {e}"))?;

    // 仅检出 repo.json 到磁盘，不把几千个未订阅脚本铺到工作区
    let obj = repo
        .revparse_single("HEAD:repo.json")
        .map_err(|_| "远程仓库中未找到 repo.json".to_string())?;
    let blob = obj
        .peel_to_blob()
        .map_err(|e| format!("读取 repo.json 对象失败: {e}"))?;
    let bytes = blob.content();
    if bytes.is_empty() {
        return Err("远程仓库中的 repo.json 为空".to_string());
    }
    std::fs::write(repo_dir.join("repo.json"), bytes)
        .map_err(|e| format!("写入 repo.json 失败: {e}"))?;
    Ok(())
}

fn query_remote_head_sha(repo: &Repository, cancel: &AtomicBool) -> Result<Option<String>, String> {
    check_cancelled(cancel)?;
    let mut remote = repo
        .find_remote("origin")
        .map_err(|e| format!("读取 origin 远端失败: {e}"))?;
    let proxy = ProxyOptions::new();
    let mut callbacks = RemoteCallbacks::new();
    callbacks.transfer_progress(|_| !cancel.load(Ordering::Acquire));
    callbacks.sideband_progress(|_| !cancel.load(Ordering::Acquire));
    let conn = remote
        .connect_auth(Direction::Fetch, Some(callbacks), Some(proxy))
        .map_err(|e| {
            if cancel.load(Ordering::Acquire) {
                CANCELLED_MSG.to_string()
            } else {
                format!("连接远程仓库失败: {e}")
            }
        })?;
    check_cancelled(cancel)?;
    let list = conn.list().map_err(|e| format!("读取远程分支列表失败: {e}"))?;
    let sha = list
        .iter()
        .find(|h| h.name() == "refs/heads/release")
        .or_else(|| list.iter().find(|h| h.name() == "refs/heads/main"))
        .map(|h| h.oid().to_string());
    Ok(sha)
}

fn refresh_repo_updated_json(repo_dir: &Path, old_repo_json: Option<&str>) {
    let Some(new_json_path) = find_repo_json(repo_dir) else {
        return;
    };
    let Ok(new_content) = std::fs::read_to_string(&new_json_path) else {
        return;
    };
    let updated_json_path = repo_dir.join("repo_updated.json");
    let base_old = if updated_json_path.is_file() {
        std::fs::read_to_string(&updated_json_path).ok()
    } else {
        old_repo_json.map(ToOwned::to_owned)
    };

    let final_content = if let Some(old_c) = base_old
        && calculate_repo_overlap_ratio(&old_c, &new_content) >= 0.5
    {
        add_update_markers(&old_c, &new_content)
    } else {
        new_content
    };
    let _ = std::fs::write(updated_json_path, final_content);
}

struct TempDirGuard {
    path: PathBuf,
    active: bool,
}

impl TempDirGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, active: true }
    }

    fn disarm(&mut self) {
        self.active = false;
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        if self.active && self.path.exists() {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

fn replace_dir_atomically(new_dir: &Path, target_dir: &Path) -> Result<(), String> {
    if !new_dir.is_dir() {
        return Err(format!("待替换的新目录不存在: {}", new_dir.display()));
    }
    if !target_dir.exists() {
        return std::fs::rename(new_dir, target_dir).map_err(|e| {
            format!(
                "移动目录失败 ({} -> {}): {e}",
                new_dir.display(),
                target_dir.display()
            )
        });
    }
    let parent = target_dir
        .parent()
        .ok_or_else(|| format!("目标目录无父目录: {}", target_dir.display()))?;
    let name = target_dir
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("repo");
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let backup_dir = parent.join(format!(".{name}.bak_{nonce}"));
    std::fs::rename(target_dir, &backup_dir).map_err(|e| {
        format!(
            "备份旧目录失败 ({} -> {}): {e}",
            target_dir.display(),
            backup_dir.display()
        )
    })?;
    if let Err(err) = std::fs::rename(new_dir, target_dir) {
        // 立即回滚旧目录，避免新目录就位失败导致仓库丢失。
        let _ = std::fs::rename(&backup_dir, target_dir);
        return Err(format!(
            "替换目标目录失败 ({} -> {}): {err}",
            new_dir.display(),
            target_dir.display()
        ));
    }
    let _ = std::fs::remove_dir_all(&backup_dir);
    Ok(())
}

/// 同步/更新中央脚本仓库（无取消/无进度回调的兼容入口）。
pub fn update_center_repo(repos_dir: &Path, repo_url: &str) -> Result<(PathBuf, bool), String> {
    let never_cancel = AtomicBool::new(false);
    update_center_repo_with_progress(repos_dir, repo_url, &never_cancel, &|_| {})
}

/// 同步/更新中央脚本仓库（支持实时进度回调、随时取消与全程原子临时目录替换）。
/// 返回 `(仓库目录, 是否有新内容)`。
pub fn update_center_repo_with_progress(
    repos_dir: &Path,
    repo_url: &str,
    cancel: &AtomicBool,
    on_progress: &(dyn Fn(&str) + Sync),
) -> Result<(PathBuf, bool), String> {
    let started = Instant::now();
    let url = repo_url.trim();
    if url.is_empty() {
        return Err("仓库 URL 不能为空".to_string());
    }
    check_cancelled(cancel)?;
    tracing::info!(target: "bgi::repo", url, "开始更新脚本仓库");
    std::fs::create_dir_all(repos_dir)
        .map_err(|e| format!("创建 Repos 目录失败 ({}): {e}", repos_dir.display()))?;

    // 如果 URL 指向 .zip，直接走 HTTP ZIP 下载并用纯 Rust zip crate 按 UTF-8 解压
    if url.to_ascii_lowercase().ends_with(".zip") {
        on_progress("正在下载仓库压缩包...");
        let temp_dir = repos_dir.join("Temp");
        let _temp_guard = TempDirGuard::new(temp_dir.clone());
        let bytes = crate::http_client::http_get_bytes(url, 60_000)?;
        check_cancelled(cancel)?;
        on_progress("正在解压并导入仓库压缩包...");
        std::fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
        let zip_path = temp_dir.join("repo_download.zip");
        std::fs::write(&zip_path, bytes).map_err(|e| e.to_string())?;
        let res = import_local_repo_zip(repos_dir, &zip_path)?;
        tracing::info!(target: "bgi::repo", url, elapsed_ms = started.elapsed().as_millis(), "ZIP 仓库更新完成");
        return Ok((res, true));
    }

    let folder_name = get_repo_folder_name(repos_dir, Some(url));
    let mut repo_dir = repos_dir.join(&folder_name);
    let old_repo_json = find_repo_json(&repo_dir).and_then(|p| std::fs::read_to_string(p).ok());

    if !repo_dir.exists() || !is_git_repo_mode(&repo_dir) {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let temp_dir = repos_dir.join(format!("{folder_name}_temp_{nonce}"));
        let mut temp_guard = TempDirGuard::new(temp_dir.clone());
        shallow_clone_repo_json_only(url, &temp_dir, cancel, on_progress)?;
        check_cancelled(cancel)?;
        on_progress("正在原子替换仓库索引...");
        replace_dir_atomically(&temp_dir, &repo_dir)?;
        temp_guard.disarm();
        save_folder_mapping(repos_dir, url, &folder_name);
        refresh_repo_updated_json(&repo_dir, old_repo_json.as_deref());
        on_progress("正在构建索引...");
        tracing::info!(target: "bgi::repo", url, elapsed_ms = started.elapsed().as_millis(), "首次拉取脚本仓库完成");
        return Ok((repo_dir, true));
    }

    on_progress("正在检查本地与远端仓库版本...");
    let repo = Repository::open(&repo_dir)
        .map_err(|e| format!("打开本地仓库失败 ({}): {e}", repo_dir.display()))?;
    let current_origin = repo
        .find_remote("origin")
        .ok()
        .and_then(|r| r.url().ok().map(ToOwned::to_owned))
        .unwrap_or_default();
    if current_origin != url {
        drop(repo);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let temp_dir = repos_dir.join(format!("{folder_name}_temp_{nonce}"));
        let mut temp_guard = TempDirGuard::new(temp_dir.clone());
        on_progress("仓库源已变更，正在拉取新索引...");
        shallow_clone_repo_json_only(url, &temp_dir, cancel, on_progress)?;
        check_cancelled(cancel)?;

        let new_json = find_repo_json(&temp_dir)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let overlap = old_repo_json
            .as_deref()
            .map(|o| calculate_repo_overlap_ratio(o, &new_json))
            .unwrap_or(0.0);

        on_progress("正在原子切换仓库目录...");
        if overlap >= 0.5 {
            replace_dir_atomically(&temp_dir, &repo_dir)?;
            temp_guard.disarm();
            save_folder_mapping(repos_dir, url, &folder_name);
        } else {
            let base = derive_base_folder_name(url.trim_end_matches('/'));
            let unique = generate_unique_folder_name(repos_dir, &base);
            let new_repo_dir = repos_dir.join(&unique);
            std::fs::rename(&temp_dir, &new_repo_dir).map_err(|e| e.to_string())?;
            temp_guard.disarm();
            repo_dir = new_repo_dir;
            save_folder_mapping(repos_dir, url, &unique);
        }
        refresh_repo_updated_json(&repo_dir, old_repo_json.as_deref());
        on_progress("正在构建索引...");
        tracing::info!(target: "bgi::repo", url, elapsed_ms = started.elapsed().as_millis(), "换源更新脚本仓库完成");
        return Ok((repo_dir, true));
    }

    // 比对远程分支 SHA 与本地 HEAD SHA
    let local_sha = repo
        .head()
        .ok()
        .and_then(|h| h.target())
        .map(|oid| oid.to_string())
        .unwrap_or_default();
    on_progress("正在比对远端版本...");
    let remote_sha = query_remote_head_sha(&repo, cancel)?.unwrap_or_default();
    drop(repo);

    if !remote_sha.is_empty() && remote_sha == local_sha && find_repo_json(&repo_dir).is_some() {
        tracing::info!(target: "bgi::repo", url, elapsed_ms = started.elapsed().as_millis(), "脚本仓库已是最新");
        return Ok((repo_dir, false));
    }

    // 远程有更新：先拉取到临时目录，再原子替换旧仓库，失败/取消绝不破坏本地现有索引
    let saved_updated = std::fs::read_to_string(repo_dir.join("repo_updated.json")).ok();
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let temp_dir = repos_dir.join(format!("{folder_name}_temp_{nonce}"));
    let mut temp_guard = TempDirGuard::new(temp_dir.clone());
    shallow_clone_repo_json_only(url, &temp_dir, cancel, on_progress)?;
    check_cancelled(cancel)?;
    on_progress("正在原子替换仓库索引...");
    replace_dir_atomically(&temp_dir, &repo_dir)?;
    temp_guard.disarm();
    if let Some(prev_updated) = saved_updated
        && let Some(new_json_path) = find_repo_json(&repo_dir)
        && let Ok(new_c) = std::fs::read_to_string(&new_json_path)
    {
        let merged = if calculate_repo_overlap_ratio(&prev_updated, &new_c) >= 0.5 {
            add_update_markers(&prev_updated, &new_c)
        } else {
            new_c
        };
        let _ = std::fs::write(repo_dir.join("repo_updated.json"), merged);
    } else {
        refresh_repo_updated_json(&repo_dir, old_repo_json.as_deref());
    }
    on_progress("正在构建索引...");
    tracing::info!(target: "bgi::repo", url, elapsed_ms = started.elapsed().as_millis(), "增量更新脚本仓库完成");
    Ok((repo_dir, true))
}

/// 导入本地 `.zip` 脚本仓库压缩包（纯 Rust `zip` crate，原生 UTF-8 中文文件名）。
pub fn import_local_repo_zip(repos_dir: &Path, zip_path: &Path) -> Result<PathBuf, String> {
    if !zip_path.is_file() {
        return Err(format!("找不到压缩包: {}", zip_path.display()));
    }
    let temp_root = repos_dir.join("Temp");
    let unzip_dir = temp_root.join("importZipFile");
    if temp_root.exists() {
        let _ = std::fs::remove_dir_all(&temp_root);
    }
    let _temp_guard = TempDirGuard::new(temp_root.clone());

    let result = (|| -> Result<PathBuf, String> {
        extract_zip_utf8(zip_path, &unzip_dir)?;
        let repo_json_path = find_file_recursive(&unzip_dir, "repo.json")
            .ok_or_else(|| "压缩包内未找到 repo.json，不是有效的脚本仓库包".to_string())?;
        let extracted_repo_dir = repo_json_path
            .parent()
            .ok_or_else(|| "无法定位解压后的仓库根目录".to_string())?;
        let new_json_content = std::fs::read_to_string(&repo_json_path)
            .map_err(|e| format!("读取 repo.json 失败: {e}"))?;

        let mut best_folder: Option<String> = None;
        let mut best_overlap = 0.0f64;
        if repos_dir.is_dir() {
            for entry in std::fs::read_dir(repos_dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if !path.is_dir() {
                    continue;
                }
                let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                if name == "Temp" {
                    continue;
                }
                let existing_content = load_effective_repo_json_path(&path)
                    .and_then(|p| std::fs::read_to_string(p).ok());
                if let Some(content) = existing_content {
                    let ratio = calculate_repo_overlap_ratio(&content, &new_json_content);
                    if ratio > best_overlap {
                        best_overlap = ratio;
                        best_folder = Some(name.to_string());
                    }
                }
            }
        }

        let target_folder = if best_overlap >= 0.5
            && let Some(matched) = best_folder
        {
            matched
        } else if !repos_dir.join(CENTER_REPO_FOLDER).exists() {
            CENTER_REPO_FOLDER.to_string()
        } else {
            generate_unique_folder_name(repos_dir, CENTER_REPO_FOLDER)
        };

        let target_path = repos_dir.join(&target_folder);
        let old_content = load_effective_repo_json_path(&target_path)
            .and_then(|p| std::fs::read_to_string(p).ok());
        let staged_dir = temp_root.join("staged_repo");
        copy_dir_recursive(extracted_repo_dir, &staged_dir)?;
        replace_dir_atomically(&staged_dir, &target_path)?;
        refresh_repo_updated_json(&target_path, old_content.as_deref());
        Ok(target_path)
    })();

    result
}

pub fn reset_repo_dir(repos_dir: &Path, repo_url: Option<&str>) -> Result<(), String> {
    let folder = get_repo_folder_name(repos_dir, repo_url);
    let target = repos_dir.join(folder);
    if target.exists() {
        std::fs::remove_dir_all(&target)
            .map_err(|e| format!("清理仓库目录失败 ({}): {e}", target.display()))?;
    }
    if let Some(url) = repo_url {
        remove_folder_mapping(repos_dir, url);
    }
    Ok(())
}

#[cfg(test)]
mod atomic_swap_tests {
    use super::*;

    fn test_dir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("bgi-updater-{tag}-{}-{nonce}", std::process::id()))
    }

    #[test]
    fn temp_dir_guard_cleans_on_drop_and_respects_disarm() {
        let root = test_dir("guard");
        let drop_target = root.join("remove_me");
        let keep_target = root.join("keep_me");
        std::fs::create_dir_all(&drop_target).unwrap();
        std::fs::create_dir_all(&keep_target).unwrap();
        {
            let _g = TempDirGuard::new(drop_target.clone());
        }
        {
            let mut g = TempDirGuard::new(keep_target.clone());
            g.disarm();
        }
        assert!(!drop_target.exists());
        assert!(keep_target.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn replace_dir_atomically_preserves_old_on_failure_and_leaves_no_backup_on_success() {
        let root = test_dir("swap");
        let target = root.join("repo");
        let missing = root.join("does_not_exist");
        let new_dir = root.join("new_repo");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("version.txt"), "old").unwrap();

        assert!(replace_dir_atomically(&missing, &target).is_err());
        assert_eq!(std::fs::read_to_string(target.join("version.txt")).unwrap(), "old");

        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(new_dir.join("version.txt"), "new").unwrap();
        replace_dir_atomically(&new_dir, &target).unwrap();
        assert_eq!(std::fs::read_to_string(target.join("version.txt")).unwrap(), "new");
        assert!(!new_dir.exists());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn format_transfer_progress_formats_percent_and_mb() {
        let msg = format_transfer_progress(1200, 4800, 25 * 1024 * 1024);
        assert!(msg.contains("1200/4800"));
        assert!(msg.contains("25.0 MB"));
        assert!(msg.contains("25%"));
        let unknown = format_transfer_progress(50, 0, 1024 * 1024);
        assert!(unknown.contains("50"));
        assert!(unknown.contains("1.0 MB"));
    }

    #[test]
    fn update_center_repo_with_progress_aborts_immediately_when_cancelled() {
        let root = test_dir("cancel");
        let existing = root.join(CENTER_REPO_FOLDER);
        std::fs::create_dir_all(&existing).unwrap();
        std::fs::write(existing.join("repo.json"), "{\"indexes\":[]}").unwrap();
        let cancel = AtomicBool::new(true);
        let res = update_center_repo_with_progress(
            &root,
            "https://cnb.cool/bettergi/bettergi-scripts-list",
            &cancel,
            &|_| {},
        );
        assert_eq!(res.unwrap_err(), CANCELLED_MSG);
        assert!(existing.join("repo.json").is_file());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}
