#[allow(unused_imports)]
use super::*;

pub(super) fn start_basic_pathing_task(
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
        return Err("已有正在执行或正在停止的寻路任务".to_string());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先在「抓图预览」中选择目标游戏窗口".to_string());
    };
    let Some(file) = snapshot.active_path_file.clone() else {
        return Err("尚未选择路径文件".to_string());
    };
    let (summary, task) = bgi_pathing::load_path_file(&file).map_err(|e| e.to_string())?;
    let total_points = task.positions.len();
    let task_name = summary.name.clone();

    core.emit_log(
        LogLevel::Info,
        "Pathing",
        format!(
            "启动基础寻路「{}」：共 {} 个点位，基础可执行 {} 个，跳过复杂动作 [{}]",
            summary.name,
            summary.waypoint_count,
            summary.supported_count,
            if summary.skipped_actions.is_empty() {
                "无".to_string()
            } else {
                summary.skipped_actions.join(", ")
            }
        ),
    );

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

    let worker_name = task_name.clone();
    let auto_pick_config = if snapshot.config.pathing_auto_pick {
        match load_auto_pick_config_with_options(&snapshot.config) {
            Ok(config) => Some(config),
            Err(error) => {
                core.emit_log(
                    LogLevel::Warn,
                    "AutoPick",
                    format!("自动拾取已停用: {error}"),
                );
                None
            }
        }
    } else {
        None
    };
    trigger_runtime.set_auto_pick_vk(auto_pick_key_vk(&snapshot.config.auto_pick_key));
    let trigger_leases =
        trigger_runtime.create_pathing_trigger_leases(&task.config, auto_pick_config.is_some())?;
    let realtime_auto_pick = trigger_leases
        .iter()
        .any(|lease| lease.name() == "AutoPick");
    trigger_runtime.set_auto_pick_config(auto_pick_config.clone());
    let policy = LoopPolicy {
        runs: snapshot.config.pathing_runs,
        delay: Duration::from_millis(snapshot.config.pathing_loop_delay_ms),
        wait_for_loading: snapshot.config.pathing_wait_for_loading,
        auto_pick: snapshot.config.pathing_auto_pick && !realtime_auto_pick,
        auto_pick_config,
        ..Default::default()
    };
    let runs_requested = policy.runs;
    let join = std::thread::Builder::new()
        .name(format!("bgi-pathing-exec-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                LoopRunner::run(&mut host, task_id, &worker_name, &task, policy)
            }))
            .unwrap_or_else(|_| bgi_control::TaskReport {
                task_id,
                task_name: worker_name.clone(),
                outcome: bgi_control::TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested,
                current_index: None,
                total_points: task.positions.len(),
                failure: Some("寻路线程发生 panic".to_string()),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            drop(trigger_leases);
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(res),
            });
        })
        .map_err(|e| format!("启动寻路线程失败: {e}"))?;

    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::Pathing {
        task_id,
        task_name: task_name.clone(),
        current_index: 1,
        total_points,
    };
    Ok(())
}

pub(super) fn auto_cook_task_config(snapshot: &UiSnapshot) -> AutoCookTaskConfig {
    AutoCookTaskConfig {
        check_interval_ms: snapshot.config.auto_cook_interval_ms,
        stop_on_recover: snapshot.config.auto_cook_stop_on_recover,
        total_timeout_ms: snapshot.config.auto_cook_timeout_ms,
    }
}

pub(super) fn reward_claim_task_config(limits: &TaskLimitsConfig) -> RewardClaimConfig {
    RewardClaimConfig {
        max_clicks: limits.reward_claim_max_clicks,
        total_timeout_ms: limits.reward_claim_timeout_ms,
    }
}

pub(super) fn open_chest_task_config(limits: &TaskLimitsConfig) -> AutoOpenChestConfig {
    AutoOpenChestConfig {
        total_timeout_ms: limits.auto_open_chest_timeout_ms,
        target_lost_timeout_ms: limits.auto_open_chest_target_lost_timeout_ms,
        verify_timeout_ms: limits.auto_open_chest_verify_timeout_ms,
    }
}

pub(super) fn auto_wood_task_config(limits: &TaskLimitsConfig) -> AutoWoodConfig {
    AutoWoodConfig {
        total_timeout_ms: limits.auto_wood_total_timeout_ms,
        gain_timeout_ms: limits.auto_wood_gain_timeout_ms,
        login_timeout_ms: limits.auto_wood_login_timeout_ms,
        menu_timeout_ms: limits.auto_wood_menu_timeout_ms,
        logout_confirm_timeout_ms: limits.auto_wood_logout_confirm_timeout_ms,
        empty_ocr_limit: limits.auto_wood_empty_ocr_limit,
    }
}

