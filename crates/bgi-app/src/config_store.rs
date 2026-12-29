use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use bgi_control::CoreConfig;

static DATA_ROOT: OnceLock<PathBuf> = OnceLock::new();
static CUSTOM_DATA_DIR: OnceLock<bool> = OnceLock::new();

pub fn sanitize_profile_name(name: &str) -> String {
    let cleaned: String = name
        .trim()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "default".to_string()
    } else {
        cleaned
    }
}

/// Resolves per-instance data root against `app_root`.
/// Relative `--data-dir` / `BGI_DATA_DIR` values are anchored to `app_root` instead of process CWD.
fn resolve_data_root(
    base_app_root: &Path,
    profile: Option<&str>,
    data_dir: Option<&str>,
    env_data_dir: Option<&str>,
) -> (PathBuf, bool) {
    let anchor = |raw: &str| {
        let p = PathBuf::from(raw.trim());
        if p.is_absolute() {
            p
        } else {
            base_app_root.join(p)
        }
    };
    if let Some(dir) = data_dir.filter(|s| !s.trim().is_empty()) {
        (anchor(dir), true)
    } else if let Some(dir) = env_data_dir.filter(|s| !s.trim().is_empty()) {
        (anchor(dir), true)
    } else if let Some(name) = profile.filter(|s| !s.trim().is_empty()) {
        let safe = sanitize_profile_name(name);
        (base_app_root.join("profiles").join(&safe), true)
    } else {
        (base_app_root.join("profiles").join("default"), false)
    }
}

/// Initializes per-instance data root for `User/` (including `User/log/`).
/// Precedence: `--data-dir` > `BGI_DATA_DIR` > `--profile <name>` > `app_root()/profiles/default`.
pub fn init_data_dir(profile: Option<&str>, data_dir: Option<&str>) {
    let env_dir = std::env::var("BGI_DATA_DIR").ok();
    let (root, is_custom) =
        resolve_data_root(&app_root(), profile, data_dir, env_dir.as_deref());
    let _ = DATA_ROOT.set(root);
    let _ = CUSTOM_DATA_DIR.set(is_custom);
}

pub fn data_root() -> PathBuf {
    DATA_ROOT.get().cloned().unwrap_or_else(app_root)
}

pub fn has_custom_data_dir() -> bool {
    CUSTOM_DATA_DIR.get().copied().unwrap_or(false)
}

pub fn app_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        if let Some(target_dir) = exe_dir.parent()
            && target_dir.file_name().is_some_and(|n| n == "target")
            && let Some(ws_root) = target_dir.parent()
            && ws_root.join("Cargo.toml").is_file()
        {
            return ws_root.to_path_buf();
        }
        return exe_dir.to_path_buf();
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn user_dir() -> PathBuf {
    data_root().join("User")
}

pub fn repos_dir() -> PathBuf {
    app_root().join("Repos")
}

pub fn config_path() -> PathBuf {
    user_dir().join("core_config.json")
}

fn copy_dir_if_missing(src: &Path, dst: &Path) {
    if !src.is_dir() {
        return;
    }
    let _ = fs::create_dir_all(dst);
    let Ok(entries) = fs::read_dir(src) else {
        return;
    };
    for entry in entries.filter_map(Result::ok) {
        let s_path = entry.path();
        let d_path = dst.join(entry.file_name());
        if s_path.is_dir() {
            copy_dir_if_missing(&s_path, &d_path);
        } else if !d_path.exists() {
            let _ = fs::copy(&s_path, &d_path);
        }
    }
}

/// 将旧版根目录 `<legacy_root>/log/execution_records/` 无损复制至 `<user_dir>/log/execution_records/`（不覆盖已存在文件）。
pub(crate) fn migrate_legacy_execution_records(legacy_root: &Path, user_dir: &Path) {
    let legacy_dir = legacy_root.join("log").join("execution_records");
    let unified_dir = user_dir.join("log").join("execution_records");
    if legacy_dir == unified_dir {
        return;
    }
    copy_dir_if_missing(&legacy_dir, &unified_dir);
}

