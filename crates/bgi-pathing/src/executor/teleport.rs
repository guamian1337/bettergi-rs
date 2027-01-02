#[cfg(not(test))]
use std::collections::HashMap;
#[cfg(not(test))]
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use bgi_control::LogLevel;

/// 会话级右侧地区抽屉按钮坐标缓存（key = `(width, height, display_name)`）。
/// 实测跨账号 8 大国与子地图位置偏差 < 10px，命中时可跳过 129ms OCR。
#[cfg(not(test))]
fn drawer_coord_cache() -> &'static Mutex<HashMap<(u32, u32, String), (i32, i32)>> {
    static CACHE: OnceLock<Mutex<HashMap<(u32, u32, String), (i32, i32)>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn lookup_drawer_coord(width: u32, height: u32, display_name: &str) -> Option<(i32, i32)> {
    #[cfg(test)]
    {
        let _ = (width, height, display_name);
        return None;
    }
    #[cfg(not(test))]
    drawer_coord_cache()
        .lock()
        .ok()?
        .get(&(width, height, display_name.to_string()))
        .copied()
}

fn store_drawer_coord(width: u32, height: u32, display_name: &str, pos: (i32, i32)) {
    #[cfg(not(test))]
    if let Ok(mut guard) = drawer_coord_cache().lock() {
        guard.insert((width, height, display_name.to_string()), pos);
    }
    #[cfg(test)]
    let _ = (width, height, display_name, pos);
}

fn evict_drawer_coord(width: u32, height: u32, display_name: &str) {
    #[cfg(not(test))]
    if let Ok(mut guard) = drawer_coord_cache().lock() {
        guard.remove(&(width, height, display_name.to_string()));
    }
    #[cfg(test)]
    let _ = (width, height, display_name);
}

use crate::planner::{
    CountryAnchor, DragGainTracker, collect_bigmap_drag_candidates_affine,
    compute_bigmap_drag_to_target_avoiding_icons_affine, distance_2d, estimate_bigmap_zoom_level, evaluate_country_switch, is_bigmap_click_in_safe_zone,
    is_teyvat_map, normalize_region_ocr_text, predict_post_zoom_click, project_bigmap_click,
    recommended_bigmap_click_zoom, safe_zone_drag_target, should_switch_country,
    should_zoom_out_for_pan_linf, submap_switch_aliases,
};

use super::{
    BIGMAP_CLICK_MAX_ZOOM, BIGMAP_ZOOM_OUT_TARGET_ZOOM,
    BigMapObservation, PathingHost, VK_ESCAPE, VK_F, VK_M,
};

// 对齐 GeminiTeleport 的拖拽与停稳参数（1080p 基准）；
// 有了按住左键等停稳 + 余弦减速后，放宽步长至 75px 将长拖压回 ~16 步（省 ~100-130ms）。
const DRAG_STEP_DIVISOR_PX: f64 = 75.0;
const DRAG_PRE_HOLD_MS: u64 = 25;
const DRAG_STEP0_HOLD_MS: u64 = 35;
const DRAG_STEP_INTERVAL_MS: u64 = 12;
const DRAG_MIN_BRAKE_HOLD_MS: u64 = 100;
const DRAG_MOTION_WAIT_MS: u64 = 150;
const DRAG_STABLE_TIMEOUT_SHORT_MS: u64 = 280;
const DRAG_STABLE_TIMEOUT_LONG_MS: u64 = 350;
const DRAG_MIN_SETTLE_SHORT_MS: u64 = 30;
const DRAG_MIN_SETTLE_LONG_MS: u64 = 75;
const DRAG_MIN_SETTLE_HIGH_ZOOM_MS: u64 = 110;
const LONG_DRAG_THRESHOLD_PX: f64 = 950.0;

const SLIDER_OP_STEP_DELAY_MS: u64 = 25;
// 总耗时 45+40+3*10+40+20 = 175ms（不增加耗时）：
// 实测 p30576 中 5步+20ms hold 导致 58/190 (30.5%) 次刚好停在第 4/5 步 (0.80) 引发二次缩放；
// 改为 3 步 + 40ms hold（末步 y2 驻留达 50ms ≈ 3 帧），确保单次 100% 到位。
const SLIDER_PRE_PRESS_DELAY_MS: u64 = 45;
const SLIDER_POST_PRESS_DELAY_MS: u64 = 40;
const SLIDER_DRAG_STEPS: usize = 3;
const SLIDER_DRAG_STEP_INTERVAL_MS: u64 = 10;
const SLIDER_HOLD_BEFORE_UP_MS: u64 = 40;
const SLIDER_POST_UP_DELAY_MS: u64 = 20;
const SLIDER_POST_MOVE_SETTLE_MS: u64 = 15;
const SLIDER_MOTION_WAIT_MS: u64 = 200;
const SLIDER_MIN_SETTLE_SHORT_MS: u64 = 45;
const SLIDER_MIN_SETTLE_LONG_MS: u64 = 85;
const SLIDER_STABLE_TIMEOUT_SHORT_MS: u64 = 210;
const SLIDER_STABLE_TIMEOUT_LONG_MS: u64 = 300;
const LOW_CONTRAST_RANGE: u8 = 30;
/// 传送落地后的输入稳定缓冲（对齐 C# `HandleTeleportWaypoint` 的 `Delay(500)`，
/// 覆盖落地淡入与 200~700ms 输入锁定期，避免首键 W/M/转头被吞）。
const TELEPORT_LANDING_SETTLE_MS: u64 = 500;
/// 缩放已足够接近目标时直接早退的误差门限。
const ZOOM_ALREADY_CLOSE_EPS: f32 = 0.12;
/// 仅对极短单格缩放（`|target - cur| <= 0.35` 且非盲缩放）允许发 1 次 `mouse_wheel_zoom(±1)`。
const SINGLE_WHEEL_MAX_DELTA: f32 = 0.35;
/// 滑块缩放有效收敛判定：距目标误差 `<= 0.45` 或完成至少 50% 行程。
const ZOOM_CONVERGED_ERR_THRESHOLD: f32 = 0.45;
const ZOOM_CONVERGED_PROGRESS_RATIO: f32 = 0.50;
/// 大地图定位接受特征匹配的最小 RANSAC 内点数（与 `try_fast_features_stage` / SIFT 门槛对齐）。
const BIGMAP_MIN_INLIERS: usize = 8;
/// 大地图缩放后接受 SIFT 观测的最小 RANSAC 内点数。
const BIGMAP_ZOOM_MIN_INLIERS: usize = 7;

/// 判定一次缩放是否沿目标方向并达成足够收敛进度：
/// - 必须与 `target_zoom - start_zoom` 同向；
/// - 实际位移量不小于最小有效步长（防止微小噪声误判）；
/// - 距目标剩余误差 `<= 0.45` 或已完成 `>= 50%` 行程（防止贴边起点偏置 ±0.18 骗过小阈值）。
fn is_zoom_progress_sufficient(start_zoom: f32, after_zoom: f32, target_zoom: f32) -> bool {
    if !start_zoom.is_finite() || !after_zoom.is_finite() || !target_zoom.is_finite() {
        return false;
    }
    let requested = target_zoom - start_zoom;
    let requested_abs = requested.abs();
    if requested_abs < ZOOM_ALREADY_CLOSE_EPS {
        return true;
    }
    let moved = after_zoom - start_zoom;
    let min_effective_delta = (requested_abs * 0.25).clamp(0.08, 0.15);
    if moved * requested <= 0.0 || moved.abs() < min_effective_delta {
        return false;
    }
    let remaining = (target_zoom - after_zoom).abs();
    let progress = (requested_abs - remaining) / requested_abs;
    // 放大时若已过冲至更近且合法倍率（>=1.0），直接视为收敛，避免白花 ~400ms 反向超短补拖（如 1.86 -> 2.40）。
    let zoomed_in_past_target = requested < 0.0 && after_zoom <= target_zoom && after_zoom >= 1.0;
    zoomed_in_past_target
        || remaining <= ZOOM_CONVERGED_ERR_THRESHOLD
        || progress >= ZOOM_CONVERGED_PROGRESS_RATIO
}

/// RAII 保护：确保按住左键拖拽/滑块期间即使取消或出错也一定会释放左键。
struct LeftButtonGuard<'a, H: PathingHost + ?Sized> {
    host: &'a mut H,
    held: bool,
}

impl<'a, H: PathingHost + ?Sized> LeftButtonGuard<'a, H> {
    fn press(host: &'a mut H) -> Self {
        host.mouse_left_down();
        Self { host, held: true }
    }

    fn release(mut self) {
        if self.held {
            self.host.mouse_left_up();
            self.held = false;
        }
    }
}

impl<H: PathingHost + ?Sized> Drop for LeftButtonGuard<'_, H> {
    fn drop(&mut self) {
        if self.held {
            self.host.mouse_left_up();
            self.held = false;
        }
    }
}

/// 余弦单调减速步长权重（对齐 GeminiTeleport：`cos(i * π / (2 * steps))`）。
fn cosine_step_weights(steps: usize) -> Vec<f64> {
    let mut weights = Vec::with_capacity(steps);
    let mut sum = 0.0f64;
    for i in 0..steps {
        let w = ((i as f64) * std::f64::consts::FRAC_PI_2 / (steps as f64)).cos();
        weights.push(w);
        sum += w;
    }
    let inv = if sum > 1e-9 { 1.0 / sum } else { 1.0 / (steps.max(1) as f64) };
    for w in &mut weights {
        *w *= inv;
    }
    weights
}

/// 从 8×6=48 点网格提取 12 点标准子集（覆盖 x: 0.20..0.80, y: 0.22..0.78）。
fn sample_subset_12(samples: &[[u8; 3]]) -> [[u8; 3]; 12] {
    const IDXS: [usize; 12] = [0, 2, 5, 7, 16, 18, 21, 23, 40, 42, 45, 47];
    let mut out = [[0u8; 3]; 12];
    for (dst, &idx) in out.iter_mut().zip(IDXS.iter()) {
        *dst = samples[idx];
    }
    out
}

fn is_sample_range_within(samples: &[[u8; 3]], max_range: u8) -> bool {
    if samples.is_empty() {
        return false;
    }
    let (mut mn0, mut mn1, mut mn2) = (255u8, 255u8, 255u8);
    let (mut mx0, mut mx1, mut mx2) = (0u8, 0u8, 0u8);
    for s in samples {
        mn0 = mn0.min(s[0]);
        mx0 = mx0.max(s[0]);
        mn1 = mn1.min(s[1]);
        mx1 = mx1.max(s[1]);
        mn2 = mn2.min(s[2]);
        mx2 = mx2.max(s[2]);
    }
    mx0.saturating_sub(mn0) <= max_range
        && mx1.saturating_sub(mn1) <= max_range
        && mx2.saturating_sub(mn2) <= max_range
}

fn count_close_points(a: &[[u8; 3]], b: &[[u8; 3]], max_diff: i32) -> usize {
    a.iter()
        .zip(b.iter())
        .filter(|(p, q)| {
            (p[0] as i32 - q[0] as i32).abs() <= max_diff
                && (p[1] as i32 - q[1] as i32).abs() <= max_diff
                && (p[2] as i32 - q[2] as i32).abs() <= max_diff
        })
        .count()
}

fn did_canvas_move(before: &[[u8; 3]], after: &[[u8; 3]], low_contrast: bool) -> bool {
    if before.len() < 48 || after.len() < 48 {
        return false;
    }
    if low_contrast {
        count_close_points(before, after, 2) <= 36
    } else {
        count_close_points(&sample_subset_12(before), &sample_subset_12(after), 3) <= 9
    }
}

fn is_canvas_stable(prev: &[[u8; 3]], cur: &[[u8; 3]], low_contrast: bool, fuzzy: bool) -> bool {
    if prev.len() < 48 || cur.len() < 48 {
        return false;
    }
    if low_contrast {
        count_close_points(prev, cur, 2) >= 46
    } else if fuzzy {
        // 滑块缩放允许少量地名/图标渐显（12 点中至少 10 点一致）
        count_close_points(&sample_subset_12(prev), &sample_subset_12(cur), 3) >= 10
    } else {
        count_close_points(&sample_subset_12(prev), &sample_subset_12(cur), 2) == 12
    }
}

/// 等待画布开始运动（阶段 A）并在连续 2 帧采样一致且达到最小停稳时长后返回（阶段 B）。
/// 返回 `(settled, motion_detected, last_samples)`。
#[allow(clippy::too_many_arguments)]
fn wait_canvas_settle<H: PathingHost + ?Sized>(
    host: &mut H,
    sample_before: Option<&[[u8; 3]]>,
    initial_prev: Option<&[[u8; 3]]>,
    low_contrast: bool,
    expect_motion: bool,
    motion_wait_ms: u64,
    min_settle_ms: u64,
    stable_timeout_ms: u64,
    fuzzy_stable: bool,
) -> Result<(bool, bool, Option<Vec<[u8; 3]>>), String> {
    let mut prev: Option<Vec<[u8; 3]>> = initial_prev.map(|s| s.to_vec());
    let mut last_motion = Instant::now();
    let mut motion_detected = !expect_motion;

    // 阶段 A：确认画布真的开始运动，避免操作刚结束首帧未刷新就误判停稳。
    if expect_motion && let Some(before) = sample_before {
        motion_detected = false;
        let phase_a_start = Instant::now();
        while phase_a_start.elapsed().as_millis() as u64 <= motion_wait_ms {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Some(cur) = host.sample_bigmap_canvas()?
                && cur.len() >= 48
                && did_canvas_move(before, &cur, low_contrast)
            {
                last_motion = Instant::now();
                prev = Some(cur);
                motion_detected = true;
                break;
            }
            host.sleep_ms(15);
        }
        if !motion_detected {
            return Ok((false, false, prev));
        }
    }

    // 阶段 B：连续 2 帧采样一致且达到最小停稳时长。
    if prev.is_some() {
        host.sleep_ms(20);
    }
    let phase_b_start = Instant::now();
    let mut hits = 0u32;
    while phase_b_start.elapsed().as_millis() as u64 <= stable_timeout_ms {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        if let Some(cur) = host.sample_bigmap_canvas()?
            && cur.len() >= 48
        {
            if let Some(p) = &prev
                && is_canvas_stable(p, &cur, low_contrast, fuzzy_stable)
            {
                hits += 1;
                if hits >= 2 && last_motion.elapsed().as_millis() as u64 >= min_settle_ms {
                    return Ok((true, motion_detected, Some(cur)));
                }
            } else {
                hits = 0;
                last_motion = Instant::now();
            }
            prev = Some(cur);
        } else {
            hits = 0;
        }
        host.sleep_ms(20);
    }
    Ok((false, motion_detected, prev))
}

/// 按住左键执行余弦减速拖拽，并在按住刹车期间完成停稳采样、SIFT 定位与定位后漂移复检。
/// 彻底避免掉帧（如至冬 26~30fps）时提前松键引发的甩飞惯性。
#[allow(clippy::too_many_arguments)]
fn execute_held_bigmap_drag<H: PathingHost + ?Sized>(
    host: &mut H,
    x1: i32,
    y1: i32,
    x2: i32,
    y2: i32,
    est_zoom: f32,
    drag_dist: f64,
) -> Result<(Option<BigMapObservation>, bool), String> {
    let steps = ((drag_dist / DRAG_STEP_DIVISOR_PX).ceil() as usize).clamp(3, 40);
    let dx = (x2 - x1) as f64;
    let dy = (y2 - y1) as f64;
    let weights = cosine_step_weights(steps);

    host.mouse_move_client(x1, y1);
    host.sleep_ms(DRAG_PRE_HOLD_MS);

    let guard = LeftButtonGuard::press(host);
    guard.host.sleep_ms(DRAG_PRE_HOLD_MS);

    let sample_before = guard
        .host
        .sample_bigmap_canvas()?
        .filter(|s| s.len() >= 48);
    let low_contrast = sample_before
        .as_deref()
        .is_some_and(|s| is_sample_range_within(&sample_subset_12(s), LOW_CONTRAST_RANGE));
    let motion_unknown = low_contrast
        && sample_before
            .as_deref()
            .is_some_and(|s| is_sample_range_within(s, 2));

    let mut accum = 0.0f64;
    if drag_dist > 24.0 {
        // 小幅破冰位移跨帧触发原神拖拽状态，避免首步大跳变被输入采样吞掉。
        let ice = (12.0 / drag_dist).min(0.25);
        accum = ice;
        let ix = (x1 as f64 + dx * accum).round() as i32;
        let iy = (y1 as f64 + dy * accum).round() as i32;
        guard.host.mouse_move_client(ix, iy);
        guard.host.sleep_ms(DRAG_STEP_INTERVAL_MS);
    }
    let rem = 1.0 - accum;
    for (i, w) in weights.iter().enumerate() {
        if guard.host.is_cancelled() {
            return Err("已取消".to_string());
        }
        accum = if i + 1 == steps {
            1.0
        } else {
            accum + *w * rem
        };
        let sx = (x1 as f64 + dx * accum).round() as i32;
        let sy = (y1 as f64 + dy * accum).round() as i32;
        guard.host.mouse_move_client(sx, sy);
        if i == 0 {
            guard.host.sleep_ms(DRAG_STEP0_HOLD_MS);
        }
        guard.host.sleep_ms(DRAG_STEP_INTERVAL_MS);
    }

    let drag_end = Instant::now();
    let is_long_drag = drag_dist > LONG_DRAG_THRESHOLD_PX;
    let is_high_zoom = est_zoom >= DragGainTracker::HIGH_ZOOM_THRESHOLD;
    let min_settle_ms = if is_high_zoom {
        DRAG_MIN_SETTLE_HIGH_ZOOM_MS
    } else if is_long_drag {
        DRAG_MIN_SETTLE_LONG_MS
    } else {
        DRAG_MIN_SETTLE_SHORT_MS
    };
    let stable_timeout_ms = if is_long_drag || is_high_zoom {
        DRAG_STABLE_TIMEOUT_LONG_MS
    } else {
        DRAG_STABLE_TIMEOUT_SHORT_MS
    };

    let (settled, motion_detected, settled_samples) = wait_canvas_settle(
        guard.host,
        sample_before.as_deref(),
        None,
        low_contrast,
        !motion_unknown && (low_contrast || drag_dist > 120.0),
        DRAG_MOTION_WAIT_MS,
        min_settle_ms,
        stable_timeout_ms,
        false,
    )?;

    let no_motion = !motion_detected && !motion_unknown && sample_before.is_some();
    let mut obs = if no_motion {
        None
    } else {
        guard.host.capture_bigmap()?
    };

    // 定位后漂移复检：若 SIFT 期间画布仍在移动（典型至冬卡顿滑行），按住左键等彻底停稳后重定位。
    if !no_motion
        && let Some(ref settled_s) = settled_samples
        && let Some(after_s) = guard.host.sample_bigmap_canvas()?
        && after_s.len() >= 48
        && did_canvas_move(settled_s, &after_s, low_contrast)
    {
        guard.host.on_log(
            LogLevel::Debug,
            "TpTask: 定位期间画布仍在移动，继续按住左键等彻底停稳后重定位".to_string(),
        );
        let _ = wait_canvas_settle(
            guard.host,
            None,
            Some(&after_s),
            low_contrast,
            false,
            0,
            DRAG_MIN_SETTLE_SHORT_MS,
            stable_timeout_ms,
            false,
        )?;
        obs = guard.host.capture_bigmap()?;
    }

    // 补足最小刹车时长后再释放左键（确保未超过 DRAG_MIN_BRAKE_HOLD_MS 的快拖也能按死惯性）。
    let elapsed_ms = drag_end.elapsed().as_millis() as u64;
    if elapsed_ms < DRAG_MIN_BRAKE_HOLD_MS {
        guard.host.sleep_ms(DRAG_MIN_BRAKE_HOLD_MS - elapsed_ms);
    }
    let _ = settled;
    guard.release();
    Ok((obs, no_motion))
}

/// 1080p 实测左侧缩放滑块中心 X（菱形与 +/- 按钮均对齐 x=47.5，对齐截图实测）。
const SLIDER_X_1080: f32 = 47.5;
/// 1080p 左侧缩放轨道顶端 Y（zoom=1.0，对应茶包版 TpConfig.ZoomStartY = 468）。
const SLIDER_TOP_Y_1080: f32 = 468.0;
/// 1080p 左侧缩放轨道底端 Y（zoom=6.0，对应茶包版 TpConfig.ZoomEndY = 612）。
const SLIDER_BOTTOM_Y_1080: f32 = 612.0;

/// Maps a zoom level in `[1.0, 6.0]` to client coordinates on the left-edge,
/// vertically centered zoom slider (handles ultrawide/non-16:9 aspect ratios).
fn slider_client_pos(zoom: f32, width: u32, height: u32) -> (i32, i32) {
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let scale = (w / 1920.0).min(h / 1080.0);
    let t = ((zoom - 1.0) / 5.0).clamp(0.0, 1.0);
    let y1080 = SLIDER_TOP_Y_1080 + (SLIDER_BOTTOM_Y_1080 - SLIDER_TOP_Y_1080) * t;
    let x = (SLIDER_X_1080 * scale).round() as i32;
    let y = (h * 0.5 + (y1080 - 540.0) * scale).round() as i32;
    (x, y)
}

/// 计算左侧缩放滑块拖拽起止点：直接映射 `cur_zoom -> target_zoom` 到轨道坐标（不再做人为贴边偏移，
/// 避免 `zoom=6.0` 时把起点从实测菱形中心 `y=610` 偏到 `y=606` 导致抓空）。
fn slider_drag_endpoints(
    cur_zoom: f32,
    target_zoom: f32,
    width: u32,
    height: u32,
) -> ((i32, i32), (i32, i32)) {
    (
        slider_client_pos(cur_zoom, width, height),
        slider_client_pos(target_zoom, width, height),
    )
}

enum AreaSwitchOutcome {
    Switched(Option<BigMapObservation>),
    StillInWorld,
    NotFound,
}

