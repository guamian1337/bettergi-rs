#[allow(unused_imports)]
use crate::core::*;
use super::LoopCtx;

pub(super) type AutoPickJoinResult = Result<
    Result<(Option<bgi_task::AutoPickPrompt>, Vec<bgi_pathing::OcrHit>), String>,
    tokio::task::JoinError,
>;

#[allow(unused_variables)]
pub(super) fn handle_auto_pick_result(result: AutoPickJoinResult, ctx: &mut LoopCtx<'_>) {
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
    let auto_pick_fast_active_until: &mut Option<std::time::Instant> = ctx.auto_pick_fast_active_until;
    let auto_pick_input_in_flight: &Arc<std::sync::atomic::AtomicBool> = ctx.auto_pick_input_in_flight;
    let core: &CoreEndpoint = ctx.core;
    let job = pending_auto_pick.take().expect("guarded job");
    pipeline.observe(PipelineStage::Recognition, job.started.elapsed());
    let input_started = std::time::Instant::now();
    match result {
        Ok(Ok((prompt_opt, hits)))
            if accepts_event(&active_pathing, job.task_id)
                || (active_pathing.is_none()
                    && snapshot.capturer_active
                    && snapshot.config.pathing_auto_pick
                    && job.task_id
                        == crate::trigger_runtime::STANDALONE_AUTO_PICK_TASK_ID) =>
        {
            if prompt_opt.is_some() {
                // 检测到 `[F]` 提示即锁定 1.5s 的 60Hz 突发捕获窗口，使后续连续物品零延迟响应。
                *auto_pick_fast_active_until =
                    Some(std::time::Instant::now() + Duration::from_millis(1500));
            }
            let state = trigger_runtime
                .observe_auto_pick_prompt(prompt_opt.map(|prompt| prompt.identity));
            if let (AutoPickGateState::Ready(identity), Some(prompt)) =
                (state, prompt_opt)
                && prompt.identity == identity
            {
                let context = AutoPickExecutionContext {
                    prompt,
                    frame_id: job.frame_id,
                    frame_size: job.frame_size,
                    hwnd: job.hwnd,
                    task_id: job.task_id,
                    observed_at: job.observed_at,
                };
                let cancel_flag = active_pathing
                    .as_ref()
                    .map(|task| task.cancel.clone());
                let cancelled = cancel_flag.as_ref().is_some_and(|c| {
                    c.load(std::sync::atomic::Ordering::Acquire)
                });
                if !auto_pick_input_in_flight.load(std::sync::atomic::Ordering::Acquire)
                    && let Some((plan, pause_guard)) = trigger_runtime.prepare_auto_pick_action(
                        &context,
                        active_pathing.as_ref().map(|task| task.id),
                        snapshot.selected_window.as_ref().map(|window| window.hwnd),
                        hits,
                        cancelled,
                        job.force,
                        core,
                    )
                    && auto_pick_input_in_flight
                        .compare_exchange(
                            false,
                            true,
                            std::sync::atomic::Ordering::AcqRel,
                            std::sync::atomic::Ordering::Acquire,
                        )
                        .is_ok()
                {
                    // 非阻塞异步按键执行：彻底脱离 `bgi-core-rt` 主循环，消除 20~40ms 同步 sleep 导致的帧率/采样相位抖动。
                    let in_flight = auto_pick_input_in_flight.clone();
                    let log_pub = core.log_publisher();
                    tokio::task::spawn_blocking(move || {
                        struct InFlightReset(Arc<std::sync::atomic::AtomicBool>);
                        impl Drop for InFlightReset {
                            fn drop(&mut self) {
                                self.0.store(false, std::sync::atomic::Ordering::Release);
                            }
                        }
                        let _reset = InFlightReset(in_flight);
                        let _pause = pause_guard;
                        let ok = bgi_input::key_tap_checked_if(
                            plan.hwnd,
                            plan.vk,
                            plan.hold_ms,
                            plan.frame_size,
                            || {
                                let not_cancelled = cancel_flag.as_ref().is_none_or(|c| {
                                    !c.load(std::sync::atomic::Ordering::Acquire)
                                });
                                not_cancelled
                                    && plan.observed_at.elapsed() <= AUTO_PICK_MAX_OBSERVATION_AGE
                                    && _pause.is_active()
                            },
                        )
                        .is_ok();
                        if ok {
                            log_pub.emit(
                                plan.log_level,
                                "AutoPick",
                                if plan.force {
                                    "自动拾取：强制交互".to_string()
                                } else {
                                    format!(
                                        "自动拾取：按 {} 拾取「{}」",
                                        char::from(plan.vk as u8),
                                        plan.item_label
                                    )
                                },
                            );
                        }
                    });
                }
            }
        }
        Ok(Ok(_)) => core.emit_log(
            LogLevel::Debug,
            "AutoPick",
            "丢弃已结束任务的实时拾取结果",
        ),
        Ok(Err(error)) => core.emit_log(
            LogLevel::Warn,
            "AutoPick",
            format!("实时拾取 OCR 失败: {error}"),
        ),
        Err(error) => core.emit_log(
            LogLevel::Warn,
            "AutoPick",
            format!("实时拾取 OCR 线程失败: {error}"),
        ),
    }
    pipeline.observe(PipelineStage::Input, input_started.elapsed());
    core.publish_snapshot(Arc::new(snapshot.clone()));
}