fn migrate_legacy_user_dir(exe_dir: &Path, root: &Path, udir: &Path) {
    if exe_dir == root {
        return;
    }
    let legacy_user = exe_dir.join("User");
    let new_cfg = udir.join("core_config.json");
    if !legacy_user.is_dir() || new_cfg.exists() {
        return;
    }
    for folder in [
        "ScriptGroup",
        "JsScript",
        "KeyMouseScript",
        "AutoFight",
        "AutoPathing",
        "AutoGeniusInvokation",
        "Subscriptions",
    ] {
        copy_dir_if_missing(&legacy_user.join(folder), &udir.join(folder));
    }
    for file_name in ["core_config.json", "next_scheduled_task.json"] {
        let src = legacy_user.join(file_name);
        let dst = udir.join(file_name);
        if src.is_file() && !dst.exists() {
            let _ = fs::copy(&src, &dst);
        }
    }
    if let Ok(entries) = fs::read_dir(&legacy_user) {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("pick_") && name.ends_with(".txt") {
                let src = entry.path();
                let dst = udir.join(&name);
                if src.is_file() && !dst.exists() {
                    let _ = fs::copy(&src, &dst);
                }
            }
        }
    }
}

pub fn ensure_app_directories_and_migrate() {
    let root = app_root();
    let udir = user_dir();
    let rdir = repos_dir();
    for sub in [
        "AutoPathing",
        "JsScript",
        "AutoFight",
        "AutoGeniusInvokation",
        "ScriptGroup",
        "KeyMouseScript",
        "Subscriptions",
    ] {
        let _ = fs::create_dir_all(udir.join(sub));
    }
    let _ = fs::create_dir_all(&rdir);
    migrate_legacy_execution_records(&root, &udir);

    // 首次从旧的 <exe_dir>/User（如 target/debug/User）无损迁移用户配置组与脚本
    if !has_custom_data_dir()
        && let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        migrate_legacy_user_dir(exe_dir, &root, &udir);
    }
}

fn is_external_repo_or_csharp_path(raw: &str) -> bool {
    Path::new(raw).components().any(|comp| match comp {
        std::path::Component::Normal(s) => {
            let lower = s.to_string_lossy().to_ascii_lowercase();
            matches!(
                lower.as_str(),
                "better-genshin-impact" | "bettergi-scripts-list" | "bgi_publish"
            )
        }
        _ => false,
    })
}

fn sanitize_external_paths_with_roots(config: &mut CoreConfig, root: &Path, udir: &Path) {
    let pathing_trimmed = config.pathing_dir.trim();
    if pathing_trimmed.is_empty()
        || is_external_repo_or_csharp_path(pathing_trimmed)
        || !Path::new(pathing_trimmed).is_dir()
    {
        let own_pathing = udir.join("AutoPathing");
        let _ = fs::create_dir_all(&own_pathing);
        config.pathing_dir = own_pathing.to_string_lossy().into_owned();
    }
    let assets_trimmed = config.assets_dir.trim();
    if assets_trimmed.is_empty()
        || is_external_repo_or_csharp_path(assets_trimmed)
        || !Path::new(assets_trimmed).is_dir()
    {
        let own_assets = root.join("assets");
        if own_assets.is_dir() {
            config.assets_dir = own_assets.to_string_lossy().into_owned();
        }
    }
}

pub fn sanitize_external_paths(config: &mut CoreConfig) {
    sanitize_external_paths_with_roots(config, &app_root(), &user_dir());
}

