//! 战斗策略解析器（移植 C# `AutoFight/Script/CombatScriptParser.cs` + `CombatCommand.cs` + `Method.cs` + `CombatScriptBag.cs`）。
//!
//! 策略文本格式（与 C# 完全一致）：
//! - 行格式 `角色名 cmd(arg,arg),cmd2(...)`，角色名以**括号嵌套深度为 0 的第一个空格**分隔
//! - `//` 或 `#` 开头为注释；全角 `（ ） ，` 归一为半角；`;` 拆分同行多命令
//! - `|` 分隔同一条线的并行段（扁平化为顺序命令）
//! - `round(1)` / `round(1,3-5)` 修饰其后同段命令的生效回合
//! - 无角色名前缀时默认 [`CURRENT_AVATAR_NAME`]（`validate=true` 且无默认角色时解析失败）
//! - `keydown/keyup/keypress` 入参为 VK 枚举名（`VK_W` / `E` / `space`）

use std::collections::HashSet;
use std::path::Path;

use crate::fight::avatar::CombatAvatarTable;

/// 占位角色名：执行时实时识别当前场上角色（`CombatScriptParser.CurrentAvatarName`）。
pub const CURRENT_AVATAR_NAME: &str = "当前角色";

/// 战斗指令类别（`Method`，别名表一致）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CombatMethod {
    Skill,
    Burst,
    Attack,
    Charge,
    Wait,
    Ready,
    Check,
    Walk,
    W,
    A,
    S,
    D,
    Dash,
    Jump,
    MouseDown,
    MouseUp,
    Click,
    MoveBy,
    KeyDown,
    KeyUp,
    KeyPress,
    Scroll,
    Round,
}

impl CombatMethod {
    /// `Method.GetEnumByCode`：按别名匹配，未知方法报错。
    pub fn from_code(code: &str) -> Result<Self, String> {
        match code {
            "skill" | "e" => Ok(Self::Skill),
            "burst" | "q" => Ok(Self::Burst),
            "attack" | "普攻" | "普通攻击" => Ok(Self::Attack),
            "charge" | "重击" => Ok(Self::Charge),
            "wait" | "after" | "等待" => Ok(Self::Wait),
            "ready" | "完成" => Ok(Self::Ready),
            "check" | "检测" => Ok(Self::Check),
            "walk" | "行走" => Ok(Self::Walk),
            "w" => Ok(Self::W),
            "a" => Ok(Self::A),
            "s" => Ok(Self::S),
            "d" => Ok(Self::D),
            // C# 中 Aim 未加入 Values，按未知方法处理
            "dash" | "冲刺" => Ok(Self::Dash),
            "jump" | "j" | "跳跃" => Ok(Self::Jump),
            "mousedown" => Ok(Self::MouseDown),
            "mouseup" => Ok(Self::MouseUp),
            "click" => Ok(Self::Click),
            "moveby" => Ok(Self::MoveBy),
            "keydown" => Ok(Self::KeyDown),
            "keyup" => Ok(Self::KeyUp),
            "keypress" => Ok(Self::KeyPress),
            "scroll" | "verticalscroll" => Ok(Self::Scroll),
            "round" => Ok(Self::Round),
            other => Err(format!("战斗策略脚本中出现未知的方法：{other}")),
        }
    }

    /// 宏类指令：换人豁免集合（`CombatCommand.Execute` 的非宏判断）。
    pub fn is_macro(&self) -> bool {
        matches!(
            self,
            Self::Wait
                | Self::MouseDown
                | Self::MouseUp
                | Self::Click
                | Self::MoveBy
                | Self::KeyDown
                | Self::KeyUp
                | Self::KeyPress
                | Self::Scroll
                | Self::Ready
        )
    }
}

/// 单条战斗指令（`CombatCommand`）。
#[derive(Debug, Clone)]
pub struct CombatCommand {
    /// 所属角色（标准中文名或 [`CURRENT_AVATAR_NAME`]）
    pub name: String,
    pub method: CombatMethod,
    pub args: Vec<String>,
    /// `round()` 标记的生效回合，空 = 每回合生效
    pub activating_round: Vec<i32>,
}

