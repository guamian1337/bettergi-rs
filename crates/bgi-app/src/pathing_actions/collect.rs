//! 角色采集动作（普通拾取、纳西妲扫码采集、元素采集）。

use std::time::Duration;

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::fight::avatar::CombatAvatarTable;
use bgi_task::fight::engine::{execute_once, try_switch, use_skill, wait_skill_cd};
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};
use bgi_task::fight::mining::{PICK_UP_ACTIONS, pick_up_character_names};
use bgi_task::fight::parser::parse_context;

use crate::combat_vision::avatars_from_team;
use crate::fight_host::recognize_team_with_retry;
use crate::pathing_host::CorePathingHost;

use super::{cancelled, log, mouse_middle_click};

pub(crate) fn run_pick_up_collect(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    pick_up_collect(host, params)
}

pub(crate) fn run_nahida_collect(
    host: &mut CorePathingHost,
    _params: Option<&str>,
) -> Result<(), String> {
    nahida_collect(host)
}

pub(crate) fn run_element_collect(host: &mut CorePathingHost, element: &str) -> Result<(), String> {
    element_collect(host, element)
}


// ---------------------------------------------------------------------------
// pick_up_collect / nahida_collect / element_collect
// ---------------------------------------------------------------------------

/// `PickUpCollectHandler`：万叶/琴聚怪拾取。
/// 参数：空 → 队内第一个万叶/琴；"琴" → 该角色第一条动作；"琴-短E" → 指定动作。
fn pick_up_collect(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "简易策略：执行聚集材料动作".to_string(),
    );
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };

    let table = CombatAvatarTable::global();
    let mut pickers: Vec<String> = Vec::new();
    if let Some(p) = params.map(str::trim).filter(|p| !p.is_empty()) {
        for command in p.split(',') {
            let trimmed = command.trim();
            if trimmed.is_empty() {
                continue;
            }
            pickers.push(
                table
                    .standardize_name(trimmed)
                    .unwrap_or(trimmed)
                    .to_string(),
            );
        }
    } else {
        for name in pick_up_character_names() {
            if team.iter().any(|a| a.name == name) {
                pickers.push(name.to_string());
                break;
            }
        }
    }

    for picker in pickers {
        // "琴-短E" 形式：基础角色名 + 指定动作
        let (base_name, action_name) = match picker.split_once('-') {
            Some((base, action)) => (base.to_string(), Some(action.to_string())),
            None => (picker.clone(), None),
        };
        let Some(index) = team.iter().position(|a| a.name == base_name) else {
            continue;
        };
        match try_switch(host, &mut team[index], 4, false) {
            Ok(true) => {}
            Ok(false) => continue,
            Err(error)
                if matches!(
                    error,
                    bgi_task::fight::io::FightError::Revive(_)
                        | bgi_task::fight::io::FightError::Swimming(_)
                ) =>
            {
                log(host, FightLogLevel::Error, format!("切人失败: {error}"));
                return Err(error.to_string());
            }
            Err(error) => {
                log(host, FightLogLevel::Error, format!("切人失败: {error}"));
                continue;
            }
        }
        wait_skill_cd(host, &mut team[index]);

        let mut found = false;
        for action in PICK_UP_ACTIONS {
            let first = action.split(' ').next().unwrap_or("");
            let (action_base, action_suffix) = match first.split_once('-') {
                Some((b, s)) => (b.to_string(), Some(s.to_string())),
                None => (first.to_string(), None),
            };
            let matched = if let Some(wanted) = &action_name {
                action_base == base_name && action_suffix.as_deref() == Some(wanted.as_str())
            } else {
                action_base == base_name
            };
            if !matched {
                continue;
            }
            let Ok(script) = parse_context(action, true, None) else {
                continue;
            };
            let _ = execute_once(host, &script, Some(&mut team.as_mut_slice()));
            found = true;
            break;
        }
        if found {
            PathingHost::sleep_ms(host, 200);
            // 记录 E CD（AfterUseSkill 等价）
            if let Some(cfg) = team[index].config().cloned() {
                let _ = FightIo::read_skill_cd(host, &cfg);
            }
        }
    }
    Ok(())
}

