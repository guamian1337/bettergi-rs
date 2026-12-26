#[allow(unused_imports)]
use super::*;

/// 按本地日期计算「修正日」的 Unix 天数。C# 以凌晨 `boundaryTime` 为日界。
pub(super) fn adjusted_unix_days(boundary_hour: i32) -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let shifted = secs - i64::from(boundary_hour) * 3600;
    shifted.div_euclid(86_400)
}

/// 当前本地小时（0-23），复用 `logging::local_date_and_time()` 以跟随系统真实时区。
pub(super) fn current_local_hour() -> u32 {
    let (_, time) = crate::logging::local_date_and_time();
    time.get(..2)
        .and_then(|hh| hh.parse::<u32>().ok())
        .unwrap_or(0)
}

pub(super) fn local_date_stamp() -> String {
    let (date, _) = crate::logging::local_date_and_time();
    date.replace('-', "")
}

const MAX_EXECUTION_RECORD_DAYS: usize = 30;

/// Pluggable execution-record persistence backend (JSON files today, future SQLite/DB).
pub trait ExecutionRecordStore: Send + Sync + std::fmt::Debug + 'static {
    fn append(&self, record: &ExecutionRecord) -> Result<(), String>;
    fn recent(&self, days: usize) -> Vec<ExecutionRecord>;
}

/// Thread-safe, atomic JSON-per-day [`ExecutionRecordStore`] under `<log_dir>/execution_records/`.
#[derive(Debug)]
pub struct JsonExecutionRecordStore {
    dir: PathBuf,
    write_lock: std::sync::Mutex<()>,
}

impl JsonExecutionRecordStore {
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            write_lock: std::sync::Mutex::new(()),
        }
    }

    fn prune_old_records(&self, today_stamp: &str, max_days: usize) {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.len() == 13 && name.ends_with(".json") && name[..8].chars().all(|c| c.is_ascii_digit()) {
                    Some((name, e.path()))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        // Simple chronological cap matching YYYYMMDD filenames (keep newest `max_days` daily files).
        let _ = today_stamp;
        if files.len() > max_days {
            let remove_count = files.len() - max_days;
            for (_, path) in files.into_iter().take(remove_count) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

impl ExecutionRecordStore for JsonExecutionRecordStore {
    fn append(&self, record: &ExecutionRecord) -> Result<(), String> {
        let _guard = self.write_lock.lock().unwrap_or_else(|e| e.into_inner());
        fs::create_dir_all(&self.dir).map_err(|e| format!("创建执行记录目录失败: {e}"))?;
        let stamp = local_date_stamp();
        let path = self.dir.join(format!("{stamp}.json"));
        let mut records: Vec<ExecutionRecord> = if path.exists() {
            let bytes = fs::read(&path).map_err(|e| e.to_string())?;
            match serde_json::from_slice(&bytes) {
                Ok(parsed) => parsed,
                Err(err) => {
                    let backup = self.dir.join(format!("{stamp}.corrupt.json"));
                    if let Err(rename_err) = fs::rename(&path, &backup) {
                        tracing::warn!(
                            "执行记录 {} 损坏 ({err})，备份至 {} 失败: {rename_err}",
                            path.display(),
                            backup.display()
                        );
                    } else {
                        tracing::warn!(
                            "执行记录 {} 损坏 ({err})，已备份至 {} 并重建",
                            path.display(),
                            backup.display()
                        );
                    }
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        records.push(record.clone());
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = self.dir.join(format!(".{stamp}.{nonce}.{}.tmp", std::process::id()));
        let write_res = (|| {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|e| format!("创建临时执行记录失败: {e}"))?;
            let mut writer = BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, &records)
                .map_err(|e| format!("序列化执行记录失败: {e}"))?;
            writer.flush().map_err(|e| format!("写入执行记录失败: {e}"))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|e| format!("同步执行记录失败: {e}"))?;
            Ok::<(), String>(())
        })();
        if let Err(err) = write_res {
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
        if let Err(err) = fs::rename(&temp, &path) {
            let _ = fs::remove_file(&temp);
            return Err(format!("提交执行记录失败: {err}"));
        }
        self.prune_old_records(&stamp, MAX_EXECUTION_RECORD_DAYS);
        Ok(())
    }

    fn recent(&self, days: usize) -> Vec<ExecutionRecord> {
        let mut all = Vec::new();
        if let Ok(entries) = fs::read_dir(&self.dir) {
            let mut files: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                        n.len() == 13
                            && n.ends_with(".json")
                            && n[..8].chars().all(|c| c.is_ascii_digit())
                    })
                })
                .collect();
            files.sort();
            files.reverse();
            for path in files.into_iter().take(days) {
                if let Ok(bytes) = fs::read(&path)
                    && let Ok(mut records) = serde_json::from_slice::<Vec<ExecutionRecord>>(&bytes)
                {
                    all.append(&mut records);
                }
            }
        }
        all
    }
}

