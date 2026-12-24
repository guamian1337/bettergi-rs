//! Self-calibrating map zoom executor with left-side slider fallback.

use bgi_control::LogLevel;

use crate::executor::{BigMapObservation, PathingHost};

use super::delay_profile::GeminiDelayProfile;
use super::safe_zone::TeleportClickSafeZone;

pub const DEFAULT_ZOOM_PER_NOTCH: f32 = 0.085;
/// 1080p 实测左侧缩放滑块中心 X（菱形与 +/- 按钮均对齐 x=47.5，对齐截图实测）。
pub const SLIDER_X_1080: f32 = 47.5;
/// 1080p 左侧缩放轨道顶端 Y（zoom=1.0，对应茶包版 TpConfig.ZoomStartY = 468）。
pub const SLIDER_TOP_Y_1080: f32 = 468.0;
/// 1080p 左侧缩放轨道底端 Y（zoom=6.0，对应茶包版 TpConfig.ZoomEndY = 612）。
pub const SLIDER_BOTTOM_Y_1080: f32 = 612.0;

#[derive(Debug, Clone)]
pub struct MapZoomExecutor {
    pub zoom_per_notch: f32,
    pub sample_count: u32,
}

impl Default for MapZoomExecutor {
    fn default() -> Self {
        Self::new()
    }
}

impl MapZoomExecutor {
    pub fn new() -> Self {
        Self {
            zoom_per_notch: DEFAULT_ZOOM_PER_NOTCH,
            sample_count: 0,
        }
    }

    pub fn calibrate(&mut self, notches: i32, delta_zoom: f32) {
        if notches == 0 {
            return;
        }
        let measured = delta_zoom.abs() / (notches.abs() as f32);
        if !(0.02..=0.25).contains(&measured) {
            return;
        }
        // EMA: alpha = 0.7 initially, 0.3 after 3 samples.
        let alpha = if self.sample_count < 3 { 0.7 } else { 0.3 };
        self.zoom_per_notch =
            (self.zoom_per_notch * (1.0 - alpha) + measured * alpha).clamp(0.02, 0.25);
        self.sample_count = self.sample_count.saturating_add(1);
    }

    /// Maps a zoom level in `[1.0, 6.0]` to the left-side slider Y coordinate (1080p).
    pub fn slider_y_for_zoom(zoom: f32) -> f32 {
        let t = ((zoom - 1.0) / 5.0).clamp(0.0, 1.0);
        SLIDER_TOP_Y_1080 + (SLIDER_BOTTOM_Y_1080 - SLIDER_TOP_Y_1080) * t
    }

    /// Maps a zoom level in `[1.0, 6.0]` to client coordinates on the left-edge,
    /// vertically centered zoom slider (handles ultrawide/non-16:9 aspect ratios).
    pub fn slider_client_pos(zoom: f32, width: u32, height: u32) -> (i32, i32) {
        let w = width.max(1) as f32;
        let h = height.max(1) as f32;
        let scale = (w / 1920.0).min(h / 1080.0);
        let y1080 = Self::slider_y_for_zoom(zoom);
        let x = (SLIDER_X_1080 * scale).round() as i32;
        let y = (h * 0.5 + (y1080 - 540.0) * scale).round() as i32;
        (x, y)
    }

