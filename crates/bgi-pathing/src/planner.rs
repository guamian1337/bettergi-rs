use std::time::{Duration, Instant};

use crate::{Waypoint, is_basic_action_supported};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigMapProjection {
    pub game_tl_x: f32,
    pub game_tl_y: f32,
    pub game_br_x: f32,
    pub game_br_y: f32,
    pub frame_width: u32,
    pub frame_height: u32,
}

#[derive(Debug, Clone)]
pub struct PlannedWaypoint {
    pub index: usize,
    pub waypoint: Waypoint,
    pub basic_action_supported: bool,
}

pub fn split_segments_by_teleport(positions: &[Waypoint]) -> Vec<Vec<PlannedWaypoint>> {
    let mut segments = Vec::new();
    let mut current = Vec::new();
    for (index, wp) in positions.iter().enumerate() {
        if wp.waypoint_type == "teleport" && !current.is_empty() {
            segments.push(current);
            current = Vec::new();
        }
        current.push(PlannedWaypoint {
            index,
            waypoint: wp.clone(),
            basic_action_supported: is_basic_action_supported(wp.action.as_deref()),
        });
    }
    if !current.is_empty() {
        segments.push(current);
    }
    segments
}

pub fn distance_2d(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    ((bx - ax).powi(2) + (by - ay).powi(2)).sqrt()
}

/// Computes target camera heading in degrees `[0, 360)` matching `CameraOrientation` (`0°=East(-x), 90°=South(-y), 180°=West(+x), 270°=North(+y)`).
pub fn target_orientation_deg(cur_x: f64, cur_y: f64, target_x: f64, target_y: f64) -> f32 {
    // Convert world delta (+x=West, +y=North) to minimap image delta (+x=East, +y=South).
    let img_dx = -(target_x - cur_x);
    let img_dy = -(target_y - cur_y);
    if img_dx.abs() < 1e-6 && img_dy.abs() < 1e-6 {
        return 0.0;
    }
    (img_dy.atan2(img_dx).to_degrees().rem_euclid(360.0)) as f32
}

/// Signed shortest delta `(cur - target)` in `[-180, 180)`, matching `CameraRotateTask.cs`.
pub fn signed_angle_diff_deg(current_deg: f32, target_deg: f32) -> f32 {
    (current_deg - target_deg + 540.0).rem_euclid(360.0) - 180.0
}

/// Converts heading error to horizontal mouse delta matching `CameraRotateTask.cs`.
pub fn turn_mouse_dx(diff_deg: f32, dpi_scale: f32) -> i32 {
    let abs = diff_deg.abs();
    if abs < 0.4 {
        return 0;
    }
    let ratio = if abs > 90.0 {
        4.0
    } else if abs > 30.0 {
        3.0
    } else if abs > 5.0 {
        2.0
    } else {
        1.0
    };
    (-ratio * diff_deg * dpi_scale.max(0.5)).round() as i32
}

/// Projects a Genshin world `(target_x, target_y)` to client pixel coordinates `(x, y)` inside `proj`.
pub fn project_bigmap_click(
    proj: &BigMapProjection,
    target_x: f64,
    target_y: f64,
) -> Option<(f32, f32)> {
    let span_x = (proj.game_br_x - proj.game_tl_x) as f64;
    let span_y = (proj.game_br_y - proj.game_tl_y) as f64;
    if span_x.abs() < 1.0 || span_y.abs() < 1.0 || proj.frame_width == 0 || proj.frame_height == 0 {
        return None;
    }
    let u = (target_x - proj.game_tl_x as f64) / span_x;
    let v = (target_y - proj.game_tl_y as f64) / span_y;
    Some((
        (u * proj.frame_width as f64) as f32,
        (v * proj.frame_height as f64) as f32,
    ))
}

pub fn is_bigmap_click_in_safe_zone(x: f32, y: f32, width: u32, height: u32) -> bool {
    let w = width as f32;
    let h = height as f32;
    let scale = (w / 1920.0).min(h / 1080.0).max(0.25);
    // 实测 av1_1798395008：1080p 顶部浓缩/原粹树脂+深渊/剧诗+关闭按钮占 y=0..105（x=870..1920），
    // 左侧缩放滑块占 x=0..135，右侧分层按钮占 x=w-120..w，底部地区/UID 占 y=h-100..h。
    let left = 135.0 * scale;
    let right = w - 120.0 * scale;
    let top = 115.0 * scale;
    let bottom = h - 100.0 * scale;
    if x < left || x > right || y < top || y > bottom {
        return false;
    }
    !hits_bigmap_ui_danger(x, y, w, h)
}

/// Estimates Genshin big-map zoom level (~1.0 zoomed in .. ~6.0 zoomed out)
/// using the 1080p baseline `MapScaleFactor = 2.361` (`span_y ≈ 1080 * zoom / 2.361`).
pub fn estimate_bigmap_zoom_level(proj: &BigMapProjection) -> f32 {
    let span_y = (proj.game_tl_y - proj.game_br_y).abs();
    let span_x = (proj.game_tl_x - proj.game_br_x).abs();
    if span_y > 1.0 {
        span_y * 2.361 / 1080.0
    } else {
        span_x * 2.361 / 1920.0
    }
}

/// Predicts where `(click_x, click_y)` will move on screen when zooming centered at `(width/2, height/2)`
/// from `current_zoom` to `target_zoom`.
pub fn predict_post_zoom_click(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    current_zoom: f32,
    target_zoom: f32,
) -> (f32, f32) {
    if !current_zoom.is_finite() || !target_zoom.is_finite() || target_zoom <= 0.05 {
        return (click_x, click_y);
    }
    let scale = current_zoom / target_zoom;
    let half_w = width as f32 * 0.5;
    let half_h = height as f32 * 0.5;
    (
        half_w + (click_x - half_w) * scale,
        half_h + (click_y - half_h) * scale,
    )
}

/// Returns `(x1, y1, x2, y2)` client drag coordinates to pull `(click_x, click_y)` toward screen center.
pub fn compute_bigmap_drag(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
) -> (i32, i32, i32, i32) {
    compute_bigmap_drag_with_gain(click_x, click_y, width, height, None)
}

/// 带非对称损失（Newsvendor）余量补偿的拖拽规划：
/// 欠拖 10px 的代价是 `+465ms`（多拖整整一步），而过拖 `120px` 的代价仅约 `+10ms`；
/// 传入 `eff_gain`（如高倍 `0.85` / 中低倍 `0.72`）时按 `1/eff_gain` 适度放大单步位移
/// （额外补偿上限 `160px * scale`，且不超出满屏跨度）。
pub fn compute_bigmap_drag_with_gain(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    eff_gain: Option<f64>,
) -> (i32, i32, i32, i32) {
    let comp = match eff_gain {
        Some(g) if g > 0.5 && g < 0.999 => DragCompensation::Gain(g),
        _ => DragCompensation::None,
    };
    compute_bigmap_drag_inner(click_x, click_y, width, height, comp)
}

/// 仿射死区阻尼模型的拖拽规划（对齐 GeminiTeleport：`actualPx = slope * (intentPx - deadzone)`）：
/// 按 `intentPx = needPx / slope + deadzone` 精确补偿起手静摩擦死区与滑动斜率，短拖与长拖同样准确。
pub fn compute_bigmap_drag_affine(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    slope: f64,
    deadzone_px: f64,
) -> (i32, i32, i32, i32) {
    let s = slope.clamp(0.65, 1.15);
    let dz = deadzone_px.clamp(0.0, 120.0);
    compute_bigmap_drag_inner(
        click_x,
        click_y,
        width,
        height,
        DragCompensation::Affine {
            slope: s,
            deadzone_px: dz,
        },
    )
}

/// 计算将 `(click_x, click_y)` 拖入「目标缩放安全区矩形」内的最近停靠点（含 80px 余量防欠拖多一步）。
/// - 当 `cur_zoom <= target_click_zoom`（无需再放大）时，直接停在当前安全区最近边缘；
/// - 当 `cur_zoom > target_click_zoom`（待放大）时，将目标缩放的安全区按 `target/cur` 缩回屏幕中心附近，
///   确保一步到位落进安全区，同时比拖到正中心减少 200~760px 无效位移。
pub fn safe_zone_drag_target(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    cur_zoom: f32,
    target_click_zoom: f32,
) -> (f32, f32) {
    let w = (width.max(320)) as f32;
    let h = (height.max(240)) as f32;
    let scale = (w / 1920.0).min(h / 1080.0).max(0.25);
    let half_w = w * 0.5;
    let half_h = h * 0.5;
    let zoom_out_ratio = if cur_zoom.is_finite()
        && target_click_zoom.is_finite()
        && cur_zoom > target_click_zoom
        && cur_zoom > 0.1
    {
        (target_click_zoom / cur_zoom).clamp(0.15, 1.0)
    } else {
        1.0
    };
    // 当需要放大时，将拖拽误差余量（38px）直接扣在 cur_zoom 空间：
    // 因为放大后会按 cur_zoom / landing_zoom 放大误差；不放大时保留常规 120px 内缩余量。
    let (min_tx, max_tx, min_ty, max_ty) = if zoom_out_ratio < 1.0 {
        let z_left = 142.0 * scale;
        let z_right = w - 152.0 * scale;
        let z_top = 122.0 * scale;
        let z_bottom = h - 102.0 * scale;
        let err_px = 38.0 * scale;
        (
            (half_w + (z_left - half_w) * zoom_out_ratio + err_px).min(half_w),
            (half_w + (z_right - half_w) * zoom_out_ratio - err_px).max(half_w),
            (half_h + (z_top - half_h) * zoom_out_ratio + err_px).min(half_h),
            (half_h + (z_bottom - half_h) * zoom_out_ratio - err_px).max(half_h),
        )
    } else {
        let margin = 120.0 * scale;
        (
            (135.0 * scale + margin).min(half_w),
            (w - 120.0 * scale - margin).max(half_w),
            (115.0 * scale + margin).min(half_h),
            (h - 100.0 * scale - margin).max(half_h),
        )
    };

    let mut tx = click_x.clamp(min_tx, max_tx);
    let mut ty = click_y.clamp(min_ty, max_ty);

    // 若目标点已落在内缩框内（通常因贴近四角 HUD 危险区），回退至屏幕中心确保脱出。
    if (tx - click_x).hypot(ty - click_y) < 1.0 {
        return (half_w, half_h);
    }

    // 校验放大后预测落点（以及叠加 cur_zoom 误差角点）不踩 HUD 危险矩形；若命中则向中心微收。
    let check_zoom = if zoom_out_ratio < 1.0 {
        target_click_zoom
    } else {
        cur_zoom
    };
    let check_err = if zoom_out_ratio < 1.0 { 38.0 * scale } else { 0.0 };
    for _ in 0..10 {
        let corners = [
            (tx, ty),
            (tx - check_err, ty - check_err),
            (tx + check_err, ty - check_err),
            (tx - check_err, ty + check_err),
            (tx + check_err, ty + check_err),
        ];
        let all_safe = corners.into_iter().all(|(cx_t, cy_t)| {
            let (px, py) = predict_post_zoom_click(cx_t, cy_t, width, height, cur_zoom, check_zoom);
            is_bigmap_click_in_safe_zone(px, py, width, height)
        });
        if all_safe {
            break;
        }
        tx = tx + (half_w - tx) * 0.25;
        ty = ty + (half_h - ty) * 0.25;
    }
    (tx, ty)
}

