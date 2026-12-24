#[allow(unused_imports)]
use crate::core::*;
use super::LoopCtx;

#[allow(unused_variables)]
pub(super) async fn handle_recognition_tick(ctx: &mut LoopCtx<'_>) {
    let snapshot: &mut UiSnapshot = ctx.snapshot;
    let persisted_config_path: &PathBuf = ctx.persisted_config_path;
    let cv_ocr: &Arc<CvOcrServices> = ctx.cv_ocr;
    let raw_hub: &Option<RawInputHub> = ctx.raw_hub;
    let group_runner: &mut GroupRunner = ctx.group_runner;
    let group_task_id: &mut Option<u64> = ctx.group_task_id;
    let pool: &Arc<FrameBufferPool> = ctx.pool;
    let trigger_runtime: &mut TriggerRuntime = ctx.trigger_runtime;
    let capturer: &CaptureService = ctx.capturer;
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
    let auto_pick_matcher_cache: &Arc<Mutex<Option<bgi_cv::auto_pick_templates::AutoPickPromptMatcher>>> = ctx.auto_pick_matcher_cache;
    let core: &CoreEndpoint = ctx.core;
    let now = std::time::Instant::now();
    if let Some(ticket) = scheduler.poll(now) {
        let position = pending_frames
            .iter()
            .position(|(frame_id, _, _, _, _)| *frame_id == ticket.frame_id)
            .expect("scheduled frame is retained");
        let (_, captured_task_id, view, frame_reused, captured_at) =
            pending_frames.remove(position).unwrap();
        let decision_started = std::time::Instant::now();
        let game_hwnd = snapshot.selected_window.as_ref().map(|w| w.hwnd);
        let game_foreground = is_game_foreground(&snapshot);
        if *last_ui == UiCategory::Talk {
            *last_talk_seen_at = Some(now);
        }
        match trigger_runtime.dispatch(
            ticket.frame_id,
            &view,
            &snapshot,
            *last_ui,
            &core,
        ) {
            Ok(decisions) => {
                trigger_runtime.process_decisions(decisions, &snapshot, &core);
            }
            Err(error) => {
                let level = if error.is_control_flow() {
                    LogLevel::Debug
                } else {
                    LogLevel::Warn
                };
                core.emit_log(
                    level,
                    "Trigger",
                    format!("触发器控制流: {error}"),
                );
            }
        }

        if !game_foreground {
            *last_ui = UiCategory::Unknown;
        }
        let last_talk_within_8s =
            last_talk_seen_at.is_some_and(|t| t.elapsed() <= Duration::from_secs(8));
        let view_covers_ui_roi = view.is_full_frame()
            || bgi_cv::ui_templates::ui_classify_top_left_roi(view.full_width, view.full_height).is_some_and(|r| {
                r.x >= 0
                    && r.y >= 0
                    && r.width > 0
                    && r.height > 0
                    && view.covers(bgi_capture::RoiRect {
                        x: r.x as u32,
                        y: r.y as u32,
                        width: r.width as u32,
                        height: r.height as u32,
                    })
            });
        let want_ui_classify = view_covers_ui_roi
            && super::frame_demand::ui_classify_interval(
                snapshot,
                *last_ui,
                last_talk_within_8s,
                game_foreground,
            )
            .is_some_and(|interval| last_ui_classification.elapsed() >= interval);
        let want_auto_eat = snapshot.config.auto_eat && game_foreground;
        let want_skip_options = snapshot.config.auto_skip
            && game_foreground
            && *last_ui == UiCategory::Talk
            && (snapshot.config.auto_skip_option_mode
                != bgi_control::AutoSkipOptionMode::Disabled
                || !snapshot.config.auto_skip_custom_options.trim().is_empty())
            && last_auto_skip_option_probe.elapsed() >= Duration::from_millis(250);
        let want_black_screen = snapshot.config.auto_skip
            && game_foreground
            && *last_ui != UiCategory::Talk
            && last_talk_seen_at.is_some_and(|t| t.elapsed() <= Duration::from_secs(8))
            && last_black_click_at.elapsed() >= Duration::from_millis(1200);
        let want_quick_tp = pending_vision.is_none()
            && std::time::Instant::now() >= *quick_tp_cooldown_until
            && snapshot.config.quick_teleport
            && game_foreground
            && (!snapshot.config.quick_teleport_require_alt
                || unsafe {
                    windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x12)
                        < 0
                })
            && trigger_runtime.take_quick_teleport_request();

        let in_gameplay = matches!(last_ui, UiCategory::Gameplay | UiCategory::Domain);
        if snapshot.config.skill_cd.enabled
            && in_gameplay
            && !frame_reused
        {
            skill_cd_state.push_frame_crop(
                crate::skill_cd::extract_e_cooldown_crop_from_view(&view),
            );
        }
        skill_cd_state.advance_and_poll_input(
            snapshot.config.skill_cd.enabled,
            false,
            in_gameplay,
            game_foreground,
            (view.full_width, view.full_height),
            &snapshot.config.skill_cd,
        );
        let want_skill_cd_team = skill_cd_state.should_sync_team(
            snapshot.config.skill_cd.enabled,
            false,
            in_gameplay,
            game_foreground,
        );
        let want_auto_fishing_probe = trigger_runtime.take_auto_fishing_request()
            && snapshot.config.auto_fishing_trigger
            && game_foreground
            && !snapshot.task_state.is_task_active()
            && active_script.is_none()
            && last_auto_fishing_launch.elapsed() >= Duration::from_secs(3);
        if !snapshot.config.map_mask.enabled
            || !game_foreground
            || matches!(
                last_ui,
                UiCategory::Gameplay | UiCategory::Loading | UiCategory::Talk
            )
        {
            crate::overlay_features::clear_map_mask();
        }
        let want_map_mask = snapshot.config.map_mask.enabled
            && game_foreground
            && !matches!(
                last_ui,
                UiCategory::Gameplay | UiCategory::Loading | UiCategory::Talk
            )
            && last_map_mask_probe.elapsed() >= Duration::from_millis(450);
        if snapshot.config.html_mask.enabled {
            crate::overlay_features::sync_custom_html_mask(
                &snapshot.config.html_mask,
                (view.full_width, view.full_height),
            );
        }

        let skill_cd_probe_req = if pending_vision.is_none() {
            skill_cd_state.take_pending_probe()
        } else {
            None
        };
        if pending_vision.is_none()
            && (want_ui_classify
                || want_auto_eat
                || want_skip_options
                || want_black_screen
                || want_quick_tp
                || want_skill_cd_team
                || skill_cd_probe_req.is_some()
                || want_auto_fishing_probe
                || want_map_mask)
        {
            if want_skip_options {
                *last_auto_skip_option_probe = now;
            }
            if want_skill_cd_team {
                skill_cd_state.mark_team_sync_started();
            }
            if want_map_mask {
                *last_map_mask_probe = now;
            }
            let cv = cv_ocr.clone();
            let view_for_vision = Arc::clone(&view);
            let width = view.full_width;
            let height = view.full_height;
            let is_bgr24 = view.format.is_bgr24();
            let option_mode = snapshot.config.auto_skip_option_mode;
            let custom_kws: Vec<String> = snapshot
                .config
                .auto_skip_custom_options
                .split(['\n', '\r', ';', '；'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            let join = tokio::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    let started = std::time::Instant::now();
                    let guard = &*cv;
                    let skill_cd_probe = if let Some(probe) = skill_cd_probe_req {
                        let ocr_cd = if probe.source
                            == crate::skill_cd::SkillCdProbeSource::Switch
                            && let Some(crop_data) = probe.pre_switch_e_crop
                            && let Some(crop_mat) = crop_data.to_mat()
                        {
                            crate::skill_cd::ocr_e_cooldown_from_crop(guard, &crop_mat)
                        } else {
                            crate::skill_cd::extract_e_cooldown_crop_from_view(&view_for_vision)
                                .and_then(|crop_data| crop_data.to_mat())
                                .and_then(|crop_mat| {
                                    crate::skill_cd::ocr_e_cooldown_from_crop(guard, &crop_mat)
                                })
                        };
                        Some((probe.slot, ocr_cd))
                    } else {
                        None
                    };
                    let ui = want_ui_classify.then(|| {
                        guard.classify_ui_step_view(&view_for_vision)
                    });
                    let Some(data) = view_for_vision.as_full_slice() else {
                        return VisionStepOutput {
                            ui,
                            auto_eat: None,
                            skip_option: None,
                            skip_option_checked: false,
                            black_screen: None,
                            quick_tp: None,
                            skill_cd_probe,
                            skill_cd_team: None,
                            fishing_entry: false,
                            map_mask_proj: None,
                            elapsed: started.elapsed(),
                        };
                    };
                    let need_full_bgr = want_auto_eat
                        || want_skip_options
                        || want_black_screen
                        || want_quick_tp
                        || want_map_mask;
                    let (auto_eat, skip_option, black_screen, quick_tp, is_big_map) =
                        if need_full_bgr {
                            bgi_cv::matchers::with_frame_bgr_view(
                                data,
                                width,
                                height,
                                is_bgr24,
                                |bgr| {
                                    let auto_eat =
                                        want_auto_eat.then(|| guard.detect_auto_eat_from_bgr(bgr));
                                    let skip_option = if want_skip_options {
                                        guard.detect_auto_skip_option_target_from_bgr(
                                            bgr,
                                            option_mode,
                                            &custom_kws,
                                        )
                                    } else {
                                        None
                                    };
                                    let black_screen = if want_black_screen {
                                        guard.detect_auto_skip_black_screen_from_bgr(bgr)
                                    } else {
                                        None
                                    };
                                    let quick_tp = if want_quick_tp {
                                        guard.detect_quick_teleport_from_bgr(bgr).ok()
                                    } else {
                                        None
                                    };
                                    let is_big_map = if want_map_mask {
                                        quick_tp
                                            .as_ref()
                                            .map(|p| p.in_big_map)
                                            .unwrap_or_else(|| {
                                                guard
                                                    .detect_quick_teleport_from_bgr(bgr)
                                                    .ok()
                                                    .is_some_and(|p| p.in_big_map)
                                            })
                                    } else {
                                        false
                                    };
                                    Ok((auto_eat, skip_option, black_screen, quick_tp, is_big_map))
                                },
                            )
                            .unwrap_or_else(|_| {
                                (
                                    want_auto_eat.then(Default::default),
                                    None,
                                    None,
                                    None,
                                    false,
                                )
                            })
                        } else {
                            (None, None, None, None, false)
                        };
                    let skill_cd_team = if want_skill_cd_team {
                        guard
                            .detect_skill_cd_team_step(data, width, height, is_bgr24)
                            .ok()
                    } else {
                        None
                    };
                    let fishing_entry = if want_auto_fishing_probe {
                        guard
                            .detect_fishing_step(data, width, height, is_bgr24)
                            .ok()
                            .is_some_and(|obs| obs.in_fishing)
                    } else {
                        false
                    };
                    let map_mask_proj = if want_map_mask {
                        if is_big_map {
                            let proj = guard
                                .locate_bigmap_step(data, width, height, is_bgr24)
                                .ok()
                                .flatten()
                                .and_then(|(p, inliers)| (inliers >= 12).then_some(p));
                            Some(proj)
                        } else {
                            Some(None)
                        }
                    } else {
                        None
                    };
                    VisionStepOutput {
                        ui,
                        auto_eat,
                        skip_option,
                        skip_option_checked: want_skip_options,
                        black_screen,
                        quick_tp,
                        skill_cd_probe,
                        skill_cd_team,
                        fishing_entry,
                        map_mask_proj,
                        elapsed: started.elapsed(),
                    }
                })
                .await
                .unwrap_or_else(|_| VisionStepOutput {
                    ui: None,
                    auto_eat: None,
                    skip_option: None,
                    skip_option_checked: false,
                    black_screen: None,
                    quick_tp: None,
                    skill_cd_probe: None,
                    skill_cd_team: None,
                    fishing_entry: false,
                    map_mask_proj: None,
                    elapsed: Duration::ZERO,
                })
            });
            *pending_vision = Some(PendingVision {
                hwnd: game_hwnd,
                foreground: game_foreground,
                join,
            });
        }

        if trigger_runtime.take_auto_pick_request()
            && pending_auto_pick.is_none()
            && captured_at.elapsed() <= AUTO_PICK_MAX_OBSERVATION_AGE
            && let (Some(task_id), Some(hwnd)) = (
                captured_task_id,
                snapshot.selected_window.as_ref().map(|window| window.hwnd),
            )
        {
            let width = view.full_width;
            let height = view.full_height;
            let is_bgr24 = view.format.is_bgr24();
            let started = std::time::Instant::now();
            let force = trigger_runtime.take_auto_pick_force();
            let rec_only = snapshot.config.auto_pick_rec_only;
            let cv = cv_ocr.clone();
            let matcher_cache = auto_pick_matcher_cache.clone();
            let view_for_pick = Arc::clone(&view);
            let join = tokio::spawn(async move {
                tokio::task::spawn_blocking(move || {
                    let (obs, fast_crop) = {
                        let mut cache_guard = matcher_cache.lock().unwrap();
                        if cache_guard.is_none() {
                            let matcher =
                                cv.clone_auto_pick_matcher()?;
                            *cache_guard = Some(matcher);
                        }
                        let matcher = cache_guard.as_ref().unwrap();
                        if let Some(full_bytes) = view_for_pick.as_full_slice() {
                            if force || !rec_only {
                                (
                                    matcher
                                        .observe_frame(full_bytes, width, height, is_bgr24)
                                        .map_err(|e| e.to_string())?,
                                    None,
                                )
                            } else {
                                matcher
                                    .observe_frame_with_ocr_crop(
                                        full_bytes, width, height, is_bgr24,
                                    )
                                    .map_err(|e| e.to_string())?
                            }
                        } else {
                            let (rx, ry, rw, rh) =
                                bgi_cv::auto_pick_templates::auto_pick_capture_roi(width, height);
                            let Some((roi_slice, row_stride)) = view_for_pick.subrect_view(
                                bgi_capture::RoiRect {
                                    x: rx,
                                    y: ry,
                                    width: rw,
                                    height: rh,
                                },
                            ) else {
                                return Ok((None, Vec::new()));
                            };
                            if force || !rec_only {
                                (
                                    matcher
                                        .observe_roi(
                                            roi_slice,
                                            rx,
                                            ry,
                                            rw,
                                            rh,
                                            row_stride,
                                            width,
                                            height,
                                            is_bgr24,
                                        )
                                        .map_err(|e| e.to_string())?,
                                    None,
                                )
                            } else {
                                matcher
                                    .observe_roi_with_ocr_crop(
                                        roi_slice,
                                        rx,
                                        ry,
                                        rw,
                                        rh,
                                        row_stride,
                                        width,
                                        height,
                                        is_bgr24,
                                    )
                                    .map_err(|e| e.to_string())?
                            }
                        }
                    };
                    if force {
                        Ok((obs.prompt, Vec::new()))
                    } else if let Some(prompt) = obs.prompt {
                        let hits = if let Some(crop) = fast_crop
                            && let Some(rec_bgr) = crop.rec_only_bgr
                        {
                            cv.ocr_rec_only_auto_pick_step(
                                &rec_bgr,
                                crop.center_x,
                                crop.center_y,
                            )?
                        } else if let Some(full_bytes) = view_for_pick.as_full_slice() {
                            let roi = prompt.text_roi;
                            cv.ocr_roi_step_with_level(
                                full_bytes,
                                width,
                                height,
                                is_bgr24,
                                roi.x0,
                                roi.y0,
                                roi.x1,
                                roi.y1,
                                LogLevel::Debug,
                            )?
                        } else {
                            let roi = prompt.text_roi;
                            let x0 = ((roi.x0 * width as f32).floor() as i32)
                                .clamp(0, (width as i32 - 1).max(0));
                            let y0 = ((roi.y0 * height as f32).floor() as i32)
                                .clamp(0, (height as i32 - 1).max(0));
                            let x1 = ((roi.x1 * width as f32).ceil() as i32)
                                .clamp(x0 + 1, width as i32);
                            let y1 = ((roi.y1 * height as f32).ceil() as i32)
                                .clamp(y0 + 1, height as i32);
                            let roi_rect = bgi_capture::RoiRect {
                                x: x0 as u32,
                                y: y0 as u32,
                                width: (x1 - x0) as u32,
                                height: (y1 - y0) as u32,
                            };
                            if let Some((sub_slice, row_stride)) =
                                view_for_pick.subrect_view(roi_rect)
                            {
                                let ocr_res = bgi_cv::matchers::with_strided_bgr_view(
                                    sub_slice,
                                    roi_rect.width,
                                    roi_rect.height,
                                    row_stride,
                                    is_bgr24,
                                    |mat| {
                                        Ok::<_, bgi_cv::CvError>(
                                            cv.ocr_script_mat(mat, None),
                                        )
                                    },
                                )
                                .map_err(|e| e.to_string())??;
                                ocr_res
                                    .regions
                                    .into_iter()
                                    .map(|r| bgi_pathing::OcrHit {
                                        text: r.text,
                                        center_x: x0 + (r.x + r.width * 0.5).round() as i32,
                                        center_y: y0 + (r.y + r.height * 0.5).round() as i32,
                                        confidence: r.score,
                                    })
                                    .collect()
                            } else {
                                Vec::new()
                            }
                        };
                        Ok((Some(prompt), hits))
                    } else {
                        Ok((None, Vec::new()))
                    }
                })
                .await
                .map_err(|e| format!("实时拾取 OCR 线程失败: {e}"))?
            });
            *pending_auto_pick = Some(PendingAutoPick {
                frame_id: ticket.frame_id,
                frame_size: (width, height),
                hwnd,
                task_id,
                observed_at: captured_at,
                join,
                started,
                force,
            });
        }
        pipeline.observe(PipelineStage::Decision, decision_started.elapsed());
        scheduler.complete();
    }
}