/// 缩放操作返回结果：优先携带 SIFT 匹配观测；低纹理海域失配时携带直接读取的滑块缩放倍率，
/// 供调用方用相似变换精确计算目标点屏幕坐标（零 SIFT 依赖、杜绝误判漏抓）。
struct ZoomOutcome {
    obs: Option<BigMapObservation>,
    slider_zoom: Option<f32>,
}

/// 按严格以屏幕中心为不动点的相似变换缩放投影框（`span_after = span_before * to_zoom / from_zoom`）。
fn scale_bigmap_projection(
    proj: &crate::planner::BigMapProjection,
    from_zoom: f32,
    to_zoom: f32,
) -> Option<crate::planner::BigMapProjection> {
    if !from_zoom.is_finite() || !to_zoom.is_finite() || from_zoom <= 0.1 || to_zoom <= 0.1 {
        return None;
    }
    let ratio = to_zoom / from_zoom;
    let cx = (proj.game_tl_x + proj.game_br_x) * 0.5;
    let cy = (proj.game_tl_y + proj.game_br_y) * 0.5;
    let half_w = (proj.game_tl_x - proj.game_br_x) * 0.5 * ratio;
    let half_h = (proj.game_tl_y - proj.game_br_y) * 0.5 * ratio;
    Some(crate::planner::BigMapProjection {
        game_tl_x: cx + half_w,
        game_tl_y: cy + half_h,
        game_br_x: cx - half_w,
        game_br_y: cy - half_h,
        frame_width: proj.frame_width,
        frame_height: proj.frame_height,
    })
}

const BIGMAP_WRONG_ANCHOR_DIST_THRESHOLD: f64 = 45.0;
const BIGMAP_WRONG_ANCHOR_MAX_DIST: f64 = 260.0;

/// RAII 守卫：在传送开图与点选确认期间暂停实时触发器（如 AutoPick），防止满仓弹窗吞掉 M 键。
struct TeleportTriggerPauseGuard {
    _lease: Option<Box<dyn std::any::Any>>,
}

impl TeleportTriggerPauseGuard {
    fn acquire<H: PathingHost + ?Sized>(host: &mut H) -> Self {
        Self {
            _lease: host.pause_realtime_triggers(),
        }
    }
}

enum TeleportAttemptOutcome {
    Arrived,
    WrongAnchor {
        landed_x: f64,
        landed_y: f64,
        dist: f64,
    },
}

pub struct TpTask;

