//! 1080p UI danger zones, calibrated map scale factor, and screen projection helpers.

use crate::planner::BigMapProjection;

pub const CALIBRATED_MAP_SCALE_FACTOR: f32 = 2.3386;
pub const DEFAULT_MIN_CLICK_ZOOM: f32 = 1.0;
pub const DEFAULT_MAX_CLICK_ZOOM: f32 = 3.4;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect1080 {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect1080 {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.right() && py >= self.y && py <= self.bottom()
    }

    pub fn contains_padded(&self, px: f32, py: f32, pad: f32) -> bool {
        px >= self.x - pad
            && px <= self.right() + pad
            && py >= self.y - pad
            && py <= self.bottom() + pad
    }
}

/// 6 static 1080p UI danger rectangles plus the Snezhnaya/bottom region bar `(799, 984, 329, 88)`.
pub const STATIC_UI_DANGER_RECTS_1080: &[Rect1080] = &[
    // Top-left map title / domain filter / status area
    Rect1080::new(0.0, 0.0, 420.0, 220.0),
    // Left vertical zoom slider & controls
    Rect1080::new(0.0, 300.0, 130.0, 520.0),
    // Bottom-left layered map / underground switch buttons
    Rect1080::new(0.0, 820.0, 300.0, 260.0),
    // Top-right close button / resources / settings bar
    Rect1080::new(1460.0, 0.0, 460.0, 160.0),
    // Bottom-right region switcher button
    Rect1080::new(1520.0, 920.0, 400.0, 160.0),
    // Right edge scroll / quick pin buttons
    Rect1080::new(1780.0, 160.0, 140.0, 760.0),
    // Bottom-center Snezhnaya / area tab bar
    Rect1080::new(799.0, 984.0, 329.0, 88.0),
];

pub struct TeleportClickSafeZone;

impl TeleportClickSafeZone {
    /// Safe clickable interior bounds in 1080p space.
    pub const SAFE_MIN_X: f32 = 175.0;
    pub const SAFE_MAX_X: f32 = 1745.0;
    pub const SAFE_MIN_Y: f32 = 115.0;
    pub const SAFE_MAX_Y: f32 = 955.0;

    pub fn is_safe_point_1080(x1080: f32, y1080: f32) -> bool {
        if !x1080.is_finite() || !y1080.is_finite() {
            return false;
        }
        if x1080 < Self::SAFE_MIN_X
            || x1080 > Self::SAFE_MAX_X
            || y1080 < Self::SAFE_MIN_Y
            || y1080 > Self::SAFE_MAX_Y
        {
            return false;
        }
        !STATIC_UI_DANGER_RECTS_1080
            .iter()
            .any(|r| r.contains_padded(x1080, y1080, 12.0))
    }

    pub fn is_in_ui_danger_1080(x1080: f32, y1080: f32, pad: f32) -> bool {
        STATIC_UI_DANGER_RECTS_1080
            .iter()
            .any(|r| r.contains_padded(x1080, y1080, pad))
    }

    /// Computes effective map zoom using `CALIBRATED_MAP_SCALE_FACTOR = 2.3386`.
    pub fn get_effective_zoom(proj: &BigMapProjection) -> f32 {
        let span_y = (proj.game_tl_y - proj.game_br_y).abs();
        let span_x = (proj.game_tl_x - proj.game_br_x).abs();
        if span_y > 1.0 {
            (span_y * CALIBRATED_MAP_SCALE_FACTOR / 1080.0).max(0.1)
        } else if span_x > 1.0 {
            (span_x * CALIBRATED_MAP_SCALE_FACTOR / 1920.0).max(0.1)
        } else {
            1.0
        }
    }

    /// Projects a world coordinate `(target_x, target_y)` onto 1080p screen pixels
    /// assuming the big map is centered at `(center_x, center_y)` with `zoom`.
    pub fn predict_screen_point_1080(
        center_x: f32,
        center_y: f32,
        target_x: f32,
        target_y: f32,
        zoom: f32,
    ) -> (f32, f32) {
        let scale = CALIBRATED_MAP_SCALE_FACTOR / zoom.max(0.05);
        // Genshin world axes: +x = West (left on map), +y = North (up on map).
        let sx = 960.0 - (target_x - center_x) * scale;
        let sy = 540.0 - (target_y - center_y) * scale;
        (sx, sy)
    }

    /// Converts a 1080p pixel delta to client pixel delta for viewport `(w, h)`.
    pub fn scale_1080_to_client(x1080: f32, y1080: f32, width: u32, height: u32) -> (i32, i32) {
        let sx = width.max(1) as f32 / 1920.0;
        let sy = height.max(1) as f32 / 1080.0;
        ((x1080 * sx).round() as i32, (y1080 * sy).round() as i32)
    }

    /// Computes desired drag offset `(dx1080, dy1080)` (cursor movement) needed to place
    /// `(target_x, target_y)` at screen 1080p offset `(landing_off_x, landing_off_y)` from center.
    pub fn compute_drag_target_offset(
        center_x: f32,
        center_y: f32,
        target_x: f32,
        target_y: f32,
        zoom: f32,
        landing_off_x: f32,
        landing_off_y: f32,
    ) -> (f32, f32) {
        let (sx, sy) =
            Self::predict_screen_point_1080(center_x, center_y, target_x, target_y, zoom);
        let desired_x = 960.0 + landing_off_x;
        let desired_y = 540.0 + landing_off_y;
        (desired_x - sx, desired_y - sy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn danger_rects_cover_snezhnaya_and_corners() {
        assert!(!TeleportClickSafeZone::is_safe_point_1080(900.0, 1010.0));
        assert!(!TeleportClickSafeZone::is_safe_point_1080(100.0, 100.0));
        assert!(!TeleportClickSafeZone::is_safe_point_1080(1800.0, 1000.0));
        assert!(TeleportClickSafeZone::is_safe_point_1080(960.0, 540.0));
    }

    #[test]
    fn predict_screen_point_respects_world_axes() {
        let (sx, sy) =
            TeleportClickSafeZone::predict_screen_point_1080(100.0, 200.0, 100.0, 200.0, 2.0);
        assert!((sx - 960.0).abs() < 1e-3);
        assert!((sy - 540.0).abs() < 1e-3);

        // Moving target +x (West) moves it left on screen (< 960).
        let (wx, _) =
            TeleportClickSafeZone::predict_screen_point_1080(0.0, 0.0, 100.0, 0.0, 2.0);
        assert!(wx < 960.0);
        // Moving target +y (North) moves it up on screen (< 540).
        let (_, ny) =
            TeleportClickSafeZone::predict_screen_point_1080(0.0, 0.0, 0.0, 100.0, 2.0);
        assert!(ny < 540.0);
    }
}
