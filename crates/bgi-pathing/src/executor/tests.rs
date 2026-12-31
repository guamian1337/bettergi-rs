use super::*;
use crate::fault_host::FaultHost;
use crate::{PathingInfo, Waypoint};
use bgi_task::FaultBoundary;

#[test]
fn injected_input_failure_suppresses_action() {
    let mut host = FaultHost::new(MockHost::new((0.0, 0.0)));
    host.injector
        .add(FaultBoundary::Input, 1, "input unavailable");
    host.key_tap(VK_W, 30);
    assert!(host.inner.events.is_empty());
}

#[test]
fn injected_recognition_failure_propagates() {
    let mut host = FaultHost::new(MockHost::new((0.0, 0.0)));
    host.injector
        .add(FaultBoundary::Minimap, 1, "minimap unavailable");
    let result = host.capture_minimap(None);
    assert_eq!(result.unwrap_err(), "minimap unavailable");
}

#[test]
fn injected_cancellation_is_observed() {
    let host = FaultHost::new(MockHost::new((0.0, 0.0)));
    host.injector.add(FaultBoundary::Cancellation, 1, "cancel");
    assert!(host.is_cancelled());
}

pub(crate) struct MockHost {
    pub(crate) cancelled: bool,
    pub(crate) capture_failures: usize,
    pub(crate) fail_on_focus: usize,
    fail_next_capture: bool,
    focus_calls: usize,
    pub(crate) capture_calls: usize,
    pub(crate) loading: bool,
    pub(crate) ocr_hits: Vec<OcrHit>,
    pub(crate) auto_pick_frame: Option<crate::auto_pick::AutoPickFrame>,
    pub(crate) checked_input_error: Option<String>,
    /// 前 N 次 capture_minimap 直接报错（段级重试测试用）。
    pub(crate) fail_captures: usize,
    /// 注入错误文案（默认 injected capture failure）。
    pub(crate) capture_error_text: String,
    pos: (f32, f32),
    angle: f32,
    pub(crate) events: Vec<String>,
    progress: Vec<(usize, usize)>,
    checkpoints: Vec<PathingCheckpoint>,
    bigmap_open: bool,
    clicked_tp_btn: bool,
    w_down: bool,
    turn_enabled: bool,
    move_step: f32,
}

impl MockHost {
    pub(crate) fn new(start: (f32, f32)) -> Self {
        Self {
            cancelled: false,
            capture_failures: 0,
            fail_on_focus: 0,
            fail_next_capture: false,
            focus_calls: 0,
            capture_calls: 0,
            loading: false,
            ocr_hits: Vec::new(),
            auto_pick_frame: None,
            checked_input_error: None,
            fail_captures: 0,
            capture_error_text: "injected capture failure".into(),
            pos: start,
            angle: 0.0,
            events: Vec::new(),
            progress: Vec::new(),
            checkpoints: Vec::new(),
            bigmap_open: false,
            clicked_tp_btn: false,
            w_down: false,
            turn_enabled: true,
            move_step: 2.5,
        }
    }
}

impl PathingHost for MockHost {
    fn is_cancelled(&self) -> bool {
        self.cancelled
    }
    fn current_waypoint_index(&self) -> Option<usize> {
        self.progress.last().map(|(index, _)| *index)
    }
    fn detect_loading(&mut self) -> Result<bool, String> {
        let loading = self.loading;
        self.loading = false;
        Ok(loading)
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {
        self.events.push("focus".into());
        self.focus_calls += 1;
        if self.fail_on_focus == self.focus_calls {
            self.fail_next_capture = true;
        }
    }
    fn capture_minimap(
        &mut self,
        prev: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        if self.fail_captures > 0 {
            self.fail_captures -= 1;
            return Err(self.capture_error_text.clone());
        }
        if self.fail_next_capture {
            self.fail_next_capture = false;
            return Err("injected capture failure".into());
        }
        if self.loading {
            self.loading = false;
            return Ok(None);
        }
        self.capture_calls += 1;
        if self.capture_failures == self.capture_calls {
            return Err("injected capture failure".into());
        }
        if self.clicked_tp_btn {
            self.pos = prev.unwrap_or(self.pos);
            self.clicked_tp_btn = false;
            self.bigmap_open = false;
        }
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: self.angle,
            camera_confidence: 0.9,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        if !self.bigmap_open {
            return Ok(None);
        }
        Ok(Some(BigMapObservation {
            projection: BigMapProjection {
                game_tl_x: 100.0,
                game_tl_y: 100.0,
                game_br_x: -100.0,
                game_br_y: -100.0,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers: 40,
        }))
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        if self.ocr_hits.is_empty() {
            Ok(vec![OcrHit {
                text: "传送".into(),
                center_x: 1600,
                center_y: 960,
                confidence: 1.0,
            }])
        } else {
            Ok(self.ocr_hits.clone())
        }
    }
    fn capture_auto_pick(&mut self) -> Result<Option<crate::auto_pick::AutoPickFrame>, String> {
        Ok(self.auto_pick_frame.clone())
    }
    fn key_tap_checked(
        &mut self,
        vk: u16,
        _: u64,
        frame_size: (u32, u32),
        observed_at: Instant,
    ) -> Result<(), String> {
        if observed_at.elapsed() > bgi_task::AUTO_PICK_MAX_OBSERVATION_AGE {
            return Err("自动拾取帧已过期".into());
        }
        if let Some(error) = &self.checked_input_error {
            return Err(error.clone());
        }
        assert_eq!(frame_size, (1280, 720));
        if vk == VK_F {
            self.events.push("press_F".into());
        }
        Ok(())
    }
    fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
        self.pos = (x, y);
    }
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {
        if self.w_down {
            let rad = self.angle.to_radians();
            // 0° points East (-game_x), 90° points South (-game_y).
            self.pos.0 -= rad.cos() * self.move_step;
            self.pos.1 -= rad.sin() * self.move_step;
        }
    }
    fn key_down(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = true;
        }
    }
    fn key_up(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = false;
        }
    }
    fn key_tap(&mut self, vk: u16, _: u64) {
        if vk == VK_M {
            self.bigmap_open = true;
        } else if vk == VK_F {
            if self.bigmap_open {
                self.clicked_tp_btn = true;
                self.events.push("confirm_tp_F".into());
            } else {
                self.events.push("press_F".into());
            }
        }
    }
    fn mouse_move_rel(&mut self, dx: i32, _: i32) {
        if self.turn_enabled {
            // Positive horizontal mouse movement turns clockwise (+degree in image coords).
            self.angle = (self.angle + (dx as f32) * 0.25).rem_euclid(360.0);
        }
    }
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        self.events.push(format!("click({x},{y})"));
        if x > 1400 && y > 800 {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn release_all_keys(&mut self) {
        self.w_down = false;
        self.events.push("release_all".into());
    }
    fn on_progress(&mut self, current_index: usize, total_points: usize) {
        self.progress.push((current_index, total_points));
    }
    fn on_checkpoint(&mut self, checkpoint: &PathingCheckpoint) {
        self.checkpoints.push(*checkpoint);
    }
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
    fn run_linnea_mining(&mut self, params: Option<&str>) -> Result<(), String> {
        self.events
            .push(format!("linnea_mining:{}", params.unwrap_or("")));
        Ok(())
    }
}