impl TpTask {
    /// 演练模式：完整执行开图/缩放/拖拽/吸附并点击目标点位，校验右侧「传送」面板出现后
    /// **不按 F 传送**，改按 ESC 关闭右侧详情栏（保持大地图打开以便连续测下一个点）。
    pub fn teleport_dry_run<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        let total_started = Instant::now();
        host.on_log(
            LogLevel::Info,
            format!("TpTask: [DryRun] 开始定位并校验 ({tp_x:.1}, {tp_y:.1})"),
        );
        host.focus_game_window();
        let (open_ms, nav_ms) = {
            let _pause_guard = TeleportTriggerPauseGuard::acquire(host);
            let open_started = Instant::now();
            let bigmap = Self::ensure_bigmap_open(host, tp_x, tp_y)?;
            let open_ms = open_started.elapsed().as_millis();

            let nav_started = Instant::now();
            if let Err(err) =
                Self::select_and_confirm_teleport_impl(host, bigmap, tp_x, tp_y, false, false)
            {
                host.key_tap(VK_ESCAPE, 40);
                host.sleep_ms(300);
                return Err(err);
            }
            let nav_ms = nav_started.elapsed().as_millis();
            (open_ms, nav_ms)
        };
        host.on_log(
            LogLevel::Info,
            format!(
                "TpTask: [DryRun] 校验通过，未传送 target=({tp_x:.1}, {tp_y:.1}) 耗时={}ms (开图={open_ms}ms 寻点确认={nav_ms}ms)",
                total_started.elapsed().as_millis()
            ),
        );
        Ok(())
    }

    pub fn teleport<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        let total_started = Instant::now();
        for attempt in 0..2 {
            let force_max_zoom = attempt > 0;
            match Self::teleport_once(host, tp_x, tp_y, force_max_zoom, total_started)? {
                TeleportAttemptOutcome::Arrived => return Ok(()),
                TeleportAttemptOutcome::WrongAnchor {
                    landed_x,
                    landed_y,
                    dist,
                } => {
                    if attempt == 0 {
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 检测到落点 ({landed_x:.1}, {landed_y:.1}) 偏离目标 ({tp_x:.1}, {tp_y:.1}) 达 {dist:.1}，疑似传错相邻锚点，将强制拉近至最大缩放 (zoom=1.0) 重传一次"
                            ),
                        );
                        continue;
                    }
                    return Err(format!(
                        "TpTask: 重传后落点 ({landed_x:.1}, {landed_y:.1}) 仍偏离目标 ({tp_x:.1}, {tp_y:.1}) 达 {dist:.1}，中止以防角色坠落"
                    ));
                }
            }
        }
        Err("TpTask: 传送重试耗尽".to_string())
    }

    fn teleport_once<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
        force_max_zoom: bool,
        total_started: Instant,
    ) -> Result<TeleportAttemptOutcome, String> {
        host.on_log(
            LogLevel::Info,
            format!(
                "TpTask: 开始传送至 ({tp_x:.1}, {tp_y:.1}){}",
                if force_max_zoom { " (强制最大放大纠偏)" } else { "" }
            ),
        );
        host.focus_game_window();

        let is_teyvat = is_teyvat_map(host.active_map_name());
        let target_meta = if is_teyvat {
            crate::tp_db::find_nearest_teyvat_tp_entry(tp_x, tp_y, 25.0).map(|(e, _)| e)
        } else {
            None
        };

        let (open_ms, nav_ms, arrive_x, arrive_y) = {
            // 开图与选点确认期间暂停实时触发器（AutoPick），避免满仓按 F 弹出「圣遗物背包空间不足」横幅吞掉 M 键。
            let _pause_guard = TeleportTriggerPauseGuard::acquire(host);

            let open_started = Instant::now();
            let bigmap = Self::ensure_bigmap_open(host, tp_x, tp_y)?;
            let open_ms = open_started.elapsed().as_millis();

            let nav_started = Instant::now();
            let (arrive_x, arrive_y) = match Self::select_and_confirm_teleport_ex(
                host,
                bigmap,
                tp_x,
                tp_y,
                force_max_zoom,
            ) {
                Ok(target) => target,
                Err(err) => {
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(300);
                    return Err(err);
                }
            };
            let nav_ms = nav_started.elapsed().as_millis();
            (open_ms, nav_ms, arrive_x, arrive_y)
        };

        // Wait briefly for the teleport transition/loading screen to begin so we do not
        // mistake the pre-teleport world or early fade frame for arrival.
        host.sleep_ms(900);
        host.reset_minimap_prev_pos();

        let started = Instant::now();
        let mut saw_loading = false;
        let mut in_world_streak = 0u32;
        let mut bigmap_verify_attempts = 0u32;
        let mut wrong_anchor_streak = 0u32;
        let mut last_wrong_pos: Option<(f64, f64)> = None;
        while started.elapsed() < Duration::from_secs(25) {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some(obs)) =
                host.capture_minimap_local_only((arrive_x as f32, arrive_y as f32))
            {
                let ox = obs.game_x as f64;
                let oy = obs.game_y as f64;
                let mut arrived_dist = distance_2d(ox, oy, arrive_x, arrive_y)
                    .min(distance_2d(ox, oy, tp_x, tp_y));
                if let Some(meta) = target_meta {
                    arrived_dist = arrived_dist
                        .min(distance_2d(ox, oy, meta.tran_x as f64, meta.tran_y as f64));
                }

                if obs.confidence >= 0.72 && arrived_dist <= BIGMAP_WRONG_ANCHOR_DIST_THRESHOLD {
                    if arrived_dist <= 35.0 {
                        host.set_minimap_prev_pos(obs.game_x, obs.game_y);
                    } else {
                        host.set_minimap_prev_pos(arrive_x as f32, arrive_y as f32);
                    }
                    // 对齐 C# HandleTeleportWaypoint 的 Delay(500)：小地图刚出现时游戏往往仍处于
                    // 落地淡入与 200~700ms 输入锁定尾声，留足 500ms 稳妥缓冲避免首键被吞。
                    host.sleep_ms(TELEPORT_LANDING_SETTLE_MS);
                    let load_ms = started.elapsed().as_millis();
                    let total_ms = total_started.elapsed().as_millis();
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 传送完成 pos=({:.1}, {:.1}) -> target=({arrive_x:.1}, {arrive_y:.1}) 耗时={total_ms}ms (开图={open_ms}ms 寻点确认={nav_ms}ms 加载={load_ms}ms)",
                            obs.game_x, obs.game_y
                        ),
                    );
                    return Ok(TeleportAttemptOutcome::Arrived);
                }

                // 若稳定命中 45~260u 外的坐标（如稻妻借景之馆误传悬崖锚点 dist=74.9、纳塔天蛇船误传高空锚点 dist=88.3）：
                // 连续 3 帧位置稳定且高置信度说明确实传错了相邻锚点，立即触发纠偏重传，绝不放行让角色跳崖摔死。
                if obs.confidence >= 0.78
                    && arrived_dist > BIGMAP_WRONG_ANCHOR_DIST_THRESHOLD
                    && arrived_dist <= BIGMAP_WRONG_ANCHOR_MAX_DIST
                {
                    let steady = last_wrong_pos
                        .is_some_and(|(px, py)| distance_2d(px, py, ox, oy) <= 8.0);
                    if steady {
                        wrong_anchor_streak += 1;
                    } else {
                        wrong_anchor_streak = 1;
                    }
                    last_wrong_pos = Some((ox, oy));
                    if wrong_anchor_streak >= 3 {
                        if !force_max_zoom {
                            host.set_minimap_prev_pos(obs.game_x, obs.game_y);
                            host.sleep_ms(400);
                            return Ok(TeleportAttemptOutcome::WrongAnchor {
                                landed_x: ox,
                                landed_y: oy,
                                dist: arrived_dist,
                            });
                        }
                        if arrived_dist <= 160.0 {
                            // 第二轮强制最大放大后仍落在此处（常见于路线坐标本身相对实际锚点写偏 >45u），放行并告警。
                            host.set_minimap_prev_pos(obs.game_x, obs.game_y);
                            host.sleep_ms(TELEPORT_LANDING_SETTLE_MS);
                            let load_ms = started.elapsed().as_millis();
                            let total_ms = total_started.elapsed().as_millis();
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 强放大重传后仍存在偏离 pos=({:.1}, {:.1}) -> target=({arrive_x:.1}, {arrive_y:.1}) dist={arrived_dist:.1}，按实际落点继续 耗时={total_ms}ms (开图={open_ms}ms 寻点确认={nav_ms}ms 加载={load_ms}ms)",
                                    obs.game_x, obs.game_y
                                ),
                            );
                            return Ok(TeleportAttemptOutcome::Arrived);
                        }
                    }
                } else {
                    wrong_anchor_streak = 0;
                    last_wrong_pos = None;
                }

                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 忽略加载期远距离匹配 pos=({:.1}, {:.1}) dist={arrived_dist:.1} conf={:.3}",
                        obs.game_x, obs.game_y, obs.confidence
                    ),
                );
                host.reset_minimap_prev_pos();
            }

            // 针对空之神殿等大面积空白/灰雾导致小地图 SIFT 特征稀疏的场景：
            // 检测到已离开加载屏并稳定回到大世界（派蒙菜单可见）后，用大地图 SIFT 兜底核实到达。
            if bigmap_verify_attempts < 2 {
                match host.detect_loading() {
                    Ok(true) => {
                        saw_loading = true;
                        in_world_streak = 0;
                    }
                    Ok(false) => {
                        in_world_streak = in_world_streak.saturating_add(1);
                    }
                    Err(_) => {}
                }
                let ready_for_bigmap = in_world_streak >= 6
                    && (saw_loading || started.elapsed() >= Duration::from_secs(7));
                if ready_for_bigmap {
                    bigmap_verify_attempts += 1;
                    in_world_streak = 0;
                    let (verified, _retried) = Self::open_bigmap_with_m_retry(host)?;
                    if verified.is_some() || !matches!(host.detect_loading(), Ok(false)) {
                        host.key_tap(VK_ESCAPE, 40);
                        host.sleep_ms(180);
                    }
                    if let Some(bm) = verified {
                        let cx = ((bm.projection.game_tl_x + bm.projection.game_br_x) * 0.5) as f64;
                        let cy = ((bm.projection.game_tl_y + bm.projection.game_br_y) * 0.5) as f64;
                        let dist = distance_2d(cx, cy, arrive_x, arrive_y);
                        if dist <= 320.0 {
                            let load_ms = started.elapsed().as_millis();
                            let total_ms = total_started.elapsed().as_millis();
                            host.on_log(
                                LogLevel::Info,
                                format!(
                                    "TpTask: 传送完成（小地图特征稀疏，已通过大地图核实）pos=({cx:.1}, {cy:.1}) -> target=({arrive_x:.1}, {arrive_y:.1}) dist={dist:.1} inliers={} 耗时={total_ms}ms (开图={open_ms}ms 寻点确认={nav_ms}ms 加载={load_ms}ms)",
                                    bm.inliers
                                ),
                            );
                            return Ok(TeleportAttemptOutcome::Arrived);
                        }
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 大地图兜底核实距离过远 pos=({cx:.1}, {cy:.1}) target=({arrive_x:.1}, {arrive_y:.1}) dist={dist:.1}，继续等待加载"
                            ),
                        );
                    } else {
                        host.on_log(
                            LogLevel::Warn,
                            "TpTask: 小地图未命中且大地图兜底核实失败，继续等待加载".to_string(),
                        );
                    }
                }
            }

            host.sleep_ms(120);
        }

        Err("TpTask: 等待传送加载回到大世界超时 (25s)".to_string())
    }

    fn closest_country_anchor(tp_x: f64, tp_y: f64) -> Option<&'static CountryAnchor> {
        crate::planner::TEYVAT_COUNTRY_ANCHORS
            .iter()
            .min_by(|a, b| {
                distance_2d(a.x, a.y, tp_x, tp_y)
                    .total_cmp(&distance_2d(b.x, b.y, tp_x, tp_y))
            })
    }

    /// 盲缩放恢复（当大地图 SIFT 尚未命中、`cur_zoom` 未知时）：
    /// 始终使用左侧滑块（不使用滚轮）；先直读左侧滑块 `◇` 质心确认当前倍率，若可读则从当前质心拖向
    /// `target_zoom`，否则从轨道中段稳妥拖至 `target_zoom`（或直接点击目标轨道位置）。
    fn capture_bigmap_after_blind_slider_zoom<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        target_zoom: f32,
        delay_ms: u64,
    ) -> Result<Option<BigMapObservation>, String> {
        let cur_zoom = host
            .read_bigmap_slider_zoom()?
            .unwrap_or(if target_zoom >= 4.0 { 2.5 } else { 5.2 });
        let out = Self::capture_bigmap_after_zoom_to_impl(
            host,
            frame_width,
            frame_height,
            cur_zoom,
            target_zoom,
            delay_ms,
            false,
        )?;
        Ok(out.obs)
    }

    /// 大地图缩放（极短 1 格允许单次 `mouse_wheel_zoom(±1)`，中大跨度使用左侧缩放滑块）：
    /// 滑块路径含 25ms 稳抓节奏、画布停稳检测、同向收敛校验、滑块质心直读闭环与漏抓补拖/轨道直点兜底。
    fn capture_bigmap_after_zoom_to<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        cur_zoom: f32,
        target_zoom: f32,
        delay_ms: u64,
    ) -> Result<Option<BigMapObservation>, String> {
        Ok(Self::capture_bigmap_after_zoom_to_ex(
            host,
            frame_width,
            frame_height,
            cur_zoom,
            target_zoom,
            delay_ms,
        )?
        .obs)
    }

    fn capture_bigmap_after_zoom_to_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        cur_zoom: f32,
        target_zoom: f32,
        delay_ms: u64,
    ) -> Result<ZoomOutcome, String> {
        Self::capture_bigmap_after_zoom_to_impl(
            host,
            frame_width,
            frame_height,
            cur_zoom,
            target_zoom,
            delay_ms,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn capture_bigmap_after_zoom_to_impl<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        cur_zoom: f32,
        target_zoom: f32,
        delay_ms: u64,
        allow_single_wheel: bool,
    ) -> Result<ZoomOutcome, String> {
        let requested = target_zoom - cur_zoom;
        if !requested.is_finite() || requested.abs() < ZOOM_ALREADY_CLOSE_EPS {
            return Ok(ZoomOutcome {
                obs: None,
                slider_zoom: cur_zoom.is_finite().then_some(cur_zoom),
            });
        }

        let cx = (frame_width.max(320) / 2) as i32;
        let cy = (frame_height.max(240) / 2) as i32;

        // 极短单格缩放允许用一次 ±1 滚轮（最多滚 1 下，绝不连滚多下）；中大跨度与盲缩放统一走左侧滑块。
        if allow_single_wheel && requested.abs() <= SINGLE_WHEEL_MAX_DELTA {
            let notch = if requested < 0.0 { 1 } else { -1 };
            host.on_log(
                LogLevel::Info,
                format!(
                    "TpTask: 极短缩放 {cur_zoom:.2} -> {target_zoom:.2}，单次滚轮 ({notch:+})"
                ),
            );
            host.mouse_move_client(cx, cy);
            host.sleep_ms(20);
            host.mouse_wheel_zoom(notch);
            host.sleep_ms(delay_ms);
            let after_opt = host
                .capture_bigmap()?
                .filter(|o| o.inliers >= BIGMAP_ZOOM_MIN_INLIERS);
            let slider_zoom = if after_opt.is_none() {
                host.read_bigmap_slider_zoom()?
            } else {
                None
            };
            return Ok(ZoomOutcome {
                obs: after_opt,
                slider_zoom,
            });
        }

        let max_attempts = if host.supports_held_drag() { 2 } else { 1 };
        let mut attempt_cur_zoom = cur_zoom;
        let mut last_obs: Option<BigMapObservation> = None;

        for attempt in 0..max_attempts {
            // 首轮也优先直读左侧滑块 ◇ 实时质心（18x164 小框 ~0.03ms），避免 SIFT 估算误差或刚缩放动画未稳导致抓空甩飞地图。
            if host.supports_held_drag()
                && let Ok(Some(z_live)) = host.read_bigmap_slider_zoom()
            {
                attempt_cur_zoom = z_live;
                if attempt > 0 && is_zoom_progress_sufficient(cur_zoom, attempt_cur_zoom, target_zoom) {
                    return Ok(ZoomOutcome {
                        obs: last_obs,
                        slider_zoom: Some(attempt_cur_zoom),
                    });
                }
            }
            let ((x1, y1), (x2, y2)) =
                slider_drag_endpoints(attempt_cur_zoom, target_zoom, frame_width, frame_height);
            host.on_log(
                LogLevel::Info,
                format!(
                    "TpTask: 滑块缩放 {attempt_cur_zoom:.2} -> {target_zoom:.2} ({x1},{y1})->({x2},{y2}){}",
                    if attempt > 0 { " (按实测质心补拖)" } else { "" }
                ),
            );
            let after_opt = if host.supports_held_drag() {
                let zoom_delta = (attempt_cur_zoom - target_zoom).abs();
                let sample_before = host.sample_bigmap_canvas()?.filter(|s| s.len() >= 48);
                let sample_is_flat = sample_before
                    .as_deref()
                    .is_some_and(|s| is_sample_range_within(&sample_subset_12(s), 10));

                host.mouse_move_client(x1, y1);
                host.sleep_ms(SLIDER_PRE_PRESS_DELAY_MS);
                {
                    let guard = LeftButtonGuard::press(host);
                    guard.host.sleep_ms(SLIDER_POST_PRESS_DELAY_MS);
                    for step in 1..=SLIDER_DRAG_STEPS {
                        let frac = step as f32 / SLIDER_DRAG_STEPS as f32;
                        let sy = (y1 as f32 + (y2 - y1) as f32 * frac).round() as i32;
                        guard.host.mouse_move_client(x2, sy);
                        guard.host.sleep_ms(SLIDER_DRAG_STEP_INTERVAL_MS);
                    }
                    guard.host.sleep_ms(SLIDER_HOLD_BEFORE_UP_MS);
                    guard.release();
                }
                host.sleep_ms(SLIDER_POST_UP_DELAY_MS);
                host.mouse_move_client(cx, cy);
                host.sleep_ms(SLIDER_POST_MOVE_SETTLE_MS);

                let is_large = zoom_delta >= 1.2;
                let _ = wait_canvas_settle(
                    host,
                    sample_before.as_deref(),
                    None,
                    false,
                    sample_before.is_some() && !sample_is_flat && zoom_delta >= 0.25,
                    SLIDER_MOTION_WAIT_MS,
                    if is_large {
                        SLIDER_MIN_SETTLE_LONG_MS
                    } else {
                        SLIDER_MIN_SETTLE_SHORT_MS
                    },
                    if is_large {
                        SLIDER_STABLE_TIMEOUT_LONG_MS
                    } else {
                        SLIDER_STABLE_TIMEOUT_SHORT_MS
                    },
                    true,
                )?;
                host.capture_bigmap()?
            } else {
                host.mouse_drag_client_raw(x1, y1, x2, y2, 6, SLIDER_OP_STEP_DELAY_MS, 25);
                host.sleep_ms(delay_ms);
                host.capture_bigmap()?
            }
            .filter(|o| o.inliers >= BIGMAP_ZOOM_MIN_INLIERS);

            // 实测 p32520：沙漠低纹理区域缩放到 2.45 后可能只有 7~11 个 RANSAC 内点，但投影误差仅 ~1px；
            // 统一过滤 inliers >= 7 后再校验同向且达成足够收敛进度，防止伪匹配污染或贴边偏置半途误判成功。
            if let Some(after) = after_opt {
                let after_zoom = estimate_bigmap_zoom_level(&after.projection);
                if is_zoom_progress_sufficient(cur_zoom, after_zoom, target_zoom) {
                    let err = after_zoom - target_zoom;
                    if err.abs() > 0.6 {
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 滑块缩放未达预期 {attempt_cur_zoom:.2} -> target={target_zoom:.2}, 实际={after_zoom:.2} (偏差={err:+.2}, ({x1},{y1})->({x2},{y2}))"
                            ),
                        );
                    }
                    return Ok(ZoomOutcome {
                        obs: Some(after),
                        slider_zoom: None,
                    });
                }
                attempt_cur_zoom = after_zoom;
                last_obs = Some(after);
            } else if let Some(z_slider) = host.read_bigmap_slider_zoom()? {
                // 低纹理海域缩放后 SIFT 返回 None（或内点 < 7 被过滤），直读左侧滑块 `◇` 像素质心确认是否收敛到位。
                if is_zoom_progress_sufficient(cur_zoom, z_slider, target_zoom) {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 滑块已到位 (质心 zoom≈{z_slider:.2}，目标 {target_zoom:.2})，跳过重试"
                        ),
                    );
                    return Ok(ZoomOutcome {
                        obs: None,
                        slider_zoom: Some(z_slider),
                    });
                }
                attempt_cur_zoom = z_slider;
            }
        }

        // 不再直点滑块轨道兜底（实测原神点击轨道空白处不会缩放，反而穿透地图弹出自定义标记面板）。
        let slider_zoom = if last_obs.is_none() {
            host.read_bigmap_slider_zoom()?
        } else {
            None
        };
        Ok(ZoomOutcome {
            obs: last_obs,
            slider_zoom,
        })
    }

    #[cfg(test)]
    fn select_and_confirm_teleport<H: PathingHost + ?Sized>(
        host: &mut H,
        bigmap: BigMapObservation,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(f64, f64), String> {
        Self::select_and_confirm_teleport_ex(host, bigmap, tp_x, tp_y, false)
    }

    fn select_and_confirm_teleport_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        bigmap: BigMapObservation,
        tp_x: f64,
        tp_y: f64,
        force_max_zoom: bool,
    ) -> Result<(f64, f64), String> {
        Self::select_and_confirm_teleport_impl(host, bigmap, tp_x, tp_y, force_max_zoom, true)
    }

    fn select_and_confirm_teleport_impl<H: PathingHost + ?Sized>(
        host: &mut H,
        mut bigmap: BigMapObservation,
        tp_x: f64,
        tp_y: f64,
        force_max_zoom: bool,
        confirm_teleport: bool,
    ) -> Result<(f64, f64), String> {
        let cur_x = ((bigmap.projection.game_tl_x + bigmap.projection.game_br_x) * 0.5) as f64;
        let cur_y = ((bigmap.projection.game_tl_y + bigmap.projection.game_br_y) * 0.5) as f64;
        let cur_zoom = estimate_bigmap_zoom_level(&bigmap.projection);
        let is_teyvat = is_teyvat_map(host.active_map_name());
        let target_meta = if is_teyvat {
            crate::tp_db::find_nearest_teyvat_tp_entry(tp_x, tp_y, 25.0).map(|(e, _)| e)
        } else {
            None
        };
        // 若路线给的是落地坐标 tranPosition（如纳塔 10112.8,-140.5 相对图标 10119.5,-133.4 偏移 ~10u），
        // 点击大地图时对齐官方图标正中心，拉近至 zoom=1.0 时避免 20+px 偏移误点旁边锚点。
        let (click_tp_x, click_tp_y) = match target_meta {
            Some(entry) if distance_2d(tp_x, tp_y, entry.x as f64, entry.y as f64) <= 25.0 => {
                (entry.x as f64, entry.y as f64)
            }
            _ => (tp_x, tp_y),
        };
        let target_click_zoom = if force_max_zoom {
            1.0
        } else {
            recommended_bigmap_click_zoom(click_tp_x, click_tp_y, is_teyvat)
        };
        let click_zoom_limit = if force_max_zoom {
            1.25
        } else if target_click_zoom < 3.0 {
            (target_click_zoom + 0.25).min(BIGMAP_CLICK_MAX_ZOOM)
        } else {
            BIGMAP_CLICK_MAX_ZOOM
        };
        let already_visible = project_bigmap_click(&bigmap.projection, click_tp_x, click_tp_y)
            .is_some_and(|(cx, cy)| {
                is_bigmap_click_in_safe_zone(
                    cx,
                    cy,
                    bigmap.projection.frame_width,
                    bigmap.projection.frame_height,
                )
            });
        if already_visible {
            host.on_log(
                LogLevel::Debug,
                format!(
                    "TpTask: 目标点 ({click_tp_x:.0}, {click_tp_y:.0}) 已在当前大地图安全区内，跳过切换地区"
                ),
            );
        } else if is_teyvat
            && let Some(est) =
                evaluate_country_switch(cur_x, cur_y, cur_zoom, click_tp_x, click_tp_y)
        {
            if est.should_switch {
                let anchor = est.anchor;
                let w = bigmap.projection.frame_width;
                let h = bigmap.projection.frame_height;
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 切地区更优 -> {} (直拖估算={:.0}ms, 切区含后续拖拽={:.0}ms, cur_zoom≈{cur_zoom:.2})",
                        anchor.name, est.stay_cost_ms, est.switch_cost_ms
                    ),
                );
                if let AreaSwitchOutcome::Switched(cached_bm) =
                    Self::switch_area_by_aliases_ex(host, anchor.name, anchor.aliases, w, h)?
                {
                    let initial_bm = match cached_bm {
                        Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => Some(bm),
                        _ => host.capture_bigmap()?,
                    };
                    bigmap = match initial_bm {
                        Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => bm,
                        _ => match Self::capture_bigmap_after_blind_slider_zoom(host, w, h, 4.5, 220)? {
                            Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => bm,
                            _ => match Self::capture_bigmap_after_blind_slider_zoom(host, w, h, 3.2, 220)? {
                                Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => bm,
                                _ => match Self::capture_bigmap_after_blind_slider_zoom(
                                    host,
                                    w,
                                    h,
                                    BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                                    260,
                                )? {
                                    Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => bm,
                                    _ => {
                                        return Err(format!(
                                            "切换地区 [{}] 后大地图 SIFT 定位失败，请检查 Teyvat 地图资源版本",
                                            anchor.name
                                        ));
                                    }
                                },
                            },
                        },
                    };
                }
            } else {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 原地拖拽更优，跳过切地区 [{}] (直拖估算={:.0}ms, 切区含后续拖拽={:.0}ms, cur_zoom≈{cur_zoom:.2})",
                        est.anchor.name, est.stay_cost_ms, est.switch_cost_ms
                    ),
                );
            }
        }

        let mut selected_click: Option<(f32, f32)> = None;
        let mut selected_zoom: f32 = estimate_bigmap_zoom_level(&bigmap.projection);
        let mut zoom_outs = 0usize;
        let mut zoom_ins = 0usize;
        let mut stall_count = 0usize;
        let mut last_center: Option<(f64, f64)> = None;
        let mut last_drag_start: Option<(f32, f32)> = None;
        let mut failed_drag_starts: Vec<(f32, f32)> = Vec::new();
        let mut recovery_reanchored = false;
        let mut gain_tracker = DragGainTracker::default();

        for step in 0..22 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            // 拖图/点击大地图前确认焦点：暂停期间不得拖动地图。
            host.ensure_focus()?;
            let Some((cx, cy)) = project_bigmap_click(&bigmap.projection, click_tp_x, click_tp_y)
            else {
                return Err("大地图投影无效".to_string());
            };
            let w = bigmap.projection.frame_width;
            let h = bigmap.projection.frame_height;
            let est_zoom = estimate_bigmap_zoom_level(&bigmap.projection);

            let mut force_zoom_safe_drag = false;
            let in_safe_zone = is_bigmap_click_in_safe_zone(cx, cy, w, h);
            if in_safe_zone {
                if est_zoom > click_zoom_limit && zoom_ins < 4 {
                    // 稀疏区直放至 3.2；密集区直接放至 target_click_zoom（1.0~2.4）。
                    // 不再尝试 target_click_zoom + 0.35 的中间倍率（它始终高于 click_zoom_limit=target+0.25，只会多做一次缩放）；
                    // 若目标偏离中心导致放大后会出界，直接走下方拖拽逻辑一步拖入安全框，再一次性缩放到位。
                    let candidates: Vec<f32> = if target_click_zoom >= 3.35 {
                        vec![3.4, 3.2]
                    } else if target_click_zoom >= 3.0 {
                        vec![3.2]
                    } else if force_max_zoom {
                        vec![1.0]
                    } else {
                        vec![target_click_zoom]
                    };
                    let target_zoom = candidates.iter().copied().find(|&tz| {
                        (est_zoom - tz).abs() >= ZOOM_ALREADY_CLOSE_EPS && {
                            let (px, py) = predict_post_zoom_click(cx, cy, w, h, est_zoom, tz);
                            is_bigmap_click_in_safe_zone(px, py, w, h)
                        }
                    });
                    if let Some(tz) = target_zoom {
                        host.on_log(
                            LogLevel::Info,
                            format!(
                                "TpTask: 当前大地图过小 (zoom≈{est_zoom:.2} > {click_zoom_limit:.2})，滑块缩放至 {tz:.2} 后点击"
                            ),
                        );
                        zoom_ins += 1;
                        last_center = None;
                        let outcome = Self::capture_bigmap_after_zoom_to_ex(
                            host,
                            w,
                            h,
                            est_zoom,
                            tz,
                            170,
                        )?;
                        match outcome.obs {
                            Some(bm) if bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS => {
                                bigmap = bm;
                                continue;
                            }
                            _ => {
                                if let Some(z_after) = outcome.slider_zoom
                                    && let Some(scaled) =
                                        scale_bigmap_projection(&bigmap.projection, est_zoom, z_after)
                                {
                                    if let Some((px, py)) =
                                        project_bigmap_click(&scaled, click_tp_x, click_tp_y)
                                        && z_after <= click_zoom_limit
                                        && is_bigmap_click_in_safe_zone(px, py, w, h)
                                    {
                                        // SIFT 失配的相似变换经 5~6x 放大后误差可达 ±45px（如 p27048 task=52 雪雾秘境偏 43px），
                                        // 必须先做宽窗模板吸附再点击，避免点空雪地进入无 UI 恢复死路。
                                        let (mut click_x, mut click_y) = (px, py);
                                        if let Ok(snap) = host.snap_bigmap_teleport_icon_wide(px, py)
                                            && let Some((sx, sy)) = snap.snapped_center
                                            && is_bigmap_click_in_safe_zone(sx as f32, sy as f32, w, h)
                                        {
                                            let d = ((sx as f32 - px).powi(2) + (sy as f32 - py).powi(2)).sqrt();
                                            if d >= 1.5 {
                                                host.on_log(
                                                    LogLevel::Info,
                                                    format!(
                                                        "TpTask: 相似变换宽窗图标吸附 ({px:.0}, {py:.0}) -> ({sx}, {sy}) (Δ={d:.1}px)"
                                                    ),
                                                );
                                            }
                                            click_x = sx as f32;
                                            click_y = sy as f32;
                                        }
                                        host.on_log(
                                            LogLevel::Info,
                                            format!(
                                                "TpTask: 滑块质心确认 zoom≈{z_after:.2}，SIFT 失配改用相似变换直点 ({click_x:.0}, {click_y:.0}) (第 {} 步)",
                                                step + 1
                                            ),
                                        );
                                        host.mouse_left_click_client(
                                            click_x.round() as i32,
                                            click_y.round() as i32,
                                        );
                                        selected_click = Some((click_x, click_y));
                                        selected_zoom = z_after;
                                        break;
                                    }
                                    bigmap = BigMapObservation {
                                        projection: scaled,
                                        inliers: bigmap.inliers,
                                    };
                                    continue;
                                }
                                zoom_ins = 4;
                                bigmap = match Self::capture_bigmap_after_blind_slider_zoom(
                                    host,
                                    w,
                                    h,
                                    BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                                    240,
                                )? {
                                    Some(bm) if bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS => bm,
                                    _ => {
                                        return Err("滑块放大后大地图 SIFT 定位失效".to_string());
                                    }
                                };
                                continue;
                            }
                        }
                    }
                    let (pred_x, pred_y) =
                        predict_post_zoom_click(cx, cy, w, h, est_zoom, target_click_zoom);
                    host.on_log(
                        LogLevel::Debug,
                        format!(
                            "TpTask: 目标 ({cx:.0}, {cy:.0}) 放大至 {target_click_zoom:.2} 后仍可能出界 ({pred_x:.0}, {pred_y:.0})，先向中心拖动"
                        ),
                    );
                } else {
                    let mut final_click_x = cx;
                    let mut final_click_y = cy;
                    if let Ok(snap) = host.snap_bigmap_teleport_icon(cx, cy) {
                        if snap.nearby_icon_count >= 2 && est_zoom > 1.05 && zoom_ins < 4 {
                            // 一步缩放到位：按实时检测到的最近图标屏距反算拉开至 56px 所需倍率，
                            // 间距过小（<24px）或未知时直接拉满 1.0。
                            let next_zoom = match snap.min_icon_dist_1080 {
                                Some(d) if d >= 24.0 => (est_zoom * (d / 56.0))
                                    .clamp(1.0, (est_zoom - 0.35).max(1.0)),
                                _ => 1.0,
                            };
                            let (px, py) = predict_post_zoom_click(cx, cy, w, h, est_zoom, next_zoom);
                            if (est_zoom - next_zoom).abs() >= ZOOM_ALREADY_CLOSE_EPS {
                                if is_bigmap_click_in_safe_zone(px, py, w, h) {
                                    host.on_log(
                                        LogLevel::Info,
                                        format!(
                                            "TpTask: 点击前检测到目标附近 {} 枚图标拥挤 (d_min={:?})，一步放大 {est_zoom:.2} -> {next_zoom:.2} 分离",
                                            snap.nearby_icon_count, snap.min_icon_dist_1080
                                        ),
                                    );
                                    zoom_ins += 1;
                                    last_center = None;
                                    let outcome = Self::capture_bigmap_after_zoom_to_ex(
                                        host,
                                        w,
                                        h,
                                        est_zoom,
                                        next_zoom,
                                        170,
                                    )?;
                                    if let Some(bm) = outcome.obs
                                        && bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                                    {
                                        bigmap = bm;
                                        continue;
                                    }
                                    if let Some(z_after) = outcome.slider_zoom
                                        && let Some(scaled) =
                                            scale_bigmap_projection(&bigmap.projection, est_zoom, z_after)
                                    {
                                        bigmap = BigMapObservation {
                                            projection: scaled,
                                            inliers: bigmap.inliers,
                                        };
                                        continue;
                                    }
                                } else {
                                    host.on_log(
                                        LogLevel::Info,
                                        format!(
                                            "TpTask: 目标附近 {} 枚图标拥挤且放大至 {next_zoom:.2} 后出界 ({px:.0},{py:.0})，先拖入 zoom=1.0 安全框",
                                            snap.nearby_icon_count
                                        ),
                                    );
                                    force_zoom_safe_drag = true;
                                }
                            }
                        }
                        if !force_zoom_safe_drag {
                            if let Some((sx, sy)) = snap.snapped_center
                                && is_bigmap_click_in_safe_zone(sx as f32, sy as f32, w, h)
                            {
                                let d = ((sx as f32 - cx).powi(2) + (sy as f32 - cy).powi(2)).sqrt();
                                if d >= 1.5 {
                                    host.on_log(
                                        LogLevel::Debug,
                                        format!(
                                            "TpTask: 图标模板吸附 ({cx:.0}, {cy:.0}) -> ({sx}, {sy}) (Δ={d:.1}px)"
                                        ),
                                    );
                                }
                                final_click_x = sx as f32;
                                final_click_y = sy as f32;
                            }
                        }
                    }
                    if !force_zoom_safe_drag {
                        host.on_log(
                            LogLevel::Info,
                            format!(
                                "TpTask: 目标点位于屏幕 ({final_click_x:.0}, {final_click_y:.0}, zoom≈{est_zoom:.2})，点击选中 (第 {} 步)",
                                step + 1
                            ),
                        );
                        host.mouse_left_click_client(
                            final_click_x.round() as i32,
                            final_click_y.round() as i32,
                        );
                        selected_click = Some((final_click_x, final_click_y));
                        selected_zoom = est_zoom;
                        break;
                    }
                }
            }

            let cur_x = ((bigmap.projection.game_tl_x + bigmap.projection.game_br_x) * 0.5) as f64;
            let cur_y = ((bigmap.projection.game_tl_y + bigmap.projection.game_br_y) * 0.5) as f64;
            let should_zoom_out_for_pan = !in_safe_zone
                && zoom_outs < 4
                && should_zoom_out_for_pan_linf(
                    click_tp_x - cur_x,
                    click_tp_y - cur_y,
                    est_zoom,
                    target_click_zoom,
                );
            if should_zoom_out_for_pan {
                let off_dist = ((cx - w as f32 * 0.5).powi(2) + (cy - h as f32 * 0.5).powi(2)).sqrt();
                zoom_outs += 1;
                last_center = None;
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: L∞ 最优判定滑块缩小更省时 ({off_dist:.0}px, zoom≈{est_zoom:.2} -> {BIGMAP_ZOOM_OUT_TARGET_ZOOM:.1}, {zoom_outs}/4)"
                    ),
                );
                let outcome = Self::capture_bigmap_after_zoom_to_ex(
                    host,
                    w,
                    h,
                    est_zoom,
                    BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                    170,
                )?;
                if let Some(bm) = outcome.obs
                    && bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                {
                    let after_zoom = estimate_bigmap_zoom_level(&bm.projection);
                    bigmap = bm;
                    if after_zoom <= est_zoom + 0.15 {
                        // 在近距视角（zoom < 2.5）下若直拉 5.9 失败，再允许降级试一次 4.5，避免卡在 1.2 盲拖飞进暗海。
                        let retry_target = if est_zoom < 2.5 && zoom_outs == 1 {
                            Some(4.5)
                        } else {
                            None
                        };
                        if let Some(mid_zoom) = retry_target {
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 滑块缩小未生效 (zoom≈{after_zoom:.2})，改试中间档 {mid_zoom:.1}"
                                ),
                            );
                            let mid_out = Self::capture_bigmap_after_zoom_to_ex(
                                host,
                                w,
                                h,
                                after_zoom,
                                mid_zoom,
                                190,
                            )?;
                            if let Some(mid_bm) = mid_out.obs
                                && mid_bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                            {
                                let mid_after = estimate_bigmap_zoom_level(&mid_bm.projection);
                                bigmap = mid_bm;
                                if mid_after > est_zoom + 0.15 {
                                    continue;
                                }
                            }
                        }
                        zoom_outs = 4;
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 滑块缩小未生效 (zoom≈{after_zoom:.2})，跳过剩余缩小重试"
                            ),
                        );
                    } else {
                        continue;
                    }
                } else if let Some(z_after) = outcome.slider_zoom
                    && let Some(scaled) =
                        scale_bigmap_projection(&bigmap.projection, est_zoom, z_after)
                {
                    bigmap = BigMapObservation {
                        projection: scaled,
                        inliers: bigmap.inliers,
                    };
                    if z_after <= est_zoom + 0.15 {
                        zoom_outs = 4;
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 滑块缩小未生效 (质心 zoom≈{z_after:.2})，跳过剩余缩小重试"
                            ),
                        );
                    } else {
                        continue;
                    }
                }
            }
            if let Some((px, py)) = last_center {
                let moved = distance_2d(px, py, cur_x, cur_y);
                if moved < 25.0 {
                    stall_count += 1;
                    if let Some(prev_start) = last_drag_start.take() {
                        failed_drag_starts.push(prev_start);
                    }
                    host.save_bigmap_debug_capture(
                        "bigmap_drag_stuck",
                        &format!(
                            "TpTask: 上次拖拽位移过小 ({moved:.1}) zoom≈{est_zoom:.2} prev_start={last_drag_start:?}"
                        ),
                    );
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 上次拖拽位移过小 ({moved:.1})，第 {stall_count} 次自动偏移拖拽区域（已避开 {} 个卡住起点）",
                            failed_drag_starts.len()
                        ),
                    );
                } else {
                    stall_count = 0;
                    failed_drag_starts.clear();
                }
            }
            last_center = Some((cur_x, cur_y));

            // 优先纵向错开 y=540 水平中线（p30416 中 y=540 失败率 38% vs 其他 6%）。
            let stall_offset = if stall_count > 0 {
                let offsets: &[(f32, f32)] = &[
                    (0.0, 140.0),
                    (0.0, -140.0),
                    (180.0, 120.0),
                    (-180.0, -120.0),
                    (180.0, 0.0),
                    (-180.0, 0.0),
                ];
                offsets[(stall_count - 1) % offsets.len()]
            } else {
                (0.0, 0.0)
            };
            let slope = gain_tracker.slope_for_zoom(est_zoom);
            let scale_ui = (w as f32 / 1920.0).min(h as f32 / 1080.0).max(0.25);
            // 要拖时优先一步拖入最坏倍率 zoom=1.0 安全框（保证后续就算拉满 1.0 也不补拖）；
            // 仅当目标极远、硬拉进 1.0 框会超出单拖上限而 target_click_zoom 单拖可达时才退回。
            let (goal_x, goal_y) = if est_zoom > 1.05 {
                let g_max = safe_zone_drag_target(cx, cy, w, h, est_zoom, 1.0);
                if force_zoom_safe_drag || target_click_zoom <= 1.05 {
                    g_max
                } else {
                    let g_rec = safe_zone_drag_target(cx, cy, w, h, est_zoom, target_click_zoom);
                    let max_sx = 1450.0 * scale_ui;
                    let max_sy = 780.0 * scale_ui;
                    let max_fits = (g_max.0 - cx).abs() <= max_sx && (g_max.1 - cy).abs() <= max_sy;
                    let rec_fits = (g_rec.0 - cx).abs() <= max_sx && (g_rec.1 - cy).abs() <= max_sy;
                    if !max_fits && rec_fits {
                        g_rec
                    } else {
                        g_max
                    }
                }
            } else {
                safe_zone_drag_target(cx, cy, w, h, est_zoom, est_zoom)
            };
            let candidates = collect_bigmap_drag_candidates_affine(
                cx,
                cy,
                goal_x,
                goal_y,
                &bigmap.projection,
                is_teyvat,
                stall_offset,
                &failed_drag_starts,
                slope,
                DragGainTracker::DEADZONE_PX,
                16,
            );
            let picked_idx = if is_teyvat && candidates.len() > 1 {
                let pts: Vec<(i32, i32)> = candidates.iter().map(|c| (c.x1, c.y1)).collect();
                host.find_first_clean_bigmap_point(&bigmap.projection, &pts)
                    .unwrap_or(0)
            } else {
                0
            };
            let drag = candidates[picked_idx.min(candidates.len() - 1)];
            let (x1, y1, x2, y2) = (drag.x1, drag.y1, drag.x2, drag.y2);
            last_drag_start = Some((x1 as f32, y1 as f32));
            if picked_idx > 0 {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 底图残差检测到 {} 个候选中前 {picked_idx} 个起点疑似被图标/文字遮挡，已切换至 ({x1},{y1})",
                        candidates.len()
                    ),
                );
            } else if drag.avoided_icon {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 拖动起点已避开地图图标 -> ({x1},{y1}) (距最近传送图标 {:.0}px)",
                        drag.min_icon_clearance_px
                    ),
                );
            }

            host.on_log(
                LogLevel::Info,
                format!(
                    "TpTask: 拖拽大地图 step={} zoom≈{est_zoom:.2} cur=({cur_x:.0},{cur_y:.0}) tp=({click_tp_x:.0},{click_tp_y:.0}) click=({cx:.0},{cy:.0}) drag=({x1},{y1})->({x2},{y2}) inliers={}",
                    step + 1,
                    bigmap.inliers
                ),
            );
            let drag_dist = (((x2 - x1) as f64).powi(2) + ((y2 - y1) as f64).powi(2)).sqrt();
            let before_zoom = est_zoom;
            let before_center = (cur_x, cur_y);
            let (drag_obs, no_motion) = if host.supports_held_drag() {
                execute_held_bigmap_drag(host, x1, y1, x2, y2, est_zoom, drag_dist)?
            } else {
                let drag_steps = ((drag_dist / 80.0).ceil() as u32).clamp(6, 16);
                host.mouse_drag_client_raw(x1, y1, x2, y2, drag_steps, 10, 80);
                host.sleep_ms(200);
                (host.capture_bigmap()?, false)
            };

            if no_motion {
                stall_count += 1;
                failed_drag_starts.push((x1 as f32, y1 as f32));
                last_center = None;
                let msg = format!(
                    "TpTask: 拖后画面无变化（采样未动），第 {stall_count} 次跳过识别并避开起点 ({x1},{y1}) -> ({x2},{y2}) zoom≈{est_zoom:.2}"
                );
                host.save_bigmap_debug_capture("bigmap_drag_nomotion", &msg);
                host.on_log(LogLevel::Warn, msg);
                continue;
            }

            bigmap = match drag_obs {
                Some(bm) if bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS => {
                    let after_zoom = estimate_bigmap_zoom_level(&bm.projection);
                    let after_x = ((bm.projection.game_tl_x + bm.projection.game_br_x) * 0.5) as f64;
                    let after_y = ((bm.projection.game_tl_y + bm.projection.game_br_y) * 0.5) as f64;
                    let span_x = (bm.projection.game_tl_x - bm.projection.game_br_x).abs() as f64;
                    if (after_zoom - before_zoom).abs() <= 0.25 && span_x > 10.0 {
                        let moved_px = distance_2d(before_center.0, before_center.1, after_x, after_y)
                            * (bm.projection.frame_width.max(1) as f64 / span_x);
                        let eff = moved_px / drag_dist.max(1.0);
                        // 闭环阻尼：覆盖 inliers>=7（修复 p4068 L240 inliers=7 漏判），
                        // 检测到异常过冲（eff > 1.25）时短暂等残余惯性归零。
                        if drag_dist >= 200.0 && eff > 1.25 {
                            let settle_ms = if eff > 2.5 { 400 } else { 220 };
                            last_center = None;
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 检测到拖拽惯性过冲 (eff={eff:.2}, inliers={}, zoom≈{before_zoom:.2})，等待 {settle_ms}ms 归零避免下次倒飞",
                                    bm.inliers
                                ),
                            );
                            host.sleep_ms(settle_ms);
                            if let Some(settled) = host.capture_bigmap()?
                                && settled.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                            {
                                settled
                            } else {
                                bm
                            }
                        } else if bm.inliers >= 12 {
                            if let Some(updated_slope) =
                                gain_tracker.observe_affine(before_zoom, drag_dist, moved_px)
                            {
                                host.on_log(
                                    LogLevel::Debug,
                                    format!(
                                        "TpTask: 更新仿射拖拽斜率 EMA (zoom≈{before_zoom:.2}, eff={eff:.3}, slope->{updated_slope:.3})"
                                    ),
                                );
                            }
                            bm
                        } else {
                            // 低内点（7..11）仅接受当前位置，不污染斜率 EMA；若仍在低纹理边缘继续正常迭代。
                            bm
                        }
                    } else {
                        bm
                    }
                }
                _ => {
                    last_center = None;
                    host.sleep_ms(250);
                    if let Some(bm) = host.capture_bigmap()?
                        && bm.inliers >= BIGMAP_MIN_INLIERS
                    {
                        bm
                    } else if let Some(bm) = Self::capture_bigmap_after_blind_slider_zoom(
                        host,
                        w,
                        h,
                        BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                        260,
                    )?
                        && bm.inliers >= BIGMAP_MIN_INLIERS
                    {
                        bm
                    } else if let Some(bm) = Self::capture_bigmap_after_blind_slider_zoom(
                        host,
                        w,
                        h,
                        4.5,
                        260,
                    )?
                        && bm.inliers >= BIGMAP_MIN_INLIERS
                    {
                        bm
                    } else if is_teyvat && !recovery_reanchored {
                        recovery_reanchored = true;
                        let target_anchor = Self::closest_country_anchor(click_tp_x, click_tp_y)
                            .or_else(|| should_switch_country(None, click_tp_x, click_tp_y));
                        if let Some(anchor) = target_anchor
                            && let AreaSwitchOutcome::Switched(cached_bm) =
                                Self::switch_area_by_aliases_ex(
                                    host,
                                    anchor.name,
                                    anchor.aliases,
                                    w,
                                    h,
                                )?
                        {
                            // 重切地区后允许重新缩小视野，避免在低缩放下再次拖入空白海域。
                            zoom_outs = 0;
                            failed_drag_starts.clear();
                            last_drag_start = None;
                            let initial_bm = match cached_bm {
                                Some(bm) if bm.inliers >= BIGMAP_MIN_INLIERS => Some(bm),
                                _ => {
                                    host.sleep_ms(300);
                                    host.capture_bigmap()?
                                }
                            };
                            if let Some(bm) = initial_bm
                                && bm.inliers >= BIGMAP_MIN_INLIERS
                            {
                                // 重切地区后若仍处于较近缩放，先用滑块拉远视野避免再次拖入空白海域。
                                let rz = estimate_bigmap_zoom_level(&bm.projection);
                                if rz < 3.8
                                    && let Some(zoomed) = Self::capture_bigmap_after_zoom_to(
                                        host,
                                        w,
                                        h,
                                        rz,
                                        BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                                        170,
                                    )?
                                    && zoomed.inliers >= BIGMAP_MIN_INLIERS
                                {
                                    zoomed
                                } else {
                                    bm
                                }
                            } else if let Some(bm) = Self::capture_bigmap_after_blind_slider_zoom(
                                host,
                                w,
                                h,
                                BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                                260,
                            )?
                                && bm.inliers >= BIGMAP_MIN_INLIERS
                            {
                                bm
                            } else {
                                return Err("拖拽大地图后 SIFT 定位失效（重切地区后仍失败）".to_string());
                            }
                        } else {
                            return Err("拖拽大地图后 SIFT 定位失效".to_string());
                        }
                    } else {
                        return Err("拖拽大地图后 SIFT 定位失效".to_string());
                    }
                }
            };
        }

        let Some((click_x, click_y)) = selected_click else {
            return Err(format!("拖拽超过上限仍未接近传送点 ({tp_x:.1}, {tp_y:.1})"));
        };

        let first_outcome = Self::wait_and_confirm_teleport_panel_impl(
            host,
            target_meta,
            selected_zoom > 1.25,
            confirm_teleport,
        )?;
        if first_outcome == ConfirmPanelOutcome::Confirmed {
            return Ok((click_tp_x, click_tp_y));
        }
        if first_outcome == ConfirmPanelOutcome::NonTeleportable {
            host.key_tap(VK_ESCAPE, 40);
            return Err("TpTask: 目标点位未解锁，无法传送".to_string());
        }

        // 统一的重试状态机：
        // 1. 恢复完整大地图 UI（闭环等待 AddPinPopup/重叠列表 关闭；若陷入无面板半选中态，点空白解除而非调用 ensure_bigmap_open 误切地区）。
        // 2. 优先级：重叠歧义强制拉近至 zoom=1.0 -> 切回地表图层 -> 按需吸附最近官方锚点 -> 轻微放大 (+3) 重试一次 -> 退出。
        // 3. 唯一点击出口严格受 `is_bigmap_click_in_safe_zone` 守卫，从结构上杜绝屏幕外盲点。
        let w = bigmap.projection.frame_width;
        let h = bigmap.projection.frame_height;
        let mut current_bm: BigMapObservation;
        let mut effective_tp = (click_tp_x, click_tp_y);
        let mut last_outcome = first_outcome;
        let mut last_click = (click_x, click_y);
        let mut switched_to_ground = false;
        let mut snapped_nearest = false;
        let mut tried_zoom_in = false;
        let mut tried_disambiguate_zoom = false;
        let mut consecutive_add_pin = usize::from(first_outcome == ConfirmPanelOutcome::AddPinPopup);

        for _retry in 0..4 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let need_esc = matches!(
                last_outcome,
                ConfirmPanelOutcome::AddPinPopup | ConfirmPanelOutcome::AmbiguousOverlap
            );
            if last_outcome == ConfirmPanelOutcome::AddPinPopup {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 点击 ({:.0}, {:.0}) 误触空地弹出标记面板，关闭面板并恢复大地图 UI",
                        last_click.0, last_click.1
                    ),
                );
                host.key_tap(VK_ESCAPE, 40);
            } else if last_outcome == ConfirmPanelOutcome::AmbiguousOverlap {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 点击 ({:.0}, {:.0}) 弹出多锚点重叠列表，关闭列表并拉近放大精准分离",
                        last_click.0, last_click.1
                    ),
                );
                host.key_tap(VK_ESCAPE, 40);
            } else {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 点击 ({:.0}, {:.0}) 未识别到传送确认按钮，检查分层与兜底重试",
                        last_click.0, last_click.1
                    ),
                );
            }

            if let Some(bm) = Self::recover_clean_bigmap(host, w, h, need_esc)? {
                current_bm = bm;
            } else {
                host.key_tap(VK_ESCAPE, 40);
                return Err("TpTask: 大地图 UI 未恢复，中止重试避免误切地区".to_string());
            }

            if last_outcome == ConfirmPanelOutcome::AmbiguousOverlap && !tried_disambiguate_zoom {
                tried_disambiguate_zoom = true;
                // 若目标偏离屏幕中心，先拖近中心确保放到 zoom=1.0 后仍在安全区内
                let cur_z = estimate_bigmap_zoom_level(&current_bm.projection);
                if let Some((px, py)) =
                    project_bigmap_click(&current_bm.projection, effective_tp.0, effective_tp.1)
                {
                    let (pred_x, pred_y) = predict_post_zoom_click(px, py, w, h, cur_z, 1.0);
                    if !is_bigmap_click_in_safe_zone(pred_x, pred_y, w, h) {
                        let (goal_x, goal_y) =
                            safe_zone_drag_target(px, py, w, h, cur_z, 1.0);
                        let drag = compute_bigmap_drag_to_target_avoiding_icons_affine(
                            px,
                            py,
                            goal_x,
                            goal_y,
                            &current_bm.projection,
                            is_teyvat,
                            (0.0, 0.0),
                            &[],
                            gain_tracker.slope_for_zoom(cur_z),
                            DragGainTracker::DEADZONE_PX,
                        );
                        let dist = (((drag.x2 - drag.x1) as f64).powi(2)
                            + ((drag.y2 - drag.y1) as f64).powi(2))
                        .sqrt();
                        if host.supports_held_drag() {
                            if let Ok((Some(bm), false)) = execute_held_bigmap_drag(
                                host, drag.x1, drag.y1, drag.x2, drag.y2, cur_z, dist,
                            ) && bm.inliers >= 7
                            {
                                current_bm = bm;
                            }
                        } else {
                            host.mouse_drag_client_raw(
                                drag.x1, drag.y1, drag.x2, drag.y2, 8, 10, 80,
                            );
                            host.sleep_ms(200);
                            if let Some(bm) = host.capture_bigmap()?
                                && bm.inliers >= 7
                            {
                                current_bm = bm;
                            }
                        }
                    }
                }
                let zoom_now = estimate_bigmap_zoom_level(&current_bm.projection);
                if zoom_now > 1.25 {
                    let outcome = Self::capture_bigmap_after_zoom_to_ex(
                        host, w, h, zoom_now, 1.0, 170,
                    )?;
                    if let Some(bm) = outcome.obs
                        && bm.inliers >= 7
                    {
                        current_bm = bm;
                    } else if let Some(z_after) = outcome.slider_zoom
                        && let Some(scaled) =
                            scale_bigmap_projection(&current_bm.projection, zoom_now, z_after)
                    {
                        current_bm = BigMapObservation {
                            projection: scaled,
                            inliers: current_bm.inliers,
                        };
                    }
                }
            } else if !switched_to_ground && Self::switch_to_ground_map_layer_if_needed(host)? {
                switched_to_ground = true;
                consecutive_add_pin = 0;
                host.on_log(
                    LogLevel::Info,
                    "TpTask: 已从地下/分层视图切回地表图层，重新定位目标锚点".to_string(),
                );
                host.sleep_ms(280);
                if let Some(bm) = host.capture_bigmap()?
                    && bm.inliers >= 12
                {
                    current_bm = bm;
                }
            } else if !snapped_nearest
                && is_teyvat
                && let Some((nx, ny, dist)) =
                    crate::tp_db::nearest_teyvat_tp_point(tp_x, tp_y, 250.0)
                && dist > 4.0
            {
                effective_tp = (nx, ny);
                snapped_nearest = true;
                consecutive_add_pin = 0;
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 原坐标 ({tp_x:.1}, {tp_y:.1}) 未命中传送面板，兜底吸附最近官方锚点 ({nx:.1}, {ny:.1}) (dist={dist:.1})"
                    ),
                );
            } else if consecutive_add_pin >= 2 {
                host.key_tap(VK_ESCAPE, 40);
                return Err(
                    "TpTask: 连续两次点击均弹出标记面板（目标点位可能未解锁或在迷雾中）".to_string(),
                );
            } else if !tried_zoom_in {
                tried_zoom_in = true;
                let mut zoom_now = estimate_bigmap_zoom_level(&current_bm.projection);
                let target_z = (zoom_now - 0.6).clamp(1.0, 5.5);
                // 放大前校验目标不会飞出安全区（修复 p27096 task=38: (360,564) 盲放 1.96->1.36 甩到左滑块后 (119,574)）。
                if let Some((cx_pre, cy_pre)) =
                    project_bigmap_click(&current_bm.projection, effective_tp.0, effective_tp.1)
                {
                    let (px_pre, py_pre) =
                        predict_post_zoom_click(cx_pre, cy_pre, w, h, zoom_now, target_z);
                    if !is_bigmap_click_in_safe_zone(px_pre, py_pre, w, h) {
                        let (gx, gy) =
                            safe_zone_drag_target(cx_pre, cy_pre, w, h, zoom_now, target_z);
                        let drag = compute_bigmap_drag_to_target_avoiding_icons_affine(
                            cx_pre,
                            cy_pre,
                            gx,
                            gy,
                            &current_bm.projection,
                            is_teyvat,
                            (0.0, 0.0),
                            &[],
                            gain_tracker.slope_for_zoom(zoom_now),
                            DragGainTracker::DEADZONE_PX,
                        );
                        let dist = (((drag.x2 - drag.x1) as f64).powi(2)
                            + ((drag.y2 - drag.y1) as f64).powi(2))
                        .sqrt();
                        host.on_log(
                            LogLevel::Info,
                            format!(
                                "TpTask: 重试放大 ({zoom_now:.2}->{target_z:.2}) 前目标将出界 ({px_pre:.0},{py_pre:.0})，先拖入安全框"
                            ),
                        );
                        if host.supports_held_drag() {
                            if let Ok((Some(bm), false)) = execute_held_bigmap_drag(
                                host, drag.x1, drag.y1, drag.x2, drag.y2, zoom_now, dist,
                            ) && bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                            {
                                current_bm = bm;
                            }
                        } else {
                            host.mouse_drag_client_raw(
                                drag.x1, drag.y1, drag.x2, drag.y2, 8, 10, 80,
                            );
                            host.sleep_ms(200);
                            if let Some(bm) = host.capture_bigmap()?
                                && bm.inliers >= BIGMAP_ZOOM_MIN_INLIERS
                            {
                                current_bm = bm;
                            }
                        }
                        zoom_now = estimate_bigmap_zoom_level(&current_bm.projection);
                    }
                }
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 重试点击仍未命中传送面板，尝试通过左侧滑块放大 ({zoom_now:.2} -> {target_z:.2}) 后重新定位点击"
                    ),
                );
                let Some(bm) =
                    Self::capture_bigmap_after_zoom_to(host, w, h, zoom_now, target_z, 240)?
                else {
                    break;
                };
                if bm.inliers < BIGMAP_MIN_INLIERS {
                    break;
                }
                current_bm = bm;
            } else {
                break;
            }

            let Some((rx, ry)) =
                project_bigmap_click(&current_bm.projection, effective_tp.0, effective_tp.1)
            else {
                break;
            };
            if !is_bigmap_click_in_safe_zone(
                rx,
                ry,
                current_bm.projection.frame_width,
                current_bm.projection.frame_height,
            ) {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 目标坐标 ({rx:.0}, {ry:.0}) 不在当前安全可视区内，跳过盲点并结束重试"
                    ),
                );
                break;
            }
            let retry_zoom = estimate_bigmap_zoom_level(&current_bm.projection);
            last_click = (rx, ry);
            host.mouse_left_click_client(rx.round() as i32, ry.round() as i32);
            last_outcome = Self::wait_and_confirm_teleport_panel_impl(
                host,
                target_meta,
                retry_zoom > 1.25 && !tried_disambiguate_zoom,
                confirm_teleport,
            )?;
            if last_outcome == ConfirmPanelOutcome::Confirmed {
                return Ok(effective_tp);
            }
            if last_outcome == ConfirmPanelOutcome::NonTeleportable {
                host.key_tap(VK_ESCAPE, 40);
                return Err("TpTask: 目标点位未解锁，无法传送".to_string());
            }
            if last_outcome == ConfirmPanelOutcome::AddPinPopup {
                consecutive_add_pin += 1;
            } else {
                consecutive_add_pin = 0;
            }
        }

        host.key_tap(VK_ESCAPE, 40);
        Err("TpTask: 点击地图点位后未识别到「传送」确认按钮".to_string())
    }

    /// 闭环恢复完整的大地图 UI（不调用 `ensure_bigmap_open`，避免在半残 UI 上误点右下角切走地区）。
    /// 若发现外围 UI 全消失（例如 `s_25_6` 半选中态），点一次地图空白处解除后再复检。
    fn recover_clean_bigmap<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        waited_after_esc: bool,
    ) -> Result<Option<BigMapObservation>, String> {
        let polls = if waited_after_esc { 8 } else { 3 };
        if waited_after_esc {
            host.sleep_ms(100);
        }
        for _ in 0..polls {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some(bm)) = host.probe_bigmap()
                && bm.inliers >= BIGMAP_MIN_INLIERS
            {
                return Ok(Some(bm));
            }
            host.sleep_ms(50);
        }
        // 外围 UI 可能因半选中态被隐藏，点一次居中偏左的空白处解除选中，绝不点击右下角地区按钮。
        let blank_x = (frame_width.max(320) as f32 * 0.45).round() as i32;
        let blank_y = (frame_height.max(240) as f32 * 0.50).round() as i32;
        host.on_log(
            LogLevel::Warn,
            format!("TpTask: 大地图 UI 未完整恢复，点击空白处 ({blank_x}, {blank_y}) 解除选中态"),
        );
        host.mouse_left_click_client(blank_x, blank_y);
        host.sleep_ms(160);
        for _ in 0..4 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some(bm)) = host.probe_bigmap()
                && bm.inliers >= BIGMAP_MIN_INLIERS
            {
                return Ok(Some(bm));
            }
            host.sleep_ms(50);
        }
        Ok(None)
    }

    fn switch_to_ground_map_layer_if_needed<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<bool, String> {
        let mut clicked_switch = false;
        let mut clicked_ground = false;

        for attempt in 0..10 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let buttons = host.detect_bigmap_layer_buttons()?;
            if let Some((gx, gy)) = buttons.to_ground {
                if !clicked_ground {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 检测到分层地图界面，点击切回地表图层 ({gx}, {gy})"),
                    );
                    host.mouse_left_click_client(gx, gy);
                    host.sleep_ms(260);
                    clicked_ground = true;
                    continue;
                }
                if buttons.underground_switch.is_none() && attempt >= 1 {
                    return Ok(true);
                }
            } else if let Some((sx, sy)) = buttons.underground_switch {
                if !clicked_switch {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 检测到分层地图开关 ({sx}, {sy})，点击展开图层列表"),
                    );
                    host.mouse_left_click_client(sx, sy);
                    host.sleep_ms(260);
                    clicked_switch = true;
                    continue;
                }
            } else {
                return Ok(clicked_ground || clicked_switch);
            }

            host.sleep_ms(140);
        }

        Ok(clicked_ground || clicked_switch)
    }

    /// 检测画面中央是否存在「圣遗物背包空间不足 / 背包空间不足」提示横幅。
    fn detect_bag_full_toast<H: PathingHost + ?Sized>(host: &mut H) -> bool {
        let Ok(hits) = host.capture_ocr_roi(0.26, 0.42, 0.74, 0.56) else {
            return false;
        };
        hits.iter().any(|h| {
            let norm = Self::normalize_teleport_ocr(&h.text);
            norm.contains("空间不足")
                || norm.contains("圣遗物背包")
                || norm.contains("背包已满")
                || norm.contains("清理出足够的空间")
                || norm.contains("inventoryisfull")
        })
    }

    /// 检测到圣遗物满仓提示横幅时等待其自然消散（最多 ~2.4s），避免连续补按 M 被横幅吞键。
    fn wait_bag_full_toast_clear<H: PathingHost + ?Sized>(host: &mut H) {
        host.on_log(
            LogLevel::Warn,
            "TpTask: 检测到「圣遗物背包空间不足」提示横幅阻断开图，等待横幅消散后补按 M（请及时分解或清理圣遗物）".to_string(),
        );
        for _ in 0..6 {
            if host.is_cancelled() {
                return;
            }
            host.sleep_ms(400);
            if !Self::detect_bag_full_toast(host) {
                host.sleep_ms(120);
                return;
            }
        }
    }

    /// 发送 `M` 打开大地图并以派蒙图标消失为闭环反馈：
    /// 实测 av1_1798393397：有效 `M` 按下后 132~165ms 派蒙必消失，495~561ms 大地图就绪；
    /// 刚传送落地 200~700ms 处于输入锁定期或圣遗物满仓提示横幅期间首下 `M` 会被吞且派蒙始终保持可见，此时及时退避补按。
    fn open_bigmap_with_m_retry<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<(Option<BigMapObservation>, bool), String> {
        let mut retried = false;
        let mut checked_bag_toast = false;
        host.key_tap(VK_M, 50);
        host.sleep_ms(200);
        for retry in 0..4 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if !matches!(host.detect_loading(), Ok(false)) {
                break;
            }
            retried = true;
            // 第 2 次补按仍在大世界 HUD 时检查是否被「圣遗物背包空间不足」提示横幅拦截，避免短间隔连拍白耗全部重试。
            if retry == 1 && !checked_bag_toast {
                checked_bag_toast = true;
                if Self::detect_bag_full_toast(host) {
                    Self::wait_bag_full_toast_clear(host);
                }
            }
            host.on_log(
                LogLevel::Warn,
                format!(
                    "TpTask: 检测到仍在大世界 HUD（M 可能在落地过渡期或满仓提示期间被吞），补按 M (第 {} 次)",
                    retry + 1
                ),
            );
            host.key_tap(VK_M, 50);
            host.sleep_ms(220);
        }
        // 已确认进入开图动画（或补按耗尽）：若仍在大世界先做 1 次快速 probe_bigmap 确认，避免派蒙误判漏检大地图。
        if matches!(host.detect_loading(), Ok(false)) {
            if let Ok(Some(bm)) = host.probe_bigmap()
                && bm.inliers >= BIGMAP_MIN_INLIERS
            {
                return Ok((Some(bm), retried));
            }
            return Ok((None, retried));
        }
        host.sleep_ms(300);
        let is_submap = !is_teyvat_map(host.active_map_name());
        let max_polls = if is_submap { 3 } else { 9 };
        for _poll in 0..max_polls {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some(bm)) = host.probe_bigmap()
                && bm.inliers >= BIGMAP_MIN_INLIERS
            {
                return Ok((Some(bm), retried));
            }
            host.sleep_ms(50);
        }
        Ok((None, retried))
    }

    fn ensure_bigmap_open<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<BigMapObservation, String> {
        let mut waited_post_open_fade = false;
        let mut tried_escape_other_ui = false;
        let mut tried_area_switch = false;
        let mut open_m_rounds = 0usize;
        for attempt in 0..8 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            host.ensure_focus()?;
            let bm_res = if attempt == 0 {
                host.probe_bigmap()
            } else {
                host.capture_bigmap()
            };
            let bigmap_already_open = matches!(bm_res, Ok(Some(_)));
            match bm_res {
                Ok(Some(bm)) if bm.inliers >= BIGMAP_MIN_INLIERS => {
                    let cx = (bm.projection.game_tl_x + bm.projection.game_br_x) * 0.5;
                    let cy = (bm.projection.game_tl_y + bm.projection.game_br_y) * 0.5;
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 大地图 SIFT 定位成功 (map={}, attempt={}, inliers={}, center=({cx:.1}, {cy:.1}))",
                            host.active_map_name(),
                            attempt + 1,
                            bm.inliers,
                        ),
                    );
                    return Ok(bm);
                }
                Ok(Some(bm)) => {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 第 {} 次大地图定位内点不足 (inliers={} < {BIGMAP_MIN_INLIERS})，检查分层图层或调整视图",
                            attempt + 1,
                            bm.inliers
                        ),
                    );
                }
                Ok(None) => {
                    host.on_log(
                        LogLevel::Debug,
                        format!(
                            "TpTask: 第 {} 次检测大地图未匹配 (map={})，尝试打开、切图或缩放地图",
                            attempt + 1,
                            host.active_map_name()
                        ),
                    );
                }
                Err(err) => return Err(format!("TpTask: 大地图识别出错: {err}")),
            }

            if Self::switch_to_ground_map_layer_if_needed(host)? {
                host.sleep_ms(320);
                continue;
            }

            // 仅在尚未处于大地图时才按 M 开图；若首检已通过大地图 UI 预检（仅内点偏低），绝不按 M 把地图关回大世界。
            if attempt == 0 && !bigmap_already_open {
                open_m_rounds += 1;
                let (opened, _retried) = Self::open_bigmap_with_m_retry(host)?;
                if let Some(bm) = opened {
                    return Ok(bm);
                }
                continue;
            }

            // 关键健壮性修复：只要派蒙菜单可见（确认仍在主世界 HUD），绝不误点右下角地区按钮或盲目滚轮缩放！
            // 若命中「圣遗物背包空间不足」提示横幅，先等待横幅消散，再允许最多 3 轮重新开图尝试。
            if matches!(host.detect_loading(), Ok(false)) && open_m_rounds < 3 {
                open_m_rounds += 1;
                if Self::detect_bag_full_toast(host) {
                    Self::wait_bag_full_toast_clear(host);
                } else {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 确认仍在大世界 HUD，等待 450ms 后发起第 {open_m_rounds} 轮补按 M 开图"
                        ),
                    );
                    host.sleep_ms(450);
                }
                let (opened, _) = Self::open_bigmap_with_m_retry(host)?;
                if let Some(bm) = opened {
                    return Ok(bm);
                }
                continue;
            }

            // 按 M 后首次复检未命中时，对提瓦特大地图补等 250ms 避开开图淡入尾声；
            // 跨子地图（如提瓦特 -> 层岩地下）大地图通常已就绪，无需额外白等。
            if !waited_post_open_fade && is_teyvat_map(host.active_map_name()) {
                waited_post_open_fade = true;
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 开图后首检未命中 (map={})，补等 250ms 等待大地图淡入后再重试",
                        host.active_map_name()
                    ),
                );
                host.sleep_ms(250);
                continue;
            }

            // 打开大地图后仍未命中当前目标地图（常见于提瓦特 <-> 渊下宫/层岩/旧日之海/远古圣山/空之神殿/霜月跨图传送，
            // 或启动时正停留在编队/背包/菜单等非大地图界面导致首下 M 被吞）。
            // 在盲目点击右下角地区按钮前，先扫一次右侧 OCR：若检测到非地图全屏界面则按 ESC 退出再开图，避免误点界面按钮。
            if !tried_escape_other_ui {
                tried_escape_other_ui = true;
                if let Ok(hits) = host.capture_ocr_roi(0.66, 0.12, 0.99, 0.96) {
                    let has_map_label = hits.iter().any(|h| {
                        ["地图", "蒙德", "璃月", "稻妻", "须弥", "枫丹", "纳塔", "挪德卡莱", "至冬"]
                            .iter()
                            .any(|kw| h.text.contains(kw))
                    });
                    if !has_map_label {
                        let non_map_ui_hit = hits.iter().find_map(|h| {
                            ["快速编队", "已出战", "配置队伍", "切换队伍", "返回游戏", "继续游戏"]
                                .iter()
                                .copied()
                                .find(|kw| h.text.contains(kw))
                        });
                        if let Some(kw) = non_map_ui_hit {
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 检测到非大地图界面（命中「{kw}」），按 ESC 退回大世界后重开大地图"
                                ),
                            );
                            host.key_tap(VK_ESCAPE, 50);
                            host.sleep_ms(450);
                            host.key_tap(VK_M, 50);
                            host.sleep_ms(750);
                            continue;
                        }
                        let skill_keys = ["E", "Q", "R", "Z"]
                            .iter()
                            .filter(|k| hits.iter().any(|h| h.text.trim() == **k))
                            .count();
                        let party_slots = ["1", "2", "3", "4"]
                            .iter()
                            .filter(|k| hits.iter().any(|h| h.text.trim() == **k))
                            .count();
                        if (skill_keys >= 2 || party_slots >= 2) && open_m_rounds < 3 {
                            open_m_rounds += 1;
                            if Self::detect_bag_full_toast(host) {
                                Self::wait_bag_full_toast_clear(host);
                            }
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: OCR 确认仍在大世界 HUD（技能键={skill_keys}, 队伍槽={party_slots}），跳过点击地区按钮并补按 M (第 {open_m_rounds} 轮)"
                                ),
                            );
                            let (opened, _) = Self::open_bigmap_with_m_retry(host)?;
                            if let Some(bm) = opened {
                                return Ok(bm);
                            }
                            continue;
                        }
                    }
                }
            }

            if !tried_area_switch {
                tried_area_switch = true;
                let map_name = host.active_map_name().to_string();
                let (w, h) = host.viewport_size();
                let mut still_in_world = false;
                if let Some((display_name, aliases)) = submap_switch_aliases(&map_name) {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 当前不在子地图 [{display_name}]，尝试通过地区抽屉切换"),
                    );
                    match Self::switch_area_by_aliases_ex(host, display_name, aliases, w, h)? {
                        AreaSwitchOutcome::Switched(_) => {
                            host.sleep_ms(500);
                            continue;
                        }
                        AreaSwitchOutcome::StillInWorld => still_in_world = true,
                        AreaSwitchOutcome::NotFound => {}
                    }
                } else if is_teyvat_map(&map_name)
                    && let Some(anchor) = should_switch_country(None, tp_x, tp_y)
                {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 大地图未匹配提瓦特，尝试通过地区抽屉切回 [{}]",
                            anchor.name
                        ),
                    );
                    match Self::switch_area_by_aliases_ex(
                        host,
                        anchor.name,
                        anchor.aliases,
                        w,
                        h,
                    )? {
                        AreaSwitchOutcome::Switched(_) => {
                            host.sleep_ms(500);
                            continue;
                        }
                        AreaSwitchOutcome::StillInWorld => still_in_world = true,
                        AreaSwitchOutcome::NotFound => {}
                    }
                }
                if still_in_world && open_m_rounds < 3 {
                    open_m_rounds += 1;
                    tried_area_switch = false;
                    if Self::detect_bag_full_toast(host) {
                        Self::wait_bag_full_toast_clear(host);
                    } else {
                        host.sleep_ms(400);
                    }
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: OCR 确认仍在大世界 HUD（可能首下 M 被吞），第 {open_m_rounds} 轮补按 M 打开大地图"
                        ),
                    );
                    let (opened, _) = Self::open_bigmap_with_m_retry(host)?;
                    if let Some(bm) = opened {
                        return Ok(bm);
                    }
                    continue;
                }
            }

            let (vw, vh) = host.viewport_size();
            let _ = Self::capture_bigmap_after_blind_slider_zoom(
                host,
                vw,
                vh,
                BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                320,
            )?;
            host.sleep_ms(300);
        }
        Err(format!(
            "TpTask: 打开大地图后仍无法通过 SIFT 定位当前视图 (map={})",
            host.active_map_name()
        ))
    }

    fn switch_area_by_aliases_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        display_name: &str,
        raw_aliases: &[&str],
        frame_width: u32,
        frame_height: u32,
    ) -> Result<AreaSwitchOutcome, String> {
        let w = frame_width.max(640) as f32;
        let h = frame_height.max(360) as f32;
        let scale = (w / 1920.0).min(h / 1080.0);

        // Mirrors C# TpTask.TrySwitchArea: click bottom-right region switcher button.
        let btn_x = (w - 160.0 * scale).round() as i32;
        let btn_y = (h - 60.0 * scale).round() as i32;
        host.on_log(
            LogLevel::Info,
            format!(
                "TpTask: 点击右下角地区按钮 ({btn_x},{btn_y}) (视口 {frame_width}x{frame_height}, scale={scale:.2}) 寻找 [{display_name}]"
            ),
        );
        host.mouse_left_click_client(btn_x, btn_y);
        host.sleep_ms(120);

        if let Some((cx, cy)) = lookup_drawer_coord(frame_width, frame_height, display_name) {
            host.on_log(
                LogLevel::Debug,
                format!("TpTask: 命中地区抽屉坐标缓存 [{display_name}] -> ({cx}, {cy})"),
            );
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(480);
            if let Ok(Some(bm)) = host.probe_bigmap()
                && bm.inliers >= BIGMAP_MIN_INLIERS
            {
                return Ok(AreaSwitchOutcome::Switched(Some(bm)));
            }
            // 若缓存点击后未正常进入大地图，清除缓存并回退完整 OCR 流程
            evict_drawer_coord(frame_width, frame_height, display_name);
            host.mouse_left_click_client(btn_x, btn_y);
            host.sleep_ms(120);
        }

        let aliases: Vec<String> = raw_aliases
            .iter()
            .map(|a| normalize_region_ocr_text(a))
            .collect();
        let mut last_candidates = Vec::new();
        let mut world_hud_streak = 0usize;
        let mut stable_menu_streak = 0usize;
        let mut retried_drawer_click = false;

        for _attempt in 0..16 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            // 收窄右侧抽屉 OCR ROI（排除顶部活动栏与底部 UID）
            let hits = host.capture_ocr_roi(0.66, 0.12, 0.99, 0.96)?;
            let candidates: Vec<String> = hits.iter().map(|h| h.text.clone()).collect();

            let matched = hits
                .iter()
                .filter(|hit| {
                    let norm = normalize_region_ocr_text(&hit.text);
                    !norm.is_empty() && aliases.iter().any(|alias| norm.contains(alias))
                })
                .max_by_key(|hit| hit.center_y);

            if let Some(hit) = matched {
                store_drawer_coord(frame_width, frame_height, display_name, (hit.center_x, hit.center_y));
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: OCR 命中地区 [{display_name}] -> '{}' ({}, {})，点击切换",
                        hit.text, hit.center_x, hit.center_y
                    ),
                );
                host.mouse_left_click_client(hit.center_x, hit.center_y);
                host.sleep_ms(480);
                return Ok(AreaSwitchOutcome::Switched(None));
            }

            let has_map_label = hits.iter().any(|h| {
                ["地图", "蒙德", "璃月", "稻妻", "须弥", "枫丹", "纳塔", "挪德卡莱", "至冬"]
                    .iter()
                    .any(|kw| h.text.contains(kw))
            });
            let skill_keys = ["E", "Q", "R", "Z"]
                .iter()
                .filter(|k| hits.iter().any(|h| h.text.trim() == **k))
                .count();
            let party_slots = ["1", "2", "3", "4"]
                .iter()
                .filter(|k| hits.iter().any(|h| h.text.trim() == **k))
                .count();
            if !has_map_label && (skill_keys >= 2 || party_slots >= 2) {
                world_hud_streak += 1;
                if world_hud_streak >= 2 {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 切换地区 [{display_name}] 连续检测到世界 HUD（技能键={skill_keys}, 队伍槽={party_slots}），提前退出并判定地图未打开"
                        ),
                    );
                    return Ok(AreaSwitchOutcome::StillInWorld);
                }
            } else {
                world_hud_streak = 0;
            }
            if !candidates.is_empty() && candidates == last_candidates {
                stable_menu_streak += 1;
                if !has_map_label && !retried_drawer_click && stable_menu_streak >= 1 {
                    // 首次点击右下角地区按钮可能未成功展开抽屉，补点一次再继续识别
                    retried_drawer_click = true;
                    stable_menu_streak = 0;
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 地区抽屉似乎未展开（无「地图」标题），补点一次 ({btn_x},{btn_y})"
                        ),
                    );
                    host.mouse_left_click_client(btn_x, btn_y);
                    host.sleep_ms(140);
                    continue;
                }
                if stable_menu_streak >= 2 {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 右侧 OCR 连续稳定显示 {} 项且不含 [{display_name}]（抽屉={}），提前退出",
                            candidates.len(),
                            if has_map_label { "已展开" } else { "未展开" }
                        ),
                    );
                    last_candidates = candidates;
                    break;
                }
            } else {
                stable_menu_streak = 0;
            }
            last_candidates = candidates;
            host.sleep_ms(80);
        }

        host.on_log(
            LogLevel::Warn,
            format!(
                "TpTask: 切换地区 [{display_name}] 未在右侧菜单识别到匹配项，OCR候选: {:?}，将回退直接拖拽地图",
                last_candidates
            ),
        );
        // Close region drawer if still open before falling back to dragging.
        host.mouse_left_click_client((w * 0.45).round() as i32, (h * 0.50).round() as i32);
        host.sleep_ms(150);
        Ok(AreaSwitchOutcome::NotFound)
    }

    /// 针对长地名重叠列表的容错匹配（如 OCR 把「哐啷」识成「唯哪」）：
    /// 仅在规范化长度 `>= 5`、长度差 `<= 2` 且编辑距离 `<= 2`、相似度 `>= 70%` 时放行。
    fn is_fuzzy_tp_name_match(ocr_norm: &str, target_norm: &str) -> bool {
        let a: Vec<char> = ocr_norm.chars().collect();
        let b: Vec<char> = target_norm.chars().collect();
        if b.len() < 5 || a.len() < 4 || a.len().abs_diff(b.len()) > 2 {
            return false;
        }
        let max_len = a.len().max(b.len());
        let mut prev: Vec<usize> = (0..=b.len()).collect();
        let mut curr = vec![0usize; b.len() + 1];
        for (i, &ca) in a.iter().enumerate() {
            curr[0] = i + 1;
            for (j, &cb) in b.iter().enumerate() {
                let cost = usize::from(ca != cb);
                curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
            }
            std::mem::swap(&mut prev, &mut curr);
        }
        let dist = prev[b.len()];
        dist <= 2 && (max_len.saturating_sub(dist)) * 10 >= max_len * 7
    }

    fn normalize_teleport_ocr(text: &str) -> String {
        text.trim()
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
            .filter(|c| !matches!(c, '·' | '，' | '。' | '、' | '！' | '？' | '：' | '；' | '（' | '）' | '「' | '」' | '【' | '】'))
            .map(|c| match c {
                '傳' => '传',
                '錨' => '锚',
                '點' => '点',
                    '祕' => '秘',
                _ => c,
            })
            .collect::<String>()
            .to_ascii_lowercase()
    }

    /// 点击锚点后优先通过 `GoTeleport.png` 纯图标模板高频轮询确认（实测 +93~126ms 命中，
    /// <0.1ms/次且 100% 跨多语言）；若轮询未命中，则回退 OCR 识别自定义标记面板/不可传送提示/重叠候选消歧。
    #[cfg(test)]
    fn wait_and_confirm_teleport_panel<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<ConfirmPanelOutcome, String> {
        Self::wait_and_confirm_teleport_panel_ex(host, None, false)
    }

    #[cfg(test)]
    fn wait_and_confirm_teleport_panel_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        target_meta: Option<&crate::tp_db::TeyvatTpEntry>,
        can_zoom_in_more: bool,
    ) -> Result<ConfirmPanelOutcome, String> {
        Self::wait_and_confirm_teleport_panel_impl(host, target_meta, can_zoom_in_more, true)
    }

    fn wait_and_confirm_teleport_panel_impl<H: PathingHost + ?Sized>(
        host: &mut H,
        target_meta: Option<&crate::tp_db::TeyvatTpEntry>,
        can_zoom_in_more: bool,
        confirm_teleport: bool,
    ) -> Result<ConfirmPanelOutcome, String> {
        let poll_started = Instant::now();
        host.sleep_ms(90);
        for poll in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some((bx, by))) = host.detect_teleport_confirm_button() {
                if confirm_teleport {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 模板命中传送按钮图标 @ ({bx},{by})，按 F 传送 (第 {} 次轮询, wait={}ms)",
                            poll + 1,
                            poll_started.elapsed().as_millis()
                        ),
                    );
                    host.key_tap(VK_F, 40);
                    host.sleep_ms(120);
                } else {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: [DryRun] 模板命中传送按钮图标 @ ({bx},{by})，跳过按 F 并关闭右侧面板 (第 {} 次轮询, wait={}ms)",
                            poll + 1,
                            poll_started.elapsed().as_millis()
                        ),
                    );
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(180);
                }
                return Ok(ConfirmPanelOutcome::Confirmed);
            }
            if poll < 11 {
                host.sleep_ms(30);
            }
        }
        Self::confirm_teleport_panel_impl(host, target_meta, can_zoom_in_more, confirm_teleport)
    }

    #[cfg(test)]
    fn confirm_teleport_panel<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<ConfirmPanelOutcome, String> {
        Self::confirm_teleport_panel_impl(host, None, false, true)
    }

    #[cfg(test)]
    fn confirm_teleport_panel_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        target_meta: Option<&crate::tp_db::TeyvatTpEntry>,
        can_zoom_in_more: bool,
    ) -> Result<ConfirmPanelOutcome, String> {
        Self::confirm_teleport_panel_impl(host, target_meta, can_zoom_in_more, true)
    }

    fn confirm_teleport_panel_impl<H: PathingHost + ?Sized>(
        host: &mut H,
        target_meta: Option<&crate::tp_db::TeyvatTpEntry>,
        can_zoom_in_more: bool,
        confirm_teleport: bool,
    ) -> Result<ConfirmPanelOutcome, String> {
        // First pass scans only the bottom-right "传送" button box (~3% of screen vs ~32% full panel).
        // On miss, immediately widen to the full right panel to catch overlapping lists or AddPinPopup.
        const NARROW_ROI: (f32, f32, f32, f32) = (0.76, 0.85, 0.99, 0.98);
        const FULL_ROI: (f32, f32, f32, f32) = (0.55, 0.25, 0.99, 0.98);

        let mut clicked_candidates: Vec<(String, i32, i32)> = Vec::new();
        let mut last_hits: Vec<String> = Vec::new();
        let mut ocr_ms: u128 = 0;

        for attempt in 0..5 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let roi = if attempt == 0 { NARROW_ROI } else { FULL_ROI };
            let roi_label = if attempt == 0 { "btn" } else { "full" };
            let ocr_started = Instant::now();
            let hits = host.capture_ocr_roi(roi.0, roi.1, roi.2, roi.3)?;
            ocr_ms += ocr_started.elapsed().as_millis();
            last_hits = hits.iter().map(|h| format!("'{}'@({},{})", h.text, h.center_x, h.center_y)).collect();

            // Prioritize exact "传送" / "teleport", picking the bottom-most hit.
            let exact = hits
                .iter()
                .filter(|h| {
                    let norm = Self::normalize_teleport_ocr(&h.text);
                    norm == "传送" || norm == "teleport"
                })
                .max_by_key(|h| h.center_y);

            // 未解锁/秘境入口等非传送点会显示「*与秘境入口交互后开启传送」+「追踪」，
            // 严禁将其误判为可点击的「传送」按钮。
            let non_teleportable_hint = exact.is_none()
                && hits.iter().any(|h| {
                    let norm = Self::normalize_teleport_ocr(&h.text);
                    norm.contains("交互后开启传送")
                        || norm.contains("无法传送")
                        || norm.contains("未解锁")
                });
            if non_teleportable_hint {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 检测到不可传送提示文案（非传送按钮），跳过重试 (ocr={ocr_ms}ms): {last_hits:?}"
                    ),
                );
                return Ok(ConfirmPanelOutcome::NonTeleportable);
            }

            let fallback = if exact.is_none() {
                hits.iter()
                    .filter(|h| {
                        let norm = Self::normalize_teleport_ocr(&h.text);
                        (norm.contains("传送")
                            && norm.chars().count() <= 4
                            && !norm.contains("锚点")
                            && !norm.contains("秘境")
                            && !norm.contains("开启")
                            && !norm.contains("交互")
                            && !norm.contains("无法"))
                            || norm == "teleport"
                    })
                    .max_by_key(|h| h.center_y)
            } else {
                None
            };

            if let Some(tp_btn) = exact.or(fallback) {
                if confirm_teleport {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 确认传送按钮 '{}' @ ({},{})，按 F 传送 (第 {} 次, roi={roi_label}, ocr={ocr_ms}ms)",
                            tp_btn.text,
                            tp_btn.center_x,
                            tp_btn.center_y,
                            attempt + 1
                        ),
                    );
                    host.key_tap(VK_F, 40);
                    host.sleep_ms(120);
                } else {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: [DryRun] 确认传送按钮 '{}' @ ({},{})，跳过按 F 并关闭右侧面板 (第 {} 次, roi={roi_label}, ocr={ocr_ms}ms)",
                            tp_btn.text,
                            tp_btn.center_x,
                            tp_btn.center_y,
                            attempt + 1
                        ),
                    );
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(180);
                }
                return Ok(ConfirmPanelOutcome::Confirmed);
            }

            // On narrow-ROI miss, immediately retry with full right panel without sleeping.
            if attempt == 0 {
                continue;
            }

            let is_add_pin_popup = hits.iter().any(|h| {
                let norm = Self::normalize_teleport_ocr(&h.text);
                norm.contains("总标记")
                    || norm.contains("添加标记")
                    || norm.contains("自定义标记")
                    || norm.contains("totalpins")
            });
            if is_add_pin_popup {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 检测到自定义标记面板（非传送按钮），跳过剩余重试 OCR (ocr={ocr_ms}ms): {last_hits:?}"
                    ),
                );
                return Ok(ConfirmPanelOutcome::AddPinPopup);
            }

            let already_clicked = |norm: &str, h: &crate::executor::OcrHit| {
                clicked_candidates.iter().any(|(prev_norm, px, py)| {
                    prev_norm == norm
                        && (h.center_x - px).abs() <= 20
                        && (h.center_y - py).abs() <= 20
                })
            };

            let waypoint_dup_count = hits
                .iter()
                .filter(|h| {
                    let norm = Self::normalize_teleport_ocr(&h.text);
                    norm.contains("传送锚点") || norm.contains("anchor")
                })
                .count();

            // 基于官方传送点元数据做精确消歧（修复稻妻「借景之馆」误选「传送锚点」与纳塔多「传送锚点」盲选第 1 个）。
            let overlap_cand = if attempt < 4 {
                if let Some(meta) = target_meta {
                    let target_norm = Self::normalize_teleport_ocr(meta.name);
                    let has_specific_name = !target_norm.is_empty()
                        && target_norm != "传送锚点"
                        && meta.kind != crate::tp_db::TpPointKind::TeleportWaypoint;

                    if has_specific_name {
                        // 1. 优先匹配专有名称（如「借景之馆」「天蛇船」「源火之圣座」），神像同步匹配「七天神像」「新月神像」。
                        let exact_meta_hit = hits.iter().find(|h| {
                            let norm = Self::normalize_teleport_ocr(&h.text);
                            if norm.chars().count() < 2 || already_clicked(&norm, h) {
                                return false;
                            }
                            let name_match = norm == target_norm
                                || norm.contains(&target_norm)
                                || (target_norm.contains(&norm) && norm.chars().count() >= 3)
                                || Self::is_fuzzy_tp_name_match(&norm, &target_norm);
                            let statue_match = meta.kind == crate::tp_db::TpPointKind::Statue
                                && (norm.contains("七天神像")
                                    || norm.contains("新月神像")
                                    || norm.contains("statue"));
                            name_match || statue_match
                        });
                        if exact_meta_hit.is_some() {
                            exact_meta_hit
                        } else if waypoint_dup_count > 0 && can_zoom_in_more {
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 目标为「{}」但重叠列表未命中该名称且存在相邻锚点，拒绝误选并拉近放大重选: {last_hits:?}",
                                    meta.name
                                ),
                            );
                            return Ok(ConfirmPanelOutcome::AmbiguousOverlap);
                        } else {
                            None
                        }
                    } else {
                        // 目标是普通传送锚点：若出现 >=2 个同名「传送锚点」且尚未拉近到最大缩放，严禁盲选第 1 个！
                        if waypoint_dup_count >= 2 && can_zoom_in_more {
                            host.on_log(
                                LogLevel::Warn,
                                format!(
                                    "TpTask: 检测到 {waypoint_dup_count} 个同名「传送锚点」重叠且缩放未到底，拒绝盲选并拉近放大分离: {last_hits:?}"
                                ),
                            );
                            return Ok(ConfirmPanelOutcome::AmbiguousOverlap);
                        }
                        hits.iter().find(|h| {
                            let norm = Self::normalize_teleport_ocr(&h.text);
                            (norm.contains("传送锚点") || norm.contains("anchor"))
                                && !already_clicked(&norm, h)
                        })
                    }
                } else {
                    if waypoint_dup_count >= 2 && can_zoom_in_more {
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "TpTask: 检测到 {waypoint_dup_count} 个同名「传送锚点」重叠且缩放未到底，拒绝盲选并拉近放大分离: {last_hits:?}"
                            ),
                        );
                        return Ok(ConfirmPanelOutcome::AmbiguousOverlap);
                    }
                    let keyword_hit = hits.iter().find(|h| {
                        let norm = Self::normalize_teleport_ocr(&h.text);
                        let is_pin = norm.contains("传送锚点")
                            || norm.contains("七天神像")
                            || norm.contains("新月神像")
                            || norm.contains("聚所")
                            || norm.contains("秘境")
                            || norm.contains("anchor")
                            || norm.contains("statue")
                            || norm.contains("domain");
                        is_pin && !already_clicked(&norm, h)
                    });
                    // 几何兜底：部分一次性秘境/Boss（如「千门虚舟」+「恒常机关阵列」）不含「秘境/锚点」关键词，
                    // 但会在右侧重叠列表列（1080p x=1330..1490, y=620..940）呈现纵向等距排布（Δy=55..90, |Δx|<=50）。
                    keyword_hit.or_else(|| {
                        let has_track = hits.iter().any(|h| {
                            let norm = Self::normalize_teleport_ocr(&h.text);
                            norm == "追踪" || norm == "track"
                        });
                        if has_track {
                            return None;
                        }
                        let mut col: Vec<_> = hits
                            .iter()
                            .filter(|h| {
                                let norm = Self::normalize_teleport_ocr(&h.text);
                                h.center_x >= 1330
                                    && h.center_x <= 1490
                                    && h.center_y >= 620
                                    && h.center_y <= 940
                                    && !norm.is_empty()
                                    && !already_clicked(&norm, h)
                            })
                            .collect();
                        col.sort_by_key(|h| h.center_y);
                        for pair in col.windows(2) {
                            let dy = pair[1].center_y - pair[0].center_y;
                            let dx = (pair[1].center_x - pair[0].center_x).abs();
                            // 长短名混排时中心 X 偏差可达 ~60px（如「神庙·煅石之轮」@1419 与「皈礼熔炉」@1361）。
                            if (55..=90).contains(&dy) && dx <= 75 {
                                return Some(pair[0]);
                            }
                        }
                        None
                    })
                }
            } else {
                None
            };
            if let Some(cand) = overlap_cand {
                let norm = Self::normalize_teleport_ocr(&cand.text);
                clicked_candidates.push((norm, cand.center_x, cand.center_y));
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 命中重叠候选「{}」@ ({},{}), 尝试展开",
                        cand.text, cand.center_x, cand.center_y
                    ),
                );
                host.mouse_left_click_client(cand.center_x, cand.center_y);
                host.sleep_ms(400);
                continue;
            }
            host.sleep_ms(250);
        }

        host.on_log(
            LogLevel::Warn,
            format!("TpTask: 未识别到「传送」确认按钮 (ocr={ocr_ms}ms)，末次 OCR 命中: {last_hits:?}"),
        );
        Ok(ConfirmPanelOutcome::NotFound)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmPanelOutcome {
    Confirmed,
    AddPinPopup,
    AmbiguousOverlap,
    NonTeleportable,
    NotFound,
}

