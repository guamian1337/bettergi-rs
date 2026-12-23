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

/// Online estimator for camera sensitivity expressed as `px / (deg * dpi_scale)`.
/// Uses a small sliding-window median with outlier rejection so transient frame drops or
/// delayed renders do not poison the learned gain.
#[derive(Debug, Clone, Copy, Default)]
pub struct CameraTurnGainEstimator {
    ring: [f32; Self::WINDOW_SIZE],
    ring_len: usize,
    ring_head: usize,
    cached_median: Option<f32>,
    outlier_streak: u8,
    updated: bool,
}

impl CameraTurnGainEstimator {
    const WINDOW_SIZE: usize = 9;
    const MIN_UNIT_PX_PER_DEG: f32 = 3.0;
    const MAX_UNIT_PX_PER_DEG: f32 = 40.0;
    /// Reject single-frame samples deviating >35% from the stabilized median.
    const OUTLIER_LOW_RATIO: f32 = 0.65;
    const OUTLIER_HIGH_RATIO: f32 = 1.35;
    /// Allow recalibration if the user genuinely changed in-game sensitivity (4 consecutive outliers).
    const RECALIBRATE_STREAK: u8 = 4;

    pub fn from_seed(unit_px_per_deg: Option<f32>) -> Self {
        let valid = unit_px_per_deg.filter(|v| {
            v.is_finite() && *v >= Self::MIN_UNIT_PX_PER_DEG && *v <= Self::MAX_UNIT_PX_PER_DEG
        });
        Self {
            ring: [0.0; Self::WINDOW_SIZE],
            ring_len: 0,
            ring_head: 0,
            cached_median: valid,
            outlier_streak: 0,
            updated: false,
        }
    }

    pub fn unit_px_per_deg(&self) -> Option<f32> {
        self.cached_median
    }

    pub fn updated(&self) -> bool {
        self.updated
    }

    fn push_sample(&mut self, val: f32) {
        self.ring[self.ring_head] = val;
        self.ring_head = (self.ring_head + 1) % Self::WINDOW_SIZE;
        if self.ring_len < Self::WINDOW_SIZE {
            self.ring_len += 1;
        }
        let mut buf = [0.0f32; Self::WINDOW_SIZE];
        buf[..self.ring_len].copy_from_slice(&self.ring[..self.ring_len]);
        buf[..self.ring_len].sort_by(|a, b| a.total_cmp(b));
        let mid = self.ring_len / 2;
        let median = if self.ring_len % 2 == 1 {
            buf[mid]
        } else {
            (buf[mid - 1] + buf[mid]) * 0.5
        };
        self.cached_median = Some(median.clamp(Self::MIN_UNIT_PX_PER_DEG, Self::MAX_UNIT_PX_PER_DEG));
        self.outlier_streak = 0;
        self.updated = true;
    }

    /// Updates the median gain estimate when `dx` produced a clear, same-direction camera turn.
    /// Positive `dx` turns right (increases `camera_angle`), so expected `Δcam` has same sign as `dx`.
    pub fn observe(&mut self, dx: i32, prev_cam: f32, new_cam: f32, dpi_scale: f32) {
        let dpi = dpi_scale.max(0.5);
        if dx.abs() < (25.0 * dpi).round() as i32 {
            return;
        }
        let delta_cam = signed_angle_diff_deg(new_cam, prev_cam);
        if delta_cam.abs() < 2.0 || (delta_cam > 0.0) != (dx > 0) {
            return;
        }
        let measured = (dx.abs() as f32) / (delta_cam.abs() * dpi);
        if !measured.is_finite()
            || !(Self::MIN_UNIT_PX_PER_DEG..=Self::MAX_UNIT_PX_PER_DEG).contains(&measured)
        {
            return;
        }
        if let Some(current) = self.cached_median {
            // Once seeded or with >=2 samples, reject isolated lag/partial-frame spikes.
            let stabilized = self.ring_len >= 2 || !self.updated;
            let is_outlier = measured < current * Self::OUTLIER_LOW_RATIO
                || measured > current * Self::OUTLIER_HIGH_RATIO;
            if stabilized && is_outlier {
                self.outlier_streak = self.outlier_streak.saturating_add(1);
                if self.outlier_streak >= Self::RECALIBRATE_STREAK {
                    // User likely changed in-game sensitivity; restart window from the new sample.
                    self.ring_len = 0;
                    self.ring_head = 0;
                    self.push_sample(measured);
                }
                return;
            }
        }
        self.push_sample(measured);
    }

