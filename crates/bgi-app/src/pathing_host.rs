use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bgi_capture::{CapturedFrame, FrameBufferPool};
use bgi_control::{CaptureMode, LogLevel, TaskReport};
use bgi_pathing::{
    AutoPickFrame, BigMapLayerButtons, BigMapObservation, BigMapProjection, CookingObservation,
    MinimapObservation, MotionStatus, OcrHit, PathingHost,
};
use bgi_task::{AUTO_PICK_MAX_OBSERVATION_AGE, PauseController};
use tokio::sync::mpsc;

use crate::capture_host::{ActionSettle, CaptureService, CaptureTarget};
use crate::combat_vision::CombatVisionState;
use crate::cv_service::{ArtifactSalvageStep, CvOcrServices};
use crate::mining_host::{
    MiningActionLimits, MiningIoAdapter, MiningRunConfig, aim_params_for_window, run_mining_loop,
};

static LIVE_MAP_ZOOM_WHEEL_INTERVAL_MS: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(15);

pub(crate) fn normalize_map_zoom_wheel_interval_ms(interval_ms: u64) -> u64 {
    interval_ms.min(50)
}

pub(crate) fn set_live_map_zoom_wheel_interval_ms(interval_ms: u64) {
    LIVE_MAP_ZOOM_WHEEL_INTERVAL_MS.store(
        normalize_map_zoom_wheel_interval_ms(interval_ms),
        Ordering::Relaxed,
    );
}

pub(crate) fn live_map_zoom_wheel_interval_ms() -> u64 {
    LIVE_MAP_ZOOM_WHEEL_INTERVAL_MS.load(Ordering::Relaxed)
}

static LIVE_FRAME_HUB: std::sync::OnceLock<Mutex<Option<Arc<bgi_capture::LatestFrameHub>>>> =
    std::sync::OnceLock::new();

pub(crate) fn set_live_frame_hub(hub: Arc<bgi_capture::LatestFrameHub>) {
    let slot = LIVE_FRAME_HUB.get_or_init(|| Mutex::new(None));
    *slot.lock().unwrap() = Some(hub);
}

pub(crate) fn live_frame_hub() -> Option<Arc<bgi_capture::LatestFrameHub>> {
    LIVE_FRAME_HUB.get()?.lock().unwrap().clone()
}

pub(crate) enum PathingEvent {
    Progress {
        task_id: u64,
        current_index: usize,
        total_points: usize,
    },
    Log {
        // 消费端（core）现在无条件落盘，不再按 task_id 过滤；字段保留供事件契约完整。
        #[allow(dead_code)]
        task_id: u64,
        level: LogLevel,
        message: String,
    },
    Finished {
        task_id: u64,
        result: Result<TaskReport, String>,
    },
    SalvagePreviewFinished {
        task_id: u64,
        result: Result<TaskReport, String>,
        preview: Option<bgi_control::SalvagePreviewReport>,
    },
}

static DEBUG_SAVE_WAYPOINT_SCREENSHOTS: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_debug_save_waypoint_screenshots(enabled: bool) {
    DEBUG_SAVE_WAYPOINT_SCREENSHOTS.store(enabled, Ordering::Release);
}

pub(crate) fn debug_save_waypoint_screenshots() -> bool {
    DEBUG_SAVE_WAYPOINT_SCREENSHOTS.load(Ordering::Acquire)
}

pub(crate) struct CorePathingHost {
    pub task_id: u64,
    pub hwnd: isize,
    /// 绑定游戏窗口的进程名（含 .exe），供执行器失焦软暂停按进程名判定。
    pub process_name: String,
    /// 失焦时是否自动激活游戏窗口（false = 软暂停等待切回）。
    pub restore_focus_on_lost: bool,
    pub mode: CaptureMode,
    pub cancel: Arc<AtomicBool>,
    pub capturer: CaptureService,
    pub pool: Arc<FrameBufferPool>,
    pub latest_frame_hub: Option<Arc<bgi_capture::LatestFrameHub>>,
    pub(crate) last_loading_hub_seq: u64,
    pub(crate) last_minimap_hub_seq: u64,
    pub(crate) last_motion_hub_seq: u64,
    pub(crate) last_camera_move_at: Option<Instant>,
    pub cv_ocr: Arc<CvOcrServices>,
    pub events_tx: mpsc::UnboundedSender<PathingEvent>,
    pub current_index: Option<usize>,
    pub pauses: PauseController,
    pub(crate) held_keys: BTreeSet<u16>,
    pub(crate) right_mouse_held: bool,
    pub(crate) mining_limits: MiningActionLimits,
    pub(crate) combat_vision: CombatVisionState,
    pub(crate) minimap_filter: bgi_pathing::minimap_filter::MinimapStateFilter,
    /// 组级独立自动战斗配置覆写（为 `None` 时回退全局 `CoreConfig.auto_fight`）。
    pub(crate) fight_config_override: Option<bgi_control::AutoFightConfig>,
}

impl CorePathingHost {
    pub(crate) fn capture_raw_frame(&self) -> Result<Option<CapturedFrame>, String> {
        let target = CaptureTarget::task(self.hwnd, self.mode);
        self.capturer.capture_full(target, &self.pool, true)
    }

    /// 将视角先验滤波器应用到 CV 原始观测，并同步更新视觉层坐标提示（不做运动学位置拒收）。
    #[inline]
    fn apply_minimap_filter(
        &mut self,
        obs_opt: Option<MinimapObservation>,
        allow_pos_update: bool,
        obs_at: Instant,
    ) -> Option<MinimapObservation> {
        let mut obs = obs_opt?;
        let dx_ready = self.last_camera_move_at.is_none_or(|t| {
            obs_at >= t + crate::capture_service::ActionSettle::CameraTurn.duration()
        });
        let angle = self.minimap_filter.filter_observation(
            obs.game_x,
            obs.game_y,
            obs.camera_angle,
            obs.camera_confidence,
            allow_pos_update,
            dx_ready,
            obs_at,
        );
        if allow_pos_update {
            self.cv_ocr
                .set_last_minimap_pos(Some((obs.game_x, obs.game_y)));
        }
        obs.camera_angle = angle;
        Some(obs)
    }