impl CombatCommand {
    fn new(name: &str, command: &str) -> Result<Self, String> {
        let name = name.trim();
        let command = command.trim();
        let start_index = command.find('(');
        let (method_str, args): (&str, Vec<String>) = match start_index {
            Some(idx) if idx > 0 => {
                let end_index = command[idx..]
                    .find(')')
                    .map(|rel| idx + rel)
                    .ok_or_else(|| format!("战斗脚本格式错误，指令 {command} 括号不完整"))?;
                let method = command[..idx].trim();
                let parameters = &command[idx + 1..end_index];
                let args = parameters
                    .split(',')
                    .map(|p| p.trim().to_string())
                    .collect();
                (method, args)
            }
            _ => (command, Vec::new()),
        };

        let method = CombatMethod::from_code(method_str)?;

        // 参数校验（C# CombatCommand 构造函数，validate 标志只影响角色前缀错误）
        match method {
            CombatMethod::Walk => {
                if args.len() != 2 {
                    return Err(
                        "walk方法必须有两个入参，第一个参数是方向，第二个参数是行走时间。例：walk(s, 0.2)"
                            .to_string(),
                    );
                }
                let s = parse_seconds(&args[1])?;
                if s <= 0.0 {
                    return Err("行走时间必须大于0".to_string());
                }
            }
            CombatMethod::W | CombatMethod::A | CombatMethod::S | CombatMethod::D => {
                if args.len() != 1 {
                    return Err("w/a/s/d方法必须有一个入参，代表行走时间。例：d(0.5)".to_string());
                }
            }
            CombatMethod::MoveBy => {
                if args.len() != 2 {
                    return Err(
                        "moveby方法必须有两个入参，分别是x和y。例：moveby(100, 100)".to_string()
                    );
                }
            }
            CombatMethod::KeyDown | CombatMethod::KeyUp | CombatMethod::KeyPress => {
                let method_name = match method {
                    CombatMethod::KeyDown => "keydown",
                    CombatMethod::KeyUp => "keyup",
                    CombatMethod::KeyPress => "keypress",
                    _ => unreachable!(),
                };
                if args.len() != 1 {
                    return Err(format!(
                        "{method_name}方法必须有一个入参，代表按键（当前 {} 个参数）",
                        args.len()
                    ));
                }
                if parse_vk_name(&args[0]).is_none() {
                    return Err(format!(
                        "{method_name}方法的入参必须是VirtualKeyCodes枚举中的值，当前入参 {} 不合法",
                        args[0]
                    ));
                }
            }
            CombatMethod::Scroll => {
                if args.len() != 1 {
                    return Err(
                        "scroll方法必须有一个入参，代表滚动格数。例：scroll(1) 或 scroll(-1)"
                            .to_string(),
                    );
                }
                if args[0].trim().parse::<i32>().is_err() {
                    return Err("滚动格数必须是整数".to_string());
                }
            }
            _ => {}
        }

        Ok(Self {
            name: name.to_string(),
            method,
            args,
            activating_round: Vec::new(),
        })
    }

    /// 固定 InvariantCulture 小数解析（`ParseSeconds`：策略文本小数点固定为 `.`）。
    pub fn arg_seconds(&self, index: usize) -> Result<f64, String> {
        parse_seconds(
            self.args
                .get(index)
                .ok_or_else(|| format!("指令 {} 缺少第 {} 个参数", self.method_str(), index + 1))?,
        )
    }

    pub fn arg_i64(&self, index: usize) -> Result<i64, String> {
        self.args
            .get(index)
            .ok_or_else(|| format!("指令 {} 缺少第 {} 个参数", self.method_str(), index + 1))?
            .trim()
            .parse::<i64>()
            .map_err(|e| format!("参数 {} 解析失败: {e}", self.args[index]))
    }

    pub fn has_arg(&self, value: &str) -> bool {
        self.args.iter().any(|a| a == value)
    }

    fn method_str(&self) -> &'static str {
        match self.method {
            CombatMethod::Skill => "skill",
            CombatMethod::Burst => "burst",
            CombatMethod::Attack => "attack",
            CombatMethod::Charge => "charge",
            CombatMethod::Wait => "wait",
            CombatMethod::Ready => "ready",
            CombatMethod::Check => "check",
            CombatMethod::Walk => "walk",
            CombatMethod::W => "w",
            CombatMethod::A => "a",
            CombatMethod::S => "s",
            CombatMethod::D => "d",
            CombatMethod::Dash => "dash",
            CombatMethod::Jump => "jump",
            CombatMethod::MouseDown => "mousedown",
            CombatMethod::MouseUp => "mouseup",
            CombatMethod::Click => "click",
            CombatMethod::MoveBy => "moveby",
            CombatMethod::KeyDown => "keydown",
            CombatMethod::KeyUp => "keyup",
            CombatMethod::KeyPress => "keypress",
            CombatMethod::Scroll => "scroll",
            CombatMethod::Round => "round",
        }
    }
}

pub fn parse_seconds(value: &str) -> Result<f64, String> {
    value
        .trim()
        .parse::<f64>()
        .map_err(|e| format!("时间参数 {value} 解析失败: {e}"))
}

/// 单份策略脚本（`CombatScript`）。
#[derive(Debug, Clone, Default)]
pub struct CombatScript {
    pub name: String,
    pub path: String,
    /// 出现过的角色名（含 [`CURRENT_AVATAR_NAME`] 占位）
    pub avatar_names: HashSet<String>,
    pub commands: Vec<CombatCommand>,
}

/// 策略集合与队伍匹配（`CombatScriptBag`）。
#[derive(Debug, Clone, Default)]
pub struct CombatScriptBag {
    pub scripts: Vec<CombatScript>,
}

impl CombatScriptBag {
    pub fn single(script: CombatScript) -> Self {
        Self {
            scripts: vec![script],
        }
    }