#[cfg(test)]
mod tests {
    use super::{ConfirmPanelOutcome, TpTask, slider_client_pos, slider_drag_endpoints};
    use crate::executor::{BigMapObservation, MinimapObservation, OcrHit, PathingHost};
    use bgi_control::LogLevel;
    use std::time::Instant;

    #[test]
    fn closest_country_anchor_prefers_nod_krai_for_resort() {
        let anchor = TpTask::closest_country_anchor(13616.8, 380.3).expect("anchor");
        assert_eq!(anchor.name, "挪德卡莱");
    }

    #[test]
    fn slider_client_pos_matches_1080p_and_ultrawide_calibration() {
        assert_eq!(slider_client_pos(1.0, 1920, 1080), (48, 468));
        assert_eq!(slider_client_pos(6.0, 1920, 1080), (48, 612));
        // 实测 screenshot: z=3.37 -> y≈534.6, z=5.13 -> y≈584.7
        let (_, y337) = slider_client_pos(3.37, 1920, 1080);
        let (_, y513) = slider_client_pos(5.13, 1920, 1080);
        assert!((y337 - 535).abs() <= 2, "got {y337}");
        assert!((y513 - 585).abs() <= 2, "got {y513}");
        // 超宽屏 2560x1080：按左边缘垂直居中 anchors，scale=1.0
        assert_eq!(slider_client_pos(1.0, 2560, 1080), (48, 468));
        // 2K 2560x1440：scale = 4/3
        let (x2k, y2k) = slider_client_pos(1.0, 2560, 1440);
        assert_eq!(x2k, 63);
        assert_eq!(y2k, 624);
    }