#[test]
fn mock_path_executor_runs_linnea_mining_action() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "MiningAction".into(),
            ..Default::default()
        },
        positions: vec![Waypoint {
            x: 0.0,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            action: Some("linnea_mining".into()),
            action_params: Some("mines=2,rounds=3".into()),
            ..Default::default()
        }],
        ..Default::default()
    };

    let mut host = MockHost::new((0.0, 0.0));
    PathExecutor::run(&mut host, "MiningAction", &task).unwrap();
    assert!(
        host.events
            .iter()
            .any(|event| event == "linnea_mining:mines=2,rounds=3"),
        "{:?}",
        host.events
    );
    assert!(
        !host.events.iter().any(|event| event.contains("暂未实现")),
        "linnea_mining 已支持，不应再报未实现: {:?}",
        host.events
    );
}

#[test]
fn mock_path_executor_teleports_walks_and_presses_f() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "MockRoute".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 10.0,
                y: 20.0,
                waypoint_type: "teleport".into(),
                move_mode: "walk".into(),
                action: None,
                action_params: None,
                ..Default::default()
            },
            Waypoint {
                x: 20.0,
                y: 20.0,
                waypoint_type: "target".into(),
                move_mode: "walk".into(),
                action: None,
                action_params: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };

    let mut host = MockHost::new((-500.0, -500.0));
    PathExecutor::run(&mut host, "MockRoute", &task).unwrap();
    assert_eq!(host.progress, vec![(1, 2), (2, 2)]);
    // 裸目标点不再按 F（拾取交给实时拾取触发器）
    assert!(!host.events.iter().any(|e| e == "press_F"));
    assert_eq!(host.events.last().map(String::as_str), Some("release_all"));
}

#[test]
fn resumes_after_teleport_without_replaying_completed_waypoints() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "ResumeRoute".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 10.0,
                y: 20.0,
                waypoint_type: "teleport".into(),
                ..Default::default()
            },
            Waypoint {
                x: 20.0,
                y: 20.0,
                waypoint_type: "path".into(),
                ..Default::default()
            },
            Waypoint {
                x: 30.0,
                y: 20.0,
                waypoint_type: "target".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let checkpoint = PathingCheckpoint::for_task(&task, 2).unwrap();
    let mut host = MockHost::new((29.0, 20.0));
    PathExecutor::run_from(&mut host, "ResumeRoute", &task, Some(&checkpoint)).unwrap();
    assert_eq!(host.progress, [(3, 3)]);
    assert_eq!(host.checkpoints, [checkpoint]);
    assert!(!host.events.iter().any(|event| event == "press_F"));
}

#[test]
fn retryable_segment_failure_is_retried() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "RetryRoute".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 10.0,
                y: 20.0,
                waypoint_type: "path".into(),
                ..Default::default()
            },
            Waypoint {
                x: 20.0,
                y: 20.0,
                waypoint_type: "target".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut host = MockHost::new((0.0, 0.0));
    host.fail_captures = 1;
    host.capture_error_text = "移动超时 (240s)".into();
    PathExecutor::run(&mut host, "RetryRoute", &task).unwrap();
    // 重试会重放当前段的 on_progress：wp1 两次 + wp2 一次
    assert_eq!(host.progress, vec![(1, 2), (1, 2), (2, 2)]);
    assert!(
        host.events
            .iter()
            .any(|e| e.contains("段执行失败，重试当前段"))
    );
}