    /// `SelectCombatScript`：按队伍命中人数最多者优先，人数相同取策略角色更少的。
    pub fn select_combat_script(
        &self,
        avatar_names: &[String],
    ) -> Result<(&CombatScript, usize), String> {
        let mut best: Option<(&CombatScript, usize)> = None;
        for script in &self.scripts {
            let match_count = avatar_names
                .iter()
                .filter(|name| script.avatar_names.contains(*name))
                .count();
            if match_count == 0 {
                continue;
            }
            let better = match best {
                None => true,
                Some((best_script, best_count)) => {
                    match_count > best_count
                        || (match_count == best_count
                            && script.avatar_names.len() < best_script.avatar_names.len())
                }
            };
            if better {
                best = Some((script, match_count));
            }
        }
        best.map(|(s, c)| (s, c))
            .ok_or_else(|| "未匹配到任何战斗脚本".to_string())
    }

    /// `FindCombatScript`：匹配并返回（脚本名, 命令克隆）；未完整命中打告警。
    pub fn find_combat_script(
        &self,
        avatar_names: &[String],
    ) -> Result<(String, Vec<CombatCommand>), String> {
        let (script, match_count) = self.select_combat_script(avatar_names)?;
        if match_count == avatar_names.len() {
            tracing::info!("匹配到战斗脚本：{}", script.name);
        } else {
            tracing::warn!(
                "未完整匹配到当前队伍，使用匹配度最高的队伍：{}",
                script.name
            );
        }
        Ok((script.name.clone(), script.commands.clone()))
    }
}

/// `CombatScriptParser.ParseContext`：文本 → 脚本。
///
/// `validate=false` 用于路径节点内联 combat_script（允许无角色前缀）；
/// `default_avatar_name` 为无前缀行的默认角色。
pub fn parse_context(
    context: &str,
    validate: bool,
    default_avatar_name: Option<&str>,
) -> Result<CombatScript, String> {
    let mut lines: Vec<String> = Vec::new();
    // C# 按 \r\n|\r|\n 拆分；这里按 \n 拆分并剥掉行尾 \r，语义一致
    for raw_line in context.split('\n') {
        let raw_line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let line = raw_line
            .trim()
            .replace('（', "(")
            .replace('）', ")")
            .replace('，', ",");
        if line.starts_with("//") || line.starts_with('#') || line.is_empty() {
            continue;
        }
        if line.contains(';') {
            for segment in line.split(';').filter(|s| !s.is_empty()) {
                lines.push(segment.to_string());
            }
        } else {
            lines.push(line);
        }
    }

    let mut commands: Vec<CombatCommand> = Vec::new();
    let mut avatar_names: HashSet<String> = HashSet::new();
    for line in &lines {
        commands.extend(parse_line(
            line,
            &mut avatar_names,
            validate,
            default_avatar_name,
        )?);
    }

    Ok(CombatScript {
        name: String::new(),
        path: String::new(),
        avatar_names,
        commands,
    })
}

fn parse_line(
    line: &str,
    avatar_names: &mut HashSet<String>,
    validate: bool,
    default_avatar_name: Option<&str>,
) -> Result<Vec<CombatCommand>, String> {
    let line = line.trim();
    // 括号嵌套深度为 0 的第一个空格才是角色名与指令的分隔符
    let mut depth = 0usize;
    let mut separator_index: Option<usize> = None;
    for (i, ch) in line.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ' ' if depth == 0 => {
                separator_index = Some(i);
                break;
            }
            _ => {}
        }
    }

    let table = CombatAvatarTable::global();
    let (character, commands) = match separator_index {
        Some(idx) if idx > 0 => {
            let raw = &line[..idx];
            let character = table.standardize_name(raw).unwrap_or(raw).to_string();
            let commands = &line[idx + 1..];
            (character, commands)
        }
        _ => match default_avatar_name {
            Some(name) => (
                table.standardize_name(name).unwrap_or(name).to_string(),
                line,
            ),
            None if validate => {
                return Err("战斗脚本格式错误，必须以空格分隔角色和指令".to_string());
            }
            None => (CURRENT_AVATAR_NAME.to_string(), line),
        },
    };

    let result = parse_line_commands(commands, &character)?;
    avatar_names.insert(character);
    Ok(result)
}

/// `ParseLineCommands`：按 `|` 拆段；段首 `round(...)` 修饰段内其余命令。
pub fn parse_line_commands(line: &str, avatar_name: &str) -> Result<Vec<CombatCommand>, String> {
    let mut full: Vec<CombatCommand> = Vec::new();
    for part in line.split('|').filter(|p| !p.is_empty()) {
        let mut commands = parse_line_part(part, avatar_name)?;
        if let Some(first) = commands.first() {
            if first.method == CombatMethod::Round {
                let activating_rounds = parse_round_args(&first.args)?;
                commands.remove(0);
                for cmd in &mut commands {
                    cmd.activating_round = activating_rounds.clone();
                }
            }
        }
        full.extend(commands);
    }
    Ok(full)
}

