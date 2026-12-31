use std::time::Duration;

use bgi_capture::RoiRect;
use bgi_control::UiSnapshot;
use bgi_task::UiCategory;

/// Bounding-box union of two non-empty `RoiRect`s.
fn union_roi(a: RoiRect, b: RoiRect) -> RoiRect {
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = a.x.saturating_add(a.width).max(b.x.saturating_add(b.width));
    let y1 = a.y.saturating_add(a.height).max(b.y.saturating_add(b.height));
    RoiRect {
        x: x0,
        y: y0,
        width: x1.saturating_sub(x0),
        height: y1.saturating_sub(y0),
    }
}

fn pixel_rect_to_roi_rect(r: bgi_cv::PixelRect) -> Option<RoiRect> {
    if r.is_empty() {
        return None;
    }
    Some(RoiRect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    })
}

pub(super) struct FrameDemandInput<'a> {
    pub snapshot: &'a UiSnapshot,
    pub last_ui: UiCategory,
    pub is_replaying: bool,
    pub is_recording: bool,
    pub preview_consumer_active: bool,
    pub game_loading_active: bool,
    pub game_foreground: bool,
    pub ui_classify_elapsed: Duration,
    pub last_talk_seen_within_8s: bool,
    pub alt_pressed: bool,
    pub skill_cd_team_sync: bool,
    pub active_pathing: bool,
    pub lease_publish_hub: bool,
    pub auto_pick_leased: bool,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct FrameDemand {
    pub need_full_frame: bool,
    pub want_ui_classify_soon: bool,
    pub need_minimap_and_motion: bool,
    pub need_e_cooldown: bool,
    pub need_auto_pick: bool,
}

/// Returns the adaptive UI classification interval when at least one UI-state consumer
/// is enabled and the game window is in the foreground, or `None` to skip UI classification.
pub(super) fn ui_classify_interval(
    snapshot: &UiSnapshot,
    last_ui: UiCategory,
    last_talk_seen_within_8s: bool,
    game_foreground: bool,
) -> Option<Duration> {
    if !game_foreground {
        return None;
    }
    let any_ui_consumer = snapshot.config.auto_skip
        || snapshot.config.auto_eat
        || snapshot.config.skill_cd.enabled
        || snapshot.config.map_mask.enabled
        || (snapshot.config.quick_teleport && snapshot.config.quick_teleport_require_alt);
    if !any_ui_consumer {
        return None;
    }
    if last_ui == UiCategory::Unknown
        || (snapshot.config.auto_skip
            && (last_ui == UiCategory::Talk || last_talk_seen_within_8s))
    {
        Some(Duration::from_millis(250))
    } else if snapshot.config.auto_skip || snapshot.config.map_mask.enabled {
        Some(Duration::from_millis(500))
    } else {
        Some(Duration::from_millis(750))
    }
}

impl FrameDemand {
    pub(super) fn compute(input: FrameDemandInput<'_>) -> Self {
        let snapshot = input.snapshot;
        let in_gameplay = matches!(input.last_ui, UiCategory::Gameplay | UiCategory::Domain);
        let want_ui_classify_soon = ui_classify_interval(
            snapshot,
            input.last_ui,
            input.last_talk_seen_within_8s,
            input.game_foreground,
        )
        .is_some_and(|interval| {
            input.ui_classify_elapsed >= interval.saturating_sub(Duration::from_millis(30))
        });
        let auto_skip_full = snapshot.config.auto_skip
            && (input.last_ui == UiCategory::Talk || input.last_talk_seen_within_8s);
        let quick_tp_full = snapshot.config.quick_teleport
            && (!snapshot.config.quick_teleport_require_alt
                || input.alt_pressed
                || input.last_ui != UiCategory::Gameplay);

        let need_full_frame = input.is_replaying
            || input.is_recording
            || (snapshot.preview_enabled
                && !snapshot.config.capture_only_no_render
                && input.preview_consumer_active)
            || (snapshot.capturer_active
                && !snapshot.task_state.is_task_active()
                && input.game_loading_active)
            || !in_gameplay
            || (snapshot.config.auto_eat && input.game_foreground)
            || auto_skip_full
            || quick_tp_full
            || snapshot.config.map_mask.enabled
            || input.skill_cd_team_sync;

        Self {
            need_full_frame,
            want_ui_classify_soon,
            need_minimap_and_motion: input.active_pathing
                || input.lease_publish_hub
                || snapshot.task_state.is_task_active(),
            need_e_cooldown: snapshot.config.skill_cd.enabled,
            need_auto_pick: (snapshot.triggers_active && snapshot.config.pathing_auto_pick)
                || input.auto_pick_leased,
        }
    }

    /// 仅用于 60Hz 导航快拍帧的最小 ROI 集合（小地图 + 运动状态），
    /// 像素量仅为 1080p 全屏的 ~2.5%，避免把 `auto_skip` / `preview` 全屏需求带进 60Hz 节拍。
    pub(super) fn nav_only_rois(&self, w: u32, h: u32) -> Vec<RoiRect> {
        if !self.need_minimap_and_motion || w == 0 || h == 0 {
            return Vec::new();
        }
        let mut rois = Vec::with_capacity(2);
        rois.push(crate::cv_service::minimap_roi_rect(w, h));
        if let Some(m) = crate::cv_service::motion_status_roi_rect(w, h) {
            rois.push(m);
        }
        rois
    }

