//! 自动战斗引擎：`AutoFightTask` 主循环 + `CombatCommand.Execute` + `Avatar` 行为。
//!
//! 全部 I/O 经 [`FightIo`] 注入；本文件只有控制流、时序与判定，单测用 Mock 覆盖。

use std::time::{Duration, Instant};

use crate::fight::avatar::{
    Avatar, CombatAvatarTable, apply_e_cd_fallback, clear_e_cd, record_e_cd,
};
use crate::fight::finish::{
    FinishDetectConfig, FinishState, QIN_LONG_E_ACTIONS, check_fight_finish,
};
use crate::fight::io::{
    ESkillReadiness, FightError, FightIo, FightLogLevel as L, SkillCdState, fight_vk,
};
use crate::fight::parser::{
    CURRENT_AVATAR_NAME, CombatCommand, CombatMethod, CombatScript, CombatScriptBag,
    parse_action_scheduler_by_cd, parse_fast_check_end_delay_string, parse_vk_name,
};

/// 战斗参数（`AutoFightParam` 的引擎侧切片）。
#[derive(Debug, Clone)]
pub struct FightParam {
    /// 战斗超时（秒），默认 120
    pub timeout_seconds: u64,
    pub finish_detect_enabled: bool,
    pub finish: FinishDetectConfig,
    /// `ActionSchedulerByCd`：`名字;名字,秒;` 按CD跳过配置
    pub action_scheduler_by_cd: String,
    /// 盾奶位队伍序号（1 起），None=关闭
    pub guardian_slot: Option<usize>,
    pub guardian_hold: bool,
    pub guardian_combat_skip: bool,
    pub burst_enabled: bool,
    /// 战后万叶/琴长E聚怪拾取
    pub kazuha_pickup_enabled: bool,
    /// 战后掉落物扫描拾取
    pub pick_drops_after_fight_enabled: bool,
    pub pick_drops_after_fight_seconds: u64,
    /// 触发战后拾取所需的最低战斗人次（≥2 才生效，-1 关闭）
    pub battle_threshold_for_loot: i32,
}

impl Default for FightParam {
    fn default() -> Self {
        Self {
            timeout_seconds: 120,
            finish_detect_enabled: true,
            finish: FinishDetectConfig::default(),
            action_scheduler_by_cd: String::new(),
            guardian_slot: None,
            guardian_hold: false,
            guardian_combat_skip: false,
            burst_enabled: false,
            kazuha_pickup_enabled: true,
            pick_drops_after_fight_enabled: true,
            pick_drops_after_fight_seconds: 15,
            battle_threshold_for_loot: -1,
        }
    }
}

impl FightParam {
    /// 寻路 party 配置（`PathingPartyConfig.AutoFightConfig`）默认值下的参数：
    /// 结束检测开启、CheckEndDelay "0.4;钟离,1.4;" → 延时 400ms/钟离 1400ms、
    /// BeforeDetectDelay 0.4、派蒙检查关闭、超时 120s。
    pub fn for_pathing_party() -> Self {
        let mut finish = FinishDetectConfig::default();
        let delays = parse_fast_check_end_delay_string("0.4;钟离,1.4;");
        finish.delay_time_ms = delays.delay_time_ms;
        finish.delay_times = delays.delay_times;
        finish.detect_delay_time_ms = 400;
        finish.paimon_end_check_enabled = false;
        Self {
            finish,
            ..Default::default()
        }
    }
}

/// 战斗结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FightOutcome {
    /// 编队像素判定为结束
    Finished,
    /// 超时或旋转次数达上限
    Timeout,
    /// 外部取消
    Cancelled,
}

/// 战斗统计。
#[derive(Debug, Clone, Copy, Default)]
pub struct FightStats {
    pub count_fight: u32,
    pub rotation_count: i32,
    pub elapsed_ms: u64,
}

/// 一次完整战斗的运行结果。
#[derive(Debug, Clone, Copy)]
pub struct FightRunResult {
    pub outcome: FightOutcome,
    pub stats: FightStats,
}

