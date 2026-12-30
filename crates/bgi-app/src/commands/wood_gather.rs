#[allow(unused_imports)]
use super::*;

pub(super) fn wood_ocr_text(hits: &[bgi_pathing::OcrHit]) -> String {
    let mut ordered: Vec<&bgi_pathing::OcrHit> = hits.iter().collect();
    ordered.sort_by_key(|hit| (hit.center_y, hit.center_x));
    ordered
        .into_iter()
        .map(|hit| hit.text.trim())
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn wood_ocr_roi(width: u32, height: u32) -> (f32, f32, f32, f32) {
    // C# AutoWood uses s=min(cw/1920,1), rect(100s,450s,300s,250s).
    let scale = (f64::from(width) / 1920.0).clamp(0.0, 1.0);
    let x0 = 100.0 * scale;
    let y0 = 450.0 * scale;
    let x1 = (x0 + 300.0 * scale).min(f64::from(width));
    let y1 = (y0 + 250.0 * scale).min(f64::from(height));
    (
        (x0 / f64::from(width.max(1))) as f32,
        (y0 / f64::from(height.max(1))) as f32,
        (x1 / f64::from(width.max(1))) as f32,
        (y1 / f64::from(height.max(1))) as f32,
    )
}

pub(super) fn run_auto_wood(
    host: &mut CorePathingHost,
    verify_gain: bool,
    task_config: AutoWoodConfig,
) -> TaskReport {
    let started = std::time::Instant::now();
    let mut report = TaskReport {
        task_id: host.task_id,
        task_name: AUTO_WOOD_TASK_NAME.into(),
        outcome: TaskOutcome::Success,
        runs_completed: 0,
        runs_requested: 1,
        current_index: None,
        total_points: 1,
        failure: None,
        stage: "focusing".into(),
        elapsed_ms: 0,
    };
    let mut controller = AutoWoodController::new_with_config(verify_gain, task_config);
    let mut next_ocr_at = std::time::Instant::now();
    let mut last_stage = "";
    host.focus_game_window();
    loop {
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            report.failure = Some("自动砍树已取消".into());
            break;
        }
        if !bgi_input::is_foreground_window(host.hwnd) {
            report.outcome = TaskOutcome::Failed;
            report.stage = "foreground".into();
            report.failure = Some("游戏窗口不在前台，已停止自动砍树".into());
            break;
        }

        let stage_before = controller.stage();
        let (mut recognized, mut gameplay, frame_size) = match host.detect_auto_wood() {
            Ok(Some((recognized, gameplay))) => {
                (recognized, gameplay, (recognized.width, recognized.height))
            }
            Ok(None) => {
                host.sleep_ms(AUTO_WOOD_TICK.as_millis() as u64);
                continue;
            }
            Err(error) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = stage_before.into();
                report.failure = Some(error);
                break;
            }
        };
        let mut observation = AutoWoodTaskObservation {
            gadget: recognized.gadget,
            menu: recognized.menu,
            confirm: recognized.confirm,
            enter_game: recognized.enter_game,
            gameplay,
            ocr: None,
        };
        let now = std::time::Instant::now();
        if verify_gain
            && matches!(stage_before, "verify_gain" | "finish_used")
            && now >= next_ocr_at
        {
            let (x0, y0, x1, y1) = wood_ocr_roi(frame_size.0, frame_size.1);
            match host.capture_ocr_roi(x0, y0, x1, y1) {
                Ok(hits) => {
                    let text = wood_ocr_text(&hits);
                    observation.ocr = Some(AutoWoodOcrSample {
                        quantity: parse_wood_gain(&text),
                        text,
                    });
                    next_ocr_at = std::time::Instant::now() + Duration::from_millis(500);
                }
                Err(error) => {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "ocr".into();
                    report.failure = Some(format!("木材收益 OCR 失败: {error}"));
                    break;
                }
            }
            // OCR can be slow: never act on the pre-OCR foreground state.
            if host.is_cancelled() {
                report.outcome = TaskOutcome::Cancelled;
                report.stage = "cancelled".into();
                report.failure = Some("自动砍树已取消".into());
                break;
            }
            if !bgi_input::is_foreground_window(host.hwnd) {
                report.outcome = TaskOutcome::Failed;
                report.stage = "foreground".into();
                report.failure = Some("OCR 期间游戏窗口失焦，已停止自动砍树".into());
                break;
            }
        }

        if observation.ocr.is_some() {
            // Refresh recognition after OCR so no click uses a pre-OCR frame.
            match host.detect_auto_wood() {
                Ok(Some((fresh, fresh_gameplay))) => {
                    recognized = fresh;
                    gameplay = fresh_gameplay;
                    observation.gadget = recognized.gadget;
                    observation.menu = recognized.menu;
                    observation.confirm = recognized.confirm;
                    observation.enter_game = recognized.enter_game;
                    observation.gameplay = gameplay;
                }
                Ok(None) => {
                    host.sleep_ms(AUTO_WOOD_TICK.as_millis() as u64);
                    continue;
                }
                Err(error) => {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "capture_after_ocr".into();
                    report.failure = Some(error);
                    break;
                }
            }
        }
        let action = controller.advance(observation, std::time::Instant::now());
        if host.is_cancelled() {
            report.outcome = TaskOutcome::Cancelled;
            report.stage = "cancelled".into();
            report.failure = Some("自动砍树已取消".into());
            break;
        }
        let stage = controller.stage();
        if stage != last_stage {
            host.on_log(
                LogLevel::Info,
                format!("自动砍树阶段: {stage} (验证收益={verify_gain})"),
            );
            last_stage = stage;
        }
        report.stage = stage.into();
        match action {
            AutoWoodAction::UseGadget => {
                if !gameplay
                    || recognized.gadget.is_none()
                    || recognized.menu.is_some()
                    || !bgi_input::is_foreground_window(host.hwnd)
                {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "gameplay".into();
                    report.failure = Some("按 Z 前游戏画面或前台状态已变化".into());
                    break;
                }
                host.key_tap(0x5A, 80);
            }
            AutoWoodAction::OpenMenu => {
                if !gameplay
                    || recognized.menu.is_some()
                    || !bgi_input::is_foreground_window(host.hwnd)
                {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "gameplay".into();
                    report.failure = Some("按 ESC 前游戏画面或前台状态已变化".into());
                    break;
                }
                host.key_tap(0x1B, 80);
            }
            AutoWoodAction::ConfirmLogout((x, y)) => {
                // The state machine only emits this action when this frame has BOTH menu and exit icon.
                if recognized.menu.is_none()
                    || recognized.confirm.is_none()
                    || !bgi_input::is_foreground_window(host.hwnd)
                {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "logout_guard".into();
                    report.failure = Some("退出前未同时确认背包菜单和退出按钮或窗口已失焦".into());
                    break;
                }
                if !host.click_client_guarded(x, y) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "foreground".into();
                    report.failure = Some("移动至退出按钮后窗口失焦，未点击".into());
                    break;
                }
            }
            AutoWoodAction::Confirm((x, y)) => {
                if gameplay
                    || recognized.menu.is_some()
                    || recognized.confirm.is_none()
                    || !bgi_input::is_foreground_window(host.hwnd)
                {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "logout_confirm_guard".into();
                    report.failure = Some("确认退出前未确认退出弹窗且已离开游戏画面".into());
                    break;
                }
                if !host.click_client_guarded(x, y) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "foreground".into();
                    report.failure = Some("移动至退出确认按钮后窗口失焦，未点击".into());
                    break;
                }
            }
            AutoWoodAction::EnterGame((x, y)) => {
                if gameplay
                    || recognized.menu.is_some()
                    || recognized.enter_game.is_none()
                    || !bgi_input::is_foreground_window(host.hwnd)
                {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "enter_game_guard".into();
                    report.failure = Some("进入游戏前未确认登录界面和进入按钮或窗口已失焦".into());
                    break;
                }
                if !host.click_client_guarded(x, y) {
                    report.outcome = TaskOutcome::Failed;
                    report.stage = "foreground".into();
                    report.failure = Some("移动至进入游戏按钮后窗口失焦，未点击".into());
                    break;
                }
            }
            AutoWoodAction::FinishUsed => {
                report.runs_completed = controller.wood_gain();
                host.on_log(
                    LogLevel::Info,
                    format!("自动砍树已验证木材收益，累计 {} 个", controller.wood_gain()),
                );
            }
            AutoWoodAction::Wait | AutoWoodAction::WaitLogin => {}
            AutoWoodAction::Succeeded => {
                if report.outcome != TaskOutcome::Success {
                    break;
                }
                report.runs_completed = controller.wood_gain();
                report.stage = "completed".into();
                report.failure = None;
                host.on_log(
                    LogLevel::Info,
                    if verify_gain {
                        format!(
                            "自动砍树完成：验证木材 {} 个，已重新进入游戏",
                            controller.wood_gain()
                        )
                    } else {
                        "自动砍树完成：未验证收益，未执行退出或重登".into()
                    },
                );
                break;
            }
            AutoWoodAction::Failed(reason) => {
                report.outcome = TaskOutcome::Failed;
                report.stage = stage_before.into();
                report.failure = Some(reason.into());
                break;
            }
        }
        host.sleep_ms(AUTO_WOOD_TICK.as_millis() as u64);
    }
    // Every failing exit path keeps the frame that triggered it; the log line and the
    // task error both point at the dump so a post-mortem needs no second run.
    if matches!(report.outcome, TaskOutcome::Failed) {
        let reason = report
            .failure
            .clone()
            .unwrap_or_else(|| "自动砍树失败".into());
        match host.save_failure_frame("auto_wood_failed") {
            Ok(Some(path)) => {
                report.failure = Some(format!("{reason}（截图: {}）", path.display()));
            }
            Ok(None) => {}
            Err(error) => host.on_log(LogLevel::Warn, format!("自动砍树失败截图保存失败: {error}")),
        }
    }
    report.elapsed_ms = started.elapsed().as_millis() as u64;
    report
}

