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

/// Initializes per-instance data root for `User/` and `log/`.
/// Precedence: `--data-dir` > `BGI_DATA_DIR` > `--profile <name>` > `app_root()`.
pub fn init_data_dir(profile: Option<&str>, data_dir: Option<&str>) {
    let env_dir = std::env::var("BGI_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty());
    let (root, is_custom) = if let Some(dir) = data_dir.filter(|s| !s.trim().is_empty()) {
        (PathBuf::from(dir.trim()), true)
    } else if let Some(dir) = env_dir {
        (PathBuf::from(dir.trim()), true)
    } else if let Some(name) = profile.filter(|s| !s.trim().is_empty()) {
        let safe = sanitize_profile_name(name);
        (app_root().join("profiles").join(&safe), true)
    } else {
        (app_root(), false)
    };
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

/// 将旧版 `<user_dir>/log/ExecutionRecords/` 无损复制至 `<log_dir>/execution_records/`（不覆盖已存在文件）。
pub(crate) fn migrate_legacy_execution_records(user_dir: &Path, log_dir: &Path) {
    let legacy_dir = user_dir.join("log").join("ExecutionRecords");
    let unified_dir = log_dir.join("execution_records");
    copy_dir_if_missing(&legacy_dir, &unified_dir);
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
    migrate_legacy_execution_records(&udir, &data_root().join("log"));

    // 首次从旧的 <exe_dir>/User（如 target/debug/User）无损迁移用户配置组与脚本
    if !has_custom_data_dir()
        && let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
        && exe_dir != root
    {
        let legacy_user = exe_dir.join("User");
        let new_cfg = udir.join("core_config.json");
        if legacy_user.is_dir() && !new_cfg.exists() {
            for folder in ["ScriptGroup", "JsScript", "KeyMouseScript", "AutoFight"] {
                copy_dir_if_missing(&legacy_user.join(folder), &udir.join(folder));
            }
            let legacy_cfg = legacy_user.join("core_config.json");
            if legacy_cfg.is_file() {
                let _ = fs::copy(&legacy_cfg, &new_cfg);
            }
        }
    }
}

pub fn sanitize_external_paths(config: &mut CoreConfig) {
    let is_external = |p: &str| {
        let lower = p.to_ascii_lowercase();
        lower.contains("better-genshin-impact")
            || lower.contains("bettergi-scripts-list")
            || lower.contains("bgi_publish")
    };
    if config.pathing_dir.trim().is_empty() || is_external(&config.pathing_dir) {
        let own_pathing = user_dir().join("AutoPathing");
        let _ = fs::create_dir_all(&own_pathing);
        config.pathing_dir = own_pathing.to_string_lossy().into_owned();
    }
    if config.assets_dir.trim().is_empty() || is_external(&config.assets_dir) {
        let own_assets = app_root().join("assets");
        if own_assets.is_dir() {
            config.assets_dir = own_assets.to_string_lossy().into_owned();
        }
    }
}

pub fn load_config(path: &Path) -> Result<CoreConfig, String> {
    if !path.exists() {
        return Ok(CoreConfig::default());
    }
    let bytes = fs::read(path)
        .map_err(|error| format!("读取配置文件失败 ({}): {error}", path.display()))?;
    let config: CoreConfig = serde_json::from_slice(&bytes)
        .map_err(|error| format!("解析配置文件失败 ({}): {error}", path.display()))?;
    config
        .task_limits
        .validate()
        .map_err(|error| format!("配置文件任务限制无效: {error}"))?;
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
        let legacy_dir = udir.join("log").join("ExecutionRecords");
        let log_dir = root.join("log");
        let unified_dir = log_dir.join("execution_records");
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

        migrate_legacy_execution_records(&udir, &log_dir);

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
}