pub(super) fn run_auto_cook(host: &mut CorePathingHost, task_config: AutoCookTaskConfig) -> TaskReport {
    let started = std::time::Instant::now();
    let check_interval = task_config
        .check_interval()
        .unwrap_or(Duration::from_millis(10));
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: "自动烹饪".into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 0,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "waiting_for_cooking".into(),
        elapsed_ms: 0,
    };
    let mut detector = CookingBarDetector::default();
    loop {
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            break;
        }
        if task_config.timed_out(started, std::time::Instant::now()) {
            report.outcome = TaskOutcome::Failed;
            report.stage = "timeout".into();
            report.failure = Some(format!(
                "自动烹饪超过 {} 秒，已停止；不会继续点击或按键",
                task_config.total_timeout_ms / 1000
            ));
            break;
        }
        let observation = match host.capture_cooking_bar() {
            Ok(Some(observation)) => observation,
            Ok(None) => {
                detector.reset();
                host.sleep_ms(check_interval.as_millis() as u64);
                continue;
            }
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "capture".into();
                report.failure = Some(error);
                break;
            }
        };
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            break;
        }
        if task_config.timed_out(started, std::time::Instant::now()) {
            report.outcome = TaskOutcome::Failed;
            report.stage = "timeout".into();
            report.failure = Some(format!(
                "自动烹饪超过 {} 秒，已停止；不会继续点击或按键",
                task_config.total_timeout_ms / 1000
            ));
            break;
        }
        if !observation.page_visible {
            detector.reset();
            host.sleep_ms(check_interval.as_millis() as u64);
            continue;
        }
        if observation.recover_visible {
            detector.reset();
            if task_config.stop_on_recover {
                report.stage = "completed".into();
                host.on_log(
                    LogLevel::Info,
                    "自动烹饪：检测到再次烹饪按钮，任务结束".into(),
                );
                break;
            }
            host.sleep_ms(check_interval.as_millis() as u64);
            continue;
        }
        if let Some((x, y)) = observation.white_confirm {
            host.mouse_left_click_client(x, y);
            detector.reset();
            host.on_log(LogLevel::Info, "自动烹饪：已点击白色确认按钮".into());
            host.sleep_ms(400.max(check_interval.as_millis() as u64));
            continue;
        }
        let config = match CookingBarConfig::default().scaled(observation.scale) {
            Ok(config) => config,
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "configuration".into();
                report.failure = Some(error.into());
                break;
            }
        };
        let event = detector.observe(observation.color_count, true, &config);
        if let CookingBarEvent::CompletionTriggered { peak, current } = event {
            host.key_tap(0x20, 80);
            report.runs_completed = report.runs_completed.saturating_add(1);
            host.on_log(
                LogLevel::Info,
                format!("自动烹饪完成: 峰值 {peak}，当前 {current}"),
            );
        }
        host.sleep_ms(check_interval.as_millis() as u64);
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_auto_cook_task(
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
    let task_config = auto_cook_task_config(snapshot);
    task_config.validate().map_err(|error| error.to_string())?;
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
    cv_ocr.reset_cooking_ui_cache();
    let join = std::thread::Builder::new()
        .name(format!("bgi-cooking-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_auto_cook(&mut host, task_config)
            }))
            .unwrap_or_else(|_| TaskReport {
                task_id,
                task_name: "自动烹饪".into(),
                outcome: TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested: 0,
                current_index: None,
                total_points: 1,
                failure: Some("自动烹饪线程发生 panic".into()),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动自动烹饪线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::Cooking {
        task_id,
        task_name: "自动烹饪".into(),
    };
    core.emit_log(
        LogLevel::Info,
        "Cooking",
        "自动烹饪已启动，请先在游戏内开始烹饪",
    );
    Ok(())
}

pub(super) fn run_reward_claim(
    host: &mut CorePathingHost,
    task_config: RewardClaimConfig,
    mode: RewardClaimMode,
) -> TaskReport {
    let started = std::time::Instant::now();
    let task_name = mode.label();
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: task_name.into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 1,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "scanning".into(),
        elapsed_ms: 0,
    };
    let mut controller = RewardClaimController::try_new_with_mode(task_config, mode)
        .expect("validated reward config");
    let total_timeout = Duration::from_millis(task_config.total_timeout_ms);
    host.focus_game_window();
    loop {
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            break;
        }
        if started.elapsed() >= total_timeout {
            report.outcome = TaskOutcome::Failed;
            report.stage = "timeout".into();
            report.failure = Some(format!(
                "{task_name}超过 {} 秒，已停止；不会继续点击或按 ESC",
                task_config.total_timeout_ms / 1000
            ));
            break;
        }
        let now = std::time::Instant::now();
        if let Some(wait_ms) = controller.wait_ms(now) {
            host.sleep_ms(wait_ms);
            continue;
        }
        let (candidates, continue_tip) = match host.detect_rewards() {
            Ok(Some(observation)) => observation,
            Ok(None) => {
                host.sleep_ms(30);
                continue;
            }
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "capture".into();
                report.failure = Some(error);
                break;
            }
        };
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            break;
        }
        if started.elapsed() >= total_timeout {
            report.outcome = TaskOutcome::Failed;
            report.stage = "timeout".into();
            report.failure = Some(format!(
                "{task_name}超过 {} 秒，已停止；不会继续点击或按 ESC",
                task_config.total_timeout_ms / 1000
            ));
            break;
        }
        match controller.advance_since(
            &candidates,
            continue_tip,
            std::time::Instant::now(),
            started,
        ) {
            RewardClaimAction::Finished => {
                if task_config.timed_out(started, std::time::Instant::now()) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "timeout".into();
                    report.failure = Some(format!(
                        "{task_name}超过 {} 秒，已停止；不会继续点击或按 ESC",
                        task_config.total_timeout_ms / 1000
                    ));
                }
                break;
            }
            RewardClaimAction::Wait => {}
            RewardClaimAction::Click(candidate) => {
                if !bgi_input::is_foreground_window(host.hwnd) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "foreground".into();
                    report.failure = Some(format!("游戏窗口不在前台，已停止{task_name}"));
                    break;
                }
                host.mouse_left_click_client(candidate.center.0, candidate.center.1);
                let name = match candidate.kind {
                    RewardKind::ClaimText => "领取",
                    RewardKind::ClaimGift => "礼物领取",
                };
                report.runs_completed = controller.clicked_count() as u32;
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "{task_name}：点击{name}图标 ({}/{})",
                        report.runs_completed, task_config.max_clicks
                    ),
                );
            }
            RewardClaimAction::PressEscape => {
                if !bgi_input::is_foreground_window(host.hwnd) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "foreground".into();
                    report.failure = Some(format!("游戏窗口不在前台，已停止{task_name}"));
                    break;
                }
                host.key_tap(0x1B, 60);
                host.on_log(
                    LogLevel::Info,
                    format!("{task_name}：检测到点击空白继续提示，已按 ESC"),
                );
            }
        }
    }
    if report.outcome == TaskOutcome::Success {
        match controller.finish_reason() {
            Some(RewardClaimFinish::ClickLimit) => {
                report.stage = "click_limit".into();
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "{task_name}：已达到单次 {} 次点击上限，请检查当前页面",
                        task_config.max_clicks
                    ),
                );
            }
            Some(RewardClaimFinish::Timeout) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = "timeout".into();
                report.failure = Some(format!(
                    "{task_name}超过 {} 秒，已停止；不会继续点击或按 ESC",
                    task_config.total_timeout_ms / 1000
                ));
            }
            Some(RewardClaimFinish::EmptyPage | RewardClaimFinish::EmptyScans) | None => {
                report.stage = "completed".into();
            }
        }
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_reward_claim_task(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
    mode: RewardClaimMode,
) -> Result<(), String> {
    if active_pathing.is_some() || snapshot.task_state.is_task_active() {
        return Err("已有任务正在执行或停止".into());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    let task_config = reward_claim_task_config(&snapshot.config.task_limits);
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
        .name(format!("bgi-claim-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_reward_claim(&mut host, task_config, mode)
            }))
            .unwrap_or_else(|_| TaskReport {
                task_id,
                task_name: mode.label().into(),
                outcome: TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested: 1,
                current_index: None,
                total_points: 1,
                failure: Some(format!("{}线程发生 panic", mode.label())),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动{}线程失败: {e}", mode.label()))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::ClaimingRewards {
        task_id,
        task_name: mode.label().into(),
    };
    core.emit_log(
        LogLevel::Info,
        "RewardClaim",
        format!("{}已启动，将点击当前页面上的领取图标", mode.label()),
    );
    Ok(())
}

pub(super) const AUTO_WOOD_TASK_NAME: &str = "自动砍树（王树瑞佑）";
pub(super) const OPEN_CHEST_TASK_NAME: &str = "自动开箱当前目标";
pub(super) const ONE_KEY_EXPEDITION_TASK_NAME: &str = "一键派遣";
pub(super) const VK_W: u16 = 0x57;
pub(super) const VK_S: u16 = 0x53;
pub(super) const VK_F: u16 = 0x46;

