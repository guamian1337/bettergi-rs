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
    x >= w * 0.18 && x <= w * 0.72 && y >= h * 0.14 && y <= h * 0.84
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
    let w = (width.max(320)) as f32;
    let h = (height.max(240)) as f32;
    let scale = (w / 1920.0).min(h / 1080.0);

    let min_x = (125.0 * scale).clamp(40.0, w * 0.25);
    let max_x = (w - 150.0 * scale).clamp(w * 0.75, w - 40.0);
    let min_y = (115.0 * scale).clamp(36.0, h * 0.25);
    let max_y = (h - 115.0 * scale).clamp(h * 0.75, h - 36.0);

    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    let dx = cx - click_x;
    let dy = cy - click_y;
    let dist = (dx * dx + dy * dy).sqrt().max(1.0);

    // Uniformly scale drag vector so neither axis hits edge clamp independently and tilts the angle.
    let max_drag = w.min(h) * 0.45;
    let max_span_x = (max_x - min_x) * 0.90;
    let max_span_y = (max_y - min_y) * 0.90;
    let mut scale_factor = (max_drag / dist).min(1.0);
    if dx.abs() > 1e-3 {
        scale_factor = scale_factor.min(max_span_x / dx.abs());
    }
    if dy.abs() > 1e-3 {
        scale_factor = scale_factor.min(max_span_y / dy.abs());
    }

    let step_x = dx * scale_factor;
    let step_y = dy * scale_factor;
    let mut x1 = cx - step_x * 0.5;
    let mut y1 = cy - step_y * 0.5;
    let mut x2 = cx + step_x * 0.5;
    let mut y2 = cy + step_y * 0.5;

    // Avoid top-left map UI overlay (`< 390x220` at 1080p) by shifting downward if room permits.
    let forbid_x = 390.0 * scale;
    let forbid_y = 220.0 * scale;
    let hits_forbid = (x1 < forbid_x && y1 < forbid_y) || (x2 < forbid_x && y2 < forbid_y);
    if hits_forbid {
        let need_dy = (forbid_y + 12.0 - y1.min(y2)).max(0.0);
        let room_dy = (max_y - y1.max(y2)).max(0.0);
        let shift_y = need_dy.min(room_dy);
        y1 += shift_y;
        y2 += shift_y;

        if (x1 < forbid_x && y1 < forbid_y) || (x2 < forbid_x && y2 < forbid_y) {
            let need_dx = (forbid_x + 12.0 - x1.min(x2)).max(0.0);
            let room_dx = (max_x - x1.max(x2)).max(0.0);
            let shift_x = need_dx.min(room_dx);
            x1 += shift_x;
            x2 += shift_x;
        }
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
    // Top-right close/resources (1460..1920, 0..160)
    UiDangerRect { anchor: UiAnchor::TopRight, ox: 460.0, oy: 0.0, w: 460.0, h: 160.0 },
    // Bottom-right region switcher (1520..1920, 920..1080)
    UiDangerRect { anchor: UiAnchor::BottomRight, ox: 400.0, oy: 160.0, w: 400.0, h: 160.0 },
    // Right vertically centered edge buttons (1780..1920, 160..920)
    UiDangerRect { anchor: UiAnchor::RightCenter, ox: 140.0, oy: -380.0, w: 140.0, h: 760.0 },
    // Bottom-center tab bar (799..1128, 984..1072)
    UiDangerRect { anchor: UiAnchor::BottomCenter, ox: -161.0, oy: 96.0, w: 329.0, h: 88.0 },
];