pub fn load_config(path: &Path) -> Result<CoreConfig, String> {
    if !path.exists() {
        return Ok(CoreConfig::default());
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("读取配置文件失败 ({}): {error}", path.display()))?;
    let mut config: CoreConfig = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析配置文件失败 ({}): {error}", path.display()))?;
    config
        .task_limits
        .validate()
        .map_err(|error| format!("配置文件任务限制无效: {error}"))?;
    if let Some(old_backend) = config.normalize_ocr_backend() {
        tracing::warn!(
            old_backend = %old_backend,
            "OCR 推理后端已移除 OpenCV DNN，已将旧配置 ocr_backend={old_backend:?} 归一化为 \"ort\""
        );
    }
    config.normalize_one_dragon_profiles();
    Ok(config)
}

pub fn load_initial_config(path: &Path) -> (CoreConfig, Option<String>) {
    match load_config(path) {
        Ok(mut config) => {
            sanitize_external_paths(&mut config);
            (config, None)
        }
        Err(error) => {
            let mut config = CoreConfig::default();
            sanitize_external_paths(&mut config);
            (config, Some(error))
        }
    }
}

pub fn save_config(path: &Path, config: &CoreConfig) -> Result<(), String> {
    config
        .task_limits
        .validate()
        .map_err(|error| format!("拒绝保存无效任务限制: {error}"))?;
    let parent = path
        .parent()
        .ok_or_else(|| "配置文件路径没有父目录".to_string())?;
    fs::create_dir_all(parent)
        .map_err(|error| format!("创建配置目录失败 ({}): {error}", parent.display()))?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp_path = parent.join(format!(
        ".{}.{nonce}.{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("config"),
        std::process::id()
    ));
    let result = (|| {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)
            .map_err(|error| format!("创建临时配置失败: {error}"))?;
        let mut writer = BufWriter::new(file);
        serde_json::to_writer_pretty(&mut writer, config)
            .map_err(|error| format!("序列化配置失败: {error}"))?;
        writer
            .flush()
            .map_err(|error| format!("写入配置失败: {error}"))?;
        writer
            .get_ref()
            .sync_all()
            .map_err(|error| format!("同步配置失败: {error}"))?;
        drop(writer);
        fs::rename(&temp_path, path)
            .map_err(|error| format!("替换配置失败 ({}): {error}", path.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp_path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_dir(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "bettergi-rs-config-{tag}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_legacy_and_corrupt_configs_are_handled_explicitly() {
        let dir = test_dir("load");
        let path = dir.join("core_config.json");
        assert_eq!(load_config(&path).unwrap(), CoreConfig::default());

        let mut legacy = serde_json::to_value(CoreConfig::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("task_limits");
        fs::write(&path, serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(
            load_config(&path).unwrap().task_limits,
            bgi_control::TaskLimitsConfig::default()
        );
        let (loaded, error) = load_initial_config(&path);
        let mut expected_loaded = load_config(&path).unwrap();
        sanitize_external_paths(&mut expected_loaded);
        assert_eq!(loaded, expected_loaded);
        assert_eq!(error, None);

        fs::write(&path, b"{broken").unwrap();
        assert!(load_config(&path).is_err());
        let (fallback, error) = load_initial_config(&path);
        let mut expected_fallback = CoreConfig::default();
        sanitize_external_paths(&mut expected_fallback);
        assert_eq!(fallback, expected_fallback);
        assert!(error.is_some());
        assert_eq!(fs::read(&path).unwrap(), b"{broken");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_is_atomic_round_trip_and_rejects_invalid_limits() {
        let dir = test_dir("save");
        let path = dir.join("core_config.json");
        let mut config = CoreConfig {
            preferred_process: "YuanShen.exe".into(),
            task_limits: bgi_control::TaskLimitsConfig {
                reward_claim_max_clicks: 12,
                ..bgi_control::TaskLimitsConfig::default()
            },
            ..CoreConfig::default()
        };
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap(), config);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        config.preferred_process = "YuanShen.exe".into();
        config.task_limits.reward_claim_timeout_ms = 45_000;
        save_config(&path, &config).unwrap();
        assert_eq!(load_config(&path).unwrap(), config);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);

        config.task_limits.reward_claim_max_clicks = 0;
        assert!(save_config(&path, &config).is_err());
        assert_eq!(
            load_config(&path)
                .unwrap()
                .task_limits
                .reward_claim_max_clicks,
            12
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_limits_without_mining_fields_fall_back_to_defaults() {
        let dir = test_dir("legacy_mining");
        let path = dir.join("core_config.json");
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        let limits = value
            .get_mut("task_limits")
            .unwrap()
            .as_object_mut()
            .unwrap();
        limits.remove("mining_max_shots");
        limits.remove("mining_total_timeout_ms");
        fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();

        let defaults = bgi_control::TaskLimitsConfig::default();
        let loaded = load_config(&path).unwrap().task_limits;
        assert_eq!(loaded.mining_max_shots, defaults.mining_max_shots);
        assert_eq!(
            loaded.mining_total_timeout_ms,
            defaults.mining_total_timeout_ms
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn migrate_legacy_execution_records_preserves_existing_and_unblocks_recent() {
        let root = test_dir("exec_records_migrate");
        let udir = root.join("User");
        let legacy_dir = root.join("log").join("execution_records");
        let unified_dir = udir.join("log").join("execution_records");
        fs::create_dir_all(&legacy_dir).unwrap();
        let sample = r#"[
  {
    "guid": "legacy-1",
    "group_name": "daily",
    "project_name": "route.json",
    "folder_name": "dir",
    "type": "Pathing",
    "server_start_time": null,
    "start_time": "2026-12-24 10:00:00",
    "server_end_time": null,
    "end_time": "2026-12-24 10:01:00",
    "is_successful": true
  }
]"#;
        fs::write(legacy_dir.join("20261224.json"), sample).unwrap();
        let existing_today = r#"[
  {
    "guid": "new-today",
    "group_name": "daily",
    "project_name": "today.json",
    "folder_name": "dir",
    "type": "Pathing",
    "server_start_time": null,
    "start_time": "2026-12-25 10:00:00",
    "server_end_time": null,
    "end_time": "2026-12-25 10:01:00",
    "is_successful": true
  }
]"#;
        fs::create_dir_all(&unified_dir).unwrap();
        fs::write(legacy_dir.join("20261225.json"), sample).unwrap();
        fs::write(unified_dir.join("20261225.json"), existing_today).unwrap();

        let store = crate::script_group::GroupStore::new(&udir);
        assert_eq!(store.recent_records(7).len(), 1);
        assert_eq!(store.recent_records(7)[0].guid, "new-today");

        migrate_legacy_execution_records(&root, &udir);

        let records = store.recent_records(7);
        assert_eq!(records.len(), 2);
        assert!(records.iter().any(|r| r.guid == "legacy-1"));
        assert!(records.iter().any(|r| r.guid == "new-today"));
        assert_eq!(
            fs::read_to_string(unified_dir.join("20261225.json")).unwrap(),
            existing_today
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resolve_data_root_anchors_relative_paths_to_app_root() {
        let base = test_dir("anchor_root");
        let (rel_cli, is_custom) = resolve_data_root(&base, None, Some("inst/a"), None);
        assert!(is_custom);
        assert_eq!(rel_cli, base.join("inst/a"));

        let (rel_env, is_custom_env) = resolve_data_root(&base, None, None, Some("env_data"));
        assert!(is_custom_env);
        assert_eq!(rel_env, base.join("env_data"));

        let abs_dir = base.join("abs_data");
        let abs_str = abs_dir.to_string_lossy().into_owned();
        let (abs_out, _) = resolve_data_root(&base, None, Some(&abs_str), None);
        assert_eq!(abs_out, abs_dir);

        let (default_out, default_custom) = resolve_data_root(&base, None, None, None);
        assert!(!default_custom);
        assert_eq!(default_out, base.join("profiles").join("default"));
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn migrate_legacy_user_dir_copies_all_missing_dirs_and_files() {
        let root = test_dir("legacy_user_migrate");
        let exe_dir = root.join("target").join("debug");
        let legacy_user = exe_dir.join("User");
        let new_user = root.join("User");
        for sub in [
            "ScriptGroup",
            "JsScript",
            "KeyMouseScript",
            "AutoFight",
            "AutoPathing",
            "AutoGeniusInvokation",
            "Subscriptions",
        ] {
            fs::create_dir_all(legacy_user.join(sub)).unwrap();
            fs::write(legacy_user.join(sub).join("keep.txt"), sub).unwrap();
        }
        fs::write(legacy_user.join("core_config.json"), "{}").unwrap();
        fs::write(legacy_user.join("next_scheduled_task.json"), "{}").unwrap();
        fs::write(legacy_user.join("pick_black_lists.txt"), "日落果\n").unwrap();
        fs::write(legacy_user.join("pick_whitelist_mode_pick_lists.txt"), "薄荷\n").unwrap();

        migrate_legacy_user_dir(&exe_dir, &root, &new_user);

        for sub in [
            "ScriptGroup",
            "JsScript",
            "KeyMouseScript",
            "AutoFight",
            "AutoPathing",
            "AutoGeniusInvokation",
            "Subscriptions",
        ] {
            assert_eq!(
                fs::read_to_string(new_user.join(sub).join("keep.txt")).unwrap(),
                sub
            );
        }
        assert!(new_user.join("core_config.json").is_file());
        assert!(new_user.join("next_scheduled_task.json").is_file());
        assert!(new_user.join("pick_black_lists.txt").is_file());
        assert!(new_user.join("pick_whitelist_mode_pick_lists.txt").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn sanitize_external_paths_matches_components_and_recovers_missing_dirs() {
        let root = test_dir("sanitize_paths");
        let udir = root.join("User");
        let own_assets = root.join("assets");
        let custom_dir = root.join("my_better-genshin-impact_fork");
        let custom_assets = root.join("my_bgi_publish_assets");
        fs::create_dir_all(&own_assets).unwrap();
        fs::create_dir_all(&custom_dir).unwrap();
        fs::create_dir_all(&custom_assets).unwrap();

        // 1) 目录名仅含子串但不是独立路径组件，且真实存在 -> 必须保留。
        let mut cfg = CoreConfig::default();
        cfg.pathing_dir = custom_dir.to_string_lossy().into_owned();
        cfg.assets_dir = custom_assets.to_string_lossy().into_owned();
        sanitize_external_paths_with_roots(&mut cfg, &root, &udir);
        assert_eq!(cfg.pathing_dir, custom_dir.to_string_lossy());
        assert_eq!(cfg.assets_dir, custom_assets.to_string_lossy());

        // 2) 绿色目录搬移后原绝对路径不存在 -> 回退当前 app_root/user_dir。
        cfg.pathing_dir = root.join("moved_away_pathing").to_string_lossy().into_owned();
        cfg.assets_dir = root.join("moved_away_assets").to_string_lossy().into_owned();
        sanitize_external_paths_with_roots(&mut cfg, &root, &udir);
        assert_eq!(cfg.pathing_dir, udir.join("AutoPathing").to_string_lossy());
        assert_eq!(cfg.assets_dir, own_assets.to_string_lossy());

        // 3) 独立路径组件命中外部仓名 -> 即使目录存在也重置回自有目录。
        let ext_dir = root.join("better-genshin-impact").join("AutoPathing");
        fs::create_dir_all(&ext_dir).unwrap();
        cfg.pathing_dir = ext_dir.to_string_lossy().into_owned();
        sanitize_external_paths_with_roots(&mut cfg, &root, &udir);
        assert_eq!(cfg.pathing_dir, udir.join("AutoPathing").to_string_lossy());

        let _ = fs::remove_dir_all(&root);
    }
}
