#! [allow(unused_imports)]
//! 自动战斗引擎：`AutoFightTask` 主循环 + `CombatCommand.Execute` + `Avatar` 行为。
//!
//! 全部 I/O 经 [`FightIo`] 注入；本文件只有控制流、时序与判定，单测用 Mock 覆盖。

use std::time::{Duration, Instant};

use crate::fight::avatar::{
    Avatar, CombatAvatarTable, apply_e_cd_fallback, clear_e_cd, record_e_cd,
};
use crate::fight::finish::{
    FinishDetectConfig, FinishState, QIN_LONG_E_ACTIONS, check_fight_finish, seek_and_fight,
};
use crate::fight::io::{
    ESkillReadiness, FightError, FightIo, FightLogLevel as L, SkillCdState, fight_vk,
};
use crate::fight::parser::{
    CURRENT_AVATAR_NAME, CombatCommand, CombatMethod, CombatScript, CombatScriptBag,
    parse_action_scheduler_by_cd, parse_fast_check_end_delay_string, parse_vk_name,
};


mod actions;
#[cfg(test)]
#[path = "../engine_tests.rs"]
mod engine_tests;

pub use actions::*;

/// 战斗参数（`AutoFightParam` 的引擎侧切片）。
#[derive(Debug, Clone)]
pub struct FightParam {
    /// 战斗超时（秒），默认 120
    pub timeout_seconds: u64,
    pub finish_detect_enabled: bool,
    /// 秘境结束检测（「挑战达成」/「自动退出」OCR，对齐 C# `AutoDomainTask.DomainEndDetectionTask`）
    pub domain_end_detect_enabled: bool,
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
    /// 开战前是否先旋转寻敌一次（`AutoFightParam.IsFirstCheck`）
    pub is_first_check: bool,
    /// 放 Q 前是否检查战斗结束/旋转寻敌（`AutoFightParam.CheckBeforeBurst`）
    pub check_before_burst: bool,
    /// 琴/万叶二次拾取开关（`AutoFightParam.QinDoublePickUp`）
    pub qin_double_pick_up: bool,
    /// 强制指定队伍角色名（非空时跳过实时识图，直接按该顺序执行战斗脚本）
    pub forced_team_names: Vec<String>,
}

