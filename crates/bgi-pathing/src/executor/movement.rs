use std::time::{Duration, Instant};

use bgi_control::LogLevel;

use crate::planner::{
    PlannedWaypoint, StuckMonitor, distance_2d, signed_angle_diff_deg, target_orientation_deg,
    turn_mouse_dx,
};

use super::{
    MinimapObservation, MotionStatus, PathExecutor, PathingHost, VK_A, VK_D, VK_LSHIFT, VK_S,
    VK_SPACE, VK_W, VK_X,
};

impl PathExecutor {
    pub(super) fn locate_minimap_retry<H: PathingHost + ?Sized>(
        host: &mut H,
        prev: Option<(f32, f32)>,
        retries: usize,
    ) -> Result<Option<MinimapObservation>, String> {
        for _ in 0..retries {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Some(obs) = host.capture_minimap(prev)? {
                return Ok(Some(obs));
            }
            host.sleep_ms(120);
        }
        Ok(None)
    }

    pub(super) fn wait_until_rotated_to<H: PathingHost + ?Sized>(
        host: &mut H,
        target_angle: f32,
        max_diff: f32,
        max_tries: usize,
    ) -> Result<(), String> {
        let dpi = host.dpi_scale();
        let mut last_diff = None;
        for _ in 0..max_tries {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let Some(obs) = host.capture_minimap(None)? else {
                host.sleep_ms(50);
                continue;
            };
            let diff = signed_angle_diff_deg(obs.camera_angle, target_angle);
            last_diff = Some(diff);
            if diff.abs() < max_diff {
                return Ok(());
            }
            let dx = turn_mouse_dx(diff, dpi);
            if dx != 0 {
                host.mouse_move_rel(dx, 0);
            }
            host.sleep_ms(45);
        }
        Err(match last_diff {
            Some(diff) => format!("转向失败: 目标 {target_angle:.1}°，最后偏差 {diff:.1}°"),
            None => "转向失败: 未能获取小地图朝向".to_string(),
        })
    }