    fn capture_minimap_inner(
        &mut self,
        prev_pos: Option<(f32, f32)>,
        allow_global_fallback: bool,
    ) -> Result<Option<MinimapObservation>, String> {
        let hint = prev_pos.or_else(|| self.minimap_filter.last_pos());
        let allow_pos_update = prev_pos.is_none();
        if let Some(hub) = self.latest_frame_hub.as_ref() {
            if let Some(view) = hub.load_passive(self.last_minimap_hub_seq) {
                let paimon_rect =
                    crate::cv_service::paimon_menu_roi_rect(view.full_width, view.full_height);
                let minimap_rect =
                    crate::cv_service::minimap_roi_rect(view.full_width, view.full_height);
                let motion_rect =
                    crate::cv_service::motion_status_roi_rect(view.full_width, view.full_height);
                let covers_all = paimon_rect.is_none_or(|p| view.covers(p))
                    && view.covers(minimap_rect)
                    && motion_rect.is_none_or(|m| view.covers(m));
                if covers_all {
                    self.last_minimap_hub_seq = view.seq;
                    let obs_at = view.captured_at;
                    let angle_prior = self.minimap_filter.peek_predicted_angle(obs_at);
                    let guard = &self.cv_ocr;
                    // 先检查左上角派蒙菜单按钮，过滤白屏/黑屏/传送加载与非大世界界面
                    if paimon_rect.is_some() && !guard.detect_paimon_menu_view(&view)? {
                        return Ok(None);
                    }
                    let obs = guard.locate_minimap_step_view_ex(
                        &view,
                        hint,
                        true,
                        allow_global_fallback,
                        angle_prior,
                    )?;
                    return Ok(self.apply_minimap_filter(obs, allow_pos_update, obs_at));
                }
            }
        }
        if let Some((w, h)) = bgi_input::window_client_size(self.hwnd)
            && w > 0
            && h > 0
        {
            let paimon_rect = crate::cv_service::paimon_menu_roi_rect(w, h);
            let minimap_rect = crate::cv_service::minimap_roi_rect(w, h);
            let motion_rect = crate::cv_service::motion_status_roi_rect(w, h);
            let mut rois = Vec::with_capacity(3);
            if let Some(p) = paimon_rect {
                rois.push(p);
            }
            rois.push(minimap_rect);
            if let Some(m) = motion_rect {
                rois.push(m);
            }
            let Some(view) = self.capture_raw_rois(&rois)? else {
                return Ok(None);
            };
            let covers_all = paimon_rect.is_none_or(|p| view.covers(p))
                && view.covers(minimap_rect)
                && motion_rect.is_none_or(|m| view.covers(m));
            if covers_all {
                let obs_at = view.captured_at;
                let angle_prior = self.minimap_filter.peek_predicted_angle(obs_at);
                let guard = &self.cv_ocr;
                if paimon_rect.is_some() && !guard.detect_paimon_menu_view(&view)? {
                    return Ok(None);
                }
                let obs = guard.locate_minimap_step_view_ex(
                    &view,
                    hint,
                    true,
                    allow_global_fallback,
                    angle_prior,
                )?;
                return Ok(self.apply_minimap_filter(obs, allow_pos_update, obs_at));
            }
        }
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let obs_at = frame.captured_at;
        let angle_prior = self.minimap_filter.peek_predicted_angle(obs_at);
        let guard = &self.cv_ocr;
        if !guard.detect_paimon_menu_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )? {
            return Ok(None);
        }
        let obs = guard.locate_minimap_step_ex(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            hint,
            allow_global_fallback,
            angle_prior,
        )?;
        Ok(self.apply_minimap_filter(obs, allow_pos_update, obs_at))
    }

    pub(crate) fn capture_raw_roi(
        &self,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<Option<CapturedFrame>, String> {
        let target = CaptureTarget::task(self.hwnd, self.mode);
        self.capturer.capture_roi(target, &self.pool, x, y, width, height)
    }

    pub(crate) fn capture_raw_rois(
        &self,
        rois: &[bgi_capture::RoiRect],
    ) -> Result<Option<bgi_capture::FrameView>, String> {
        let target = CaptureTarget::task(self.hwnd, self.mode);
        self.capturer.capture_rois(target, &self.pool, rois)
    }

    pub(crate) fn click_client_guarded(&mut self, x: i32, y: i32) -> bool {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_left_click_client_checked(self.hwnd, x, y)
    }

    /// 毫秒级检测当前画面是否存在 `[F]` 交互键图标（纯模板匹配，不跑 OCR）。
    pub(crate) fn has_interact_f_prompt(&self) -> Result<bool, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(false);
        };
        let guard = &self.cv_ocr;
        guard.has_raw_interact_f_key(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
    }

    /// 按当前游戏客户区实际分辨率缩放 1080p 坐标并左键点击。
    pub(crate) fn click_1080p(&mut self, x1080: i32, y1080: i32) {
        let (w, h) = bgi_input::window_client_size(self.hwnd).unwrap_or((1920, 1080));
        let x = ((x1080 as f64) * (w as f64) / 1920.0).round() as i32;
        let y = ((y1080 as f64) * (h as f64) / 1080.0).round() as i32;
        self.mouse_left_click_client(x, y);
    }

    pub(crate) fn detect_artifact_salvage(&self) -> Result<Option<ArtifactSalvageStep>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        guard
            .detect_artifact_salvage_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(Some)
    }

    /// The salvage preview bridge can only emit wheel input. It has no click/key action.
    pub(crate) fn scroll_artifact_salvage_preview(
        &mut self,
        center: (i32, i32),
        notches: i32,
        frame_size: (u32, u32),
    ) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("分解预览已取消".into());
        }
        if !bgi_input::is_foreground_window(self.hwnd) {
            return Err("游戏窗口不在前台，已停止分解预览".into());
        }
        if !(-3..=-1).contains(&notches)
            || center.0 < 0
            || center.1 < 0
            || center.0 >= frame_size.0 as i32
            || center.1 >= frame_size.1 as i32
        {
            return Err("分解预览滚动参数越界，已停止".into());
        }
        let _pause = self.pauses.pause().expect("pause owner overflow");
        let direction = if notches > 0 { 1 } else { -1 };
        for _ in 0..notches.abs() {
            if self.is_cancelled() {
                return Err("分解预览已取消".into());
            }
            bgi_input::mouse_wheel_notch_checked(
                self.hwnd, center.0, center.1, frame_size, direction,
            )
            .map_err(str::to_string)?;
        }
        Ok(())
    }

    /// Grabs the current frame and dumps it under `log/failed` so a failed run can be
    /// inspected afterwards. Retries briefly because the failing tick may arrive while a
    /// frame is still in flight. `Ok(None)` means every attempt found no frame.
    pub(crate) fn save_failure_frame(
        &self,
        tag: &str,
    ) -> Result<Option<std::path::PathBuf>, String> {
        for attempt in 0..3 {
            let Some(frame) = self.capture_raw_frame()? else {
                if attempt < 2 {
                    std::thread::sleep(Duration::from_millis(40));
                }
                continue;
            };
            let guard = &self.cv_ocr;
            return guard.save_failure_frame(
                tag,
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            );
        }
        Ok(None)
    }

    pub(crate) fn detect_auto_wood(
        &self,
    ) -> Result<Option<(bgi_cv::auto_wood_templates::AutoWoodObservation, bool)>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        guard
            .detect_auto_wood_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(Some)
    }

    pub(crate) fn detect_expedition(
        &self,
    ) -> Result<Option<bgi_cv::expedition::ExpeditionObservation>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        guard
            .detect_expedition_observation(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(Some)
    }

    pub(crate) fn detect_chest(
        &self,
    ) -> Result<Option<(bgi_cv::chest_templates::ChestObservation, bool)>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        guard
            .detect_chest_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(Some)
    }

    pub(crate) fn detect_rewards(
        &self,
    ) -> Result<Option<(Vec<bgi_task::RewardCandidate>, bool)>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        guard
            .detect_rewards_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(Some)
    }
}