/// `NahidaCollectHandler`：纳西妲长按 E 360° 扫码收集。
fn nahida_collect(host: &mut CorePathingHost) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "执行纳西妲长按E转圈拾取".to_string(),
    );
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };
    let Some(nahida_index) = team.iter().position(|a| a.name == "纳西妲") else {
        log(
            host,
            FightLogLevel::Error,
            "队伍中未找到纳西妲角色！".to_string(),
        );
        return Ok(());
    };
    match try_switch(host, &mut team[nahida_index], 4, false) {
        Ok(true) => {}
        Ok(false) => {
            log(host, FightLogLevel::Error, "切人到纳西妲失败".to_string());
            return Ok(());
        }
        Err(error)
            if matches!(
                error,
                bgi_task::fight::io::FightError::Revive(_)
                    | bgi_task::fight::io::FightError::Swimming(_)
            ) =>
        {
            log(
                host,
                FightLogLevel::Error,
                format!("切人到纳西妲失败: {error}"),
            );
            return Err(error.to_string());
        }
        Err(error) => {
            log(
                host,
                FightLogLevel::Error,
                format!("切人到纳西妲失败: {error}"),
            );
            log(host, FightLogLevel::Error, "切人到纳西妲失败".to_string());
            return Ok(());
        }
    }
    wait_skill_cd(host, &mut team[nahida_index]);

    let dpi = PathingHost::dpi_scale(host);
    let x = (400.0 * dpi) as i32;
    let mut y: i32 = -30;
    let mut i = 60;
    // 视角拉到最下面
    PathingHost::mouse_move_rel(host, 0, 10000);
    PathingHost::sleep_ms(host, 200);

    // 按住 E 无死角扫码
    PathingHost::key_down(host, fight_vk::ELEMENTAL_SKILL);
    PathingHost::sleep_ms(host, 200);
    for _ in 0..15 {
        PathingHost::mouse_move_rel(host, x, 500);
        PathingHost::sleep_ms(host, 30);
    }
    while !cancelled(host) && i > 0 {
        i -= 1;
        if i == 40 {
            y -= (20.0 * dpi) as i32;
        }
        PathingHost::mouse_move_rel(host, x, y);
        PathingHost::sleep_ms(host, 30);
    }
    // 按键弹回（finally）
    PathingHost::key_up(host, fight_vk::ELEMENTAL_SKILL);
    if !cancelled(host) {
        PathingHost::sleep_ms(host, 200);
        if let Some(cfg) = team[nahida_index].config().cloned() {
            let _ = FightIo::read_skill_cd(host, &cfg);
        }
    }
    PathingHost::sleep_ms(host, 800);
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

/// `ElementalCollectHandler`：按元素配置切人采集（普通攻击或战技）。
fn element_collect(host: &mut CorePathingHost, element: &str) -> Result<(), String> {
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };
    for avatar in team.iter_mut() {
        let Some(cfg) = avatar.config() else {
            continue;
        };
        if cfg.elemental_type.as_deref() != Some(element)
            || (!cfg.normal_attack && !cfg.elemental_skill)
        {
            continue;
        }
        let switched = match try_switch(host, avatar, 4, false) {
            Ok(ok) => ok,
            Err(error)
                if matches!(
                    error,
                    bgi_task::fight::io::FightError::Revive(_)
                        | bgi_task::fight::io::FightError::Swimming(_)
                ) =>
            {
                log(host, FightLogLevel::Error, format!("切人失败: {error}"));
                return Err(error.to_string());
            }
            Err(error) => {
                log(host, FightLogLevel::Error, format!("切人失败: {error}"));
                false
            }
        };
        if switched {
            if cfg.normal_attack {
                // Attack(100)：一次点击 + 200ms
                PathingHost::mouse_left_click(host);
                PathingHost::sleep_ms(host, 200);
            } else if cfg.elemental_skill {
                wait_skill_cd(host, avatar);
                use_skill(host, avatar, false);
            }
        } else {
            log(
                host,
                FightLogLevel::Error,
                format!("切人失败,无法进行{element}元素采集"),
            );
        }
        break;
    }
    Ok(())
}
