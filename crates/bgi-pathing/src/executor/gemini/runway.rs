//! Drag runway planner: interior 13x9 grid + 2px outer edge-hugging strip.

use super::safe_zone::TeleportClickSafeZone;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DragSegment1080 {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

pub struct DragRunwayPlanner;

impl DragRunwayPlanner {
    pub const MIN_X: f32 = 140.0;
    pub const MAX_X: f32 = 1765.0;
    pub const MIN_Y: f32 = 120.0;
    pub const MAX_Y: f32 = 965.0;
    pub const MAX_SINGLE_RUNWAY_PX: f32 = 950.0;

    /// Estimates how many drag segments are required for a desired 1080p cursor delta.
    pub fn estimate_drag_segments(dx1080: f32, dy1080: f32) -> usize {
        let dist = dx1080.hypot(dy1080);
        if dist < 20.0 {
            return 0;
        }
        ((dist / Self::MAX_SINGLE_RUNWAY_PX).ceil() as usize).max(1)
    }

    /// Selects a valid `(x1, y1) -> (x2, y2)` runway in 1080p coordinates for cursor delta `(dx, dy)`.
    /// Avoids UI danger zones and previously failed start coordinates.
    pub fn select_runway(
        dx: f32,
        dy: f32,
        failed_starts: &[(f32, f32)],
    ) -> DragSegment1080 {
        let dist = dx.hypot(dy).max(1.0);
        let scale = (Self::MAX_SINGLE_RUNWAY_PX / dist).min(1.0);
        let seg_dx = dx * scale;
        let seg_dy = dy * scale;

        // Build candidate start positions: 13x9 interior grid + 2px outer edge-hugging strip.
        let mut best: Option<(DragSegment1080, f32)> = None;

        for gx in 0..13 {
            let u = gx as f32 / 12.0;
            let sx = Self::MIN_X + (Self::MAX_X - Self::MIN_X) * u;
            for gy in 0..9 {
                let v = gy as f32 / 8.0;
                let sy = Self::MIN_Y + (Self::MAX_Y - Self::MIN_Y) * v;
                let ex = sx + seg_dx;
                let ey = sy + seg_dy;
                if !Self::in_bounds(ex, ey) {
                    continue;
                }
                if let Some(score) = Self::score_candidate(sx, sy, ex, ey, failed_starts, 0.0)
                    && best.is_none_or(|(_, bscore)| score < bscore)
                {
                    best = Some((DragSegment1080 { x1: sx, y1: sy, x2: ex, y2: ey }, score));
                }
            }
        }

        // Outer edge-hugging strip (2px inside safe border) for long drags.
        let edge_starts = [
            (Self::MIN_X + 2.0, 540.0),
            (Self::MAX_X - 2.0, 540.0),
            (960.0, Self::MIN_Y + 2.0),
            (960.0, Self::MAX_Y - 2.0),
            (Self::MIN_X + 2.0, Self::MIN_Y + 2.0),
            (Self::MAX_X - 2.0, Self::MIN_Y + 2.0),
            (Self::MIN_X + 2.0, Self::MAX_Y - 2.0),
            (Self::MAX_X - 2.0, Self::MAX_Y - 2.0),
        ];
        for (sx, sy) in edge_starts {
            let ex = (sx + seg_dx).clamp(Self::MIN_X, Self::MAX_X);
            let ey = (sy + seg_dy).clamp(Self::MIN_Y, Self::MAX_Y);
            if (ex - sx).hypot(ey - sy) < 40.0 {
                continue;
            }
            if let Some(score) = Self::score_candidate(sx, sy, ex, ey, failed_starts, 50.0)
                && best.is_none_or(|(_, bscore)| score < bscore)
            {
                best = Some((DragSegment1080 { x1: sx, y1: sy, x2: ex, y2: ey }, score));
            }
        }

        if let Some((seg, _)) = best {
            return seg;
        }

        // Fallback: center-anchored clamped segment preserving direction.
        let cx = (Self::MIN_X + Self::MAX_X) * 0.5;
        let cy = (Self::MIN_Y + Self::MAX_Y) * 0.5;
        let half_x = seg_dx * 0.5;
        let half_y = seg_dy * 0.5;
        let mut s = 1.0f32;
        if half_x.abs() > 1e-3 {
            s = s.min(((Self::MAX_X - cx).min(cx - Self::MIN_X)) / half_x.abs());
        }
        if half_y.abs() > 1e-3 {
            s = s.min(((Self::MAX_Y - cy).min(cy - Self::MIN_Y)) / half_y.abs());
        }
        DragSegment1080 {
            x1: cx - half_x * s,
            y1: cy - half_y * s,
            x2: cx + half_x * s,
            y2: cy + half_y * s,
        }
    }

    fn in_bounds(x: f32, y: f32) -> bool {
        x >= Self::MIN_X && x <= Self::MAX_X && y >= Self::MIN_Y && y <= Self::MAX_Y
    }

    fn score_candidate(
        sx: f32,
        sy: f32,
        ex: f32,
        ey: f32,
        failed_starts: &[(f32, f32)],
        base_penalty: f32,
    ) -> Option<f32> {
        if TeleportClickSafeZone::is_in_ui_danger_1080(sx, sy, 14.0) {
            return None;
        }
        // Reject start points close to blacklisted failed starts.
        if failed_starts
            .iter()
            .any(|&(fx, fy)| (sx - fx).hypot(sy - fy) < 95.0)
        {
            return None;
        }
        let end_penalty = if TeleportClickSafeZone::is_in_ui_danger_1080(ex, ey, 8.0) {
            300.0
        } else {
            0.0
        };
        // Prefer starts closer to center horizontally/vertically for clean map interaction.
        let center_bias = ((sx - 960.0).hypot(sy - 540.0)) * 0.15;
        Some(base_penalty + end_penalty + center_bias)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runway_avoids_failed_starts_and_estimates_segments() {
        assert_eq!(DragRunwayPlanner::estimate_drag_segments(0.0, 0.0), 0);
        assert_eq!(DragRunwayPlanner::estimate_drag_segments(400.0, 0.0), 1);
        assert_eq!(DragRunwayPlanner::estimate_drag_segments(1200.0, 0.0), 2);

        let first = DragRunwayPlanner::select_runway(300.0, 0.0, &[]);
        let second = DragRunwayPlanner::select_runway(300.0, 0.0, &[(first.x1, first.y1)]);
        assert!((second.x1 - first.x1).hypot(second.y1 - first.y1) >= 95.0);
    }
}