    #[test]
    fn slider_drag_endpoints_map_zoom_directly_to_track() {
        let (top_start, top_end) = slider_drag_endpoints(1.0, 5.40, 1920, 1080);
        assert_eq!(top_start, slider_client_pos(1.0, 1920, 1080));
        assert_eq!(top_end, slider_client_pos(5.40, 1920, 1080));

        // 实测 zoom=6.0 时菱形中心 y≈610，起点必须落在真实菱形上而非内移 4px 脱靶。
        let (bot_start, bot_end) = slider_drag_endpoints(6.0, 2.40, 1920, 1080);
        assert_eq!(bot_start, slider_client_pos(6.0, 1920, 1080));
        assert_eq!(bot_end, slider_client_pos(2.40, 1920, 1080));

        let (mid_start, mid_end) = slider_drag_endpoints(3.0, 5.0, 1920, 1080);
        assert_eq!(mid_start, slider_client_pos(3.0, 1920, 1080));
        assert_eq!(mid_end, slider_client_pos(5.0, 1920, 1080));
    }

    #[test]
    fn confirm_teleport_panel_scans_narrow_roi_first_then_widens() {
        struct RoiRecorderHost {
            rois: Vec<(f32, f32, f32, f32)>,
            sleeps: Vec<u64>,
        }
        impl PathingHost for RoiRecorderHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) -> Result<Vec<OcrHit>, String> {
                self.rois.push((x0, y0, x1, y1));
                if x0 < 0.70 {
                    Ok(vec![OcrHit { text: "总标记".into(), center_x: 1500, center_y: 400, confidence: 1.0 }])
                } else {
                    Ok(Vec::new())
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, ms: u64) { self.sleeps.push(ms); }
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = RoiRecorderHost { rois: Vec::new(), sleeps: Vec::new() };
        let outcome = TpTask::confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(outcome, ConfirmPanelOutcome::AddPinPopup);
        assert_eq!(host.rois.len(), 2);
        assert_eq!(host.rois[0], (0.76, 0.85, 0.99, 0.98));
        assert_eq!(host.rois[1], (0.55, 0.25, 0.99, 0.98));
        assert!(host.sleeps.is_empty(), "must widen immediately without sleeping");
    }

