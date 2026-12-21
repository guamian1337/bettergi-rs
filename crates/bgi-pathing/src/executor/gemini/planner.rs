//! Multi-strategy teleport route planner (GeminiTeleport v1.2.0).

use crate::planner::{CountryAnchor, TEYVAT_COUNTRY_ANCHORS};

use super::runway::DragRunwayPlanner;
use super::safe_zone::{CALIBRATED_MAP_SCALE_FACTOR, DEFAULT_MAX_CLICK_ZOOM, TeleportClickSafeZone};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TeleportStrategy {
    /// Target is already inside the safe clickable zone at an acceptable zoom.
    DirectClick,
    /// Target is inside/near center but zoom is too far out; zoom in then click.
    ZoomOnly { target_zoom: f32 },
    /// Drag directly at the current zoom without switching area or zooming.
    DirectDrag {
        landing_off_x: f32,
        landing_off_y: f32,
    },
    /// Strategy 4a/4b: zoom out to reduce drag distance, drag, then zoom in if needed.
    ZoomAndDrag {
        drag_zoom: f32,
        click_zoom: f32,
        landing_off_x: f32,
        landing_off_y: f32,
    },
    /// Switch to the closest calibrated Teyvat country anchor first, then replan.
    SwitchAreaThenPlan { anchor: &'static CountryAnchor },
}

#[derive(Debug, Clone)]
pub struct TeleportPlan {
    pub strategy: TeleportStrategy,
    pub estimated_cost_ms: f32,
    pub drag_segments: usize,
    pub target_country: Option<&'static str>,
}

pub struct TeleportPathPlanner;

impl TeleportPathPlanner {
    pub const CLICK_TARGET_ZOOM: f32 = 2.4;
    pub const ZOOM_OUT_DRAG_ZOOM: f32 = 5.4;

    /// Computes landing offset penalty based on expected SIFT keypoint density.
    /// `< 160` -> `+1200ms`, `< 260` -> `+600ms`, otherwise `0ms`.
    pub fn low_feature_penalty_ms(keypoint_count: Option<usize>) -> f32 {
        match keypoint_count {
            Some(c) if c < 160 => 1200.0,
            Some(c) if c < 260 => 600.0,
            _ => 0.0,
        }
    }

    /// Selects the landing offset `(off_x, off_y)` in 1080p pixels around screen center
    /// to avoid UI danger zones and low-feature ocean areas when possible.
    pub fn select_drag_landing_offset<F>(
        target_x: f32,
        target_y: f32,
        zoom: f32,
        mut count_kps: F,
    ) -> (f32, f32, f32)
    where
        F: FnMut(f32, f32, f32) -> Option<usize>,
    {
        const CANDIDATES: &[(f32, f32)] = &[
            (0.0, 0.0),
            (0.0, -90.0),
            (0.0, 90.0),
            (-140.0, 0.0),
            (140.0, 0.0),
            (-140.0, -80.0),
            (140.0, -80.0),
        ];

        let scale = CALIBRATED_MAP_SCALE_FACTOR / zoom.max(0.1);
        let mut best = (0.0f32, 0.0f32, f32::INFINITY);

        for &(off_x, off_y) in CANDIDATES {
            let sx = 960.0 + off_x;
            let sy = 540.0 + off_y;
            if !TeleportClickSafeZone::is_safe_point_1080(sx, sy) {
                continue;
            }
            // If target sits at screen offset (off_x, off_y), the map center is shifted oppositely.
            let center_x = target_x + off_x / scale;
            let center_y = target_y + off_y / scale;
            let penalty = Self::low_feature_penalty_ms(count_kps(center_x, center_y, zoom));
            let offset_dist_cost = (off_x * off_x + off_y * off_y).sqrt() * 0.25;
            let score = penalty + offset_dist_cost;
            if score < best.2 {
                best = (off_x, off_y, score);
            }
        }
        best
    }

    /// Evaluates all 5 strategies and returns the lowest estimated-cost plan.
    pub fn plan_best_route<F>(
        current_center: (f32, f32),
        current_zoom: f32,
        target_x: f32,
        target_y: f32,
        is_teyvat: bool,
        allow_area_switch: bool,
        mut count_kps: F,
    ) -> TeleportPlan
    where
        F: FnMut(f32, f32, f32) -> Option<usize>,
    {
        let target_country = if is_teyvat {
            crate::tp_db::infer_teyvat_country(target_x, target_y).map(|(c, _)| c)
        } else {
            None
        };
        let cur_country = if is_teyvat {
            crate::tp_db::infer_teyvat_country(current_center.0, current_center.1).map(|(c, _)| c)
        } else {
            None
        };

        let (sx, sy) = TeleportClickSafeZone::predict_screen_point_1080(
            current_center.0,
            current_center.1,
            target_x,
            target_y,
            current_zoom,
        );

        let mut candidates: Vec<TeleportPlan> = Vec::with_capacity(6);

        // Strategy 1: DirectClick
        if TeleportClickSafeZone::is_safe_point_1080(sx, sy)
            && current_zoom <= DEFAULT_MAX_CLICK_ZOOM
        {
            return TeleportPlan {
                strategy: TeleportStrategy::DirectClick,
                estimated_cost_ms: 420.0,
                drag_segments: 0,
                target_country,
            };
        }

        // Strategy 2: ZoomOnly
        if current_zoom > DEFAULT_MAX_CLICK_ZOOM {
            let click_zoom = Self::CLICK_TARGET_ZOOM;
            let (zx, zy) = TeleportClickSafeZone::predict_screen_point_1080(
                current_center.0,
                current_center.1,
                target_x,
                target_y,
                click_zoom,
            );
            if TeleportClickSafeZone::is_safe_point_1080(zx, zy) {
                let notches = ((current_zoom - click_zoom).abs() / 0.085).ceil();
                let cost = 300.0 + notches * 28.0 + 420.0;
                candidates.push(TeleportPlan {
                    strategy: TeleportStrategy::ZoomOnly {
                        target_zoom: click_zoom,
                    },
                    estimated_cost_ms: cost,
                    drag_segments: 0,
                    target_country,
                });
            }
        }

        // Strategy 3: DirectDrag
        {
            let (off_x, off_y, lp) =
                Self::select_drag_landing_offset(target_x, target_y, current_zoom, &mut count_kps);
            let (dx, dy) = TeleportClickSafeZone::compute_drag_target_offset(
                current_center.0,
                current_center.1,
                target_x,
                target_y,
                current_zoom,
                off_x,
                off_y,
            );
            let segs = DragRunwayPlanner::estimate_drag_segments(dx, dy);
            let zoom_fix_cost = if current_zoom > DEFAULT_MAX_CLICK_ZOOM {
                500.0
            } else {
                0.0
            };
            let cost = (segs as f32) * 520.0 + lp + zoom_fix_cost + 420.0;
            candidates.push(TeleportPlan {
                strategy: TeleportStrategy::DirectDrag {
                    landing_off_x: off_x,
                    landing_off_y: off_y,
                },
                estimated_cost_ms: cost,
                drag_segments: segs,
                target_country,
            });
        }

        // Strategy 4a/4b: ZoomAndDrag
        {
            let drag_zoom = Self::ZOOM_OUT_DRAG_ZOOM.max(current_zoom);
            let click_zoom = Self::CLICK_TARGET_ZOOM;
            let (off_x, off_y, lp) =
                Self::select_drag_landing_offset(target_x, target_y, drag_zoom, &mut count_kps);
            let (dx, dy) = TeleportClickSafeZone::compute_drag_target_offset(
                current_center.0,
                current_center.1,
                target_x,
                target_y,
                drag_zoom,
                off_x,
                off_y,
            );
            let segs = DragRunwayPlanner::estimate_drag_segments(dx, dy);
            let zoom_cost = 480.0 + (drag_zoom - current_zoom).abs() * 140.0 + 480.0;
            let cost = zoom_cost + (segs as f32) * 520.0 + lp + 420.0;
            candidates.push(TeleportPlan {
                strategy: TeleportStrategy::ZoomAndDrag {
                    drag_zoom,
                    click_zoom,
                    landing_off_x: off_x,
                    landing_off_y: off_y,
                },
                estimated_cost_ms: cost,
                drag_segments: segs,
                target_country,
            });
        }

        // Strategy 5: SwitchAreaThenPlan
        if is_teyvat && allow_area_switch {
            let anchor = target_country
                .and_then(|name| TEYVAT_COUNTRY_ANCHORS.iter().find(|a| a.name == name))
                .or_else(|| {
                    TEYVAT_COUNTRY_ANCHORS.iter().min_by(|a, b| {
                        let da = (a.x as f32 - target_x).hypot(a.y as f32 - target_y);
                        let db = (b.x as f32 - target_x).hypot(b.y as f32 - target_y);
                        da.total_cmp(&db)
                    })
                });

            if let Some(anchor) = anchor {
                let crossing_inazuma =
                    (anchor.name == "稻妻") != (cur_country == Some("稻妻"));
                let dist_cur = (current_center.0 - target_x).hypot(current_center.1 - target_y);
                let dist_anchor = (anchor.x as f32 - target_x).hypot(anchor.y as f32 - target_y);
                let switch_overhead = 1150.0;
                let (adx, ady) = TeleportClickSafeZone::compute_drag_target_offset(
                    anchor.x as f32,
                    anchor.y as f32,
                    target_x,
                    target_y,
                    3.0,
                    0.0,
                    0.0,
                );
                let segs = DragRunwayPlanner::estimate_drag_segments(adx, ady);
                let mut cost = switch_overhead + (segs as f32) * 520.0 + 420.0;
                // Crossing the sea between Inazuma and mainland strongly favors area switch.
                if crossing_inazuma && dist_cur > 700.0 {
                    cost *= 0.45;
                }
                if dist_cur > 900.0 && (dist_anchor + 450.0 < dist_cur || crossing_inazuma) {
                    candidates.push(TeleportPlan {
                        strategy: TeleportStrategy::SwitchAreaThenPlan { anchor },
                        estimated_cost_ms: cost,
                        drag_segments: segs,
                        target_country,
                    });
                }
            }
        }

        candidates
            .into_iter()
            .min_by(|a, b| a.estimated_cost_ms.total_cmp(&b.estimated_cost_ms))
            .unwrap_or(TeleportPlan {
                strategy: TeleportStrategy::DirectDrag {
                    landing_off_x: 0.0,
                    landing_off_y: 0.0,
                },
                estimated_cost_ms: 9999.0,
                drag_segments: 1,
                target_country,
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_feature_penalty_matches_thresholds() {
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(None), 0.0);
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(Some(100)), 1200.0);
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(Some(159)), 1200.0);
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(Some(160)), 600.0);
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(Some(259)), 600.0);
        assert_eq!(TeleportPathPlanner::low_feature_penalty_ms(Some(260)), 0.0);
    }

    #[test]
    fn plans_direct_click_when_target_centered_and_zoom_ok() {
        let plan = TeleportPathPlanner::plan_best_route(
            (100.0, 200.0),
            2.4,
            100.0,
            200.0,
            true,
            true,
            |_, _, _| Some(500),
        );
        assert_eq!(plan.strategy, TeleportStrategy::DirectClick);
    }

    #[test]
    fn plans_area_switch_from_liyue_to_watatsumi() {
        let plan = TeleportPathPlanner::plan_best_route(
            (270.0, -666.0),
            2.4,
            -755.6,
            -4001.1,
            true,
            true,
            |_, _, _| Some(400),
        );
        match plan.strategy {
            TeleportStrategy::SwitchAreaThenPlan { anchor } => assert_eq!(anchor.name, "稻妻"),
            other => panic!("expected SwitchAreaThenPlan to 稻妻, got {other:?}"),
        }
    }
}