fn hits_bigmap_ui_danger(x: f32, y: f32, width: f32, height: f32) -> bool {
    let scale = (width / 1920.0).min(height / 1080.0).max(0.25);
    let pad = 10.0 * scale;
    BIGMAP_UI_DANGER_1080.iter().any(|r| {
        let (rx, ry) = match r.anchor {
            UiAnchor::TopLeft => (r.ox * scale, r.oy * scale),
            UiAnchor::LeftCenter => (r.ox * scale, height * 0.5 + r.oy * scale),
            UiAnchor::BottomLeft => (r.ox * scale, height - r.oy * scale),
            UiAnchor::TopRight => (width - r.ox * scale, r.oy * scale),
            UiAnchor::BottomRight => (width - r.ox * scale, height - r.oy * scale),
            UiAnchor::RightCenter => (width - r.ox * scale, height * 0.5 + r.oy * scale),
            UiAnchor::BottomCenter => (width * 0.5 + r.ox * scale, height - r.oy * scale),
        };
        let rw = r.w * scale;
        let rh = r.h * scale;
        x >= rx - pad && x <= rx + rw + pad && y >= ry - pad && y <= ry + rh + pad
    })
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
    let (bx1, by1, bx2, by2) = compute_bigmap_drag(click_x, click_y, proj.frame_width, proj.frame_height);
    let w = (proj.frame_width.max(320)) as f32;
    let h = (proj.frame_height.max(240)) as f32;
    let scale = (w / 1920.0).min(h / 1080.0).max(0.5);
    let pad_x = (130.0 * scale).clamp(40.0, w * 0.25);
    let pad_y = (115.0 * scale).clamp(36.0, h * 0.25);
    let max_x = (w - pad_x).max(pad_x);
    let max_y = (h - pad_y).max(pad_y);
    let end_margin = (16.0 * scale).clamp(8.0, 32.0);
    let icon_r = 34.0 * scale;

    // Project all visible Teyvat teleport waypoints once (842 points, ~µs),
    // plus any previously stalled drag starts (unknown icons/pins).
    let mut visible_icons: Vec<(f32, f32)> = extra_avoid_starts.to_vec();
    if is_teyvat {
        let min_gx = proj.game_tl_x.min(proj.game_br_x) - 60.0;
        let max_gx = proj.game_tl_x.max(proj.game_br_x) + 60.0;
        let min_gy = proj.game_tl_y.min(proj.game_br_y) - 60.0;
        let max_gy = proj.game_tl_y.max(proj.game_br_y) + 60.0;
        for &(tx, ty, _) in crate::tp_db::TEYVAT_TP_POINTS {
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
    let base_clearance = min_clearance(
        bx1_f + base_offset_1080.0 * scale,
        by1_f + base_offset_1080.1 * scale,
    );

    let mut best: Option<(BigMapDragPlan, f32)> = None;
    for &(rx, ry) in RING_OFFSETS {
        let ox = (base_offset_1080.0 + rx) * scale;
        let oy = (base_offset_1080.1 + ry) * scale;
        // Constrain start strictly to draggable safe interior; end only needs to stay on-screen.
        let min_sx = (pad_x - bx1_f).max(end_margin - bx2_f);
        let max_sx = (max_x - bx1_f).min(w - end_margin - bx2_f);
        let min_sy = (pad_y - by1_f).max(end_margin - by2_f);
        let max_sy = (max_y - by1_f).min(h - end_margin - by2_f);
        let cx = if min_sx <= max_sx {
            ox.clamp(min_sx, max_sx)
        } else {
            0.0
        };
        let cy = if min_sy <= max_sy {
            oy.clamp(min_sy, max_sy)
        } else {
            0.0
        };
        let x1 = (bx1_f + cx).clamp(pad_x, max_x);
        let y1 = (by1_f + cy).clamp(pad_y, max_y);
        let x2 = (bx2_f + cx).clamp(end_margin, w - end_margin);
        let y2 = (by2_f + cy).clamp(end_margin, h - end_margin);
        // Only the mouse-down start point triggers UI buttons or map icons.
        if hits_bigmap_ui_danger(x1, y1, w, h) {
            continue;
        }
        let clearance = min_clearance(x1, y1);
        if clearance >= icon_r {
            return BigMapDragPlan {
                x1: x1.round() as i32,
                y1: y1.round() as i32,
                x2: x2.round() as i32,
                y2: y2.round() as i32,
                avoided_icon: base_clearance < icon_r && (rx != 0.0 || ry != 0.0),
                min_icon_clearance_px: clearance,
            };
        }
        let replace = match &best {
            None => true,
            Some((_, best_c)) => clearance > *best_c,
        };
        if replace {
            best = Some((
                BigMapDragPlan {
                    x1: x1.round() as i32,
                    y1: y1.round() as i32,
                    x2: x2.round() as i32,
                    y2: y2.round() as i32,
                    avoided_icon: rx != 0.0 || ry != 0.0,
                    min_icon_clearance_px: clearance,
                },
                clearance,
            ));
        }
    }

    best.map(|(p, _)| p).unwrap_or(BigMapDragPlan {
        x1: bx1,
        y1: by1,
        x2: bx2,
        y2: by2,
        avoided_icon: false,
        min_icon_clearance_px: min_clearance(bx1_f, by1_f),
    })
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

fn estimate_drag_steps_1080(world_dist: f64, zoom: f32) -> u32 {
    let z = zoom.clamp(1.0, 6.0) as f64;
    // 1080p baseline: ~2.361 px/unit at zoom=1.0, max drag = 1080 * 0.45 = 486 px,
    // target enters safe zone once within ~280 px of screen center.
    let px_dist = world_dist * 2.361 / z;
    let px_needed = (px_dist - 280.0).max(0.0);
    (px_needed / 486.0).ceil() as u32
}

fn estimate_pan_cost_ms(world_dist: f64, start_zoom: f32) -> (f64, u32) {
    const DRAG_STEP_MS: f64 = 650.0;
    const ZOOM_OUT_MS: f64 = 550.0;
    const ZOOM_IN_MS: f64 = 450.0;
    const CLICK_MAX_ZOOM: f32 = 3.4;
    const Z_DRAG: f32 = 5.4;

    let direct_steps = estimate_drag_steps_1080(world_dist, start_zoom);
    let direct_zoom_in = if start_zoom > CLICK_MAX_ZOOM { ZOOM_IN_MS } else { 0.0 };
    let direct_cost = direct_steps as f64 * DRAG_STEP_MS + direct_zoom_in;
    if start_zoom >= Z_DRAG - 0.3 {
        return (direct_cost, direct_steps);
    }
    let far_steps = estimate_drag_steps_1080(world_dist, Z_DRAG);
    let zoom_out_cost = ZOOM_OUT_MS + far_steps as f64 * DRAG_STEP_MS + ZOOM_IN_MS;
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
    const SWITCH_FIXED_MS: f64 = 1400.0;
    const SWITCH_LAND_ZOOM: f32 = 2.5;
    const OCEAN_CROSSING_PENALTY_MS: f64 = 1800.0;
    const HYSTERESIS_MS: f64 = 250.0;

    let target_country = crate::tp_db::infer_teyvat_country(target_x as f32, target_y as f32)
        .filter(|&(_, dist)| dist <= 2500.0)
        .map(|(name, _)| name);
    let cur_country =
        crate::tp_db::infer_teyvat_country(cur_x as f32, cur_y as f32).map(|(name, _)| name);

    let cur_dist = distance_2d(cur_x, cur_y, target_x, target_y);
    let (mut stay_cost_ms, stay_steps) = estimate_pan_cost_ms(cur_dist, cur_zoom);
    // Only add the ocean-crossing penalty when dragging takes multiple steps across Inazuma sea
    // (1-step zoomed-out drags already keep both shorelines/islands in view).
    let stay_crosses_inazuma = (target_country == Some("稻妻")) != (cur_country == Some("稻妻"))
        && cur_dist > 1400.0
        && stay_steps > 1;
    if stay_crosses_inazuma {
        stay_cost_ms += OCEAN_CROSSING_PENALTY_MS;
    }

    let (best_anchor, best_switch_cost) = TEYVAT_COUNTRY_ANCHORS
        .iter()
        .map(|anchor| {
            let anchor_dist = distance_2d(anchor.x, anchor.y, target_x, target_y);
            let (pan_cost, pan_steps) = estimate_pan_cost_ms(anchor_dist, SWITCH_LAND_ZOOM);
            let anchor_crosses_inazuma =
                (target_country == Some("稻妻")) != (anchor.name == "稻妻")
                    && anchor_dist > 1400.0
                    && pan_steps > 1;
            let ocean_penalty = if anchor_crosses_inazuma {
                OCEAN_CROSSING_PENALTY_MS
            } else {
                0.0
            };
            (anchor, SWITCH_FIXED_MS + pan_cost + ocean_penalty)
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))?;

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
        // Target (2200, -400) is far from Mondstadt (-876, 2278), and closer to 须弥 anchor
        // (2877, -374, dist=677) than 璃月 anchor (270, -666, dist=1948) even though it sits
        // near the Liyue/Sumeru border.
        let est = evaluate_country_switch(-876.0, 2278.0, 2.4, 2200.0, -400.0).unwrap();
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
}
