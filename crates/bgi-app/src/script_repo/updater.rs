use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::index::{add_update_markers, calculate_repo_overlap_ratio, load_effective_repo_json_path};
use super::{
    CENTER_REPO_FOLDER, derive_base_folder_name, find_repo_json, generate_unique_folder_name,
    get_repo_folder_name, is_git_repo_mode, remove_folder_mapping, save_folder_mapping,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub(crate) fn run_hidden_cmd(program: &str, args: &[&str], cwd: Option<&Path>) -> Result<std::process::Output, String> {
    let mut cmd = Command::new(program);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    cmd.output()
        .map_err(|e| format!("启动 {program} 失败: {e}"))
}

fn git_cmd(repo_dir: &Path, args: &[&str]) -> Result<std::process::Output, String> {
    let mut full_args = vec![
        "-c",
        "http.proxy=",
        "-c",
        "https.proxy=",
        "-c",
        "core.longpaths=true",
        "-c",
        "safe.directory=*",
    ];
    full_args.extend_from_slice(args);
    run_hidden_cmd("git", &full_args, Some(repo_dir))
}

fn git_available() -> bool {
    run_hidden_cmd("git", &["--version"], None)
        .is_ok_and(|o| o.status.success())
}

fn extract_zip_with_tar(zip_path: &Path, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir)
        .map_err(|e| format!("创建解压目录失败 ({}): {e}", dest_dir.display()))?;
    let zip_str = zip_path.to_string_lossy().into_owned();
    let dest_str = dest_dir.to_string_lossy().into_owned();
    let tar_bin = if Path::new(r"C:\Windows\System32\tar.exe").is_file() {
        r"C:\Windows\System32\tar.exe"
    } else {
        "tar"
    };
    let out = run_hidden_cmd(tar_bin, &["-xf", &zip_str, "-C", &dest_str], None)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!("解压压缩包失败: {}", stderr.trim()));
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