#[derive(Debug, Clone, Copy)]
enum DragCompensation {
    None,
    Gain(f64),
    Affine { slope: f64, deadzone_px: f64 },
}

fn compute_bigmap_drag_inner(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    comp: DragCompensation,
) -> (i32, i32, i32, i32) {
    compute_bigmap_drag_inner_to_target(click_x, click_y, width, height, None, comp)
}

fn compute_bigmap_drag_inner_to_target(
    click_x: f32,
    click_y: f32,
    width: u32,
    height: u32,
    target_opt: Option<(f32, f32)>,
    comp: DragCompensation,
) -> (i32, i32, i32, i32) {
    let w = (width.max(320)) as f32;
    let h = (height.max(240)) as f32;
    let scale = (w / 1920.0).min(h / 1080.0);

    let min_x = (125.0 * scale).clamp(40.0, w * 0.25);
    // 收紧右边界至 w-175（避开右侧 HUD 危险区 1780-pad 10 = 1770，防 task=10 x1=1768 擦边吞拖）。
    let max_x = (w - 175.0 * scale).clamp(w * 0.75, w - 40.0);
    let min_y = (115.0 * scale).clamp(36.0, h * 0.25);
    let max_y = (h - 115.0 * scale).clamp(h * 0.75, h - 36.0);

    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    let (goal_x, goal_y) = target_opt.unwrap_or((cx, cy));
    let raw_dx = goal_x - click_x;
    let raw_dy = goal_y - click_y;
    let raw_len = raw_dx.hypot(raw_dy);
    let (dx, dy) = if raw_len > 1e-3 {
        let target_len = match comp {
            DragCompensation::None => raw_len,
            DragCompensation::Gain(g) => (raw_len / g as f32).min(raw_len + 160.0 * scale),
            DragCompensation::Affine { slope, deadzone_px } => {
                (raw_len / slope as f32) + (deadzone_px as f32) * scale
            }
        };
        let k = target_len / raw_len;
        (raw_dx * k, raw_dy * k)
    } else {
        (raw_dx, raw_dy)
    };
    // 终点允许贴近屏幕边缘（松手不触发点击），由 24px 收紧至 8px，1080p 下满跨度达 ~1787x957。
    let end_margin = (8.0 * scale).clamp(4.0, 16.0);

    // 起点保持在可按下安全框内，终点允许拖至屏幕边缘（松手不触发点击）：
    // 1080p 下纵向跨度由 ~663px 提升至 ~941px (+42%)，横向由 ~1180px 提升至 ~1745px (+48%)。
    let max_span_x = if dx >= 0.0 {
        w - end_margin - min_x
    } else {
        max_x - end_margin
    };
    let max_span_y = if dy >= 0.0 {
        h - end_margin - min_y
    } else {
        max_y - end_margin
    };
    let mut scale_factor = 1.0f32;
    if dx.abs() > 1e-3 {
        scale_factor = scale_factor.min(max_span_x / dx.abs());
    }
    if dy.abs() > 1e-3 {
        scale_factor = scale_factor.min(max_span_y / dy.abs());
    }

    let step_x = dx * scale_factor;
    let step_y = dy * scale_factor;
    let sx_min = min_x.max(end_margin - step_x);
    let sx_max = max_x.min(w - end_margin - step_x);
    let sy_min = min_y.max(end_margin - step_y);
    let sy_max = max_y.min(h - end_margin - step_y);
    let mut x1 = (cx - step_x * 0.5).clamp(sx_min, sx_max.max(sx_min));
    let mut y1 = (cy - step_y * 0.5).clamp(sy_min, sy_max.max(sy_min));
    let mut x2 = x1 + step_x;
    let mut y2 = y1 + step_y;

    // Avoid top-left map UI overlay (`< 390x220` at 1080p) by shifting down/right while keeping
    // the endpoint on screen (`end_margin`), not pinned inside `max_x`/`max_y`.
    let forbid_x = 390.0 * scale;
    let forbid_y = 220.0 * scale;
    let hits_forbid = (x1 < forbid_x && y1 < forbid_y) || (x2 < forbid_x && y2 < forbid_y);
    if hits_forbid {
        let need_dy = (forbid_y + 12.0 - y1.min(y2)).max(0.0);
        let room_dy = (h - end_margin - y1.max(y2)).min(max_y - y1).max(0.0);
        let shift_y = need_dy.min(room_dy);
        y1 += shift_y;
        y2 += shift_y;

        if (x1 < forbid_x && y1 < forbid_y) || (x2 < forbid_x && y2 < forbid_y) {
            let need_dx = (forbid_x + 12.0 - x1.min(x2)).max(0.0);
            let room_dx = (w - end_margin - x1.max(x2)).min(max_x - x1).max(0.0);
            let shift_x = need_dx.min(room_dx);
            x1 += shift_x;
            x2 += shift_x;
        }
    }

    // 兜底：若起点仍落在任意 HUD 危险矩形内（如对角全屏拖拽被终点钉死在左上角），
    // 按原方向适度缩短终点并移出危险区，避免鼠标按下被 UI 吞掉。
    if hits_bigmap_ui_danger(x1, y1, w, h) {
        let (rx1, ry1, rx2, ry2) = resolve_clear_drag_start(
            x1, y1, step_x, step_y, w, h, min_x, min_y, max_x, max_y, end_margin,
        );
        x1 = rx1;
        y1 = ry1;
        x2 = rx2;
        y2 = ry2;
    }

    (
        x1.round() as i32,
        y1.round() as i32,
        x2.round() as i32,
        y2.round() as i32,
    )
}

#[derive(Debug, Clone, Copy)]
enum UiAnchor {
    TopLeft,
    LeftCenter,
    BottomLeft,
    TopRight,
    BottomRight,
    RightCenter,
    BottomCenter,
}

#[derive(Debug, Clone, Copy)]
struct UiDangerRect {
    anchor: UiAnchor,
    /// Offset from the anchor edge/center in 1080p pixels (for right/bottom anchors,
    /// this is the distance from that edge to the rect's left/top edge).
    ox: f32,
    oy: f32,
    w: f32,
    h: f32,
}

/// 1080p UI danger rectangles anchored to real HUD edges so ultrawide (21:9) and tall
/// aspect ratios stay aligned instead of stretching from top-left.
const BIGMAP_UI_DANGER_1080: &[UiDangerRect] = &[
    // Top-left title/filter (0..420, 0..220)
    UiDangerRect { anchor: UiAnchor::TopLeft, ox: 0.0, oy: 0.0, w: 420.0, h: 220.0 },
    // Left vertically centered zoom slider (0..130, 300..820)
    UiDangerRect { anchor: UiAnchor::LeftCenter, ox: 0.0, oy: -240.0, w: 130.0, h: 520.0 },
    // Bottom-left underground layer switch (0..300, 820..1080)
    UiDangerRect { anchor: UiAnchor::BottomLeft, ox: 0.0, oy: 260.0, w: 300.0, h: 260.0 },
    // Top-right resin/abyss/theater/close bar (870..1920, 0..110)
    UiDangerRect { anchor: UiAnchor::TopRight, ox: 1050.0, oy: 0.0, w: 1050.0, h: 110.0 },
    // Bottom-right region switcher (1520..1920, 920..1080)
    UiDangerRect { anchor: UiAnchor::BottomRight, ox: 400.0, oy: 160.0, w: 400.0, h: 160.0 },
    // Right vertically centered edge buttons (1780..1920, 160..920)
    UiDangerRect { anchor: UiAnchor::RightCenter, ox: 140.0, oy: -380.0, w: 140.0, h: 760.0 },
    // Bottom-center tab bar (799..1128, 984..1072)
    UiDangerRect { anchor: UiAnchor::BottomCenter, ox: -161.0, oy: 96.0, w: 329.0, h: 88.0 },
];

fn bigmap_ui_danger_rect(r: &UiDangerRect, width: f32, height: f32, scale: f32) -> (f32, f32, f32, f32) {
    let (rx, ry) = match r.anchor {
        UiAnchor::TopLeft => (r.ox * scale, r.oy * scale),
        UiAnchor::LeftCenter => (r.ox * scale, height * 0.5 + r.oy * scale),
        UiAnchor::BottomLeft => (r.ox * scale, height - r.oy * scale),
        UiAnchor::TopRight => (width - r.ox * scale, r.oy * scale),
        UiAnchor::BottomRight => (width - r.ox * scale, height - r.oy * scale),
        UiAnchor::RightCenter => (width - r.ox * scale, height * 0.5 + r.oy * scale),
        UiAnchor::BottomCenter => (width * 0.5 + r.ox * scale, height - r.oy * scale),
    };
    (rx, ry, r.w * scale, r.h * scale)
}

fn hits_bigmap_ui_danger(x: f32, y: f32, width: f32, height: f32) -> bool {
    let scale = (width / 1920.0).min(height / 1080.0).max(0.25);
    let pad = 10.0 * scale;
    BIGMAP_UI_DANGER_1080.iter().any(|r| {
        let (rx, ry, rw, rh) = bigmap_ui_danger_rect(r, width, height, scale);
        x >= rx - pad && x <= rx + rw + pad && y >= ry - pad && y <= ry + rh + pad
    })
}

/// 保持拖拽方向不变，将终点 `(x1 + step_x, y1 + step_y)` 沿原向量等比缩放到屏幕边界内。
fn drag_end_preserving_dir(
    x1: f32,
    y1: f32,
    step_x: f32,
    step_y: f32,
    width: f32,
    height: f32,
    end_margin: f32,
) -> (f32, f32, f32) {
    let mut t = 1.0f32;
    if step_x > 1e-3 {
        t = t.min((width - end_margin - x1) / step_x);
    } else if step_x < -1e-3 {
        t = t.min((end_margin - x1) / step_x);
    }
    if step_y > 1e-3 {
        t = t.min((height - end_margin - y1) / step_y);
    } else if step_y < -1e-3 {
        t = t.min((end_margin - y1) / step_y);
    }
    let t = t.clamp(0.0, 1.0);
    let dx = step_x * t;
    let dy = step_y * t;
    (x1 + dx, y1 + dy, dx.hypot(dy))
}

