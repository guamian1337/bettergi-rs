//! JSON 战斗策略条件表达式词法、AST 与求值器（移植自 `ConditionEvaluator.cs`）。

use std::collections::HashSet;
use std::time::Instant;

use crate::fight::avatar::{e_cd_ready, e_cd_remaining};
use crate::fight::io::{FightIo, FightLogLevel, SkillCdState};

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
    pub(super) active_slot: Option<usize>,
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