/// 主入口（`AutoFightTask.Start` 移植）：识别队伍 → 匹配策略 → 轮转主循环 → 战后拾取。
///
/// 队伍识别重试（5 次×1s）由适配器在 `recognize_team` 内实现。
pub fn run(
    io: &mut dyn FightIo,
    param: &FightParam,
    bag: &CombatScriptBag,
) -> Result<FightRunResult, String> {
    let run_start = Instant::now();
    clear_e_cd();

    io.prepare_combat_vision()
        .map_err(|e| FightError::from(e).to_string())?;
    // 队伍识别（C# GetCombatScenesWithRetry 由适配器承担）
    let team = io
        .recognize_team()
        .map_err(|e| FightError::from(e).to_string())?;
    if !team.identities_complete {
        return Err(
            FightError::Identity("队伍存在未识别身份，禁止执行战斗脚本".to_string()).to_string(),
        );
    }
    if team.slots.is_empty()
        || team
            .slots
            .iter()
            .enumerate()
            .any(|(i, slot)| slot.position != i + 1 || slot.name.is_none())
    {
        return Err(FightError::Identity("队伍槽位编号不连续或身份为空".to_string()).to_string());
    }
    let team_names = team.names();
    let mut avatars: Vec<Avatar> = team_names
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let manual =
                parse_action_scheduler_by_cd(name, &param.action_scheduler_by_cd).unwrap_or(-1.0);
            Avatar::new(name.clone(), i + 1, manual)
        })
        .collect();

    // 策略匹配 + 命令过滤（AutoFightTask.cs:233-245）
    let (_, mut commands) = bag.find_combat_script(&team_names)?;
    // 每个缺失角色只告警一次，并跳过其全部命令；绝不重定向到其他槽位。
    let mut missing_names = Vec::new();
    for command in &commands {
        if command.name != CURRENT_AVATAR_NAME
            && !team_names.contains(&command.name)
            && !missing_names.contains(&command.name)
        {
            missing_names.push(command.name.clone());
        }
    }
    for name in &missing_names {
        io.log(
            L::Warn,
            format!("队伍中不存在角色 {name}，跳过该角色的战斗命令"),
        );
    }
    commands.retain(|command| {
        command.name == CURRENT_AVATAR_NAME || team_names.contains(&command.name)
    });

    let mut command_avatar_names: Vec<String> = Vec::new();
    for command in &commands {
        if !command_avatar_names.contains(&command.name) {
            command_avatar_names.push(command.name.clone());
        }
    }
    if command_avatar_names.is_empty() {
        return Err("没有可用战斗脚本".to_string());
    }

    // 可跳过角色 = ActionSchedulerByCd 配置命中 ∩ 命令角色
    let can_be_skipped: Vec<String> = command_avatar_names
        .iter()
        .filter(|n| parse_action_scheduler_by_cd(n, &param.action_scheduler_by_cd).is_some())
        .cloned()
        .collect();
    let all_can_be_skipped = command_avatar_names
        .iter()
        .all(|n| can_be_skipped.contains(n));

    let guardian = param
        .guardian_slot
        .filter(|slot| (1..=team.max_controllable_avatars.max(avatars.len())).contains(slot))
        .and_then(|slot| avatars.get(slot - 1))
        .map(|avatar| avatar.name.clone());

    let finish_config = &param.finish;

    let mut state = FinishState::default();
    let mut last_fight_name = String::new();
    let mut skip_fight_name = String::new();
    let mut delay_time = finish_config.delay_time_ms;
    let mut count_fight: u32 = 0;
    let mut fight_end_flag = false;
    let start = Instant::now();
    let fight_start = Instant::now();
    let mut check_stopwatch = Instant::now();
    let _ = delay_time;
    let _ = &mut check_stopwatch;

    io.log(
        L::Info,
        format!(
            "战斗开始：队伍 [{}]，人数 {}，可控槽位 {}，房主 {}，命令 {} 条",
            team_names.join("/"),
            team.player_count,
            team.max_controllable_avatars,
            team.is_host,
            commands.len()
        ),
    );

    'outer: while !io.is_cancelled() {
        // 全队可跳过且技能都没好：强制等待防止刷屏
        if all_can_be_skipped {
            let min_cd = command_avatar_names
                .iter()
                .filter_map(|name| avatars.iter().find(|a| &a.name == name))
                .map(|a| a.skill_cd_seconds(Instant::now()))
                .fold(f64::INFINITY, f64::min);
            if min_cd.is_finite() && min_cd > 0.0 {
                io.log(
                    L::Info,
                    format!(
                        "队伍中所有角色的技能都在冷却中,等待{}秒后继续。",
                        min_cd.round()
                    ),
                );
                io.sleep_ms((min_cd * 1000.0).ceil() as u64);
            }
        }
        skip_fight_name.clear();

        for i in 0..commands.len() {
            if io.is_cancelled() {
                break 'outer;
            }
            let command = &commands[i];
            let last_command_name = if i == 0 {
                command.name.clone()
            } else {
                commands[i - 1].name.clone()
            };

            // 盾奶位技能优先（AutoFightSkill.EnsureGuardianSkill 简化版）
            if let (Some(slot), Some(guardian_name)) = (param.guardian_slot, guardian.as_deref()) {
                if last_fight_name != command.name && last_fight_name != guardian_name {
                    ensure_guardian_skill(io, &mut avatars, slot, param)
                        .map_err(|e| e.to_string())?;
                }
            }

            let avatar_index = if command.name == CURRENT_AVATAR_NAME {
                None
            } else {
                let Some(index) = avatars.iter().position(|a| a.name == command.name) else {
                    continue;
                };
                Some(index)
            };
            // 盾奶位被跳过/只放大时跳过其普通命令
            if Some(command.name.as_str()) == guardian.as_deref()
                && (param.guardian_combat_skip || param.burst_enabled)
            {
                continue;
            }

            // 按 CD 跳过（AutoFightTask.cs:366-403）；当前角色由实时状态自行判定。
            if let Some(avatar_index) = avatar_index {
                let skip_candidate = (last_fight_name != command.name
                    || skip_fight_name.is_empty())
                    && (all_can_be_skipped || can_be_skipped.contains(&command.name));
                if skip_candidate {
                    let cd = avatars[avatar_index].skill_cd_seconds(Instant::now());
                    if cd > 0.0 {
                        if skip_fight_name != command.name {
                            let manual = avatars[avatar_index].manual_skill_cd;
                            if manual > 0.0 {
                                io.log(
                                    L::Info,
                                    format!(
                                        "{}cd冷却为{}秒,剩余{}秒,跳过此次行动",
                                        command.name,
                                        manual,
                                        (cd * 100.0).round() / 100.0
                                    ),
                                );
                            } else {
                                io.log(
                                    L::Info,
                                    format!(
                                        "{}cd冷却剩余{}秒,跳过此次行动",
                                        command.name,
                                        (cd * 100.0).round() / 100.0
                                    ),
                                );
                            }
                        }
                        skip_fight_name = command.name.clone();
                        continue;
                    }
                    skip_fight_name.clear();
                }
            }

            // 超时 / 旋转次数达上限
            if start.elapsed() > Duration::from_secs(param.timeout_seconds)
                || state.rotation_count >= 6
            {
                io.log(
                    L::Info,
                    if state.rotation_count >= 6 {
                        "旋转次数达到上限，战斗结束".to_string()
                    } else {
                        "战斗超时结束".to_string()
                    },
                );
                fight_end_flag = true;
                break;
            }

            execute_command(io, &mut avatars, command, &last_command_name, true)
                .map_err(|e| e.to_string())?;

            // 统计战斗人次：轮内最后一次该角色命令
            if i == commands.len() - 1 || command.name != commands[i + 1].name {
                count_fight += 1;
            }

            // check 指令强制结束检测
            if command.method == CombatMethod::Check && param.finish_detect_enabled {
                fight_end_flag = check_fight_finish(
                    io,
                    finish_config,
                    delay_time,
                    finish_config.detect_delay_time_ms,
                    fight_start,
                    &mut state,
                    Instant::now(),
                )?;
            }

            last_fight_name = command.name.clone();

            // 轮末 / FastCheck 条件触发结束检测
            if !fight_end_flag && param.finish_detect_enabled {
                let is_last = i == commands.len() - 1;
                let fast_check_hit = !is_last
                    && finish_config.fast_check_enabled
                    && command.name != commands[i + 1].name
                    && ((finish_config.check_time_seconds > 0.0
                        && check_stopwatch.elapsed().as_secs_f64()
                            > finish_config.check_time_seconds)
                        || finish_config.check_names.contains(&command.name));
                if is_last || fast_check_hit {
                    check_stopwatch = Instant::now();
                    if let Some(time) = finish_config.delay_times.get(&command.name) {
                        delay_time = *time;
                    }
                    fight_end_flag = check_fight_finish(
                        io,
                        finish_config,
                        delay_time,
                        finish_config.detect_delay_time_ms,
                        fight_start,
                        &mut state,
                        Instant::now(),
                    )?;
                }
            }

            if fight_end_flag {
                break;
            }
        }

        if fight_end_flag {
            break;
        }
    }

    // finally：释放按键
    io.release_all_keys();

    let mut outcome = if fight_end_flag && !io.is_cancelled() {
        // 超时/旋转上限走 fight_end_flag=true；真正的像素判定结束也走同一路径，
        // 这里以超时标志区分：像素判定结束不计入 Timeout
        if start.elapsed() > Duration::from_secs(param.timeout_seconds) || state.rotation_count >= 6
        {
            FightOutcome::Timeout
        } else {
            FightOutcome::Finished
        }
    } else {
        FightOutcome::Cancelled
    };

    if !io.is_cancelled() {
        // 战后拾取（AutoFightTask.cs:533-834）：拾取阈值 ≥2 才生效
        if count_fight as i32 >= param.battle_threshold_for_loot.max(2) {
            if param.kazuha_pickup_enabled {
                kazuha_qin_pickup(io, &mut avatars).map_err(|e| e.to_string())?;
            }
            if param.pick_drops_after_fight_enabled {
                io.log(L::Info, "战斗结束，扫描拾取掉落物".to_string());
                io.pick_drops(param.pick_drops_after_fight_seconds);
            }
        } else if param.kazuha_pickup_enabled || param.pick_drops_after_fight_enabled {
            io.log(
                L::Info,
                format!("战斗人次 {count_fight} 低于拾取阈值，跳过战后拾取"),
            );
        }
    }

    if io.is_cancelled() {
        outcome = FightOutcome::Cancelled;
    }
    let stats = FightStats {
        count_fight,
        rotation_count: state.rotation_count,
        elapsed_ms: run_start.elapsed().as_millis() as u64,
    };
    Ok(FightRunResult { outcome, stats })
}

