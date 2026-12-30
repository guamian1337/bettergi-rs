#[allow(unused_imports)]
use super::*;

pub(super) fn to_control_salvage_report(
    report: &bgi_task::SalvagePreviewReport,
) -> bgi_control::SalvagePreviewReport {
    use bgi_control::{
        SalvagePreviewCandidate, SalvagePreviewPosition, SalvagePreviewReport,
        SalvagePreviewSkipStats, SalvagePreviewStopReason,
    };
    SalvagePreviewReport {
        candidates: report
            .candidates
            .iter()
            .map(|candidate| SalvagePreviewCandidate {
                id: candidate.id,
                position: SalvagePreviewPosition {
                    page: candidate.position.page,
                    slot: candidate.position.slot,
                    row: candidate.position.row,
                    column: candidate.position.column,
                    x: candidate.position.x,
                    y: candidate.position.y,
                    width: candidate.position.width,
                    height: candidate.position.height,
                },
                star: candidate.star,
                confidence: candidate.confidence,
            })
            .collect(),
        skipped: SalvagePreviewSkipStats {
            empty: report.skipped.empty,
            locked: report.skipped.locked,
            selected: report.skipped.selected,
            five_star: report.skipped.five_star,
            overlapping: report.skipped.overlapping,
        },
        pages_seen: report.pages_seen,
        interactions_used: report.interactions_used,
        no_progress: report.no_progress,
        selection_clicks: report.selection_clicks,
        salvage_clicks: report.salvage_clicks,
        confirmation_clicks: report.confirmation_clicks,
        stop_reason: report.stop_reason.map(|reason| match reason {
            bgi_task::SalvagePreviewStopReason::Complete => SalvagePreviewStopReason::Complete,
            bgi_task::SalvagePreviewStopReason::EmptyPage => SalvagePreviewStopReason::EmptyPage,
            bgi_task::SalvagePreviewStopReason::PageLimit => SalvagePreviewStopReason::PageLimit,
            bgi_task::SalvagePreviewStopReason::NoProgress => SalvagePreviewStopReason::NoProgress,
            bgi_task::SalvagePreviewStopReason::InteractionBudget => {
                SalvagePreviewStopReason::InteractionBudget
            }
            bgi_task::SalvagePreviewStopReason::Failed => SalvagePreviewStopReason::Failed,
            bgi_task::SalvagePreviewStopReason::Cancelled => SalvagePreviewStopReason::Cancelled,
        }),
        failure: report.failure.clone(),
        final_confirmation_authorized: false,
    }
}