impl Default for FightParam {
    fn default() -> Self {
        Self {
            timeout_seconds: 120,
            finish_detect_enabled: true,
            domain_end_detect_enabled: false,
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
            is_first_check: false,
            check_before_burst: false,
            qin_double_pick_up: false,
            forced_team_names: Vec::new(),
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
    let run_span = tracing::info_span!(
        target: "bgi::task",
        "fight.run",
        task_kind = "fight",
        team = tracing::field::Empty,
        command_count = tracing::field::Empty,
        outcome = tracing::field::Empty,
        count_fight = tracing::field::Empty,
        rotation_count = tracing::field::Empty
    );
    let _run_guard = run_span.enter();
    let run_start = Instant::now();
    clear_e_cd();

    io.prepare_combat_vision()
        .map_err(|e| FightError::from(e).to_string())?;
    // 队伍识别（若配置了强制指定队伍名则跳过视觉识别，否则由适配器重试识别）
    let team = if !param.forced_team_names.is_empty() {
        let slots: Vec<crate::fight::io::TeamSlot> = param
            .forced_team_names
            .iter()
            .enumerate()
            .map(|(i, name)| crate::fight::io::TeamSlot::recognized(i + 1, name.clone(), 1.0))
            .collect();
        let count = slots.len();
        io.log(
            L::Info,
            format!("使用配置指定的队伍角色: [{}]", param.forced_team_names.join("/")),
        );
        crate::fight::io::TeamRecognition {
            slots,
            player_count: count,
            max_controllable_avatars: count,
            is_host: true,
            identities_complete: true,
        }
    } else {
        io.recognize_team()
            .map_err(|e| FightError::from(e).to_string())?
    };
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
    // 专属策略缺少少量角色（<=4）时逐个告警；万能/多角色通用策略跳过大量无关角色时汇总打一条 Debug，避免每次进战刷屏 50+ 条 WRN。
    if missing_names.len() <= 4 {
        for name in &missing_names {
            io.log(
                L::Warn,
                format!("队伍中不存在角色 {name}，跳过该角色的战斗命令"),
            );
        }
    } else {
        let preview = missing_names
            .iter()
            .take(5)
            .cloned()
            .collect::<Vec<_>>()
            .join("、");
        io.log(
            L::Debug,
            format!(
                "已跳过策略中不在当前队伍的 {} 名角色（例如：{} 等）",
                missing_names.len(),
                preview
            ),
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
    let mut last_domain_end_check = Instant::now() - Duration::from_secs(1);
    let _ = delay_time;
    let _ = &mut check_stopwatch;

    run_span.record("team", team_names.join("/").as_str());
    run_span.record("command_count", commands.len() as u64);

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

            // 盾奶位技能优先（AutoFightSkill.EnsureGuardianSkill）
            if let (Some(slot), Some(guardian_name)) = (param.guardian_slot, guardian.as_deref()) {
                if last_fight_name != command.name && last_fight_name != guardian_name {
                    ensure_guardian_skill(io, &mut avatars, slot, param)
                        .map_err(|e| e.to_string())?;
                }
            }

            // 初始寻敌处理（AutoFightTask.cs:346-352）
            if finish_config.rotate_find_enemy_enabled && i == 0 && param.is_first_check {
                if seek_and_fight(
                    io,
                    true,
                    delay_time,
                    finish_config.detect_delay_time_ms,
                    finish_config.rotary_factor,
                    &mut state.rotation_count,
                )
                .is_none()
                {
                    io.log(L::Debug, "初始寻敌未发现敌人".to_string());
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
                        tracing::debug!(
                            target: "bgi::fsm",
                            event = "fight.skip_cd",
                            fsm = "fight",
                            avatar = %command.name,
                            branch = "skip_cd",
                            remaining_cd_s = (cd * 100.0).round() / 100.0
                        );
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
                let reason = if state.rotation_count >= 6 {
                    "rotation_limit"
                } else {
                    "timeout"
                };
                tracing::info!(
                    target: "bgi::fsm",
                    event = "fight.stop",
                    fsm = "fight",
                    branch = reason,
                    rotation_count = state.rotation_count
                );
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

            // Q 前寻敌处理（AutoFightTask.cs:416-419）
            if finish_config.rotate_find_enemy_enabled
                && param.check_before_burst
                && (command.method == CombatMethod::Burst
                    || command.has_arg("q")
                    || command.has_arg("Q"))
            {
                fight_end_flag = check_fight_finish(
                    io,
                    finish_config,
                    delay_time,
                    finish_config.detect_delay_time_ms,
                    fight_start,
                    &mut state,
                    Instant::now(),
                )?;
                if fight_end_flag {
                    break;
                }
            }

            {
                let cmd_span = tracing::debug_span!(
                    target: "bgi::fsm",
                    "fight.command",
                    fsm = "fight",
                    branch = "execute_command",
                    cmd_idx = i as u64,
                    avatar = %command.name,
                    method = ?command.method,
                    ok = tracing::field::Empty
                );
                let _cmd_guard = cmd_span.enter();
                let res = execute_command(io, &mut avatars, command, &last_command_name, true)
                    .map_err(|e| e.to_string());
                cmd_span.record("ok", res.is_ok());
                res?;
            }

            // 统计战斗人次：轮内最后一次该角色命令
            if i == commands.len() - 1 || command.name != commands[i + 1].name {
                count_fight += 1;
            }

            // 秘境结束检测：每 1s 检查一次「挑战达成」/「自动退出」提示（对齐 C# AutoDomainTask）
            if !fight_end_flag
                && param.domain_end_detect_enabled
                && last_domain_end_check.elapsed() >= Duration::from_secs(1)
            {
                last_domain_end_check = Instant::now();
                if io.is_domain_end() {
                    fight_end_flag = true;
                }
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
        // 战后拾取（AutoFightTask.cs:573-834）：仅在 battle_threshold_for_loot >= 2 时启用人次阈值过滤
        let skip_loot = param.battle_threshold_for_loot >= 2
            && (count_fight as i32) < param.battle_threshold_for_loot;
        if !skip_loot {
            if param.kazuha_pickup_enabled {
                kazuha_qin_pickup(
                    io,
                    &mut avatars,
                    &last_fight_name,
                    param.qin_double_pick_up,
                )
                .map_err(|e| e.to_string())?;
            }
            if param.pick_drops_after_fight_enabled {
                io.log(L::Info, "战斗结束，扫描拾取掉落物".to_string());
                io.pick_drops(param.pick_drops_after_fight_seconds);
            }
        } else if param.kazuha_pickup_enabled || param.pick_drops_after_fight_enabled {
            io.log(
                L::Info,
                format!(
                    "战斗人次（{count_fight}）低于配置人次（{}），跳过此次拾取！",
                    param.battle_threshold_for_loot
                ),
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
    run_span.record("outcome", tracing::field::debug(&outcome));
    run_span.record("count_fight", stats.count_fight as u64);
    run_span.record("rotation_count", stats.rotation_count as i64);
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
    if avatars[idx].skill_ready(Instant::now()) {
        for attempt in 0..5 {
            if io.is_cancelled() {
                return Ok(());
            }
            if try_switch(io, &mut avatars[idx], 10, true)? {
                avatars[idx].manual_skill_cd = -1.0;
                if io.is_skill_icon_on_cd_by_white_pixels(false) {
                    let cd1 = read_and_record_e_cd(io, &mut avatars[idx]);
                    if cd1 > 0.0 {
                        io.log(
                            L::Info,
                            format!(
                                "优先第 {slot} 盾奶位 {} 战技Cd检测：{cd1:.2} 秒",
                                avatars[idx].name
                            ),
                        );
                        avatars[idx].manual_skill_cd = -1.0;
                        return Ok(());
                    }
                }

                use_skill(io, &mut avatars[idx], param.guardian_hold);
                let mut retry = 50i32;
                while !io.is_skill_icon_on_cd_by_white_pixels(false)
                    && retry > 0
                    && !io.is_cancelled()
                {
                    io.key_tap(fight_vk::ELEMENTAL_SKILL, 40);
                    io.release_all_keys();
                    if retry % 3 == 0 {
                        io.mouse_left_click();
                        io.key_tap(fight_vk::DROP, 40);
                    }
                    io.sleep_ms(30);
                    retry -= 1;
                }

                if retry > 0 {
                    io.log(
                        L::Info,
                        format!("优先第 {slot} 盾奶位 {} 释放战技：成功", avatars[idx].name),
                    );
                    avatars[idx].record_skill_used(Instant::now());
                    avatars[idx].manual_skill_cd = -1.0;
                    return Ok(());
                }

                io.log(
                    L::Info,
                    format!(
                        "优先第 {slot} 盾奶位 {} 释放战技：失败重试 {} 次",
                        avatars[idx].name,
                        attempt + 1
                    ),
                );
                avatars[idx].manual_skill_cd = 0.0;
                use_skill(io, &mut avatars[idx], param.guardian_hold);
                io.mouse_left_click();
                io.key_tap(fight_vk::DROP, 40);
            }
        }
    } else if param.burst_enabled {
        let active = active_avatar_index_with_retry(io);
        if active != slot as i32 && io.is_background_burst_ready(slot) {
            io.log(
                L::Info,
                format!(
                    "优先第 {slot} 盾奶位 {} 元素爆发状态：就绪，尝试释放",
                    avatars[idx].name
                ),
            );
            if try_switch(io, &mut avatars[idx], 8, true)? {
                io.key_tap(fight_vk::ELEMENTAL_BURST, 40);
                io.sleep_ms(500);
                io.release_all_keys();
                io.mouse_left_click(); // 防纳塔飞天
                let on_cd =
                    io.is_skill_icon_on_cd_by_white_pixels(true) || !io.is_in_main_ui();
                if !on_cd {
                    io.sleep_ms(500);
                    io.mouse_left_click();
                    io.key_tap(fight_vk::ELEMENTAL_BURST, 40);
                }
                io.log(
                    L::Info,
                    format!(
                        "优先第 {slot} 盾奶位 {} 释放元素爆发：{}",
                        avatars[idx].name,
                        if on_cd { "成功" } else { "失败" }
                    ),
                );
            }
        }
    }
    Ok(())
}

/// 战后万叶/琴聚怪拾取（AutoFightTask.cs:579-828 单队版本）。
///
/// `KazuhaPartyName` 换队拾取未移植（换队 UI 子系统），无万叶/琴时记日志跳过。
fn kazuha_qin_pickup(
    io: &mut dyn FightIo,
    avatars: &mut [Avatar],
    last_fight_name: &str,
    qin_double_pick_up: bool,
) -> Result<(), FightError> {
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
    io.release_all_keys();

    if is_kazuha {
        let cd = avatars[picker_index].skill_cd_seconds(Instant::now());
        let should_skip = last_fight_name == "枫原万叶" && cd > 3.0;
        if !qin_double_pick_up && should_skip {
            io.log(
                L::Info,
                "距最近一次万叶出招，时间过短，跳过此次万叶拾取！".to_string(),
            );
            return Ok(());
        }
        io.log(L::Info, "使用 枫原万叶-长E 拾取掉落物".to_string());
        if try_switch(io, &mut avatars[picker_index], 10, false)? {
            io.sleep_ms(100);
            wait_skill_cd(io, &mut avatars[picker_index]);
            io.mouse_left_up();
            io.key_down(fight_vk::ELEMENTAL_SKILL);
            io.sleep_ms(800);
            io.key_up(fight_vk::ELEMENTAL_SKILL);
            io.sleep_ms(50);
            for _ in 0..6 {
                if io.is_cancelled() {
                    return Ok(());
                }
                io.mouse_left_click();
                io.sleep_ms(100);
            }
            io.sleep_ms(1500);
            read_and_record_e_cd(io, &mut avatars[picker_index]);
        }
    } else {
        io.log(L::Info, "使用 琴-长E 拾取掉落物".to_string());
        if try_switch(io, &mut avatars[picker_index], 10, false)? {
            io.sleep_ms(100);
            if let Ok(script) = crate::fight::parser::parse_context(QIN_LONG_E_ACTIONS, false, None)
            {
                let mut need_second = qin_double_pick_up;
                for round in 0..2 {
                    if io.is_cancelled() {
                        return Ok(());
                    }
                    wait_skill_cd(io, &mut avatars[picker_index]);
                    for (ci, cmd) in script.commands.iter().enumerate() {
                        if io.is_cancelled() {
                            return Ok(());
                        }
                        let last_name = if ci == 0 {
                            cmd.name.as_str()
                        } else {
                            script.commands[ci - 1].name.as_str()
                        };
                        if let Err(err) = execute_command(io, avatars, cmd, last_name, false) {
                            io.log(
                                L::Debug,
                                format!("战后琴拾取指令 {} 执行失败: {err}", cmd.name),
                            );
                        }
                        // 使用无自动拾取过滤副作用的原始 [F] 键检测（对齐 C# AutoPickAssets.PickRo）
                        if need_second && io.has_raw_f_key() {
                            need_second = false;
                        }
                    }
                    if !need_second || round == 1 {
                        break;
                    }
                    io.log(L::Info, "自动拾取；尝试再次执行 琴-长E 拾取".to_string());
                    read_and_record_e_cd(io, &mut avatars[picker_index]);
                }
                io.release_all_keys();
            }
        }
    }
    Ok(())
}