#[allow(unused_variables)]
pub(super) async fn handle_vision_result(
    vision_res: Result<VisionStepOutput, tokio::task::JoinError>,
    ctx: &mut LoopCtx<'_>,
) {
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
    let job = pending_vision.take().expect("guarded vision");
    if let Ok(out) = vision_res {
        pipeline.observe(PipelineStage::Recognition, out.elapsed);
        let now = std::time::Instant::now();
        if let Some(ui_cat) = out.ui {
            *last_ui = ui_cat;
            *last_ui_classification = tokio::time::Instant::now();
        }
        if *last_ui == UiCategory::Talk {
            *last_talk_seen_at = Some(now);
        }
        if let Some(obs) = out.auto_eat {
            trigger_runtime.set_auto_eat_observation(obs);
        }
        if snapshot.config.auto_skip && job.foreground {
            if let Some((cx, cy, reason, ocr_texts)) = out.skip_option {
                trigger_runtime.set_auto_skip_option_present(true);
                if !ocr_texts.is_empty() {
                    *dbg_seq += 1;
                    snapshot.cv_debug = bgi_control::CvDebugResult {
                        updated_seq: *dbg_seq,
                        source_label: "自动剧情选项 OCR".to_string(),
                        ocr_text: Some(ocr_texts.join("\n")),
                        elapsed_ms: Some(out.elapsed.as_secs_f32() * 1000.0),
                        ..Default::default()
                    };
                }
                let first_seen = *option_first_seen_at.get_or_insert(now);
                if first_seen.elapsed()
                    >= Duration::from_millis(snapshot.config.auto_skip_option_delay_ms)
                    && last_option_click_at.elapsed() >= Duration::from_millis(550)
                    && let Some(hwnd_val) = job.hwnd
                    && bgi_input::mouse_left_click_client_checked(hwnd_val, cx, cy)
                {
                    *last_option_click_at = now;
                    *option_first_seen_at = None;
                    let summary = if ocr_texts.is_empty() {
                        format!("自动剧情点击选项（{reason}）")
                    } else {
                        format!(
                            "自动剧情识别选项 [{}] -> 点击（{reason}）",
                            ocr_texts.join(" / ")
                        )
                    };
                    core.emit_log(LogLevel::Info, "AutoSkip", summary);
                    core.publish_snapshot(Arc::new(snapshot.clone()));
                }
            } else if out.skip_option_checked {
                trigger_runtime.set_auto_skip_option_present(false);
                *option_first_seen_at = None;
            }
            if *last_ui != UiCategory::Talk
                && last_talk_seen_at
                    .is_some_and(|t| t.elapsed() <= Duration::from_secs(8))
                && last_black_click_at.elapsed() >= Duration::from_millis(1200)
                && let Some((bx, by)) = out.black_screen
                && let Some(hwnd_val) = job.hwnd
                && bgi_input::mouse_left_click_client_checked(hwnd_val, bx, by)
            {
                *last_black_click_at = now;
                core.emit_log(LogLevel::Info, "AutoSkip", "自动剧情：点击黑屏过场");
            }
        } else {
            trigger_runtime.set_auto_skip_option_present(false);
            *option_first_seen_at = None;
        }
        if let Some(team) = out.skill_cd_team {
            if team.names != *skill_cd_state.team_names()
                && team.names.iter().any(|s| !s.is_empty())
            {
                core.emit_log(
                    LogLevel::Info,
                    "SkillCd",
                    format!(
                        "后台技能 CD 同步队伍: [{}] 激活槽={:?}",
                        team.names.join(", "),
                        team.active_slot.map(|s| s + 1)
                    ),
                );
            }
            skill_cd_state.apply_team_sync(team.names, team.active_slot, team.complete);
        }
        if let Some((slot, ocr_cd)) = out.skill_cd_probe {
            skill_cd_state.apply_cd_probe(
                slot,
                ocr_cd,
                None,
                &snapshot.config.skill_cd.custom_cd_rules,
            );
            core.emit_log(
                LogLevel::Debug,
                "SkillCd",
                format!(
                    "技能 CD 探测: slot={} role={} ocr={ocr_cd:?} cd_now={:.1}s",
                    slot + 1,
                    skill_cd_state.team_names()[slot],
                    skill_cd_state.cds()[slot],
                ),
            );
        }
        if let Some(proj_opt) = out.map_mask_proj {
            if snapshot.config.map_mask.enabled {
                if let Some(proj) = proj_opt {
                    let needs_reload = cached_map_markers
                        .as_ref()
                        .is_none_or(|(c, _)| c != &snapshot.config.map_mask);
                    if needs_reload {
                        let markers = crate::overlay_features::load_map_markers(
                            Path::new(&snapshot.config.assets_dir),
                            &snapshot.config.map_mask,
                        );
                        *cached_map_markers =
                            Some((snapshot.config.map_mask.clone(), markers));
                    }
                    if let Some((_, markers)) = &cached_map_markers {
                        crate::overlay_features::update_map_mask(&proj, markers);
                    }
                } else {
                    crate::overlay_features::clear_map_mask();
                }
            } else {
                crate::overlay_features::clear_map_mask();
            }
        }
        if out.fishing_entry
            && snapshot.config.auto_fishing_trigger
            && job.foreground
            && !snapshot.task_state.is_task_active()
            && active_script.is_none()
            && last_auto_fishing_launch.elapsed() >= Duration::from_secs(3)
        {
            *last_auto_fishing_launch = now;
            core.emit_log(
                LogLevel::Info,
                "AutoFishing",
                "实时触发器检测到钓鱼界面，自动启动钓鱼控制",
            );
            if let Err(err) = handle_command(
                CoreCommand::StartFishing {
                    dry_run: snapshot.config.fishing_dry_run,
                },
                snapshot,
                raw_hub,
                capturer,
                pool,
                frame_seq,
                dbg_seq,
                pace,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                core,
            )
            .await
            {
                core.emit_log(
                    LogLevel::Warn,
                    "AutoFishing",
                    format!("实时触发钓鱼启动失败: {err}"),
                );
            }
        }
        if snapshot.config.quick_teleport
            && job.foreground
            && let Some(hwnd_val) = job.hwnd
            && let Some(probe) = out.quick_tp
        {
            let wall_now = std::time::Instant::now();
            if !probe.in_big_map
                || probe.has_map_close
                || probe.top_candidate.is_none()
            {
                *last_tp_candidate_click_at = None;
            }
            if probe.in_big_map && wall_now >= *quick_tp_cooldown_until {
                if let Some((tx, ty)) = probe.teleport_button
                    && last_tp_teleport_click_at.elapsed() >= Duration::from_millis(600)
                    && last_tp_candidate_click_at.is_none_or(|t| {
                        t.elapsed()
                            >= Duration::from_millis(
                                snapshot.config.quick_teleport_wait_panel_delay_ms,
                            )
                    })
                {
                    if bgi_input::mouse_left_click_client_checked(hwnd_val, tx, ty) {
                        let clicked_at = std::time::Instant::now();
                        *last_tp_teleport_click_at = clicked_at;
                        *last_tp_candidate_click_at = None;
                        *quick_tp_cooldown_until =
                            clicked_at + Duration::from_millis(700);
                        core.emit_log(
                            LogLevel::Info,
                            "QuickTeleport",
                            format!("快速传送：点击传送 @({tx}, {ty})"),
                        );
                    } else {
                        core.emit_log(
                            LogLevel::Debug,
                            "QuickTeleport",
                            format!("快速传送：放弃点击传送 @({tx}, {ty})（游戏窗口失焦）"),
                        );
                    }
                } else if !probe.has_map_close
                    && !probe.has_map_choose
                    && let Some((cx, cy)) = probe.top_candidate
                    && last_tp_candidate_click_at.is_none_or(|t| {
                        t.elapsed()
                            >= Duration::from_millis(
                                snapshot
                                    .config
                                    .quick_teleport_list_click_delay_ms
                                    .max(450),
                            )
                    })
                {
                    if bgi_input::mouse_left_click_client_checked(hwnd_val, cx, cy) {
                        let clicked_at = std::time::Instant::now();
                        *last_tp_candidate_click_at = Some(clicked_at);
                        *quick_tp_cooldown_until = clicked_at
                            + Duration::from_millis(
                                snapshot
                                    .config
                                    .quick_teleport_wait_panel_delay_ms
                                    .max(150),
                            );
                        let label = probe.candidate_label.unwrap_or("Unknown");
                        core.emit_log(
                            LogLevel::Info,
                            "QuickTeleport",
                            format!("快速传送：点击候选[{label}] @({cx}, {cy})"),
                        );
                    } else {
                        core.emit_log(
                            LogLevel::Debug,
                            "QuickTeleport",
                            format!("快速传送：放弃点击候选 @({cx}, {cy})（游戏窗口失焦）"),
                        );
                    }
                }
            }
        }
    }
}