fn unified_execution_records_dir(user_dir: &Path) -> PathBuf {
    if user_dir
        .file_name()
        .is_some_and(|n| n.eq_ignore_ascii_case("User"))
        && let Some(root) = user_dir.parent()
    {
        return root.join("log").join("execution_records");
    }
    user_dir.join("log").join("execution_records")
}

/// 判断名称是否为 Windows 保留设备名（忽略扩展名与大小写）。
fn is_windows_reserved_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// 校验配置组名称是否可安全用作 Windows 文件名。
pub fn validate_group_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("配置组名不能为空".into());
    }
    if name == "." || name.contains("..") {
        return Err(format!("配置组名不能包含「..」或为「.」: {name}"));
    }
    if name.ends_with('.') || name.ends_with(' ') {
        return Err(format!("配置组名不能以「.」或空格结尾: {name}"));
    }
    if name
        .chars()
        .any(|c| matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0') || c.is_control())
    {
        return Err(format!("配置组名包含非法文件名字符: {name}"));
    }
    if is_windows_reserved_name(name) {
        return Err(format!("配置组名不能使用系统保留名称: {name}"));
    }
    Ok(())
}

/// 配置组存储：每组一个 JSON，位于 `User/ScriptGroup/`；执行记录统一落在 `<root>/log/execution_records/`。
#[derive(Debug)]
pub struct GroupStore {
    dir: PathBuf,
    record_store: std::sync::Arc<dyn ExecutionRecordStore>,
}

