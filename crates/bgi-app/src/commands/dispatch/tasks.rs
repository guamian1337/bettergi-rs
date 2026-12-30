#[allow(unused_imports)]
use crate::commands::*;
use super::DispatchCtx;

#[allow(unused_variables)]
pub(super) async fn try_handle(
    cmd: CoreCommand,
    ctx: &mut DispatchCtx<'_>,
) -> Result<Option<CoreCommand>, String> {
    let snapshot: &mut UiSnapshot = ctx.snapshot;
    let raw_hub: &Option<RawInputHub> = ctx.raw_hub;
    let capturer: &CaptureService = ctx.capturer;
    let pool: &Arc<FrameBufferPool> = ctx.pool;
    let frame_seq: &mut u64 = ctx.frame_seq;
    let dbg_seq: &mut u64 = ctx.dbg_seq;
    let pace: &mut CapturePaceState = ctx.pace;
    let cv_ocr: &Arc<CvOcrServices> = ctx.cv_ocr;
    let trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime = ctx.trigger_runtime;
    let active_pathing: &mut Option<ActiveTask> = ctx.active_pathing;
    let next_task_id: &mut u64 = ctx.next_task_id;
    let pathing_tx: &mpsc::UnboundedSender<PathingEvent> = ctx.pathing_tx;
    let core: &CoreEndpoint = ctx.core;
    let res: Result<(), String> = match cmd {
        CoreCommand::StartBasicPathing => start_basic_pathing_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartAutoCook => start_auto_cook_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::ClaimCurrentPageRewards => start_reward_claim_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            RewardClaimMode::CurrentPage,
        ),
        CoreCommand::ClaimVisiblePageRewards => start_reward_claim_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            RewardClaimMode::VisiblePageContinuous,
        ),
        CoreCommand::StartOneKeyExpedition => start_one_key_expedition_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::OpenCurrentChest => start_open_current_chest_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartAutoWood { verify_gain } => start_auto_wood_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            verify_gain,
        ),
        CoreCommand::StartArtifactSalvagePreview => start_artifact_salvage_preview_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartFishing { dry_run } => start_fishing_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            dry_run,
        ),
        CoreCommand::StartContinuousFishing { dry_run } => {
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
            let mut host_args = FishingHost {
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
            trigger_runtime.set_task_mode(true);
            let tx = pathing_tx.clone();
            let join = std::thread::Builder::new()
                .name("bgi-continuous-fishing".into())
                .spawn(move || {
                    let result = host_args.run_continuous_fishing(dry_run, task_config, 20);
                    let _ = tx.send(PathingEvent::Finished { task_id, result });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, !dry_run,
            ));
            snapshot.task_state = TaskState::Fishing {
                task_id,
                task_name: "连续自动钓鱼".to_string(),
            };
            core.emit_log(LogLevel::Info, "AutoFishing", "已启动连续自动钓鱼循环（上限 20 竿）");
            Ok(())
        }
        CoreCommand::StartAutoDomain(cfg) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            snapshot.config.auto_domain = cfg.clone();
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let mut host = CorePathingHost {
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
                mining_limits: crate::mining_host::MiningActionLimits::from(
                    &snapshot.config.task_limits,
                ),
                combat_vision: crate::combat_vision::CombatVisionState::new(
                    snapshot.config.enable_e_skill_classify,
                ),
                minimap_filter: Default::default(),
                fight_config_override: None,
            };
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let tx = pathing_tx.clone();
            trigger_runtime.set_task_mode(true);
            let task_cfg = cfg.clone();
            let fight_cfg = snapshot.config.auto_fight.clone();
            let join = std::thread::Builder::new()
                .name("bgi-auto-domain".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = crate::domain_leyline::run_auto_domain_with_fight_cfg(
                        &mut host,
                        &assets_dir,
                        &task_cfg,
                        &fight_cfg,
                    );
                    bgi_input::release_all_keys();
                    let (outcome, runs_completed, failure) = match res {
                        Ok(n) => (TaskOutcome::Success, n, None),
                        Err(e) if e.contains("取消") => (TaskOutcome::Cancelled, 0, Some(e)),
                        Err(e) => (TaskOutcome::Failed, 0, Some(e)),
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: "自动秘境".into(),
                        outcome,
                        runs_completed,
                        runs_requested: task_cfg.rounds.max(1),
                        current_index: None,
                        total_points: task_cfg.rounds.max(1) as usize,
                        failure,
                        stage: "auto_domain".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: format!(
                    "自动秘境：{}",
                    if cfg.domain_name.is_empty() {
                        "当前秘境"
                    } else {
                        &cfg.domain_name
                    }
                ),
            };
            Ok(())
        }
        CoreCommand::StartAutoLeyLineOutcrop(cfg) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            snapshot.config.auto_ley_line = cfg.clone();
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let mut host = CorePathingHost {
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
                mining_limits: crate::mining_host::MiningActionLimits::from(
                    &snapshot.config.task_limits,
                ),
                combat_vision: crate::combat_vision::CombatVisionState::new(
                    snapshot.config.enable_e_skill_classify,
                ),
                minimap_filter: Default::default(),
                fight_config_override: None,
            };
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let tx = pathing_tx.clone();
            trigger_runtime.set_task_mode(true);
            let task_cfg = cfg.clone();
            let join = std::thread::Builder::new()
                .name("bgi-ley-line".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = crate::domain_leyline::run_auto_ley_line(&mut host, &assets_dir, &task_cfg);
                    bgi_input::release_all_keys();
                    let (outcome, runs_completed, failure) = match res {
                        Ok(n) => (TaskOutcome::Success, n, None),
                        Err(e) if e.contains("取消") => (TaskOutcome::Cancelled, 0, Some(e)),
                        Err(e) => (TaskOutcome::Failed, 0, Some(e)),
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: "自动地脉花".into(),
                        outcome,
                        runs_completed,
                        runs_requested: task_cfg.count.max(1),
                        current_index: None,
                        total_points: task_cfg.count.max(1) as usize,
                        failure,
                        stage: "auto_ley_line".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: format!("自动地脉花：{} ({})", cfg.country, cfg.ley_line_type),
            };
            Ok(())
        }
        CoreCommand::RunQuickEnhanceArtifact => {
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let hwnd = win.hwnd;
            let delay = snapshot.config.macro_cfg.enhance_wait_delay_ms;
            let log_pub = core.log_publisher();
            tokio::task::spawn_blocking(move || {
                crate::quick_tasks::run_quick_enhance_artifact(hwnd, delay, &log_pub)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        CoreCommand::RunTurnAroundMacro => {
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let hwnd = win.hwnd;
            let dx = snapshot.config.macro_cfg.turn_around_mouse_dx;
            tokio::task::spawn_blocking(move || {
                crate::quick_tasks::run_turn_around_macro(hwnd, dx)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        cmd @ (CoreCommand::StartQuickSereniteaPot
        | CoreCommand::StartQuickBuy
        | CoreCommand::StartQuickForge
        | CoreCommand::StartArtifactSalvageExecute { .. }) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let hwnd = win.hwnd;
            let mode = snapshot.config.capture_mode;
            let cap = capturer.clone();
            let p = pool.clone();
            let cv = cv_ocr.clone();
            let tx = pathing_tx.clone();
            let log_pub = core.log_publisher();
            let cancel_worker = cancel.clone();
            let task_name = match &cmd {
                CoreCommand::StartQuickSereniteaPot => "一键进出尘歌壶",
                CoreCommand::StartQuickBuy => "快速购买/兑换",
                CoreCommand::StartQuickForge => "铁匠台快速领取/锻造",
                CoreCommand::StartArtifactSalvageExecute { .. } => "圣遗物快速自动分解",
                _ => "快捷任务",
            }
            .to_string();
            let task_name_worker = task_name.clone();
            trigger_runtime.set_task_mode(true);
            let join = std::thread::Builder::new()
                .name("bgi-quick-task".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = match cmd {
                        CoreCommand::StartQuickSereniteaPot => {
                            crate::quick_tasks::run_quick_serenitea_pot(
                                hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                            )
                        }
                        CoreCommand::StartQuickBuy => crate::quick_tasks::run_quick_buy(
                            hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                        ),
                        CoreCommand::StartQuickForge => crate::quick_tasks::run_quick_forge(
                            hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                        ),
                        CoreCommand::StartArtifactSalvageExecute { max_star } => {
                            crate::quick_tasks::run_artifact_salvage_execute(
                                hwnd,
                                mode,
                                &cap,
                                &p,
                                &cv,
                                &cancel_worker,
                                max_star,
                                &log_pub,
                            )
                        }
                        _ => Ok(()),
                    };
                    let outcome = match &res {
                        Ok(()) => TaskOutcome::Success,
                        Err(e) if e.contains("取消") => TaskOutcome::Cancelled,
                        Err(_) => TaskOutcome::Failed,
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: task_name_worker,
                        outcome,
                        runs_completed: if res.is_ok() { 1 } else { 0 },
                        runs_requested: 1,
                        current_index: None,
                        total_points: 1,
                        failure: res.err(),
                        stage: "quick_task".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: task_name.clone(),
            };
            core.emit_log(LogLevel::Info, "QuickTask", format!("已启动：{task_name}"));
            Ok(())
        }
        CoreCommand::StartMining => start_mining_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartAutoFight {
            strategy,
            timeout_secs,
        } => start_auto_fight_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            strategy,
            timeout_secs,
        ),
        CoreCommand::StopPathing => {
            stop_and_join_active_pathing(snapshot, active_pathing, core, "已请求停止当前任务")
                .await?;
            trigger_runtime.set_task_mode(false);
            release_idle_capturer(snapshot, capturer, core);
            Ok(())
        }
        CoreCommand::EmergencyStop => {
            snapshot.preview_enabled = false;
            snapshot.capturer_active = false;
            stop_and_join_active_pathing(
                snapshot,
                active_pathing,
                core,
                "急停中断正在执行的寻路任务",
            )
            .await?;
            trigger_runtime.set_task_mode(false);
            close_capturer(capturer, core);
            tokio::task::spawn_blocking(bgi_input::release_all_keys)
                .await
                .map_err(|e| e.to_string())?;
            core.emit_log(LogLevel::Warn, "Core", "已执行急停并释放所有键盘/鼠标按键");
            Ok(())
        }
        CoreCommand::StartAutoMusicGame(cfg) => {
            snapshot.config.auto_music = cfg.clone();
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-music",
                "自动音游",
                "auto_music",
                1,
                move |host| {
                    crate::daily_suite::run_auto_music_game(host, &cfg)?;
                    Ok(1)
                },
            )
        }
        CoreCommand::StartAutoBoss(cfg) => {
            snapshot.config.auto_boss = cfg.clone();
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let rounds = if cfg.specify_run_count {
                cfg.rounds.max(1)
            } else {
                20
            };
            let title = format!("首领讨伐：{}", cfg.boss_name);
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-boss",
                &title,
                "auto_boss",
                rounds,
                move |host| crate::daily_suite::run_auto_boss(host, &assets_dir, &cfg),
            )
        }
        CoreCommand::StartAutoStygian(cfg) => {
            snapshot.config.auto_stygian = cfg.clone();
            let rounds = cfg.rounds.max(1);
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-stygian",
                "幽境危战",
                "auto_stygian",
                rounds,
                move |host| crate::daily_suite::run_auto_stygian(host, &cfg),
            )
        }
        CoreCommand::StartUseRedeemCode(cfg) => {
            snapshot.config.redeem_codes = cfg.clone();
            let total = crate::daily_suite::parse_redeem_codes(&cfg.codes_text)
                .len()
                .max(1) as u32;
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-redeem-code",
                "批量使用兑换码",
                "use_redeem_code",
                total,
                move |host| crate::daily_suite::run_use_redeem_code(host, &cfg),
            )
        }
        other => return Ok(Some(other)),
    };
    res.map(|()| None)
}