impl PathingHost for CorePathingHost {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    /// 执行器动作间隙的焦点门控（对齐 kernel sleep 边界的 ensure_game_focus 语义）：
    /// 失焦时阻塞等待切回，期间不发送任何输入，避免"暂停"时仍拖地图/转视角。
    /// 返回 true 表示经历过失焦暂停（调用方应重置脱困监测基准）。
    fn ensure_focus(&mut self) -> Result<bool, String> {
        if self.hwnd == 0 || self.process_name.is_empty() {
            return Ok(false);
        }
        let hwnd = self.hwnd;
        let proc_name = self.process_name.clone();
        let is_focused = |foreground: &Option<String>| -> bool {
            bgi_input::is_foreground_window(hwnd)
                || foreground
                    .as_deref()
                    .is_some_and(|name| name.eq_ignore_ascii_case(&proc_name))
        };
        let display_name = |foreground: &Option<String>| -> String {
            foreground
                .as_deref()
                .and_then(|name| std::path::Path::new(name).file_stem())
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "未知".to_string())
        };

        let mut foreground = bgi_capture::windows_enum::foreground_process_name();
        if is_focused(&foreground) {
            return Ok(false);
        }

        if self.restore_focus_on_lost {
            self.on_log(
                LogLevel::Warn,
                format!(
                    "当前获取焦点的窗口为: {}，不是原神，尝试恢复窗口",
                    display_name(&foreground)
                ),
            );
            let mut count = 0u32;
            loop {
                if self.is_cancelled() {
                    return Err("已取消".to_string());
                }
                count += 1;
                if count >= 10 && count % 10 == 0 {
                    self.on_log(
                        LogLevel::Info,
                        "多次尝试未恢复，尝试最小化后激活窗口！".to_string(),
                    );
                    bgi_input::minimize_and_activate_window(self.hwnd);
                } else {
                    bgi_input::focus_window(self.hwnd);
                }
                std::thread::sleep(Duration::from_secs(1));
                foreground = bgi_capture::windows_enum::foreground_process_name();
                if is_focused(&foreground) {
                    return Ok(true);
                }
            }
        }