#[allow(clippy::too_many_arguments)]
pub(super) fn start_auto_wood_task(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
    verify_gain: bool,
) -> Result<(), String> {
    if active_pathing.is_some() || snapshot.task_state.is_task_active() {
        return Err("已有任务正在执行或停止".into());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    let task_config = auto_wood_task_config(&snapshot.config.task_limits);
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
        .name(format!("bgi-auto-wood-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                run_auto_wood(&mut host, verify_gain, task_config)
            }))
            .unwrap_or_else(|_| TaskReport {
                task_id,
                task_name: AUTO_WOOD_TASK_NAME.into(),
                outcome: TaskOutcome::Failed,
                runs_completed: 0,
                runs_requested: 1,
                current_index: None,
                total_points: 1,
                failure: Some("自动砍树线程发生 panic".into()),
                stage: "panic".into(),
                elapsed_ms: 0,
            });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动自动砍树线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::new(task_id, cancel, join));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::AutoWood {
        task_id,
        task_name: AUTO_WOOD_TASK_NAME.into(),
    };
    core.emit_log(
        LogLevel::Info,
        "AutoWood",
        format!(
            "自动砍树已启动：固定 1 轮，总超时 {} 秒，验证收益={verify_gain}；失焦或意外菜单立即停止",
            task_config.total_timeout_ms / 1000
        ),
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]