impl GroupStore {
    pub fn new(user_dir: &Path) -> Self {
        let records_dir = unified_execution_records_dir(user_dir);
        Self {
            dir: user_dir.join("ScriptGroup"),
            record_store: std::sync::Arc::new(JsonExecutionRecordStore::new(records_dir)),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// 加载全部配置组，按文件名排序（C# 按 Index 排序，但文件名即组名，需先加载再排）。
    pub fn load_all(&self) -> Result<Vec<ScriptGroup>, String> {
        if !self.dir.exists() {
            return Ok(Vec::new());
        }
        let mut files: Vec<PathBuf> = fs::read_dir(&self.dir)
            .map_err(|e| format!("读取配置组目录失败: {e}"))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
            .collect();
        files.sort();
        let mut groups = Vec::with_capacity(files.len());
        for path in files {
            match Self::load_file(&path) {
                Ok(group) => groups.push(group),
                Err(error) => {
                    // 单个组损坏不影响其他组
                    tracing::warn!("跳过损坏的配置组 {}: {error}", path.display());
                }
            }
        }
        groups.sort_by_key(|g| g.index);
        Ok(groups)
    }

    pub fn load_file(path: &Path) -> Result<ScriptGroup, String> {
        let bytes = fs::read(path).map_err(|e| format!("读取 {} 失败: {e}", path.display()))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("解析 {} 失败: {e}", path.display()))
    }

    /// 原子写：临时文件 + rename，复用 `config_store.rs` 的模式。
    pub fn save(&self, group: &ScriptGroup) -> Result<(), String> {
        fs::create_dir_all(&self.dir).map_err(|e| format!("创建配置组目录失败: {e}"))?;
        let path = self.dir.join(format!("{}.json", group.name));
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp = self.dir.join(format!(
            ".{}.{nonce}.{}.tmp",
            group.name,
            std::process::id()
        ));
        let result = (|| {
            let file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp)
                .map_err(|e| format!("创建临时文件失败: {e}"))?;
            let mut writer = BufWriter::new(file);
            serde_json::to_writer_pretty(&mut writer, group)
                .map_err(|e| format!("序列化配置组失败: {e}"))?;
            writer.flush().map_err(|e| format!("写入失败: {e}"))?;
            writer
                .get_ref()
                .sync_all()
                .map_err(|e| format!("同步失败: {e}"))?;
            drop(writer);
            fs::rename(&temp, &path).map_err(|e| format!("替换配置组失败: {e}"))?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }

    /// 删除组 JSON 文件。
    pub fn remove_group(&self, name: &str) -> Result<(), String> {
        let path = self.dir.join(format!("{name}.json"));
        if !path.exists() {
            return Err(format!("配置组文件不存在: {}", path.display()));
        }
        fs::remove_file(&path).map_err(|e| format!("删除配置组失败: {e}"))
    }

    pub fn append_record(&self, record: &ExecutionRecord) -> Result<(), String> {
        self.record_store.append(record)
    }

    pub fn recent_records(&self, days: usize) -> Vec<ExecutionRecord> {
        self.record_store.recent(days)
    }

    /// 对应 C# `ExecutionRecordStorage.IsSkipTask`（`ExecutionRecordStorage.cs:178-309`）。
    pub fn is_skipped(&self, group: &ScriptGroup, project: &ScriptGroupProject) -> Option<String> {
        let rule = group.config.completion_skip_rule();
        if !rule.is_valid() {
            return None;
        }
        let boundary_ok = (0..=23).contains(&rule.boundary_time);
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;

        for record in self.recent_records(7) {
            if !record.is_successful
                || record.project_type != project.project_type.as_str()
                || record.project_name != project.name
            {
                continue;
            }
            let calc = parse_iso_secs(if rule.reference_point == "StartTime" {
                &record.start_time
            } else {
                &record.end_time
            });
            if rule.last_run_gap_seconds >= 0
                && calc.is_none_or(|t| now_secs - t > rule.last_run_gap_seconds)
            {
                continue;
            }
            if boundary_ok {
                let record_secs = parse_iso_secs(
                    record
                        .server_start_time
                        .as_deref()
                        .unwrap_or(&record.start_time),
                );
                let Some(t) = record_secs else { continue };
                let record_day = (t - i64::from(rule.boundary_time) * 3600).div_euclid(86_400);
                if record_day != adjusted_unix_days(rule.boundary_time) {
                    continue;
                }
            }
            let matched = match rule.skip_policy.as_str() {
                "GroupPhysicalPathSkipPolicy" => {
                    record.group_name == group.name && record.folder_name == project.folder_name
                }
                "PhysicalPathSkipPolicy" => record.folder_name == project.folder_name,
                "SameNameSkipPolicy" => true,
                _ => false,
            };
            if matched {
                return Some(format!("执行记录命中跳过规则（{}）", rule.skip_policy));
            }
        }
        None
    }
}

/// 解析 C# ISO 8601 时间字符串为 Unix 秒。只处理项目实际写入的格式。
pub(super) fn parse_iso_secs(text: &str) -> Option<i64> {
    let date = text.get(0..10)?;
    let time = text.get(11..19)?;
    let year: i64 = date.get(0..4)?.parse().ok()?;
    let month: i64 = date.get(5..7)?.parse().ok()?;
    let day: i64 = date.get(8..10)?.parse().ok()?;
    let hour: i64 = time.get(0..2)?.parse().ok()?;
    let minute: i64 = time.get(3..5)?.parse().ok()?;
    let second: i64 = time.get(6..8)?.parse().ok()?;
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second - 8 * 3600)
}

/// 综合跳过判定，对应 C# `ScriptService.ShouldSkipTask`（`ScriptService.cs:59-118`）。
pub fn should_skip(
    group: &ScriptGroup,
    project: &ScriptGroupProject,
    store: &GroupStore,
) -> Option<String> {
    if !project.is_enabled() {
        return Some("项目已禁用".into());
    }
    let config = &group.config;
    if config.pathing_enabled() {
        if let Some(hour) = config.skip_during_hour()
            && current_local_hour() == hour
        {
            return Some(format!("当前 {hour} 点为禁止执行时段"));
        }
        let cycle = config.task_cycle();
        if cycle.enable {
            let order = cycle.execution_order();
            if order == -1 {
                tracing::warn!("周期配置参数错误，配置不生效");
            } else if order != cycle.index {
                return Some(format!(
                    "不在执行周期（当前 {order} != 配置 {}）",
                    cycle.index
                ));
            }
        }
    }
    store.is_skipped(group, project)
}

/// 断点点：按 C# 四元组定位到项目的位置。
#[allow(dead_code)]
pub fn find_project<'a>(
    groups: &'a [ScriptGroup],
    marker: &NextScheduledTask,
) -> Option<(&'a ScriptGroup, usize)> {
    groups
        .iter()
        .find(|g| g.name == marker.group_name)
        .and_then(|g| {
            g.projects
                .iter()
                .position(|p| {
                    p.index == marker.index
                        && p.folder_name == marker.folder_name
                        && p.name == marker.name
                })
                .map(|i| (g, i))
        })
}