        self.on_log(
            LogLevel::Warn,
            format!(
                "当前获取焦点的窗口为: {}，不是原神，暂停",
                display_name(&foreground)
            ),
        );
        for attempt in 1.. {
            if self.is_cancelled() {
                return Err("已取消".to_string());
            }
            std::thread::sleep(Duration::from_millis(1000));
            foreground = bgi_capture::windows_enum::foreground_process_name();
            if is_focused(&foreground) {
                return Ok(true);
            }
            if attempt % 10 == 0 {
                self.on_log(
                    LogLevel::Warn,
                    format!(
                        "当前获取焦点的窗口为: {}，不是原神，暂停",
                        display_name(&foreground)
                    ),
                );
            }
        }
        unreachable!("软暂停循环仅在取消时退出")
    }

    fn is_key_down(&self, vk: u16) -> bool {
        bgi_input::is_key_down(vk)
    }

    fn current_waypoint_index(&self) -> Option<usize> {
        self.current_index
    }

    fn detect_loading(&mut self) -> Result<bool, String> {
        // 直接检测左上角派蒙菜单按钮是否可见：派蒙可见说明已回到大世界，
        // 避免高亮雪地等地形被小地图亮度/SIFT 误判为加载中。
        if let Some(hub) = self.latest_frame_hub.as_ref() {
            if let Some(view) = hub.load_passive(self.last_loading_hub_seq) {
                let rect = crate::cv_service::paimon_menu_roi_rect(view.full_width, view.full_height);
                if let Some(rect) = rect
                    && view.covers(rect)
                {
                    self.last_loading_hub_seq = view.seq;
                    return Ok(!self.cv_ocr.detect_paimon_menu_view(&view)?);
                }
            }
        }
        if let Some((w, h)) = bgi_input::window_client_size(self.hwnd)
            && w > 0
            && h > 0
            && let Some(rect) = crate::cv_service::paimon_menu_roi_rect(w, h)
        {
            let target = CaptureTarget::task(self.hwnd, self.mode);
            if let Some(view) = self.capturer.wait_for_view_after_action(
                target,
                self.last_loading_hub_seq,
                None,
                ActionSettle::CameraTurn,
                Duration::from_millis(60),
                &[rect],
            )? && view.covers(rect)
            {
                if view.seq > self.last_loading_hub_seq {
                    self.last_loading_hub_seq = view.seq;
                }
                return Ok(!self.cv_ocr.detect_paimon_menu_view(&view)?);
            }
        }
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(true);
        };
        Ok(!self.cv_ocr.detect_paimon_menu_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )?)
    }

    fn dpi_scale(&self) -> f32 {
        bgi_input::window_dpi_scale(self.hwnd)
    }

    fn camera_deg_per_px(&self) -> Option<f32> {
        self.minimap_filter.calibrated_deg_per_px()
    }

    fn focus_game_window(&mut self) {
        bgi_input::focus_window(self.hwnd);
        std::thread::sleep(Duration::from_millis(120));
    }

    fn capture_minimap(
        &mut self,
        prev_pos: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        self.capture_minimap_inner(prev_pos, true)
    }

    fn capture_minimap_local_only(
        &mut self,
        hint: (f32, f32),
    ) -> Result<Option<MinimapObservation>, String> {
        self.capture_minimap_inner(Some(hint), false)
    }

    fn capture_minimap_for_turn(&mut self) -> Result<Option<MinimapObservation>, String> {
        let Some((w, h)) = bgi_input::window_client_size(self.hwnd) else {
            return Ok(None);
        };
        if w == 0 || h == 0 {
            return Ok(None);
        }
        let minimap_rect = crate::cv_service::minimap_roi_rect(w, h);
        let target = CaptureTarget::task(self.hwnd, self.mode);
        let Some(view) = self.capturer.wait_for_view_after_action(
            target,
            self.last_minimap_hub_seq,
            self.last_camera_move_at,
            ActionSettle::CameraTurn,
            Duration::from_millis(90),
            &[minimap_rect],
        )? else {
            return Ok(None);
        };
        if view.seq > self.last_minimap_hub_seq {
            self.last_minimap_hub_seq = view.seq;
        }
        let motion_rect =
            crate::cv_service::motion_status_roi_rect(view.full_width, view.full_height);
        let include_motion = motion_rect.is_some_and(|m| view.covers(m));
        let hint = self.minimap_filter.last_pos();
        let guard = &self.cv_ocr;
        // 兼容边跑图边转头：纯视觉层只做局部匹配并禁用 761ms 全图回退。
        let obs_at = view.captured_at;
        let angle_prior = self.minimap_filter.peek_predicted_angle(obs_at);
        let obs =
            guard.locate_minimap_step_view_ex(&view, hint, include_motion, false, angle_prior)?;
        Ok(self.apply_minimap_filter(obs, true, obs_at))
    }

    fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        if frame.data.is_empty() || frame.width == 0 || frame.height == 0 {
            self.on_log(
                LogLevel::Debug,
                format!(
                    "TpTask: 抓到空帧 ({}x{}, {} 字节)，跳过本次大地图识别并重试",
                    frame.width,
                    frame.height,
                    frame.data.len()
                ),
            );
            return Ok(None);
        }
        let guard = &self.cv_ocr;
        guard
            .locate_bigmap_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .map(|opt| {
                opt.map(|(proj, inliers)| BigMapObservation {
                    projection: proj,
                    inliers,
                })
            })
    }

    fn probe_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        if frame.data.is_empty() || frame.width == 0 || frame.height == 0 {
            return Ok(None);
        }
        let guard = &self.cv_ocr;
        guard
            .locate_bigmap_step_with_save(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
                false,
            )
            .map(|opt| {
                opt.map(|(proj, inliers)| BigMapObservation {
                    projection: proj,
                    inliers,
                })
            })
    }

    fn capture_ocr_roi(
        &mut self,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
    ) -> Result<Vec<OcrHit>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(Vec::new());
        };
        let guard = &self.cv_ocr;
        guard.ocr_roi_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            norm_x0,
            norm_y0,
            norm_x1,
            norm_y1,
        )
    }

    fn capture_auto_pick(&mut self) -> Result<Option<AutoPickFrame>, String> {
        let observed_at = std::time::Instant::now();
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        let (observation, ocr_hits) = guard.detect_auto_pick_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )?;
        Ok(Some(AutoPickFrame {
            width: observation.width,
            height: observation.height,
            prompt: observation.prompt,
            ocr_hits,
            observed_at,
        }))
    }

    fn key_tap_checked(
        &mut self,
        vk: u16,
        hold_ms: u64,
        frame_size: (u32, u32),
        observed_at: Instant,
    ) -> Result<(), String> {
        if self.is_cancelled() {
            return Err("自动拾取已取消".into());
        }
        let Some(_pause) = self.pauses.try_pause().map_err(|e| e.to_string())? else {
            return Err("自动拾取已暂停".into());
        };
        bgi_input::key_tap_checked_if(self.hwnd, vk, hold_ms, frame_size, || {
            !self.is_cancelled()
                && observed_at.elapsed() <= AUTO_PICK_MAX_OBSERVATION_AGE
                && _pause.is_active()
        })
        .map_err(str::to_string)
    }

    fn set_minimap_prev_pos(&mut self, x: f32, y: f32) {
        self.minimap_filter.set_pos((x, y));
        self.cv_ocr.set_last_minimap_pos(Some((x, y)));
    }

    fn reset_minimap_prev_pos(&mut self) {
        self.minimap_filter.reset();
        self.cv_ocr.set_last_minimap_pos(None);
    }

    fn set_map_match_method(&mut self, method: Option<&str>) {
        self.cv_ocr
            .set_minimap_match_method(method.map(str::to_string));
    }

    fn active_map_name(&self) -> &str {
        self.cv_ocr.active_map_kind().as_str()
    }

    fn set_active_map(&mut self, map_name: &str) {
        self.cv_ocr.set_active_map(map_name);
    }

    fn prewarm_map(&mut self) -> Result<(), String> {
        let plan = self.cv_ocr.map_prewarm_plan();
        let Some((kind, use_sift, dir, assets_gen)) = plan else {
            return Ok(());
        };
        if self.is_cancelled() {
            return Err("已取消".to_string());
        }
        let started = std::time::Instant::now();
        if !kind.is_teyvat() {
            self.on_log(
                LogLevel::Info,
                format!("[地图预加载] 正在加载子地图 {}({}) SIFT 特征库...", kind.display_name(), kind.as_str()),
            );
            let mut matcher = bgi_cv::sift_map::SubMapSiftMatcher::new(kind, &dir)
                .map_err(|e| e.to_string())?;
            matcher.ensure_loaded().map_err(|e| e.to_string())?;
            if self.is_cancelled() {
                return Err("已取消".to_string());
            }
            let layers = matcher.loaded_layer_count();
            self.cv_ocr.install_prewarmed_submap(assets_gen, kind, matcher);
            self.on_log(
                LogLevel::Info,
                format!(
                    "[地图预加载] 子地图 {}({}) 已就绪 ({layers} 层, {:.0}ms)",
                    kind.display_name(),
                    kind.as_str(),
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
        } else if use_sift {
            self.on_log(LogLevel::Info, "[地图预加载] 正在加载 2048 小地图 SIFT 特征库...".to_string());
            let mut localizer = bgi_cv::sift_map::MiniMapSiftLocalizer::new(&dir)
                .map_err(|e| e.to_string())?;
            localizer.ensure_loaded().map_err(|e| e.to_string())?;
            if self.is_cancelled() {
                return Err("已取消".to_string());
            }
            let layers = localizer.loaded_layer_count();
            self.cv_ocr.install_prewarmed_minimap_sift(assets_gen, localizer);
            self.on_log(
                LogLevel::Info,
                format!(
                    "[地图预加载] 2048 小地图 SIFT 已就绪 ({layers} 层, {:.0}ms)",
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
        } else {
            self.on_log(
                LogLevel::Info,
                "[地图预加载] 正在加载小地图 0.5x 稀疏瓦片模板...".to_string(),
            );
            let mut localizer = bgi_cv::teyvat_minimap::TeyvatMiniMapLocalizer::new(
                &dir,
                bgi_cv::teyvat_minimap::LayerLoadScope::AllLayers,
            )
            .map_err(|e| e.to_string())?;
            let finished = localizer
                .ensure_loaded_cancellable(&self.cancel)
                .map_err(|e| e.to_string())?;
            if !finished || self.is_cancelled() {
                return Err("已取消".to_string());
            }
            let layers = localizer.loaded_layer_count();
            let arena_mib = localizer.sparse_arena_bytes() as f64 / (1024.0 * 1024.0);
            self.cv_ocr.install_prewarmed_minimap(assets_gen, localizer);
            self.on_log(
                LogLevel::Info,
                format!(
                    "[地图预加载] 小地图 0.5x 稀疏瓦片已就绪 ({layers} 层, {:.0}ms, {:.1} MiB)",
                    started.elapsed().as_secs_f32() * 1000.0,
                    arena_mib
                ),
            );
        }
        Ok(())
    }

    fn viewport_size(&self) -> (u32, u32) {
        use windows::Win32::Foundation::{HWND, RECT};
        use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
        let mut rect = RECT::default();
        if unsafe { GetClientRect(HWND(self.hwnd as *mut core::ffi::c_void), &mut rect) }.is_ok() {
            let w = (rect.right - rect.left).max(0) as u32;
            let h = (rect.bottom - rect.top).max(0) as u32;
            if w > 0 && h > 0 {
                return (w, h);
            }
        }
        (1920, 1080)
    }

    fn sleep_ms(&mut self, ms: u64) {
        let slice = 25u64;
        let mut rem = ms;
        while rem > 0 && !self.is_cancelled() {
            let chunk = rem.min(slice);
            std::thread::sleep(Duration::from_millis(chunk));
            rem -= chunk;
        }
    }

    fn pause_realtime_triggers(&mut self) -> Option<Box<dyn std::any::Any>> {
        self.pauses
            .pause()
            .ok()
            .map(|guard| Box::new(guard) as Box<dyn std::any::Any>)
    }

    fn key_down(&mut self, vk: u16) {
        // 跑图按住 W / Shift / Space 移动时绝不能暂停实时触发器，否则自动拾取只在停步间隙才工作。
        self.held_keys.insert(vk);
        bgi_input::key_down(vk);
    }

    fn key_up(&mut self, vk: u16) {
        bgi_input::key_up(vk);
        self.held_keys.remove(&vk);
    }

    fn key_tap(&mut self, vk: u16, hold_ms: u64) {
        // 跑图跳跃/滑翔（Space = 0x20）属于常态移动输入，不得暂停实时自动拾取触发器，
        // 避免路过采集物时因 250ms 节拍跳跃反复打断 AutoPick 造成拾取忽快忽慢。
        const VK_SPACE: u16 = 0x20;
        if vk == VK_SPACE {
            bgi_input::key_tap(vk, hold_ms);
            return;
        }
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::key_tap(vk, hold_ms);
    }

    fn mouse_move_rel(&mut self, dx: i32, dy: i32) {
        if dx == 0 && dy == 0 {
            return;
        }
        if !bgi_input::is_foreground_window(self.hwnd) {
            return;
        }
        if !bgi_input::is_cursor_captured() {
            self.on_log(LogLevel::Warn, "检测到鼠标未被游戏捕获，暂停".to_string());
            let mut last_log = Instant::now();
            while !bgi_input::is_cursor_captured() {
                if self.is_cancelled() || !bgi_input::is_foreground_window(self.hwnd) {
                    return;
                }
                if last_log.elapsed() >= Duration::from_secs(10) {
                    self.on_log(LogLevel::Warn, "检测到鼠标未被游戏捕获，暂停".to_string());
                    last_log = Instant::now();
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            return;
        }
        if bgi_input::mouse_move_rel_checked(self.hwnd, dx, dy).is_ok() {
            let sent_at = Instant::now();
            self.last_camera_move_at = Some(sent_at);
            if dx != 0 {
                self.minimap_filter.record_camera_dx(dx, sent_at);
            }
        }
    }

    fn mouse_move_client(&mut self, x: i32, y: i32) {
        bgi_input::mouse_move_to_client(self.hwnd, x, y);
    }

    fn mouse_left_click(&mut self) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_left_click();
    }

    fn mouse_left_down(&mut self) {
        bgi_input::mouse_left_down();
    }

    fn mouse_left_up(&mut self) {
        bgi_input::mouse_left_up();
    }

    fn supports_held_drag(&self) -> bool {
        true
    }

    fn sample_bigmap_canvas(&mut self) -> Result<Option<Vec<[u8; 3]>>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w < 200 || h < 200 || frame.data.is_empty() {
            return Ok(None);
        }
        let channels = if frame.format.is_bgr24() { 3usize } else { 4usize };
        let row_bytes = w.saturating_mul(channels);
        if frame.data.len() < row_bytes.saturating_mul(h) {
            return Ok(None);
        }
        const COLS: usize = 8;
        const ROWS: usize = 6;
        let mut samples = Vec::with_capacity(COLS * ROWS);
        let data = frame.data.as_slice();
        for row in 0..ROWS {
            let y = ((h as f64) * (0.22 + (row as f64) * (0.56 / ((ROWS - 1) as f64)))) as usize;
            let y = y.min(h - 1);
            for col in 0..COLS {
                let x =
                    ((w as f64) * (0.20 + (col as f64) * (0.60 / ((COLS - 1) as f64)))) as usize;
                let x = x.min(w - 1);
                let idx = y * row_bytes + x * channels;
                samples.push([data[idx], data[idx + 1], data[idx + 2]]);
            }
        }
        Ok(Some(samples))
    }

    fn read_bigmap_slider_zoom(&mut self) -> Result<Option<f32>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let w = frame.width as usize;
        let h = frame.height as usize;
        if w < 320 || h < 240 || frame.data.is_empty() {
            return Ok(None);
        }
        let channels = if frame.format.is_bgr24() { 3usize } else { 4usize };
        let row_bytes = w.saturating_mul(channels);
        if frame.data.len() < row_bytes.saturating_mul(h) {
            return Ok(None);
        }
        let scale = ((w as f32) / 1920.0).min((h as f32) / 1080.0);
        if scale < 0.25 {
            return Ok(None);
        }
        let xc = 47.5 * scale;
        let x0 = ((xc - 9.0 * scale).round() as isize).max(0) as usize;
        let x1 = ((xc + 9.0 * scale).round() as isize).min(w as isize) as usize;
        let y0 = (((h as f32) * 0.5 + (458.0 - 540.0) * scale).round() as isize).max(0) as usize;
        let y1 = (((h as f32) * 0.5 + (622.0 - 540.0) * scale).round() as isize).min(h as isize)
            as usize;
        if x1 <= x0 + 4 || y1 <= y0 + 4 {
            return Ok(None);
        }
        let data = frame.data.as_slice();
        let min_span = 6.0 * scale;
        let mut rows: Vec<(usize, f32, f32)> = Vec::new();
        for y in y0..y1 {
            let mut first: Option<usize> = None;
            let mut last = 0usize;
            let mut count = 0usize;
            for x in x0..x1 {
                let idx = y * row_bytes + x * channels;
                let luma = (data[idx] as u32 + data[idx + 1] as u32 + data[idx + 2] as u32) / 3;
                if luma >= 185 {
                    if first.is_none() {
                        first = Some(x);
                    }
                    last = x;
                    count += 1;
                }
            }
            if count >= 3
                && let Some(fx) = first
            {
                let span = (last - fx + 1) as f32;
                if span >= min_span {
                    rows.push((y, span, count as f32));
                }
            }
        }
        if rows.is_empty() {
            return Ok(None);
        }
        let Some(&(peak_y, max_span, peak_count)) = rows
            .iter()
            .max_by(|a, b| a.1.total_cmp(&b.1))
        else {
            return Ok(None);
        };
        // 防白屏误检：空心菱形中心行高亮像素数远小于外框跨度（全白画面 peak_count ≈ max_span）。
        if peak_count >= max_span * 0.9 {
            return Ok(None);
        }
        let half_cluster = 14.0 * scale;
        let mut wsum = 0.0f32;
        let mut ysum = 0.0f32;
        let mut cluster_len = 0usize;
        for &(y, span, cnt) in &rows {
            if (y as f32 - peak_y as f32).abs() <= half_cluster {
                let wt = span * cnt;
                wsum += wt;
                ysum += (y as f32) * wt;
                cluster_len += 1;
            }
        }
        if wsum <= 1e-6
            || cluster_len < (8.0 * scale) as usize
            || cluster_len > (30.0 * scale).ceil() as usize
        {
            return Ok(None);
        }
        let cy = ysum / wsum;
        let y1080 = 540.0 + (cy - (h as f32) * 0.5) / scale;
        let zoom = (1.0 + 5.0 * (y1080 - 468.0) / (612.0 - 468.0)).clamp(1.0, 6.0);
        Ok(Some(zoom))
    }

    fn mouse_right_click(&mut self) {
        // 跑图冲刺（dash 每 1s / walk 每 2.5s 右键点按）属于常态移动输入，绝不暂停 AutoPick。
        bgi_input::mouse_right_click();
    }

    fn mouse_right_down(&mut self) {
        self.right_mouse_held = true;
        bgi_input::mouse_right_down();
    }

    fn mouse_right_up(&mut self) {
        bgi_input::mouse_right_up();
        self.right_mouse_held = false;
    }

    fn mouse_left_click_client(&mut self, x: i32, y: i32) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_left_click_client(self.hwnd, x, y);
    }

    fn mouse_drag_client(&mut self, x1: i32, y1: i32, x2: i32, y2: i32) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_drag_client(self.hwnd, x1, y1, x2, y2);
    }

    fn mouse_drag_client_raw(
        &mut self,
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        steps: u32,
        step_delay_ms: u64,
        hold_before_up_ms: u64,
    ) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_drag_client_raw(
            self.hwnd,
            x1,
            y1,
            x2,
            y2,
            steps,
            step_delay_ms,
            hold_before_up_ms,
        );
    }

    fn mouse_wheel(&mut self, notches: i32) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_wheel(notches);
    }

    fn mouse_wheel_zoom(&mut self, notches: i32) {
        let _pause = self.pauses.pause().expect("pause owner overflow");
        bgi_input::mouse_wheel_with_interval(notches, live_map_zoom_wheel_interval_ms(), 40);
    }

    fn detect_bigmap_layer_buttons(&mut self) -> Result<BigMapLayerButtons, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(BigMapLayerButtons::default());
        };
        let guard = &self.cv_ocr;
        guard.detect_bigmap_layer_buttons_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
    }

    fn detect_teleport_confirm_button(&mut self) -> Result<Option<(i32, i32)>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        self.cv_ocr.detect_teleport_confirm_button_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
    }

    fn snap_bigmap_teleport_icon(
        &mut self,
        cx: f32,
        cy: f32,
    ) -> Result<bgi_pathing::BigMapIconSnap, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(bgi_pathing::BigMapIconSnap::default());
        };
        self.cv_ocr.snap_bigmap_teleport_icon_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            cx,
            cy,
        )
    }

    fn snap_bigmap_teleport_icon_wide(
        &mut self,
        cx: f32,
        cy: f32,
    ) -> Result<bgi_pathing::BigMapIconSnap, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(bgi_pathing::BigMapIconSnap::default());
        };
        self.cv_ocr.snap_bigmap_teleport_icon_wide_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            cx,
            cy,
        )
    }

    fn find_first_clean_bigmap_point(
        &mut self,
        proj: &bgi_pathing::BigMapProjection,
        points: &[(i32, i32)],
    ) -> Option<usize> {
        if points.is_empty() {
            return None;
        }
        let Ok(Some(frame)) = self.capture_raw_frame() else {
            return Some(0);
        };
        self.cv_ocr.find_first_clean_bigmap_point_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            proj,
            points,
        )
    }

    fn save_bigmap_debug_capture(&mut self, tag: &str, reason: &str) {
        if let Ok(Some(frame)) = self.capture_raw_frame() {
            self.cv_ocr.save_bigmap_debug_capture_step(
                tag,
                reason,
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            );
        }
    }

    fn detect_motion_status(&mut self) -> Result<MotionStatus, String> {
        // 先消费 Hub 最新被动帧；若暂时没有覆盖运动状态 ROI 的新帧，
        // 则走 CaptureService 阻塞等待/短重试，避免单次 WGC mailbox 为空就中止整条路线。
        if let Some(hub) = self.latest_frame_hub.as_ref() {
            if let Some(view) = hub.load_passive(self.last_motion_hub_seq) {
                if let Some(motion_rect) =
                    crate::cv_service::motion_status_roi_rect(view.full_width, view.full_height)
                    && view.covers(motion_rect)
                {
                    self.last_motion_hub_seq = view.seq;
                    let guard = &self.cv_ocr;
                    return guard.detect_motion_status_view(&view);
                }
            }
        }
        let target = CaptureTarget::task(self.hwnd, self.mode);
        for attempt in 0..5 {
            if self.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Some((w, h)) = bgi_input::window_client_size(self.hwnd)
                && w > 0
                && h > 0
                && let Some(motion_rect) = crate::cv_service::motion_status_roi_rect(w, h)
            {
                if let Some(view) = self.capturer.wait_for_view_after_action(
                    target,
                    self.last_motion_hub_seq,
                    None,
                    ActionSettle::CameraTurn,
                    Duration::from_millis(80),
                    &[motion_rect],
                )? && view.covers(motion_rect)
                {
                    if view.seq > self.last_motion_hub_seq {
                        self.last_motion_hub_seq = view.seq;
                    }
                    let guard = &self.cv_ocr;
                    return guard.detect_motion_status_view(&view);
                }
            } else if let Some(frame) = self.capture_raw_frame()? {
                let guard = &self.cv_ocr;
                return guard.detect_motion_status_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                );
            }
            if attempt < 4 {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        Err("当前帧尚未就绪，无法判断运动状态".to_string())
    }
    fn capture_cooking_bar(&mut self) -> Result<Option<CookingObservation>, String> {
        let Some(frame) = self.capture_raw_frame()? else {
            return Ok(None);
        };
        let guard = &self.cv_ocr;
        let ui = guard.detect_cooking_ui_step(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )?;
        let (page_visible, white_confirm, recover_visible) =
            (ui.page_visible, ui.white_confirm, ui.recover_visible);
        let scale = f64::from(frame.height) / 1080.0;
        let left = (600.0 * scale).round().max(0.0) as u32;
        let top = (660.0 * scale).round().max(0.0) as u32;
        let width = (730.0 * scale).round().max(0.0) as u32;
        let height = (190.0 * scale).round().max(0.0) as u32;
        if left >= frame.width || top >= frame.height {
            return Ok(Some(CookingObservation {
                color_count: 0,
                scale,
                page_visible,
                white_confirm,
                recover_visible,
            }));
        }
        let right = left.saturating_add(width).min(frame.width);
        let bottom = top.saturating_add(height).min(frame.height);
        let channels = if frame.format.is_bgr24() { 3 } else { 4 };
        let mut count = 0u32;
        for y in top..bottom {
            let start = (y * frame.width + left) as usize * channels;
            let end = (y * frame.width + right) as usize * channels;
            for pixel in frame.data.as_slice()[start..end].chunks_exact(channels) {
                if pixel[0] == 64 && pixel[1] == 192 && pixel[2] == 255 {
                    count = count.saturating_add(1);
                }
            }
        }
        Ok(Some(CookingObservation {
            color_count: count,
            scale,
            page_visible,
            white_confirm,
            recover_visible,
        }))
    }

    /// 路径动作 `linnea_mining`：先自动识别队伍并切换至莉奈娅，再复用采矿任务的瞄准闭环。
    fn run_linnea_mining(&mut self, params: Option<&str>) -> Result<(), String> {
        let mut team = match crate::fight_host::recognize_team_cached(self, &["莉奈娅"]) {
            Ok(recognition) => crate::combat_vision::avatars_from_team(&recognition),
            Err(err) => {
                self.on_log(
                    LogLevel::Error,
                    format!("linnea_mining: 队伍识别未初始化成功，跳过采矿: {err}"),
                );
                return Ok(());
            }
        };
        let Some(linnea_idx) = team
            .iter()
            .position(|a| a.name == "莉奈娅" || a.name.eq_ignore_ascii_case("Linnea"))
        else {
            self.on_log(LogLevel::Error, "linnea_mining: 队伍中未找到莉奈娅！".into());
            return Ok(());
        };
        match bgi_task::fight::engine::try_switch(self, &mut team[linnea_idx], 4, false) {
            Ok(true) => {}
            Ok(false) => return Ok(()),
            Err(err)
                if matches!(
                    err,
                    bgi_task::fight::io::FightError::Revive(_)
                        | bgi_task::fight::io::FightError::Swimming(_)
                ) =>
            {
                self.on_log(LogLevel::Error, format!("linnea_mining: 切人到莉奈娅失败: {err}"));
                return Err(err.to_string());
            }
            Err(err) => {
                self.on_log(LogLevel::Error, format!("linnea_mining: 切人到莉奈娅失败: {err}"));
                return Ok(());
            }
        }
        self.sleep_ms(500);

        let (mine_count, scan_rounds) = bgi_task::parse_linnea_mining_params(params);
        let config = MiningRunConfig {
            mine_count,
            scan_rounds,
            max_shots: self.mining_limits.max_shots,
            total_timeout_ms: self.mining_limits.total_timeout_ms,
        };
        let aim = aim_params_for_window(self.hwnd);
        let task_id = self.task_id;
        let events_tx = self.events_tx.clone();
        let outcome = {
            let mut io = MiningIoAdapter::new(
                self.hwnd,
                self.mode,
                self.cancel.as_ref(),
                &self.capturer,
                self.cv_ocr.as_ref(),
                &self.pauses,
                Box::new(move |level, message| {
                    let _ = events_tx.send(PathingEvent::Log {
                        task_id,
                        level,
                        message,
                    });
                }),
            );
            let outcome = run_mining_loop(&mut io, config, aim);
            io.release_inputs();
            outcome
        }?;
        self.on_log(
            LogLevel::Info,
            format!(
                "莉奈娅挖矿结束：挖 {} 次、射击 {} 次、{} 轮扫描",
                outcome.mined, outcome.shots, outcome.rounds
            ),
        );
        if outcome.mined == 0 {
            // 与 C# 处理器一致：单个挖矿点没挖到不算整条路线失败，只记警告继续跑图。
            self.on_log(
                LogLevel::Warn,
                "莉奈娅挖矿未挖到任何矿（目标丢失或元素视野内无 ore），继续执行后续点位".into(),
            );
        }
        Ok(())
    }

    fn release_all_keys(&mut self) {
        bgi_input::release_all_keys();
        self.held_keys.clear();
        self.right_mouse_held = false;
    }

    fn mouse_middle_click(&mut self) {
        crate::pathing_actions::mouse_middle_click(self);
    }

    fn run_combat_script(&mut self, script: &str) -> Result<usize, String> {
        crate::pathing_actions::run_combat_script(self, script)
    }

    fn run_fight(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_fight(self, params)
    }

    fn run_mining(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_mining(self, params)
    }

    fn run_normal_attack(&mut self) -> Result<(), String> {
        crate::pathing_actions::run_normal_attack(self)
    }

    fn run_elemental_skill(&mut self) -> Result<(), String> {
        crate::pathing_actions::run_elemental_skill(self)
    }

    fn run_set_time(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_set_time(self, params)
    }

    fn run_pick_around(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_pick_around(self, params)
    }

    fn run_up_down_grab_leaf(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_up_down_grab_leaf(self, params)
    }

    fn run_fishing(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_fishing(self, params)
    }

    fn run_pick_up_collect(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_pick_up_collect(self, params)
    }

    fn run_nahida_collect(&mut self, params: Option<&str>) -> Result<(), String> {
        crate::pathing_actions::run_nahida_collect(self, params)
    }

    fn run_element_collect(&mut self, element: &str) -> Result<(), String> {
        crate::pathing_actions::run_element_collect(self, element)
    }

    fn run_exit_and_relogin(&mut self) -> Result<(), String> {
        crate::pathing_actions::run_exit_and_relogin(self)
    }

    fn run_wonderland_cycle(&mut self) -> Result<(), String> {
        crate::pathing_actions::run_wonderland_cycle(self)
    }

    fn on_progress(&mut self, current_index: usize, total_points: usize) {
        self.current_index = Some(current_index);
        let _ = self.events_tx.send(PathingEvent::Progress {
            task_id: self.task_id,
            current_index,
            total_points,
        });
    }

    fn on_waypoint_reached(
        &mut self,
        route_name: &str,
        index: usize,
        _total: usize,
        x: f64,
        y: f64,
        action: &str,
        kind: &str,
    ) {
        if !debug_save_waypoint_screenshots() {
            return;
        }
        let frame = match self.capture_raw_frame() {
            Ok(Some(f)) => f,
            Ok(None) => {
                self.on_log(
                    LogLevel::Warn,
                    format!("[调试] 点位 wp{index} ({kind}/{action}) 截图跳过：暂无可用帧"),
                );
                return;
            }
            Err(err) => {
                self.on_log(
                    LogLevel::Warn,
                    format!("[调试] 点位 wp{index} ({kind}/{action}) 抓图失败: {err}"),
                );
                return;
            }
        };
        match crate::logging::save_waypoint_image(
            route_name,
            index,
            x,
            y,
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            frame.data.as_slice(),
        ) {
            Ok(path) => {
                self.on_log(
                    LogLevel::Info,
                    format!("[调试] 已保存点位 wp{index} 截图: {}", path.display()),
                );
            }
            Err(err) => {
                self.on_log(
                    LogLevel::Warn,
                    format!("[调试] 保存点位 wp{index} 截图失败: {err}"),
                );
            }
        }
    }

    fn on_log(&mut self, level: LogLevel, message: String) {
        let _ = self.events_tx.send(PathingEvent::Log {
            task_id: self.task_id,
            level,
            message,
        });
    }
}

pub(crate) fn to_projection(m: bgi_cv::sift_map::BigMapRectMatch) -> (BigMapProjection, usize) {
    (
        BigMapProjection {
            game_tl_x: m.game_tl_x,
            game_tl_y: m.game_tl_y,
            game_br_x: m.game_br_x,
            game_br_y: m.game_br_y,
            frame_width: m.frame_width,
            frame_height: m.frame_height,
        },
        m.inliers,
    )
}
