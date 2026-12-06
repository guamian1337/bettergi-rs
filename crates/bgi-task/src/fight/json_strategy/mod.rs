//! 自动战斗 JSON 策略解析器、条件表达式求值器与执行引擎。
//!
//! 完整移植自 C#：
//! - `GameTask/AutoFight/Script/JsonCombatStrategy.cs`
//! - `GameTask/AutoFight/Script/JsonCombatStrategyParser.cs`
//! - `GameTask/AutoFight/Script/ConditionEvaluator.cs`
//! - `GameTask/AutoFight/AutoFightJsonTask.cs`

mod expr;
mod runner;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::path::Path;

use serde::Deserialize;

pub use expr::{ConditionEvaluator, is_valid_action_name};
pub use runner::run_json_strategy;

// ===========================================================================
// 1. 数据模型与解析器（JsonCombatStrategy.cs + JsonCombatStrategyParser.cs）
// ===========================================================================

#[derive(Debug, Clone, Deserialize)]
pub struct JsonCombatStrategy {
    #[serde(alias = "Info", default)]
    pub info: JsonInfo,
    #[serde(alias = "Actions", default)]
    pub actions: Vec<JsonAction>,
}

impl JsonCombatStrategy {
    pub fn character_names(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for a in &self.actions {
            let c = a.character.trim();
            if !c.is_empty() && seen.insert(c.to_lowercase()) {
                out.push(c.to_string());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JsonInfo {
    #[serde(alias = "Name", default)]
    pub name: String,
    #[serde(alias = "Author", default)]
    pub author: String,
    #[serde(alias = "Config", default)]
    pub config: Option<HashMap<String, serde_json::Value>>,
    #[serde(alias = "PreActions", alias = "preActions", default)]
    pub pre_actions: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JsonAction {
    #[serde(alias = "Name", default)]
    pub name: String,
    #[serde(alias = "Character", default)]
    pub character: String,
    #[serde(alias = "Action", default)]
    pub action: String,
    #[serde(alias = "Condition", default)]
    pub condition: JsonCondition,
    #[serde(alias = "Index", default)]
    pub index: i32,
    #[serde(alias = "EnsureCast", alias = "ensureCast", default)]
    pub ensure_cast: bool,
    #[serde(alias = "MorePriorities", alias = "morePriorities", default)]
    pub more_priorities: Vec<JsonMorePriority>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JsonCondition {
    #[serde(alias = "Expression", default)]
    pub expression: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct JsonMorePriority {
    #[serde(alias = "Expression", default)]
    pub expression: String,
    #[serde(alias = "Priority", default)]
    pub priority: i32,
}

/// 从文件读取并解析 JSON 战斗策略。
pub fn parse_json_strategy_file(path: &Path) -> Result<JsonCombatStrategy, String> {
    if !path.is_file() {
        return Err(format!("JSON 战斗策略文件不存在：{}", path.display()));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取 JSON 战斗策略 {} 失败：{e}", path.display()))?;
    parse_json_strategy(&text)
}

/// 从 JSON 字符串解析并校验 JSON 战斗策略。
pub fn parse_json_strategy(json: &str) -> Result<JsonCombatStrategy, String> {
    let text = json.strip_prefix('\u{feff}').unwrap_or(json);
    let strategy: JsonCombatStrategy =
        serde_json::from_str(text).map_err(|e| format!("JSON 战斗策略格式错误：{e}"))?;
    if strategy.actions.is_empty() {
        return Err("JSON 战斗策略中未定义任何动作".to_string());
    }
    validate_actions(&strategy.actions)?;
    Ok(strategy)
}

fn validate_actions(actions: &[JsonAction]) -> Result<(), String> {
    let action_names: Vec<String> = actions
        .iter()
        .filter(|a| !a.name.is_empty())
        .map(|a| a.name.clone())
        .collect();
    for action in actions {
        if !action.name.is_empty() && !is_valid_action_name(&action.name, &action_names) {
            return Err(format!(
                "JSON 战斗策略中动作名称无法作为条件标识符解析：{}",
                action.name
            ));
        }
    }
    Ok(())
}
