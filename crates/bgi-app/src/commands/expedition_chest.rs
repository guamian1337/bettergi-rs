#[allow(unused_imports)]
use super::*;

pub(super) fn stop_chest_movement(host: &mut CorePathingHost) {
    for vk in [VK_W, VK_S] {
        if host.held_keys.contains(&vk) {
            host.key_up(vk);
        }
    }
}

pub(super) fn set_chest_movement(host: &mut CorePathingHost, forward: bool) {
    let (wanted, opposite) = if forward { (VK_W, VK_S) } else { (VK_S, VK_W) };
    if host.held_keys.contains(&opposite) {
        host.key_up(opposite);
    }
    if !host.held_keys.contains(&wanted) {
        host.key_down(wanted);
    }
}

pub(super) fn expedition_automation_target(
    observation: bgi_cv::expedition::ExpeditionObservation,
) -> Option<OneKeyExpeditionTarget> {
    let state = observation.state()?;
    let point = match state {
        bgi_task::ExpeditionPageState::CollectAvailable => observation.collect?,
        bgi_task::ExpeditionPageState::RedispatchAvailable => observation.redispatch?,
    };
    Some(OneKeyExpeditionTarget {
        state,
        x: point.x.round() as i32,
        y: point.y.round() as i32,
    })
}

