//! JSON 战斗策略主执行引擎（移植自 `AutoFightJsonTask.cs`）。

use std::collections::HashSet;
use std::time::{Duration, Instant};

use crate::fight::avatar::Avatar;
use crate::fight::engine::{
    FightOutcome, FightParam, FightRunResult, FightStats, execute_once,
};
use crate::fight::finish::{FinishState, check_fight_finish};
use crate::fight::io::{FightIo, FightLogLevel, fight_vk};
use crate::fight::parser::{CombatMethod, CombatScript, parse_context};

use super::{ConditionEvaluator, JsonAction, JsonCombatStrategy};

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