    #[test]
    fn confirm_teleport_panel_rejects_domain_hint_text() {
        struct DomainHintHost {
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for DomainHintHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                Ok(vec![
                    OcrHit { text: "*与秘境入口交互后开启传送".into(), center_x: 1673, center_y: 957, confidence: 1.0 },
                    OcrHit { text: "追踪".into(), center_x: 1691, center_y: 1007, confidence: 1.0 },
                ])
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = DomainHintHost { clicks: Vec::new() };
        let outcome = TpTask::confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(outcome, ConfirmPanelOutcome::NonTeleportable);
        assert!(host.clicks.is_empty(), "must never click domain hint text");
    }

    #[test]
    fn confirm_teleport_panel_expands_nod_krai_meeting_point_and_moon_statue() {
        struct OverlapHost {
            ocr_calls: usize,
            clicks: Vec<(i32, i32)>,
            keys: Vec<u16>,
        }
        impl PathingHost for OverlapHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                self.ocr_calls += 1;
                if self.clicks.is_empty() {
                    Ok(vec![
                        OcrHit { text: "「聚所·望崖营壁」".into(), center_x: 1445, center_y: 734, confidence: 1.0 },
                        OcrHit { text: "新月神像".into(), center_x: 1384, center_y: 808, confidence: 1.0 },
                    ])
                } else {
                    Ok(vec![
                        OcrHit { text: "传送".into(), center_x: 1691, center_y: 1007, confidence: 1.0 },
                    ])
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = OverlapHost { ocr_calls: 0, clicks: Vec::new(), keys: Vec::new() };
        let outcome = TpTask::confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(outcome, ConfirmPanelOutcome::Confirmed);
        assert_eq!(host.clicks, vec![(1445, 734)]);
        assert_eq!(host.keys, vec![super::VK_F]);
    }

    #[test]
    fn confirm_teleport_panel_expands_stacked_domain_without_keyword() {
        struct StackedDomainHost {
            clicks: Vec<(i32, i32)>,
            keys: Vec<u16>,
        }
        impl PathingHost for StackedDomainHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if self.clicks.is_empty() {
                    Ok(vec![
                        OcrHit { text: "千门虚舟".into(), center_x: 1383, center_y: 734, confidence: 1.0 },
                        OcrHit { text: "申里屋敷".into(), center_x: 1096, center_y: 772, confidence: 1.0 },
                        OcrHit { text: "恒常机关阵列".into(), center_x: 1411, center_y: 807, confidence: 1.0 },
                    ])
                } else {
                    Ok(vec![OcrHit { text: "传送".into(), center_x: 1691, center_y: 1007, confidence: 1.0 }])
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = StackedDomainHost { clicks: Vec::new(), keys: Vec::new() };
        let outcome = TpTask::confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(outcome, ConfirmPanelOutcome::Confirmed);
        assert_eq!(host.clicks, vec![(1383, 734)]);
        assert_eq!(host.keys, vec![super::VK_F]);
    }

    #[test]
    fn switch_area_exits_early_when_menu_stabilizes_without_target() {
        struct StableMenuHost {
            ocr_calls: usize,
        }
        impl PathingHost for StableMenuHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                self.ocr_calls += 1;
                Ok(vec![
                    OcrHit { text: "地图".into(), center_x: 1341, center_y: 36, confidence: 1.0 },
                    OcrHit { text: "蒙德".into(), center_x: 1361, center_y: 179, confidence: 1.0 },
                    OcrHit { text: "须弥".into(), center_x: 1658, center_y: 282, confidence: 1.0 },
                ])
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = StableMenuHost { ocr_calls: 0 };
        let outcome = TpTask::switch_area_by_aliases_ex(&mut host, "渊下宫", &["渊下宫"], 1920, 1080).unwrap();
        assert!(matches!(outcome, super::AreaSwitchOutcome::NotFound));
        assert_eq!(host.ocr_calls, 3, "must exit early after 2 identical menu reads");
    }

    #[test]
    fn switch_area_retries_drawer_click_then_exits_early_when_closed() {
        struct ClosedDrawerHost {
            ocr_calls: usize,
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for ClosedDrawerHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                self.ocr_calls += 1;
                Ok(vec![
                    OcrHit { text: "黎翡区".into(), center_x: 1750, center_y: 1003, confidence: 1.0 },
                    OcrHit { text: "探索度100%".into(), center_x: 1725, center_y: 1034, confidence: 1.0 },
                ])
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = ClosedDrawerHost { ocr_calls: 0, clicks: Vec::new() };
        let outcome = TpTask::switch_area_by_aliases_ex(&mut host, "空之神殿", &["空之神殿"], 1920, 1080).unwrap();
        assert!(matches!(outcome, super::AreaSwitchOutcome::NotFound));
        assert_eq!(host.clicks.first(), Some(&(1760, 1020)));
        assert_eq!(host.clicks.get(1), Some(&(1760, 1020)), "must retry clicking drawer button once");
        assert!(host.ocr_calls <= 5, "must exit early instead of looping 16 OCR calls, got {}", host.ocr_calls);
    }

    #[test]
    fn teleport_falls_back_to_bigmap_verify_on_sparse_minimap() {
        struct SparseMinimapHost {
            bigmap_open: bool,
            loading_checks: usize,
            pressed_keys: Vec<u16>,
        }
        impl SparseMinimapHost {
            fn obs(&self) -> BigMapObservation {
                BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 1171.6,
                        game_tl_y: 910.0,
                        game_br_x: -330.4,
                        game_br_y: 67.4,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 210,
                }
            }
        }
        impl PathingHost for SparseMinimapHost {
            fn is_cancelled(&self) -> bool { false }
            fn detect_loading(&mut self) -> Result<bool, String> {
                self.loading_checks += 1;
                Ok(self.loading_checks <= 2)
            }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> {
                // 模拟空之神殿等稀疏区域小地图 SIFT 始终未命中
                Ok(None)
            }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(self.bigmap_open.then(|| self.obs()))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(self.bigmap_open.then(|| self.obs()))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                Ok(vec![OcrHit { text: "传送".into(), center_x: 1691, center_y: 1006, confidence: 1.0 }])
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) {
                self.pressed_keys.push(vk);
                if vk == super::VK_M {
                    self.bigmap_open = true;
                } else if vk == super::VK_ESCAPE {
                    self.bigmap_open = false;
                }
            }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = SparseMinimapHost {
            bigmap_open: true,
            loading_checks: 0,
            pressed_keys: Vec::new(),
        };
        TpTask::teleport(&mut host, 420.6, 488.7).unwrap();
        assert!(!host.bigmap_open, "must close bigmap after verification");
        assert!(host.pressed_keys.contains(&super::VK_F));
        assert!(host.pressed_keys.contains(&super::VK_M));
        assert!(host.pressed_keys.contains(&super::VK_ESCAPE));
    }

    #[test]
    fn ensure_bigmap_open_retries_m_when_still_in_world() {
        struct SwallowedMHost {
            m_presses: usize,
            bigmap_open: bool,
        }
        impl PathingHost for SwallowedMHost {
            fn is_cancelled(&self) -> bool { false }
            fn detect_loading(&mut self) -> Result<bool, String> {
                // 派蒙仍可见 => Ok(false) 表示仍在大世界
                Ok(self.bigmap_open)
            }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(self.bigmap_open.then(|| BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 6400.0,
                        game_tl_y: -1500.0,
                        game_br_x: 4400.0,
                        game_br_y: -2600.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 80,
                }))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) {
                if vk == super::VK_M {
                    self.m_presses += 1;
                    // 模拟第一下 M 被吞，第二下 M 才打开大地图
                    if self.m_presses >= 2 {
                        self.bigmap_open = true;
                    }
                }
            }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = SwallowedMHost { m_presses: 0, bigmap_open: false };
        let bm = TpTask::ensure_bigmap_open(&mut host, 5500.0, -2000.0).unwrap();
        assert_eq!(host.m_presses, 2);
        assert_eq!(bm.inliers, 80);
    }

    #[test]
    fn ensure_bigmap_open_escapes_party_setup_without_clicking_region_button() {
        struct PartySetupHost {
            in_party_ui: bool,
            bigmap_open: bool,
            keys: Vec<u16>,
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for PartySetupHost {
            fn is_cancelled(&self) -> bool { false }
            fn detect_loading(&mut self) -> Result<bool, String> {
                // 编队界面和大地图界面都看不到派蒙图标，返回 Ok(true)
                Ok(self.in_party_ui || self.bigmap_open)
            }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(self.bigmap_open.then(|| BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 6400.0,
                        game_tl_y: -1500.0,
                        game_br_x: 4400.0,
                        game_br_y: -2600.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 90,
                }))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if self.in_party_ui {
                    Ok(vec![
                        OcrHit { text: "快速编队".into(), center_x: 1354, center_y: 1019, confidence: 0.99 },
                        OcrHit { text: "已出战".into(), center_x: 1706, center_y: 1019, confidence: 0.99 },
                    ])
                } else {
                    Ok(Vec::new())
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) {
                self.keys.push(vk);
                if vk == super::VK_ESCAPE {
                    self.in_party_ui = false;
                } else if vk == super::VK_M && !self.in_party_ui {
                    self.bigmap_open = true;
                }
            }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) {
                self.clicks.push((x, y));
            }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = PartySetupHost {
            in_party_ui: true,
            bigmap_open: false,
            keys: Vec::new(),
            clicks: Vec::new(),
        };
        let bm = TpTask::ensure_bigmap_open(&mut host, 5500.0, -2000.0).unwrap();
        assert_eq!(bm.inliers, 90);
        assert!(host.clicks.is_empty(), "must not click region button while in party setup UI");
        assert!(host.keys.contains(&super::VK_ESCAPE));
    }

    #[test]
    fn confirm_teleport_template_hits_without_ocr() {
        struct TemplateOnlyHost {
            polls: usize,
            ocr_calls: usize,
            keys: Vec<u16>,
        }
        impl PathingHost for TemplateOnlyHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                self.polls += 1;
                Ok((self.polls >= 2).then_some((1473, 1007)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                self.ocr_calls += 1;
                Ok(Vec::new())
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = TemplateOnlyHost { polls: 0, ocr_calls: 0, keys: Vec::new() };
        let out = TpTask::wait_and_confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(out, ConfirmPanelOutcome::Confirmed);
        assert_eq!(host.polls, 2);
        assert_eq!(host.ocr_calls, 0, "must bypass OCR when GoTeleport icon matches");
        assert_eq!(host.keys, vec![super::VK_F]);
    }

    #[test]
    fn select_and_confirm_switches_to_ground_layer_after_miss() {
        use crate::executor::BigMapLayerButtons;
        struct UndergroundHost {
            on_ground_layer: bool,
            clicks: Vec<(i32, i32)>,
            keys: Vec<u16>,
        }
        impl UndergroundHost {
            fn bm(&self) -> BigMapObservation {
                BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 6737.2,
                        game_tl_y: -861.9,
                        game_br_x: 4747.7,
                        game_br_y: -1981.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 72,
                }
            }
        }
        impl PathingHost for UndergroundHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(Some(self.bm())) }
            fn detect_bigmap_layer_buttons(&mut self) -> Result<BigMapLayerButtons, String> {
                Ok(if self.on_ground_layer {
                    BigMapLayerButtons::default()
                } else {
                    BigMapLayerButtons {
                        underground_switch: Some((1843, 612)),
                        to_ground: Some((1843, 472)),
                    }
                })
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                // 只有在切回地表层后点击才出现传送确认图标
                Ok(self.on_ground_layer.then_some((1473, 1007)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                Ok(Vec::new())
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) {
                self.clicks.push((x, y));
                if (x, y) == (1843, 472) {
                    self.on_ground_layer = true;
                }
            }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = UndergroundHost {
            on_ground_layer: false,
            clicks: Vec::new(),
            keys: Vec::new(),
        };
        let bm = host.bm();
        TpTask::select_and_confirm_teleport(&mut host, bm, 5665.9, -1167.4).unwrap();
        assert!(host.on_ground_layer, "must switch from underground to ground layer");
        assert!(host.clicks.contains(&(1843, 472)));
        assert!(host.keys.contains(&super::VK_F));
    }

    #[test]
    fn select_and_confirm_snaps_to_nearest_tp_on_add_pin_popup() {
        struct OffsetWpHost {
            snapped_click: bool,
            clicks: Vec<(i32, i32)>,
            keys: Vec<u16>,
        }
        impl OffsetWpHost {
            fn bm(&self) -> BigMapObservation {
                BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 6737.2,
                        game_tl_y: -861.9,
                        game_br_x: 4747.7,
                        game_br_y: -1981.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 72,
                }
            }
        }
        impl PathingHost for OffsetWpHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(Some(self.bm())) }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(self.snapped_click.then_some((1473, 1007)))
            }
            fn capture_ocr_roi(&mut self, x0: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if !self.snapped_click && x0 < 0.70 {
                    Ok(vec![OcrHit { text: "总标记128/350".into(), center_x: 1535, center_y: 930, confidence: 1.0 }])
                } else {
                    Ok(Vec::new())
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) {
                self.clicks.push((x, y));
                // id=633 (5762.7, -1302.3) 投影约为 (940, 425)
                if (x - 940).abs() <= 5 && (y - 425).abs() <= 5 {
                    self.snapped_click = true;
                }
            }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = OffsetWpHost {
            snapped_click: false,
            clicks: Vec::new(),
            keys: Vec::new(),
        };
        let bm = host.bm();
        let (eff_x, eff_y) =
            TpTask::select_and_confirm_teleport(&mut host, bm, 5665.9, -1167.4).unwrap();
        assert!((eff_x - 5762.7).abs() < 0.5 && (eff_y - (-1302.3)).abs() < 0.5);
        assert!(host.snapped_click, "must click snapped official anchor id=633");
        assert!(host.keys.contains(&super::VK_F));
    }

    #[test]
    fn slider_zoom_accepts_low_inlier_desert_match_without_wheel_fallback() {
        struct LowInlierSliderHost {
            wheel_calls: usize,
        }
        impl PathingHost for LowInlierSliderHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                // 模拟 p32520 沙漠缩放到 2.45 后仅剩 10 个 RANSAC 内点
                Ok(Some(BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 6977.2,
                        game_tl_y: -2025.5,
                        game_br_x: 4985.2,
                        game_br_y: -3146.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 10,
                }))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) { self.wheel_calls += 1; }
            fn mouse_wheel_zoom(&mut self, _: i32) { self.wheel_calls += 1; }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = LowInlierSliderHost { wheel_calls: 0 };
        let res = TpTask::capture_bigmap_after_zoom_to(&mut host, 1920, 1080, 5.99, 2.40, 0).unwrap();
        assert!(res.is_some());
        assert_eq!(host.wheel_calls, 0, "must never fire mouse wheel when zooming bigmap");
    }

