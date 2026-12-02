#! [allow(unused_imports)]
//! 配置组（ScriptGroup）数据模型、持久化与调度辅助。
//!
//! 对应 C# `Core/Script/Group` + `Service/ScriptService`。JSON 字段保持与
//! C# `User/ScriptGroup/*.json` 一致（camelCase），以便直接读取用户现有配置。

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;


mod js_catalog;
mod runner;
mod store;
#[cfg(test)]
mod tests;

pub use js_catalog::*;
pub use runner::*;
pub use store::*;

/// 项目类型，对应 C# `ScriptGroupProject.Type`（`ScriptGroupProject.cs:405-413`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum ProjectType {
    #[serde(rename = "Javascript")]
    #[default]
    Javascript,
    #[serde(rename = "KeyMouse")]
    KeyMouse,
    #[serde(rename = "Pathing")]
    Pathing,
    #[serde(rename = "Shell")]
    Shell,
    #[serde(rename = "Builtin")]
    Builtin,
    #[serde(rename = "ScriptGroup")]
    ScriptGroup,
    /// C# 里未知类型会走到 `TypeDesc` 的默认值；保留原字符串避免丢数据。
    #[serde(untagged)]
    Unknown(String),
}

impl ProjectType {
    pub fn as_str(&self) -> &str {
        match self {
            Self::Javascript => "Javascript",
            Self::KeyMouse => "KeyMouse",
            Self::Pathing => "Pathing",
            Self::Shell => "Shell",
            Self::Builtin => "Builtin",
            Self::ScriptGroup => "ScriptGroup",
            Self::Unknown(s) => s,
        }
    }
}

/// 一个脚本项目，字段对应 C# `ScriptGroupProject`（`ScriptGroupProject.cs:27-110`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptGroupProject {
    pub index: i32,
    pub name: String,
    pub folder_name: String,
    #[serde(rename = "type")]
    pub project_type: ProjectType,
    pub status: String,
    /// C# 中 Schedule 仅用于显示与自定义标记，不参与实际跳过判定。
    pub schedule: String,
    pub run_num: i32,
    pub js_script_settings_object: Option<Value>,
    pub allow_js_notification: Option<bool>,
    pub allow_js_http_hash: Option<String>,
}

impl Default for ScriptGroupProject {
    fn default() -> Self {
        Self {
            index: 0,
            name: String::new(),
            folder_name: String::new(),
            project_type: ProjectType::Javascript,
            status: "Enabled".into(),
            schedule: "Daily".into(),
            run_num: 1,
            js_script_settings_object: None,
            allow_js_notification: Some(true),
            allow_js_http_hash: Some(String::new()),
        }
    }
}

impl ScriptGroupProject {
    pub fn is_enabled(&self) -> bool {
        self.status == "Enabled"
    }

    /// C# `Pathing` 项目路径 = `<路径根目录>/<folderName>/<name>`。
    /// `name` 通常已经带 `.json`；兼容不带后缀的情况。
    pub fn pathing_relative(&self) -> String {
        let name = if self.name.to_ascii_lowercase().ends_with(".json") {
            self.name.clone()
        } else {
            format!("{}.json", self.name)
        };
        if self.folder_name.is_empty() {
            name
        } else {
            format!("{}/{}", self.folder_name.trim_end_matches('/'), name)
        }
    }
}

/// 组级配置。C# 的 `PathingPartyConfig` 字段极多且含大量一期不用的战斗配置，
/// 这里用 `Value` 原样保留，确保读写不丢字段（见方案文档风险表）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ScriptGroupConfig {
    pub pathing_config: Value,
    pub shell_config: Value,
    pub enable_shell_config: bool,
}

impl ScriptGroupConfig {
    pub fn pathing_enabled(&self) -> bool {
        self.pathing_config
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    /// C# `SkipDuring`：禁止执行的小时（0-23）。
    pub fn skip_during_hour(&self) -> Option<u32> {
        let raw = self.pathing_config.get("skipDuring")?.as_str()?;
        let hour: u32 = raw.parse().ok()?;
        (hour <= 23).then_some(hour)
    }

    pub fn task_cycle(&self) -> TaskCycleConfig {
        self.pathing_config
            .get("taskCycleConfig")
            .cloned()
            .map(TaskCycleConfig::from_value)
            .unwrap_or_default()
    }

    pub fn completion_skip_rule(&self) -> CompletionSkipRule {
        self.pathing_config
            .get("taskCompletionSkipRuleConfig")
            .cloned()
            .map(CompletionSkipRule::from_value)
            .unwrap_or_default()
    }

    /// 一期只读取保留，优先级插队调度未启用（见方案文档）。
    #[allow(dead_code)]
    pub fn pre_execution_priority(&self) -> PreExecutionPriority {
        self.pathing_config
            .get("preExecutionPriorityConfig")
            .cloned()
            .map(PreExecutionPriority::from_value)
            .unwrap_or_default()
    }
}

/// 对应 C# `PathingPartyTaskCycleConfig`（`PathingPartyTaskCycleConfig.cs:10-68`）。
#[derive(Debug, Clone, Default)]
pub struct TaskCycleConfig {
    pub enable: bool,
    pub cycle: i64,
    pub index: i64,
    pub boundary_time: i32,
}

impl TaskCycleConfig {
    fn from_value(v: Value) -> Self {
        Self {
            enable: v.get("enable").and_then(Value::as_bool).unwrap_or(false),
            cycle: v.get("cycle").and_then(Value::as_i64).unwrap_or(0),
            index: v.get("index").and_then(Value::as_i64).unwrap_or(0),
            boundary_time: v.get("boundaryTime").and_then(Value::as_i64).unwrap_or(0) as i32,
        }
    }