    /// Computes damped horizontal mouse delta using the learned gain when available,
    /// falling back to [`turn_mouse_dx`] before calibration.
    pub fn turn_dx(&self, diff_deg: f32, dpi_scale: f32) -> i32 {
        let abs = diff_deg.abs();
        if abs < 0.4 {
            return 0;
        }
        let dpi = dpi_scale.max(0.5);
        let Some(unit) = self.cached_median else {
            return turn_mouse_dx(diff_deg, dpi);
        };
        // Keep ~20-28% damping margin to avoid overshooting on minor frame lag or angle noise.
        let damping = if abs > 30.0 {
            0.80
        } else if abs > 10.0 {
            0.78
        } else {
            0.72
        };
        let max_step = (1200.0 * dpi).round() as i32;
        let raw = (-diff_deg * unit * dpi * damping).round() as i32;
        let clamped = raw.clamp(-max_step, max_step);
        if clamped == 0 {
            if diff_deg > 0.0 { -1 } else { 1 }
        } else {
            clamped
        }
    }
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
    fn camera_turn_gain_estimator_learns_and_clamps_safely() {
        let mut est = CameraTurnGainEstimator::default();
        assert_eq!(est.unit_px_per_deg(), None);
        // Before calibration, falls back to conservative turn_mouse_dx.
        assert_eq!(est.turn_dx(60.0, 1.5), turn_mouse_dx(60.0, 1.5));

        // Wrong-direction or tiny movement should be ignored.
        est.observe(500, 100.0, 90.0, 1.5);
        est.observe(500, 100.0, 100.5, 1.5);
        assert_eq!(est.unit_px_per_deg(), None);

        // Realistic move at dpi=1.5: +940px turns +60° -> 15.67 px/deg -> unit=10.44 px/(deg*dpi).
        est.observe(940, 20.0, 80.0, 1.5);
        let g = est.unit_px_per_deg().unwrap();
        assert!((g - 10.444).abs() < 0.05, "unexpected gain {g}");

        // For diff=+60°, damped turn should move ~80% of full 940px ≈ -752px (much faster than -270px).
        let dx = est.turn_dx(60.0, 1.5);
        assert!(dx < -700 && dx > -800, "unexpected dx {dx}");

        // Wrap-around across 360° -> 0° updates cleanly (+627px -> +40°).
        est.observe(627, 340.0, 20.0, 1.5);
        assert!(est.updated());
        assert_eq!(est.turn_dx(0.2, 1.5), 0);

        // Single lag spike (only half turned -> 20.89, >1.35x median) must be ignored.
        let stable = est.unit_px_per_deg().unwrap();
        est.observe(940, 20.0, 50.0, 1.5);
        assert!((est.unit_px_per_deg().unwrap() - stable).abs() < 1e-4);

        // Isolated residual double-turn spike (5.22, <0.65x median) must also be ignored.
        est.observe(940, 20.0, 140.0, 1.5);
        assert!((est.unit_px_per_deg().unwrap() - stable).abs() < 1e-4);

        // 4 consecutive consistent samples at a new sensitivity recalibrate cleanly.
        for _ in 0..4 {
            est.observe(600, 20.0, 40.0, 1.5); // 20.0 unit_px_per_deg
        }
        assert!((est.unit_px_per_deg().unwrap() - 20.0).abs() < 0.05);
    }
}