pub(super) fn start_fishing_task(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
    dry_run: bool,
) -> Result<(), String> {
    if active_pathing.is_some() || snapshot.task_state.is_task_active() {
        return Err("已有任务正在执行或停止".into());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    snapshot.config.task_limits.validate()?;
    let task_config = FishingConfig {
        total_timeout_ms: snapshot.config.task_limits.fishing_total_timeout_ms,
    };
    task_config.validate().map_err(|error| error.to_string())?;
    let task_id = allocate_task_id(next_task_id);
    let cancel = Arc::new(AtomicBool::new(false));
    let host_args = FishingHost {
        task_id,
        hwnd: win.hwnd,
        mode: snapshot.config.capture_mode,
        cancel: cancel.clone(),
        capturer: capturer.clone(),
        pool: pool.clone(),
        cv_ocr: cv_ocr.clone(),
        events_tx: pathing_tx.clone(),
        pauses: trigger_runtime.task_pauses(),
    };
    trigger_runtime.set_auto_pick_config(None);
    let join = std::thread::Builder::new()
        .name(format!("bgi-fishing-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                host.run_fishing_attempt(dry_run, task_config)
            }))
            .unwrap_or_else(|_| {
                Ok(TaskReport {
                    task_id,
                    task_name: FISHING_TASK_NAME.into(),
                    outcome: TaskOutcome::Failed,
                    runs_completed: 0,
                    runs_requested: 1,
                    current_index: None,
                    total_points: 1,
                    failure: Some("自动钓鱼线程发生 panic".into()),
                    stage: "panic".into(),
                    elapsed_ms: 0,
                })
            })
            .unwrap_or_else(|error| TaskReport {
                task_id,
                task_name: FISHING_TASK_NAME.into(),
                outcome: TaskOutcome::Cancelled,
                runs_completed: 0,
                runs_requested: 1,
                current_index: None,
                total_points: 1,
                failure: Some(error),
                stage: "cancelled".into(),
                elapsed_ms: 0,
            });
            if !dry_run {
                bgi_input::release_all_keys();
            }
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(result),
            });
        })
        .map_err(|e| format!("启动自动钓鱼线程失败: {e}"))?;
    *active_pathing = Some(ActiveTask::with_input_policy(
        task_id, cancel, join, !dry_run,
    ));
    trigger_runtime.set_task_mode(true);
    snapshot.config.fishing_dry_run = dry_run;
    snapshot.task_state = TaskState::Fishing {
        task_id,
        task_name: if dry_run {
            format!("{FISHING_TASK_NAME}（预演）")
        } else {
            FISHING_TASK_NAME.into()
        },
    };
    core.emit_log(
        LogLevel::Info,
        "Fishing",
        format!(
            "{}已启动：仅处理手动入竿后的单次尝试，总超时 {} 秒",
            if dry_run {
                "自动钓鱼预演"
            } else {
                "自动钓鱼"
            },
            task_config.total_timeout_ms / 1000
        ),
    );
    Ok(())
}