    /// C# `GetExecutionOrder`：序号 = (纪元至修正日期的天数 % Cycle) + 1，非法返回 -1。
    pub fn execution_order(&self) -> i64 {
        if !(1..=u32::MAX as i64).contains(&self.cycle) || !(0..=23).contains(&self.boundary_time) {
            return -1;
        }
        let days = adjusted_unix_days(self.boundary_time);
        if days < 0 {
            return -1;
        }
        (days % self.cycle) + 1
    }
}

/// 对应 C# `TaskCompletionSkipRuleConfig`（`TaskCompletionSkipRuleConfig.cs:5-32`）。
#[derive(Debug, Clone)]
pub struct CompletionSkipRule {
    pub enable: bool,
    pub skip_policy: String,
    pub boundary_time: i32,
    pub last_run_gap_seconds: i64,
    pub reference_point: String,
}

impl Default for CompletionSkipRule {
    fn default() -> Self {
        Self {
            enable: false,
            skip_policy: "GroupPhysicalPathSkipPolicy".into(),
            boundary_time: 4,
            last_run_gap_seconds: -1,
            reference_point: "EndTime".into(),
        }
    }
}

impl CompletionSkipRule {
    fn from_value(v: Value) -> Self {
        let default = Self::default();
        Self {
            enable: v.get("enable").and_then(Value::as_bool).unwrap_or(false),
            skip_policy: v
                .get("skipPolicy")
                .and_then(Value::as_str)
                .unwrap_or(&default.skip_policy)
                .to_string(),
            boundary_time: v
                .get("boundaryTime")
                .and_then(Value::as_i64)
                .unwrap_or(default.boundary_time as i64) as i32,
            last_run_gap_seconds: v
                .get("lastRunGapSeconds")
                .and_then(Value::as_i64)
                .unwrap_or(default.last_run_gap_seconds),
            reference_point: v
                .get("referencePoint")
                .and_then(Value::as_str)
                .unwrap_or(&default.reference_point)
                .to_string(),
        }
    }

    pub fn is_valid(&self) -> bool {
        let boundary_ok = (0..=23).contains(&self.boundary_time);
        (boundary_ok || self.last_run_gap_seconds >= 0) && self.enable
    }
}

/// 对应 C# `PreExecutionPriorityConfig`（`PreExecutionPriorityConfig.cs:7-24`）。
/// 一期只保留读取，调度不启用。
#[allow(dead_code)]
#[derive(Debug, Clone, Default)]
pub struct PreExecutionPriority {
    pub enabled: bool,
    pub group_names: Vec<String>,
    pub max_retry_count: u32,
}

impl PreExecutionPriority {
    fn from_value(v: Value) -> Self {
        Self {
            enabled: v.get("enabled").and_then(Value::as_bool).unwrap_or(false),
            group_names: v
                .get("groupNames")
                .and_then(Value::as_str)
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect(),
            max_retry_count: v.get("maxRetryCount").and_then(Value::as_u64).unwrap_or(1) as u32,
        }
    }
}

/// 一个配置组，字段对应 C# `ScriptGroup`（`ScriptGroup.cs:19-36`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
#[derive(Default)]
pub struct ScriptGroup {
    pub index: i32,
    pub name: String,
    pub config: ScriptGroupConfig,
    pub projects: Vec<ScriptGroupProject>,
    #[serde(default)]
    pub notify_on_complete: bool,
    /// C# `NextFlag` 标了 JsonIgnore，这里同样不序列化。
    #[serde(skip)]
    pub next_flag: bool,
}

/// 执行记录条目，字段对应 C# `ExecutionRecord`（`ExecutionRecord.cs:9-43`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecutionRecord {
    pub guid: String,
    pub group_name: String,
    pub project_name: String,
    pub folder_name: String,
    #[serde(rename = "type")]
    pub project_type: String,
    pub server_start_time: Option<String>,
    pub start_time: String,
    pub server_end_time: Option<String>,
    pub end_time: String,
    pub is_successful: bool,
}

/// 一次组执行的进度标记，对应 C# `NextScheduledTask`（`AllConfig.cs:99`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NextScheduledTask {
    pub group_name: String,
    pub index: i32,
    pub folder_name: String,
    pub name: String,
}

