//! Self-calibrating map zoom executor with left-side slider fallback.

use bgi_control::LogLevel;

use crate::executor::{BigMapObservation, PathingHost};

use super::delay_profile::GeminiDelayProfile;
use super::safe_zone::TeleportClickSafeZone;

pub const DEFAULT_ZOOM_PER_NOTCH: f32 = 0.085;
pub const SLIDER_X_1080: f32 = 62.0;
pub const SLIDER_TOP_Y_1080: f32 = 425.0;
pub const SLIDER_BOTTOM_Y_1080: f32 = 685.0;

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
            // Large zoom jump: drag left-side vertical slider at x1080 = 62.0.
            let y1_1080 = Self::slider_y_for_zoom(cur_zoom);
            let y2_1080 = Self::slider_y_for_zoom(target_zoom);
            let (x1, y1) = TeleportClickSafeZone::scale_1080_to_client(SLIDER_X_1080, y1_1080, w, h);
            let (x2, y2) = TeleportClickSafeZone::scale_1080_to_client(SLIDER_X_1080, y2_1080, w, h);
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
                10,
                profile.drag_step_delay_ms(),
                profile.drag_hold_before_up_ms(),
            );
            host.sleep_ms(profile.after_zoom_settle_ms());
            return host.capture_bigmap();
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
        host.mouse_wheel(notches);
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
}