/// 当拖拽起点落入任意 HUD 危险矩形时，优先贴合该矩形外缘移出（同时保留最大有效拖拽跨度），
/// 若仍受阻则退回屏幕中心及内圈安全点，绝不把起点死锁在 HUD 角落。
#[allow(clippy::too_many_arguments)]
fn resolve_clear_drag_start(
    x1: f32,
    y1: f32,
    step_x: f32,
    step_y: f32,
    width: f32,
    height: f32,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    end_margin: f32,
) -> (f32, f32, f32, f32) {
    let scale = (width / 1920.0).min(height / 1080.0).max(0.25);
    let pad = 10.0 * scale;
    let exit_gap = 2.0 * scale;
    let mut candidates: Vec<(f32, f32)> = Vec::with_capacity(16);

    for r in BIGMAP_UI_DANGER_1080 {
        let (rx, ry, rw, rh) = bigmap_ui_danger_rect(r, width, height, scale);
        if x1 >= rx - pad && x1 <= rx + rw + pad && y1 >= ry - pad && y1 <= ry + rh + pad {
            candidates.push((rx - pad - exit_gap, y1));
            candidates.push((rx + rw + pad + exit_gap, y1));
            candidates.push((x1, ry - pad - exit_gap));
            candidates.push((x1, ry + rh + pad + exit_gap));
        }
    }
    // 兜底内圈安全点：屏幕中心及四个象限中心
    candidates.extend_from_slice(&[
        (width * 0.5, height * 0.5),
        (width * 0.3, height * 0.3),
        (width * 0.7, height * 0.3),
        (width * 0.3, height * 0.7),
        (width * 0.7, height * 0.7),
    ]);

    let mut best: Option<((f32, f32, f32, f32), f32, f32)> = None;
    for (cx, cy) in candidates {
        let sx = cx.clamp(min_x, max_x);
        let sy = cy.clamp(min_y, max_y);
        if hits_bigmap_ui_danger(sx, sy, width, height) {
            continue;
        }
        let (ex, ey, len) = drag_end_preserving_dir(sx, sy, step_x, step_y, width, height, end_margin);
        let shift = (sx - x1).hypot(sy - y1);
        let replace = match best {
            None => true,
            Some((_, best_len, best_shift)) => {
                len > best_len + 1.0 || ((len - best_len).abs() <= 1.0 && shift < best_shift)
            }
        };
        if replace {
            best = Some(((sx, sy, ex, ey), len, shift));
        }
    }

    if let Some((coords, _, _)) = best {
        coords
    } else {
        let (ex, ey, _) = drag_end_preserving_dir(x1, y1, step_x, step_y, width, height, end_margin);
        (x1, y1, ex, ey)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigMapDragPlan {
    pub x1: i32,
    pub y1: i32,
    pub x2: i32,
    pub y2: i32,
    pub avoided_icon: bool,
    pub min_icon_clearance_px: f32,
}

/// Computes a big-map drag that pulls `(click_x, click_y)` toward screen center while
/// shifting the mouse-down start point `(x1, y1)` clear of static UI bars, known
/// Teyvat teleport icons (`TEYVAT_TP_POINTS`), and any previously stalled drag starts
/// (unknown domains/bosses/custom pins). The drag end `(x2, y2)` is allowed over UI bars
/// because releasing after a drag does not trigger a click in Genshin.
pub fn compute_bigmap_drag_avoiding_icons(
    click_x: f32,
    click_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
) -> BigMapDragPlan {
    compute_bigmap_drag_avoiding_icons_with_gain(
        click_x,
        click_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        None,
    )
}

/// 同 `compute_bigmap_drag_avoiding_icons`，并支持传入在线估计的有效拖拽增益 `eff_gain`
/// 做非对称损失补偿（避免因 10~15% 死区损耗导致欠拖多出整整一步）。
pub fn compute_bigmap_drag_avoiding_icons_with_gain(
    click_x: f32,
    click_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    eff_gain: Option<f64>,
) -> BigMapDragPlan {
    let comp = match eff_gain {
        Some(g) if g > 0.5 && g < 0.999 => DragCompensation::Gain(g),
        _ => DragCompensation::None,
    };
    compute_bigmap_drag_avoiding_icons_inner(
        click_x,
        click_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        None,
        comp,
    )
}

/// 同 `compute_bigmap_drag_avoiding_icons`，使用仿射死区模型 `actualPx = slope * (intentPx - deadzone)`。
pub fn compute_bigmap_drag_avoiding_icons_affine(
    click_x: f32,
    click_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    slope: f64,
    deadzone_px: f64,
) -> BigMapDragPlan {
    compute_bigmap_drag_avoiding_icons_inner(
        click_x,
        click_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        None,
        DragCompensation::Affine {
            slope: slope.clamp(0.65, 1.15),
            deadzone_px: deadzone_px.clamp(0.0, 120.0),
        },
    )
}

/// 仿射死区模型 + 安全区最近点停靠（不强行拉到屏幕正中心，仅拖进目标缩放安全区内）。
#[allow(clippy::too_many_arguments)]
pub fn compute_bigmap_drag_to_target_avoiding_icons_affine(
    click_x: f32,
    click_y: f32,
    target_x: f32,
    target_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    slope: f64,
    deadzone_px: f64,
) -> BigMapDragPlan {
    collect_bigmap_drag_candidates_affine(
        click_x,
        click_y,
        target_x,
        target_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        slope,
        deadzone_px,
        1,
    )
    .into_iter()
    .next()
    .expect("always yields at least one fallback plan")
}

/// 按优先级返回最多 `max_candidates` 个避开 HUD 与 `tp.json` 已知图标的候选拖拽计划，
/// 供调用方进一步用无图标底图局部残差筛选首个真正干净（无地脉花/铁匠铺/未知图标）的起点。
#[allow(clippy::too_many_arguments)]
pub fn collect_bigmap_drag_candidates_affine(
    click_x: f32,
    click_y: f32,
    target_x: f32,
    target_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    slope: f64,
    deadzone_px: f64,
    max_candidates: usize,
) -> Vec<BigMapDragPlan> {
    collect_bigmap_drag_avoiding_icons_inner(
        click_x,
        click_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        Some((target_x, target_y)),
        DragCompensation::Affine {
            slope: slope.clamp(0.65, 1.15),
            deadzone_px: deadzone_px.clamp(0.0, 120.0),
        },
        max_candidates.max(1),
    )
}

#[allow(clippy::too_many_arguments)]
fn compute_bigmap_drag_avoiding_icons_inner(
    click_x: f32,
    click_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    target_opt: Option<(f32, f32)>,
    comp: DragCompensation,
) -> BigMapDragPlan {
    collect_bigmap_drag_avoiding_icons_inner(
        click_x,
        click_y,
        proj,
        is_teyvat,
        base_offset_1080,
        extra_avoid_starts,
        target_opt,
        comp,
        1,
    )
    .into_iter()
    .next()
    .expect("always yields at least one fallback plan")
}

#[allow(clippy::too_many_arguments)]
fn collect_bigmap_drag_avoiding_icons_inner(
    click_x: f32,
    click_y: f32,
    proj: &BigMapProjection,
    is_teyvat: bool,
    base_offset_1080: (f32, f32),
    extra_avoid_starts: &[(f32, f32)],
    target_opt: Option<(f32, f32)>,
    comp: DragCompensation,
    max_candidates: usize,
) -> Vec<BigMapDragPlan> {
    let (bx1, by1, bx2, by2) = compute_bigmap_drag_inner_to_target(
        click_x,
        click_y,
        proj.frame_width,
        proj.frame_height,
        target_opt,
        comp,
    );
    let w = (proj.frame_width.max(320)) as f32;
    let h = (proj.frame_height.max(240)) as f32;
    let scale = (w / 1920.0).min(h / 1080.0).max(0.5);
    let pad_x = (130.0 * scale).clamp(40.0, w * 0.25);
    let pad_y = (115.0 * scale).clamp(36.0, h * 0.25);
    let max_x = (w - pad_x).max(pad_x);
    let max_y = (h - pad_y).max(pad_y);
    let end_margin = (8.0 * scale).clamp(4.0, 16.0);
    let icon_r = 34.0 * scale;

    // Project all visible Teyvat teleport waypoints once (842 points, ~µs),
    // plus any previously stalled drag starts (unknown icons/pins).
    let mut visible_icons: Vec<(f32, f32)> = extra_avoid_starts.to_vec();
    if is_teyvat {
        let min_gx = proj.game_tl_x.min(proj.game_br_x) - 60.0;
        let max_gx = proj.game_tl_x.max(proj.game_br_x) + 60.0;
        let min_gy = proj.game_tl_y.min(proj.game_br_y) - 60.0;
        let max_gy = proj.game_tl_y.max(proj.game_br_y) + 60.0;
        for entry in crate::tp_db::TEYVAT_TP_ENTRIES {
            let (tx, ty) = (entry.x, entry.y);
            if tx < min_gx || tx > max_gx || ty < min_gy || ty > max_gy {
                continue;
            }
            if let Some((sx, sy)) = project_bigmap_click(proj, tx as f64, ty as f64)
                && sx >= -icon_r
                && sx <= w + icon_r
                && sy >= -icon_r
                && sy <= h + icon_r
            {
                visible_icons.push((sx, sy));
            }
        }
    }

    let min_clearance = |x: f32, y: f32| -> f32 {
        if visible_icons.is_empty() {
            return f32::INFINITY;
        }
        visible_icons
            .iter()
            .map(|&(ix, iy)| (x - ix).hypot(y - iy))
            .fold(f32::INFINITY, f32::min)
    };

    const RING_OFFSETS: &[(f32, f32)] = &[
        (0.0, 0.0),
        (64.0, 0.0),
        (-64.0, 0.0),
        (0.0, 64.0),
        (0.0, -64.0),
        (64.0, 64.0),
        (-64.0, 64.0),
        (64.0, -64.0),
        (-64.0, -64.0),
        (120.0, 0.0),
        (-120.0, 0.0),
        (0.0, 110.0),
        (0.0, -110.0),
        (120.0, 90.0),
        (-120.0, 90.0),
        (120.0, -90.0),
        (-120.0, -90.0),
        (185.0, 0.0),
        (-185.0, 0.0),
        (0.0, 165.0),
        (0.0, -165.0),
        (185.0, 120.0),
        (-185.0, 120.0),
        (185.0, -120.0),
        (-185.0, -120.0),
    ];

    let bx1_f = bx1 as f32;
    let by1_f = by1 as f32;
    let bx2_f = bx2 as f32;
    let by2_f = by2 as f32;
    let step_x = bx2_f - bx1_f;
    let step_y = by2_f - by1_f;
    let base_len = step_x.hypot(step_y);
    let min_drag_len = (base_len * 0.45).min(base_len);
    let base_clearance = min_clearance(
        bx1_f + base_offset_1080.0 * scale,
        by1_f + base_offset_1080.1 * scale,
    );

    let mut candidates: Vec<BigMapDragPlan> = Vec::with_capacity(max_candidates.min(16));
    let mut best: Option<(BigMapDragPlan, f32, f32)> = None;
    let mut evaluate_candidate = |x1: f32, y1: f32, avoided: bool| -> bool {
        let x1 = x1.clamp(pad_x, max_x);
        let y1 = y1.clamp(pad_y, max_y);
        // Only the mouse-down start point triggers UI buttons or map icons.
        if hits_bigmap_ui_danger(x1, y1, w, h) {
            return false;
        }
        let (x2, y2, len) = drag_end_preserving_dir(x1, y1, step_x, step_y, w, h, end_margin);
        if base_len > 20.0 * scale && len < min_drag_len {
            return false;
        }
        let clearance = min_clearance(x1, y1);
        let plan = BigMapDragPlan {
            x1: x1.round() as i32,
            y1: y1.round() as i32,
            x2: x2.round() as i32,
            y2: y2.round() as i32,
            avoided_icon: avoided,
            min_icon_clearance_px: clearance,
        };
        if clearance >= icon_r {
            // Avoid duplicate rounded start points when clamped to the same edge.
            if candidates.iter().all(|c| c.x1 != plan.x1 || c.y1 != plan.y1) {
                candidates.push(plan);
            }
            return candidates.len() >= max_candidates;
        }
        let replace = match &best {
            None => true,
            Some((_, best_c, best_len)) => {
                clearance > *best_c + 1e-3
                    || ((clearance - *best_c).abs() <= 1e-3 && len > *best_len)
            }
        };
        if replace {
            best = Some((plan, clearance, len));
        }
        false
    };

    for &(rx, ry) in RING_OFFSETS {
        let x1 = bx1_f + (base_offset_1080.0 + rx) * scale;
        let y1 = by1_f + (base_offset_1080.1 + ry) * scale;
        let avoided = base_clearance < icon_r && (rx != 0.0 || ry != 0.0);
        if evaluate_candidate(x1, y1, avoided) {
            return candidates;
        }
    }

    // 兜底：若基础起点周围 25 个偏移全部被 HUD 危险区或卡住起点挡住，
    // 转而从屏幕中心及内圈安全点按原方向发起拖拽，防止重复死锁在原起点。
    const FALLBACK_CENTER_OFFSETS: &[(f32, f32)] = &[
        (0.0, 0.0),
        (220.0, 0.0),
        (-220.0, 0.0),
        (0.0, 160.0),
        (0.0, -160.0),
        (220.0, 160.0),
        (-220.0, 160.0),
        (220.0, -160.0),
        (-220.0, -160.0),
        (420.0, 0.0),
        (-420.0, 0.0),
        (0.0, 280.0),
        (0.0, -280.0),
    ];
    for &(ox, oy) in FALLBACK_CENTER_OFFSETS {
        let x1 = w * 0.5 + ox * scale;
        let y1 = h * 0.5 + oy * scale;
        if evaluate_candidate(x1, y1, true) {
            return candidates;
        }
    }

    if !candidates.is_empty() {
        return candidates;
    }
    vec![best.map(|(p, _, _)| p).unwrap_or(BigMapDragPlan {
        x1: bx1,
        y1: by1,
        x2: bx2,
        y2: by2,
        avoided_icon: false,
        min_icon_clearance_px: min_clearance(bx1_f, by1_f),
    })]
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountryAnchor {
    pub name: &'static str,
    pub x: f64,
    pub y: f64,
    pub aliases: &'static [&'static str],
}

/// Center positions matching `MapLazyAssets.CountryPositions` in C# BetterGI.
pub const TEYVAT_COUNTRY_ANCHORS: &[CountryAnchor] = &[
    CountryAnchor {
        name: "蒙德",
        x: -876.0,
        y: 2278.0,
        aliases: &["蒙德", "蒙德城"],
    },
    CountryAnchor {
        name: "璃月",
        x: 270.0,
        y: -666.0,
        aliases: &["璃月", "璃月港"],
    },
    CountryAnchor {
        name: "稻妻",
        x: -4400.0,
        y: -3050.0,
        aliases: &["稻妻", "稻妻城"],
    },
    CountryAnchor {
        name: "须弥",
        x: 2877.0,
        y: -374.0,
        aliases: &["须弥", "須彌", "须弥城"],
    },
    CountryAnchor {
        name: "枫丹",
        x: 4515.0,
        y: 3631.0,
        aliases: &["枫丹", "楓丹", "枫丹廷"],
    },
    CountryAnchor {
        name: "纳塔",
        x: 8973.5,
        y: -1879.1,
        aliases: &["纳塔", "納塔"],
    },
    CountryAnchor {
        name: "挪德卡莱",
        x: 9542.25,
        y: 1661.84,
        aliases: &["挪德卡莱", "挪德卡萊"],
    },
    CountryAnchor {
        name: "至冬",
        x: 6755.051,
        y: 9480.659,
        aliases: &["至冬"],
    },
];

/// 判断地图名是否为提瓦特大陆（空字符串也按提瓦特处理）。
pub fn is_teyvat_map(map_name: &str) -> bool {
    let trimmed = map_name.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("Teyvat")
        || trimmed == "提瓦特"
        || trimmed == "提瓦特大陆"
}

/// 非提瓦特子地图在游戏大地图右侧地区抽屉中的名称与 OCR 匹配别名。
pub fn submap_switch_aliases(map_name: &str) -> Option<(&'static str, &'static [&'static str])> {
    let trimmed = map_name.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "thechasm" | "the_chasm" | "chasm" => {
            Some(("层岩巨渊·地下矿区", &["层岩巨渊", "地下矿区"]))
        }
        "enkanomiya" => Some(("渊下宫", &["渊下宫", "渊下宮"])),
        "seaofbygoneeras" | "sea_of_bygone_eras" => Some(("旧日之海", &["旧日之海"])),
        "ancientsacredmountain" | "ancient_sacred_mountain" => Some(("远古圣山", &["远古圣山"])),
        "templeofspace" | "temple_of_space" => Some(("空之神殿", &["空之神殿", "空间神殿"])),
        "mooncanon" | "moon_canon" => Some(("霜月", &["霜月", "月之典"])),
        _ => match trimmed {
            "层岩巨渊" | "层岩巨渊·地下矿区" | "地下矿区" => {
                Some(("层岩巨渊·地下矿区", &["层岩巨渊", "地下矿区"]))
            }
            "渊下宫" | "渊下宮" => Some(("渊下宫", &["渊下宫", "渊下宮"])),
            "旧日之海" => Some(("旧日之海", &["旧日之海"])),
            "远古圣山" => Some(("远古圣山", &["远古圣山"])),
            "空之神殿" | "空间神殿" => Some(("空之神殿", &["空之神殿", "空间神殿"])),
            "霜月" | "月之典" => Some(("霜月", &["霜月", "月之典"])),
            _ => None,
        },
    }
}

/// 实测 p3136.log（半正弦缓入缓出拖拽，基于后帧真实 `span / 1920`）：
/// - 分缩放有效率：高倍 `zoom >= 4.5` 为 `~0.96`（med 0.973, loss_med 37~45px），中低倍 `zoom < 4.5` 为 `~0.82`（med 0.823）
/// - 拖拽耗时线性：`t(d) ≈ 405 + 0.08 * d ms`（<700px: 458ms，700~1000px: 502ms，>=1000px: 538ms）
/// - 单次滑块缩放耗时 ~336ms（与缩放跨度几乎无关）
const SLIDER_ZOOM_COST_MS: f64 = 336.0;
const OPTIMAL_PAN_ZOOM: f32 = 5.9;
const CLICK_MAX_ZOOM_OPT: f32 = 3.4;
const DRAG_MAX_SPAN_X_1080: f64 = 1769.0; // end_margin = 8px
const DRAG_MAX_SPAN_Y_1080: f64 = 957.0;  // end_margin = 8px
const SAFE_HALF_PX_X_1080: f64 = 640.0;
const SAFE_HALF_PX_Y_1080: f64 = 340.0;

/// 分缩放有效拖拽增益（半正弦实测：高倍 ~0.96，中低倍 ~0.82）。
pub fn drag_efficiency_for_zoom(zoom: f32) -> f64 {
    if zoom >= 4.5 { 0.96 } else { 0.82 }
}

/// 1080p 单步拖拽耗时线性模型：`t(d) ≈ 405 + 0.08 * d (ms)`。
pub fn estimate_drag_time_ms(drag_px_1080: f64) -> f64 {
    405.0 + 0.08 * drag_px_1080.clamp(0.0, 2000.0)
}

/// 轻量闭环拖拽物理估计器（分高/低倍两档 EMA）。
/// 同时支持旧比例增益接口与 GeminiTeleport 的仿射死区阻尼模型：
/// `actualPx = slope * (intentPx - deadzone)`，默认 `deadzone = 63px`、`high slope = 1.00`、`low slope = 0.94`。
#[derive(Debug, Clone, Copy)]
pub struct DragGainTracker {
    high_zoom_gain: f64,
    low_zoom_gain: f64,
    high_zoom_slope: f64,
    low_zoom_slope: f64,
    high_slope_init: bool,
    low_slope_init: bool,
}

impl DragGainTracker {
    /// 与 GeminiTeleport 标定一致的起手静摩擦死区（1080p 基准 px）。
    pub const DEADZONE_PX: f64 = 63.0;
    /// 与 GeminiTeleport 一致的高缩放分档阈值。
    pub const HIGH_ZOOM_THRESHOLD: f32 = 5.2;
}

impl Default for DragGainTracker {
    fn default() -> Self {
        Self {
            high_zoom_gain: 0.96,
            low_zoom_gain: 0.82,
            high_zoom_slope: 1.00,
            low_zoom_slope: 0.94,
            high_slope_init: false,
            low_slope_init: false,
        }
    }
}

impl DragGainTracker {
    /// 获取当前缩放档位的估计有效增益。
    pub fn gain_for_zoom(&self, zoom: f32) -> f64 {
        if zoom >= 4.5 {
            self.high_zoom_gain
        } else {
            self.low_zoom_gain
        }
    }

    /// 获取带非对称损失保护（×0.94）的补偿增益，避免欠拖多出整整一步。
    pub fn compensated_gain_for_zoom(&self, zoom: f32) -> f64 {
        (self.gain_for_zoom(zoom) * 0.94).clamp(0.65, 1.0)
    }

    /// 获取当前缩放档位的仿射斜率（`actualPx = slope * (intentPx - deadzone)`）。
    pub fn slope_for_zoom(&self, zoom: f32) -> f64 {
        if zoom >= Self::HIGH_ZOOM_THRESHOLD {
            self.high_zoom_slope
        } else {
            self.low_zoom_slope
        }
    }

    /// 按当前缩放档位的仿射死区模型更新斜率 EMA（首次长拖 alpha=0.50，其后 0.25）。
    /// 返回更新后的斜率；若样本异常则忽略并返回 `None`。
    pub fn observe_affine(&mut self, zoom: f32, drag_px: f64, moved_px: f64) -> Option<f64> {
        if drag_px < Self::DEADZONE_PX + 120.0 || moved_px < 50.0 {
            return None;
        }
        let eff_span = (drag_px - Self::DEADZONE_PX).max(80.0);
        let measured = moved_px / eff_span;
        let is_high = zoom >= Self::HIGH_ZOOM_THRESHOLD;
        let (min_c, max_c) = if is_high { (0.86, 1.12) } else { (0.78, 1.08) };
        if !(min_c..=max_c).contains(&measured) {
            return None;
        }
        let (slot, initialized) = if is_high {
            (&mut self.high_zoom_slope, &mut self.high_slope_init)
        } else {
            (&mut self.low_zoom_slope, &mut self.low_slope_init)
        };
        let alpha = if !*initialized && drag_px > 350.0 {
            0.50
        } else {
            0.25
        };
        *slot = (*slot * (1.0 - alpha) + measured * alpha).clamp(min_c, max_c);
        *initialized = true;
        Some(*slot)
    }

    /// 使用单次拖拽的真实屏幕位移与请求像素跨度更新对应档位的 EMA（`alpha=0.30`）。
    /// 返回更新后的增益；若样本异常则忽略并返回 `None`。
    pub fn observe(&mut self, zoom: f32, drag_px: f64, moved_px: f64) -> Option<f64> {
        if drag_px < 200.0 || moved_px < 50.0 {
            return None;
        }
        let ratio = moved_px / drag_px;
        if !(0.45..=1.15).contains(&ratio) {
            return None;
        }
        let sample = ratio.clamp(0.65, 1.05);
        let slot = if zoom >= 4.5 {
            &mut self.high_zoom_gain
        } else {
            &mut self.low_zoom_gain
        };
        *slot = (*slot * 0.70 + sample * 0.30).clamp(0.65, 1.02);
        Some(*slot)
    }
}

/// 根据目标周围官方锚点拥挤度选择最有利的点击缩放倍率（60px 最近邻安全中心距）：
/// - 稀疏区 (`nn_dist >= 140`，zoom=3.4 时屏距 > 97px) 选 `3.2`（留出 0.2 余量给 `BIGMAP_CLICK_MAX_ZOOM=3.4`）；
/// - 密集区 (`nn_dist < 140`) 按 `(nn_dist * 2.361 / 60.0).clamp(1.0, 2.4)` 精准拉近，
///   在有模板吸附与拥挤一步缩放兜底的前提下避免过度拉满 `1.0` 切丢地形纹理。
pub fn recommended_bigmap_click_zoom(tp_x: f64, tp_y: f64, is_teyvat: bool) -> f32 {
    if !is_teyvat {
        return 2.4;
    }
    let nn_dist = crate::tp_db::nearest_neighbor_teyvat_tp_dist(tp_x, tp_y);
    if !nn_dist.is_finite() || nn_dist >= 140.0 {
        3.2
    } else {
        ((nn_dist * 2.361 / 60.0) as f32).clamp(1.0, 2.4)
    }
}

/// 切比雪夫（L∞）单步拖拽步数下界：使用分缩放真实拖拽效率与 `end_margin=8px` 满跨度，
/// 并扣除目标缩放 `click_zoom` 的安全可点区半径（不必拖到正中心）。
pub fn estimate_drag_steps_linf(dx_world: f64, dy_world: f64, zoom: f32, click_zoom: f32) -> u32 {
    let z = zoom.clamp(1.0, 6.0) as f64;
    let cz = click_zoom.clamp(1.0, CLICK_MAX_ZOOM_OPT) as f64;
    let eff = drag_efficiency_for_zoom(zoom);
    let px_x = (dx_world.abs() * 2.361 / z - SAFE_HALF_PX_X_1080 * (cz / z)).max(0.0);
    let px_y = (dy_world.abs() * 2.361 / z - SAFE_HALF_PX_Y_1080 * (cz / z)).max(0.0);
    let nx = (px_x / (DRAG_MAX_SPAN_X_1080 * eff)).ceil() as u32;
    let ny = (px_y / (DRAG_MAX_SPAN_Y_1080 * eff)).ceil() as u32;
    nx.max(ny)
}

fn estimate_direct_pan_cost_ms(dx_world: f64, dy_world: f64, zoom: f32, click_zoom: f32) -> (f64, u32) {
    let steps = estimate_drag_steps_linf(dx_world, dy_world, zoom, click_zoom);
    if steps == 0 {
        return (0.0, 0);
    }
    let z = zoom.clamp(1.0, 6.0) as f64;
    let cz = click_zoom.clamp(1.0, CLICK_MAX_ZOOM_OPT) as f64;
    let eff = drag_efficiency_for_zoom(zoom);
    let px_x = (dx_world.abs() * 2.361 / z - SAFE_HALF_PX_X_1080 * (cz / z)).max(0.0);
    let px_y = (dy_world.abs() * 2.361 / z - SAFE_HALF_PX_Y_1080 * (cz / z)).max(0.0);
    let step_px = (px_x.hypot(px_y) / eff / steps as f64).min(2000.0);
    (steps as f64 * estimate_drag_time_ms(step_px), steps)
}

/// 闭式比较 `T_zoom_out` 与 `T_stay`（带特征安全约束）：
/// 1. 仅当缩到 `5.9` 拖动再放回 `click_zoom` 的总耗时严格小于原地直拖时才触发缩小；
/// 2. 若 `stay_steps >= 2` 且偏离屏幕中心超过 `1.15 * max_dim`（如 3000px 跨海盲拖），
///    即使纯时间略优也先拉远至 `5.9`，避免低倍下拖入无特征海面导致 SIFT 失效。
pub fn should_zoom_out_for_pan_linf(
    dx_world: f64,
    dy_world: f64,
    cur_zoom: f32,
    click_zoom: f32,
) -> bool {
    // 滑块一次拉远偶发停在 5.50 左右（p25276 task=52），禁止再花 ~290ms 补拉到 5.9。
    if cur_zoom >= OPTIMAL_PAN_ZOOM - 0.65 {
        return false;
    }
    let (direct_drag_ms, stay_steps) =
        estimate_direct_pan_cost_ms(dx_world, dy_world, cur_zoom, click_zoom);
    let stay_zoom_in = if cur_zoom > CLICK_MAX_ZOOM_OPT {
        SLIDER_ZOOM_COST_MS
    } else {
        0.0
    };
    let t_stay = direct_drag_ms + stay_zoom_in;

    let (far_drag_ms, _) =
        estimate_direct_pan_cost_ms(dx_world, dy_world, OPTIMAL_PAN_ZOOM, click_zoom);
    let t_zoom_out = SLIDER_ZOOM_COST_MS * 2.0 + far_drag_ms;
    if t_zoom_out + 1e-6 < t_stay {
        return true;
    }
    // 特征安全约束：跨海/超远距离（1080p > 2208px 且需 >=2 步）必须拉远保 SIFT 特征。
    let off_px = (dx_world.hypot(dy_world)) * 2.361 / cur_zoom.clamp(1.0, 6.0) as f64;
    stay_steps >= 2 && off_px > 1920.0 * 1.15
}

fn estimate_pan_cost_ms_linf(dx_world: f64, dy_world: f64, start_zoom: f32, click_zoom: f32) -> (f64, u32) {
    let (direct_drag_ms, direct_steps) =
        estimate_direct_pan_cost_ms(dx_world, dy_world, start_zoom, click_zoom);
    let direct_zoom_in = if start_zoom > CLICK_MAX_ZOOM_OPT {
        SLIDER_ZOOM_COST_MS
    } else {
        0.0
    };
    let direct_cost = direct_drag_ms + direct_zoom_in;
    if start_zoom >= OPTIMAL_PAN_ZOOM - 0.2 {
        return (direct_cost, direct_steps);
    }
    let (far_drag_ms, far_steps) =
        estimate_direct_pan_cost_ms(dx_world, dy_world, OPTIMAL_PAN_ZOOM, click_zoom);
    let zoom_out_cost = SLIDER_ZOOM_COST_MS * 2.0 + far_drag_ms;
    if zoom_out_cost < direct_cost {
        (zoom_out_cost, far_steps)
    } else {
        (direct_cost, direct_steps)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CountrySwitchEstimate {
    pub anchor: &'static CountryAnchor,
    pub stay_cost_ms: f64,
    pub switch_cost_ms: f64,
    pub should_switch: bool,
}

/// 检测直拖连线是否穿过缺乏地图特征的空海/空白带（通用几何判定，不硬编码国家名）：
/// 每 300 世界单位采样一次，若某采样点距最近提瓦特官方锚点超过 `1250` 单位，
/// 说明该路段大概率进入无特征黑海导致 SIFT 掉点，应直接切地区锚点。
/// 实测分离度：枫丹->至冬 `1898`、璃月->稻妻 `1579`、帕哈岛->须弥 `1296` 均被拦截；
/// 枫丹->纳塔 `988`、稻妻海边->海祇岛 `760`、蒙德->枫丹 `648`、至冬内部 `454` 均放行。
pub fn path_crosses_map_void(ax: f64, ay: f64, bx: f64, by: f64) -> bool {
    const SAMPLE_STEP: f64 = 300.0;
    const VOID_RADIUS: f64 = 1250.0;
    let dist = distance_2d(ax, ay, bx, by);
    let segments = (dist / SAMPLE_STEP).floor() as usize;
    if segments <= 1 {
        return false;
    }
    for i in 1..segments {
        let t = i as f64 / segments as f64;
        let sx = ax + (bx - ax) * t;
        let sy = ay + (by - ay) * t;
        if crate::tp_db::nearest_teyvat_tp_point(sx, sy, VOID_RADIUS).is_none() {
            return true;
        }
    }
    false
}

/// Evaluates staying and panning from `(cur_x, cur_y)` at `cur_zoom` versus
/// switching to ANY of the 8 Teyvat country anchors (even a neighboring country
/// when closer than the target's own inferred country anchor) and panning from there.
pub fn evaluate_country_switch(
    cur_x: f64,
    cur_y: f64,
    cur_zoom: f32,
    target_x: f64,
    target_y: f64,
) -> Option<CountrySwitchEstimate> {
    // 实测 p25276.log：命中地区坐标缓存切区->SIFT 为 1302ms（4/4 稳定），OCR 首次为 1524ms。
    const SWITCH_FIXED_MS: f64 = 1300.0;
    const SWITCH_LAND_ZOOM: f32 = 2.5;
    const VOID_CROSSING_PENALTY_MS: f64 = 1800.0;
    const HYSTERESIS_MS: f64 = 80.0;

    let click_zoom = recommended_bigmap_click_zoom(target_x, target_y, true);

    let (mut stay_cost_ms, _) =
        estimate_pan_cost_ms_linf(target_x - cur_x, target_y - cur_y, cur_zoom, click_zoom);
    if path_crosses_map_void(cur_x, cur_y, target_x, target_y) {
        stay_cost_ms += VOID_CROSSING_PENALTY_MS;
    }

    let (best_anchor, best_switch_cost, _) = TEYVAT_COUNTRY_ANCHORS
        .iter()
        .map(|anchor| {
            let anchor_dist = distance_2d(anchor.x, anchor.y, target_x, target_y);
            let (pan_cost, _) = estimate_pan_cost_ms_linf(
                target_x - anchor.x,
                target_y - anchor.y,
                SWITCH_LAND_ZOOM,
                click_zoom,
            );
            let void_penalty = if path_crosses_map_void(anchor.x, anchor.y, target_x, target_y) {
                VOID_CROSSING_PENALTY_MS
            } else {
                0.0
            };
            (
                anchor,
                SWITCH_FIXED_MS + pan_cost + void_penalty,
                anchor_dist,
            )
        })
        .min_by(|a, b| a.1.total_cmp(&b.1).then_with(|| a.2.total_cmp(&b.2)))?;

    let best_anchor = best_anchor;
    let should_switch = best_switch_cost + HYSTERESIS_MS < stay_cost_ms;

    Some(CountrySwitchEstimate {
        anchor: best_anchor,
        stay_cost_ms,
        switch_cost_ms: best_switch_cost,
        should_switch,
    })
}

pub fn should_switch_country(
    current_center: Option<(f64, f64)>,
    target_x: f64,
    target_y: f64,
) -> Option<&'static CountryAnchor> {
    let target_anchor = crate::tp_db::infer_teyvat_country(target_x as f32, target_y as f32)
        .filter(|&(_, dist)| dist <= 2500.0)
        .and_then(|(name, _)| TEYVAT_COUNTRY_ANCHORS.iter().find(|a| a.name == name))
        .or_else(|| {
            TEYVAT_COUNTRY_ANCHORS
                .iter()
                .min_by(|a, b| {
                    distance_2d(a.x, a.y, target_x, target_y)
                        .total_cmp(&distance_2d(b.x, b.y, target_x, target_y))
                })
        })?;

    let best_dist = distance_2d(target_anchor.x, target_anchor.y, target_x, target_y);
    match current_center {
        None => Some(target_anchor),
        Some((cx, cy)) => {
            let cur_dist = distance_2d(cx, cy, target_x, target_y);
            let cur_country =
                crate::tp_db::infer_teyvat_country(cx as f32, cy as f32).map(|(name, _)| name);
            if (target_anchor.name == "稻妻") != (cur_country == Some("稻妻"))
                && cur_dist > 700.0
            {
                return Some(target_anchor);
            }
            if cur_dist > 900.0 && best_dist + 450.0 < cur_dist {
                Some(target_anchor)
            } else {
                None
            }
        }
    }
}

pub fn normalize_region_ocr_text(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
        .map(|c| match c {
            '須' => '须',
            '彌' => '弥',
            '楓' => '枫',
            '納' => '纳',
            '萊' => '莱',
            '宮' => '宫',
            _ => c,
        })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// 对齐 C# PathExecutor 卡死判定（PathExecutor.cs:882-911）：
/// 每 1s 采样一次位置，样本数 >8 后比较「最新 vs 8 个样本前」的曼哈顿距离，
/// < `min_displacement`（C# 为 3）判定卡死一次。判卡后不清缓冲，
/// 靠脱困后的真实位移自然稀释旧样本（与 C# 一致）。
pub struct StuckMonitor {
    sample_interval: Duration,
    min_displacement: f64,
    points_needed: usize,
    last_sample_at: Instant,
    positions: Vec<(f64, f64)>,
}

impl StuckMonitor {
    pub fn new(sample_interval: Duration, min_displacement: f64) -> Self {
        Self {
            sample_interval,
            min_displacement,
            points_needed: 8,
            last_sample_at: Instant::now(),
            positions: Vec::new(),
        }
    }

    pub fn reset(&mut self) {
        self.last_sample_at = Instant::now();
        self.positions.clear();
    }

    pub fn observe(&mut self, pos: (f64, f64)) -> bool {
        self.observe_at(pos, Instant::now())
    }

    pub fn observe_at(&mut self, pos: (f64, f64), now: Instant) -> bool {
        if now.saturating_duration_since(self.last_sample_at) < self.sample_interval {
            return false;
        }
        self.last_sample_at = now;
        self.positions.push(pos);
        if self.positions.len() <= self.points_needed {
            return false;
        }
        let old = self.positions[self.positions.len() - 1 - self.points_needed];
        let newest = *self.positions.last().expect("positions 非空");
        (newest.0 - old.0).abs() + (newest.1 - old.1).abs() < self.min_displacement
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orientation_and_signed_turn_match_cardinal_directions() {
        // Genshin world axes: +x = West (180°), -x = East (0°), +y = North (270°), -y = South (90°).
        assert!((target_orientation_deg(0.0, 0.0, -10.0, 0.0) - 0.0).abs() < 1e-3);
        assert!((target_orientation_deg(0.0, 0.0, 0.0, -10.0) - 90.0).abs() < 1e-3);
        assert!((target_orientation_deg(0.0, 0.0, 10.0, 0.0) - 180.0).abs() < 1e-3);
        assert!((target_orientation_deg(0.0, 0.0, 0.0, 10.0) - 270.0).abs() < 1e-3);

        assert!((signed_angle_diff_deg(10.0, 350.0) - 20.0).abs() < 1e-3);
        assert!((signed_angle_diff_deg(350.0, 10.0) + 20.0).abs() < 1e-3);
        assert!(turn_mouse_dx(20.0, 1.0) < 0);
        assert!(turn_mouse_dx(-20.0, 1.0) > 0);
    }

    #[test]
    fn projects_bigmap_coordinates_even_when_world_axes_flip() {
        let proj = BigMapProjection {
            game_tl_x: 1000.0,
            game_tl_y: 2000.0,
            game_br_x: -920.0,
            game_br_y: 920.0,
            frame_width: 1920,
            frame_height: 1080,
        };
        let (cx, cy) = project_bigmap_click(&proj, 40.0, 1460.0).unwrap();
        assert!((cx - 960.0).abs() < 1.0);
        assert!((cy - 540.0).abs() < 1.0);
        assert!(is_bigmap_click_in_safe_zone(cx, cy, 1920, 1080));
        assert!(!is_bigmap_click_in_safe_zone(1850.0, 980.0, 1920, 1080));
    }

    #[test]
    fn stuck_monitor_flags_when_displacement_below_threshold() {
        // 对齐 C# 语义：1s 采样 × 8 点跨度（≈8s），L1 位移 < 3 判卡。
        // 构造后首个样本在 1s 间隔到期时才入列，时间线从 t0+1s 起。
        let mut mon = StuckMonitor::new(Duration::from_secs(1), 3.0);
        let t0 = Instant::now();
        // 前 8 个样本（静止，间隔 1s）都不判卡
        for i in 0..8u64 {
            assert!(
                !mon.observe_at((100.0, 200.0), t0 + Duration::from_secs(i + 1)),
                "样本 {i}"
            );
        }
        // 第 9 个样本：与 8 个样本前比较，L1 = 0 < 3 → 判卡
        assert!(mon.observe_at((100.0, 200.0), t0 + Duration::from_secs(9)));
        // 脱困后大幅移动：L1 距离 25 不判卡
        assert!(!mon.observe_at((115.0, 210.0), t0 + Duration::from_secs(10)));
        // 之后 8 秒仍停在附近（L1 = 0.5 < 3）→ 再次判卡
        for i in 0..7u64 {
            assert!(
                !mon.observe_at((114.5, 210.0), t0 + Duration::from_secs(11 + i)),
                "脱困后样本 {i}"
            );
        }
        assert!(mon.observe_at((114.5, 210.0), t0 + Duration::from_secs(18)));
        // reset 清缓冲：重新积累样本，间隔内的帧被忽略
        mon.reset();
        assert!(!mon.observe_at((0.0, 0.0), t0 + Duration::from_secs(19)));
        assert!(!mon.observe_at((0.5, 0.0), t0 + Duration::from_secs(20)));
    }

    #[test]
    fn stuck_monitor_ignores_samples_within_interval() {
        let mut mon = StuckMonitor::new(Duration::from_secs(1), 3.0);
        let t0 = Instant::now();
        // 间隔不足 1s 的帧全部忽略（每帧调用 observe 的场景）
        for i in 0..50u64 {
            assert!(!mon.observe_at((100.0, 200.0), t0 + Duration::from_millis(i * 10)));
        }
        // 即使间隔内位置完全静止也不判卡
        assert!(!mon.observe_at((100.0, 200.0), t0 + Duration::from_millis(600)));
    }

    #[test]
    fn bigmap_drag_pulls_target_toward_center_without_inversion() {
        // Target far to the right (+x screen): cursor must drag right -> left (x2 < x1).
        let (x1, _, x2, _) = compute_bigmap_drag(2800.0, 540.0, 1920, 1080);
        assert!(x2 < x1, "expected drag left, got {x1} -> {x2}");

        // Target far to the left (-x screen): cursor must drag left -> right (x2 > x1).
        let (x1, _, x2, _) = compute_bigmap_drag(-1000.0, 540.0, 1920, 1080);
        assert!(x2 > x1, "expected drag right, got {x1} -> {x2}");

        // Target far below (+y screen): cursor must drag down -> up (y2 < y1).
        let (_, y1, _, y2) = compute_bigmap_drag(960.0, 2400.0, 1920, 1080);
        assert!(y2 < y1, "expected drag up, got {y1} -> {y2}");

        // Target far above (-y screen): cursor must drag up -> down (y2 > y1).
        let (_, y1, _, y2) = compute_bigmap_drag(960.0, -1200.0, 1920, 1080);
        assert!(y2 > y1, "expected drag down, got {y1} -> {y2}");
    }

    #[test]
    fn country_switch_triggers_only_when_closer_across_regions() {
        // Nearby inside Liyue -> stay put.
        assert!(should_switch_country(Some((270.0, -666.0)), 450.0, -800.0).is_none());

        // From Liyue to Inazuma -> switch to 稻妻.
        let picked = should_switch_country(Some((270.0, -666.0)), -4350.0, -3010.0).unwrap();
        assert_eq!(picked.name, "稻妻");

        // Watatsumi (-755.6, -4001.1) -> 稻妻 both from None and from Liyue.
        let wata_none = should_switch_country(None, -755.6, -4001.1).unwrap();
        assert_eq!(wata_none.name, "稻妻");
        let wata_liyue = should_switch_country(Some((270.0, -666.0)), -755.6, -4001.1).unwrap();
        assert_eq!(wata_liyue.name, "稻妻");

        // Nod-Krai anchor resolves to 挪德卡莱 from mainland.
        let nk = should_switch_country(Some((270.0, -666.0)), 9542.25, 1661.84).unwrap();
        assert_eq!(nk.name, "挪德卡莱");

        // Mainland point stays within region when already nearby.
        assert!(should_switch_country(Some((4515.0, 3631.0)), 4423.7, 4149.9).is_none());

        // Traditional OCR variant normalization works cleanly.
        assert_eq!(normalize_region_ocr_text(" 須 彌 "), "须弥");
        assert_eq!(normalize_region_ocr_text("楓丹"), "枫丹");
    }

    #[test]
    fn evaluate_country_switch_accounts_for_zoom_and_post_switch_drag() {
        // Far cross-continent (Mondstadt -> Sumeru anchor): switching beats multi-step pan.
        let far = evaluate_country_switch(-876.0, 2278.0, 2.5, 2877.0, -374.0).unwrap();
        assert_eq!(far.anchor.name, "须弥");
        assert!(far.should_switch, "expected switch, est={far:?}");

        // Nearby across Liyue/Sumeru border at zoomed-out view: direct pan beats switch + post-switch drag.
        let border = evaluate_country_switch(1800.0, -300.0, 5.0, 2500.0, -800.0).unwrap();
        assert!(!border.should_switch, "expected stay & drag, est={border:?}");

        // Same pair at zoom=2.4 is still cheaper to pan directly than switch + pan from anchor.
        let border_in = evaluate_country_switch(1800.0, -300.0, 2.4, 2500.0, -800.0).unwrap();
        assert!(!border_in.should_switch, "expected stay & drag, est={border_in:?}");

        // Crossing Inazuma sea from Liyue to Inazuma city strongly prefers switching.
        let inazuma = evaluate_country_switch(270.0, -666.0, 2.4, -4350.0, -3010.0).unwrap();
        assert_eq!(inazuma.anchor.name, "稻妻");
        assert!(inazuma.should_switch, "expected switch to 稻妻, est={inazuma:?}");

        // Target far from its own country anchor includes post-switch drag cost:
        // compare cur_dist=1100 vs anchor_dist=2000 (switch must lose cleanly).
        let remote_same = evaluate_country_switch(5600.0, 3631.0, 4.5, 6500.0, 3631.0).unwrap();
        assert!(!remote_same.should_switch, "post-switch drag should prevent switch, est={remote_same:?}");
    }

    #[test]
    fn bigmap_drag_avoiding_icons_shifts_start_off_waypoint() {
        // Construct a projection whose base drag start `(bx1, by1)` lands directly on
        // a known Teyvat teleport waypoint (270.1, -665.7).
        let (bx1, by1, _, _) = compute_bigmap_drag(2800.0, 540.0, 1920, 1080);
        // Scale: 1 world unit == 1 px at 1080p, center (cx_w, cy_w) chosen so (bx1, by1) == (270.1, -665.7).
        let half_w = 960.0f32;
        let half_h = 540.0f32;
        let offset_x = (bx1 as f32) - half_w;
        let offset_y = (by1 as f32) - half_h;
        let center_x = 270.1 + offset_x;
        let center_y = -665.7 + offset_y;
        let proj = BigMapProjection {
            game_tl_x: center_x + half_w,
            game_tl_y: center_y + half_h,
            game_br_x: center_x - half_w,
            game_br_y: center_y - half_h,
            frame_width: 1920,
            frame_height: 1080,
        };
        let plan = compute_bigmap_drag_avoiding_icons(2800.0, 540.0, &proj, true, (0.0, 0.0), &[]);
        assert!(plan.x2 < plan.x1, "must preserve drag direction, got {plan:?}");
        assert!(
            plan.min_icon_clearance_px >= 34.0,
            "start point must clear TP icon radius, got {plan:?}"
        );
        assert!(plan.avoided_icon, "expected shift off waypoint, got {plan:?}");
    }

    #[test]
    fn bigmap_drag_avoids_failed_starts_and_ultrawide_right_edge_ui() {
        // Ultrawide 2560x1080: right-edge region switcher stays anchored to x=2160..2560,
        // NOT stretched near x=1520..1920.
        assert!(!hits_bigmap_ui_danger(1650.0, 1000.0, 2560.0, 1080.0));
        assert!(hits_bigmap_ui_danger(2350.0, 1000.0, 2560.0, 1080.0));

        // Previously stalled drag start `(bx1, by1)` is treated as an unknown icon exclusion zone.
        let (bx1, by1, _, _) = compute_bigmap_drag(2800.0, 540.0, 1920, 1080);
        let proj = BigMapProjection {
            game_tl_x: 960.0,
            game_tl_y: 540.0,
            game_br_x: -960.0,
            game_br_y: -540.0,
            frame_width: 1920,
            frame_height: 1080,
        };
        let plan = compute_bigmap_drag_avoiding_icons(
            2800.0,
            540.0,
            &proj,
            false,
            (0.0, 0.0),
            &[(bx1 as f32, by1 as f32)],
        );
        let dist_from_failed = ((plan.x1 - bx1) as f32).hypot((plan.y1 - by1) as f32);
        assert!(
            dist_from_failed >= 34.0,
            "must move away from stalled start ({bx1},{by1}), got {plan:?} dist={dist_from_failed}"
        );
    }

    #[test]
    fn evaluate_country_switch_picks_closer_neighboring_anchor() {
        // Target (2600, -400) needs 2 drags from Mondstadt (-876, 2278) even at zoom=5.9 (0.96 eff),
        // and is closer to 须弥 anchor (2877, -374, dist=278, 0 drags) than 璃月 anchor (270, -666, dist=2345).
        let est = evaluate_country_switch(-876.0, 2278.0, 2.4, 2600.0, -400.0).unwrap();
        assert!(est.should_switch, "expected switch, est={est:?}");
        assert_eq!(est.anchor.name, "须弥", "should pick closest anchor across all 8 countries");
    }

    #[test]
    fn evaluate_country_switch_skips_inazuma_penalty_when_one_step_zoomed_out() {
        // At zoom=5.4, distance ~1500 is a single drag step (1 drag), so it must not add
        // the ocean penalty and force a switch back to Inazuma city (dist ~3766).
        let est = evaluate_country_switch(-755.6, -2500.0, 5.4, -755.6, -4001.1).unwrap();
        assert!(!est.should_switch, "1-step zoomed-out pan should beat switching, est={est:?}");
    }

    #[test]
    fn bigmap_zoom_estimation_and_prediction_match_1080p_scale() {
        let zoomed_out = BigMapProjection {
            game_tl_x: 9514.3 + 2354.8,
            game_tl_y: 4664.8 + 1327.6,
            game_br_x: 9514.3 - 2354.8,
            game_br_y: 4664.8 - 1327.6,
            frame_width: 1920,
            frame_height: 1080,
        };
        let z = estimate_bigmap_zoom_level(&zoomed_out);
        assert!((z - 5.8).abs() < 0.1, "expected zoom ~5.8, got {z}");

        // Edge click (944, 275) at zoom 5.8 would fly out of safe zone when zooming to 2.4.
        let (px, py) = predict_post_zoom_click(944.0, 275.0, 1920, 1080, z, 2.4);
        assert!(!is_bigmap_click_in_safe_zone(px, py, 1920, 1080));

        // Centered click stays in safe zone when zooming in.
        let (cx, cy) = predict_post_zoom_click(944.0, 540.0, 1920, 1080, z, 2.4);
        assert!(is_bigmap_click_in_safe_zone(cx, cy, 1920, 1080));
    }

    #[test]
    fn bigmap_safe_zone_allows_clear_edges_and_drag_uses_full_span() {
        // 实测 p1892/p32280 中位于空白区、可 0 步直点的位置
        assert!(is_bigmap_click_in_safe_zone(800.0, 148.0, 1920, 1080));
        assert!(is_bigmap_click_in_safe_zone(1088.0, 946.0, 1920, 1080));
        assert!(is_bigmap_click_in_safe_zone(264.0, 420.0, 1920, 1080));
        // 真实 UI 遮挡区域必须保持禁止（含 av1_1798395008 实测误点到原粹树脂的 (1117, 64)）
        assert!(!is_bigmap_click_in_safe_zone(1117.0, 64.0, 1920, 1080)); // 顶部原粹树脂栏
        assert!(!is_bigmap_click_in_safe_zone(883.0, 106.0, 1920, 1080)); // 贴近顶栏
        assert!(!is_bigmap_click_in_safe_zone(200.0, 100.0, 1920, 1080)); // 左上标题
        assert!(!is_bigmap_click_in_safe_zone(1600.0, 80.0, 1920, 1080)); // 右上活动/关闭
        assert!(!is_bigmap_click_in_safe_zone(960.0, 1020.0, 1920, 1080)); // 底部居中 tab
        assert!(!is_bigmap_click_in_safe_zone(50.0, 540.0, 1920, 1080)); // 左侧滑块
        assert!(!is_bigmap_click_in_safe_zone(1840.0, 540.0, 1920, 1080)); // 右侧分层按钮

        // 纵向大跨度拖拽应突破旧的 663px 上限（达到 ~900px+）
        let (_, y1, _, y2) = compute_bigmap_drag(960.0, -400.0, 1920, 1080);
        assert!(y2 - y1 >= 900, "expected >= 900px vertical drag, got {y1} -> {y2}");
        // 横向大跨度拖拽应突破旧的 1180px 上限（达到 ~1650px+）
        let (x1, _, x2, _) = compute_bigmap_drag(-1000.0, 540.0, 1920, 1080);
        assert!(x2 - x1 >= 1650, "expected >= 1650px horizontal drag, got {x1} -> {x2}");
    }

    #[test]
    fn linf_planner_prefers_direct_pan_for_horizontal_mid_range_and_zoom_out_for_far() {
        // 1500px 水平距离 @ zoom=2.4：1 步搞定 (430ms) << 缩+拖+放 (1102ms)
        assert!(!should_zoom_out_for_pan_linf(1500.0, 0.0, 2.4, 2.4));
        // 1500px 垂直距离 @ zoom=2.4：2 步 (860ms) < 缩+拖+放 (1102ms)
        assert!(!should_zoom_out_for_pan_linf(0.0, 1500.0, 2.4, 2.4));
        // 3000px 垂直距离 @ zoom=2.4：需要 3+ 步，缩到 5.9 严格更优
        assert!(should_zoom_out_for_pan_linf(0.0, 3000.0, 2.4, 2.4));
        // 稀疏野外点选 3.2（避免 3.4 落地 3.46 触发二次补缩），密集点按 60px 中心距拉近至 <=2.4
        assert_eq!(recommended_bigmap_click_zoom(5746.1, -2664.3, true), 3.2);
        let dense_city_zoom = recommended_bigmap_click_zoom(118.0, 2651.5, true);
        assert!(dense_city_zoom <= 2.4 && dense_city_zoom >= 1.0, "got {dense_city_zoom}");
        // 稻妻借景之馆（~73u）、纳塔天蛇船（~47u）与至冬影蚀的遗伤（~38.8u）按 60px 分离，既不误点又保留地形纹理
        let inazuma_zoom = recommended_bigmap_click_zoom(-3229.9, -3872.2, true);
        assert!((2.0..=2.4).contains(&inazuma_zoom), "inazuma domain should land ~2.4, got {inazuma_zoom}");
        let natlan_zoom = recommended_bigmap_click_zoom(10112.8, -140.5, true);
        assert!((1.5..=2.1).contains(&natlan_zoom), "natlan dense waypoint should land ~1.85, got {natlan_zoom}");
        let snezhnaya_domain_zoom = recommended_bigmap_click_zoom(3669.8, 8898.8, true);
        assert!((1.4..=1.7).contains(&snezhnaya_domain_zoom), "snezhnaya domain should land ~1.53, got {snezhnaya_domain_zoom}");
        // 滑块一次拉远停在 5.50 时（p25276 task=52），禁止再浪费 ~290ms 补拉到 5.90
        assert!(!should_zoom_out_for_pan_linf(9675.0, 4050.0, 5.50, 3.2));
    }

    #[test]
    fn complete_drag_model_updates_ema_and_applies_newsvendor_compensation() {
        let mut tracker = DragGainTracker::default();
        assert!((tracker.gain_for_zoom(5.9) - 0.96).abs() < 1e-6);
        assert!((tracker.gain_for_zoom(3.2) - 0.82).abs() < 1e-6);

        // 在线观测高倍实际达到 0.99 -> EMA 向上收敛且不影响低倍档位
        let updated = tracker.observe(5.9, 1000.0, 990.0).unwrap();
        assert!((updated - (0.96 * 0.70 + 0.99 * 0.30)).abs() < 1e-6);
        assert!((tracker.gain_for_zoom(3.2) - 0.82).abs() < 1e-6);
        // 异常极短/离群样本被忽略
        assert!(tracker.observe(5.9, 80.0, 60.0).is_none());
        assert!(tracker.observe(5.9, 1000.0, 1500.0).is_none());

        // 非对称损失补偿：1 步可达拖拽（例如屏外左侧 600px）请求跨度应适度放大（<= +160px）
        let (bx1, _, bx2, _) = compute_bigmap_drag(347.5, 540.0, 1920, 1080);
        let (cx1, _, cx2, _) = compute_bigmap_drag_with_gain(347.5, 540.0, 1920, 1080, Some(0.85));
        let base_span = bx2 - bx1;
        let comp_span = cx2 - cx1;
        assert!(comp_span > base_span, "expected overshoot buffer: base={base_span} comp={comp_span}");
        assert!(comp_span - base_span <= 162, "buffer must stay bounded: diff={}", comp_span - base_span);
        // 线性耗时模型贴合实测（<700px ~465ms, >=1000px ~538ms）
        assert!(estimate_drag_time_ms(600.0) < estimate_drag_time_ms(1600.0));
        assert!((estimate_drag_time_ms(600.0) - 453.0).abs() < 1e-3);
        assert!((estimate_drag_time_ms(1600.0) - 533.0).abs() < 1e-3);
    }

    #[test]
    fn bigmap_drag_escapes_all_corner_hud_zones_and_avoids_deadlocked_start() {
        // 复现 p24656.log [7/823] 悠悠度假村：cur=(8973, -1880), tp=(15204, 1634), zoom=5.99
        let proj = BigMapProjection {
            game_tl_x: 8973.0 + 2436.0,
            game_tl_y: -1880.0 + 1370.0,
            game_br_x: 8973.0 - 2436.0,
            game_br_y: -1880.0 - 1370.0,
            frame_width: 1920,
            frame_height: 1080,
        };
        let (cx, cy) = project_bigmap_click(&proj, 15204.2, 1634.1).unwrap();
        let first = compute_bigmap_drag_avoiding_icons(cx, cy, &proj, true, (0.0, 0.0), &[]);
        assert!(
            !hits_bigmap_ui_danger(first.x1 as f32, first.y1 as f32, 1920.0, 1080.0),
            "drag start must escape top-left HUD, got {first:?}"
        );
        assert!(first.x2 > first.x1 && first.y2 > first.y1, "must keep down-right direction, got {first:?}");
        let first_len = ((first.x2 - first.x1) as f32).hypot((first.y2 - first.y1) as f32);
        assert!(first_len >= 1200.0, "expected long diagonal pan, got len={first_len:.1} {first:?}");

        // 模拟首点仍卡住：下次必须换到明显不同的起点且仍在 HUD 安全区内
        let second = compute_bigmap_drag_avoiding_icons(
            cx,
            cy,
            &proj,
            true,
            (0.0, 0.0),
            &[(first.x1 as f32, first.y1 as f32)],
        );
        let moved = ((second.x1 - first.x1) as f32).hypot((second.y1 - first.y1) as f32);
        assert!(
            moved >= 34.0,
            "must move away from stalled start ({},{}), got {second:?} moved={moved:.1}",
            first.x1,
            first.y1
        );
        assert!(!hits_bigmap_ui_danger(second.x1 as f32, second.y1 as f32, 1920.0, 1080.0));

        // 四个极端对角 + 四个正交边缘方向：拖拽起点都必须避开全部 7 个 HUD 危险区
        for &(tx, ty) in &[
            (-1500.0, -850.0),
            (3500.0, -850.0),
            (-1500.0, 2000.0),
            (3500.0, 2000.0),
            (960.0, -900.0),
            (960.0, 2000.0),
            (-1500.0, 540.0),
            (3500.0, 540.0),
        ] {
            let (x1, y1, x2, y2) = compute_bigmap_drag(tx, ty, 1920, 1080);
            assert!(
                !hits_bigmap_ui_danger(x1 as f32, y1 as f32, 1920.0, 1080.0),
                "target=({tx},{ty}) produced HUD-blocked start ({x1},{y1})->({x2},{y2})"
            );
            assert!((x2 - x1) as f32 * (960.0 - tx) >= 0.0, "x inverted for ({tx},{ty})");
            assert!((y2 - y1) as f32 * (540.0 - ty) >= 0.0, "y inverted for ({tx},{ty})");
        }
    }

    #[test]
    fn affine_drag_model_adds_deadzone_and_calibrates_slope() {
        // 短拖 200px：高缩放默认 slope=1.00, deadzone=63px => 目标跨度 263px（cx=(125+1745)/2=935.0）
        let (cx1, _, cx2, _) = compute_bigmap_drag_affine(735.0, 540.0, 1920, 1080, 1.00, 63.0);
        assert!(
            ((cx2 - cx1).abs() - 263).abs() <= 2,
            "expected ~263px span with 63px deadzone, got {}",
            (cx2 - cx1).abs()
        );

        let mut tracker = DragGainTracker::default();
        assert!((tracker.slope_for_zoom(6.0) - 1.00).abs() < 1e-6);
        assert!((tracker.slope_for_zoom(3.2) - 0.94).abs() < 1e-6);
        // 首次长拖（drag_px=1063, moved_px=950 => measured=0.95）使用 alpha=0.50 快速收敛
        let s1 = tracker.observe_affine(6.0, 1063.0, 950.0).unwrap();
        assert!((s1 - 0.975).abs() < 1e-3, "got {s1}");
        // 异常过冲样本（measured=1.5）必须被忽略
        assert!(tracker.observe_affine(6.0, 1063.0, 1563.0).is_none());
    }

    #[test]
    fn safe_zone_drag_target_stops_inside_zoomed_safe_zone_instead_of_center() {
        // zoom=3.25 -> 3.2 时，左侧 50px 的点停在缩放前安全区 + cur_zoom 误差余量（38px）
        let (tx, ty) = safe_zone_drag_target(50.0, 540.0, 1920, 1080, 3.25, 3.2);
        assert!(tx < 240.0 && tx >= 170.0, "expected near left safe edge ~186, got ({tx},{ty})");
        assert!((ty - 540.0).abs() < 1.0);
        assert!(is_bigmap_click_in_safe_zone(tx, ty, 1920, 1080));

        // zoom=6.0 -> 3.2 时，左侧远点只需停到缩放前对应的安全区左边缘 (~558px)，显著短于 960px
        let (tx6, ty6) = safe_zone_drag_target(-200.0, 540.0, 1920, 1080, 6.0, 3.2);
        assert!(tx6 < 620.0 && tx6 >= 520.0, "expected zoomed left edge ~558, got ({tx6},{ty6})");
        let (px, py) = predict_post_zoom_click(tx6, ty6, 1920, 1080, 6.0, 3.2);
        assert!(is_bigmap_click_in_safe_zone(px, py, 1920, 1080));

        // 最坏倍率 zoom=1.0：从 cur_zoom=5.9 拖入的落点即使直接拉满 1.0（再叠加 ±35px 误差）也不出界
        let (tx1, ty1) = safe_zone_drag_target(-400.0, -200.0, 1920, 1080, 5.9, 1.0);
        let (px1, py1) = predict_post_zoom_click(tx1 - 35.0, ty1 - 35.0, 1920, 1080, 5.9, 1.0);
        assert!(
            is_bigmap_click_in_safe_zone(px1, py1, 1920, 1080),
            "worst-case zoom=1.0 with 35px drag error left safe zone: ({px1},{py1})"
        );

        // 右上角越界点同样应保证放大后避开顶部 HUD 危险矩形
        let (txc, tyc) = safe_zone_drag_target(2200.0, -300.0, 1920, 1080, 6.0, 2.4);
        let (pxc, pyc) = predict_post_zoom_click(txc, tyc, 1920, 1080, 6.0, 2.4);
        assert!(is_bigmap_click_in_safe_zone(pxc, pyc, 1920, 1080));
    }
}