    /// Returns strictly <= 4 merged ROIs for partial capture when `!self.need_full_frame`.
    pub(super) fn capture_rois(&self, w: u32, h: u32) -> Vec<RoiRect> {
        let mut rois: Vec<RoiRect> = Vec::with_capacity(4);
        if self.need_full_frame || w == 0 || h == 0 {
            return rois;
        }
        // Slot 0: top-left UI region (covers minimap_roi_rect too) or minimap only.
        if self.want_ui_classify_soon {
            if let Some(tl) = bgi_cv::ui_templates::ui_classify_top_left_pixel_rect(w, h)
                .and_then(pixel_rect_to_roi_rect)
            {
                rois.push(tl);
            } else if self.need_minimap_and_motion {
                rois.push(crate::cv_service::minimap_roi_rect(w, h));
            }
            // Slot 1: top-right inventory button region.
            if let Some(inv) = bgi_cv::ui_templates::ui_classify_inventory_pixel_rect(w, h)
                .and_then(pixel_rect_to_roi_rect)
            {
                rois.push(inv);
            }
        } else if self.need_minimap_and_motion {
            rois.push(crate::cv_service::minimap_roi_rect(w, h));
        }

        // Slot 2: merge motion_status and e_cooldown into one bounding box if both needed.
        let motion_roi = self
            .need_minimap_and_motion
            .then(|| crate::cv_service::motion_status_roi_rect(w, h))
            .flatten();
        let cd_roi = self
            .need_e_cooldown
            .then(|| crate::skill_cd::e_cooldown_roi_rect(w, h))
            .flatten();
        match (motion_roi, cd_roi) {
            (Some(m), Some(c)) => rois.push(union_roi(m, c)),
            (Some(m), None) => rois.push(m),
            (None, Some(c)) => rois.push(c),
            (None, None) => {}
        }

        // Slot 3: auto-pick prompt region.
        if self.need_auto_pick {
            let (rx, ry, rw, rh) = bgi_cv::auto_pick_templates::auto_pick_capture_roi(w, h);
            if rw > 0 && rh > 0 {
                rois.push(RoiRect {
                    x: rx,
                    y: ry,
                    width: rw,
                    height: rh,
                });
            }
        }

        debug_assert!(rois.len() <= 4);
        rois
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::TaskState;
    use crate::trigger_runtime::TriggerRuntime;

    fn script_gameplay_snapshot() -> UiSnapshot {
        let mut snapshot = UiSnapshot::default();
        snapshot.triggers_active = true;
        snapshot.capturer_active = false;
        snapshot.preview_enabled = false;
        snapshot.config.pathing_auto_pick = false;
        snapshot.config.auto_skip = false;
        snapshot.config.auto_eat = false;
        snapshot.config.quick_teleport = false;
        snapshot.config.map_mask.enabled = false;
        snapshot.config.skill_cd.enabled = false;
        snapshot.task_state = TaskState::Script {
            task_id: 1,
            task_name: "JS: test".to_string(),
        };
        snapshot
    }

    #[test]
    fn frame_demand_includes_auto_pick_roi_when_script_leases_auto_pick() {
        let runtime = TriggerRuntime::new(false, false);
        assert!(!runtime.has_auto_pick_lease());

        let lease = runtime
            .task_leases()
            .lease("AutoPick", serde_json::json!({ "forceInteraction": true }))
            .expect("lease AutoPick");
        assert!(runtime.has_auto_pick_lease());

        let snapshot = script_gameplay_snapshot();
        let demand = FrameDemand::compute(FrameDemandInput {
            snapshot: &snapshot,
            last_ui: UiCategory::Gameplay,
            is_replaying: false,
            is_recording: false,
            preview_consumer_active: false,
            game_loading_active: false,
            game_foreground: true,
            ui_classify_elapsed: Duration::ZERO,
            last_talk_seen_within_8s: false,
            alt_pressed: false,
            skill_cd_team_sync: false,
            active_pathing: false,
            lease_publish_hub: false,
            auto_pick_leased: runtime.has_auto_pick_lease(),
        });
        assert!(!demand.need_full_frame);
        assert!(demand.need_auto_pick);

        let (rx, ry, rw, rh) = bgi_cv::auto_pick_templates::auto_pick_capture_roi(1920, 1080);
        let expected_roi = RoiRect {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
        };
        let rois = demand.capture_rois(1920, 1080);
        assert!(rois.len() <= 4);
        assert!(rois.contains(&expected_roi));

        drop(lease);
        assert!(!runtime.has_auto_pick_lease());
        let demand_after = FrameDemand::compute(FrameDemandInput {
            snapshot: &snapshot,
            last_ui: UiCategory::Gameplay,
            is_replaying: false,
            is_recording: false,
            preview_consumer_active: false,
            game_loading_active: false,
            game_foreground: true,
            ui_classify_elapsed: Duration::ZERO,
            last_talk_seen_within_8s: false,
            alt_pressed: false,
            skill_cd_team_sync: false,
            active_pathing: false,
            lease_publish_hub: false,
            auto_pick_leased: runtime.has_auto_pick_lease(),
        });
        assert!(!demand_after.need_auto_pick);
        assert!(!demand_after.capture_rois(1920, 1080).contains(&expected_roi));
    }
}
