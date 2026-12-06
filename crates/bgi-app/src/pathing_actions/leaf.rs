//! 须弥四叶印上下视角抓取动作。

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};
use opencv::core::{MatTraitConst, Vec3b};

use crate::pathing_host::CorePathingHost;

use super::{cancelled, frame_or_none, log, mouse_middle_click};

pub(crate) fn run_up_down_grab_leaf(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    up_down_grab_leaf(host, params)
}


// ---------------------------------------------------------------------------
// up_down_grab_leaf
// ---------------------------------------------------------------------------

/// `UpDownGrabLeafHandler`：上下搜索四叶印并交互。
fn up_down_grab_leaf(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    const INITIAL_VERTICAL_MOVEMENT: i32 = 1000;
    const MOVEMENT_DIRECTION_CHANGE_INTERVAL: usize = 10;
    const TOTAL_CYCLES: usize = 40;
    const DELAY_BETWEEN_CYCLES: u64 = 100;
    const CONSECUTIVE_DETECTIONS_REQUIRED: usize = 2;
    const DETECTION_DELAY_MS: u64 = 150;

    log(host, FightLogLevel::Info, "尝试寻找四叶印".to_string());
    let mut direction = 1;
    if let Some(p) = params.map(str::trim).filter(|p| !p.is_empty()) {
        direction = if p == "up" { 1 } else { -1 };
    }
    let mut vertical_movement = direction * INITIAL_VERTICAL_MOVEMENT;
    let mut remaining_cycles = TOTAL_CYCLES;
    let mut consecutive = 0usize;

    while remaining_cycles > 0 && !cancelled(host) {
        if remaining_cycles % MOVEMENT_DIRECTION_CHANGE_INTERVAL == 0 {
            vertical_movement = -vertical_movement;
        }
        if detect_leaf(host) {
            consecutive += 1;
            log(
                host,
                FightLogLevel::Info,
                format!("检测到四叶印 ({consecutive}/{CONSECUTIVE_DETECTIONS_REQUIRED})"),
            );
            if consecutive >= CONSECUTIVE_DETECTIONS_REQUIRED {
                interact_with_leaf(host)?;
                return Ok(());
            }
            PathingHost::sleep_ms(host, DETECTION_DELAY_MS);
        } else {
            consecutive = 0;
            PathingHost::mouse_move_rel(host, 0, vertical_movement);
            PathingHost::sleep_ms(host, DELAY_BETWEEN_CYCLES);
            remaining_cycles -= 1;
        }
    }
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 300);
    Err("没有找到四叶印".to_string())
}

/// `DetectLeaf`：三组检测点（原位/右移120/左移104）全部白色（≥245）即命中。
fn detect_leaf(host: &mut CorePathingHost) -> bool {
    let Some(frame) = frame_or_none(host) else {
        return false;
    };
    let scale = (frame.cols() as f32 / 1920.0).min(frame.rows() as f32 / 1080.0);
    let s = |v: i32| (v as f32 * scale).round() as i32;
    let groups: [[(i32, i32); 4]; 3] = [
        [(1500, 1000), (1508, 1041), (1500, 987), (1500, 1010)],
        [(1620, 1000), (1628, 1041), (1620, 987), (1620, 1010)],
        [(1396, 1000), (1404, 1041), (1396, 987), (1396, 1010)],
    ];
    for group in &groups {
        let all_white = group.iter().all(|&(x, y)| {
            let px_x = s(x);
            let px_y = s(y);
            if px_x < 0 || px_y < 0 || px_x >= frame.cols() || px_y >= frame.rows() {
                return false;
            }
            match frame.at_2d::<Vec3b>(px_y, px_x) {
                Ok(px) => px[0] >= 245 && px[1] >= 245 && px[2] >= 245,
                Err(_) => false,
            }
        });
        if all_white {
            return true;
        }
    }
    false
}

/// `InteractWithLeaf`：F 交互 → 中键 → 等待非飞行状态（到终点时空格起飞）。
fn interact_with_leaf(host: &mut CorePathingHost) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "连续检测到四叶印，开始交互".to_string(),
    );
    PathingHost::key_tap(host, 0x46, 40); // InteractionInSomeMode（默认 F）
    PathingHost::sleep_ms(host, 200);
    PathingHost::mouse_middle_click(host);
    for _ in 0..20 {
        if cancelled(host) {
            return Ok(());
        }
        let flying = matches!(
            host.detect_motion_status(),
            Ok(bgi_pathing::MotionStatus::Fly)
        );
        if !flying {
            PathingHost::key_tap(host, fight_vk::JUMP, 40);
            PathingHost::sleep_ms(host, 500);
        } else {
            break;
        }
    }
    PathingHost::sleep_ms(host, 200);
    Ok(())
}
