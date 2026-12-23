#[allow(unused_imports)]
use crate::core::*;
use super::LoopCtx;

#[allow(unused_variables)]
pub(super) async fn process_raw_signal(sig: RawInputSignal, ctx: &mut LoopCtx<'_>) {
    let snapshot: &mut UiSnapshot = ctx.snapshot;
    let persisted_config_path: &PathBuf = ctx.persisted_config_path;
    let cv_ocr: &Arc<Mutex<CvOcrServices>> = ctx.cv_ocr;
    let raw_hub: &Option<RawInputHub> = ctx.raw_hub;
    let group_runner: &mut GroupRunner = ctx.group_runner;
    let group_task_id: &mut Option<u64> = ctx.group_task_id;
    let pool: &Arc<FrameBufferPool> = ctx.pool;
    let trigger_runtime: &mut TriggerRuntime = ctx.trigger_runtime;
    let capturer: &Arc<Mutex<ActiveCapturer>> = ctx.capturer;
    let pathing_tx: &mpsc::UnboundedSender<PathingEvent> = ctx.pathing_tx;
    let script_tx: &mpsc::UnboundedSender<ScriptFinished> = ctx.script_tx;
    let active_script: &mut Option<ActiveScript> = ctx.active_script;
    let active_pathing: &mut Option<ActiveTask> = ctx.active_pathing;
    let next_task_id: &mut u64 = ctx.next_task_id;
    let frame_seq: &mut u64 = ctx.frame_seq;
    let dbg_seq: &mut u64 = ctx.dbg_seq;
    let pace: &mut CapturePaceState = ctx.pace;
    let next_capture_at: &mut tokio::time::Instant = ctx.next_capture_at;
    let scheduler: &mut FrameScheduler = ctx.scheduler;
    let pending_frames: &mut VecDeque<(u64, Option<u64>, Arc<bgi_capture::FrameView>, bool, std::time::Instant)> = ctx.pending_frames;
    let pipeline: &mut PipelineMetrics = ctx.pipeline;
    let last_ui: &mut UiCategory = ctx.last_ui;
    let last_ui_classification: &mut tokio::time::Instant = ctx.last_ui_classification;
    let pending_auto_pick: &mut Option<PendingAutoPick> = ctx.pending_auto_pick;
    let last_talk_seen_at: &mut Option<std::time::Instant> = ctx.last_talk_seen_at;
    let last_auto_skip_option_probe: &mut std::time::Instant = ctx.last_auto_skip_option_probe;
    let option_first_seen_at: &mut Option<std::time::Instant> = ctx.option_first_seen_at;
    let game_loading: &mut crate::game_loading::GameLoadingSession = ctx.game_loading;
    let last_option_click_at: &mut std::time::Instant = ctx.last_option_click_at;
    let last_black_click_at: &mut std::time::Instant = ctx.last_black_click_at;
    let last_tp_candidate_click_at: &mut Option<std::time::Instant> = ctx.last_tp_candidate_click_at;
    let last_tp_teleport_click_at: &mut std::time::Instant = ctx.last_tp_teleport_click_at;
    let quick_tp_cooldown_until: &mut std::time::Instant = ctx.quick_tp_cooldown_until;
    let skill_cd_state: &mut crate::skill_cd::SkillCdTriggerState = ctx.skill_cd_state;
    let last_auto_fishing_launch: &mut std::time::Instant = ctx.last_auto_fishing_launch;
    let last_map_mask_probe: &mut std::time::Instant = ctx.last_map_mask_probe;
    let cached_map_markers: &mut Option<(bgi_control::MapMaskConfig, Vec<crate::overlay_features::MapMarker>)> = ctx.cached_map_markers;
    let km_recorder: &mut crate::quick_tasks::KeyMouseRecorder = ctx.km_recorder;
    let pending_vision: &mut Option<PendingVision> = ctx.pending_vision;
    let last_preview_sent: &mut tokio::time::Instant = ctx.last_preview_sent;
    let force_trigger_eval: &mut bool = ctx.force_trigger_eval;
    let latest_frame_hub: &Arc<bgi_capture::LatestFrameHub> = ctx.latest_frame_hub;
    let auto_pick_matcher_cache: &Arc<Mutex<Option<bgi_cv::auto_pick_templates::AutoPickPromptMatcher>>> = ctx.auto_pick_matcher_cache;
    let core: &CoreEndpoint = ctx.core;
    if let RawInputSignal::KeyObserved { vk, pressed, .. } = &sig {
        if km_recorder.is_active() {
            km_recorder.record_key(*vk, *pressed);
        }
        let game_fg = is_game_foreground(&snapshot);
        let in_gameplay = matches!(last_ui, UiCategory::Gameplay | UiCategory::Domain);
        skill_cd_state.on_raw_key(
            *vk,
            *pressed,
            snapshot.config.skill_cd.enabled,
            snapshot.task_state.is_task_active(),
            in_gameplay,
            game_fg,
            &snapshot.config.skill_cd,
        );
    }
    let was_preview = snapshot.preview_enabled;
    let was_capturing = snapshot.capturer_active;
    if matches!(
        &sig,
        RawInputSignal::HotkeyTriggered {
            action: bgi_control::HotkeyAction::EmergencyStop,
            ..
        }
    ) {
        if let Some(active) = active_script.take() {
            active.cancel.store(true, std::sync::atomic::Ordering::Release);
        }
        if group_runner.is_running() {
            group_runner.stop();
            *group_task_id = None;
            snapshot.script_group_progress = None;
        }
        snapshot.active_script_name = None;
        for id in crate::html_mask_host::get_window_ids() {
            crate::html_mask_host::close_window(&id);
        }
    }
    let previous_config = snapshot.config.clone();
    handle_raw_signal(
        sig,
        snapshot,
        raw_hub,
        capturer,
        pool,
        cv_ocr,
        trigger_runtime,
        active_pathing,
        next_task_id,
        pathing_tx,
        core,
    );
    let _ = persist_config(
        &persisted_config_path,
        &previous_config,
        &snapshot.config,
        &core,
    );
    if (!was_preview && snapshot.preview_enabled)
        || (!was_capturing && snapshot.capturer_active)
        || previous_config.preview_fps != snapshot.config.preview_fps
    {
        pace.reset();
        *next_capture_at = tokio::time::Instant::now();
    }
    if !was_capturing && snapshot.capturer_active {
        game_loading.start(
            snapshot.config.genshin_start.auto_enter_game_enabled,
            &snapshot.config.genshin_start.install_path,
        );
        if game_loading.is_active() {
            core.emit_log(
                LogLevel::Info,
                "GameLoading",
                "自动开门已就绪：将在 5 分钟内自动识别并点击进入游戏 / 空月祝福",
            );
        }
    } else if was_capturing && !snapshot.capturer_active {
        game_loading.stop();
    }
    core.publish_snapshot(Arc::new(snapshot.clone()));
}