/// `CombatScriptExecutor.ExecuteAsync` 移植：单遍顺序执行（路径 combat_script / mining 节点）。
///
/// `team` 为 None 时无法切人：命名角色告警后跳过，"当前角色"仍按实时识图执行。
pub fn execute_once(
    io: &mut dyn FightIo,
    script: &CombatScript,
    mut team: Option<&mut [Avatar]>,
) -> Result<(), String> {
    // 命名角色缺失时逐角色告警并跳过，不让缺失角色拖垮脚本中的其他角色片段。
    let mut missing_names = Vec::new();
    for command in &script.commands {
        let present = team
            .as_ref()
            .is_some_and(|team| team.iter().any(|avatar| avatar.name == command.name));
        if command.name != CURRENT_AVATAR_NAME && !present && !missing_names.contains(&command.name)
        {
            missing_names.push(command.name.clone());
        }
    }
    for name in missing_names {
        io.log(
            L::Warn,
            format!("队伍中不存在角色 {name}，跳过该角色的战斗命令"),
        );
    }

    for i in 0..script.commands.len() {
        if io.is_cancelled() {
            return Ok(());
        }
        let command = &script.commands[i];
        let command_missing = command.name != CURRENT_AVATAR_NAME
            && !team
                .as_ref()
                .is_some_and(|team| team.iter().any(|avatar| avatar.name == command.name));
        if command_missing {
            continue;
        }
        let last_command_name = if i == 0 {
            command.name.clone()
        } else {
            script.commands[i - 1].name.clone()
        };
        let empty: &mut [Avatar] = &mut [];
        let avatars: &mut [Avatar] = match team.as_deref_mut() {
            Some(t) => t,
            None => empty,
        };
        let result = execute_command(io, avatars, command, &last_command_name, false);
        // 仅恢复类 typed error 上抛；身份/切人失败记录后跳过，不能被文本分支误判。
        if let Err(e) = result {
            if e.is_retry() {
                io.log(
                    L::Warn,
                    format!("简易策略脚本执行时出现重试异常，原因：{e}，重试中..."),
                );
                return Err(e.to_string());
            }
            io.log(L::Error, format!("执行简易策略脚本时发生错误！{e}"));
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// 指令执行（CombatCommand.Execute 移植）
// ---------------------------------------------------------------------------

/// 执行单条命令。`fight_status=true` 时 Switch 失败会触发脱困（战斗态语义）。
pub fn execute_command(
    io: &mut dyn FightIo,
    avatars: &mut [Avatar],
    command: &CombatCommand,
    last_command_name: &str,
    fight_status: bool,
) -> Result<(), FightError> {
    // 角色解析与切人（CombatCommand.Execute(combatScenes, lastCommand)）
    let target_index = if command.name == CURRENT_AVATAR_NAME {
        let active = active_avatar_index_with_retry(io);
        if active >= 1 && (active as usize) <= avatars.len() {
            Some(active as usize - 1)
        } else {
            io.log(
                L::Error,
                format!("当前出战角色未知（active={active}），跳过当前角色命令，不回退到一号位"),
            );
            io.record_combat_failure("active_unknown", "current_command");
            None
        }
    } else {
        match avatars
            .iter()
            .position(|avatar| avatar.name == command.name)
        {
            Some(index) => Some(index),
            None => {
                io.log(
                    L::Warn,
                    format!("队伍中不存在角色 {}，跳过该角色的战斗命令", command.name),
                );
                None
            }
        }
    };

    let Some(target_index) = target_index else {
        return Ok(());
    };

    // 与 C# 一致：角色变化时切人；同一角色的宏命令不得再次按 X+数字键。
    if command.name != CURRENT_AVATAR_NAME
        && (last_command_name != command.name || !command.method.is_macro())
    {
        switch_avatar(io, &mut avatars[target_index], fight_status)?;
    }

    execute_avatar_method(io, &mut avatars[target_index], command, fight_status)
}

/// -2 是编号框刷新信号：有限重试且不输入；耗尽后仍返回 Unknown 语义。
fn active_avatar_index_with_retry(io: &mut dyn FightIo) -> i32 {
    const RETRIES: usize = 3;
    let mut active = io.active_avatar_index();
    for _ in 1..RETRIES {
        if active != -2 {
            break;
        }
        io.sleep_ms(100);
        active = io.active_avatar_index();
    }
    active
}

/// `CombatCommand.Execute(Avatar)`。
fn execute_avatar_method(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    command: &CombatCommand,
    _fight_status: bool,
) -> Result<(), FightError> {
    match command.method {
        CombatMethod::Skill => {
            let hold = command.has_arg("hold");
            let wait = command.has_arg("wait");
            let fast = command.has_arg("fast");
            use_skill_with_options(io, avatar, hold, wait, fast);
        }
        CombatMethod::Burst => {
            use_burst(io, avatar)?;
        }
        CombatMethod::Attack => {
            let ms = if command.args.is_empty() {
                0
            } else {
                (command.arg_seconds(0)? * 1000.0) as i64
            };
            attack(io, ms);
        }
        CombatMethod::Charge => {
            let ms = if command.args.is_empty() {
                1000
            } else {
                (command.arg_seconds(0)? * 1000.0) as i64
            };
            charge(io, ms);
        }
        CombatMethod::Wait => {
            let ms = (command.arg_seconds(0)? * 1000.0) as u64;
            // 宏等待不可被取消中断（C# Sleep(ms) 无 ct）
            io.sleep_ms(ms);
        }
        CombatMethod::Ready => {
            ready(io);
        }
        CombatMethod::Check => {
            // check 在主循环/调度层处理
        }
        CombatMethod::Walk => {
            let dir = command.args[0].to_lowercase();
            let ms = (command.arg_seconds(1)? * 1000.0) as u64;
            walk(io, &dir, ms);
        }
        CombatMethod::W | CombatMethod::A | CombatMethod::S | CombatMethod::D => {
            let dir = match command.method {
                CombatMethod::W => "w",
                CombatMethod::A => "a",
                CombatMethod::S => "s",
                CombatMethod::D => "d",
                _ => unreachable!(),
            };
            let ms = (command.arg_seconds(0)? * 1000.0) as u64;
            walk(io, dir, ms);
        }
        CombatMethod::Dash => {
            let ms = if command.args.is_empty() {
                200
            } else {
                (command.arg_seconds(0)? * 1000.0) as u64
            };
            io.mouse_right_down();
            io.sleep_ms(ms); // 冲刺不能被取消
            io.mouse_right_up();
        }
        CombatMethod::Jump => {
            io.key_tap(fight_vk::JUMP, 40);
        }
        CombatMethod::MouseDown => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => io.mouse_right_down(),
                "middle" => {}
                _ => io.mouse_left_down(),
            }
        }
        CombatMethod::MouseUp => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => io.mouse_right_up(),
                "middle" => {}
                _ => io.mouse_left_up(),
            }
        }
        CombatMethod::Click => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => {
                    io.mouse_right_down();
                    io.sleep_ms(40);
                    io.mouse_right_up();
                }
                "middle" => io.mouse_middle_click(),
                _ => io.mouse_left_click(),
            }
        }
        CombatMethod::MoveBy => {
            let x = command.arg_i64(0)? as i32;
            let y = command.arg_i64(1)? as i32;
            io.mouse_move_rel(x, y);
        }
        CombatMethod::KeyDown => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_down();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_down();
            } else {
                io.key_down(vk);
            }
        }
        CombatMethod::KeyUp => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_up();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_up();
            } else {
                io.key_up(vk);
            }
            if vk == fight_vk::ELEMENTAL_SKILL {
                try_trigger_e_cd_check(io, avatar);
            }
        }
        CombatMethod::KeyPress => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_click();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_down();
                io.sleep_ms(40);
                io.mouse_right_up();
            } else {
                io.key_tap(vk, 40);
            }
            if vk == fight_vk::ELEMENTAL_SKILL {
                try_trigger_e_cd_check(io, avatar);
            }
        }
        CombatMethod::Scroll => {
            let notches = command.arg_i64(0)? as i32;
            io.mouse_wheel(notches);
        }
        CombatMethod::Round => {
            // 回合标记
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Avatar 行为（Avatar.cs 移植）
// ---------------------------------------------------------------------------

/// `ThrowWhenDefeated`：切人/放Q前的复活与游泳检查。Err 上抛中止战斗。
fn throw_when_defeated(io: &mut dyn FightIo) -> Result<(), FightError> {
    if io.is_in_revive_prompt() {
        const MESSAGE: &str = "检测到复苏界面，存在角色被击败，前往七天神像复活";
        io.log(L::Warn, MESSAGE.to_string());
        io.key_tap(fight_vk::ESC, 40); // 关闭复苏界面
        io.sleep_ms(600);
        io.tp_for_recover()
            .map_err(|error| FightError::Revive(format!("{MESSAGE}；恢复失败：{error}")))?;
        return Err(FightError::Revive(MESSAGE.to_string()));
    }
    if io.swimming_confirm() {
        const MESSAGE: &str = "战斗过程检测到游泳，前往七天神像重试";
        io.log(L::Warn, MESSAGE.to_string());
        io.recover_swimming()
            .map_err(|error| FightError::Swimming(format!("{MESSAGE}；恢复失败：{error}")))?;
        return Err(FightError::Swimming(MESSAGE.to_string()));
    }
    Ok(())
}

/// `SimulateSwitchAction`：先按 X（Drop）再按对应数字键。
fn simulate_switch_action(io: &mut dyn FightIo, index: usize) {
    io.key_tap(fight_vk::DROP, 40); // 反正会重试就不等落地了
    let vk = fight_vk::switch_member(index);
    if vk != 0 {
        io.key_tap(vk, 40);
    }
}

pub fn switch_avatar(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    fight_status: bool,
) -> Result<(), FightError> {
    const ATTEMPTS: u32 = 30;
    io.log(
        L::Info,
        format!(
            "[切人] target={} index={} status=Start max_attempts={ATTEMPTS}",
            avatar.name, avatar.index
        ),
    );
    for attempt in 1..=ATTEMPTS {
        if io.is_cancelled() {
            return Ok(());
        }
        throw_when_defeated(io)?;
        // -1/-2 不阻止命名目标切人；-2 只做有限无输入重试。
        let active = active_avatar_index_with_retry(io);
        if active == avatar.index as i32 {
            io.log(
                L::Info,
                format!(
                    "[切人] target={} index={} result=Success round={attempt} switch_rounds={} active={active}",
                    avatar.name,
                    avatar.index,
                    attempt - 1
                ),
            );
            return Ok(());
        }
        simulate_switch_action(io, avatar.index);
        if attempt == 11 && fight_status {
            perform_unstuck(io, avatar.index);
        }
        io.sleep_ms(250);
        // 必须验证最后一次输入，30 次耗尽后不得继续 E/Q/攻击。
        let active = io.active_avatar_index();
        if active == avatar.index as i32 {
            io.log(
                L::Info,
                format!(
                    "[切人] target={} index={} result=Success round={attempt} switch_rounds={attempt} active={active}",
                    avatar.name, avatar.index
                ),
            );
            return Ok(());
        }
    }
    io.log(
        L::Error,
        format!(
            "[切人] target={} result=Failed attempts={ATTEMPTS}",
            avatar.name
        ),
    );
    io.record_combat_failure("switch_failed", &avatar.name);
    Err(FightError::Switch {
        name: avatar.name.clone(),
        attempts: ATTEMPTS,
    })
}

/// `TrySwitch(tryTimes)`：有限次数切换，成功返回 true；恢复类错误仍按类型上抛。
pub fn try_switch(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    try_times: u32,
    fight_status: bool,
) -> Result<bool, FightError> {
    for attempt in 1..=try_times {
        if io.is_cancelled() {
            return Ok(false);
        }
        throw_when_defeated(io)?;
        if active_avatar_index_with_retry(io) == avatar.index as i32 {
            return Ok(true);
        }
        if attempt == 10 && fight_status {
            perform_unstuck(io, avatar.index);
        }
        simulate_switch_action(io, avatar.index);
        io.sleep_ms(250);
        if io.active_avatar_index() == avatar.index as i32 {
            return Ok(true);
        }
    }
    if try_times == 4 {
        io.log(L::Warn, "切换角色失败，最后一次尝试".to_string());
    }
    io.log(L::Warn, format!("切换角色失败:{}", avatar.name));
    Ok(false)
}

/// `PerformUnstuckAction`：跳跃 → 随机方向按住+切人 → 攻击 → 释放。
fn perform_unstuck(io: &mut dyn FightIo, index: usize) {
    // 简易伪随机（无 rand 依赖）：由时钟派生
    let seed = Instant::now().elapsed().subsec_nanos() as usize;
    const DIRECTIONS: [u16; 4] = [
        fight_vk::MOVE_FORWARD,
        fight_vk::MOVE_BACKWARD,
        fight_vk::MOVE_LEFT,
        fight_vk::MOVE_RIGHT,
    ];
    let vk = DIRECTIONS[seed % 4];
    io.log(L::Warn, "切换角色卡住，执行脱困".to_string());
    io.key_tap(fight_vk::JUMP, 40);
    io.sleep_ms(200);
    io.key_down(vk);
    simulate_switch_action(io, index);
    io.sleep_ms(1000);
    io.mouse_left_click();
    io.release_all_keys();
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ECdObservation {
    Ready,
    Cooldown(f64),
    CooldownUnknown,
    Unknown,
}

fn apply_e_classification(
    avatar: &mut Avatar,
    config: &crate::fight::avatar::CombatAvatar,
    readiness: ESkillReadiness,
) -> ECdObservation {
    match readiness.state {
        SkillCdState::Ready => {
            avatar.clear_ocr_cd();
            ECdObservation::Ready
        }
        SkillCdState::Cooldown => {
            let max_cd = config.skill_cd.max(config.skill_hold_cd).max(0.0);
            match readiness.cd_seconds {
                Some(cd) if cd.is_finite() && cd > 0.0 && cd <= max_cd => {
                    avatar.set_ocr_cd(Instant::now(), cd);
                    record_e_cd(&avatar.name, cd);
                    ECdObservation::Cooldown(cd)
                }
                _ => ECdObservation::CooldownUnknown,
            }
        }
        SkillCdState::Unknown => ECdObservation::Unknown,
    }
}

/// 分类开启时 Unknown 不回退 OCR；关闭时才走原有 OCR 校验/记录路径。
fn observe_e_cd(io: &mut dyn FightIo, avatar: &mut Avatar) -> (ECdObservation, bool) {
    let Some(config) = avatar.config().cloned() else {
        return (ECdObservation::Unknown, false);
    };
    if let Some(readiness) = io.read_e_skill_state(&config) {
        return (apply_e_classification(avatar, &config, readiness), true);
    }

    let observation = match io.read_skill_cd(&config) {
        // 关闭分类器时保持旧契约：0 < cd <= skillCD 才记录。
        Some(cd) if cd.is_finite() && cd > 0.0 && cd <= config.skill_cd => {
            avatar.set_ocr_cd(Instant::now(), cd);
            record_e_cd(&avatar.name, cd);
            ECdObservation::Cooldown(cd)
        }
        _ => ECdObservation::Unknown,
    };
    (observation, false)
}

/// E 技能 CD 读取 + 合法性校验 + 记录（`ReadSkillCdByOcr` 契约）。
fn read_and_record_e_cd(io: &mut dyn FightIo, avatar: &mut Avatar) -> f64 {
    match observe_e_cd(io, avatar).0 {
        ECdObservation::Cooldown(cd) => cd,
        _ => 0.0,
    }
}

/// `UseSkill(hold)`：E 按键 + 0.2s 内 35ms 轮询 CD + 超时补检 + 兜底。
pub fn use_skill(io: &mut dyn FightIo, avatar: &mut Avatar, hold: bool) {
    use_skill_with_options(io, avatar, hold, false, false);
}

fn use_skill_with_options(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    hold: bool,
    wait: bool,
    fast: bool,
) {
    if io.is_cancelled() {
        return;
    }

    // 分类可用时以三态为门禁；不可用/关闭时完整保留旧 CD 跟踪行为。
    // 关闭分类器的首帧不做 OCR，保持“先按 E，再轮询 CD”的旧时序。
    let (initial, classified) = match avatar.config().cloned() {
        Some(config) => match io.read_e_skill_state(&config) {
            Some(readiness) => (apply_e_classification(avatar, &config, readiness), true),
            None => (ECdObservation::Unknown, false),
        },
        None => (ECdObservation::Unknown, false),
    };
    if classified {
        match initial {
            ECdObservation::Ready => {}
            ECdObservation::Cooldown(cd) => {
                io.log(
                    L::Info,
                    format!("{} 元素战技冷却中（{cd:.2} 秒），跳过释放", avatar.name),
                );
                return;
            }
            ECdObservation::CooldownUnknown => {
                io.log(
                    L::Info,
                    format!("{} 元素战技冷却中（秒数未知），跳过释放", avatar.name),
                );
                return;
            }
            ECdObservation::Unknown => {
                io.log(
                    L::Warn,
                    format!("{} 元素战技就绪状态未知，跳过释放", avatar.name),
                );
                return;
            }
        }
    } else if fast {
        if !avatar.skill_ready(Instant::now()) {
            return;
        }
    } else if wait {
        wait_skill_cd(io, avatar);
    }

    if hold {
        io.key_down(fight_vk::ELEMENTAL_SKILL);
        io.sleep_ms(1000); // C# KeyType.Hold = down + 1000ms + up
        io.key_up(fight_vk::ELEMENTAL_SKILL);
    } else {
        io.key_tap(fight_vk::ELEMENTAL_SKILL, 40);
    }

    // 0.2 秒内循环检测 CD，直到识别到或超时
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut observation = ECdObservation::Unknown;
    let mut classifier_used = classified;
    while matches!(observation, ECdObservation::Unknown) && Instant::now() < deadline {
        io.sleep_ms(35);
        let (next, next_classified) = observe_e_cd(io, avatar);
        classifier_used |= next_classified;
        observation = next;
        // 分类 Unknown 是确定的不确定信号，立即停止，不继续 OCR 或按键。
        if next_classified && observation == ECdObservation::Unknown {
            break;
        }
    }
    // 慢速设备兜底：仅未参与分类时超时后再补检一次。
    if observation == ECdObservation::Unknown && !classifier_used {
        let (next, next_classified) = observe_e_cd(io, avatar);
        classifier_used |= next_classified;
        observation = next;
    }
    let mut recorded_cd = match observation {
        ECdObservation::Cooldown(cd) => cd,
        ECdObservation::Ready | ECdObservation::CooldownUnknown | ECdObservation::Unknown => 0.0,
    };
    if recorded_cd <= 0.0 && !classifier_used {
        recorded_cd = apply_e_cd_fallback(&avatar.name);
    }

    avatar.record_skill_used(Instant::now());
    if recorded_cd > 0.0 {
        io.log(
            L::Info,
            format!(
                "{} {}元素战技，cd:{} 秒",
                avatar.name,
                if hold { "长按" } else { "点按" },
                (recorded_cd * 100.0).round() / 100.0
            ),
        );
    } else {
        io.log(L::Warn, format!("{} 战技释放后 CD 未确认", avatar.name));
    }
}

/// `UseBurst()`：仅 Ready 时输入；按键后 Unknown 立即停止且不记录成功。
pub fn use_burst(io: &mut dyn FightIo, avatar: &mut Avatar) -> Result<(), FightError> {
    match io.burst_state() {
        SkillCdState::Ready => {}
        SkillCdState::Cooldown => {
            io.log(L::Info, format!("{} 元素爆发冷却中，跳过释放", avatar.name));
            return Ok(());
        }
        SkillCdState::Unknown => {
            io.log(
                L::Warn,
                format!("{} 元素爆发就绪状态未知，跳过释放", avatar.name),
            );
            return Ok(());
        }
    }
    for _ in 0..10 {
        if io.is_cancelled() {
            return Ok(());
        }
        io.key_tap(fight_vk::ELEMENTAL_BURST, 40);
        io.sleep_ms(200);
        throw_when_defeated(io)?;
        // 按键后先读取三态，Unknown 在任何其他成功信号之前终止。
        match io.burst_state() {
            SkillCdState::Unknown => {
                io.log(
                    L::Warn,
                    format!(
                        "{} 元素爆发释放后状态未知，停止重试且不确认成功",
                        avatar.name
                    ),
                );
                return Ok(());
            }
            // 四星角色没有大招动画时，进 CD 也可确认释放成功。
            SkillCdState::Cooldown => {
                avatar.record_skill_used(Instant::now());
                io.sleep_ms(1500);
                return Ok(());
            }
            SkillCdState::Ready => {}
        }
        if !io.has_any_index_rect() {
            // 找不到角色编号块且分类未给出 Unknown，视为技能释放成功。
            avatar.record_skill_used(Instant::now());
            io.sleep_ms(1500);
            return Ok(());
        }
    }
    Ok(())
}

/// `Attack(ms)`：while ms>=0 { 左键; ms-=200; sleep 200 }。
pub fn attack(io: &mut dyn FightIo, mut ms: i64) {
    while ms >= 0 {
        if io.is_cancelled() {
            return;
        }
        io.mouse_left_click();
        ms -= 200;
        io.sleep_ms(200);
    }
}

/// `Charge(ms)`：默认 1000ms 左键按住（不可取消）。
pub fn charge(io: &mut dyn FightIo, ms: i64) {
    io.mouse_left_down();
    io.sleep_ms(ms.max(0) as u64);
    io.mouse_left_up();
}

/// `Walk(key, ms)`：w/a/s/d 按住行走（不可取消）。
pub fn walk(io: &mut dyn FightIo, key: &str, ms: u64) {
    let vk = match key {
        "w" => fight_vk::MOVE_FORWARD,
        "s" => fight_vk::MOVE_BACKWARD,
        "a" => fight_vk::MOVE_LEFT,
        "d" => fight_vk::MOVE_RIGHT,
        _ => return,
    };
    io.key_down(vk);
    io.sleep_ms(ms);
    io.key_up(vk);
}

/// `Ready()`：等"任意角色编号块"重新出现（Q 动画结束同步）。
pub fn ready(io: &mut dyn FightIo) {
    io.sleep_ms(10);
    for _ in 0..20 {
        if io.is_cancelled() {
            return;
        }
        if io.has_any_index_rect() {
            return;
        }
        io.sleep_ms(150);
    }
}

/// `WaitSkillCd()`：E 未就绪时同步等待剩余 CD + 0.2s。
pub fn wait_skill_cd(io: &mut dyn FightIo, avatar: &mut Avatar) {
    let now = Instant::now();
    if avatar.skill_ready(now) {
        return;
    }
    let cd = avatar.skill_cd_seconds(now);
    io.sleep_ms(((cd + 0.2) * 1000.0).ceil() as u64);
}

/// `TryTriggerESkillCdCheck`：KeyUp/KeyPress 为 E 时同步检测 CD（最多 4 次 × 100ms）。
fn try_trigger_e_cd_check(io: &mut dyn FightIo, avatar: &mut Avatar) {
    let mut observation = ECdObservation::Unknown;
    let mut classifier_used = false;
    for attempt in 0..4 {
        let (next, classified) = observe_e_cd(io, avatar);
        classifier_used |= classified;
        observation = next;
        if observation != ECdObservation::Unknown || classifier_used {
            break;
        }
        if attempt < 3 {
            io.sleep_ms(100);
        }
    }
    let mut cd = match observation {
        ECdObservation::Cooldown(cd) => cd,
        ECdObservation::Ready | ECdObservation::CooldownUnknown | ECdObservation::Unknown => 0.0,
    };
    if cd <= 0.0 && !classifier_used {
        cd = apply_e_cd_fallback(&avatar.name);
    }
    if cd > 0.0 {
        io.log(
            L::Info,
            format!(
                "{} 元素战技，cd:{} 秒",
                avatar.name,
                (cd * 100.0).round() / 100.0
            ),
        );
    } else {
        io.log(L::Warn, format!("{} 战技cd未更新", avatar.name));
    }
}

/// `AutoFightSkill.EnsureGuardianSkill` 简化忠实版：盾奶位 CD 好时切过去放一次 E。
fn ensure_guardian_skill(
    io: &mut dyn FightIo,
    avatars: &mut [Avatar],
    slot: usize,
    param: &FightParam,
) -> Result<(), FightError> {
    if slot == 0 || slot > avatars.len() {
        return Ok(());
    }
    let idx = slot - 1;
    if !avatars[idx].skill_ready(Instant::now()) {
        return Ok(());
    }
    if try_switch(io, &mut avatars[idx], 10, true)? {
        avatars[idx].manual_skill_cd = -1.0;
        use_skill(io, &mut avatars[idx], param.guardian_hold);
    }
    Ok(())
}

/// 战后万叶/琴聚怪拾取（AutoFightTask.cs:579-828 单队版本）。
///
/// `KazuhaPartyName` 换队拾取未移植（换队 UI 子系统），无万叶/琴时记日志跳过。
fn kazuha_qin_pickup(io: &mut dyn FightIo, avatars: &mut [Avatar]) -> Result<(), FightError> {
    let kazuha = avatars.iter().position(|a| a.name == "枫原万叶");
    let qin = avatars.iter().position(|a| a.name == "琴");
    let Some(picker_index) = kazuha.or(qin) else {
        io.log(
            L::Warn,
            "队伍中没有枫原万叶/琴，跳过战后聚怪拾取（自动换队未支持）".to_string(),
        );
        return Ok(());
    };
    let is_kazuha = kazuha.is_some();
    io.log(
        L::Info,
        format!(
            "使用 {} 执行战后聚怪拾取",
            if is_kazuha { "枫原万叶" } else { "琴" }
        ),
    );

    if try_switch(io, &mut avatars[picker_index], 10, false)? {
        if is_kazuha {
            // 万叶：等 CD → 长按 E 800ms → 左键 6 次 → 等待
            wait_skill_cd(io, &mut avatars[picker_index]);
            io.key_down(fight_vk::ELEMENTAL_SKILL);
            io.sleep_ms(800);
            io.key_up(fight_vk::ELEMENTAL_SKILL);
            for _ in 0..6 {
                if io.is_cancelled() {
                    return Ok(());
                }
                io.mouse_left_click();
                io.sleep_ms(100);
            }
            io.sleep_ms(1500);
            read_and_record_e_cd(io, &mut avatars[picker_index]);
        } else {
            // 琴：琴-长E 脚本 × 2 轮
            if let Ok(script) = crate::fight::parser::parse_context(QIN_LONG_E_ACTIONS, false, None)
            {
                for _ in 0..2 {
                    if io.is_cancelled() {
                        return Ok(());
                    }
                    let _ = execute_once(io, &script, Some(avatars));
                }
            }
        }
    }
    Ok(())
}

#[allow(dead_code)]
fn unused_table_witness(_: &CombatAvatarTable) {}

#[cfg(test)]
#[path = "engine_tests.rs"]
mod engine_tests;