    pub(super) fn move_to<H: PathingHost + ?Sized>(
        host: &mut H,
        item: &PlannedWaypoint,
        total: usize,
        in_trap: &mut usize,
    ) -> Result<(), String> {
        let wp = &item.waypoint;
        let idx1 = item.index + 1;
        let initial = Self::locate_minimap_retry(host, Some((wp.x as f32, wp.y as f32)), 6)?
            .ok_or_else(|| format!("[{idx1}/{total}] 小地图初始定位失败"))?;

        let init_dist = distance_2d(initial.game_x as f64, initial.game_y as f64, wp.x, wp.y);
        let init_angle =
            target_orientation_deg(initial.game_x as f64, initial.game_y as f64, wp.x, wp.y);
        host.on_log(
            LogLevel::Info,
            format!(
                "[{idx1}/{total}] 起始=({:.1},{:.1}) 前往=({:.1},{:.1}), 模式={}, 初始距离={init_dist:.1}, cam={:.1}° -> target={init_angle:.1}°",
                initial.game_x, initial.game_y, wp.x, wp.y, wp.move_mode, initial.camera_angle
            ),
        );
        Self::wait_until_rotated_to(host, init_angle, 5.0, 30)?;

        let dpi = host.dpi_scale();
        // 到达判定：统一 1.0u（按用户调参；接近 C# 判定粒度且高于小地图
        // 定位噪声，快机器 1~2 帧收敛，慢机器不易过冲震荡）。
        let arrive_dist = 1.0;
        let start = Instant::now();
        let mut last_telemetry = Instant::now();
        let mut last_dash = Instant::now() - Duration::from_secs(3);
        let mut last_jump = Instant::now() - Duration::from_secs(2);
        let mut sprint_held = false;
        let mut miss_count = 0usize;
        let mut stuck = StuckMonitor::new(Duration::from_secs(1), 3.0);
        stuck.reset();
        let mut angle_offset = 0.0f32;

        host.key_down(VK_W);

        loop {
            if host.is_cancelled() {
                host.key_up(VK_W);
                if sprint_held {
                    host.mouse_right_up();
                    host.key_up(VK_LSHIFT);
                }
                return Err("已取消".to_string());
            }
            // 失焦软暂停：阻塞等切回，期间不发送任何输入；暂停后位移基准失效，重置脱困监测。
            if host.ensure_focus()? {
                stuck.reset();
            }
            // 每帧补按 W（对齐 C# PathExecutor.cs:801-804）：拾取/失焦/加载会清掉
            // 游戏侧的按住状态，不补按角色就会一直站到脱困超限。
            if !host.is_key_down(VK_W) {
                host.key_down(VK_W);
            }
            if start.elapsed() > Duration::from_secs(240) {
                host.key_up(VK_W);
                if sprint_held {
                    host.mouse_right_up();
                    host.key_up(VK_LSHIFT);
                }
                return Err(format!("[{idx1}/{total}] 移动超时 (240s)"));
            }

            let obs_opt = host.capture_minimap(None)?;
            let Some(obs) = obs_opt else {
                miss_count += 1;
                if miss_count.is_multiple_of(5) {
                    host.reset_minimap_prev_pos();
                    host.on_log(
                        LogLevel::Debug,
                        format!(
                            "[{idx1}/{total}] 连续 {miss_count} 帧小地图丢失，重置局部定位提示"
                        ),
                    );
                }
                if miss_count > 24 {
                    host.key_up(VK_W);
                    if sprint_held {
                        host.mouse_right_up();
                        host.key_up(VK_LSHIFT);
                    }
                    return Err(format!("[{idx1}/{total}] 连续 24 帧小地图丢失"));
                }
                host.sleep_ms(75);
                continue;
            };
            miss_count = 0;

            let dist = distance_2d(obs.game_x as f64, obs.game_y as f64, wp.x, wp.y);
            if dist <= arrive_dist {
                break;
            }
            if dist > 600.0 {
                host.key_up(VK_W);
                if sprint_held {
                    host.mouse_right_up();
                    host.key_up(VK_LSHIFT);
                }
                return Err(format!("[{idx1}/{total}] 距离异常过远 ({dist:.1})"));
            }

            if stuck.observe((obs.game_x as f64, obs.game_y as f64)) {
                // 对齐 C# _inTrap：跨点位、跨段重试累计，不清零；第 3 次抛错走段重试。
                *in_trap += 1;
                if *in_trap > 2 {
                    host.key_up(VK_W);
                    if sprint_held {
                        host.mouse_right_up();
                        host.key_up(VK_LSHIFT);
                    }
                    return Err(format!(
                        "[{idx1}/{total}] 此路线累计出现3次卡死，重试一次路线或放弃此路线！"
                    ));
                }
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "[{idx1}/{total}] 疑似卡住（距目标 {dist:.1}，运动状态 {motion:?}），执行脱困 #{in_trap}",
                        motion = obs.motion
                    ),
                );
                // 对齐 C# TrapEscaper.RotateAndMove（TrapEscaper.cs:127-169）：
                // 松 W → X 落地/脱攀爬 → 左键 → 按 (n-1)%3 轮换 后退S/左A/右D（带跳跃）
                // → 随机 ±30~45° 偏角 → 重新按 W。省略连续脱困的时长递增。
                host.key_up(VK_W);
                host.key_tap(VK_X, 60);
                host.mouse_left_click();
                host.sleep_ms(400);
                let (dir_vk, hold_ms): (u16, u64) = match (*in_trap - 1) % 3 {
                    0 => (VK_S, 1000),
                    1 => (VK_A, 700),
                    _ => (VK_D, 700),
                };
                host.key_down(dir_vk);
                host.sleep_ms(300);
                host.key_tap(VK_SPACE, 45);
                host.sleep_ms(hold_ms.saturating_sub(300));
                host.key_up(dir_vk);
                host.key_down(VK_W);
                let jitter = ((*in_trap as u64).wrapping_mul(2654435761) % 16) as f32;
                angle_offset = if *in_trap % 2 == 0 { 1.0 } else { -1.0 } * (30.0 + jitter);
            } else if angle_offset.abs() > 0.1 && dist > 12.0 {
                angle_offset *= 0.85;
            } else {
                angle_offset = 0.0;
            }