/// 从断点位置展开执行序列：标记项之前的项目跳过，之后（含标记项）按序执行。
#[allow(dead_code)]
pub fn projects_from(group: &ScriptGroup, start: usize) -> Vec<&ScriptGroupProject> {
    group
        .projects
        .iter()
        .skip(start)
        .filter(|p| p.is_enabled())
        .collect()
}

/// 记录一次项目执行结果，生成 guid（无需 uuid 依赖，用时间+进程+内容哈希）。
pub fn new_record_id(group: &str, project: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for byte in format!("{group}/{project}/{now}/{}", std::process::id())
        .bytes()
        .chain(now.to_le_bytes())
    {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

/// 当前 ISO 时间字符串（`yyyy-MM-dd HH:mm:ss`），与 C# 记录格式一致。
pub fn now_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
        + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!(
        "{year:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        m,
        d,
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

/// 供外部写入 NextScheduledTask 标记（C# 存在 `User/config.json`）。
pub fn schedule_marker_path(user_dir: &Path) -> PathBuf {
    user_dir.join("next_scheduled_task.json")
}

#[allow(dead_code)]
pub fn load_schedule_marker(user_dir: &Path) -> Option<NextScheduledTask> {
    let path = schedule_marker_path(user_dir);
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn save_schedule_marker(user_dir: &Path, marker: &NextScheduledTask) -> Result<(), String> {
    let path = schedule_marker_path(user_dir);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    fs::write(
        &path,
        serde_json::to_vec_pretty(marker).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())
}

/// 统计各组的项目数，供 UI 摘要使用。
pub fn group_summaries(groups: &[ScriptGroup]) -> Vec<bgi_control::ScriptGroupSummary> {
    groups
        .iter()
        .map(|g| bgi_control::ScriptGroupSummary {
            name: g.name.clone(),
            index: g.index,
            project_count: g.projects.len(),
            enabled_count: g.projects.iter().filter(|p| p.is_enabled()).count(),
            notify_on_complete: g.notify_on_complete,
            projects: g
                .projects
                .iter()
                .map(|p| bgi_control::ScriptGroupProjectSummary {
                    index: p.index,
                    name: p.name.clone(),
                    project_type: p.project_type.as_str().to_string(),
                    folder_name: p.folder_name.clone(),
                    enabled: p.is_enabled(),
                    run_num: p.run_num.max(1),
                    js_script_settings: p.js_script_settings_object.clone(),
                })
                .collect(),
        })
        .collect()
}

/// 将旧版 `OneDragonConfig` 转换为标准 `ScriptGroup`，保留步骤顺序与启停状态。
pub fn one_dragon_to_script_group(cfg: &bgi_control::OneDragonConfig, index: i32) -> ScriptGroup {
    let name = if cfg.profile_name.trim().is_empty() {
        "默认日常".to_string()
    } else {
        cfg.profile_name.trim().to_string()
    };
    let projects = cfg
        .steps
        .iter()
        .enumerate()
        .map(|(idx, step)| {
            let (project_type, folder_name, proj_name) = match &step.kind {
                bgi_control::OneDragonStepKind::ScriptGroup(group_name) => (
                    ProjectType::ScriptGroup,
                    String::new(),
                    group_name.clone(),
                ),
                other => (
                    ProjectType::Builtin,
                    other.as_builtin_key().unwrap_or("ClaimMail").to_string(),
                    if step.name.trim().is_empty() {
                        other.default_name()
                    } else {
                        step.name.clone()
                    },
                ),
            };
            ScriptGroupProject {
                index: (idx + 1) as i32,
                name: proj_name,
                folder_name,
                project_type,
                status: if step.enabled {
                    "Enabled".to_string()
                } else {
                    "Disabled".to_string()
                },
                ..Default::default()
            }
        })
        .collect();
    ScriptGroup {
        index,
        name,
        notify_on_complete: cfg.notify_on_complete,
        projects,
        ..Default::default()
    }
}

#[cfg(test)]
mod time_format_tests {
    use super::*;

    #[test]
    fn local_date_stamp_and_hour_use_logging_local_time_format() {
        let stamp = local_date_stamp();
        assert_eq!(stamp.len(), 8);
        assert!(stamp.bytes().all(|b| b.is_ascii_digit()));
        let hour = current_local_hour();
        assert!(hour < 24);
    }
}