/// `ParseLinePart`：按 `,` 拆命令；括号被逗号截断时自动向后合并。
fn parse_line_part(line: &str, avatar_name: &str) -> Result<Vec<CombatCommand>, String> {
    let raw_parts: Vec<&str> = line.split(',').filter(|p| !p.is_empty()).collect();
    let mut commands = Vec::new();
    let mut i = 0usize;
    while i < raw_parts.len() {
        let mut command = raw_parts[i].trim().to_string();
        if command.is_empty() {
            i += 1;
            continue;
        }
        if command.contains('(') && !command.contains(')') {
            let mut j = i + 1;
            let mut merged = false;
            while j < raw_parts.len() {
                command = format!("{command},{}", raw_parts[j].trim());
                if command.matches('(').count() > 1 {
                    return Err(format!("战斗脚本格式错误，指令 {command} 括号无法配对"));
                }
                if command.contains(')') {
                    i = j;
                    merged = true;
                    break;
                }
                j += 1;
            }
            if !merged || !(command.contains('(') && command.contains(')')) {
                return Err(format!("战斗脚本格式错误，指令 {command} 括号不完整"));
            }
        }
        commands.push(CombatCommand::new(avatar_name, &command)?);
        i += 1;
    }
    Ok(commands)
}

/// `ParseRoundCommand`：round 入参 → 回合列表，支持 `round(1)`、`round(1,3,5)`、`round(2-4)`、`round(1,3-5)`。
pub fn parse_round_args(args: &[String]) -> Result<Vec<i32>, String> {
    if args.is_empty() {
        return Err(
            "round方法必须有入参，代表在哪些回合执行后续指令，例：round(1)、round(1,3-5)"
                .to_string(),
        );
    }
    let mut rounds = Vec::new();
    for arg in args {
        let arg = arg.trim();
        if arg.contains('-') {
            let parts: Vec<&str> = arg.split('-').map(str::trim).collect();
            if parts.len() != 2 {
                return Err("round方法的入参格式错误，例：round(1-3)".to_string());
            }
            let start: i32 = parts[0]
                .parse()
                .map_err(|_| "round方法的入参格式错误，例：round(1-3)".to_string())?;
            let end: i32 = parts[1]
                .parse()
                .map_err(|_| "round方法的入参格式错误，例：round(1-3)".to_string())?;
            if start > end || start <= 0 {
                return Err(
                    "round方法的入参格式错误，起始回合必须小于等于结束回合且大于0，例：round(1-3)"
                        .to_string(),
                );
            }
            for r in start..=end {
                rounds.push(r);
            }
        } else {
            let round: i32 = arg.parse().map_err(|_| {
                "round方法的入参格式错误，回合数必须大于0，例：round(1)".to_string()
            })?;
            if round <= 0 {
                return Err("round方法的入参格式错误，回合数必须大于0，例：round(1)".to_string());
            }
            rounds.push(round);
        }
    }
    Ok(rounds)
}

/// `CombatScriptParser.Parse`：单文件 → 脚本（Name = 文件名去扩展名）。
pub fn parse_file(path: &Path) -> Result<CombatScript, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取战斗脚本失败 {}: {e}", path.display()))?;
    // 去除 UTF-8 BOM
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
    let mut script = parse_context(text, true, None)?;
    script.path = path.to_string_lossy().to_string();
    script.name = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    Ok(script)
}

/// `CombatScriptParser.ReadAndParse`：文件或目录（递归 *.txt）→ 策略集合。
/// `.json` 显式报错（与 C# 一致，防误传）。
pub fn read_and_parse(path: &Path) -> Result<CombatScriptBag, String> {
    if path.is_file() {
        if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            return Err("当前任务暂不支持使用json策略，请使用txt策略".to_string());
        }
        return Ok(CombatScriptBag::single(parse_file(path)?));
    }
    if path.is_dir() {
        let mut files = Vec::new();
        collect_txt_files(path, &mut files);
        if files.is_empty() {
            tracing::error!(
                "战斗策略目录为空，未找到任何 .txt 策略文件：{}",
                path.display()
            );
            return Err(format!(
                "战斗策略目录为空（{}），请先在「下载资源」订阅或添加战斗策略文件",
                path.display()
            ));
        }
        let mut scripts = Vec::new();
        for file in files {
            match parse_file(&file) {
                Ok(script) => scripts.push(script),
                Err(e) => tracing::warn!("解析战斗脚本文件失败：{} , {e}", file.display()),
            }
        }
        if scripts.is_empty() {
            return Err(format!(
                "战斗策略目录中没有可解析的有效策略文件：{}",
                path.display()
            ));
        }
        return Ok(CombatScriptBag { scripts });
    }
    tracing::error!("战斗脚本文件不存在：{}", path.display());
    Err("战斗脚本文件不存在".to_string())
}

fn collect_txt_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = entries.filter_map(Result::ok).collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_txt_files(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
        {
            out.push(path);
        }
    }
}

