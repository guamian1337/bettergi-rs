use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use bgi_control::LogLevel;

use crate::planner::{
    CameraTurnGainEstimator, PlannedWaypoint, StuckMonitor, distance_2d, signed_angle_diff_deg,
    target_orientation_deg, turn_mouse_dx,
};

use super::{
    MinimapObservation, MotionStatus, PathExecutor, PathingHost, VK_A, VK_D, VK_LSHIFT, VK_S,
    VK_SPACE, VK_W, VK_X,
};

/// Process-wide learned camera turn sensitivity in `px / (deg * dpi_scale)` (`0.0` = uncalibrated).
static LEARNED_UNIT_PX_PER_DEG: AtomicU32 = AtomicU32::new(0);

fn load_turn_gain_estimator() -> CameraTurnGainEstimator {
    let bits = LEARNED_UNIT_PX_PER_DEG.load(Ordering::Relaxed);
    let seed = if bits == 0 {
        None
    } else {
        Some(f32::from_bits(bits))
    };
    CameraTurnGainEstimator::from_seed(seed)
}

fn store_turn_gain_estimator(est: &CameraTurnGainEstimator) {
    if est.updated()
        && let Some(val) = est.unit_px_per_deg()
    {
        LEARNED_UNIT_PX_PER_DEG.store(val.to_bits(), Ordering::Relaxed);
    }
}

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

    fn poll_minimap_for_turn<H: PathingHost + ?Sized>(
        host: &mut H,
        wait_first_frame: bool,
    ) -> Result<(Option<(f32, f32)>, u32), String> {
        let max_wait = if wait_first_frame {
            Duration::from_millis(200)
        } else {
            Duration::from_millis(120)
        };
        let poll_started = Instant::now();
        let mut misses = 0u32;
        loop {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Some(orient) = host.capture_camera_orientation()? {
                return Ok((Some(orient), misses));
            }
            misses += 1;
            if poll_started.elapsed() >= max_wait {
                return Ok((None, misses));
            }
            host.sleep_ms(12);
        }
    }

    pub(super) fn wait_until_rotated_to<H: PathingHost + ?Sized>(
        host: &mut H,
        target_angle: f32,
        max_diff: f32,
        max_tries: usize,
    ) -> Result<(), String> {
        let dpi = host.dpi_scale();
        let started = Instant::now();
        let mut gain = load_turn_gain_estimator();
        let mut last_diff = None;
        let mut last_cam: Option<f32> = None;
        let mut last_conf = None;
        let mut prev_move: Option<(i32, f32)> = None;
        let mut stale_retries = 0usize;
        let mut skip_observe_after_stale = false;
        let mut total_dx: i32 = 0;
        let mut missed = 0u32;
        for attempt in 1..=max_tries {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let (obs_opt, poll_misses) = Self::poll_minimap_for_turn(host, prev_move.is_some())?;
            missed = missed.saturating_add(poll_misses);
            let Some((camera_angle, camera_confidence)) = obs_opt else {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "[转头] try={attempt}/{max_tries} target={target_angle:.1}° 未获取到小地图 (missed={missed})"
                    ),
                );
                continue;
            };
            if let Some((last_dx, prev_cam)) = prev_move {
                let delta_cam = signed_angle_diff_deg(camera_angle, prev_cam);
                let big_move = last_dx.abs() >= (150.0 * dpi.max(0.5)).round() as i32;
                // Guard against a single post-move frame captured before the game rendered the turn
                // (e.g. right after teleport), which would otherwise stack duplicate large moves.
                if big_move && delta_cam.abs() < 0.3 {
                    if stale_retries < 2 {
                        stale_retries += 1;
                        host.on_log(
                            LogLevel::Debug,
                            format!(
                                "[转头] try={attempt}/{max_tries} cam={camera_angle:.1}° 大步后视角未动 (dx={last_dx})，额外等待渲染 ({stale_retries}/2)"
                            ),
                        );
                        host.sleep_ms(60);
                        continue;
                    }
                    // Exhausted stale wait; skip observing the next frame because delayed motion
                    // from this move may stack onto the next move.
                    skip_observe_after_stale = true;
                } else if skip_observe_after_stale {
                    skip_observe_after_stale = false;
                } else if camera_confidence >= 0.60 {
                    // Only learn camera gain from confident angle readings so low-confidence
                    // terrain (e.g. grass/snow) cannot pull the gain estimate into oscillation.
                    gain.observe(last_dx, prev_cam, camera_angle, dpi);
                }
                stale_retries = 0;
                prev_move = None;
            }
            let diff = signed_angle_diff_deg(camera_angle, target_angle);
            last_diff = Some(diff);
            last_cam = Some(camera_angle);
            last_conf = Some(camera_confidence);
            if diff.abs() < max_diff {
                store_turn_gain_estimator(&gain);
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "[转头] 完成 try={attempt}/{max_tries} cam={camera_angle:.1}° (conf={camera_confidence:.2}) target={target_angle:.1}° diff={diff:+.1}° total_dx={total_dx} dpi={dpi:.2} gain={} missed={missed} 耗时={}ms",
                        gain.unit_px_per_deg()
                            .map(|g| format!("{g:.2}"))
                            .unwrap_or_else(|| "-".to_string()),
                        started.elapsed().as_millis()
                    ),
                );
                return Ok(());
            }
            let dx = gain.turn_dx(diff, dpi);
            total_dx = total_dx.saturating_add(dx);
            host.on_log(
                LogLevel::Debug,
                format!(
                    "[转头] try={attempt}/{max_tries} cam={camera_angle:.1}° (conf={camera_confidence:.2}) target={target_angle:.1}° diff={diff:+.1}° dx={dx} dpi={dpi:.2} gain={}",
                    gain.unit_px_per_deg()
                        .map(|g| format!("{g:.2}"))
                        .unwrap_or_else(|| "-".to_string()),
                ),
            );
            if dx != 0 {
                host.mouse_move_rel(dx, 0);
                prev_move = Some((dx, camera_angle));
                // Wait past the observed end-to-end game render + WGC latency (~120ms) so the
                // next sample sees the settled post-turn angle instead of mid-turn frames.
                host.sleep_ms(120);
            } else {
                host.sleep_ms(12);
            }
        }
        store_turn_gain_estimator(&gain);
        host.on_log(
            LogLevel::Debug,
            format!(
                "[转头] 超时 tries={max_tries} missed={missed} last_cam={last_cam:?} last_conf={last_conf:?} target={target_angle:.1}° last_diff={last_diff:?} total_dx={total_dx} dpi={dpi:.2} gain={} 耗时={}ms",
                gain.unit_px_per_deg()
                    .map(|g| format!("{g:.2}"))
                    .unwrap_or_else(|| "-".to_string()),
                started.elapsed().as_millis()
            ),
        );
        Err(match last_diff {
            Some(diff) => format!("转向失败: 目标 {target_angle:.1}°，最后偏差 {diff:.1}°"),
            None => "转向失败: 未能获取小地图朝向".to_string(),
        })
    }

    fn release_move_keys<H: PathingHost + ?Sized>(host: &mut H, sprint_held: bool) {
        host.key_up(VK_W);
        if sprint_held {
            host.mouse_right_up();
            host.key_up(VK_LSHIFT);
        }
    }

    pub(super) fn move_to<H: PathingHost + ?Sized>(
        host: &mut H,
        item: &PlannedWaypoint,
        total: usize,
        in_trap: &mut usize,
    ) -> Result<(), String> {
        let wp = &item.waypoint;
        let idx1 = item.index + 1;
        let mut initial_opt = None;
        for attempt in 1..=6 {
            let obs = Self::locate_minimap_retry(host, None, 2)?
                .ok_or_else(|| format!("[{idx1}/{total}] 小地图初始定位失败"))?;
            let d = distance_2d(obs.game_x as f64, obs.game_y as f64, wp.x, wp.y);
            if d <= 250.0 || attempt == 6 {
                initial_opt = Some(obs);
                break;
            }
            host.on_log(
                LogLevel::Warn,
                format!(
                    "[{idx1}/{total}] 初始定位距目标过远 ({:.1},{:.1}) -> ({:.1},{:.1})={d:.1}，重置提示重试 #{attempt}",
                    obs.game_x, obs.game_y, wp.x, wp.y
                ),
            );
            host.reset_minimap_prev_pos();
            host.sleep_ms(120);
        }
        let initial = initial_opt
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
        if let Err(err) = Self::wait_until_rotated_to(host, init_angle, 5.0, 30) {
            if host.is_cancelled() || err == "已取消" {
                return Err(err);
            }
            host.on_log(LogLevel::Warn, format!("[{idx1}/{total}] {err}，继续移动"));
        }

        let dpi = host.dpi_scale();
        // 到达判定：公版 PathExecutor.cs:816 的 distance < 4 为 TeyvatMap 2048 块图像坐标（2× 世界坐标），
        // 折算到本项目的世界坐标为 2.0。
        let arrive_dist = 2.0;
        let start = Instant::now();
        let mut last_telemetry = Instant::now();
        let mut last_dash = Instant::now() - Duration::from_secs(3);
        let mut last_jump = Instant::now() - Duration::from_secs(2);
        let mut sprint_held = false;
        let mut miss_count = 0usize;
        let mut prev_not_too_far_pos = (initial.game_x, initial.game_y);
        let mut too_far_count = 0usize;
        // 公版 PathExecutor.cs:878 为 2048 块图像坐标 |dx|+|dy| < 3，折算世界坐标为 1.5。
        let mut stuck = StuckMonitor::new(Duration::from_secs(1), 1.5);
        stuck.reset();
        let mut angle_offset = 0.0f32;

        host.key_down(VK_W);

        loop {
            if host.is_cancelled() {
                Self::release_move_keys(host, sprint_held);
                return Err("已取消".to_string());
            }
            // 失焦软暂停：阻塞等切回，期间不发送任何输入；暂停后位移基准失效，重置脱困监测。
            match host.ensure_focus() {
                Ok(true) => stuck.reset(),
                Ok(false) => {}
                Err(err) => {
                    Self::release_move_keys(host, sprint_held);
                    return Err(err);
                }
            }
            // 每帧补按 W（对齐 C# PathExecutor.cs:801-804）：拾取/失焦/加载会清掉
            // 游戏侧的按住状态，不补按角色就会一直站到脱困超限。
            if !host.is_key_down(VK_W) {
                host.key_down(VK_W);
            }
            if start.elapsed() > Duration::from_secs(240) {
                Self::release_move_keys(host, sprint_held);
                return Err(format!("[{idx1}/{total}] 移动超时 (240s)"));
            }

            let obs_opt = match host.capture_minimap(None) {
                Ok(obs) => obs,
                Err(err) => {
                    Self::release_move_keys(host, sprint_held);
                    return Err(err);
                }
            };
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
                    Self::release_move_keys(host, sprint_held);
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
            // 对齐 C# PathExecutor.cs:822-866：公版 500 为 2048 块图像坐标（世界坐标 250.0）；
            // 单帧过远离群值重试最多 50 次，每 5 次告警，每 10 次重置到上次正常坐标并短暂等待淡入淡出。
            if dist > 250.0 {
                too_far_count += 1;
                if too_far_count > 50 {
                    Self::release_move_keys(host, sprint_held);
                    return Err(format!("[{idx1}/{total}] 距离异常过远 ({dist:.1})"));
                }
                if too_far_count.is_multiple_of(5) {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "[{idx1}/{total}] 距离过远（{:.1},{:.1}）->（{:.1},{:.1}）={dist:.1}，重试 #{too_far_count}",
                            obs.game_x, obs.game_y, wp.x, wp.y
                        ),
                    );
                }
                if too_far_count.is_multiple_of(10) {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "[{idx1}/{total}] 重置到上次正确识别的坐标 ({:.1},{:.1})",
                            prev_not_too_far_pos.0, prev_not_too_far_pos.1
                        ),
                    );
                    Self::release_move_keys(host, sprint_held);
                    sprint_held = false;
                    host.set_minimap_prev_pos(prev_not_too_far_pos.0, prev_not_too_far_pos.1);
                    host.sleep_ms(500);
                    host.key_down(VK_W);
                } else {
                    host.sleep_ms(50);
                }
                continue;
            } else {
                prev_not_too_far_pos = (obs.game_x, obs.game_y);
                too_far_count = 0;
            }

            // 非攀爬状态下才检测卡死脱困（对齐 C# PathExecutor.cs:869），同时检查实际运动状态
            // 以防在 walk/run/dash 点位上爬墙时误触发脱困按 X 掉墙。
            if wp.move_mode == "climb" || obs.motion == MotionStatus::Climb {
                stuck.reset();
            } else if stuck.observe((obs.game_x as f64, obs.game_y as f64)) {
                // 对齐 C# _inTrap：跨点位、跨段重试累计，不清零；第 3 次抛错走段重试。
                *in_trap += 1;
                if *in_trap > 2 {
                    Self::release_move_keys(host, sprint_held);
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
                stuck.reset();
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
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "[{idx1}/{total}] 触发原地转头 cam={:.1}° (conf={:.2}) target={target_angle:.1}° diff={diff:+.1}° offset={angle_offset:+.1}° dist={dist:.1} motion={:?}",
                        obs.camera_angle, obs.camera_confidence, obs.motion
                    ),
                );
                host.key_up(VK_W);
                if sprint_held {
                    host.mouse_right_up();
                    host.key_up(VK_LSHIFT);
                    sprint_held = false;
                }
                if let Err(err) = Self::wait_until_rotated_to(host, target_angle, 5.0, 20) {
                    if host.is_cancelled() || err == "已取消" {
                        Self::release_move_keys(host, sprint_held);
                        return Err(err);
                    }
                    host.on_log(LogLevel::Warn, format!("[{idx1}/{total}] {err}，继续移动"));
                }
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
                    // 公版 PathExecutor.cs:967 为 2048 块图像坐标 distance > 20，折算世界坐标 10.0。
                    let want = dist > 10.0 && obs.motion == MotionStatus::Normal;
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
                // 公版 PathExecutor.cs:1021 为 2048 块图像坐标 distance > 20，折算世界坐标 10.0。
                _ => {
                    if sprint_held {
                        host.mouse_right_up();
                        sprint_held = false;
                    }
                    if dist > 10.0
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

        Self::release_move_keys(host, sprint_held);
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
        // 到位阈值：公版 PathExecutor.cs:1104 的 distance < 2 为 TeyvatMap 2048 块图像坐标（2× 世界坐标），
        // 折算到本项目的世界坐标为 1.0。
        // climb 目标在横向 <1u 后仍继续续爬最多 5 步，直到离开攀爬态或爬满额外步数；
        // 途中调查提示出现时 auto-pick 触发器会自动拾取（C# 同款表现）。
        let arrive_close = 1.0;
        let mut arrived_climb_steps = 0usize;
        let mut best_dist = f64::INFINITY;
        let mut prev_dist: Option<f64> = None;
        let mut worse_steps = 0usize;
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
            if dist < best_dist {
                best_dist = dist;
            }
            if let Some(prev) = prev_dist {
                if dist > prev + 0.05 {
                    worse_steps += 1;
                } else {
                    worse_steps = 0;
                }
            }
            prev_dist = Some(dist);
            if dist < arrive_close {
                if climb_mode && arrived_climb_steps < 5 {
                    arrived_climb_steps += 1;
                    if obs.motion != MotionStatus::Climb {
                        host.on_log(LogLevel::Debug, "已到达路径点".to_string());
                        break;
                    }
                } else {
                    host.on_log(LogLevel::Debug, "已到达路径点".to_string());
                    break;
                }
            }
            if !climb_mode && dist < 1.8 && (worse_steps >= 2 || dist > best_dist + 0.6) {
                host.on_log(LogLevel::Debug, "已到达路径点".to_string());
                break;
            }
            if dist > 1.2 {
                let target_angle =
                    target_orientation_deg(obs.game_x as f64, obs.game_y as f64, target_x, target_y);
                // C# WaitUntilRotatedTo 失败会先清异常界面再试一次，最终不报错；
                // 对齐为：旋转失败不阻断精确接近，继续小碎步。
                let _ = Self::wait_until_rotated_to(host, target_angle, 4.0, 12);
            }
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