#[test]
fn last_segment_failure_after_retry_returns_error() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "FailRoute".into(),
            ..Default::default()
        },
        positions: vec![Waypoint {
            x: 10.0,
            y: 20.0,
            waypoint_type: "path".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut host = MockHost::new((0.0, 0.0));
    host.fail_captures = 2;
    host.capture_error_text = "移动超时 (240s)".into();
    let err = PathExecutor::run(&mut host, "FailRoute", &task).unwrap_err();
    assert!(err.contains("移动超时"), "{err}");
    assert!(
        host.events
            .iter()
            .any(|e| e.contains("段重试后仍失败，跳过该段"))
    );
    // 两次尝试各触发一次 on_progress，但点位未完成
    assert_eq!(host.progress, vec![(1, 1), (1, 1)]);
    // 中止路径已松键
    assert!(!host.w_down);
}

#[test]
fn rejects_checkpoint_from_a_different_path() {
    let task = PathingTaskFile {
        positions: vec![Waypoint {
            x: 1.0,
            y: 2.0,
            ..Default::default()
        }],
        ..Default::default()
    };
    let checkpoint = PathingCheckpoint {
        path_fingerprint: 0,
        current_index: 0,
    };
    let mut host = MockHost::new((1.0, 2.0));
    let error =
        PathExecutor::run_from(&mut host, "route", &task, Some(&checkpoint)).unwrap_err();
    assert!(error.contains("不匹配"), "{error}");
    assert!(host.progress.is_empty());
}

#[test]
fn rotation_timeout_is_an_error() {
    let mut host = MockHost::new((0.0, 0.0));
    host.turn_enabled = false;
    let err = PathExecutor::wait_until_rotated_to(&mut host, 90.0, 1.0, 3).unwrap_err();
    assert!(err.contains("转向失败"), "{err}");
}

#[test]
fn close_approach_timeout_warns_and_continues() {
    // 对齐 C# MoveCloseTo：25 步走不到位只警告后继续（不报错），W 释放。
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 0.0;
    PathExecutor::move_close_to(&mut host, 20.0, 0.0, false).unwrap();
    assert!(!host.w_down);
}

#[test]
fn close_approach_reaches_within_2u() {
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 2.0;
    PathExecutor::move_close_to(&mut host, 20.0, 0.0, false).unwrap();
    assert!(!host.w_down);
}

struct CrossRegionMockHost {
    auto_pick_frame: Option<crate::auto_pick::AutoPickFrame>,
    checked_input_error: Option<String>,
    pos: (f32, f32),
    view_center: (f32, f32),
    half_x: f32,
    half_y: f32,
    bigmap_open: bool,
    region_drawer_open: bool,
    clicked_tp_btn: bool,
    events: Vec<String>,
}

impl PathingHost for CrossRegionMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        prev: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        if self.clicked_tp_btn {
            self.pos = prev.unwrap_or(self.pos);
            self.clicked_tp_btn = false;
            self.bigmap_open = false;
        }
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: 0.0,
            camera_confidence: 0.9,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        if !self.bigmap_open {
            return Ok(None);
        }
        Ok(Some(BigMapObservation {
            projection: BigMapProjection {
                game_tl_x: self.view_center.0 + self.half_x,
                game_tl_y: self.view_center.1 + self.half_y,
                game_br_x: self.view_center.0 - self.half_x,
                game_br_y: self.view_center.1 - self.half_y,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers: 35,
        }))
    }
    fn capture_ocr_roi(
        &mut self,
        norm_x0: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        if self.region_drawer_open && norm_x0 >= 0.60 {
            return Ok(vec![
                OcrHit {
                    text: "璃月".into(),
                    center_x: 1620,
                    center_y: 380,
                    confidence: 1.0,
                },
                OcrHit {
                    text: "稻妻".into(),
                    center_x: 1620,
                    center_y: 460,
                    confidence: 1.0,
                },
            ]);
        }
        Ok(vec![OcrHit {
            text: "传送".into(),
            center_x: 1600,
            center_y: 960,
            confidence: 1.0,
        }])
    }
    fn capture_auto_pick(&mut self) -> Result<Option<crate::auto_pick::AutoPickFrame>, String> {
        Ok(self.auto_pick_frame.clone())
    }
    fn key_tap_checked(
        &mut self,
        vk: u16,
        _: u64,
        frame_size: (u32, u32),
        observed_at: Instant,
    ) -> Result<(), String> {
        if observed_at.elapsed() > bgi_task::AUTO_PICK_MAX_OBSERVATION_AGE {
            return Err("自动拾取帧已过期".into());
        }
        if let Some(error) = &self.checked_input_error {
            return Err(error.clone());
        }
        assert_eq!(frame_size, (1280, 720));
        if vk == VK_F {
            self.events.push("press_F".into());
        }
        Ok(())
    }
    fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
        self.pos = (x, y);
    }
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, _: u16) {}
    fn key_up(&mut self, _: u16) {}
    fn key_tap(&mut self, vk: u16, _: u64) {
        if vk == VK_M {
            self.bigmap_open = true;
        } else if vk == VK_F && self.bigmap_open {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        self.events.push(format!("click({x},{y})"));
        if x >= 1700 && y >= 980 {
            self.region_drawer_open = true;
        } else if self.region_drawer_open && x == 1620 && y == 460 {
            self.region_drawer_open = false;
            self.view_center = (-4400.0, -3050.0);
            self.events.push("switched_to_inazuma".into());
        } else if x > 1400 && y > 800 {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        self.events.push(format!("drag({x1},{y1}->{x2},{y2})"));
        let dx_world = (x2 - x1) as f32 * (2.0 * self.half_x) / 1920.0;
        let dy_world = (y2 - y1) as f32 * (2.0 * self.half_y) / 1080.0;
        // Dragging content right shifts view center toward +x (game_tl_x > game_br_x).
        self.view_center.0 += dx_world;
        self.view_center.1 += dy_world;
    }
    fn mouse_wheel(&mut self, notches: i32) {
        if notches > 0 && self.half_x > 1000.0 {
            self.half_x = 1200.0;
            self.half_y = 675.0;
        }
    }
    fn release_all_keys(&mut self) {}
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn mock_cross_region_teleport_switches_country_before_panning() {
    let mut host = CrossRegionMockHost {
        auto_pick_frame: None,
        checked_input_error: None,
        pos: (270.0, -666.0),
        view_center: (270.0, -666.0),
        half_x: 400.0,
        half_y: 225.0,
        bigmap_open: false,
        region_drawer_open: false,
        clicked_tp_btn: false,
        events: Vec::new(),
    };

    TpTask::teleport(&mut host, -4350.0, -3010.0).unwrap();
    assert!(host.events.iter().any(|e| e == "switched_to_inazuma"));
    assert!((host.pos.0 - (-4350.0)).abs() < 1.0);
    assert!((host.pos.1 - (-3010.0)).abs() < 1.0);
}

#[test]
fn mock_cross_region_teleport_skips_country_switch_when_target_visible() {
    // Target (2877.0, -374.0) is the 须弥 anchor and cur_dist = 977 > 900, so
    // `should_switch_country` would trigger, yet at zoom≈5.0 it is already inside
    // the visible safe zone — TpTask must skip switching and finish by dragging/clicking.
    assert!(
        crate::planner::should_switch_country(Some((1900.0, -374.0)), 2877.0, -374.0).is_some()
    );
    let mut host = CrossRegionMockHost {
        auto_pick_frame: None,
        checked_input_error: None,
        pos: (1900.0, -374.0),
        view_center: (1900.0, -374.0),
        half_x: 2033.0,
        half_y: 1143.0,
        bigmap_open: true,
        region_drawer_open: false,
        clicked_tp_btn: false,
        events: Vec::new(),
    };

    TpTask::teleport(&mut host, 2877.0, -374.0).unwrap();
    assert!(
        !host.events.iter().any(|e| e == "switched_to_inazuma"),
        "should not switch country when target is already in safe zone, events={:?}",
        host.events
    );
    assert!(
        !host.events.iter().any(|e| e.starts_with("click(1760,") || e.starts_with("click(170") || e.starts_with("click(18")),
        "should not click bottom-right region switcher, events={:?}",
        host.events
    );
    assert!((host.pos.0 - 2877.0).abs() < 1.0);
    assert!((host.pos.1 - (-374.0)).abs() < 1.0);
}

struct ZoomInMockHost {
    auto_pick_frame: Option<crate::auto_pick::AutoPickFrame>,
    checked_input_error: Option<String>,
    pos: (f32, f32),
    view_center: (f64, f64),
    zoom: f32,
    bigmap_open: bool,
    clicked_tp_pin_zoomed_in: bool,
    clicked_tp_btn: bool,
    events: Vec<String>,
}

impl PathingHost for ZoomInMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        prev: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        if self.clicked_tp_btn {
            self.pos = prev.unwrap_or(self.pos);
            self.clicked_tp_btn = false;
            self.bigmap_open = false;
        }
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: 0.0,
            camera_confidence: 0.9,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        if !self.bigmap_open {
            return Ok(None);
        }
        let half_x = (1920.0 * self.zoom as f64 / 2.361) * 0.5;
        let half_y = (1080.0 * self.zoom as f64 / 2.361) * 0.5;
        Ok(Some(BigMapObservation {
            projection: BigMapProjection {
                game_tl_x: (self.view_center.0 + half_x) as f32,
                game_tl_y: (self.view_center.1 + half_y) as f32,
                game_br_x: (self.view_center.0 - half_x) as f32,
                game_br_y: (self.view_center.1 - half_y) as f32,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers: 75,
        }))
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        if self.clicked_tp_pin_zoomed_in {
            Ok(vec![OcrHit {
                text: "传送".into(),
                center_x: 1600,
                center_y: 960,
                confidence: 1.0,
            }])
        } else {
            Ok(vec![OcrHit {
                text: "八酝岛".into(),
                center_x: 1600,
                center_y: 960,
                confidence: 1.0,
            }])
        }
    }
    fn capture_auto_pick(&mut self) -> Result<Option<crate::auto_pick::AutoPickFrame>, String> {
        Ok(self.auto_pick_frame.clone())
    }
    fn key_tap_checked(
        &mut self,
        vk: u16,
        _: u64,
        frame_size: (u32, u32),
        observed_at: Instant,
    ) -> Result<(), String> {
        if observed_at.elapsed() > bgi_task::AUTO_PICK_MAX_OBSERVATION_AGE {
            return Err("自动拾取帧已过期".into());
        }
        if let Some(error) = &self.checked_input_error {
            return Err(error.clone());
        }
        assert_eq!(frame_size, (1280, 720));
        if vk == VK_F {
            self.events.push("press_F".into());
        }
        Ok(())
    }
    fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
        self.pos = (x, y);
    }
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, _: u16) {}
    fn key_up(&mut self, _: u16) {}
    fn key_tap(&mut self, vk: u16, _: u64) {
        if vk == VK_M {
            self.bigmap_open = true;
        } else if vk == VK_F && self.bigmap_open {
            self.clicked_tp_btn = true;
        } else if vk == VK_ESCAPE {
            self.bigmap_open = false;
        }
    }
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_move_client(&mut self, x: i32, y: i32) {
        self.events.push(format!("move_client({x},{y})"));
    }
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        self.events.push(format!("click({x},{y})"));
        if x > 1400 && y > 800 {
            self.clicked_tp_btn = true;
        } else if self.zoom <= BIGMAP_CLICK_MAX_ZOOM {
            self.clicked_tp_pin_zoomed_in = true;
        }
    }
    fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        self.events.push(format!("drag({x1},{y1}->{x2},{y2})"));
        let scale = self.zoom as f64 / 2.361;
        self.view_center.0 += (x2 - x1) as f64 * scale;
        self.view_center.1 += (y2 - y1) as f64 * scale;
    }
    fn mouse_drag_client_raw(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        _steps: u32,
        _step_delay_ms: u64,
        _hold_before_up_ms: u64,
    ) {
        if x1 == x2 && x1 < 80 {
            self.events.push(format!("slider({x1},{y1}->{x2},{y2})"));
            let t = ((y2 as f32 - 468.0) / (612.0 - 468.0)).clamp(0.0, 1.0);
            self.zoom = 1.0 + t * 5.0;
        } else {
            self.mouse_drag_client(x1, y1, x2, y2);
        }
    }
    fn mouse_wheel(&mut self, notches: i32) {
        self.events.push(format!("wheel({notches})"));
    }
    fn release_all_keys(&mut self) {}
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn mock_zooms_in_and_centers_before_clicking_teleport() {
    // Reproduces log scenario: map zoomed way out (zoom=5.8, span~4709x2655) with target near top edge.
    let mut host = ZoomInMockHost {
        auto_pick_frame: None,
        checked_input_error: None,
        pos: (9561.8, 5321.7),
        view_center: (9514.3, 4664.8),
        zoom: 5.8,
        bigmap_open: false,
        clicked_tp_pin_zoomed_in: false,
        clicked_tp_btn: false,
        events: Vec::new(),
    };

    TpTask::teleport(&mut host, 9561.8, 5321.7).unwrap();
    assert!(
        host.zoom <= BIGMAP_CLICK_MAX_ZOOM,
        "expected zoom <= 3.4, got {}",
        host.zoom
    );
    assert!(host.clicked_tp_pin_zoomed_in);
    assert!(
        host.events
            .iter()
            .any(|e| e.starts_with("slider(48,") || (e.starts_with("wheel(") && !e.contains('-'))),
        "expected slider zoom-in or wheel zoom-in, got {:?}",
        host.events
    );
}