/// `Avatar.ParseActionSchedulerByCd`：在 `名字,秒;...` 配置串中逆向查找角色。
/// 命中且无数值 → `-1`（用内置 CD 推算）；命中带数值 → 手动 CD 秒数；未命中 → None。
pub fn parse_action_scheduler_by_cd(avatar_name: &str, input: &str) -> Option<f64> {
    if input.is_empty() || avatar_name.is_empty() {
        return None;
    }
    let chars: Vec<char> = input.chars().collect();
    let name_chars: Vec<char> = avatar_name.chars().collect();
    if name_chars.is_empty() || name_chars.len() > chars.len() {
        return None;
    }

    let mut search_index = chars.len() as isize - 1;
    loop {
        // 逆向查找角色名最后一次出现的位置（chars 下标）
        let upper = search_index as usize;
        if upper + 1 < name_chars.len() {
            return None;
        }
        let mut found: Option<usize> = None;
        'outer: for start in (0..=upper + 1 - name_chars.len()).rev() {
            for (k, nc) in name_chars.iter().enumerate() {
                if chars[start + k] != *nc {
                    continue 'outer;
                }
            }
            found = Some(start);
            break;
        }
        let found_index = found?;

        // 前向边界：分号或字符串起点
        let start_valid = found_index == 0 || chars[found_index - 1] == ';';
        // 后向边界：逗号/分号/字符串终点
        let end_pos = found_index + name_chars.len();
        let end_valid = end_pos == chars.len() || chars[end_pos] == ',' || chars[end_pos] == ';';

        if start_valid && end_valid {
            if end_pos >= chars.len() || chars[end_pos] != ',' {
                return Some(-1.0);
            }
            let value_start = end_pos + 1;
            let value_end = chars[value_start..]
                .iter()
                .position(|&c| c == ';')
                .map(|rel| value_start + rel)
                .unwrap_or(chars.len());
            let value: String = chars[value_start..value_end].iter().collect();
            if let Ok(result) = value.trim().parse::<f64>() {
                return Some(result);
            }
            // 存在角色名但没有数值的情况
            return Some(-1.0);
        }

        // 更新搜索范围继续向前查找
        if found_index == 0 {
            return None;
        }
        search_index = found_index as isize - 1;
    }
}

/// `ParseCheckTimeString`：`FastCheckParams` → (CheckTime 秒, CheckNames)。
pub fn parse_check_time_string(input: &str) -> (f64, Vec<String>) {
    let mut check_time = 5.0;
    if input.is_empty() {
        return (check_time, Vec::new());
    }
    let mut seen = HashSet::new();
    let mut names = Vec::new();
    for segment in input.split(';').filter(|s| !s.is_empty()) {
        let trimmed = segment.trim();
        if let Ok(number) = trimmed.parse::<f64>() {
            check_time = number;
        } else if seen.insert(trimmed.to_string()) {
            names.push(trimmed.to_string());
        }
    }
    (check_time, names)
}

/// `ParseFastCheckEndDelayString` 的结果。
#[derive(Debug, Clone, Default)]
pub struct FastCheckDelays {
    /// 全局检查前延时（毫秒），默认 1500
    pub delay_time_ms: i32,
    /// 角色专属延时（毫秒）
    pub delay_times: std::collections::HashMap<String, i32>,
}

/// `ParseFastCheckEndDelayString`：`CheckEndDelay`（如 `0.4;钟离,1.4;`）→ 延时表。
pub fn parse_fast_check_end_delay_string(input: &str) -> FastCheckDelays {
    let mut result = FastCheckDelays {
        delay_time_ms: 1500,
        delay_times: Default::default(),
    };
    if input.is_empty() {
        return result;
    }
    for segment in input.split(';').filter(|s| !s.is_empty()) {
        let parts: Vec<&str> = segment.split(',').collect();
        if parts.len() == 1 {
            if let Ok(number) = parts[0].trim().parse::<f64>() {
                result.delay_time_ms = (number * 1000.0) as i32;
            }
        } else if parts.len() == 2 {
            let name = parts[0].trim().to_string();
            if let Ok(value) = parts[1].trim().parse::<f64>() {
                result.delay_times.insert(name, (value * 1000.0) as i32);
            }
        }
    }
    result
}

/// `User32Helper.ToVk` 等价物：VK 枚举名 → 虚拟键码。
/// 入参大小写不敏感，缺省自动补 `VK_` 前缀（`E` → `VK_E`）。
pub fn parse_vk_name(key: &str) -> Option<u16> {
    let key = key.trim().to_uppercase();
    let name = if key.starts_with("VK_") {
        &key[3..]
    } else {
        &key
    };
    vk_by_name(name)
}

