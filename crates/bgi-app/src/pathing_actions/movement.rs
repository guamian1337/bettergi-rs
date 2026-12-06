//! 周围拾取与基础移动动作。

use std::time::Duration;

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::circular_motion::CircularMotionCalculator;
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};

use crate::pathing_host::CorePathingHost;

use super::{cancelled, log, mouse_middle_click};

pub(crate) fn run_pick_around(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    // C# PickAroundHandler：speed 1.1，圈数来自参数（默认 1）
    let turns = params
        .and_then(|p| p.trim().split([',', ';']).next())
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1);
    let calculator = CircularMotionCalculator::new(1.1);
    let mut old_radius_t: f64 = 0.0;
    let mut angle: f64 = 0.0;
    for i in 0..turns {
        if cancelled(host) {
            return Ok(());
        }
        let info = calculator.get_circle_info(i);
        // MoveToNextStartPoint：x = 新半径 - 旧半径*cos(角)，y = 旧半径*sin(角)
        let move_x: f64 = info.radius_t - old_radius_t * angle.cos();
        let move_y: f64 = old_radius_t * angle.sin();
        PathingHost::mouse_middle_click(host);
        PathingHost::sleep_ms(host, 500);
        move_after_turn(host, fight_vk::MOVE_BACKWARD, (move_y.round() as i32) + 200);
        move_after_turn(host, fight_vk::MOVE_LEFT, move_x.round() as i32);
        move_circle(host, (info.edge_t.round() as u64).max(1));
        old_radius_t = info.radius_t;
        angle = info.end_angle;
    }
    Ok(())
}


// ---------------------------------------------------------------------------
// pick_around
// ---------------------------------------------------------------------------

/// `MoveAfterTurn`：点按方向键 → 中键回正 →（可选）前进 ms 毫秒。
fn move_after_turn(host: &mut CorePathingHost, vk: u16, forward_ms: i32) {
    PathingHost::key_tap(host, vk, 40);
    PathingHost::sleep_ms(host, 200);
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 500);
    if forward_ms > 0 {
        PathingHost::key_down(host, fight_vk::MOVE_FORWARD);
        PathingHost::sleep_ms(host, forward_ms as u64);
        PathingHost::key_up(host, fight_vk::MOVE_FORWARD);
        PathingHost::sleep_ms(host, 200);
    }
}

/// `MoveCircle`：按住 A 绕圈，6 次中键回正。
fn move_circle(host: &mut CorePathingHost, edge_t_ms: u64) {
    PathingHost::key_down(host, fight_vk::MOVE_LEFT);
    PathingHost::sleep_ms(host, 30);
    for _ in 0..6 {
        if cancelled(host) {
            break;
        }
        PathingHost::mouse_middle_click(host);
        PathingHost::sleep_ms(host, edge_t_ms);
    }
    PathingHost::key_up(host, fight_vk::MOVE_LEFT);
    PathingHost::sleep_ms(host, 200);
}
