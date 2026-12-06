//! 游戏内时间调节与主界面返回动作。

use std::time::Duration;

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::circular_motion::CircularMotionCalculator;
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};

use crate::pathing_host::CorePathingHost;

use super::{cancelled, click_1080p, find_template, frame_or_none, log, move_1080p, scale_1080p};

pub(crate) fn run_set_time(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    let Some(params) = params.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let parts: Vec<&str> = params.split(':').collect();
    if parts.len() < 2 {
        return Err(format!(
            "set_time 参数格式错误：{params}（期望 HH:MM[:skip]）"
        ));
    }
    let hour: i32 = parts[0]
        .trim()
        .parse()
        .map_err(|_| format!("set_time 小时解析失败: {}", parts[0]))?;
    let minute: i32 = parts[1]
        .trim()
        .parse()
        .map_err(|_| format!("set_time 分钟解析失败: {}", parts[1]))?;
    let skip_animation = parts.len() < 3 || parts[2].trim().parse::<bool>().unwrap_or(true);
    set_time_dial(host, hour, minute, skip_animation)
}


// ---------------------------------------------------------------------------
// set_time
// ---------------------------------------------------------------------------

/// `SetTimeTask.DoOnce`：Esc → 时间菜单 → 拨盘 → 确认 →（可选跳过动画）→ 等待完成。
fn set_time_dial(
    host: &mut CorePathingHost,
    hour: i32,
    minute: i32,
    skip_animation: bool,
) -> Result<(), String> {
    const CENTER_X: f64 = 1441.0;
    const CENTER_Y: f64 = 501.6;
    const R1: f64 = 30.0;
    const R2: f64 = 150.0;
    const R3: f64 = 300.0;
    const STEP_DURATION: u64 = 50;

    let h_hours = (hour as f64 + minute as f64 / 60.0).floor() as i32;
    let h = h_hours.rem_euclid(24);
    let m = hour * 60 + minute - h_hours * 60;
    log(
        host,
        FightLogLevel::Info,
        format!("设置时间到 {h} 点 {m} 分"),
    );

    let position = |r: f64, index: f64| -> (f64, f64) {
        let angle = index * std::f64::consts::PI / 720.0;
        (CENTER_X + r * angle.cos(), CENTER_Y + r * angle.sin())
    };

    // Esc → 点击时间入口
    PathingHost::key_tap(host, 0x1B, 40);
    PathingHost::sleep_ms(host, 800);
    click_1080p(host, 50, 700);
    PathingHost::sleep_ms(host, 900);

    // 拨盘：近圈三连点 + 远圈拖拽
    let end = (h + 6) * 60 + m - 20;
    let n = 3;
    for i in (-n + 1)..1 {
        let (x, y) = position(R1, end as f64 + i as f64 * 1440.0 / n as f64);
        move_1080p(host, x.round() as i32, y.round() as i32);
        PathingHost::sleep_ms(host, 50);
        input::mouse_left_down();
        PathingHost::sleep_ms(host, 50);
        input::mouse_left_up();
        PathingHost::sleep_ms(host, STEP_DURATION);
    }
    let (x1, y1) = position(R2, (end + 5) as f64);
    let (x2, y2) = position(R3, (end + 20) as f64 + 0.5);
    move_1080p(host, x1.round() as i32, y1.round() as i32);
    PathingHost::sleep_ms(host, 50);
    input::mouse_left_down();
    PathingHost::sleep_ms(host, 50);
    move_1080p(host, x2.round() as i32, y2.round() as i32);
    PathingHost::sleep_ms(host, 50);
    input::mouse_left_up();
    PathingHost::sleep_ms(host, STEP_DURATION);

    PathingHost::sleep_ms(host, 100);
    move_1080p(host, 1500, 1000);
    PathingHost::sleep_ms(host, 300);
    PathingHost::mouse_left_click(host);

    if skip_animation {
        // 取消调整动画：空白处瞬时点击
        move_1080p(host, 200, 200);
        input::mouse_left_down();
        PathingHost::sleep_ms(host, 10);
        input::mouse_left_up();
        PathingHost::sleep_ms(host, 1010);
        click_1080p(host, 45, 715);
        PathingHost::sleep_ms(host, 100);
        click_1080p(host, 45, 715);
        PathingHost::sleep_ms(host, 200);
        // 跳过动画不总能成功：主界面已出现即完成
        if wait_paimon(host, 10, 1000)? {
            return Ok(());
        }
    }
    PathingHost::sleep_ms(host, 3000);
    // 等待时间切换完成（C# 等 X 关闭按钮出现，这里用主界面可见近似）
    wait_paimon(host, 25, 1000)?;
    return_to_main_ui(host)
}

/// `ReturnMainUiTask` 简化：Esc 直到派蒙图标可见。
fn return_to_main_ui(host: &mut CorePathingHost) -> Result<(), String> {
    for _ in 0..10 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if FightIo::is_in_main_ui(host) {
            return Ok(());
        }
        PathingHost::key_tap(host, 0x1B, 40);
        PathingHost::sleep_ms(host, 1000);
    }
    Ok(())
}

/// 等待主界面（派蒙图标）出现。
pub(super) fn wait_paimon(host: &mut CorePathingHost, retries: u32, interval_ms: u64) -> Result<bool, String> {
    for _ in 0..retries {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if FightIo::is_in_main_ui(host) {
            return Ok(true);
        }
        PathingHost::sleep_ms(host, interval_ms);
    }
    Ok(false)
}