fn vk_by_name(name: &str) -> Option<u16> {
    let vk = match name {
        "LBUTTON" => 0x01,
        "RBUTTON" => 0x02,
        "CANCEL" => 0x03,
        "MBUTTON" => 0x04,
        "XBOTTOM1" | "XBUTTON1" => 0x05,
        "XBOTTOM2" | "XBUTTON2" => 0x06,
        "BACK" | "BACKSPACE" => 0x08,
        "TAB" => 0x09,
        "CLEAR" => 0x0C,
        "RETURN" | "ENTER" => 0x0D,
        "SHIFT" => 0x10,
        "CONTROL" | "CTRL" => 0x11,
        "MENU" | "ALT" => 0x12,
        "PAUSE" => 0x13,
        "CAPITAL" | "CAPSLOCK" => 0x14,
        "KANA" | "HANGEUL" | "HANGUL" => 0x15,
        "IME_ON" => 0x16,
        "JUNJA" => 0x17,
        "FINAL" => 0x18,
        "HANJA" | "KANJI" => 0x19,
        "IME_OFF" => 0x1A,
        "ESCAPE" | "ESC" => 0x1B,
        "CONVERT" => 0x1C,
        "NONCONVERT" => 0x1D,
        "ACCEPT" => 0x1E,
        "MODECHANGE" => 0x1F,
        "SPACE" => 0x20,
        "PRIOR" | "PAGEUP" => 0x21,
        "NEXT" | "PAGEDOWN" => 0x22,
        "END" => 0x23,
        "HOME" => 0x24,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "SELECT" => 0x29,
        "PRINT" => 0x2A,
        "EXECUTE" => 0x2B,
        "SNAPSHOT" => 0x2C,
        "INSERT" => 0x2D,
        "DELETE" => 0x2E,
        "HELP" => 0x2F,
        "LWIN" => 0x5B,
        "RWIN" => 0x5C,
        "APPS" => 0x5D,
        "SLEEP" => 0x5F,
        "NUMPAD0" => 0x60,
        "NUMPAD1" => 0x61,
        "NUMPAD2" => 0x62,
        "NUMPAD3" => 0x63,
        "NUMPAD4" => 0x64,
        "NUMPAD5" => 0x65,
        "NUMPAD6" => 0x66,
        "NUMPAD7" => 0x67,
        "NUMPAD8" => 0x68,
        "NUMPAD9" => 0x69,
        "MULTIPLY" => 0x6A,
        "ADD" => 0x6B,
        "SEPARATOR" => 0x6C,
        "SUBTRACT" => 0x6D,
        "DECIMAL" => 0x6E,
        "DIVIDE" => 0x6F,
        "NUMLOCK" => 0x90,
        "SCROLL" => 0x91,
        "LSHIFT" => 0xA0,
        "RSHIFT" => 0xA1,
        "LCONTROL" | "LCTRL" => 0xA2,
        "RCONTROL" | "RCTRL" => 0xA3,
        "LMENU" | "LALT" => 0xA4,
        "RMENU" | "RALT" => 0xA5,
        "BROWSER_BACK" => 0xA6,
        "BROWSER_FORWARD" => 0xA7,
        "BROWSER_REFRESH" => 0xA8,
        "BROWSER_STOP" => 0xA9,
        "BROWSER_SEARCH" => 0xAA,
        "BROWSER_FAVORITES" => 0xAB,
        "BROWSER_HOME" => 0xAC,
        "VOLUME_MUTE" => 0xAD,
        "VOLUME_DOWN" => 0xAE,
        "VOLUME_UP" => 0xAF,
        "MEDIA_NEXT_TRACK" => 0xB0,
        "MEDIA_PREV_TRACK" => 0xB1,
        "MEDIA_STOP" => 0xB2,
        "MEDIA_PLAY_PAUSE" => 0xB3,
        "LAUNCH_MAIL" => 0xB4,
        "LAUNCH_MEDIA_SELECT" => 0xB5,
        "LAUNCH_APP1" => 0xB6,
        "LAUNCH_APP2" => 0xB7,
        "OEM_1" => 0xBA,
        "OEM_PLUS" => 0xBB,
        "OEM_COMMA" => 0xBC,
        "OEM_MINUS" => 0xBD,
        "OEM_PERIOD" => 0xBE,
        "OEM_2" => 0xBF,
        "OEM_3" => 0xC0,
        "OEM_4" => 0xDB,
        "OEM_5" => 0xDC,
        "OEM_6" => 0xDD,
        "OEM_7" => 0xDE,
        "OEM_8" => 0xDF,
        "OEM_102" => 0xE2,
        "ATTN" => 0xF6,
        "CRSEL" => 0xF7,
        "EXSEL" => 0xF8,
        "EREOF" => 0xF9,
        "PLAY" => 0xFA,
        "ZOOM" => 0xFB,
        "PA1" => 0xFD,
        "OEM_CLEAR" => 0xFE,
        _ => {
            // 单字母 A-Z / 数字 0-9 / F1-F24
            let bytes = name.as_bytes();
            if bytes.len() == 1 {
                let b = bytes[0];
                if b.is_ascii_uppercase() {
                    return Some(b as u16);
                }
                if b.is_ascii_digit() {
                    return Some(b as u16);
                }
                return None;
            }
            if bytes.len() >= 2 && bytes[0] == b'F' && bytes[1..].iter().all(|b| b.is_ascii_digit())
            {
                if let Ok(n) = name[1..].parse::<u16>() {
                    if (1..=24).contains(&n) {
                        return Some(0x70 + n - 1);
                    }
                }
            }
            return None;
        }
    };
    Some(vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_avatar_prefixed_line() {
        let script = parse_context(
            "// 注释\n# 注释2\n\n钟离  s(0.2), e(hold), wait(0.2), check\n",
            true,
            None,
        )
        .expect("解析成功");
        assert!(script.avatar_names.contains("钟离"));
        assert_eq!(script.commands.len(), 4);
        assert_eq!(script.commands[0].name, "钟离");
        assert_eq!(script.commands[0].method, CombatMethod::S);
        assert!((script.commands[0].arg_seconds(0).unwrap() - 0.2).abs() < 1e-9);
        assert_eq!(script.commands[1].method, CombatMethod::Skill);
        assert!(script.commands[1].has_arg("hold"));
        assert_eq!(script.commands[3].method, CombatMethod::Check);
    }

    #[test]
    fn full_width_and_semicolons_normalised() {
        let script =
            parse_context("钟离 s（0.2），wait（0.3）;芙宁娜 attack(0.1)", true, None).unwrap();
        // ; 拆分后两条线
        assert_eq!(script.commands.len(), 3);
        assert_eq!(script.commands[2].name, "芙宁娜");
        assert_eq!(script.commands[2].method, CombatMethod::Attack);
    }

    #[test]
    fn alias_resolved_to_standard_name() {
        let script = parse_context("岩王爷 e", true, None).unwrap();
        assert!(script.avatar_names.contains("钟离"));
        assert_eq!(script.commands[0].name, "钟离");
    }

    #[test]
    fn inline_script_without_avatar_prefix() {
        // validate=false：路径 combat_script 内联串常见形态。
        // 注意：命令段内的空格只允许出现在括号里（真实路线格式 `attack(0.1),check`），
        // 深度 0 的空格会被当作角色名分隔符（与 C# 行为一致）。
        let script = parse_context(
            "attack(0.1),check,keydown(e),wait(0.3),keyup(e)",
            false,
            None,
        )
        .unwrap();
        assert!(script.avatar_names.contains(CURRENT_AVATAR_NAME));
        assert_eq!(script.commands.len(), 5);
        assert_eq!(script.commands[0].name, CURRENT_AVATAR_NAME);
        assert_eq!(script.commands[2].method, CombatMethod::KeyDown);
    }

    #[test]
    fn real_route_inline_script_parses() {
        // 221璃月-沉玉上谷神像东1.json 的真实 combat_script（节选）
        let script = parse_context(
            "keypress(x),wait(0.2);万叶 attack(0.02),keydown(E),wait(0.7),keyup(E),attack(0.2);琴 attack(0.08),keydown(E),wait(0.4),moveby(1000,0),wait(0.2),moveby(1000,-3500),wait(1.8),keyup(E),wait(0.3),click(middle); ;",
            false,
            None,
        )
        .unwrap();
        assert!(script.avatar_names.contains("枫原万叶"));
        assert!(script.avatar_names.contains("琴"));
        assert!(script.avatar_names.contains(CURRENT_AVATAR_NAME));
        let cur: Vec<_> = script
            .commands
            .iter()
            .filter(|c| c.name == CURRENT_AVATAR_NAME)
            .collect();
        assert_eq!(cur.len(), 2); // keypress(x), wait(0.2)
        let wan: Vec<_> = script
            .commands
            .iter()
            .filter(|c| c.name == "枫原万叶")
            .collect();
        assert_eq!(wan.len(), 5);
        let qin: Vec<_> = script.commands.iter().filter(|c| c.name == "琴").collect();
        assert_eq!(qin.len(), 10);
        let moveby: Vec<_> = qin
            .iter()
            .filter(|c| c.method == CombatMethod::MoveBy)
            .collect();
        assert_eq!(moveby.len(), 2);
        assert_eq!(moveby[1].args, vec!["1000", "-3500"]);
        let middle = qin
            .iter()
            .find(|c| c.method == CombatMethod::Click)
            .unwrap();
        assert!(middle.has_arg("middle"));
    }

    #[test]
    fn missing_avatar_prefix_fails_when_validating() {
        let err = parse_context("attack(0.1)", true, None).unwrap_err();
        assert!(err.contains("必须以空格分隔角色和指令"));
    }

    #[test]
    fn default_avatar_name_applies_to_prefixless_lines() {
        let script = parse_context("attack(0.1),e", false, Some("万叶")).unwrap();
        assert_eq!(script.commands[0].name, "枫原万叶");
    }

    #[test]
    fn round_marker_scopes_rest_of_segment() {
        let script = parse_context(
            "钟离 round(1,3-5), e, attack(0.2)|round(2), q, wait(0.5)",
            true,
            None,
        )
        .unwrap();
        let seg1: Vec<_> = script
            .commands
            .iter()
            .filter(|c| c.method != CombatMethod::Round)
            .collect();
        // 段1: e, attack —— round 不进命令表
        let e_cmd = seg1
            .iter()
            .find(|c| c.method == CombatMethod::Skill)
            .unwrap();
        assert_eq!(e_cmd.activating_round, vec![1, 3, 4, 5]);
        let q_cmd = seg1
            .iter()
            .find(|c| c.method == CombatMethod::Burst)
            .unwrap();
        assert_eq!(q_cmd.activating_round, vec![2]);
        assert_eq!(
            seg1.iter()
                .find(|c| c.method == CombatMethod::Wait)
                .unwrap()
                .activating_round,
            vec![2]
        );
    }

    #[test]
    fn paren_merge_across_commas() {
        // moveby(1800, 0) 被 , 截断的场景
        let script = parse_context("那维莱特 attack(0.05), moveby(1800, 0)", true, None).unwrap();
        let moveby = script
            .commands
            .iter()
            .find(|c| c.method == CombatMethod::MoveBy)
            .unwrap();
        assert_eq!(moveby.args, vec!["1800", "0"]);
    }

    #[test]
    fn unbalanced_paren_rejected() {
        assert!(parse_context("钟离 e(hold, attack(0.1)", true, None).is_err());
        assert!(parse_context("钟离 e(hold", true, None).is_err());
    }

    #[test]
    fn unknown_method_rejected() {
        assert!(parse_context("钟离 fly(1)", true, None).is_err());
    }

    #[test]
    fn walk_validation() {
        assert!(parse_context("钟离 walk(s)", true, None).is_err());
        assert!(parse_context("钟离 walk(s, 0)", true, None).is_err());
        assert!(parse_context("钟离 walk(s, 0.2)", true, None).is_ok());
    }

    #[test]
    fn key_name_validation() {
        assert!(parse_context("芙宁娜 keydown(E), wait(0.3), keyup(E)", true, None).is_ok());
        assert!(parse_context("芙宁娜 keypress(VK_Q)", true, None).is_ok());
        assert!(parse_context("芙宁娜 keydown(不存在的键)", true, None).is_err());
    }

    #[test]
    fn bag_selects_best_matching_script() {
        let general = parse_context(
            "钟离 e\n芙宁娜 attack(0.1)\n那维莱特 attack(0.05)\n琴 e\n",
            true,
            None,
        )
        .unwrap();
        let zhongli_only = parse_context("钟离 e(hold)\n", true, None).unwrap();
        let bag = CombatScriptBag {
            scripts: vec![general, zhongli_only],
        };
        let team = vec![
            "钟离".to_string(),
            "芙宁娜".to_string(),
            "那维莱特".to_string(),
            "琴".to_string(),
        ];
        let (name, count) = {
            let (script, count) = bag.select_combat_script(&team).unwrap();
            (script.name.clone(), count)
        };
        assert_eq!(count, 4);
        assert!(name.is_empty());
        // 单角色策略：命中率相同(1)时角色更少者优先？不——命中率 1 < 4
        let solo_team = vec!["钟离".to_string()];
        let count = {
            let (script, count) = bag.select_combat_script(&solo_team).unwrap();
            assert_eq!(script.avatar_names.len(), 1); // 单角色策略胜出
            count
        };
        assert_eq!(count, 1);
    }

    #[test]
    fn bag_no_match_errors() {
        let bag = CombatScriptBag::single(parse_context("钟离 e", true, None).unwrap());
        assert!(bag.select_combat_script(&["芙宁娜".to_string()]).is_err());
    }

    #[test]
    fn action_scheduler_by_cd_parsing() {
        let input = "白术;钟离,12;";
        assert_eq!(parse_action_scheduler_by_cd("白术", input), Some(-1.0));
        assert_eq!(parse_action_scheduler_by_cd("钟离", input), Some(12.0));
        assert_eq!(parse_action_scheduler_by_cd("芙宁娜", input), None);
        // 名字是别的名字的子串：边界校验防误配
        let input2 = "钟离良,8;";
        assert_eq!(parse_action_scheduler_by_cd("钟离", input2), None);
        let input3 = "钟离,8;";
        assert_eq!(parse_action_scheduler_by_cd("钟离", input3), Some(8.0));
        // 出现两次取最后一次
        let input4 = "钟离,5;钟离,9";
        assert_eq!(parse_action_scheduler_by_cd("钟离", input4), Some(9.0));
    }

    #[test]
    fn fast_check_parsers() {
        let (time, names) = parse_check_time_string("3;钟离;芙宁娜");
        assert!((time - 3.0).abs() < 1e-9);
        assert_eq!(names, vec!["钟离", "芙宁娜"]);
        let (time, names) = parse_check_time_string("");
        assert!((time - 5.0).abs() < 1e-9);
        assert!(names.is_empty());

        let delays = parse_fast_check_end_delay_string("0.4;钟离,1.4;");
        assert_eq!(delays.delay_time_ms, 400);
        assert_eq!(delays.delay_times.get("钟离"), Some(&1400));
    }

    #[test]
    fn vk_names_parse() {
        assert_eq!(parse_vk_name("E"), Some(0x45));
        assert_eq!(parse_vk_name("vk_w"), Some(0x57));
        assert_eq!(parse_vk_name("space"), Some(0x20));
        assert_eq!(parse_vk_name("VK_LBUTTON"), Some(0x01));
        assert_eq!(parse_vk_name("F5"), Some(0x74));
        assert_eq!(parse_vk_name("VK_ESCAPE"), Some(0x1B));
        assert_eq!(parse_vk_name("LSHIFT"), Some(0xA0));
        assert_eq!(parse_vk_name("VK_LSHIFT"), Some(0xA0));
        assert_eq!(parse_vk_name("rshift"), Some(0xA1));
        assert_eq!(parse_vk_name("LCONTROL"), Some(0xA2));
        assert_eq!(parse_vk_name("RCONTROL"), Some(0xA3));
        assert_eq!(parse_vk_name("LMENU"), Some(0xA4));
        assert_eq!(parse_vk_name("RMENU"), Some(0xA5));
        assert_eq!(parse_vk_name("不存在"), None);

        let script = parse_context("keydown(LSHIFT),wait(0.2),keyup(LSHIFT)", false, None)
            .expect("LSHIFT 战斗脚本解析应成功");
        assert_eq!(script.commands.len(), 3);
        assert_eq!(script.commands[0].method, CombatMethod::KeyDown);
        assert_eq!(script.commands[2].method, CombatMethod::KeyUp);
    }
}