struct LoadingFalsePositiveHost {
    poll_count: usize,
    clicked_tp_btn: bool,
    events: Vec<String>,
}

impl PathingHost for LoadingFalsePositiveHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        _: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        self.poll_count += 1;
        let pos = if self.poll_count <= 2 {
            (-5228.0, -6149.4)
        } else {
            (3656.2, 2433.5)
        };
        Ok(Some(MinimapObservation {
            game_x: pos.0,
            game_y: pos.1,
            confidence: 0.96,
            camera_angle: 0.0,
            camera_confidence: 0.9,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        Ok(Some(BigMapObservation {
            projection: BigMapProjection {
                game_tl_x: 3656.2 + 950.0,
                game_tl_y: 2433.5 + 540.0,
                game_br_x: 3656.2 - 950.0,
                game_br_y: 2433.5 - 540.0,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers: 60,
        }))
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        Ok(vec![OcrHit {
            text: "传送".into(),
            center_x: 1691,
            center_y: 1007,
            confidence: 1.0,
        }])
    }
    fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
    fn reset_minimap_prev_pos(&mut self) {
        self.events.push("reset_prev".into());
    }
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, _: u16) {}
    fn key_up(&mut self, _: u16) {}
    fn key_tap(&mut self, vk: u16, _: u64) {
        if vk == VK_F {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        if x > 1400 && y > 800 {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn release_all_keys(&mut self) {}
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn mock_teleport_ignores_distant_loading_false_positive() {
    let mut host = LoadingFalsePositiveHost {
        poll_count: 0,
        clicked_tp_btn: false,
        events: Vec::new(),
    };
    TpTask::teleport(&mut host, 3656.2, 2433.5).unwrap();
    assert!(
        host.poll_count >= 3,
        "should ignore first two far false positives"
    );
    assert!(host.events.iter().any(|e| e == "reset_prev"));
}

struct LayeredMapMockHost {
    pos: (f32, f32),
    bigmap_open: bool,
    on_underground_layer: bool,
    clicked_tp_btn: bool,
    events: Vec<String>,
}

impl PathingHost for LayeredMapMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        prev: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        if self.clicked_tp_btn {
            self.pos = prev.unwrap_or(self.pos);
            self.clicked_tp_btn = false;
            self.bigmap_open = false;
        }
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: 0.0,
            camera_confidence: 0.9,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        if !self.bigmap_open {
            return Ok(None);
        }
        let inliers = if self.on_underground_layer { 4 } else { 72 };
        Ok(Some(BigMapObservation {
            projection: BigMapProjection {
                game_tl_x: 960.0,
                game_tl_y: 540.0,
                game_br_x: -960.0,
                game_br_y: -540.0,
                frame_width: 1920,
                frame_height: 1080,
            },
            inliers,
        }))
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        Ok(vec![OcrHit {
            text: "传送".into(),
            center_x: 1691,
            center_y: 1007,
            confidence: 1.0,
        }])
    }
    fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, _: u16) {}
    fn key_up(&mut self, _: u16) {}
    fn key_tap(&mut self, vk: u16, _: u64) {
        if vk == VK_M {
            self.bigmap_open = true;
        } else if vk == VK_F && self.bigmap_open {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        self.events.push(format!("click({x},{y})"));
        if x == 1843 && y == 503 {
            self.on_underground_layer = false;
            self.events.push("switched_to_ground_layer".into());
        } else if x > 1400 && y > 800 {
            self.clicked_tp_btn = true;
        }
    }
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn detect_bigmap_layer_buttons(&mut self) -> Result<BigMapLayerButtons, String> {
        if self.bigmap_open && self.on_underground_layer {
            Ok(BigMapLayerButtons {
                underground_switch: Some((1841, 577)),
                to_ground: Some((1843, 503)),
            })
        } else {
            Ok(BigMapLayerButtons::default())
        }
    }
    fn release_all_keys(&mut self) {}
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn mock_switches_from_layered_map_to_ground_before_teleport() {
    let mut host = LayeredMapMockHost {
        pos: (0.0, 0.0),
        bigmap_open: true,
        on_underground_layer: true,
        clicked_tp_btn: false,
        events: Vec::new(),
    };
    TpTask::teleport(&mut host, 25.0, -30.0).unwrap();
    assert!(!host.on_underground_layer);
    assert!(host.events.iter().any(|e| e == "switched_to_ground_layer"));
}

struct ActionMoveMockHost {
    pos: (f32, f32),
    motion: MotionStatus,
    w_down: bool,
    events: Vec<String>,
}

impl PathingHost for ActionMoveMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        _: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: 180.0,
            camera_confidence: 0.9,
            motion: self.motion,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        Ok(None)
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        Ok(Vec::new())
    }
    fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {
        if self.w_down {
            self.pos.0 += 4.0;
        }
    }
    fn key_down(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = true;
        }
    }
    fn key_up(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = false;
        }
    }
    fn key_tap(&mut self, vk: u16, _: u64) {
        self.events.push(format!("key_tap({vk:#x})"));
        if vk == VK_SPACE {
            self.motion = MotionStatus::Fly;
        }
    }
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {
        self.events.push("left_click".into());
        self.motion = MotionStatus::Normal;
    }
    fn mouse_right_click(&mut self) {
        self.events.push("right_dash".into());
    }
    fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn detect_motion_status(&mut self) -> Result<MotionStatus, String> {
        Ok(self.motion)
    }
    fn release_all_keys(&mut self) {}
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn mock_dash_jump_and_fly_move_modes() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "ActionTest".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 12.0,
                y: 0.0,
                waypoint_type: "path".into(),
                move_mode: "dash".into(),
                action: None,
                action_params: None,
                ..Default::default()
            },
            Waypoint {
                x: 24.0,
                y: 0.0,
                waypoint_type: "path".into(),
                move_mode: "jump".into(),
                action: None,
                action_params: None,
                ..Default::default()
            },
            Waypoint {
                x: 36.0,
                y: 0.0,
                waypoint_type: "path".into(),
                move_mode: "fly".into(),
                action: Some("stop_flying".into()),
                action_params: None,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut host = ActionMoveMockHost {
        pos: (0.0, 0.0),
        motion: MotionStatus::Normal,
        w_down: false,
        events: Vec::new(),
    };
    PathExecutor::run(&mut host, "ActionTest", &task).unwrap();
    assert!(host.events.iter().any(|e| e == "right_dash"));
    assert!(host.events.iter().any(|e| e == "key_tap(0x20)"));
    assert!(host.events.iter().any(|e| e == "left_click"));
}