            let target_angle =
                (target_orientation_deg(obs.game_x as f64, obs.game_y as f64, wp.x, wp.y)
                    + angle_offset)
                    .rem_euclid(360.0);
            let diff = signed_angle_diff_deg(obs.camera_angle, target_angle);
            if diff.abs() > 38.0 {
                host.key_up(VK_W);
                if sprint_held {
                    host.mouse_right_up();
                    host.key_up(VK_LSHIFT);
                    sprint_held = false;
                }
                Self::wait_until_rotated_to(host, target_angle, 5.0, 20)?;
                host.key_down(VK_W);
            } else {
                let dx = turn_mouse_dx(diff, dpi);
                if dx != 0 {
                    host.mouse_move_rel(dx, 0);
                }
            }

            match wp.move_mode.as_str() {
                "fly" => {
                    if sprint_held {
                        host.mouse_right_up();
                        host.key_up(VK_LSHIFT);
                        sprint_held = false;
                    }
                    if obs.motion != MotionStatus::Fly
                        && last_jump.elapsed() >= Duration::from_millis(250)
                    {
                        last_jump = Instant::now();
                        host.key_tap(VK_SPACE, 45);
                    }
                }
                "jump" => {
                    if sprint_held {
                        host.mouse_right_up();
                        host.key_up(VK_LSHIFT);
                        sprint_held = false;
                    }
                    if obs.motion != MotionStatus::Fly
                        && last_jump.elapsed() >= Duration::from_millis(300)
                    {
                        last_jump = Instant::now();
                        host.key_tap(VK_SPACE, 40);
                    }
                }
                "run" => {
                    let want = dist > 15.0 && obs.motion == MotionStatus::Normal;
                    if want && !sprint_held {
                        host.mouse_right_down();
                        sprint_held = true;
                    } else if !want && sprint_held {
                        host.mouse_right_up();
                        sprint_held = false;
                    }
                }
                "dash" => {
                    if sprint_held {
                        host.mouse_right_up();
                        sprint_held = false;
                    }
                    if dist > 6.0
                        && obs.motion == MotionStatus::Normal
                        && last_dash.elapsed() >= Duration::from_millis(950)
                    {
                        last_dash = Instant::now();
                        host.mouse_right_click();
                    }
                }
                "climb" => {
                    if sprint_held {
                        host.mouse_right_up();
                        sprint_held = false;
                    }
                }
                // `walk` / `swim` / unknown: periodic short dash over longer straight spans (AutoRun).
                _ => {
                    if sprint_held {
                        host.mouse_right_up();
                        sprint_held = false;
                    }
                    if dist > 20.0
                        && obs.motion == MotionStatus::Normal
                        && last_dash.elapsed() >= Duration::from_millis(2500)
                    {
                        last_dash = Instant::now();
                        host.mouse_right_click();
                    }
                }
            }

