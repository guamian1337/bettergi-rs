//! 自动战斗（AutoFight）纯引擎。
//!
//! 移植自 C# `GameTask/AutoFight/`，本 crate 内**只保留纯逻辑**（解析、状态机、
//! 时序、判定），所有截图/OCR/输入通过 [`FightIo`] trait 注入 —— CV 与输入的
//! Windows 实现位于 bgi-app 的 fight_host 适配器，路径动作经 bgi-pathing 调用。
//!
//! 模块划分（对应 C# 源文件）：
//! - [`parser`]：`AutoFight/Script/CombatScriptParser.cs` + `CombatCommand.cs`
//! - [`avatar`]：`AutoFight/Config/CombatAvatar.cs` + `Model/Avatar.cs`（CD 部分）+ `ESkillCdTracker.cs`
//! - [`io`]：`CombatScenes`/`Avatar` 对截图与输入的依赖抽象
//! - [`engine`]：`AutoFightTask.cs` 主循环 + `CombatCommand.Execute`
//! - [`finish`]：`AutoFightTask.CheckFightFinish` + 战后拾取编排

pub mod avatar;
pub mod engine;
pub mod finish;
pub mod io;
pub mod json_strategy;
pub mod mining;
pub mod parser;

pub use avatar::{
    Avatar, CdFallback, CombatAvatar, CombatAvatarTable, apply_e_cd_fallback, clear_e_cd,
    e_cd_ready, e_cd_remaining, record_e_cd,
};
pub use engine::{
    FightOutcome, FightParam, FightRunResult, FightStats, execute_once, run, script_needs_team,
};
pub use finish::{FinishDetectConfig, FinishState, check_fight_finish};
pub use io::{
    ESkillReadiness, FightError, FightIo, RecognitionMethod, SkillCdState, TeamRecognition,
    TeamSlot,
};
pub use json_strategy::{
    ConditionEvaluator, JsonAction, JsonCombatStrategy, JsonCondition, JsonInfo, JsonMorePriority,
    is_valid_action_name, parse_json_strategy, parse_json_strategy_file, run_json_strategy,
};
pub use mining::{MINING_ACTIONS, PICK_UP_ACTIONS, base_character_name};
pub use parser::{
    CombatCommand, CombatMethod, CombatScript, CombatScriptBag, FastCheckDelays,
    parse_action_scheduler_by_cd, parse_fast_check_end_delay_string,
};