/// 启动自动采矿（莉奈娅）。识别与瞄准在 `mining_host` 内闭环，这里只做接线与状态发布。
#[allow(clippy::too_many_arguments)]
pub(super) fn start_mining_task(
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
    ensure_task_inactive(snapshot)?;
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    snapshot.config.task_limits.validate()?;
    let limits = &snapshot.config.task_limits;
    let config = MiningRunConfig {
        mine_count: bgi_task::DEFAULT_MINE_COUNT,
        scan_rounds: bgi_task::DEFAULT_SCAN_ROUNDS,
        max_shots: u32::from(limits.mining_max_shots),
        total_timeout_ms: limits.mining_total_timeout_ms,
    };
    config.validate()?;

    let task_id = allocate_task_id(next_task_id);
    let cancel = Arc::new(AtomicBool::new(false));
    let host = MiningHost {
        task_id,
        hwnd: win.hwnd,
        mode: snapshot.config.capture_mode,
        cancel: cancel.clone(),
        capturer: capturer.clone(),
        pool: pool.clone(),
        cv_ocr: cv_ocr.clone(),
        events_tx: pathing_tx.clone(),
        pauses: trigger_runtime.task_pauses(),
    };
    trigger_runtime.set_auto_pick_config(None);
    let join = std::thread::Builder::new()
        .name(format!("bgi-mining-{task_id}"))
        .spawn(move || {
            let mut host = host;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let report =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| host.run_mining(config)))
                    .unwrap_or_else(|_| {
                        Ok(TaskReport {
                            task_id,
                            task_name: MINING_TASK_NAME.into(),
                            outcome: TaskOutcome::Failed,
                            runs_completed: 0,
                            runs_requested: config.mine_count,
                            current_index: None,
                            total_points: config.mine_count as usize,
                            failure: Some("自动采矿线程发生 panic".into()),
                            stage: "panic".into(),
                            elapsed_ms: 0,
                        })
                    })
                    .unwrap_or_else(|error| TaskReport {
                        task_id,
                        task_name: MINING_TASK_NAME.into(),
                        outcome: TaskOutcome::Cancelled,
                        runs_completed: 0,
                        runs_requested: config.mine_count,
                        current_index: None,
                        total_points: config.mine_count as usize,
                        failure: Some(error),
                        stage: "cancelled".into(),
                        elapsed_ms: 0,
                    });
            bgi_input::release_all_keys();
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(report),
            });
        })
        .map_err(|e| format!("启动自动采矿线程失败: {e}"))?;

    *active_pathing = Some(ActiveTask::with_input_policy(task_id, cancel, join, true));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::Mining {
        task_id,
        task_name: MINING_TASK_NAME.into(),
    };
    core.emit_log(
        LogLevel::Info,
        "Mining",
        format!(
            "自动采矿已启动：挖矿 {} 次、射击上限 {} 次、总超时 {} 秒。\
             需要队伍中当前是莉奈娅并处在可瞄准状态；急停或切走窗口会立刻让步并松手。",
            config.mine_count,
            config.max_shots,
            config.total_timeout_ms / 1000
        ),
    );
    Ok(())
}