#[allow(unused_variables)]
pub(super) fn handle_capture_tick(
    preview_period: Duration,
    preview_interval: Duration,
    triggers_running: bool,
    ctx: &mut LoopCtx<'_>,
) {
    let snapshot: &mut UiSnapshot = ctx.snapshot;
    let persisted_config_path: &PathBuf = ctx.persisted_config_path;
    let cv_ocr: &Arc<Mutex<CvOcrServices>> = ctx.cv_ocr;
    let raw_hub: &Option<RawInputHub> = ctx.raw_hub;
    let group_runner: &mut GroupRunner = ctx.group_runner;
    let group_task_id: &mut Option<u64> = ctx.group_task_id;
    let pool: &Arc<FrameBufferPool> = ctx.pool;
    let trigger_runtime: &mut TriggerRuntime = ctx.trigger_runtime;
    let capturer: &Arc<Mutex<ActiveCapturer>> = ctx.capturer;
    let pathing_tx: &mpsc::UnboundedSender<PathingEvent> = ctx.pathing_tx;
    let script_tx: &mpsc::UnboundedSender<ScriptFinished> = ctx.script_tx;
    let active_script: &mut Option<ActiveScript> = ctx.active_script;
    let active_pathing: &mut Option<ActiveTask> = ctx.active_pathing;
    let next_task_id: &mut u64 = ctx.next_task_id;
    let frame_seq: &mut u64 = ctx.frame_seq;
    let dbg_seq: &mut u64 = ctx.dbg_seq;
    let pace: &mut CapturePaceState = ctx.pace;
    let next_capture_at: &mut tokio::time::Instant = ctx.next_capture_at;
    let scheduler: &mut FrameScheduler = ctx.scheduler;
    let pending_frames: &mut VecDeque<(u64, Option<u64>, Arc<bgi_capture::FrameView>, bool, std::time::Instant)> = ctx.pending_frames;
    let pipeline: &mut PipelineMetrics = ctx.pipeline;
    let last_ui: &mut UiCategory = ctx.last_ui;
    let last_ui_classification: &mut tokio::time::Instant = ctx.last_ui_classification;
    let pending_auto_pick: &mut Option<PendingAutoPick> = ctx.pending_auto_pick;
    let last_talk_seen_at: &mut Option<std::time::Instant> = ctx.last_talk_seen_at;
    let last_auto_skip_option_probe: &mut std::time::Instant = ctx.last_auto_skip_option_probe;
    let option_first_seen_at: &mut Option<std::time::Instant> = ctx.option_first_seen_at;
    let game_loading: &mut crate::game_loading::GameLoadingSession = ctx.game_loading;
    let last_option_click_at: &mut std::time::Instant = ctx.last_option_click_at;
    let last_black_click_at: &mut std::time::Instant = ctx.last_black_click_at;
    let last_tp_candidate_click_at: &mut Option<std::time::Instant> = ctx.last_tp_candidate_click_at;
    let last_tp_teleport_click_at: &mut std::time::Instant = ctx.last_tp_teleport_click_at;
    let quick_tp_cooldown_until: &mut std::time::Instant = ctx.quick_tp_cooldown_until;
    let skill_cd_state: &mut crate::skill_cd::SkillCdTriggerState = ctx.skill_cd_state;
    let last_auto_fishing_launch: &mut std::time::Instant = ctx.last_auto_fishing_launch;
    let last_map_mask_probe: &mut std::time::Instant = ctx.last_map_mask_probe;
    let cached_map_markers: &mut Option<(bgi_control::MapMaskConfig, Vec<crate::overlay_features::MapMarker>)> = ctx.cached_map_markers;
    let km_recorder: &mut crate::quick_tasks::KeyMouseRecorder = ctx.km_recorder;
    let pending_vision: &mut Option<PendingVision> = ctx.pending_vision;
    let last_preview_sent: &mut tokio::time::Instant = ctx.last_preview_sent;
    let force_trigger_eval: &mut bool = ctx.force_trigger_eval;
    let latest_frame_hub: &Arc<bgi_capture::LatestFrameHub> = ctx.latest_frame_hub;
    let auto_pick_matcher_cache: &Arc<Mutex<Option<bgi_cv::auto_pick_templates::AutoPickPromptMatcher>>> = ctx.auto_pick_matcher_cache;
    let core: &CoreEndpoint = ctx.core;
    let capture_started = std::time::Instant::now();
    let now = tokio::time::Instant::now();
    *next_capture_at = if now.duration_since(*next_capture_at) > preview_interval.saturating_mul(2) {
        now + preview_interval
    } else {
        *next_capture_at + preview_interval
    };
    if !trigger_runtime.is_replaying() {
        let minimized = snapshot.selected_window.as_ref().is_some_and(|win| {
            win.hwnd != 0
                && unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsIconic(
                        windows::Win32::Foundation::HWND(win.hwnd as *mut std::ffi::c_void),
                    )
                    .as_bool()
                }
        });
        if minimized {
            if !pace.window_minimized {
                pace.window_minimized = true;
                core.emit_log(
                    LogLevel::Warn,
                    "Capture",
                    "目标窗口已最小化，暂停抓图等待恢复",
                );
            }
            *next_capture_at = now + Duration::from_millis(300);
            return;
        } else if pace.window_minimized {
            pace.reset();
            core.emit_log(LogLevel::Info, "Capture", "目标窗口已恢复，继续抓图");
        }
    }
    let in_gameplay = matches!(last_ui, UiCategory::Gameplay | UiCategory::Domain);
    let game_fg = is_game_foreground(snapshot);
    let alt_pressed = snapshot.config.quick_teleport
        && snapshot.config.quick_teleport_require_alt
        && unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x12) < 0 };
    let demand = super::frame_demand::FrameDemand::compute(super::frame_demand::FrameDemandInput {
        snapshot,
        last_ui: *last_ui,
        is_replaying: trigger_runtime.is_replaying(),
        is_recording: trigger_runtime.is_recording(),
        preview_consumer_active: core.is_preview_consumer_active(),
        game_loading_active: game_loading.is_active(),
        game_foreground: game_fg,
        ui_classify_elapsed: last_ui_classification.elapsed(),
        last_talk_seen_within_8s: last_talk_seen_at
            .is_some_and(|t| t.elapsed() <= Duration::from_secs(8)),
        alt_pressed,
        skill_cd_team_sync: skill_cd_state.should_sync_team(
            snapshot.config.skill_cd.enabled,
            false,
            in_gameplay,
            game_fg,
        ),
        active_script: active_script.is_some(),
        active_pathing: active_pathing.is_some(),
    });
    let captured = if trigger_runtime.is_replaying() {
        trigger_runtime.next_frame().map(|opt| {
            opt.map(|(seq, frame)| {
                let reused = frame.reused;
                let view = bgi_capture::FrameView::from_full_frame(
                    seq,
                    0,
                    frame.width,
                    frame.height,
                    frame.format,
                    frame.data,
                );
                (seq, view, reused)
            })
        })
    } else if let Ok(mut cap_guard) = capturer.try_lock() {
        let rois = if !demand.need_full_frame
            && let Some((w, h)) = snapshot
                .selected_window
                .as_ref()
                .and_then(|win| bgi_input::window_client_size(win.hwnd))
            && w > 0
            && h > 0
        {
            demand.capture_rois(w, h)
        } else {
            Vec::new()
        };
        capture_frame_view(
            snapshot,
            &mut cap_guard,
            pool,
            frame_seq,
            pace,
            core,
            (!rois.is_empty()).then_some(rois.as_slice()),
        )
    } else {
        Ok(None)
    };
    match captured {
        Ok(Some((seq, view, reused))) => {
            pipeline.observe(PipelineStage::Capture, capture_started.elapsed());
            let view = Arc::new(view);
            let should_publish_hub = !reused
                && (latest_frame_hub.has_subscribers()
                    || active_pathing.is_some()
                    || snapshot.task_state.is_task_active());
            if !reused
                && snapshot.preview_enabled
                && !snapshot.config.capture_only_no_render
                && core.is_preview_consumer_active()
                && view.as_full_slice().is_some()
            {
                if last_preview_sent.elapsed()
                    >= Duration::from_millis(((preview_period.as_millis() as u64) * 4 / 5).max(1))
                {
                    *last_preview_sent = tokio::time::Instant::now();
                    if let Some(preview) = full_frame_view_to_preview(
                        &view,
                        960,
                        540,
                        snapshot.capture_stats.last_capture_ms,
                    ) {
                        core.publish_preview(preview);
                    }
                }
            }
            if snapshot.preview_enabled
                && pace.last_stats_publish.elapsed() >= Duration::from_millis(500)
            {
                pace.last_stats_publish = std::time::Instant::now();
                core.publish_snapshot(Arc::new(snapshot.clone()));
            }
            if snapshot.capturer_active
                && !snapshot.task_state.is_task_active()
                && game_loading.is_active()
                && let Some(win) = &snapshot.selected_window
                && let Some(full_bytes) = view.as_full_slice()
            {
                let log_pub = core.log_publisher();
                if let Ok(mut cv_guard) = cv_ocr.try_lock() {
                    game_loading.tick(
                        win.hwnd,
                        full_bytes,
                        view.full_width,
                        view.full_height,
                        view.format.is_bgr24(),
                        &mut cv_guard,
                        &log_pub,
                    );
                }
            }
            if should_publish_hub {
                latest_frame_hub.publish_arc_view(Arc::clone(&view));
            }
            let should_enqueue_trigger = (snapshot.triggers_active
                || snapshot.config.skill_cd.enabled)
                && (!reused || *force_trigger_eval)
                && (snapshot.capturer_active || snapshot.task_state.is_task_active());
            if should_enqueue_trigger {
                let enqueued_at = std::time::Instant::now();
                let deadline = enqueued_at + scheduler.interval();
                if let Err(error) = scheduler.submit_immediate(seq, deadline, enqueued_at) {
                    core.emit_log(
                        LogLevel::Debug,
                        "Scheduler",
                        format!("丢弃触发帧 {seq}: {error}"),
                    );
                } else {
                    *force_trigger_eval = false;
                    let task_id = active_pathing.as_ref().map(|task| task.id).or_else(|| {
                        (snapshot.capturer_active && snapshot.config.pathing_auto_pick)
                            .then_some(
                                crate::trigger_runtime::STANDALONE_AUTO_PICK_TASK_ID,
                            )
                    });
                    pending_frames.push_back((seq, task_id, view, reused, capture_started));
                }
            }
        }
        Ok(None) => {}
        Err(err) => {
            core.emit_log(LogLevel::Warn, "Capture", format!("抓图停止: {err}"));
            snapshot.preview_enabled = false;
            snapshot.capturer_active = false;
            if trigger_runtime.is_replaying() {
                trigger_runtime.clear_replay();
            } else if let Ok(mut cap_guard) = capturer.try_lock() {
                *cap_guard = None;
            }
            if matches!(snapshot.task_state, TaskState::Previewing) {
                snapshot.task_state = TaskState::Idle;
            }
            core.publish_snapshot(Arc::new(snapshot.clone()));
        }
    }
}