    #[test]
    fn cosine_step_weights_are_monotone_decreasing_and_normalized() {
        let w = super::cosine_step_weights(12);
        assert_eq!(w.len(), 12);
        let sum: f64 = w.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9, "weights sum={sum}");
        for pair in w.windows(2) {
            assert!(pair[0] > pair[1], "cosine weights must decrease: {pair:?}");
        }
        assert!(w[11] > 0.0);
    }

    #[test]
    fn small_and_blind_zoom_adjustments_never_use_mouse_wheel() {
        struct NoWheelHost {
            wheel_calls: usize,
            drags: usize,
            clicks: usize,
        }
        impl PathingHost for NoWheelHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) { self.clicks += 1; }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) { self.drags += 1; }
            fn mouse_wheel(&mut self, _: i32) { self.wheel_calls += 1; }
            fn mouse_wheel_zoom(&mut self, _: i32) { self.wheel_calls += 1; }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = NoWheelHost { wheel_calls: 0, drags: 0, clicks: 0 };
        let _ = TpTask::capture_bigmap_after_zoom_to(&mut host, 1920, 1080, 3.20, 2.75, 0).unwrap();
        let _ = TpTask::capture_bigmap_after_blind_slider_zoom(&mut host, 1920, 1080, 5.9, 0).unwrap();
        assert_eq!(host.wheel_calls, 0, "bigmap zoom must NEVER call mouse_wheel or mouse_wheel_zoom");
        assert!(host.drags >= 2, "expected slider drag calls");
        assert_eq!(host.clicks, 0, "slider track click fallback was removed (it opens the pin panel)");
    }

    #[test]
    fn held_drag_waits_for_canvas_settle_and_always_releases_left_button() {
        struct HeldDragMockHost {
            down_count: usize,
            up_count: usize,
            moves: usize,
            sample_seq: usize,
        }
        impl PathingHost for HeldDragMockHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                assert_eq!(self.down_count, self.up_count + 1, "must hold left button during SIFT locate!");
                Ok(Some(BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 5000.0,
                        game_tl_y: 10000.0,
                        game_br_x: 100.0,
                        game_br_y: 7200.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 80,
                }))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) { self.moves += 1; }
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) { self.down_count += 1; }
            fn mouse_left_up(&mut self) { self.up_count += 1; }
            fn supports_held_drag(&self) -> bool { true }
            fn sample_bigmap_canvas(&mut self) -> Result<Option<Vec<[u8; 3]>>, String> {
                self.sample_seq += 1;
                // 0: 初始带纹理画布 -> 1: 运动后画布 -> 2..: 静止
                let base = if self.sample_seq == 1 { 40u8 } else { 120u8 };
                let out = (0..48)
                    .map(|i| [base.wrapping_add((i * 5) as u8), base, 80])
                    .collect();
                Ok(Some(out))
            }
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = HeldDragMockHost {
            down_count: 0,
            up_count: 0,
            moves: 0,
            sample_seq: 0,
        };
        let (obs, no_motion) =
            super::execute_held_bigmap_drag(&mut host, 1500, 300, 300, 700, 6.0, 1265.0).unwrap();
        assert!(!no_motion);
        assert!(obs.is_some());
        assert_eq!(host.down_count, 1);
        assert_eq!(host.up_count, 1, "left button must be released after brake hold");
        assert!(host.moves >= 16, "expected cosine steps for 1265px drag, got {}", host.moves);
    }

    #[test]
    fn scale_bigmap_projection_matches_predict_post_zoom_click() {
        let proj = crate::planner::BigMapProjection {
            game_tl_x: 10360.8,
            game_tl_y: 7373.2,
            game_br_x: 5491.3,
            game_br_y: 4634.1,
            frame_width: 1920,
            frame_height: 1080,
        };
        let z0 = crate::planner::estimate_bigmap_zoom_level(&proj);
        let z1 = 3.20;
        let scaled = super::scale_bigmap_projection(&proj, z0, z1).unwrap();
        let (x0, y0) = crate::planner::project_bigmap_click(&proj, 8672.9, 5657.4).unwrap();
        let (pred_x, pred_y) = crate::planner::predict_post_zoom_click(x0, y0, 1920, 1080, z0, z1);
        let (sx, sy) = crate::planner::project_bigmap_click(&scaled, 8672.9, 5657.4).unwrap();
        assert!((sx - pred_x).abs() < 0.5 && (sy - pred_y).abs() < 0.5, "({sx},{sy}) vs ({pred_x},{pred_y})");
    }

    #[test]
    fn slider_zoom_centroid_prevents_wheel_fallback_when_sift_fails_on_sea_island() {
        struct SeaIslandHost {
            wheel_calls: usize,
            slider_reads: usize,
        }
        impl PathingHost for SeaIslandHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
                self.slider_reads += 1;
                Ok(Some(3.20))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) { self.wheel_calls += 1; }
            fn mouse_wheel_zoom(&mut self, _: i32) { self.wheel_calls += 1; }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = SeaIslandHost { wheel_calls: 0, slider_reads: 0 };
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 5.99, 3.20, 0).unwrap();
        assert!(out.obs.is_none());
        assert_eq!(out.slider_zoom, Some(3.20));
        assert_eq!(host.slider_reads, 1);
        assert_eq!(host.wheel_calls, 0, "must never fire +10 wheel when slider centroid already confirmed 3.20");
    }

    #[test]
    fn confirm_teleport_panel_prefers_exact_domain_name_over_neighbor_waypoint() {
        // 复现稻妻踏鞴砂：目标是秘境「借景之馆」(-3229.9, -3872.2)，重叠列表含「借景之馆」与「传送锚点」，
        // 必须精确点击「借景之馆」而不是误点旁边悬崖上的「传送锚点」。
        struct InazumaOverlapHost {
            clicks: Vec<(i32, i32)>,
            keys: Vec<u16>,
        }
        impl PathingHost for InazumaOverlapHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if self.clicks.is_empty() {
                    Ok(vec![
                        OcrHit { text: "借景之馆".into(), center_x: 1384, center_y: 734, confidence: 1.0 },
                        OcrHit { text: "传送锚点".into(), center_x: 1384, center_y: 807, confidence: 1.0 },
                    ])
                } else {
                    Ok(vec![OcrHit { text: "传送".into(), center_x: 1691, center_y: 1007, confidence: 1.0 }])
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let (meta, _) = crate::tp_db::find_nearest_teyvat_tp_entry(-3229.9, -3872.2, 25.0).unwrap();
        assert_eq!(meta.name, "借景之馆");
        let mut host = InazumaOverlapHost { clicks: Vec::new(), keys: Vec::new() };
        let out = TpTask::confirm_teleport_panel_ex(&mut host, Some(meta), true).unwrap();
        assert_eq!(out, ConfirmPanelOutcome::Confirmed);
        assert_eq!(host.clicks, vec![(1384, 734)], "must click 借景之馆, never 传送锚点");
        assert_eq!(host.keys, vec![super::VK_F]);
    }

    #[test]
    fn confirm_teleport_panel_rejects_blind_pick_among_duplicate_waypoints_before_max_zoom() {
        // 复现纳塔奥奇卡纳塔天蛇船：zoom=3.25 点击后弹出 3 个同名「传送锚点」，
        // 在尚未放大到底前必须返回 AmbiguousOverlap 要求拉近分离，绝不盲点第 1 个。
        struct NatlanDupHost {
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for NatlanDupHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, x0: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if x0 >= 0.70 {
                    return Ok(Vec::new());
                }
                Ok(vec![
                    OcrHit { text: "天蛇船".into(), center_x: 1368, center_y: 616, confidence: 1.0 },
                    OcrHit { text: "传送锚点".into(), center_x: 1384, center_y: 690, confidence: 1.0 },
                    OcrHit { text: "传送锚点".into(), center_x: 1384, center_y: 764, confidence: 1.0 },
                    OcrHit { text: "传送锚点".into(), center_x: 1384, center_y: 839, confidence: 1.0 },
                ])
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let (meta, _) = crate::tp_db::find_nearest_teyvat_tp_entry(10112.8, -140.5, 25.0).unwrap();
        let mut host = NatlanDupHost { clicks: Vec::new() };
        let out = TpTask::confirm_teleport_panel_ex(&mut host, Some(meta), true).unwrap();
        assert_eq!(out, ConfirmPanelOutcome::AmbiguousOverlap);
        assert!(host.clicks.is_empty(), "must not blindly click first duplicate 传送锚点");
    }

    #[test]
    fn ensure_bigmap_open_waits_out_bag_full_toast_and_retries_m_without_clicking_region() {
        // 复现 01:13:34 圣遗物背包空间不足横幅阻断前 5 次 M：
        // 必须识别满仓横幅、等待消散后发起新一轮补按 M 成功开图，绝不误点右下角地区按钮或滚轮缩放。
        struct BagFullToastHost {
            m_presses: usize,
            toast_checks: usize,
            bigmap_open: bool,
            clicks: Vec<(i32, i32)>,
            wheels: usize,
        }
        impl PathingHost for BagFullToastHost {
            fn is_cancelled(&self) -> bool { false }
            fn detect_loading(&mut self) -> Result<bool, String> {
                Ok(self.bigmap_open)
            }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(self.bigmap_open.then(|| BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 5600.0,
                        game_tl_y: 4900.0,
                        game_br_x: 3500.0,
                        game_br_y: 3700.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 120,
                }))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn capture_ocr_roi(&mut self, x0: f32, y0: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
                if x0 < 0.35 && y0 > 0.35 {
                    self.toast_checks += 1;
                    if self.toast_checks <= 2 {
                        return Ok(vec![OcrHit {
                            text: "圣遗物背包空间不足，请清理出足够的空间再试".into(),
                            center_x: 960,
                            center_y: 520,
                            confidence: 0.99,
                        }]);
                    }
                }
                Ok(Vec::new())
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) {
                if vk == super::VK_M {
                    self.m_presses += 1;
                    // 前 5 下 M 被满仓横幅吞掉，第 6 下（横幅消散后第二轮）成功打开大地图
                    if self.m_presses >= 6 {
                        self.bigmap_open = true;
                    }
                }
            }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) { self.wheels += 1; }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = BagFullToastHost {
            m_presses: 0,
            toast_checks: 0,
            bigmap_open: false,
            clicks: Vec::new(),
            wheels: 0,
        };
        let bm = TpTask::ensure_bigmap_open(&mut host, 4545.5, 4225.5).unwrap();
        assert_eq!(bm.inliers, 120);
        assert!(host.m_presses >= 6);
        assert!(host.clicks.is_empty(), "must never click region button while still in world HUD");
        assert_eq!(host.wheels, 0, "must never scroll zoom while still in world HUD");
    }

    #[test]
    fn teleport_retries_with_max_zoom_when_landing_on_wrong_neighbor_anchor() {
        // 复现纳塔落点偏离 88.3u：首次传送落地在 88u 外的错误相邻锚点时，
        // 必须触发纠偏重传（第二轮落到正确目标点）并在开图期间正确获取/释放触发器暂停守卫。
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering as AtomicOrd}};
        struct DropCounter(Arc<AtomicUsize>);
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.0.fetch_sub(1, AtomicOrd::SeqCst);
            }
        }
        struct WrongAnchorRetryHost {
            tp_count: usize,
            active_pauses: Arc<AtomicUsize>,
            pause_acquires: usize,
            minimap_calls: usize,
        }
        impl PathingHost for WrongAnchorRetryHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn pause_realtime_triggers(&mut self) -> Option<Box<dyn std::any::Any>> {
                self.pause_acquires += 1;
                self.active_pauses.fetch_add(1, AtomicOrd::SeqCst);
                Some(Box::new(DropCounter(self.active_pauses.clone())))
            }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> {
                self.minimap_calls += 1;
                // 第 1 次传送稳定落在 88.3u 外的错误锚点；第 2 次重传落在正确锚点
                let (gx, gy) = if self.tp_count <= 1 {
                    (10067.8, -216.5)
                } else {
                    (10113.1, -139.8)
                };
                Ok(Some(MinimapObservation {
                    game_x: gx,
                    game_y: gy,
                    confidence: 0.92,
                    camera_angle: 0.0,
                    camera_confidence: 0.9,
                    motion: crate::executor::MotionStatus::Normal,
                }))
            }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(BigMapObservation {
                    projection: crate::planner::BigMapProjection {
                        game_tl_x: 10520.0,
                        game_tl_y: 80.0,
                        game_br_x: 9706.0,
                        game_br_y: -378.0,
                        frame_width: 1920,
                        frame_height: 1080,
                    },
                    inliers: 180,
                }))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1486, 1008)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) {
                if vk == super::VK_F {
                    self.tp_count += 1;
                }
            }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let active_pauses = Arc::new(AtomicUsize::new(0));
        let mut host = WrongAnchorRetryHost {
            tp_count: 0,
            active_pauses: active_pauses.clone(),
            pause_acquires: 0,
            minimap_calls: 0,
        };
        TpTask::teleport(&mut host, 10112.8, -140.5).unwrap();
        assert_eq!(host.tp_count, 2, "must automatically re-teleport once after landing on wrong neighbor");
        assert_eq!(host.pause_acquires, 2);
        assert_eq!(active_pauses.load(AtomicOrd::SeqCst), 0, "trigger pause guard must drop cleanly");
    }

    fn make_zoom_obs(center: (f64, f64), zoom: f32, inliers: usize) -> BigMapObservation {
        let half_w = 960.0 * zoom / 2.361;
        let half_h = 540.0 * zoom / 2.361;
        BigMapObservation {
            projection: crate::planner::BigMapProjection {
                game_tl_x: center.0 as f32 + half_w,
                game_tl_y: center.1 as f32 + half_h,
                game_br_x: center.0 as f32 - half_w,
                game_br_y: center.1 as f32 - half_h,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers,
        }
    }

    #[test]
    fn very_short_zoom_uses_single_wheel_notch_while_close_exits_early_and_blind_uses_slider() {
        struct ZoomPolicyHost {
            wheel_notches: Vec<i32>,
            drags: usize,
            clicks: usize,
            moves: Vec<(i32, i32)>,
            slider_zoom: Option<f32>,
            next_obs: Option<BigMapObservation>,
        }
        impl PathingHost for ZoomPolicyHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(self.next_obs) }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> { Ok(self.slider_zoom) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, x: i32, y: i32) { self.moves.push((x, y)); }
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) { self.clicks += 1; }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) { self.drags += 1; }
            fn mouse_wheel(&mut self, n: i32) { self.wheel_notches.push(n); }
            fn mouse_wheel_zoom(&mut self, n: i32) { self.wheel_notches.push(n); }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        // 1. 入口已接近目标 (|3.12 - 3.20| = 0.08 < 0.12)：直接早退，零滚轮、零拖拽、零点击
        let mut host = ZoomPolicyHost {
            wheel_notches: Vec::new(),
            drags: 0,
            clicks: 0,
            moves: Vec::new(),
            slider_zoom: None,
            next_obs: None,
        };
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 3.20, 3.12, 0).unwrap();
        assert!(out.obs.is_none());
        assert_eq!(out.slider_zoom, Some(3.20));
        assert!(host.wheel_notches.is_empty());
        assert_eq!(host.drags, 0);
        assert_eq!(host.clicks, 0);

        // 2. 极短单格放大 (3.20 -> 3.00, Δ=0.20)：居中后仅发 1 次 +1 滚轮，不走滑块
        host.next_obs = Some(make_zoom_obs((0.0, 0.0), 3.02, 20));
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 3.20, 3.00, 0).unwrap();
        assert!(out.obs.is_some());
        assert_eq!(host.wheel_notches, vec![1], "expected single +1 notch for short zoom-in");
        assert_eq!(host.moves.last(), Some(&(960, 540)));
        assert_eq!(host.drags, 0);
        assert_eq!(host.clicks, 0);

        // 3. 极短单格缩小 (3.00 -> 3.25, Δ=0.25)：仅发 1 次 -1 滚轮
        host.wheel_notches.clear();
        host.next_obs = Some(make_zoom_obs((0.0, 0.0), 3.22, 18));
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 3.00, 3.25, 0).unwrap();
        assert!(out.obs.is_some());
        assert_eq!(host.wheel_notches, vec![-1], "expected single -1 notch for short zoom-out");
        assert_eq!(host.drags, 0);

        // 4. 盲缩放即使实测滑块距目标仅 0.20 (5.70 -> 5.90)，也严禁滚轮，必须走左侧滑块
        host.wheel_notches.clear();
        host.slider_zoom = Some(5.70);
        host.next_obs = None;
        let _ = TpTask::capture_bigmap_after_blind_slider_zoom(&mut host, 1920, 1080, 5.90, 0).unwrap();
        assert!(host.wheel_notches.is_empty(), "blind zoom must never use wheel");
        assert!(host.drags >= 1, "blind zoom must use slider drag");
    }

    #[test]
    fn held_drag_slider_zoom_path_drags_handle_and_centers_cursor() {
        struct HeldSliderHost {
            events: Vec<String>,
            sample_seq: usize,
            zoom: f32,
        }
        impl PathingHost for HeldSliderHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn supports_held_drag(&self) -> bool { true }
            fn sample_bigmap_canvas(&mut self) -> Result<Option<Vec<[u8; 3]>>, String> {
                self.sample_seq += 1;
                let base = if self.sample_seq == 1 { 30u8 } else { 150u8 };
                Ok(Some((0..48).map(|i| [base.wrapping_add((i * 3) as u8), base, 90]).collect()))
            }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.events.push("capture_bigmap".into());
                Ok(Some(make_zoom_obs((5000.0, 2000.0), self.zoom, 65)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, x: i32, y: i32) {
                self.events.push(format!("move({x},{y})"));
                if x < 80 && self.events.iter().any(|e| e == "left_down") && !self.events.iter().any(|e| e == "left_up") {
                    let t = ((y as f32 - 468.0) / (612.0 - 468.0)).clamp(0.0, 1.0);
                    self.zoom = 1.0 + t * 5.0;
                }
            }
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) { self.events.push("left_down".into()); }
            fn mouse_left_up(&mut self) { self.events.push("left_up".into()); }
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.events.push(format!("click({x},{y})")); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) { self.events.push("raw_drag".into()); }
            fn mouse_wheel(&mut self, n: i32) { self.events.push(format!("wheel({n})")); }
            fn mouse_wheel_zoom(&mut self, n: i32) { self.events.push(format!("wheel({n})")); }
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = HeldSliderHost {
            events: Vec::new(),
            sample_seq: 0,
            zoom: 5.90,
        };
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 5.90, 2.40, 0).unwrap();
        let bm = out.obs.expect("expected converged bigmap obs");
        let after_z = crate::planner::estimate_bigmap_zoom_level(&bm.projection);
        assert!((after_z - 2.40).abs() < 0.1, "got {after_z}");
        let idx_down = host.events.iter().position(|e| e == "left_down").unwrap();
        let idx_up = host.events.iter().position(|e| e == "left_up").unwrap();
        let idx_center = host.events.iter().position(|e| e == "move(960,540)").unwrap();
        let idx_cap = host.events.iter().position(|e| e == "capture_bigmap").unwrap();
        assert!(idx_down < idx_up && idx_up < idx_center && idx_center < idx_cap, "{:?}", host.events);
        assert!(!host.events.iter().any(|e| e.starts_with("click(") || e.starts_with("wheel(")), "{:?}", host.events);
    }

    #[test]
    fn slider_zoom_filters_low_inliers_on_drag_and_track_click_without_polluting_attempt_zoom() {
        struct LowInlierPollutionHost {
            captures: usize,
            slider_reads: usize,
            drag_starts: Vec<(i32, i32)>,
            clicks: Vec<(i32, i32)>,
            current_down: bool,
            last_move: (i32, i32),
        }
        impl PathingHost for LowInlierPollutionHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn supports_held_drag(&self) -> bool { true }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.captures += 1;
                // 全部返回 inliers=5 (<7) 且带有伪造的极小 zoom=1.10：必须被过滤，不得污染 attempt_cur_zoom 或被当作有效结果！
                Ok(Some(make_zoom_obs((0.0, 0.0), 1.10, 5)))
            }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
                self.slider_reads += 1;
                // 拖拽期间质心仍停在 5.90（未动）；轨道直点后质心到达 2.40。
                if self.clicks.is_empty() {
                    Ok(Some(5.90))
                } else {
                    Ok(Some(2.40))
                }
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, x: i32, y: i32) { self.last_move = (x, y); }
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) {
                self.current_down = true;
                self.drag_starts.push(self.last_move);
            }
            fn mouse_left_up(&mut self) { self.current_down = false; }
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = LowInlierPollutionHost {
            captures: 0,
            slider_reads: 0,
            drag_starts: Vec::new(),
            clicks: Vec::new(),
            current_down: false,
            last_move: (0, 0),
        };
        let out = TpTask::capture_bigmap_after_zoom_to_ex(&mut host, 1920, 1080, 5.90, 2.40, 0).unwrap();
        assert!(out.obs.is_none(), "inliers < 7 must be filtered on drag");
        assert_eq!(out.slider_zoom, Some(5.90), "must fall through to slider centroid read");
        assert_eq!(host.drag_starts.len(), 2, "must attempt both held drags");
        // 第二次补拖起点应来自真实质心 5.90（y=609），绝不是被低内点伪匹配污染的 1.10（y=471）
        let expected_y = slider_client_pos(5.90, 1920, 1080).1;
        assert_eq!(host.drag_starts[1].1, expected_y, "attempt_cur_zoom must not be polluted by inliers < 7");
        assert!(host.clicks.is_empty(), "track-click fallback must not exist");
    }

    #[test]
    fn slider_zoom_edge_bias_without_convergence_continues_retry_and_track_click() {
        // 复现贴边起点偏置 6.00 -> 5.82 (Δ=0.18)：绝不能骗过有效缩放判定半途误判成功，
        // 必须继续第 2 次补拖，若仍未收敛则走轨道直点兜底，且反向位移同样被拒收。
        assert!(!super::is_zoom_progress_sufficient(6.00, 5.82, 2.40));
        assert!(!super::is_zoom_progress_sufficient(3.00, 3.60, 2.00)); // 反向
        assert!(!super::is_zoom_progress_sufficient(2.80, 2.79, 2.40)); // 噪声未动
        assert!(super::is_zoom_progress_sufficient(6.00, 4.10, 2.40));  // >=50% 行程
        assert!(super::is_zoom_progress_sufficient(6.00, 2.80, 2.40));  // 距目标 <=0.45

        struct EdgeBiasHost {
            drags: usize,
            clicks: Vec<(i32, i32)>,
            succeed_on_second_drag: bool,
            zoom: f32,
        }
        impl PathingHost for EdgeBiasHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn supports_held_drag(&self) -> bool { true }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(make_zoom_obs((0.0, 0.0), self.zoom, 50)))
            }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> { Ok(Some(self.zoom)) }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) {
                self.drags += 1;
                if self.drags == 1 {
                    self.zoom = 5.82; // 贴边起点偏置，仅移 0.18，未收敛
                } else if self.succeed_on_second_drag {
                    self.zoom = 2.45;
                } else {
                    self.zoom = 5.65; // 第二次仍未收敛
                }
            }
            fn mouse_left_up(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) {
                self.clicks.push((x, y));
                self.zoom = 2.40;
            }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        // Case A: 第 1 次贴边偏置未收敛 -> 第 2 次补拖收敛，无需直点
        let mut host_a = EdgeBiasHost { drags: 0, clicks: Vec::new(), succeed_on_second_drag: true, zoom: 6.00 };
        let out_a = TpTask::capture_bigmap_after_zoom_to_ex(&mut host_a, 1920, 1080, 6.00, 2.40, 0).unwrap();
        assert_eq!(host_a.drags, 2);
        assert!(host_a.clicks.is_empty());
        assert!((crate::planner::estimate_bigmap_zoom_level(&out_a.obs.unwrap().projection) - 2.45).abs() < 0.05);

        // Case B: 两次均未收敛 -> 不再直点轨道，返回最后一次真实观测
        let mut host_b = EdgeBiasHost { drags: 0, clicks: Vec::new(), succeed_on_second_drag: false, zoom: 6.00 };
        let out_b = TpTask::capture_bigmap_after_zoom_to_ex(&mut host_b, 1920, 1080, 6.00, 2.40, 0).unwrap();
        assert_eq!(host_b.drags, 2);
        assert!(host_b.clicks.is_empty());
        assert!((crate::planner::estimate_bigmap_zoom_level(&out_b.obs.unwrap().projection) - 5.65).abs() < 0.05);
    }

    #[test]
    fn should_zoom_out_for_pan_accepts_low_inliers_and_slider_zoom_projection_update() {
        struct PanZoomOutHost {
            view_center: (f64, f64),
            zoom: f32,
            return_none_on_zoom_out: bool,
            zoom_out_inliers: usize,
            zoom_before_first_drag: Option<f32>,
            zoomed_out: bool,
        }
        impl PathingHost for PanZoomOutHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                if self.return_none_on_zoom_out && self.zoomed_out && self.zoom_before_first_drag.is_none() {
                    return Ok(None);
                }
                let inliers = if self.zoomed_out && self.zoom_before_first_drag.is_none() {
                    self.zoom_out_inliers
                } else {
                    80
                };
                Ok(Some(make_zoom_obs(self.view_center, self.zoom, inliers)))
            }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
                Ok(Some(self.zoom))
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1600, 960)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
                if x1 == x2 && x1 < 80 {
                    let t = ((y2 as f32 - 468.0) / (612.0 - 468.0)).clamp(0.0, 1.0);
                    let next = 1.0 + t * 5.0;
                    if next > self.zoom + 0.5 {
                        self.zoomed_out = true;
                    }
                    self.zoom = next;
                } else {
                    if self.zoom_before_first_drag.is_none() {
                        self.zoom_before_first_drag = Some(self.zoom);
                    }
                    let scale = self.zoom as f64 / 2.361;
                    self.view_center.0 += (x2 - x1) as f64 * scale;
                    self.view_center.1 += (y2 - y1) as f64 * scale;
                }
            }
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        // Case A: 缩小时 SIFT 返回 inliers=8 (7..11) 应被接受并先拉远到 >=5.0 再拖图
        let mut host_a = PanZoomOutHost {
            view_center: (10416.8, 1657.9),
            zoom: 2.53,
            return_none_on_zoom_out: false,
            zoom_out_inliers: 8,
            zoom_before_first_drag: None,
            zoomed_out: false,
        };
        let bm_a = make_zoom_obs(host_a.view_center, host_a.zoom, 100);
        TpTask::select_and_confirm_teleport(&mut host_a, bm_a, 13616.8, 380.3).unwrap();
        assert!(host_a.zoom_before_first_drag.unwrap_or(0.0) >= 5.0);

        // Case B: 缩小时 SIFT 返回 None，结合 slider_zoom 更新投影后再按 zoom≈5.9 拖图
        let mut host_b = PanZoomOutHost {
            view_center: (10416.8, 1657.9),
            zoom: 2.53,
            return_none_on_zoom_out: true,
            zoom_out_inliers: 0,
            zoom_before_first_drag: None,
            zoomed_out: false,
        };
        let bm_b = make_zoom_obs(host_b.view_center, host_b.zoom, 100);
        TpTask::select_and_confirm_teleport(&mut host_b, bm_b, 13616.8, 380.3).unwrap();
        assert!(host_b.zoom_before_first_drag.unwrap_or(0.0) >= 5.0);
    }

    #[test]
    fn teleport_arrival_uses_500ms_landing_settle_buffer() {
        struct LandingSleepHost {
            sleeps_after_minimap: Vec<u64>,
            saw_minimap_hit: bool,
        }
        impl PathingHost for LandingSleepHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> {
                self.saw_minimap_hit = true;
                Ok(Some(MinimapObservation {
                    game_x: 100.0,
                    game_y: 200.0,
                    confidence: 0.95,
                    camera_angle: 0.0,
                    camera_confidence: 0.9,
                    motion: crate::executor::MotionStatus::Normal,
                }))
            }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(make_zoom_obs((100.0, 200.0), 2.4, 80)))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { self.capture_bigmap() }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1600, 960)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, ms: u64) {
                if self.saw_minimap_hit {
                    self.sleeps_after_minimap.push(ms);
                }
            }
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = LandingSleepHost {
            sleeps_after_minimap: Vec::new(),
            saw_minimap_hit: false,
        };
        TpTask::teleport(&mut host, 100.0, 200.0).unwrap();
        assert_eq!(host.sleeps_after_minimap, vec![500], "landing buffer must be 500ms");
    }

    #[test]
    fn preclick_icon_snap_shifts_click_and_crowding_triggers_zoom_in() {
        struct SnapAndCrowdHost {
            zoom: f32,
            snap_calls: usize,
            zoom_drags: usize,
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for SnapAndCrowdHost {
            fn is_cancelled(&self) -> bool { false }
            fn is_key_down(&self, _: u16) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn supports_held_drag(&self) -> bool { true }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(make_zoom_obs((100.0, 200.0), self.zoom, 60)))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn snap_bigmap_teleport_icon(&mut self, cx: f32, cy: f32) -> Result<crate::executor::BigMapIconSnap, String> {
                self.snap_calls += 1;
                if self.snap_calls == 1 {
                    Ok(crate::executor::BigMapIconSnap {
                        snapped_center: Some((cx.round() as i32, cy.round() as i32)),
                        nearby_icon_count: 2,
                        min_icon_dist_1080: Some(28.0),
                    })
                } else {
                    Ok(crate::executor::BigMapIconSnap {
                        snapped_center: Some((cx.round() as i32 + 6, cy.round() as i32 - 4)),
                        nearby_icon_count: 1,
                        min_icon_dist_1080: None,
                    })
                }
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1490, 1008)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) {
                self.zoom_drags += 1;
                self.zoom = 1.0;
            }
            fn mouse_left_up(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) {
                self.clicks.push((x, y));
            }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = SnapAndCrowdHost {
            zoom: 1.9,
            snap_calls: 0,
            zoom_drags: 0,
            clicks: Vec::new(),
        };
        let obs = make_zoom_obs((100.0, 200.0), 1.9, 60);
        let (cx, cy) = crate::planner::project_bigmap_click(&obs.projection, 100.0, 200.0).unwrap();
        let _ = TpTask::select_and_confirm_teleport(&mut host, obs, 100.0, 200.0).unwrap();
        assert_eq!(host.zoom_drags, 1, "crowded icons must trigger one zoom-in before clicking");
        assert_eq!(host.clicks.len(), 1);
        assert_eq!(host.clicks[0], (cx.round() as i32 + 6, cy.round() as i32 - 4), "click must snap to detected icon center");
    }

    #[test]
    fn teleport_dry_run_verifies_panel_and_closes_without_pressing_f() {
        struct DryRunHost {
            keys: Vec<u16>,
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for DryRunHost {
            fn is_cancelled(&self) -> bool { false }
            fn is_key_down(&self, _: u16) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(make_zoom_obs((100.0, 200.0), 1.5, 60)))
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1490, 1008)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, vk: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> {
                self.keys.push(vk);
                Ok(())
            }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, vk: u16, _: u64) { self.keys.push(vk); }
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) {}
            fn mouse_left_up(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        let mut host = DryRunHost { keys: Vec::new(), clicks: Vec::new() };
        TpTask::teleport_dry_run(&mut host, 100.0, 200.0).unwrap();
        assert_eq!(host.clicks.len(), 1, "must click target waypoint to open right panel");
        assert!(!host.keys.contains(&super::VK_F), "dry run must never press F to teleport");
        assert_eq!(host.keys.last().copied(), Some(super::VK_ESCAPE), "dry run must close right panel with ESC");
    }

    #[test]
    fn fuzzy_tp_name_match_handles_minor_ocr_typos_without_false_positives() {
        let target = TpTask::normalize_teleport_ocr("「聚所·叮铃哐啷蛋卷工坊」");
        let ocr_typo = TpTask::normalize_teleport_ocr("「聚所·叮铃唯哪蛋卷工坊」");
        let unrelated = TpTask::normalize_teleport_ocr("爱诺的家");
        let waypoint = TpTask::normalize_teleport_ocr("传送锚点");
        assert!(TpTask::is_fuzzy_tp_name_match(&ocr_typo, &target));
        assert!(!TpTask::is_fuzzy_tp_name_match(&unrelated, &target));
        assert!(!TpTask::is_fuzzy_tp_name_match(&waypoint, &target));
    }

    #[test]
    fn off_center_dense_target_drags_first_then_zooms_once_to_target() {
        // 影蚀的遗伤 (3669.8, 8898.8) 最近邻约 38.8u，推荐缩放约 1.53（< 2.4）。
        // 从 zoom=2.45 且目标位于右上安全区边缘出发：放大到 1.53 会出界，
        // 必须先拖拽进安全框，再一次性缩放到目标倍率，不得先半缩到 target+0.35。
        let tp = (3669.8_f64, 8898.8_f64);
        let rec_zoom = crate::planner::recommended_bigmap_click_zoom(tp.0, tp.1, true);
        assert!(rec_zoom > 1.2 && rec_zoom < 2.0, "expected dense rec_zoom, got {rec_zoom}");

        struct DragThenZoomHost {
            center: (f64, f64),
            zoom: f32,
            events: Vec<&'static str>,
            zoom_targets: Vec<f32>,
            clicks: Vec<(i32, i32)>,
        }
        impl PathingHost for DragThenZoomHost {
            fn is_cancelled(&self) -> bool { false }
            fn is_key_down(&self, _: u16) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn supports_held_drag(&self) -> bool { false }
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                Ok(Some(make_zoom_obs(self.center, self.zoom, 60)))
            }
            fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
                self.capture_bigmap()
            }
            fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
                Ok(Some(self.zoom))
            }
            fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
                Ok(Some((1490, 1008)))
            }
            fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> { Ok(Vec::new()) }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, _: u64) {}
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_move_client(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_down(&mut self) {}
            fn mouse_left_up(&mut self) {}
            fn mouse_left_click_client(&mut self, x: i32, y: i32) { self.clicks.push((x, y)); }
            fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
                self.mouse_drag_client_raw(x1, y1, x2, y2, 1, 0, 0);
            }
            fn mouse_drag_client_raw(&mut self, x1: i32, y1: i32, x2: i32, y2: i32, _: u32, _: u64, _: u64) {
                if x1 <= 100 {
                    self.events.push("zoom");
                    let t = ((y2 as f32 - super::SLIDER_TOP_Y_1080)
                        / (super::SLIDER_BOTTOM_Y_1080 - super::SLIDER_TOP_Y_1080))
                        .clamp(0.0, 1.0);
                    let z = 1.0 + 5.0 * t;
                    self.zoom = z;
                    self.zoom_targets.push(z);
                } else {
                    self.events.push("drag");
                    let obs = make_zoom_obs(self.center, self.zoom, 60);
                    let dx_px = (x2 - x1) as f32;
                    let dy_px = (y2 - y1) as f32;
                    let g_per_px_x = (obs.projection.game_br_x - obs.projection.game_tl_x) / obs.projection.frame_width as f32;
                    let g_per_px_y = (obs.projection.game_br_y - obs.projection.game_tl_y) / obs.projection.frame_height as f32;
                    self.center.0 -= (dx_px * g_per_px_x) as f64;
                    self.center.1 -= (dy_px * g_per_px_y) as f64;
                }
            }
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }

        // 让初始投影把目标放在屏幕右上安全区边缘 (约 (1726, 147))，复现 p26700 task=66。
        let initial_obs = make_zoom_obs((0.0, 0.0), 2.45, 60);
        let gx_per_px = (initial_obs.projection.game_br_x - initial_obs.projection.game_tl_x) / 1920.0;
        let gy_per_px = (initial_obs.projection.game_br_y - initial_obs.projection.game_tl_y) / 1080.0;
        let start_center = (
            tp.0 - ((1726.0 - 960.0) * gx_per_px) as f64,
            tp.1 - ((147.0 - 540.0) * gy_per_px) as f64,
        );
        let start_obs = make_zoom_obs(start_center, 2.45, 60);
        let (sx, sy) = crate::planner::project_bigmap_click(&start_obs.projection, tp.0, tp.1).unwrap();
        assert!(crate::planner::is_bigmap_click_in_safe_zone(sx, sy, 1920, 1080), "start ({sx},{sy}) must be in safe zone");
        let (px, py) = crate::planner::predict_post_zoom_click(sx, sy, 1920, 1080, 2.45, rec_zoom);
        assert!(!crate::planner::is_bigmap_click_in_safe_zone(px, py, 1920, 1080), "zoomed ({px},{py}) must exit safe zone");

        let mut host = DragThenZoomHost {
            center: start_center,
            zoom: 2.45,
            events: Vec::new(),
            zoom_targets: Vec::new(),
            clicks: Vec::new(),
        };
        TpTask::teleport_dry_run(&mut host, tp.0, tp.1).unwrap();
        assert_eq!(host.events, vec!["drag", "zoom"], "must drag first and zoom exactly once, got {:?}", host.events);
        assert_eq!(host.clicks.len(), 1);
        assert!(
            (host.zoom_targets[0] - rec_zoom).abs() <= 0.1,
            "must zoom directly to {rec_zoom:.2}, got {:?}",
            host.zoom_targets
        );
    }
}
