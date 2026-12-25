//! 原生 Rust 脚本仓库与订阅管理引擎（对齐 C# `ScriptRepoUpdater`）。
//!
//! 职责：
//! - 渠道解析与 `Repos/repo_folder_mapping.json` 管理 (`mod.rs`)
//! - `repo.json` / `repo_updated.json` 索引解析、重合度计算与 `User/Subscriptions/*.json` (`index.rs`)
//! - Git 无代理浅拉取（零工作区污染，仅检出 `repo.json`）与离线 ZIP 导入 (`updater.rs`)
//! - 订阅检出、`js` `savedFiles` 备份还原与 `packages/` 依赖自动解析 (`checkout.rs`)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bgi_control::ScriptRepoConfig;

pub mod checkout;
pub mod index;
pub mod updater;
#[cfg(test)]
mod tests;

pub const CENTER_REPO_FOLDER: &str = "bettergi-scripts-list";
pub const CHANNEL_CNB_URL: &str = "https://cnb.cool/bettergi/bettergi-scripts-list";
pub const CHANNEL_GITHUB_URL: &str = "https://github.com/babalae/bettergi-scripts-list";

pub fn resolve_repo_url(cfg: &ScriptRepoConfig) -> Option<String> {
    match cfg.selected_channel.trim() {
        "" | "CNB" => Some(CHANNEL_CNB_URL.to_string()),
        "GitHub" => Some(CHANNEL_GITHUB_URL.to_string()),
        "Custom" | "自定义" => {
            let u = cfg.custom_repo_url.trim();
            if u.is_empty() || u == "https://example.com/custom-repo" {
                None
            } else {
                Some(u.to_string())
            }
        }
        _ => Some(CHANNEL_CNB_URL.to_string()),
    }
}

pub fn derive_base_folder_name(trimmed_url: &str) -> String {
    let without_query = trimmed_url.split('?').next().unwrap_or(trimmed_url);
    let last = without_query
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("");
    let stem = last
        .strip_suffix(".git")
        .or_else(|| last.strip_suffix(".GIT"))
        .unwrap_or(last);
    let sanitized: String = stem
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect();
    if sanitized.is_empty() {
        CENTER_REPO_FOLDER.to_string()
    } else {
        sanitized
    }
}

pub fn load_folder_mapping(repos_dir: &Path) -> BTreeMap<String, String> {
    let path = repos_dir.join("repo_folder_mapping.json");
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

pub fn save_folder_mapping(repos_dir: &Path, url: &str, folder_name: &str) {
    let _ = std::fs::create_dir_all(repos_dir);
    let mut mapping = load_folder_mapping(repos_dir);
    mapping.insert(url.trim_end_matches('/').to_string(), folder_name.to_string());
    if let Ok(json) = serde_json::to_string_pretty(&mapping) {
        let _ = std::fs::write(repos_dir.join("repo_folder_mapping.json"), json);
    }
}

pub fn remove_folder_mapping(repos_dir: &Path, url: &str) {
    let path = repos_dir.join("repo_folder_mapping.json");
    let mut mapping = load_folder_mapping(repos_dir);
    if mapping.remove(url.trim_end_matches('/')).is_some()
        && let Ok(json) = serde_json::to_string_pretty(&mapping)
    {
        let _ = std::fs::write(path, json);
    }
}

pub fn get_repo_folder_name(repos_dir: &Path, repo_url: Option<&str>) -> String {
    let Some(url) = repo_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return CENTER_REPO_FOLDER.to_string();
    };
    let trimmed = url.trim_end_matches('/');
    let mapping = load_folder_mapping(repos_dir);
    if let Some(saved) = mapping.get(trimmed).filter(|s| !s.is_empty()) {
        return saved.clone();
    }
    derive_base_folder_name(trimmed)
}

pub fn active_repo_dir(repos_dir: &Path, cfg: &ScriptRepoConfig) -> PathBuf {
    let url = resolve_repo_url(cfg);
    let folder = get_repo_folder_name(repos_dir, url.as_deref());
    repos_dir.join(folder)
}

pub fn generate_unique_folder_name(repos_dir: &Path, base_name: &str) -> String {
    for i in 1..100 {
        let cand = format!("{base_name}_{i}");
        if !repos_dir.join(&cand).exists() {
            return cand;
        }
    }
    let ticks = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("{base_name}_{ticks}")
}

pub fn is_git_repo_mode(repo_dir: &Path) -> bool {
    repo_dir.join(".git").exists() && !repo_dir.join("repo").is_dir()
}

pub fn find_repo_json(repo_dir: &Path) -> Option<PathBuf> {
    let direct = repo_dir.join("repo.json");
    if direct.is_file() {
        return Some(direct);
    }
    let nested = repo_dir.join("repo").join("repo.json");
    if nested.is_file() {
        return Some(nested);
    }
    None
}

#[cfg(test)]
mod channel_tests {
    use super::*;

    #[test]
    fn resolve_repo_url_handles_cnb_github_custom_and_fallback() {
        let mut cfg = ScriptRepoConfig::default();
        cfg.selected_channel = "".into();
        assert_eq!(resolve_repo_url(&cfg).as_deref(), Some(CHANNEL_CNB_URL));
        cfg.selected_channel = "CNB".into();
        assert_eq!(resolve_repo_url(&cfg).as_deref(), Some(CHANNEL_CNB_URL));
        cfg.selected_channel = "GitHub".into();
        assert_eq!(resolve_repo_url(&cfg).as_deref(), Some(CHANNEL_GITHUB_URL));

        for ch in ["Custom", "自定义"] {
            cfg.selected_channel = ch.into();
            cfg.custom_repo_url = "".into();
            assert_eq!(resolve_repo_url(&cfg), None);
            cfg.custom_repo_url = "https://example.com/custom-repo".into();
            assert_eq!(resolve_repo_url(&cfg), None);
            cfg.custom_repo_url = "https://git.example.org/me/scripts.git".into();
            assert_eq!(
                resolve_repo_url(&cfg).as_deref(),
                Some("https://git.example.org/me/scripts.git")
            );
        }

        cfg.selected_channel = "Unknown".into();
        assert_eq!(resolve_repo_url(&cfg).as_deref(), Some(CHANNEL_CNB_URL));
    }
}