    /// Zooms the big map toward `target_zoom`, choosing wheel or left-side slider drag.
    pub fn zoom_to<H: PathingHost + ?Sized>(
        &mut self,
        host: &mut H,
        profile: &GeminiDelayProfile,
        current: &BigMapObservation,
        target_zoom: f32,
    ) -> Result<Option<BigMapObservation>, String> {
        let cur_zoom = TeleportClickSafeZone::get_effective_zoom(&current.projection);
        let delta = target_zoom - cur_zoom;
        if delta.abs() < 0.15 {
            return Ok(Some(*current));
        }

        let w = current.projection.frame_width;
        let h = current.projection.frame_height;
        let notches_f = (cur_zoom - target_zoom) / self.zoom_per_notch.max(0.02);
        let notches_abs = notches_f.abs().round() as i32;

        if delta.abs() > 1.1 || notches_abs > 10 {
            // Large zoom jump: drag left-side vertical slider (calibrated center x1080 = 47.5, y = 468..612).
            let (x1, y1) = Self::slider_client_pos(cur_zoom, w, h);
            let (x2, y2) = Self::slider_client_pos(target_zoom, w, h);
            host.on_log(
                LogLevel::Info,
                format!(
                    "GeminiZoom: 滑块缩放 {cur_zoom:.2} -> {target_zoom:.2} ({x1},{y1})->({x2},{y2})"
                ),
            );
            host.mouse_drag_client_raw(
                x1,
                y1,
                x2,
                y2,
                8,
                profile.drag_step_delay_ms(),
                profile.drag_hold_before_up_ms(),
            );
            host.sleep_ms(profile.after_zoom_settle_ms());
            let after_opt = host.capture_bigmap()?;
            if let Some(after) = &after_opt
                && after.inliers >= 12
                && (TeleportClickSafeZone::get_effective_zoom(&after.projection) - cur_zoom).abs()
                    >= 0.15
            {
                return Ok(after_opt);
            }
            host.on_log(
                LogLevel::Warn,
                format!(
                    "GeminiZoom: 滑块缩放未检测到有效变化，回退滚轮缩放 ({cur_zoom:.2} -> {target_zoom:.2})"
                ),
            );
        }

        let notches = notches_f.round().clamp(-10.0, 10.0) as i32;
        if notches == 0 {
            return Ok(Some(*current));
        }
        let cx = (w.max(320) / 2) as i32;
        let cy = (h.max(240) / 2) as i32;
        host.on_log(
            LogLevel::Info,
            format!(
                "GeminiZoom: 滚轮缩放 {cur_zoom:.2} -> {target_zoom:.2} notches={notches} (per_notch={:.3})",
                self.zoom_per_notch
            ),
        );
        host.mouse_move_client(cx, cy);
        host.sleep_ms(20);
        host.mouse_wheel_zoom(notches);
        host.sleep_ms(profile.after_zoom_settle_ms());

        let after_opt = host.capture_bigmap()?;
        if let Some(after) = &after_opt
            && after.inliers >= 12
        {
            let new_zoom = TeleportClickSafeZone::get_effective_zoom(&after.projection);
            self.calibrate(notches, new_zoom - cur_zoom);
        }
        Ok(after_opt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zoom_calibration_clamps_and_updates_ema() {
        let mut z = MapZoomExecutor::new();
        assert!((z.zoom_per_notch - 0.085).abs() < 1e-4);
        z.calibrate(4, 0.40); // measured = 0.10
        assert!((z.zoom_per_notch - (0.085 * 0.3 + 0.10 * 0.7)).abs() < 1e-4);
        // Outlier ignored
        let before = z.zoom_per_notch;
        z.calibrate(1, 5.0);
        assert_eq!(z.zoom_per_notch, before);
    }

    #[test]
    fn slider_client_pos_matches_1080p_and_ultrawide_calibration() {
        assert_eq!(MapZoomExecutor::slider_client_pos(1.0, 1920, 1080), (48, 468));
        assert_eq!(MapZoomExecutor::slider_client_pos(6.0, 1920, 1080), (48, 612));
        // 实测 screenshot: z=3.37 -> y≈534.6, z=5.13 -> y≈584.7
        let (_, y337) = MapZoomExecutor::slider_client_pos(3.37, 1920, 1080);
        let (_, y513) = MapZoomExecutor::slider_client_pos(5.13, 1920, 1080);
        assert!((y337 - 535).abs() <= 2, "got {y337}");
        assert!((y513 - 585).abs() <= 2, "got {y513}");
        // 超宽屏 2560x1080：按左边缘垂直居中 anchors，scale=1.0
        assert_eq!(MapZoomExecutor::slider_client_pos(1.0, 2560, 1080), (48, 468));
        // 2K 2560x1440：scale = 4/3
        let (x2k, y2k) = MapZoomExecutor::slider_client_pos(1.0, 2560, 1440);
        assert_eq!(x2k, 63);
        assert_eq!(y2k, 624);
    }
}
