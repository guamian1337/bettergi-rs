//! Affine deadzone drag executor with EMA slope self-calibration and anomaly detection.

use bgi_control::LogLevel;

use crate::executor::{BigMapObservation, PathingHost};

use super::delay_profile::GeminiDelayProfile;
use super::runway::DragRunwayPlanner;
use super::safe_zone::{CALIBRATED_MAP_SCALE_FACTOR, TeleportClickSafeZone};

pub const DEFAULT_DEADZONE_PX: f32 = 63.0;
pub const LONG_DRAG_THRESHOLD_PX: f32 = 950.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DragOutcome {
    Moved,
    NoMotion,
    Anomaly,
}

#[derive(Debug, Clone)]
pub struct MapDragExecutor {
    pub slope: f32,
    pub deadzone_px: f32,
    pub sample_count: u32,
    pub failed_starts: Vec<(f32, f32)>,
}

impl MapDragExecutor {
    pub fn new_for_map(map_name: &str) -> Self {
        let trimmed = map_name.trim().to_ascii_lowercase();
        let default_slope = match trimmed.as_str() {
            "thechasm" | "the_chasm" | "chasm" | "enkanomiya" => 1.00,
            "seaofbygoneeras" | "sea_of_bygone_eras" | "ancientsacredmountain" => 0.96,
            "mooncanon" | "moon_canon" => 0.95,
            _ => 0.94, // Teyvat default
        };
        Self {
            slope: default_slope,
            deadzone_px: DEFAULT_DEADZONE_PX,
            sample_count: 0,
            failed_starts: Vec::new(),
        }
    }

    /// Inverse affine deadzone model: computes intended cursor drag length (1080p px)
    /// to achieve `desired_actual_px`.
    pub fn intent_px_for_actual(&self, desired_actual_px: f32) -> f32 {
        if desired_actual_px <= 1.0 {
            return 0.0;
        }
        let s = self.slope.clamp(0.45, 1.45);
        (desired_actual_px / s + self.deadzone_px).min(LONG_DRAG_THRESHOLD_PX)
    }

    /// Updates slope via EMA (`alpha = 0.50` for first 3 samples, `0.25` thereafter).
    pub fn calibrate(&mut self, intent_px: f32, actual_px: f32) {
        let effective_intent = intent_px - self.deadzone_px;
        if effective_intent < 40.0 || actual_px < 15.0 {
            return;
        }
        let measured_slope = actual_px / effective_intent;
        if !(0.35..=1.80).contains(&measured_slope) {
            return;
        }
        let alpha = if self.sample_count < 3 { 0.50 } else { 0.25 };
        self.slope = (self.slope * (1.0 - alpha) + measured_slope * alpha).clamp(0.45, 1.45);
        self.sample_count = self.sample_count.saturating_add(1);
    }

    pub fn execute_drag_step<H: PathingHost + ?Sized>(
        &mut self,
        host: &mut H,
        profile: &GeminiDelayProfile,
        before: &BigMapObservation,
        dx_desired_1080: f32,
        dy_desired_1080: f32,
    ) -> Result<(DragOutcome, Option<BigMapObservation>), String> {
        let desired_dist = dx_desired_1080.hypot(dy_desired_1080);
        if desired_dist < 8.0 {
            return Ok((DragOutcome::Moved, Some(*before)));
        }

        let intent_dist = self.intent_px_for_actual(desired_dist);
        let dir_x = dx_desired_1080 / desired_dist;
        let dir_y = dy_desired_1080 / desired_dist;
        let intent_dx = dir_x * intent_dist;
        let intent_dy = dir_y * intent_dist;

        let seg = DragRunwayPlanner::select_runway(intent_dx, intent_dy, &self.failed_starts);
        let w = before.projection.frame_width;
        let h = before.projection.frame_height;
        let (x1, y1) = TeleportClickSafeZone::scale_1080_to_client(seg.x1, seg.y1, w, h);
        let (x2, y2) = TeleportClickSafeZone::scale_1080_to_client(seg.x2, seg.y2, w, h);
        let actual_intent_dist = (seg.x2 - seg.x1).hypot(seg.y2 - seg.y1);

        let steps = ((actual_intent_dist / 36.0).ceil() as u32).clamp(6, 36);
        let step_delay_ms = profile.drag_step_delay_ms();
        let hold_ms = profile.drag_hold_before_up_ms();

        host.on_log(
            LogLevel::Info,
            format!(
                "GeminiDrag: slope={:.3} intent={actual_intent_dist:.0}px drag=({x1},{y1})->({x2},{y2}) steps={steps}",
                self.slope
            ),
        );
        host.mouse_drag_client_raw(x1, y1, x2, y2, steps, step_delay_ms, hold_ms);
        host.sleep_ms(profile.after_drag_settle_ms());

        let after_opt = host.capture_bigmap()?;
        let Some(after) = after_opt else {
            return Ok((DragOutcome::Anomaly, None));
        };
        if after.inliers < 12 {
            return Ok((DragOutcome::Anomaly, None));
        }

        let before_cx = (before.projection.game_tl_x + before.projection.game_br_x) * 0.5;
        let before_cy = (before.projection.game_tl_y + before.projection.game_br_y) * 0.5;
        let after_cx = (after.projection.game_tl_x + after.projection.game_br_x) * 0.5;
        let after_cy = (after.projection.game_tl_y + after.projection.game_br_y) * 0.5;
        let zoom = TeleportClickSafeZone::get_effective_zoom(&before.projection);
        let scale = CALIBRATED_MAP_SCALE_FACTOR / zoom.max(0.05);

        // Actual screen motion induced by drag (world delta converted back to 1080p pixels).
        let actual_world_dist = (after_cx - before_cx).hypot(after_cy - before_cy);
        let actual_px = actual_world_dist * scale;

        if actual_px < 12.0 {
            self.failed_starts.push((seg.x1, seg.y1));
            if self.failed_starts.len() > 8 {
                self.failed_starts.remove(0);
            }
            host.on_log(
                LogLevel::Warn,
                format!(
                    "GeminiDrag: 未检测到有效位移 (actual={actual_px:.1}px)，拉黑起点 ({:.0},{:.0})",
                    seg.x1, seg.y1
                ),
            );
            return Ok((DragOutcome::NoMotion, Some(after)));
        }

        // Check if movement went wildly off-axis (> 95 degrees opposite).
        let screen_dx = (after_cx - before_cx) * scale;
        let screen_dy = (after_cy - before_cy) * scale;
        let dot = screen_dx * (seg.x2 - seg.x1) + screen_dy * (seg.y2 - seg.y1);
        if dot < -actual_px * actual_intent_dist * 0.15 {
            self.failed_starts.push((seg.x1, seg.y1));
            host.on_log(
                LogLevel::Warn,
                format!("GeminiDrag: 拖拽位移方向异常 (dot={dot:.1})"),
            );
            return Ok((DragOutcome::Anomaly, Some(after)));
        }

        self.calibrate(actual_intent_dist, actual_px);
        Ok((DragOutcome::Moved, Some(after)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadzone_model_and_ema_calibration() {
        let mut exec = MapDragExecutor::new_for_map("Teyvat");
        assert!((exec.slope - 0.94).abs() < 1e-4);
        assert!(exec.intent_px_for_actual(200.0) > 200.0);

        exec.calibrate(263.0, 180.0); // effective=200, measured=0.90
        assert!((exec.slope - 0.92).abs() < 1e-3);
        assert_eq!(exec.sample_count, 1);
    }
}
