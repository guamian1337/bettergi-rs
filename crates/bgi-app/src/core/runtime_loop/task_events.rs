#[allow(unused_imports)]
use crate::core::*;
use super::LoopCtx;

#[allow(unused_variables)]
pub(super) async fn handle_script_finished(finished: ScriptFinished, ctx: &mut LoopCtx<'_>) {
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
    let startup_cancelled: &mut bool = ctx.startup_cancelled;
    let core: &CoreEndpoint = ctx.core;
    if active_script.as_ref().map(|active| active.id) != Some(finished.id) {
        return;
    }
    *active_script = None;
    snapshot.active_script_name = None;
    clear_script_task_state(snapshot);
    trigger_runtime.set_task_mode(false);
    let success = matches!(&finished.result, Ok(outcome) if outcome.completed && outcome.error.is_none());
    crate::overlay_features::clear_script_recognition_masks();
    if !success || group_runner.is_running() {
        crate::overlay_features::js_mask_clear_all();
    } else {
        crate::overlay_features::js_mask_schedule_auto_clear(std::time::Duration::from_secs(5));
    }
    match &finished.result {
        Ok(outcome) => {
            if let Some(error) = &outcome.error {
                core.emit_log(LogLevel::Warn, "ScriptGroup", format!("JS 脚本异常: {error}（{}ms）", finished.elapsed_ms));
            }
        }
        Err(error) => {
            if matches!(error, bgi_script::ScriptError::Cancelled) {
                core.emit_log(LogLevel::Info, "ScriptGroup", "JS 脚本已取消");
                if !group_runner.is_running() {
                    *startup_cancelled = true;
                }
            } else {
                core.emit_log(LogLevel::Warn, "ScriptGroup", format!("JS 脚本失败: {error}（{}ms）", finished.elapsed_ms));
            }
        }
    }
    if group_runner.is_running() {
        let step = group_runner.on_finished(success).unwrap_or(Step::Done);
        let advance = advance_group_step(
            step, group_runner, snapshot, raw_hub, capturer,
            pool, frame_seq, dbg_seq, pace, cv_ocr,
            trigger_runtime, active_pathing, next_task_id,
            pathing_tx, active_script, script_tx, core, group_task_id,
        ).await;
        if let Err(error) = advance {
            core.emit_log(LogLevel::Warn, "ScriptGroup", format!("推进配置组失败: {error}"));
            group_runner.stop();
            *group_task_id = None;
            snapshot.script_group_progress = None;
        }
    }
    if !group_runner.is_running() {
        cv_ocr.clear_team_cache();
    }
    core.publish_snapshot(Arc::new(snapshot.clone()));
}

