//! 自动战斗 JSON 策略解析器、条件表达式求值器与执行引擎。
//!
//! 完整移植自 C#：
//! - `GameTask/AutoFight/Script/JsonCombatStrategy.cs`
//! - `GameTask/AutoFight/Script/JsonCombatStrategyParser.cs`
//! - `GameTask/AutoFight/Script/ConditionEvaluator.cs`
//! - `GameTask/AutoFight/AutoFightJsonTask.cs`

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::fight::avatar::{
    Avatar, e_cd_ready, e_cd_remaining,
};
use crate::fight::engine::{
    FightOutcome, FightParam, FightRunResult, FightStats, execute_once,
};
use crate::fight::finish::{FinishState, check_fight_finish};
use crate::fight::io::{FightIo, FightLogLevel, SkillCdState, fight_vk};
use crate::fight::parser::{CombatMethod, CombatScript, parse_context};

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

// ===========================================================================
// 2. 条件表达式求值器（ConditionEvaluator.cs）
// ===========================================================================

const FUNCTION_NAMES: &[&str] = &[
    "last-exec",
    "q-ready",
    "e-ready",
    "e-cd",
    "low-hp",
    "battle-time",
    "in-party",
    "onfield",
    "t",
    "since",
    "count",
    "min",
    "max",
    "last-check",
];

fn is_builtin_function(name: &str) -> bool {
    FUNCTION_NAMES
        .iter()
        .any(|f| f.eq_ignore_ascii_case(name))
}