#[test]
fn retryable_error_matches_revive_swimming_and_excludes_hard_errors() {
    assert!(is_retryable_error("检测到复苏界面，存在角色被击败，前往七天神像复活"));
    assert!(is_retryable_error("战斗过程检测到游泳，前往七天神像重试"));
    assert!(is_retryable_error("回血完成后重试路线"));
    assert!(is_retryable_error("路线出现3次卡死"));
    assert!(is_retryable_error("[3/10] 移动超时"));

    assert!(!is_retryable_error(
        "检测到复苏界面，存在角色被击败，前往七天神像复活；恢复失败：传送失败"
    ));
    assert!(!is_retryable_error("已手动停止寻路"));
    assert!(!is_retryable_error("自动战斗超时结束"));
    assert!(!is_retryable_error("队伍存在未识别身份，禁止执行战斗脚本"));
}

struct ReviveRetryMockHost {
    pos: (f32, f32),
    fight_calls: usize,
    minimap_resets: usize,
    events: Vec<String>,
}

impl PathingHost for ReviveRetryMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        _prev: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        Ok(Some(MinimapObservation {
            game_x: self.pos.0,
            game_y: self.pos.1,
            confidence: 0.99,
            camera_angle: 0.0,
            camera_confidence: 0.95,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        Ok(None)
    }
    fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
        Ok(Vec::new())
    }
    fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
        self.pos = (x, y);
    }
    fn reset_minimap_prev_pos(&mut self) {
        self.minimap_resets += 1;
    }
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, _: u16) {}
    fn key_up(&mut self, _: u16) {}
    fn key_tap(&mut self, _: u16, _: u64) {}
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn release_all_keys(&mut self) {
        self.events.push("release_all_keys".into());
    }
    fn run_fight(&mut self, _params: Option<&str>) -> Result<(), String> {
        self.fight_calls += 1;
        if self.fight_calls == 1 {
            return Err("检测到复苏界面，存在角色被击败，前往七天神像复活".into());
        }
        Ok(())
    }
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn revive_in_fight_retries_current_segment_instead_of_aborting_route() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "ReviveRetryTest".into(),
            ..Default::default()
        },
        positions: vec![Waypoint {
            x: 10.0,
            y: 20.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            action: Some("fight".into()),
            action_params: None,
            ..Default::default()
        }],
        ..Default::default()
    };
    let mut host = ReviveRetryMockHost {
        pos: (10.0, 20.0),
        fight_calls: 0,
        minimap_resets: 0,
        events: Vec::new(),
    };
    PathExecutor::run(&mut host, "ReviveRetryTest", &task).unwrap();
    assert_eq!(host.fight_calls, 2);
    assert!(host.minimap_resets >= 2);
    assert!(host.events.iter().any(|e| e.contains("重试当前段")));
}

#[test]
fn move_to_arrives_at_1_5u() {
    // 公版 MoveTo 阈值在 TeyvatMap 2048 块为 4，折算世界坐标为 2.0。
    let item = PlannedWaypoint {
        index: 0,
        waypoint: Waypoint {
            x: 1.5,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            ..Default::default()
        },
        basic_action_supported: true,
    };
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 0.0;
    let mut in_trap = 0usize;
    PathExecutor::move_to(&mut host, &item, 1, &mut in_trap).unwrap();
    assert!(!host.w_down);
    assert_eq!(host.pos, (0.0, 0.0));
}

struct OutlierMoveMockHost {
    capture_calls: usize,
    w_down: bool,
    events: Vec<String>,
}

impl PathingHost for OutlierMoveMockHost {
    fn is_cancelled(&self) -> bool {
        false
    }
    fn dpi_scale(&self) -> f32 {
        1.0
    }
    fn focus_game_window(&mut self) {}
    fn capture_minimap(
        &mut self,
        _: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        self.capture_calls += 1;
        // Call 1: initial locate at (0, 0) -> dist 10.0 to (-10, 0), angle 0°.
        // Call 2: wait_until_rotated_to at (0, 0) -> diff 0°, returns Ok immediately.
        // Call 3: loop frame 1 single-frame outlier at (851.2, 0) -> dist 861.2 to (-10, 0).
        // Call 4+: recovered frame at (-8.0, 0) -> dist 2.0 <= 2.0, arrives.
        let pos = match self.capture_calls {
            1 | 2 => (0.0, 0.0),
            3 => (851.2, 0.0),
            _ => (-8.0, 0.0),
        };
        Ok(Some(MinimapObservation {
            game_x: pos.0,
            game_y: pos.1,
            confidence: 0.99,
            camera_angle: 0.0,
            camera_confidence: 0.95,
            motion: MotionStatus::Normal,
        }))
    }
    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        Ok(None)
    }
    fn capture_ocr_roi(
        &mut self,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> Result<Vec<OcrHit>, String> {
        Ok(Vec::new())
    }
    fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
    fn reset_minimap_prev_pos(&mut self) {}
    fn sleep_ms(&mut self, _: u64) {}
    fn key_down(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = true;
        }
    }
    fn key_up(&mut self, vk: u16) {
        if vk == VK_W {
            self.w_down = false;
        }
    }
    fn key_tap(&mut self, _: u16, _: u64) {}
    fn mouse_move_rel(&mut self, _: i32, _: i32) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
    fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
    fn mouse_wheel(&mut self, _: i32) {}
    fn release_all_keys(&mut self) {
        self.w_down = false;
    }
    fn on_progress(&mut self, _: usize, _: usize) {}
    fn on_log(&mut self, _: LogLevel, msg: String) {
        self.events.push(msg);
    }
}

#[test]
fn move_to_survives_single_frame_outlier_and_recovers() {
    let item = PlannedWaypoint {
        index: 0,
        waypoint: Waypoint {
            x: -10.0,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            ..Default::default()
        },
        basic_action_supported: true,
    };
    let mut host = OutlierMoveMockHost {
        capture_calls: 0,
        w_down: false,
        events: Vec::new(),
    };
    let mut in_trap = 0usize;
    PathExecutor::move_to(&mut host, &item, 1, &mut in_trap).unwrap();
    assert!(!host.w_down);
    assert!(host.capture_calls >= 4);
}

#[test]
fn move_to_skips_stuck_escape_when_climb() {
    let item = PlannedWaypoint {
        index: 0,
        waypoint: Waypoint {
            x: -10.0,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "climb".into(),
            ..Default::default()
        },
        basic_action_supported: true,
    };
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 2.0;
    let mut in_trap = 0usize;
    PathExecutor::move_to(&mut host, &item, 1, &mut in_trap).unwrap();
    assert_eq!(in_trap, 0);
    assert!(!host.w_down);
    assert!(!host.events.iter().any(|e| e.contains("执行脱困")));
}