            // 周期遥测：段内中途位置可见，用于判定"角色不动"类报告（停是走、停在哪）。
            if last_telemetry.elapsed() >= Duration::from_secs(5) {
                last_telemetry = Instant::now();
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "[{idx1}/{total}] 移动中 dist={dist:.1} pos=({:.1},{:.1}) cam={:.1}° motion={:?}",
                        obs.game_x, obs.game_y, obs.camera_angle, obs.motion
                    ),
                );
            }

            host.sleep_ms(75);
        }

        host.key_up(VK_W);
        if sprint_held {
            host.mouse_right_up();
            host.key_up(VK_LSHIFT);
        }
        Ok(())
    }

    /// C# StopFlyingHandler：收伞下落攻击并等待落地。
    pub(super) fn run_stop_flying<H: PathingHost + ?Sized>(
        host: &mut H,
        idx1: usize,
        total: usize,
        wait_ms: Option<u64>,
    ) -> Result<(), String> {
        if let Some(wait_ms) = wait_ms {
            host.key_tap(VK_SPACE, 40);
            host.sleep_ms(wait_ms.min(10_000));
            host.key_tap(VK_SPACE, 40);
            host.sleep_ms(300);
        }
        host.on_log(
            LogLevel::Info,
            format!("[{idx1}/{total}] 下落攻击 (stop_flying)"),
        );
        host.mouse_left_click();
        host.sleep_ms(300);
        let mut landed = false;
        for _ in 0..45 {
            if host.is_cancelled() {
                break;
            }
            if host.detect_motion_status()? != MotionStatus::Fly {
                landed = true;
                break;
            }
            host.sleep_ms(300);
        }
        if !landed && !host.is_cancelled() {
            return Err(format!("[{idx1}/{total}] 下落攻击后仍处于飞行状态"));
        }
        Ok(())
    }

    /// C# `MoveCloseTo`（PathExecutor.cs:1097-1138）：target 点的精确接近。
    /// 小碎步（W 按住 60ms + 20ms 间隔）走到 2u 内，最多 25 步；
    /// 与 C# 一致：超时只警告后继续（调用方继续执行动作），到位后停顿 1 秒。
    pub(super) fn move_close_to<H: PathingHost + ?Sized>(
        host: &mut H,
        target_x: f64,
        target_y: f64,
        climb_mode: bool,
    ) -> Result<(), String> {
        let mut steps = 0usize;
        // 到位阈值：非 climb 目标统一 1.0u（碎步粒度 ~0.45u，2~3 步收敛，
        // 高于定位噪声，不会因凑不进阈值烧满 30 步）；
        // climb 目标维持 2.0u 触发续爬——调查点挂在崖壁上，横向 <2u ≠ 高度到位，
        // 横向到位后继续长按 W 上爬，直到离开攀爬态（翻上崖顶）或爬满额外步数；
        // 途中调查提示出现时 auto-pick 触发器会自动拾取（C# 同款表现）。
        let arrive_close = if climb_mode { 2.0 } else { 1.0 };
        let mut arrived_climb_steps = 0usize;
        loop {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            steps += 1;
            if steps > 30 {
                host.on_log(LogLevel::Warn, "精确接近超时".to_string());
                break;
            }
            let Some(obs) = host.capture_minimap(None)? else {
                host.sleep_ms(60);
                continue;
            };
            let dist = distance_2d(obs.game_x as f64, obs.game_y as f64, target_x, target_y);
            if dist < arrive_close {
                if climb_mode && arrived_climb_steps < 5 {
                    arrived_climb_steps += 1;
                    if host.detect_motion_status()? != MotionStatus::Climb {
                        host.on_log(LogLevel::Debug, "已到达路径点".to_string());
                        break;
                    }
                } else {
                    host.on_log(LogLevel::Debug, "已到达路径点".to_string());
                    break;
                }
            }
            let target_angle =
                target_orientation_deg(obs.game_x as f64, obs.game_y as f64, target_x, target_y);
            // C# WaitUntilRotatedTo 失败会先清异常界面再试一次，最终不报错；
            // 对齐为：旋转失败不阻断精确接近，继续小碎步。
            let _ = Self::wait_until_rotated_to(host, target_angle, 2.0, 12);
            // 小碎步接近（C#: KeyDown 60ms → KeyUp，间隙按用户调参为 0）；
            // 爬墙速度远低于奔跑，60ms 每步仅 ~0.15u，climb 目标改长按 400ms（~1u/步）。
            host.key_down(VK_W);
            if climb_mode {
                host.sleep_ms(400);
            } else {
                host.sleep_ms(60);
            }
            host.key_up(VK_W);
        }
        host.key_up(VK_W);
        // 到达目的地后停顿一秒（C# MoveCloseTo 尾部 Delay(1000)）
        host.sleep_ms(1000);
        Ok(())
    }
}