fn shallow_clone_repo_json_only(repo_url: &str, repo_dir: &Path) -> Result<(), String> {
    if repo_dir.exists() {
        let _ = std::fs::remove_dir_all(repo_dir);
    }
    std::fs::create_dir_all(repo_dir)
        .map_err(|e| format!("创建仓库目录失败 ({}): {e}", repo_dir.display()))?;

    let init_out = git_cmd(repo_dir, &["init"])?;
    if !init_out.status.success() {
        return Err(format!(
            "git init 失败: {}",
            String::from_utf8_lossy(&init_out.stderr).trim()
        ));
    }

    let _ = git_cmd(repo_dir, &["remote", "remove", "origin"]);
    let add_out = git_cmd(repo_dir, &["remote", "add", "origin", repo_url])?;
    if !add_out.status.success() {
        return Err(format!(
            "git remote add 失败: {}",
            String::from_utf8_lossy(&add_out.stderr).trim()
        ));
    }

    // 优先拉取 release 分支（C# 默认），若不存在则回退 main
    let mut branch = "release";
    let fetch_rel = git_cmd(
        repo_dir,
        &[
            "fetch",
            "--depth=1",
            "--no-tags",
            "origin",
            "+refs/heads/release:refs/remotes/origin/release",
        ],
    )?;
    if !fetch_rel.status.success() {
        branch = "main";
        let fetch_main = git_cmd(
            repo_dir,
            &[
                "fetch",
                "--depth=1",
                "--no-tags",
                "origin",
                "+refs/heads/main:refs/remotes/origin/main",
            ],
        )?;
        if !fetch_main.status.success() {
            return Err(format!(
                "拉取仓库失败: {}",
                String::from_utf8_lossy(&fetch_rel.stderr).trim()
            ));
        }
    }

    let remote_ref = format!("refs/remotes/origin/{branch}");
    let head_ref = format!("refs/heads/{branch}");
    let _ = git_cmd(repo_dir, &["update-ref", &head_ref, &remote_ref]);
    let _ = git_cmd(repo_dir, &["symbolic-ref", "HEAD", &head_ref]);

    // 仅检出 repo.json 到磁盘，不把几千个未订阅脚本铺到工作区
    let show_out = git_cmd(repo_dir, &["show", "HEAD:repo.json"])?;
    if show_out.status.success() && !show_out.stdout.is_empty() {
        std::fs::write(repo_dir.join("repo.json"), &show_out.stdout)
            .map_err(|e| format!("写入 repo.json 失败: {e}"))?;
    } else {
        return Err("远程仓库中未找到 repo.json".to_string());
    }
    Ok(())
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

/// 同步/更新中央脚本仓库（对齐 C# `UpdateCenterRepoByGitCore`），返回 `(仓库目录, 是否有新内容)`。
pub fn update_center_repo(repos_dir: &Path, repo_url: &str) -> Result<(PathBuf, bool), String> {
    let url = repo_url.trim();
    if url.is_empty() {
        return Err("仓库 URL 不能为空".to_string());
    }
    std::fs::create_dir_all(repos_dir)
        .map_err(|e| format!("创建 Repos 目录失败 ({}): {e}", repos_dir.display()))?;

    // 如果 URL 指向 .zip 或本地没有 git，直接走 HTTP ZIP 下载导入
    if url.to_ascii_lowercase().ends_with(".zip") || !git_available() {
        let zip_url = if url.to_ascii_lowercase().ends_with(".zip") {
            url.to_string()
        } else {
            format!("{}/archive/refs/heads/release.zip", url.trim_end_matches('/'))
        };
        let bytes = crate::http_client::http_get_bytes(&zip_url, 60_000)?;
        let temp_dir = repos_dir.join("Temp");
        std::fs::create_dir_all(&temp_dir).map_err(|e| e.to_string())?;
        let zip_path = temp_dir.join("repo_download.zip");
        std::fs::write(&zip_path, bytes).map_err(|e| e.to_string())?;
        let res = import_local_repo_zip(repos_dir, &zip_path)?;
        return Ok((res, true));
    }

    let folder_name = get_repo_folder_name(repos_dir, Some(url));
    let mut repo_dir = repos_dir.join(&folder_name);
    let old_repo_json = find_repo_json(&repo_dir).and_then(|p| std::fs::read_to_string(p).ok());

    if !repo_dir.exists() || !is_git_repo_mode(&repo_dir) {
        shallow_clone_repo_json_only(url, &repo_dir)?;
        save_folder_mapping(repos_dir, url, &folder_name);
        refresh_repo_updated_json(&repo_dir, old_repo_json.as_deref());
        return Ok((repo_dir, true));
    }

    // 检查 origin URL 是否发生变化
    let origin_out = git_cmd(&repo_dir, &["remote", "get-url", "origin"])?;
    let current_origin = String::from_utf8_lossy(&origin_out.stdout).trim().to_string();
    if current_origin != url {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let temp_dir = repos_dir.join(format!("{folder_name}_temp_{nonce}"));
        shallow_clone_repo_json_only(url, &temp_dir)?;

        let new_json = find_repo_json(&temp_dir)
            .and_then(|p| std::fs::read_to_string(p).ok())
            .unwrap_or_default();
        let overlap = old_repo_json
            .as_deref()
            .map(|o| calculate_repo_overlap_ratio(o, &new_json))
            .unwrap_or(0.0);

        if overlap >= 0.5 {
            let _ = std::fs::remove_dir_all(&repo_dir);
            std::fs::rename(&temp_dir, &repo_dir).map_err(|e| e.to_string())?;
            save_folder_mapping(repos_dir, url, &folder_name);
        } else {
            let base = derive_base_folder_name(url.trim_end_matches('/'));
            let unique = generate_unique_folder_name(repos_dir, &base);
            let new_repo_dir = repos_dir.join(&unique);
            std::fs::rename(&temp_dir, &new_repo_dir).map_err(|e| e.to_string())?;
            repo_dir = new_repo_dir;
            save_folder_mapping(repos_dir, url, &unique);
        }
        refresh_repo_updated_json(&repo_dir, old_repo_json.as_deref());
        return Ok((repo_dir, true));
    }

    // 比对远程分支 SHA 与本地 HEAD SHA
    let local_sha = git_cmd(&repo_dir, &["rev-parse", "HEAD"])
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();

    let ls_out = git_cmd(&repo_dir, &["ls-remote", "origin", "refs/heads/release", "refs/heads/main"])?;
    let ls_text = String::from_utf8_lossy(&ls_out.stdout);
    let remote_sha = ls_text
        .lines()
        .find(|l| l.contains("refs/heads/release"))
        .or_else(|| ls_text.lines().find(|l| l.contains("refs/heads/main")))
        .and_then(|l| l.split_whitespace().next())
        .unwrap_or("")
        .to_string();

    if !remote_sha.is_empty() && remote_sha == local_sha && find_repo_json(&repo_dir).is_some() {
        return Ok((repo_dir, false));
    }

    // 远程有更新：直接浅拉取并刷新 repo.json 与 repo_updated.json
    let saved_updated = std::fs::read_to_string(repo_dir.join("repo_updated.json")).ok();
    shallow_clone_repo_json_only(url, &repo_dir)?;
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
    Ok((repo_dir, true))
}

/// 导入本地 `.zip` 脚本仓库压缩包（对齐 C# `ImportLocalRepoZipCore`）。
pub fn import_local_repo_zip(repos_dir: &Path, zip_path: &Path) -> Result<PathBuf, String> {
    if !zip_path.is_file() {
        return Err(format!("找不到压缩包: {}", zip_path.display()));
    }
    let temp_root = repos_dir.join("Temp");
    let unzip_dir = temp_root.join("importZipFile");
    if temp_root.exists() {
        let _ = std::fs::remove_dir_all(&temp_root);
    }

    let result = (|| -> Result<PathBuf, String> {
        extract_zip_with_tar(zip_path, &unzip_dir)?;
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
        if target_path.exists() {
            let _ = std::fs::remove_dir_all(&target_path);
        }
        copy_dir_recursive(extracted_repo_dir, &target_path)?;
        refresh_repo_updated_json(&target_path, old_content.as_deref());
        Ok(target_path)
    })();

    if temp_root.exists() {
        let _ = std::fs::remove_dir_all(&temp_root);
    }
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