#[test]
fn move_close_to_finishes_at_0_8u() {
    // 公版 MoveCloseTo 阈值在 TeyvatMap 2048 块为 2，折算世界坐标为 1.0。
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 0.0;
    PathExecutor::move_close_to(&mut host, 0.8, 0.0, false).unwrap();
    assert!(!host.w_down);
    assert_eq!(host.pos, (0.0, 0.0));
    assert!(!host.events.iter().any(|e| e.contains("精确接近超时")));
}

#[test]
fn move_close_to_does_not_stop_early_at_1_5u() {
    let mut host = MockHost::new((0.0, 0.0));
    host.move_step = 0.0;
    PathExecutor::move_close_to(&mut host, 1.5, 0.0, false).unwrap();
    assert!(!host.w_down);
    assert!(host.events.iter().any(|e| e.contains("精确接近超时")));
}

#[test]
fn asha_false_fly_motion_still_dashes_and_runs() {
    // 复现附身阿夏时右下角出现 Space 提示而被误判为 MotionStatus::Fly 的场景：
    // dash / run 必须像 C# PathExecutor.cs 一样照常触发右键冲刺/疾跑。
    struct RightSprintMockHost {
        pos: (f64, f64),
        motion: MotionStatus,
        w_down: bool,
        events: Vec<String>,
    }
    impl PathingHost for RightSprintMockHost {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn dpi_scale(&self) -> f32 {
            1.0
        }
        fn focus_game_window(&mut self) {}
        fn capture_minimap(
            &mut self,
            _: Option<(f32, f32)>,
        ) -> Result<Option<MinimapObservation>, String> {
            let obs = MinimapObservation {
                game_x: self.pos.0 as f32,
                game_y: self.pos.1 as f32,
                confidence: 0.99,
                camera_angle: 180.0,
                camera_confidence: 0.95,
                motion: self.motion,
            };
            if self.w_down {
                self.pos.0 += 4.0;
            }
            Ok(Some(obs))
        }
        fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
            Ok(None)
        }
        fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
            Ok(Vec::new())
        }
        fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
        fn reset_minimap_prev_pos(&mut self) {}
        fn sleep_ms(&mut self, _: u64) {}
        fn key_down(&mut self, vk: u16) {
            if vk == VK_W {
                self.w_down = true;
            }
        }
        fn key_up(&mut self, vk: u16) {
            if vk == VK_W {
                self.w_down = false;
            }
        }
        fn key_tap(&mut self, _: u16, _: u64) {}
        fn mouse_move_rel(&mut self, _: i32, _: i32) {}
        fn mouse_left_click(&mut self) {}
        fn mouse_right_click(&mut self) {
            self.events.push("right_dash".into());
        }
        fn mouse_right_down(&mut self) {
            self.events.push("right_down".into());
        }
        fn mouse_right_up(&mut self) {
            self.events.push("right_up".into());
        }
        fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
        fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
        fn mouse_wheel(&mut self, _: i32) {}
        fn release_all_keys(&mut self) {}
        fn on_progress(&mut self, _: usize, _: usize) {}
        fn on_log(&mut self, _: LogLevel, _: String) {}
    }

    let task = PathingTaskFile {
        info: PathingInfo {
            name: "AshaSprintTest".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 16.0,
                y: 0.0,
                waypoint_type: "path".into(),
                move_mode: "dash".into(),
                ..Default::default()
            },
            Waypoint {
                x: 60.0,
                y: 0.0,
                waypoint_type: "path".into(),
                move_mode: "run".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut host = RightSprintMockHost {
        pos: (0.0, 0.0),
        motion: MotionStatus::Fly,
        w_down: false,
        events: Vec::new(),
    };
    PathExecutor::run(&mut host, "AshaSprintTest", &task).unwrap();
    assert!(host.events.iter().any(|e| e == "right_dash"), "{:?}", host.events);
    assert!(host.events.iter().any(|e| e == "right_down"), "{:?}", host.events);
    assert!(host.events.iter().any(|e| e == "right_up"), "{:?}", host.events);
}

#[test]
fn mock_far_resort_zooms_out_past_5_before_dragging() {
    // 复现 p18288.log:703 从挪德卡莱 (10416, 1658, zoom=2.53) 传送至度假村 (13617, 380)：
    // 必须在拖拽跨海前通过 mouse_wheel_zoom 一次性缩放到 >= 5.0。
    struct FarZoomOutHost {
        view_center: (f64, f64),
        zoom: f32,
        bigmap_open: bool,
        clicked_tp_btn: bool,
        max_zoom_before_drag: f32,
        saw_drag: bool,
        zoom_wheel_calls: Vec<i32>,
    }
    impl PathingHost for FarZoomOutHost {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn dpi_scale(&self) -> f32 {
            1.0
        }
        fn focus_game_window(&mut self) {}
        fn capture_minimap(
            &mut self,
            _: Option<(f32, f32)>,
        ) -> Result<Option<MinimapObservation>, String> {
            Ok(Some(MinimapObservation {
                game_x: 13616.8,
                game_y: 380.3,
                confidence: 0.98,
                camera_angle: 0.0,
                camera_confidence: 0.95,
                motion: MotionStatus::Normal,
            }))
        }
        fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
            if !self.bigmap_open {
                return Ok(None);
            }
            let half_w = 960.0 * self.zoom / 2.361;
            let half_h = 540.0 * self.zoom / 2.361;
            Ok(Some(BigMapObservation {
                projection: BigMapProjection {
                    game_tl_x: self.view_center.0 as f32 + half_w,
                    game_tl_y: self.view_center.1 as f32 + half_h,
                    game_br_x: self.view_center.0 as f32 - half_w,
                    game_br_y: self.view_center.1 as f32 - half_h,
                    frame_width: 1920,
                    frame_height: 1080,
                },
                inliers: 150,
            }))
        }
        fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
            Ok(vec![OcrHit {
                text: "传送".into(),
                center_x: 1691,
                center_y: 1007,
                confidence: 0.99,
            }])
        }
        fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
        fn reset_minimap_prev_pos(&mut self) {}
        fn sleep_ms(&mut self, _: u64) {}
        fn key_down(&mut self, _: u16) {}
        fn key_up(&mut self, _: u16) {}
        fn key_tap(&mut self, vk: u16, _: u64) {
            if vk == VK_M {
                self.bigmap_open = true;
            } else if vk == VK_F && self.bigmap_open {
                self.clicked_tp_btn = true;
            }
        }
        fn mouse_move_rel(&mut self, _: i32, _: i32) {}
        fn mouse_move_client(&mut self, _: i32, _: i32) {}
        fn mouse_left_click(&mut self) {}
        fn mouse_left_click_client(&mut self, x: i32, y: i32) {
            if x > 1400 && y > 800 {
                self.clicked_tp_btn = true;
            }
        }
        fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
            if !self.saw_drag {
                self.saw_drag = true;
                self.max_zoom_before_drag = self.zoom;
            }
            let scale = self.zoom as f64 / 2.361;
            self.view_center.0 += (x2 - x1) as f64 * scale;
            self.view_center.1 += (y2 - y1) as f64 * scale;
        }
        fn mouse_drag_client_raw(
            &mut self,
            x1: i32,
            y1: i32,
            x2: i32,
            y2: i32,
            _steps: u32,
            _step_delay_ms: u64,
            _hold_before_up_ms: u64,
        ) {
            if x1 == x2 && x1 < 80 {
                self.zoom_wheel_calls.push(y2 - y1);
                let t = ((y2 as f32 - 468.0) / (612.0 - 468.0)).clamp(0.0, 1.0);
                self.zoom = 1.0 + t * 5.0;
            } else {
                self.mouse_drag_client(x1, y1, x2, y2);
            }
        }
        fn mouse_wheel(&mut self, _: i32) {
            panic!("TpTask 缩放严禁调用 mouse_wheel");
        }
        fn mouse_wheel_zoom(&mut self, _: i32) {
            panic!("TpTask 缩放严禁调用 mouse_wheel_zoom");
        }
        fn release_all_keys(&mut self) {}
        fn on_progress(&mut self, _: usize, _: usize) {}
        fn on_log(&mut self, _: LogLevel, _: String) {}
    }

    let mut host = FarZoomOutHost {
        view_center: (10416.8, 1657.9),
        zoom: 2.53,
        bigmap_open: false,
        clicked_tp_btn: false,
        max_zoom_before_drag: 0.0,
        saw_drag: false,
        zoom_wheel_calls: Vec::new(),
    };

    TpTask::teleport(&mut host, 13616.8, 380.3).unwrap();
    assert!(host.saw_drag);
    assert!(
        host.max_zoom_before_drag >= 5.0,
        "expected zoom >= 5.0 before dragging across ocean, got {}",
        host.max_zoom_before_drag
    );
    assert!(
        host.zoom_wheel_calls.iter().any(|&d| d > 50),
        "expected slider zoom-out drag (dy > 50), got {:?}",
        host.zoom_wheel_calls
    );
    assert!(host.clicked_tp_btn);
}