#[allow(unused_variables)]
pub(super) async fn handle_pathing_event(pev: PathingEvent, ctx: &mut LoopCtx<'_>) {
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
    let startup_cancelled: &mut bool = ctx.startup_cancelled;
    let finished_non_group_task_id: &mut Option<u64> = ctx.finished_non_group_task_id;
    let core: &CoreEndpoint = ctx.core;
    match pev {
        PathingEvent::Progress { task_id, current_index, total_points } => {
            if accepts_event(&active_pathing, task_id)
                && let TaskState::Pathing { task_id: state_id, task_name, .. } = &snapshot.task_state
                && *state_id == task_id
            {
                snapshot.task_state = TaskState::Pathing {
                    task_id,
                    task_name: task_name.clone(),
                    current_index,
                    total_points,
                };
                core.publish_snapshot(Arc::new(snapshot.clone()));
            }
        }
        PathingEvent::Log { task_id, level, message } => {
            // 不做 accepts_event 过滤：脚本 runFile 的寻路 host 不在
            // active_pathing 里，过滤会把执行器全部过程日志（卡住/重试/
            // 失焦恢复）静默吞掉。保留 task_id 以便按任务关联排障。
            core.emit_log_with_context(
                level,
                "Pathing",
                message,
                (task_id != 0).then_some(task_id),
                None,
            );
        }
        PathingEvent::SalvagePreviewFinished { task_id, result, preview } => {
            if !accepts_event(&active_pathing, task_id) {
                return;
            }
            if let Some(mut active) = active_pathing.take()
                && let Some(join) = active.take_join()
            {
                let _ = join.join();
            }
            snapshot.last_salvage_preview_report = preview;
            match result {
                Ok(report) => {
                    let outcome = report.outcome;
                    let failure = report.failure.clone();
                    snapshot.last_task_report = Some(report);
                    match outcome {
                        TaskOutcome::Success | TaskOutcome::Partial => {
                            core.emit_log(LogLevel::Info, "ArtifactSalvage", format!("分解预览结束: {outcome:?}（未选择、未分解、未确认）"));
                            snapshot.task_state = idle_or_previewing(snapshot.preview_enabled);
                        }
                        TaskOutcome::Cancelled => {
                            core.emit_log(LogLevel::Info, "ArtifactSalvage", "分解预览已取消（未选择、未分解、未确认）");
                            snapshot.task_state = idle_or_previewing(snapshot.preview_enabled);
                        }
                        TaskOutcome::Failed => {
                            let err = failure.unwrap_or_else(|| "分解预览失败".to_string());
                            core.emit_log(LogLevel::Warn, "ArtifactSalvage", format!("分解预览已停止: {err}"));
                            snapshot.task_state = TaskState::Error(err);
                        }
                    }
                }
                Err(err) => {
                    core.emit_log(LogLevel::Warn, "ArtifactSalvage", format!("分解预览结束: {err}"));
                    snapshot.task_state = TaskState::Error(err);
                }
            }
            trigger_runtime.set_task_mode(false);
            release_idle_capturer(&snapshot, capturer, &core);
            crate::capture_host::sync_capturer_interval(&snapshot, capturer, &core);
            core.publish_snapshot(Arc::new(snapshot.clone()));
        }
        PathingEvent::Finished { task_id, result } => {
            if !accepts_event(&active_pathing, task_id) {
                return;
            }
            let stopping = matches!(snapshot.task_state, TaskState::Stopping { .. });
            if let Some(mut active) = active_pathing.take()
                && let Some(join) = active.take_join()
            {
                let _ = join.join();
            }
            // 判断是否是配置组驱动的任务，决定成功后是否推进下一项目。
            let is_group_task = *group_task_id == Some(task_id);
            let group_success = matches!(&result, Ok(report) if matches!(report.outcome, TaskOutcome::Success | TaskOutcome::Partial));
            match result {
                Ok(report) => {
                    let outcome = report.outcome;
                    let failure = report.failure.clone();
                    let runs = report.runs_completed;
                    snapshot.last_task_report = Some(report);
                    match outcome {
                        TaskOutcome::Success | TaskOutcome::Partial => {
                            core.emit_log(LogLevel::Info, "Pathing", format!("寻路完成: {outcome:?}, 完成 {runs} 轮"));
                            snapshot.task_state = idle_or_previewing(snapshot.preview_enabled);
                        }
                        TaskOutcome::Cancelled => {
                            trigger_runtime.clear_pending_pathing();
                            *startup_cancelled = true;
                            core.emit_log(LogLevel::Info, "Pathing", "寻路已取消");
                            snapshot.task_state = idle_or_previewing(snapshot.preview_enabled);
                        }
                        TaskOutcome::Failed => {
                            trigger_runtime.clear_pending_pathing();
                            let err = failure.unwrap_or_else(|| "寻路失败".to_string());
                            core.emit_log(LogLevel::Warn, "Pathing", format!("寻路结束: {err}"));
                            snapshot.task_state = if stopping { idle_or_previewing(snapshot.preview_enabled) } else { TaskState::Error(err) };
                        }
                    }
                }
                Err(err) => {
                    trigger_runtime.clear_pending_pathing();
                    if stopping {
                        snapshot.task_state = idle_or_previewing(snapshot.preview_enabled);
                    } else {
                        core.emit_log(LogLevel::Warn, "Pathing", format!("寻路结束: {err}"));
                        snapshot.task_state = TaskState::Error(err);
                    }
                }
            }
            trigger_runtime.set_task_mode(false);
            release_idle_capturer(&snapshot, capturer, &core);
            crate::capture_host::sync_capturer_interval(&snapshot, capturer, &core);
            // 配置组：写执行记录并推进下一项。失败或非组任务则结束组。
            if is_group_task {
                if stopping {
                    *startup_cancelled = true;
                }
                if !group_success || stopping {
                    group_runner.stop();
                    *group_task_id = None;
                    snapshot.script_group_progress = None;
                    core.emit_log(LogLevel::Warn, "ScriptGroup", "配置组因当前项目失败/停止而终止");
                } else if let Ok(step) = group_runner.on_finished(true) {
                    let advance = advance_group_step(
                        step, group_runner, snapshot, raw_hub, capturer,
                        pool, frame_seq, dbg_seq, pace, cv_ocr,
                        trigger_runtime, active_pathing, next_task_id,
                        pathing_tx, active_script, script_tx, core, group_task_id,
                    ).await;
                    if let Err(error) = advance {
                        core.emit_log(LogLevel::Warn, "ScriptGroup", format!("推进配置组失败: {error}"));
                        group_runner.stop();
                        *group_task_id = None;
                        snapshot.script_group_progress = None;
                    }
                }
            } else {
                *finished_non_group_task_id = Some(task_id);
                if stopping {
                    *startup_cancelled = true;
                }
            }
            if !group_runner.is_running() {
                cv_ocr.clear_team_cache();
            }
            core.publish_snapshot(Arc::new(snapshot.clone()));
        }
    }
}