/// 对齐 C# `ConditionEvaluator.IsValidActionName`。
pub fn is_valid_action_name(name: &str, all_action_names: &[String]) -> bool {
    if name.is_empty()
        || name.eq_ignore_ascii_case("true")
        || name.eq_ignore_ascii_case("false")
        || is_builtin_function(name)
    {
        return false;
    }
    let mut known: HashSet<String> = FUNCTION_NAMES.iter().map(|s| s.to_lowercase()).collect();
    for n in all_action_names {
        known.insert(n.to_lowercase());
    }
    let Ok(tokens) = tokenize(name, &known) else {
        return false;
    };
    tokens.len() == 2
        && tokens[0].kind == TokenKind::Identifier
        && tokens[0].value.eq_ignore_ascii_case(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    Identifier,
    Number,
    Bool,
    And,
    Or,
    Not,
    Plus,
    Minus,
    Mul,
    Div,
    Greater,
    Less,
    Equal,
    LParen,
    RParen,
    Comma,
    End,
}

#[derive(Debug, Clone)]
struct Token {
    kind: TokenKind,
    value: String,
}

fn tokenize(expr: &str, known_lower: &HashSet<String>) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = expr.chars().collect();
    let len = chars.len();
    let mut i = 0usize;
    let mut tokens = Vec::new();

    while i < len {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if i + 1 < len {
            if c == '&' && chars[i + 1] == '&' {
                tokens.push(Token {
                    kind: TokenKind::And,
                    value: "&&".into(),
                });
                i += 2;
                continue;
            }
            if c == '|' && chars[i + 1] == '|' {
                tokens.push(Token {
                    kind: TokenKind::Or,
                    value: "||".into(),
                });
                i += 2;
                continue;
            }
        }
        let single = match c {
            '(' => Some((TokenKind::LParen, "(")),
            ')' => Some((TokenKind::RParen, ")")),
            ',' => Some((TokenKind::Comma, ",")),
            '!' => Some((TokenKind::Not, "!")),
            '+' => Some((TokenKind::Plus, "+")),
            '-' => Some((TokenKind::Minus, "-")),
            '*' => Some((TokenKind::Mul, "*")),
            '/' => Some((TokenKind::Div, "/")),
            '>' => Some((TokenKind::Greater, ">")),
            '<' => Some((TokenKind::Less, "<")),
            '=' => Some((TokenKind::Equal, "=")),
            _ => None,
        };
        if let Some((kind, s)) = single {
            tokens.push(Token {
                kind,
                value: s.into(),
            });
            i += 1;
            continue;
        }
        if c.is_ascii_digit() || (c == '.' && i + 1 < len && chars[i + 1].is_ascii_digit()) {
            let start = i;
            while i < len && (chars[i].is_ascii_digit() || chars[i] == '.') {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            tokens.push(Token {
                kind: TokenKind::Number,
                value: num,
            });
            continue;
        }
        if c.is_alphabetic() {
            let start = i;
            while i < len && chars[i].is_alphanumeric() {
                i += 1;
            }
            if i < len && chars[i] == '-' {
                let mut candidate_end = i + 1;
                while candidate_end < len
                    && (chars[candidate_end].is_alphanumeric() || chars[candidate_end] == '-')
                {
                    candidate_end += 1;
                }
                while candidate_end > i {
                    let cand: String = chars[start..candidate_end].iter().collect();
                    if known_lower.contains(&cand.to_lowercase()) {
                        break;
                    }
                    candidate_end -= 1;
                }
                if candidate_end > i {
                    i = candidate_end;
                }
            }
            let word: String = chars[start..i].iter().collect();
            let kind = if word == "true" || word == "false" {
                TokenKind::Bool
            } else {
                TokenKind::Identifier
            };
            tokens.push(Token { kind, value: word });
            continue;
        }
        return Err(format!("无法识别的字符：'{c}'"));
    }

    tokens.push(Token {
        kind: TokenKind::End,
        value: String::new(),
    });
    Ok(tokens)
}

#[derive(Debug, Clone)]
enum AstNode {
    Bool(bool),
    Number(f64),
    FuncCall {
        name: String,
        args: Vec<AstNode>,
    },
    Unary {
        op: &'static str,
        operand: Box<AstNode>,
    },
    Binary {
        op: &'static str,
        left: Box<AstNode>,
        right: Box<AstNode>,
    },
}

fn parse_or_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    let mut left = parse_and_expr(tokens, pos)?;
    while tokens[*pos].kind == TokenKind::Or {
        *pos += 1;
        let right = parse_and_expr(tokens, pos)?;
        left = AstNode::Binary {
            op: "||",
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_and_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    let mut left = parse_compare_expr(tokens, pos)?;
    while tokens[*pos].kind == TokenKind::And {
        *pos += 1;
        let right = parse_compare_expr(tokens, pos)?;
        left = AstNode::Binary {
            op: "&&",
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_compare_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    let mut left = parse_add_expr(tokens, pos)?;
    loop {
        let op = match tokens[*pos].kind {
            TokenKind::Greater => ">",
            TokenKind::Less => "<",
            TokenKind::Equal => "=",
            _ => break,
        };
        *pos += 1;
        let right = parse_add_expr(tokens, pos)?;
        left = AstNode::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_add_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    let mut left = parse_mul_expr(tokens, pos)?;
    loop {
        let op = match tokens[*pos].kind {
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            _ => break,
        };
        *pos += 1;
        let right = parse_mul_expr(tokens, pos)?;
        left = AstNode::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_mul_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    let mut left = parse_unary_expr(tokens, pos)?;
    loop {
        let op = match tokens[*pos].kind {
            TokenKind::Mul => "*",
            TokenKind::Div => "/",
            _ => break,
        };
        *pos += 1;
        let right = parse_unary_expr(tokens, pos)?;
        left = AstNode::Binary {
            op,
            left: Box::new(left),
            right: Box::new(right),
        };
    }
    Ok(left)
}

fn parse_unary_expr(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    if tokens[*pos].kind == TokenKind::Not {
        *pos += 1;
        return Ok(AstNode::Unary {
            op: "!",
            operand: Box::new(parse_unary_expr(tokens, pos)?),
        });
    }
    if tokens[*pos].kind == TokenKind::Minus {
        *pos += 1;
        return Ok(AstNode::Unary {
            op: "-u",
            operand: Box::new(parse_unary_expr(tokens, pos)?),
        });
    }
    parse_primary(tokens, pos)
}

fn parse_primary(tokens: &[Token], pos: &mut usize) -> Result<AstNode, String> {
    match tokens[*pos].kind {
        TokenKind::LParen => {
            *pos += 1;
            let node = parse_or_expr(tokens, pos)?;
            if tokens[*pos].kind != TokenKind::RParen {
                return Err("缺少右括号".into());
            }
            *pos += 1;
            Ok(node)
        }
        TokenKind::Identifier => {
            let name = tokens[*pos].value.clone();
            *pos += 1;
            if tokens[*pos].kind == TokenKind::LParen {
                *pos += 1;
                let mut args = Vec::new();
                if tokens[*pos].kind != TokenKind::RParen {
                    args.push(parse_or_expr(tokens, pos)?);
                    while tokens[*pos].kind == TokenKind::Comma {
                        *pos += 1;
                        args.push(parse_or_expr(tokens, pos)?);
                    }
                }
                if tokens[*pos].kind != TokenKind::RParen {
                    return Err(format!("函数 {name} 缺少右括号"));
                }
                *pos += 1;
                Ok(AstNode::FuncCall { name, args })
            } else {
                Ok(AstNode::FuncCall {
                    name,
                    args: Vec::new(),
                })
            }
        }
        TokenKind::Number => {
            let val: f64 = tokens[*pos]
                .value
                .parse()
                .map_err(|_| format!("无效数字：{}", tokens[*pos].value))?;
            *pos += 1;
            Ok(AstNode::Number(val))
        }
        TokenKind::Bool => {
            let val = tokens[*pos].value == "true";
            *pos += 1;
            Ok(AstNode::Bool(val))
        }
        _ => Err(format!("意外的 token：{}", tokens[*pos].value)),
    }
}

#[derive(Debug, Clone, Copy)]
enum EvalVal {
    Bool(bool),
    Num(f64),
}

impl EvalVal {
    fn as_bool(self) -> bool {
        match self {
            EvalVal::Bool(b) => b,
            EvalVal::Num(n) => n > 0.0,
        }
    }

    fn as_num(self) -> f64 {
        match self {
            EvalVal::Num(n) => n,
            EvalVal::Bool(b) => {
                if b {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
struct TargetRef {
    index: Option<i32>,
    name: Option<String>,
}

#[derive(Debug, Clone)]
struct ExecEvent {
    index: i32,
    name: String,
    time_secs: f64,
}

/// 条件表达式求值器（对齐 C# `ConditionEvaluator`）。
pub struct ConditionEvaluator {
    battle_start: Instant,
    last_check_time: Instant,
    exec_history: Vec<ExecEvent>,
    action_names_lower: HashSet<String>,
    known_identifiers_lower: HashSet<String>,
    team_slots: Vec<(usize, String)>,
    active_slot: Option<usize>,
    q_ready_cache: Option<HashSet<usize>>,
    low_hp_cache: Option<bool>,
}

impl ConditionEvaluator {
    pub fn new(team_slots: Vec<(usize, String)>, action_names: &[String]) -> Self {
        let action_names_lower: HashSet<String> =
            action_names.iter().map(|s| s.to_lowercase()).collect();
        let mut known_identifiers_lower: HashSet<String> =
            FUNCTION_NAMES.iter().map(|s| s.to_lowercase()).collect();
        for n in &action_names_lower {
            known_identifiers_lower.insert(n.clone());
        }
        let now = Instant::now();
        Self {
            battle_start: now,
            last_check_time: now,
            exec_history: Vec::new(),
            action_names_lower,
            known_identifiers_lower,
            team_slots,
            active_slot: None,
            q_ready_cache: None,
            low_hp_cache: None,
        }
    }

    pub fn clear_frame_cache(&mut self) {
        self.q_ready_cache = None;
        self.low_hp_cache = None;
    }

    pub fn set_active_slot(&mut self, slot: Option<usize>) {
        self.active_slot = slot;
    }

    pub fn mark_check_time(&mut self) {
        self.last_check_time = Instant::now();
    }

    pub fn update_last_exec_time(&mut self, index: i32, name: &str) {
        self.exec_history.push(ExecEvent {
            index,
            name: name.to_string(),
            time_secs: self.battle_start.elapsed().as_secs_f64(),
        });
    }

    pub fn evaluate<Io: FightIo + ?Sized>(
        &mut self,
        io: &mut Io,
        expression: &str,
        current_index: i32,
        character_name: &str,
        action_name: &str,
    ) -> bool {
        if expression.trim().is_empty() {
            return true;
        }
        let tokens = match tokenize(expression, &self.known_identifiers_lower) {
            Ok(t) => t,
            Err(e) => {
                io.log(
                    FightLogLevel::Warn,
                    format!("条件表达式词法失败：{expression}，{e}"),
                );
                return false;
            }
        };
        let mut pos = 0usize;
        let ast = match parse_or_expr(&tokens, &mut pos) {
            Ok(a) => a,
            Err(e) => {
                io.log(
                    FightLogLevel::Warn,
                    format!("条件表达式语法失败：{expression}，{e}"),
                );
                return false;
            }
        };
        match self.eval(io, &ast, current_index, character_name, action_name) {
            Ok(val) => val.as_bool(),
            Err(e) => {
                io.log(
                    FightLogLevel::Warn,
                    format!("条件表达式求值失败：{expression}，{e}"),
                );
                false
            }
        }
    }

    fn eval<Io: FightIo + ?Sized>(
        &mut self,
        io: &mut Io,
        node: &AstNode,
        current_index: i32,
        character_name: &str,
        action_name: &str,
    ) -> Result<EvalVal, String> {
        match node {
            AstNode::Bool(b) => Ok(EvalVal::Bool(*b)),
            AstNode::Number(n) => Ok(EvalVal::Num(*n)),
            AstNode::Unary { op, operand } => {
                let v = self.eval(io, operand, current_index, character_name, action_name)?;
                Ok(match *op {
                    "!" => EvalVal::Bool(!v.as_bool()),
                    "-u" => EvalVal::Num(-v.as_num()),
                    _ => EvalVal::Bool(false),
                })
            }
            AstNode::Binary { op, left, right } => {
                let lv = self.eval(io, left, current_index, character_name, action_name)?;
                if *op == "&&" {
                    return Ok(EvalVal::Bool(
                        lv.as_bool()
                            && self
                                .eval(io, right, current_index, character_name, action_name)?
                                .as_bool(),
                    ));
                }
                if *op == "||" {
                    return Ok(EvalVal::Bool(
                        lv.as_bool()
                            || self
                                .eval(io, right, current_index, character_name, action_name)?
                                .as_bool(),
                    ));
                }
                let rv = self.eval(io, right, current_index, character_name, action_name)?;
                let (ln, rn) = (lv.as_num(), rv.as_num());
                Ok(match *op {
                    ">" => EvalVal::Bool(ln > rn),
                    "<" => EvalVal::Bool(ln < rn),
                    "=" => EvalVal::Bool((ln - rn).abs() < 0.0001),
                    "+" => EvalVal::Num(ln + rn),
                    "-" => EvalVal::Num(ln - rn),
                    "*" => EvalVal::Num(ln * rn),
                    "/" => EvalVal::Num(if rn != 0.0 { ln / rn } else { 0.0 }),
                    _ => EvalVal::Bool(false),
                })
            }
            AstNode::FuncCall { name, args } => {
                self.eval_func(io, name, args, current_index, character_name, action_name)
            }
        }
    }

    fn resolve_target<Io: FightIo + ?Sized>(
        &mut self,
        io: &mut Io,
        node: &AstNode,
        current_index: i32,
        character_name: &str,
        action_name: &str,
    ) -> Result<TargetRef, String> {
        if let AstNode::Number(n) = node {
            return Ok(TargetRef {
                index: Some(*n as i32),
                name: None,
            });
        }
        if let AstNode::FuncCall { name, args } = node
            && args.is_empty()
        {
            if !self.action_names_lower.contains(&name.to_lowercase()) {
                return Err(format!(
                    "未知动作名称：{name}，按名称查询必须使用策略中已声明的动作名"
                ));
            }
            return Ok(TargetRef {
                index: None,
                name: Some(name.clone()),
            });
        }
        let val = self.eval(io, node, current_index, character_name, action_name)?;
        Ok(TargetRef {
            index: Some(val.as_num() as i32),
            name: None,
        })
    }

    fn matches_target(e: &ExecEvent, target: &TargetRef) -> bool {
        match (&target.index, &target.name) {
            (Some(idx), Some(name)) => e.index == *idx && e.name.eq_ignore_ascii_case(name),
            (None, Some(name)) => e.name.eq_ignore_ascii_case(name),
            (Some(idx), None) => e.index == *idx,
            (None, None) => false,
        }
    }

    fn get_last_exec_elapsed(&self, target: &TargetRef) -> Option<f64> {
        let now_t = self.battle_start.elapsed().as_secs_f64();
        for e in self.exec_history.iter().rev() {
            if Self::matches_target(e, target) {
                return Some(now_t - e.time_secs);
            }
        }
        None
    }

    fn eval_func<Io: FightIo + ?Sized>(
        &mut self,
        io: &mut Io,
        raw_name: &str,
        args: &[AstNode],
        current_index: i32,
        character_name: &str,
        action_name: &str,
    ) -> Result<EvalVal, String> {
        match raw_name.to_lowercase().as_str() {
            "last-exec" => {
                if args.is_empty() {
                    return Ok(EvalVal::Bool(false));
                }
                let time_sec = self
                    .eval(io, &args[0], current_index, character_name, action_name)?
                    .as_num();
                let greater = match args.get(1) {
                    Some(AstNode::Bool(b)) => *b,
                    _ => true,
                };
                let target = if let Some(arg2) = args.get(2) {
                    self.resolve_target(io, arg2, current_index, character_name, action_name)?
                } else {
                    TargetRef {
                        index: Some(current_index),
                        name: Some(action_name.to_string()),
                    }
                };
                let elapsed = self.get_last_exec_elapsed(&target);
                Ok(EvalVal::Bool(match elapsed {
                    None => greater,
                    Some(e) => {
                        if greater {
                            e > time_sec
                        } else {
                            e < time_sec
                        }
                    }
                }))
            }
            "q-ready" => {
                let target_char = match args.first() {
                    Some(AstNode::FuncCall { name, args: a }) if a.is_empty() => name.as_str(),
                    _ => character_name,
                };
                if self.q_ready_cache.is_none() {
                    let mut ready = HashSet::new();
                    for &(slot, _) in &self.team_slots {
                        if io.is_background_burst_ready(slot) {
                            ready.insert(slot);
                        }
                    }
                    if let Some(active) = self.active_slot
                        && io.burst_state() == SkillCdState::Ready
                    {
                        ready.insert(active);
                    }
                    self.q_ready_cache = Some(ready);
                }
                let cache = self.q_ready_cache.as_ref().unwrap();
                let hit = self.team_slots.iter().any(|(slot, name)| {
                    (target_char.is_empty() || name.eq_ignore_ascii_case(target_char))
                        && cache.contains(slot)
                });
                Ok(EvalVal::Bool(hit))
            }
            "e-ready" => {
                let target_char = match args.first() {
                    Some(AstNode::FuncCall { name, args: a }) if a.is_empty() => name.as_str(),
                    _ => character_name,
                };
                if target_char.is_empty() {
                    return Ok(EvalVal::Bool(false));
                }
                Ok(EvalVal::Bool(e_cd_ready(target_char)))
            }
            "e-cd" => {
                let target_char = match args.first() {
                    Some(AstNode::FuncCall { name, args: a }) if a.is_empty() => name.as_str(),
                    _ => character_name,
                };
                if target_char.is_empty() {
                    return Ok(EvalVal::Num(0.0));
                }
                Ok(EvalVal::Num(e_cd_remaining(target_char)))
            }
            "low-hp" => {
                if self.low_hp_cache.is_none() {
                    self.low_hp_cache = Some(io.is_current_avatar_low_hp());
                }
                Ok(EvalVal::Bool(self.low_hp_cache.unwrap_or(false)))
            }
            "battle-time" => {
                if args.is_empty() {
                    return Ok(EvalVal::Bool(false));
                }
                let time_sec = self
                    .eval(io, &args[0], 0, character_name, action_name)?
                    .as_num();
                let greater = match args.get(1) {
                    Some(AstNode::Bool(b)) => *b,
                    _ => true,
                };
                let elapsed = self.battle_start.elapsed().as_secs_f64();
                Ok(EvalVal::Bool(if greater {
                    elapsed > time_sec
                } else {
                    elapsed < time_sec
                }))
            }
            "in-party" => {
                let Some(AstNode::FuncCall { name, args: a }) = args.first() else {
                    return Ok(EvalVal::Bool(false));
                };
                if !a.is_empty() {
                    return Ok(EvalVal::Bool(false));
                }
                let present = self
                    .team_slots
                    .iter()
                    .any(|(_, n)| n.eq_ignore_ascii_case(name));
                Ok(EvalVal::Bool(present))
            }
            "onfield" => {
                if character_name.is_empty() {
                    return Ok(EvalVal::Bool(false));
                }
                if self.active_slot.is_none() {
                    let idx = io.active_avatar_index();
                    if idx > 0 {
                        self.active_slot = Some(idx as usize);
                    }
                }
                let Some(active) = self.active_slot else {
                    return Ok(EvalVal::Bool(false));
                };
                let is_on = self
                    .team_slots
                    .iter()
                    .any(|(slot, n)| *slot == active && n.eq_ignore_ascii_case(character_name));
                Ok(EvalVal::Bool(is_on))
            }
            "t" => Ok(EvalVal::Num(self.battle_start.elapsed().as_secs_f64())),
            "last-check" => Ok(EvalVal::Num(self.last_check_time.elapsed().as_secs_f64())),
            "since" => {
                let target = if let Some(arg0) = args.first() {
                    self.resolve_target(io, arg0, current_index, character_name, action_name)?
                } else {
                    TargetRef {
                        index: Some(current_index),
                        name: Some(action_name.to_string()),
                    }
                };
                Ok(EvalVal::Num(
                    self.get_last_exec_elapsed(&target)
                        .unwrap_or(f64::INFINITY),
                ))
            }
            "count" => {
                let now_t = self.battle_start.elapsed().as_secs_f64();
                let target = if let Some(arg0) = args.first() {
                    self.resolve_target(io, arg0, current_index, character_name, action_name)?
                } else {
                    TargetRef {
                        index: Some(current_index),
                        name: Some(action_name.to_string()),
                    }
                };
                let start = if let Some(arg1) = args.get(1) {
                    self.eval(io, arg1, current_index, character_name, action_name)?
                        .as_num()
                } else {
                    0.0
                };
                let end = if let Some(arg2) = args.get(2) {
                    self.eval(io, arg2, current_index, character_name, action_name)?
                        .as_num()
                } else {
                    now_t
                };
                let cnt = self
                    .exec_history
                    .iter()
                    .filter(|e| {
                        Self::matches_target(e, &target)
                            && e.time_secs >= start
                            && e.time_secs <= end
                    })
                    .count();
                Ok(EvalVal::Num(cnt as f64))
            }
            "min" | "max" => {
                if args.is_empty() {
                    return Ok(EvalVal::Num(0.0));
                }
                let is_max = raw_name.eq_ignore_ascii_case("max");
                let mut acc = if is_max {
                    f64::NEG_INFINITY
                } else {
                    f64::INFINITY
                };
                for arg in args {
                    let v = self
                        .eval(io, arg, current_index, character_name, action_name)?
                        .as_num();
                    acc = if is_max { acc.max(v) } else { acc.min(v) };
                }
                Ok(EvalVal::Num(acc))
            }
            other => Err(format!("未知条件函数：{other}")),
        }
    }
}

// ===========================================================================
// 3. JSON 策略主执行引擎（AutoFightJsonTask.cs）
// ===========================================================================

#[derive(Debug, Clone)]
struct PrioritizedAction<'a> {
    action: &'a JsonAction,
    expression: &'a str,
    priority: i32,
}

/// 运行 JSON 战斗策略（对齐 C# `AutoFightJsonTask.Start`）。
pub fn run_json_strategy<Io: FightIo>(
    io: &mut Io,
    param: &FightParam,
    strategy: &JsonCombatStrategy,
) -> Result<FightRunResult, String> {
    io.prepare_combat_vision()?;
    let team_rec = if !param.forced_team_names.is_empty() {
        crate::fight::io::TeamRecognition::from_names(&param.forced_team_names)
    } else {
        io.recognize_team()?
    };
    if !team_rec.identities_complete || team_rec.slots.is_empty() {
        return Err("JSON 策略：队伍角色识别不完整，无法开始战斗".to_string());
    }

    let mut team_slots: Vec<(usize, String)> = Vec::new();
    let mut avatars: Vec<Avatar> = Vec::new();
    for slot in &team_rec.slots {
        if let Some(name) = &slot.name {
            team_slots.push((slot.position, name.clone()));
            avatars.push(Avatar::new(name.clone(), slot.position, -1.0));
        }
    }
    let team_names_lower: HashSet<String> = team_slots
        .iter()
        .map(|(_, n)| n.to_lowercase())
        .collect();

    io.log(
        FightLogLevel::Info,
        format!(
            "JSON 策略「{}」：当前队伍角色：{}",
            strategy.info.name,
            team_slots
                .iter()
                .map(|(_, n)| n.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );

    // 过滤并展开优先级条目（1 主条件 + N morePriorities），稳定排序。
    let mut valid_actions: Vec<PrioritizedAction<'_>> = Vec::new();
    for action in &strategy.actions {
        if !action.character.is_empty()
            && !team_names_lower.contains(&action.character.to_lowercase())
        {
            continue;
        }
        valid_actions.push(PrioritizedAction {
            action,
            expression: action.condition.expression.as_str(),
            priority: action.index,
        });
        for mp in &action.more_priorities {
            valid_actions.push(PrioritizedAction {
                action,
                expression: mp.expression.as_str(),
                priority: mp.priority,
            });
        }
    }
    valid_actions.sort_by_key(|p| p.priority);

    if valid_actions.is_empty() {
        io.log(
            FightLogLevel::Warn,
            "JSON 策略：没有可用的动作节点，跳过战斗".to_string(),
        );
        return Ok(FightRunResult {
            outcome: FightOutcome::Finished,
            stats: FightStats::default(),
        });
    }

    let action_names: Vec<String> = strategy
        .actions
        .iter()
        .filter(|a| !a.name.is_empty())
        .map(|a| a.name.clone())
        .collect();
    let mut evaluator = ConditionEvaluator::new(team_slots.clone(), &action_names);
    let mut current_avatar_name = team_slots
        .first()
        .map(|(_, n)| n.clone())
        .unwrap_or_default();
    let initial_active = io.active_avatar_index();
    if initial_active > 0 {
        evaluator.set_active_slot(Some(initial_active as usize));
        if let Some((_, n)) = team_slots.iter().find(|(s, _)| *s == initial_active as usize) {
            current_avatar_name = n.clone();
        }
    }

    // 1. 战斗前动作（info.preActions）
    for pre in &strategy.info.pre_actions {
        if io.is_cancelled() {
            return Ok(FightRunResult {
                outcome: FightOutcome::Cancelled,
                stats: FightStats::default(),
            });
        }
        let line = pre.trim();
        if line.is_empty() {
            continue;
        }
        let script = parse_context(line, false, Some(&current_avatar_name))?;
        execute_once(io, &script, Some(&mut avatars))?;
        io.log(FightLogLevel::Info, format!("战斗前动作：{line}"));
        io.sleep_ms(300);
    }

    // 2. 主战斗循环
    let timeout = Duration::from_secs(param.timeout_seconds.max(5));
    let started = Instant::now();
    let mut finish_state = FinishState::default();
    let mut last_check_at = Instant::now();
    let mut stats = FightStats::default();
    let mut outcome = FightOutcome::Finished;
    let mut last_logged_action = String::new();
    let mut last_log_time = Instant::now() - Duration::from_secs(10);

    loop {
        if io.is_cancelled() {
            outcome = FightOutcome::Cancelled;
            break;
        }
        if started.elapsed() >= timeout {
            io.log(FightLogLevel::Info, "JSON 策略：战斗超时结束".to_string());
            outcome = FightOutcome::Timeout;
            break;
        }

        evaluator.clear_frame_cache();
        let mut any_executed = false;
        let mut fight_ended = false;
        let prev_avatar_name = current_avatar_name.clone();

        for entry in &valid_actions {
            if io.is_cancelled() {
                outcome = FightOutcome::Cancelled;
                fight_ended = true;
                break;
            }
            let action = entry.action;
            if !evaluator.evaluate(
                io,
                entry.expression,
                action.index,
                &action.character,
                &action.name,
            ) {
                continue;
            }

            // 更快触发战斗结束检查（参照 txt 逻辑）
            if param.finish_detect_enabled && param.finish.fast_check_enabled {
                let should_check = (param.finish.check_time_seconds > 0.0
                    && last_check_at.elapsed().as_secs_f64() > param.finish.check_time_seconds)
                    || param
                        .finish
                        .check_names
                        .iter()
                        .any(|n| n.eq_ignore_ascii_case(&prev_avatar_name));
                if should_check {
                    let delay_ms = param
                        .finish
                        .delay_times
                        .get(&prev_avatar_name)
                        .copied()
                        .unwrap_or(param.finish.delay_time_ms);
                    let now = Instant::now();
                    let ended = check_fight_finish(
                        io,
                        &param.finish,
                        delay_ms,
                        param.finish.detect_delay_time_ms,
                        started,
                        &mut finish_state,
                        now,
                    )?;
                    last_check_at = Instant::now();
                    evaluator.mark_check_time();
                    if ended {
                        io.log(
                            FightLogLevel::Info,
                            format!("{} 检测到战斗结束", action.character),
                        );
                        fight_ended = true;
                        break;
                    }
                }
            }

            let target_char = if action.character.is_empty() {
                current_avatar_name.clone()
            } else {
                action.character.clone()
            };

            // 切人（若动作指定了角色）
            if !action.character.is_empty()
                && let Some((slot, _)) = team_slots
                    .iter()
                    .find(|(_, n)| n.eq_ignore_ascii_case(&action.character))
            {
                let vk = fight_vk::switch_member(*slot);
                if vk != 0 && evaluator.active_slot != Some(*slot) {
                    io.key_tap(vk, 50);
                    io.sleep_ms(120);
                }
                evaluator.set_active_slot(Some(*slot));
                current_avatar_name = action.character.clone();
            }

            // 日志防刷（1 秒内同名只输出一次）
            if !action.name.is_empty()
                && (action.name != last_logged_action
                    || last_log_time.elapsed() >= Duration::from_secs(1))
            {
                io.log(FightLogLevel::Info, format!("自动战斗：{}", action.name));
                last_logged_action = action.name.clone();
                last_log_time = Instant::now();
            }

            // 解析并执行动作指令
            if let Ok(script) = build_action_script(&target_char, &action.action) {
                let has_check = script
                    .commands
                    .iter()
                    .any(|c| c.method == CombatMethod::Check);
                execute_once(io, &script, Some(&mut avatars))?;

                if has_check && param.finish_detect_enabled {
                    let now = Instant::now();
                    let ended = check_fight_finish(
                        io,
                        &param.finish,
                        param.finish.delay_time_ms,
                        param.finish.detect_delay_time_ms,
                        started,
                        &mut finish_state,
                        now,
                    )?;
                    last_check_at = Instant::now();
                    evaluator.mark_check_time();
                    if ended {
                        io.log(
                            FightLogLevel::Info,
                            format!("{} 检测到战斗结束", action.name),
                        );
                        fight_ended = true;
                        break;
                    }
                }

                // ensureCast：确保 E 技能进入冷却，至多重试 5 次（对齐 C# AutoFightJsonTask.cs:327-361）
                if action.ensure_cast {
                    let mut retry = 5u32;
                    while retry > 0
                        && !io.is_cancelled()
                        && !io.is_skill_icon_on_cd_by_white_pixels(false)
                    {
                        io.log(
                            FightLogLevel::Warn,
                            format!("{} 未检测到技能冷却，重新执行", action.name),
                        );
                        io.release_all_keys();
                        io.mouse_left_click();
                        io.key_tap(fight_vk::DROP, 40);
                        io.sleep_ms(200);
                        execute_once(io, &script, Some(&mut avatars))?;
                        io.sleep_ms(30);
                        retry -= 1;
                    }
                }
            }

            io.release_all_keys();
            evaluator.update_last_exec_time(action.index, &action.name);
            current_avatar_name = target_char;
            any_executed = true;
            stats.count_fight += 1;

            // 执行完第一个满足条件的动作后，从最高优先级重新判断
            break;
        }

        if fight_ended {
            break;
        }
        if !any_executed {
            io.sleep_ms(200);
        }
    }

    io.release_all_keys();
    stats.elapsed_ms = started.elapsed().as_millis() as u64;
    stats.rotation_count = finish_state.rotation_count;

    // 战后拾取
    if outcome == FightOutcome::Finished && param.pick_drops_after_fight_enabled {
        io.pick_drops(param.pick_drops_after_fight_seconds);
    }

    Ok(FightRunResult { outcome, stats })
}

fn build_action_script(character: &str, action_expr: &str) -> Result<CombatScript, String> {
    let trimmed = action_expr.trim();
    if trimmed.is_empty() {
        let mut names = HashSet::new();
        names.insert(character.to_string());
        return Ok(CombatScript {
            name: String::new(),
            path: String::new(),
            avatar_names: names,
            commands: Vec::new(),
        });
    }
    let line = format!("{character} {trimmed}");
    parse_context(&line, false, Some(character))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fight::io::TeamRecognition;

    struct MockJsonIo {
        team: Vec<String>,
        active: i32,
        q_ready: Vec<usize>,
        low_hp: bool,
        finish_after_checks: usize,
        checks: usize,
        executed_logs: Vec<String>,
    }

    impl FightIo for MockJsonIo {
        fn recognize_team(&mut self) -> Result<TeamRecognition, String> {
            Ok(TeamRecognition::from_names(&self.team))
        }
        fn active_avatar_index(&mut self) -> i32 {
            self.active
        }
        fn is_background_burst_ready(&mut self, slot: usize) -> bool {
            self.q_ready.contains(&slot)
        }
        fn burst_state(&mut self) -> SkillCdState {
            if self.active > 0 && self.q_ready.contains(&(self.active as usize)) {
                SkillCdState::Ready
            } else {
                SkillCdState::Cooldown
            }
        }
        fn is_current_avatar_low_hp(&mut self) -> bool {
            self.low_hp
        }
        fn log(&mut self, _level: FightLogLevel, message: String) {
            self.executed_logs.push(message);
        }
        fn sleep_ms(&mut self, _ms: u64) {}
        fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
            self.checks += 1;
            if self.checks >= self.finish_after_checks {
                // 匹配白块 + 黄条 → 编队界面打开 → 判定战斗结束
                Some([(255, 255, 255), (0, 200, 255)])
            } else {
                Some([(0, 0, 0), (0, 0, 0)])
            }
        }
    }

    #[test]
    fn parses_json_strategy_and_validates_action_names() {
        let json = r#"{
            "info": { "name": "芙芙测试", "author": "bgi", "preActions": [] },
            "actions": [
                {
                    "name": "芙芙-e-开场",
                    "character": "芙宁娜",
                    "action": "e,wait(0.2)",
                    "condition": { "expression": "since(芙芙-e-开场) > 10 && in-party(芙宁娜)" },
                    "index": 1,
                    "morePriorities": [
                        { "expression": "t < 2", "priority": 0 }
                    ]
                }
            ]
        }"#;
        let strategy = parse_json_strategy(json).expect("合法 JSON 策略应解析成功");
        assert_eq!(strategy.info.name, "芙芙测试");
        assert_eq!(strategy.actions.len(), 1);
        assert_eq!(strategy.actions[0].more_priorities.len(), 1);

        // 动作名不能与内置函数同名或含非法字符
        let bad = r#"{
            "info": { "name": "坏策略" },
            "actions": [{ "name": "q-ready", "character": "芙宁娜", "action": "q", "index": 1 }]
        }"#;
        assert!(parse_json_strategy(bad).is_err());
    }

    #[test]
    fn condition_evaluator_handles_hyphenated_names_and_operators() {
        let mut io = MockJsonIo {
            team: vec!["芙宁娜".into(), "那维莱特".into()],
            active: 1,
            q_ready: vec![1],
            low_hp: true,
            finish_after_checks: 99,
            checks: 0,
            executed_logs: Vec::new(),
        };
        let mut ev = ConditionEvaluator::new(
            vec![(1, "芙宁娜".into()), (2, "那维莱特".into())],
            &["芙芙-e-开场".into()],
        );
        ev.set_active_slot(Some(1));
        assert!(ev.evaluate(&mut io, "q-ready() && low-hp() && onfield()", 1, "芙宁娜", "芙芙-e-开场"));
        assert!(ev.evaluate(&mut io, "since(芙芙-e-开场) > 5 && count(芙芙-e-开场) = 0", 1, "芙宁娜", "芙芙-e-开场"));
        assert!(ev.evaluate(&mut io, "min(10, 3) + max(1, 4) = 7", 1, "芙宁娜", "芙芙-e-开场"));
        assert!(!ev.evaluate(&mut io, "since(不存在的动作) > 1", 1, "芙宁娜", "芙芙-e-开场"));

        ev.update_last_exec_time(1, "芙芙-e-开场");
        assert!(ev.evaluate(&mut io, "count(芙芙-e-开场) = 1 && since() < 5", 1, "芙宁娜", "芙芙-e-开场"));
    }
}