#[test]
fn mock_far_resort_falls_back_to_slider_track_click_without_wheel() {
    // 若左侧滑块拖拽因遮挡/动画未生效，必须改用直点左侧滑块轨道兜底，严禁调用任何滚轮事件。
    struct SliderTrackFallbackHost {
        view_center: (f64, f64),
        zoom: f32,
        bigmap_open: bool,
        saw_slider_drag: bool,
        slider_clicks: Vec<(i32, i32)>,
        wheel_calls: Vec<i32>,
        max_zoom_before_drag: f32,
        saw_drag: bool,
    }
    impl PathingHost for SliderTrackFallbackHost {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn dpi_scale(&self) -> f32 {
            1.0
        }
        fn focus_game_window(&mut self) {}
        fn capture_minimap(
            &mut self,
            _: Option<(f32, f32)>,
        ) -> Result<Option<MinimapObservation>, String> {
            Ok(Some(MinimapObservation {
                game_x: 13616.8,
                game_y: 380.3,
                confidence: 0.98,
                camera_angle: 0.0,
                camera_confidence: 0.95,
                motion: MotionStatus::Normal,
            }))
        }
        fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
            if !self.bigmap_open {
                return Ok(None);
            }
            let half_w = 960.0 * self.zoom / 2.361;
            let half_h = 540.0 * self.zoom / 2.361;
            Ok(Some(BigMapObservation {
                projection: BigMapProjection {
                    game_tl_x: self.view_center.0 as f32 + half_w,
                    game_tl_y: self.view_center.1 as f32 + half_h,
                    game_br_x: self.view_center.0 as f32 - half_w,
                    game_br_y: self.view_center.1 as f32 - half_h,
                    frame_width: 1920,
                    frame_height: 1080,
                },
                inliers: 150,
            }))
        }
        fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
            Ok(vec![OcrHit {
                text: "传送".into(),
                center_x: 1691,
                center_y: 1007,
                confidence: 0.99,
            }])
        }
        fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
        fn reset_minimap_prev_pos(&mut self) {}
        fn sleep_ms(&mut self, _: u64) {}
        fn key_down(&mut self, _: u16) {}
        fn key_up(&mut self, _: u16) {}
        fn key_tap(&mut self, vk: u16, _: u64) {
            if vk == VK_M {
                self.bigmap_open = true;
            }
        }
        fn mouse_move_rel(&mut self, _: i32, _: i32) {}
        fn mouse_move_client(&mut self, _: i32, _: i32) {}
        fn mouse_left_click(&mut self) {}
        fn mouse_left_click_client(&mut self, x: i32, y: i32) {
            if x < 80 {
                self.slider_clicks.push((x, y));
                let t = ((y as f32 - 468.0) / (612.0 - 468.0)).clamp(0.0, 1.0);
                self.zoom = 1.0 + t * 5.0;
            }
        }
        fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
            if !self.saw_drag {
                self.saw_drag = true;
                self.max_zoom_before_drag = self.zoom;
            }
            let scale = self.zoom as f64 / 2.361;
            self.view_center.0 += (x2 - x1) as f64 * scale;
            self.view_center.1 += (y2 - y1) as f64 * scale;
        }
        fn mouse_drag_client_raw(
            &mut self,
            x1: i32,
            y1: i32,
            x2: i32,
            y2: i32,
            _steps: u32,
            _step_delay_ms: u64,
            _hold_before_up_ms: u64,
        ) {
            if x1 == x2 && x1 < 80 {
                self.saw_slider_drag = true; // intentionally no zoom change
            } else {
                self.mouse_drag_client(x1, y1, x2, y2);
            }
        }
        fn mouse_wheel(&mut self, notches: i32) {
            self.wheel_calls.push(notches);
        }
        fn mouse_wheel_zoom(&mut self, notches: i32) {
            self.wheel_calls.push(notches);
        }
        fn release_all_keys(&mut self) {}
        fn on_progress(&mut self, _: usize, _: usize) {}
        fn on_log(&mut self, _: LogLevel, _: String) {}
    }

    let mut host = SliderTrackFallbackHost {
        view_center: (10416.8, 1657.9),
        zoom: 2.53,
        bigmap_open: false,
        saw_slider_drag: false,
        slider_clicks: Vec::new(),
        wheel_calls: Vec::new(),
        max_zoom_before_drag: 0.0,
        saw_drag: false,
    };
    TpTask::teleport(&mut host, 13616.8, 380.3).unwrap();
    assert!(host.saw_slider_drag);
    assert!(!host.slider_clicks.is_empty(), "expected slider track click fallback");
    assert!(host.saw_drag);
    assert!(host.max_zoom_before_drag >= 5.0);
    assert!(
        host.wheel_calls.is_empty(),
        "bigmap zoom must never call mouse wheel, got {:?}",
        host.wheel_calls
    );
}

