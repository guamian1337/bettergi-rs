//! 路径动作实现（C# `AutoPathing/Handler` 全量移植，挂在 `CorePathingHost` 上）。
//!
//! 与 [`crate::fight_host`] 的分工：fight_host 提供 FightIo 原语与战斗入口，
//! 本模块实现 bgi-pathing `PathingHost` 的动作方法（挖矿/设时/拾取/四叶印/
//! 钓鱼/重登/千星奇域等）。

mod collect;
mod leaf;
mod movement;
mod relogin;
mod time_ui;

use std::time::Duration;

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::FishingConfig;
use bgi_task::fight::avatar::CombatAvatarTable;
use bgi_task::fight::engine::{execute_once, try_switch};
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};
use bgi_task::fight::mining::MINING_ACTIONS;
use bgi_task::fight::parser::parse_context;

use crate::combat_vision::avatars_from_team;
use crate::fight_host::{recognize_team_with_retry, run_combat_script_action, run_fight_action};
use crate::fishing_host::FishingHost;
use crate::pathing_host::CorePathingHost;

pub(crate) use collect::{run_element_collect, run_nahida_collect, run_pick_up_collect};
pub(crate) use leaf::run_up_down_grab_leaf;
pub(crate) use movement::run_pick_around;
pub(crate) use relogin::{run_exit_and_relogin, run_wonderland_cycle};
pub(crate) use time_ui::run_set_time;

/// 1080p 逻辑坐标 → 客户区像素缩放。
pub(super) fn scale_1080p(host: &CorePathingHost, x: i32, y: i32) -> (i32, i32) {
    let (w, h) = input::window_client_size(host.hwnd).unwrap_or((1920, 1080));
    let scale = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    (
        (x as f32 * scale).round() as i32,
        (y as f32 * scale).round() as i32,
    )
}

/// `GameCaptureRegion.GameRegion1080PPosClick`。
pub(super) fn click_1080p(host: &mut CorePathingHost, x: i32, y: i32) {
    let (cx, cy) = scale_1080p(host, x, y);
    host.mouse_left_click_client(cx, cy);
}

pub(super) fn move_1080p(host: &mut CorePathingHost, x: i32, y: i32) {
    let (cx, cy) = scale_1080p(host, x, y);
    input::mouse_move_to_client(host.hwnd, cx, cy);
}

pub(super) fn log(host: &mut CorePathingHost, level: FightLogLevel, message: String) {
    FightIo::log(host, level, message);
}

pub(super) fn cancelled(host: &CorePathingHost) -> bool {
    FightIo::is_cancelled(host)
}

/// 通用模板探测（assets/index.json `ui.*` 模板，灰度匹配 0.8 阈值）。
pub(super) fn find_template(
    host: &mut CorePathingHost,
    frame: &opencv::core::Mat,
    template_id: &str,
) -> Result<Option<(i32, i32, f64)>, String> {
    let mut guard = host.cv_ocr.lock().unwrap();
    guard.find_template_step(frame, template_id, 0.8)
}

pub(super) fn frame_or_none(host: &mut CorePathingHost) -> Option<opencv::core::Mat> {
    host.capture_bgr_frame().ok()
}


pub(crate) fn mouse_middle_click(_host: &mut CorePathingHost) {
    input::mouse_middle_down();
    std::thread::sleep(Duration::from_millis(40));
    input::mouse_middle_up();
}

pub(crate) fn run_combat_script(host: &mut CorePathingHost, script: &str) -> Result<(), String> {
    run_combat_script_action(host, script, None)
}

pub(crate) fn run_fight(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    run_fight_action(host, params)
}

pub(crate) fn run_mining(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    // C# MiningHandler：按队伍命中执行第一条挖矿动作串
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => Vec::new(),
    };
    if team.is_empty() {
        log(
            host,
            FightLogLevel::Warn,
            "挖矿：队伍识别失败，跳过挖矿动作".to_string(),
        );
    } else {
        let mut executed = false;
        for action in MINING_ACTIONS {
            let Ok(script) = parse_context(action, true, None) else {
                continue;
            };
            if script
                .avatar_names
                .iter()
                .any(|name| team.iter().any(|a| &a.name == name))
            {
                let _ = execute_once(host, &script, Some(&mut team.as_mut_slice()));
                executed = true;
                break;
            }
        }
        if !executed {
            log(
                host,
                FightLogLevel::Warn,
                "挖矿：队伍中没有预置挖矿角色".to_string(),
            );
        }
    }
    // C#：参数含 disablePickupAround 时额外执行掉落扫描（行为与命名相反，忠实移植）
    if params.is_some_and(|p| p.to_lowercase().contains("disablepickuparound")) {
        PathingHost::sleep_ms(host, 1000);
        FightIo::pick_drops(host, 15);
    }
    Ok(())
}

pub(crate) fn run_normal_attack(host: &mut CorePathingHost) -> Result<(), String> {
    PathingHost::mouse_left_click(host);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

pub(crate) fn run_elemental_skill(host: &mut CorePathingHost) -> Result<(), String> {
    PathingHost::key_tap(host, fight_vk::ELEMENTAL_SKILL, 40);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}


pub(crate) fn run_fishing(host: &mut CorePathingHost, _params: Option<&str>) -> Result<(), String> {
    let mut fishing_host = FishingHost {
        task_id: host.task_id,
        hwnd: host.hwnd,
        mode: host.mode,
        cancel: host.cancel.clone(),
        capturer: host.capturer.clone(),
        pool: host.pool.clone(),
        cv_ocr: host.cv_ocr.clone(),
        events_tx: host.events_tx.clone(),
        pauses: host.pauses.clone(),
    };
    let report = fishing_host.run_fishing_attempt(false, FishingConfig::default())?;
    log(
        host,
        FightLogLevel::Info,
        format!(
            "钓鱼结束：{:?}（{}/{}，{}ms）",
            report.outcome, report.runs_completed, report.runs_requested, report.elapsed_ms
        ),
    );
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}