pub(super) const AUTO_FIGHT_TASK_NAME: &str = "自动战斗";

#[allow(clippy::too_many_arguments)]
pub(super) fn start_auto_fight_task(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
    strategy: String,
    timeout_secs: u64,
) -> Result<(), String> {
    ensure_task_inactive(snapshot)?;
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
    let timeout_secs = timeout_secs.clamp(5, 3600);
    snapshot.config.auto_fight_strategy = strategy.clone();
    snapshot.config.auto_fight_timeout_secs = timeout_secs;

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

    let fight_cfg = snapshot.config.auto_fight.clone();
    let strategy_label = if strategy.trim().is_empty() {
        "自动匹配策略".to_string()
    } else {
        strategy.clone()
    };
    let join = std::thread::Builder::new()
        .name(format!("bgi-auto-fight-{task_id}"))
        .spawn(move || {
            let mut host = host_args;
            let task_id = host.task_id;
            let events_tx = host.events_tx.clone();
            let started = std::time::Instant::now();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                crate::fight_host::run_standalone_fight_with_config(
                    &mut host,
                    &fight_cfg,
                    &strategy,
                    timeout_secs,
                )
            }))
            .unwrap_or_else(|_| Err("自动战斗线程发生 panic".into()));
            bgi_input::release_all_keys();
            let elapsed_ms = started.elapsed().as_millis() as u64;
            let report = match result {
                Ok(()) => TaskReport {
                    task_id,
                    task_name: AUTO_FIGHT_TASK_NAME.into(),
                    outcome: TaskOutcome::Success,
                    runs_completed: 1,
                    runs_requested: 1,
                    current_index: None,
                    total_points: 1,
                    failure: None,
                    stage: "finished".into(),
                    elapsed_ms,
                },
                Err(error) => {
                    let cancelled = error.contains("取消");
                    TaskReport {
                        task_id,
                        task_name: AUTO_FIGHT_TASK_NAME.into(),
                        outcome: if cancelled {
                            TaskOutcome::Cancelled
                        } else {
                            TaskOutcome::Failed
                        },
                        runs_completed: 0,
                        runs_requested: 1,
                        current_index: None,
                        total_points: 1,
                        failure: Some(error),
                        stage: if cancelled { "cancelled" } else { "failed" }.into(),
                        elapsed_ms,
                    }
                }
            };
            let _ = events_tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(report),
            });
        })
        .map_err(|e| format!("启动自动战斗线程失败: {e}"))?;

    *active_pathing = Some(ActiveTask::with_input_policy(task_id, cancel, join, true));
    trigger_runtime.set_task_mode(true);
    snapshot.task_state = TaskState::Fighting {
        task_id,
        task_name: format!("{AUTO_FIGHT_TASK_NAME}（{strategy_label}）"),
    };
    core.emit_log(
        LogLevel::Info,
        "AutoFight",
        format!("自动战斗已启动（{strategy_label}，超时 {timeout_secs} 秒）"),
    );
    Ok(())
}

pub(super) const SALVAGE_PREVIEW_TASK_NAME: &str = "分解预览（不分解）";

