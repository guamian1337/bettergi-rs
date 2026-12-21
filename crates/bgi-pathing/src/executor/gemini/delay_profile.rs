//! Piecewise linear delay scaling profile for GeminiTeleport v1.2.0.

#[derive(Debug, Clone, Copy)]
pub struct GeminiDelayProfile {
    pub op_delay_scale: f32,
    pub recog_delay_scale: f32,
}

impl Default for GeminiDelayProfile {
    fn default() -> Self {
        Self::new(1.0, 1.0)
    }
}

impl GeminiDelayProfile {
    pub fn new(op_delay_scale: f32, recog_delay_scale: f32) -> Self {
        Self {
            op_delay_scale: if op_delay_scale.is_finite() {
                op_delay_scale.clamp(0.1, 5.0)
            } else {
                1.0
            },
            recog_delay_scale: if recog_delay_scale.is_finite() {
                recog_delay_scale.clamp(0.1, 5.0)
            } else {
                1.0
            },
        }
    }

    /// Piecewise linear interpolation across anchor points `(0.2x, 1.0x, 2.0x, 3.0x)`.
    fn lerp_4(scale: f32, v02: f32, v10: f32, v20: f32, v30: f32) -> u64 {
        let s = scale.clamp(0.2, 3.0);
        let val = if s <= 1.0 {
            v02 + (v10 - v02) * ((s - 0.2) / 0.8)
        } else if s <= 2.0 {
            v10 + (v20 - v10) * (s - 1.0)
        } else {
            v20 + (v30 - v20) * (s - 2.0)
        };
        val.round().max(0.0) as u64
    }

    pub fn op_ms(&self, v02: f32, v10: f32, v20: f32, v30: f32) -> u64 {
        Self::lerp_4(self.op_delay_scale, v02, v10, v20, v30)
    }

    pub fn recog_ms(&self, v02: f32, v10: f32, v20: f32, v30: f32) -> u64 {
        Self::lerp_4(self.recog_delay_scale, v02, v10, v20, v30)
    }

    // Operation delays
    pub fn open_map_wait_ms(&self) -> u64 {
        self.op_ms(300.0, 550.0, 850.0, 1200.0)
    }

    pub fn after_area_click_ms(&self) -> u64 {
        self.op_ms(220.0, 420.0, 680.0, 950.0)
    }

    pub fn after_drawer_open_ms(&self) -> u64 {
        self.op_ms(80.0, 140.0, 240.0, 360.0)
    }

    pub fn drag_step_delay_ms(&self) -> u64 {
        self.op_ms(6.0, 10.0, 14.0, 18.0)
    }

    pub fn drag_hold_before_up_ms(&self) -> u64 {
        self.op_ms(30.0, 65.0, 100.0, 140.0)
    }

    pub fn after_drag_settle_ms(&self) -> u64 {
        self.op_ms(140.0, 260.0, 420.0, 620.0)
    }

    pub fn after_zoom_settle_ms(&self) -> u64 {
        self.op_ms(120.0, 220.0, 360.0, 520.0)
    }

    pub fn after_pin_click_ms(&self) -> u64 {
        self.op_ms(180.0, 320.0, 500.0, 720.0)
    }

    pub fn after_stacked_pin_click_ms(&self) -> u64 {
        self.op_ms(220.0, 380.0, 580.0, 800.0)
    }

    pub fn repress_gap_ms(&self) -> u64 {
        self.op_ms(80.0, 140.0, 220.0, 320.0)
    }

    // Recognition / polling delays
    pub fn locate_retry_ms(&self) -> u64 {
        self.recog_ms(120.0, 220.0, 360.0, 520.0)
    }

    pub fn ocr_poll_ms(&self) -> u64 {
        self.recog_ms(60.0, 110.0, 190.0, 280.0)
    }

    pub fn landing_silent_wait_ms(&self) -> u64 {
        self.recog_ms(700.0, 1200.0, 1600.0, 2100.0)
    }

    pub fn landing_poll_ms(&self) -> u64 {
        self.recog_ms(120.0, 200.0, 300.0, 420.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delay_profile_interpolates_anchors_and_clamps() {
        let p02 = GeminiDelayProfile::new(0.2, 0.2);
        assert_eq!(p02.drag_hold_before_up_ms(), 30);
        assert_eq!(p02.landing_silent_wait_ms(), 700);

        let p10 = GeminiDelayProfile::new(1.0, 1.0);
        assert_eq!(p10.drag_hold_before_up_ms(), 65);
        assert_eq!(p10.landing_silent_wait_ms(), 1200);

        let p20 = GeminiDelayProfile::new(2.0, 2.0);
        assert_eq!(p20.drag_hold_before_up_ms(), 100);
        assert_eq!(p20.landing_silent_wait_ms(), 1600);

        let p30 = GeminiDelayProfile::new(3.0, 3.0);
        assert_eq!(p30.drag_hold_before_up_ms(), 140);
        assert_eq!(p30.landing_silent_wait_ms(), 2100);

        // Non-finite inputs fall back to 1.0
        let pnan = GeminiDelayProfile::new(f32::NAN, f32::INFINITY);
        assert_eq!(pnan.after_drag_settle_ms(), 260);
        assert_eq!(pnan.landing_poll_ms(), 200);
    }
}