pub(super) fn run_artifact_salvage_preview(
    host: &mut CorePathingHost,
) -> (TaskReport, bgi_control::SalvagePreviewReport) {
    use bgi_cv::artifact_salvage::ArtifactSalvageCardStatus;
    use bgi_task::{
        SalvageCardObservation, SalvagePreviewAction, SalvagePreviewConfig, SalvagePreviewFrame,
        SalvagePreviewStateMachine, SalvagePreviewStopReason,
    };
    let started = std::time::Instant::now();
    let mut state = SalvagePreviewStateMachine::new(SalvagePreviewConfig::default())
        .expect("default salvage preview configuration is valid");
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: SALVAGE_PREVIEW_TASK_NAME.into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 1,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "waiting_for_salvage_page".into(),
        elapsed_ms: 0,
    };
    loop {
        if host.is_cancelled() {
            state.cancel();
            break;
        }
        let step = match host.detect_artifact_salvage() {
            Ok(Some(step)) => step,
            Ok(None) => {
                host.sleep_ms(50);
                continue;
            }
            Err(error) => {
                state.fail_closed(error.clone());
                report.outcome = TaskOutcome::Failed;
                report.stage = "capture".into();
                report.failure = Some(error);
                break;
            }
        };
        let observation = step.observation;
        let frame_size = (observation.width, observation.height);
        let Some(grid) = observation.grid else {
            report.outcome = TaskOutcome::Failed;
            report.stage = "aspect_ratio".into();
            report.failure = Some("分解预览仅支持 16:9 帧".into());
            state.fail_closed(report.failure.clone().unwrap());
            break;
        };
        let frame = SalvagePreviewFrame {
            width: observation.width,
            height: observation.height,
            salvage_page_visible: observation.salvage_page_visible(),
            final_confirmation_visible: observation.black_confirm_button.is_some(),
            fingerprint: grid.fingerprint,
            scroll_center: grid.scroll_center,
            cards: grid
                .cells
                .iter()
                .map(|cell| {
                    let matched = step.icon_matches[cell.index as usize].as_ref();
                    SalvageCardObservation {
                        slot: cell.index as usize,
                        rect: bgi_task::SalvageCellRect {
                            x: cell.rect.x,
                            y: cell.rect.y,
                            width: cell.rect.width,
                            height: cell.rect.height,
                        },
                        star: matched.map(|matched| matched.quality_level),
                        confidence: matched.map_or(0.0, |matched| f64::from(matched.score)),
                        presence_confidence: cell.presence_confidence,
                        name: matched.map_or_else(String::new, |matched| matched.name.clone()),
                        visual_id: matched.map_or(0, |matched| matched.visual_id),
                        present: cell.present,
                        locked: cell.status == ArtifactSalvageCardStatus::Locked,
                        selected: cell.status == ArtifactSalvageCardStatus::Selected,
                    }
                })
                .collect(),
        };
        report.stage = "observing".into();
        match state.observe(frame) {
            Ok(Some(SalvagePreviewAction::Scroll(scroll))) => {
                report.runs_completed = u32::from(state.report().pages_seen);
                if let Err(error) =
                    host.scroll_artifact_salvage_preview(scroll.center, scroll.notches, frame_size)
                {
                    state.fail_closed(error.clone());
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "scroll_guard".into();
                    report.failure = Some(error);
                    break;
                }
                report.stage = "scrolling".into();
                host.sleep_ms(250);
            }
            Ok(None) if state.is_finished() => break,
            Ok(None) => {
                host.sleep_ms(50);
            }
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "fail_closed".into();
                report.failure = Some(match error {
                    bgi_task::SalvagePreviewError::LowConfidence { .. }
                    | bgi_task::SalvagePreviewError::UncertainPresence { .. } => {
                        format!("{error}；已停止，不会选择或分解任何卡片")
                    }
                    _ => error.to_string(),
                });
                break;
            }
        }
    }
    let preview = state.report();
    report.runs_completed = u32::from(preview.pages_seen);
    if report.failure.is_none() {
        match preview.stop_reason {
            Some(SalvagePreviewStopReason::Failed) => {
                report.outcome = TaskOutcome::Failed;
                report.failure = preview.failure.clone();
            }
            Some(SalvagePreviewStopReason::Cancelled) => {
                report.outcome = TaskOutcome::Cancelled;
                report.failure = preview.failure.clone();
            }
            Some(SalvagePreviewStopReason::NoProgress) => {
                report.outcome = TaskOutcome::Partial;
                report.stage = "no_progress".into();
            }
            Some(
                SalvagePreviewStopReason::PageLimit | SalvagePreviewStopReason::InteractionBudget,
            ) => {
                report.outcome = TaskOutcome::Partial;
                report.stage = "bounded_stop".into();
            }
            Some(SalvagePreviewStopReason::Complete | SalvagePreviewStopReason::EmptyPage) => {
                report.stage = "completed".into();
            }
            None => {
                report.outcome = TaskOutcome::Failed;
                report.failure = Some("分解预览异常结束".into());
            }
        }
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    let preview = to_control_salvage_report(preview);
    (report, preview)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_artifact_salvage_preview_task(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
) -> Result<(), String> {
    if active_pathing.is_some() || snapshot.task_state.is_task_active() {
        return Err("已有任务正在执行或停止".into());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    let task_id = allocate_task_id(next_task_id);
    let cancel = Arc::new(AtomicBool::new(false));
    let host_args = CorePathingHost {
        task_id,
        hwnd: win.hwnd,
        process_name: win.process_name.clone(),
        restore_focus_on_lost: snapshot.config.restore_focus_on_lost,
        mode: snapshot.config.capture_mode,
        cancel: cancel.clone(),
        capturer: capturer.clone(),
        pool: pool.clone(),
        latest_frame_hub: None,
        last_loading_hub_seq: 0,
        last_minimap_hub_seq: 0,
        last_camera_move_at: None,
        last_motion_hub_seq: 0,
        cv_ocr: cv_ocr.clone(),
        events_tx: pathing_tx.clone(),
        current_index: None,
        pauses: trigger_runtime.task_pauses(),
        held_keys: Default::default(),
        right_mouse_held: false,
        mining_limits: crate::mining_host::MiningActionLimits::from(&snapshot.config.task_limits),
        combat_vision: CombatVisionState::new(snapshot.config.enable_e_skill_classify),
        minimap_filter: Default::default(),
        fight_config_override: None,
    };
    snapshot.last_salvage_preview_report = None;
    trigger_runtime.set_auto_pick_config(None);
    let join = std::thread::Builder::new()
        .name(format!("bgi-salvage-preview-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let (result, preview) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_artifact_salvage_preview(&mut host)
            }))
            .unwrap_or_else(|_| {
                let mut state = bgi_task::SalvagePreviewStateMachine::new(Default::default())
                    .expect("default salvage preview configuration is valid");
                state.fail_closed("分解预览线程发生 panic".into());
                (
                    TaskReport {
                        task_id,
                        task_name: SALVAGE_PREVIEW_TASK_NAME.into(),
                        outcome: TaskOutcome::Failed,
                        runs_completed: 0,
                        runs_requested: 1,
                        current_index: None,
                        total_points: 1,
                        failure: Some("分解预览线程发生 panic".into()),
                        stage: "panic".into(),
                        elapsed_ms: 0,
                    },
                    to_control_salvage_report(state.report()),
                )
            });
            let _ = events_tx.send(PathingEvent::SalvagePreviewFinished {
                task_id,
                result: Ok(result),
                preview: Some(preview),
            });
        })
        .map_err(|e| format!("启动分解预览线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::SalvagePreview {
        task_id,
        task_name: SALVAGE_PREVIEW_TASK_NAME.into(),
    };
    core.emit_log(
        LogLevel::Info,
        "ArtifactSalvage",
        "分解预览已启动：仅观察与滚屏，不选择、不分解、不确认；请手动打开分解界面",
    );
    Ok(())
}