#[test]
fn orientation_rotation_timeout_warns_and_continues() {
    let task = PathingTaskFile {
        info: PathingInfo {
            name: "OrientationTimeoutRoute".into(),
            ..Default::default()
        },
        positions: vec![
            Waypoint {
                x: 0.0,
                y: 0.0,
                waypoint_type: "path".into(),
                ..Default::default()
            },
            Waypoint {
                x: 10.0,
                y: 0.0,
                waypoint_type: "orientation".into(),
                action: Some("log_output".into()),
                action_params: Some("orientation_after_turn".into()),
                ..Default::default()
            },
            Waypoint {
                x: 0.5,
                y: 0.0,
                waypoint_type: "path".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    let mut host = MockHost::new((0.0, 0.0));
    // 初始朝向 0°，从 (0, 0) 看向 (10, 0) 对应 180°；关闭转向使 wait_until_rotated_to 超时。
    host.turn_enabled = false;

    PathExecutor::run(&mut host, "OrientationTimeoutRoute", &task).unwrap();
    assert!(
        host.events
            .iter()
            .any(|e| e.contains("方位点转向失败") && e.contains("继续执行")),
        "expected warn log on orientation rotation timeout, got {:?}",
        host.events
    );
    assert!(
        host.events
            .iter()
            .any(|e| e.contains("orientation_after_turn")),
        "expected subsequent log_output action to still execute, got {:?}",
        host.events
    );
    assert_eq!(host.progress, vec![(1, 3), (2, 3), (3, 3)]);
}

#[test]
fn combat_script_executed_short_macro_resets_pos_and_waits_1s_while_noop_skips() {
    struct CombatScriptHost {
        pos: (f32, f32),
        executed_count: usize,
        after_script: bool,
        resets_after_script: usize,
        sleeps_after_script: Vec<u64>,
        scripts_run: Vec<String>,
    }
    impl PathingHost for CombatScriptHost {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn dpi_scale(&self) -> f32 {
            1.0
        }
        fn focus_game_window(&mut self) {}
        fn capture_minimap(
            &mut self,
            _: Option<(f32, f32)>,
        ) -> Result<Option<MinimapObservation>, String> {
            Ok(Some(MinimapObservation {
                game_x: self.pos.0,
                game_y: self.pos.1,
                confidence: 0.99,
                camera_angle: 0.0,
                camera_confidence: 0.95,
                motion: MotionStatus::Normal,
            }))
        }
        fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
            Ok(None)
        }
        fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
            Ok(Vec::new())
        }
        fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
            self.pos = (x, y);
        }
        fn reset_minimap_prev_pos(&mut self) {
            if self.after_script {
                self.resets_after_script += 1;
            }
        }
        fn sleep_ms(&mut self, ms: u64) {
            if self.after_script {
                self.sleeps_after_script.push(ms);
            }
        }
        fn key_down(&mut self, _: u16) {}
        fn key_up(&mut self, _: u16) {}
        fn key_tap(&mut self, _: u16, _: u64) {}
        fn mouse_move_rel(&mut self, _: i32, _: i32) {}
        fn mouse_left_click(&mut self) {}
        fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
        fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
        fn mouse_wheel(&mut self, _: i32) {}
        fn run_combat_script(&mut self, script: &str) -> Result<usize, String> {
            self.scripts_run.push(script.to_string());
            self.after_script = true;
            // 零耗时立即返回，验证不再受 <80ms 墙钟猜测误杀。
            Ok(self.executed_count)
        }
        fn release_all_keys(&mut self) {}
        fn on_progress(&mut self, _: usize, _: usize) {}
        fn on_log(&mut self, _: LogLevel, _: String) {}
    }

    let make_wp = |script: &str| PlannedWaypoint {
        index: 0,
        waypoint: Waypoint {
            x: 0.0,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            action: Some("combat_script".into()),
            action_params: Some(script.into()),
            ..Default::default()
        },
        basic_action_supported: true,
    };

    // Case A: 极短真实宏（例如 keypress(t)，耗时 <1ms 但 executed == 1）必须重置位置提示并等待 1000ms
    let mut host_exec = CombatScriptHost {
        pos: (0.0, 0.0),
        executed_count: 1,
        after_script: false,
        resets_after_script: 0,
        sleeps_after_script: Vec::new(),
        scripts_run: Vec::new(),
    };
    let mut in_trap = 0usize;
    PathExecutor::execute_waypoint(&mut host_exec, &make_wp("keypress(t)"), 1, &mut in_trap, None)
        .unwrap();
    assert_eq!(host_exec.scripts_run, vec!["keypress(t)"]);
    assert_eq!(host_exec.resets_after_script, 1, "executed > 0 must reset minimap prev pos");
    assert_eq!(host_exec.sleeps_after_script, vec![1000], "executed > 0 must wait 1000ms");

    // Case B: 全跳过 / 空执行（executed == 0）必须跳过重置位置提示与 1000ms 等待
    let mut host_noop = CombatScriptHost {
        pos: (0.0, 0.0),
        executed_count: 0,
        after_script: false,
        resets_after_script: 0,
        sleeps_after_script: Vec::new(),
        scripts_run: Vec::new(),
    };
    PathExecutor::execute_waypoint(&mut host_noop, &make_wp("万叶 e"), 1, &mut in_trap, None)
        .unwrap();
    assert_eq!(host_noop.scripts_run, vec!["万叶 e"]);
    assert_eq!(host_noop.resets_after_script, 0, "executed == 0 must skip minimap prev pos reset");
    assert!(host_noop.sleeps_after_script.is_empty(), "executed == 0 must skip 1000ms wait");
}

#[test]
fn move_to_calls_wait_until_rotated_to_even_when_initial_angle_aligned() {
    // 确认已撤销 e93659d 对 movement.rs 的 <5° 跳过改动：初始朝向已对准时仍正常进入 wait_until_rotated_to。
    struct TurnCallCountHost {
        turn_capture_calls: usize,
    }
    impl PathingHost for TurnCallCountHost {
        fn is_cancelled(&self) -> bool {
            false
        }
        fn dpi_scale(&self) -> f32 {
            1.0
        }
        fn focus_game_window(&mut self) {}
        fn capture_minimap(
            &mut self,
            _: Option<(f32, f32)>,
        ) -> Result<Option<MinimapObservation>, String> {
            // 起点 (0,0) -> 目标 (-1.5,0) 距离 1.5 <= arrive_dist(2.0)，方向 0° 与 camera_angle=0° 差 0° (<5°)
            Ok(Some(MinimapObservation {
                game_x: 0.0,
                game_y: 0.0,
                confidence: 0.99,
                camera_angle: 0.0,
                camera_confidence: 0.95,
                motion: MotionStatus::Normal,
            }))
        }
        fn capture_minimap_for_turn(&mut self) -> Result<Option<MinimapObservation>, String> {
            self.turn_capture_calls += 1;
            self.capture_minimap(None)
        }
        fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
            Ok(None)
        }
        fn capture_ocr_roi(&mut self, _: f32, _: f32, _: f32, _: f32) -> Result<Vec<OcrHit>, String> {
            Ok(Vec::new())
        }
        fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
        fn reset_minimap_prev_pos(&mut self) {}
        fn sleep_ms(&mut self, _: u64) {}
        fn key_down(&mut self, _: u16) {}
        fn key_up(&mut self, _: u16) {}
        fn key_tap(&mut self, _: u16, _: u64) {}
        fn mouse_move_rel(&mut self, _: i32, _: i32) {}
        fn mouse_left_click(&mut self) {}
        fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
        fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
        fn mouse_wheel(&mut self, _: i32) {}
        fn release_all_keys(&mut self) {}
        fn on_progress(&mut self, _: usize, _: usize) {}
        fn on_log(&mut self, _: LogLevel, _: String) {}
    }

    let item = PlannedWaypoint {
        index: 0,
        waypoint: Waypoint {
            x: -1.5,
            y: 0.0,
            waypoint_type: "path".into(),
            move_mode: "walk".into(),
            ..Default::default()
        },
        basic_action_supported: true,
    };
    let mut host = TurnCallCountHost {
        turn_capture_calls: 0,
    };
    let mut in_trap = 0usize;
    PathExecutor::move_to(&mut host, &item, 1, &mut in_trap).unwrap();
    assert_eq!(
        host.turn_capture_calls, 1,
        "wait_until_rotated_to must still be invoked when initial angle diff < 5 deg"
    );
}