pub(super) fn run_one_key_expedition(host: &mut CorePathingHost) -> TaskReport {
    let started = std::time::Instant::now();
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: ONE_KEY_EXPEDITION_TASK_NAME.into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 1,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "waiting_page".into(),
        elapsed_ms: 0,
    };
    let mut controller =
        OneKeyExpeditionController::new(OneKeyExpeditionConfig::default()).unwrap();
    let mut frame_size = (1920_u32, 1080_u32);
    let mut redispatched = false;
    host.focus_game_window();
    loop {
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            report.failure = Some("一键派遣已取消".into());
            break;
        }
        if !bgi_input::is_foreground_window(host.hwnd) {
            report.outcome = TaskOutcome::Failed;
            report.stage = "foreground".into();
            report.failure = Some("游戏窗口不在前台，已停止一键派遣".into());
            break;
        }
        let observation = match host.detect_expedition() {
            Ok(Some(observation)) => {
                frame_size = (observation.width, observation.height);
                Some(observation)
            }
            Ok(None) => None,
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "capture".into();
                report.failure = Some(error);
                break;
            }
        };
        let target = observation.and_then(expedition_automation_target);
        let action = controller.advance(target, frame_size, std::time::Instant::now());
        match action {
            OneKeyExpeditionAction::ClickCollect { x, y } => {
                if !host.click_client_guarded(x, y) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "collect_click".into();
                    report.failure = Some("点击全部领取时窗口失焦或点击失败".into());
                    break;
                }
                report.stage = "collect_settling".into();
                host.on_log(
                    LogLevel::Info,
                    "一键派遣：已点击全部领取，等待页面响应".into(),
                );
            }
            OneKeyExpeditionAction::ClickRedispatch { x, y } => {
                if !host.click_client_guarded(x, y) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "redispatch_click".into();
                    report.failure = Some("点击再次派遣时窗口失焦或点击失败".into());
                    break;
                }
                redispatched = true;
                report.stage = "verifying_redispatch".into();
                host.on_log(
                    LogLevel::Info,
                    "一键派遣：已点击再次派遣，等待图标消失".into(),
                );
            }
            OneKeyExpeditionAction::PressEscape => {
                host.key_tap(0x1b, 80);
                report.stage = "exiting".into();
            }
            OneKeyExpeditionAction::Wait => {}
            OneKeyExpeditionAction::Succeeded => {
                report.outcome = TaskOutcome::Success;
                report.runs_completed = u32::from(redispatched);
                report.stage = "completed".into();
                report.failure = None;
                host.on_log(
                    LogLevel::Info,
                    "一键派遣：再次派遣图标已消失，已发送 ESC 退出派遣页".into(),
                );
                break;
            }
            OneKeyExpeditionAction::Failed(reason) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "one_key_expedition".into();
                report.failure = Some(reason.into());
                break;
            }
        }
        host.sleep_ms(ONE_KEY_EXPEDITION_TICK.as_millis() as u64);
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_one_key_expedition_task(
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
    OneKeyExpeditionConfig::default()
        .validate()
        .map_err(|error| error.to_string())?;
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
        latest_frame_hub: crate::pathing_host::live_frame_hub(),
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
    trigger_runtime.set_auto_pick_config(None);
    let join = std::thread::Builder::new()
        .name(format!("bgi-expedition-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_one_key_expedition(&mut host)
            }))
            .unwrap_or_else(|_| TaskReport {
                task_id,
                task_name: ONE_KEY_EXPEDITION_TASK_NAME.into(),
                outcome: TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested: 1,
                current_index: None,
                total_points: 1,
                failure: Some("一键派遣线程发生 panic".into()),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动一键派遣线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::OneKeyExpedition {
        task_id,
        task_name: ONE_KEY_EXPEDITION_TASK_NAME.into(),
    };
    core.emit_log(
        LogLevel::Info,
        "Expedition",
        "一键派遣已启动：最多领取一次、再次派遣一次；未知或歧义页面不点击，失焦立即停止"
            .to_string(),
    );
    Ok(())
}

pub(super) fn run_open_current_chest(
    host: &mut CorePathingHost,
    task_config: AutoOpenChestConfig,
) -> TaskReport {
    let started = std::time::Instant::now();
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: OPEN_CHEST_TASK_NAME.into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 1,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "approaching".into(),
        elapsed_ms: 0,
    };
    let mut controller = AutoOpenChestController::new(task_config);
    let mut frame_size = (1920_u32, 1080_u32);
    host.focus_game_window();
    loop {
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            report.failure = Some("自动开箱已取消".into());
            break;
        }
        if !bgi_input::is_foreground_window(host.hwnd) {
            report.outcome = TaskOutcome::Failed;
            report.stage = "foreground".into();
            report.failure = Some("游戏窗口不在前台，已停止自动开箱".into());
            break;
        }

        let (chest, interact, gameplay) = match host.detect_chest() {
            Ok(Some((observation, gameplay))) => {
                frame_size = (observation.width, observation.height);
                (observation.chest, observation.interact, gameplay)
            }
            Ok(None) => (None, false, true),
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "capture".into();
                report.failure = Some(error);
                break;
            }
        };
        if !gameplay {
            report.outcome = TaskOutcome::Failed;
            report.stage = "gameplay".into();
            report.failure = Some("检测到菜单、对话或非游戏画面，已停止自动开箱".into());
            break;
        }

        let action = controller.advance(chest, interact, frame_size, std::time::Instant::now());
        match action {
            AutoOpenChestAction::MoveForward => set_chest_movement(host, true),
            AutoOpenChestAction::MoveBackward => set_chest_movement(host, false),
            AutoOpenChestAction::Turn(dx) => host.mouse_move_rel(dx, 0),
            AutoOpenChestAction::Interact => {
                stop_chest_movement(host);
                host.key_tap(VK_F, 80);
                report.stage = "verifying".into();
            }
            AutoOpenChestAction::Wait => {}
            AutoOpenChestAction::Stop => {
                stop_chest_movement(host);
                report.stage = "approaching".into();
            }
            AutoOpenChestAction::Succeeded => {
                report.outcome = TaskOutcome::Success;
                report.runs_completed = 1;
                report.stage = "completed".into();
                host.on_log(
                    LogLevel::Info,
                    "自动开箱：已确认当前宝箱消失，本次成功开启 1 个箱子".into(),
                );
                break;
            }
            AutoOpenChestAction::Failed(reason) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "auto_open_chest".into();
                report.failure = Some(reason.into());
                break;
            }
        }
        host.sleep_ms(AUTO_OPEN_CHEST_TICK.as_millis() as u64);
    }
    stop_chest_movement(host);
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}


pub(super) fn start_open_current_chest_task(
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
    let task_config = open_chest_task_config(&snapshot.config.task_limits);
    task_config.validate().map_err(|error| error.to_string())?;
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
        latest_frame_hub: crate::pathing_host::live_frame_hub(),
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
    trigger_runtime.set_auto_pick_config(None);
    let join = std::thread::Builder::new()
        .name(format!("bgi-open-chest-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_open_current_chest(&mut host, task_config)
            }))
            .unwrap_or_else(|_| TaskReport {
                task_id,
                task_name: OPEN_CHEST_TASK_NAME.into(),
                outcome: TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested: 1,
                current_index: None,
                total_points: 1,
                failure: Some("自动开箱线程发生 panic".into()),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动自动开箱线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::OpeningChest {
        task_id,
        task_name: OPEN_CHEST_TASK_NAME.into(),
    };
    core.emit_log(
        LogLevel::Info,
        "OpenChest",
        format!(
            "自动开箱当前目标已启动：仅处理当前视野单个箱子，{} 秒超时，失焦或菜单立即停止",
            task_config.total_timeout_ms / 1000
        ),
    );
    Ok(())
}

pub(super) const FISHING_TASK_NAME: &str = "自动钓鱼";
