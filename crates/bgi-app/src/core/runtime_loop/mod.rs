mod capture_tick;
mod frame_demand;
mod recognition_tick;
mod task_events;
mod vision_events;

#[allow(unused_imports)]
use super::*;

pub(super) struct LoopCtx<'a> {
    pub snapshot: &'a mut UiSnapshot,
    pub persisted_config_path: &'a PathBuf,
    pub cv_ocr: &'a Arc<CvOcrServices>,
    pub raw_hub: &'a Option<RawInputHub>,
    pub group_runner: &'a mut GroupRunner,
    pub group_task_id: &'a mut Option<u64>,
    pub pool: &'a Arc<FrameBufferPool>,
    pub trigger_runtime: &'a mut TriggerRuntime,
    pub capturer: &'a CaptureService,
    pub pathing_tx: &'a mpsc::UnboundedSender<PathingEvent>,
    pub script_tx: &'a mpsc::UnboundedSender<ScriptFinished>,
    pub active_script: &'a mut Option<ActiveScript>,
    pub active_pathing: &'a mut Option<ActiveTask>,
    pub next_task_id: &'a mut u64,
    pub frame_seq: &'a mut u64,
    pub dbg_seq: &'a mut u64,
    pub pace: &'a mut CapturePaceState,
    pub next_capture_at: &'a mut tokio::time::Instant,
    pub scheduler: &'a mut FrameScheduler,
    pub pending_frames: &'a mut VecDeque<(u64, Option<u64>, Arc<bgi_capture::FrameView>, bool, std::time::Instant)>,
    pub pipeline: &'a mut PipelineMetrics,
    pub last_ui: &'a mut UiCategory,
    pub last_ui_classification: &'a mut tokio::time::Instant,
    pub pending_auto_pick: &'a mut Option<PendingAutoPick>,
    pub last_talk_seen_at: &'a mut Option<std::time::Instant>,
    pub last_auto_skip_option_probe: &'a mut std::time::Instant,
    pub option_first_seen_at: &'a mut Option<std::time::Instant>,
    pub game_loading: &'a mut crate::game_loading::GameLoadingSession,
    pub last_option_click_at: &'a mut std::time::Instant,
    pub last_black_click_at: &'a mut std::time::Instant,
    pub last_tp_candidate_click_at: &'a mut Option<std::time::Instant>,
    pub last_tp_teleport_click_at: &'a mut std::time::Instant,
    pub quick_tp_cooldown_until: &'a mut std::time::Instant,
    pub skill_cd_state: &'a mut crate::skill_cd::SkillCdTriggerState,
    pub last_auto_fishing_launch: &'a mut std::time::Instant,
    pub last_map_mask_probe: &'a mut std::time::Instant,
    pub cached_map_markers: &'a mut Option<(bgi_control::MapMaskConfig, Vec<crate::overlay_features::MapMarker>)>,
    pub km_recorder: &'a mut crate::quick_tasks::KeyMouseRecorder,
    pub pending_vision: &'a mut Option<PendingVision>,
    pub last_preview_sent: &'a mut tokio::time::Instant,
    pub force_trigger_eval: &'a mut bool,
    pub last_trigger_enqueue: &'a mut std::time::Instant,
    pub latest_frame_hub: &'a Arc<bgi_capture::LatestFrameHub>,
    pub auto_pick_matcher_cache: &'a Arc<Mutex<Option<bgi_cv::auto_pick_templates::AutoPickPromptMatcher>>>,
    /// 高频自动拾取突发窗口截止时间：最近 1.5s 内检测到 `[F]` 提示或刚完成拾取时拉升至 60Hz（16ms）节拍，
    /// 彻底消除多物品连拾时的 66ms 相位量化抖动。
    pub auto_pick_fast_active_until: &'a mut Option<std::time::Instant>,
    /// 上次高频快路径派发 AutoPick 视觉任务的时间戳。
    pub last_auto_pick_dispatch: &'a mut std::time::Instant,
    /// 非阻塞异步按键执行器的在途标记，避免重叠发送 F 键同时绝不阻塞 `bgi-core-rt` 主循环。
    pub auto_pick_input_in_flight: &'a Arc<std::sync::atomic::AtomicBool>,
    pub startup_cancelled: &'a mut bool,
    pub finished_non_group_task_id: &'a mut Option<u64>,
    pub core: &'a CoreEndpoint,
}

enum StartupPhase {
    Idle,
    RunningOneDragon { task_id: u64 },
    RunningGroups { remaining: VecDeque<String> },
}

struct StartupQueue {
    phase: StartupPhase,
    exit_after: bool,
    quit_fn: Option<Box<dyn FnOnce() + Send>>,
}

impl StartupQueue {
    fn new(exit_after: bool, quit_fn: Box<dyn FnOnce() + Send>) -> Self {
        Self {
            phase: StartupPhase::Idle,
            exit_after,
            quit_fn: Some(quit_fn),
        }
    }

    fn cancel(&mut self) {
        self.phase = StartupPhase::Idle;
    }

    fn finish_and_maybe_exit(&mut self, core: &CoreEndpoint, reason: &str) {
        self.phase = StartupPhase::Idle;
        if self.exit_after
            && let Some(quit) = self.quit_fn.take()
        {
            core.emit_log(
                LogLevel::Info,
                "CLI",
                format!("{reason}，已按 --exit-after 请求退出"),
            );
            quit();
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn ensure_startup_capture_ready(
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    game_loading: &mut crate::game_loading::GameLoadingSession,
    core: &CoreEndpoint,
) -> bool {
    let was_capturing = snapshot.capturer_active;
    match handle_command(
        CoreCommand::SetCapturerActive(true),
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
        Ok(()) => {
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
            }
            crate::capture_host::sync_capturer_interval(snapshot, capturer, core);
            core.publish_snapshot(Arc::new(snapshot.clone()));
            true
        }
        Err(err) => {
            core.emit_log(
                LogLevel::Warn,
                "CLI",
                format!("自动化启动准备游戏窗口失败: {err}"),
            );
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn advance_startup_groups(
    startup_queue: &mut StartupQueue,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    active_script: &mut Option<ActiveScript>,
    next_task_id: &mut u64,
    group_task_id: &mut Option<u64>,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    script_tx: &mpsc::UnboundedSender<ScriptFinished>,
    dialog_tx: &mpsc::UnboundedSender<CoreCommand>,
    core: &CoreEndpoint,
    user_dir: &PathBuf,
    repos_dir: &PathBuf,
    repo_tx: &mpsc::UnboundedSender<RepoAsyncResult>,
    repo_progress_tx: &mpsc::UnboundedSender<String>,
    repo_cancel: &Arc<std::sync::atomic::AtomicBool>,
    group_runner: &mut GroupRunner,
    km_recorder: &mut crate::quick_tasks::KeyMouseRecorder,
    persisted_config_path: &PathBuf,
    previous_config: &CoreConfig,
) {
    loop {
        let next_name = match &mut startup_queue.phase {
            StartupPhase::RunningGroups { remaining } => remaining.pop_front(),
            _ => return,
        };
        let Some(name) = next_name else {
            core.emit_log(LogLevel::Info, "CLI", "配置组队列已全部执行完成");
            startup_queue.finish_and_maybe_exit(core, "配置组队列已全部执行完成");
            return;
        };
        core.emit_log(LogLevel::Info, "CLI", format!("按序启动配置组「{name}」"));
        let cmd = CoreCommand::StartScriptGroup {
            name: name.clone(),
            from_index: None,
        };
        let res = group_commands::handle_group_command(
            &cmd,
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
            active_script,
            next_task_id,
            group_task_id,
            pathing_tx,
            script_tx,
            dialog_tx,
            core,
            user_dir,
            repos_dir,
            repo_tx,
            repo_progress_tx,
            repo_cancel,
            group_runner,
            km_recorder,
            persisted_config_path,
            previous_config,
        )
        .await;
        core.publish_snapshot(Arc::new(snapshot.clone()));
        match res {
            Ok(()) => {
                // 若该组为空/全跳过，group_runner 已同步结束，继续出队下一组。
                if group_runner.is_running() || active_script.is_some() || active_pathing.is_some() {
                    return;
                }
            }
            Err(err) => {
                core.emit_log(
                    LogLevel::Warn,
                    "CLI",
                    format!("CLI 启动配置组「{name}」失败: {err}"),
                );
            }
        }
    }
}

enum SelectAction {
    None,
    Raw(RawInputSignal),
    Script(ScriptFinished),
    Pathing(PathingEvent),
    AutoPick(vision_events::AutoPickJoinResult),
    Vision(Result<VisionStepOutput, tokio::task::JoinError>),
    RecognitionTick,
    CaptureTick,
}

pub(super) async fn run_core_loop(
    mut core: CoreEndpoint,
    initial_snapshot: UiSnapshot,
    persisted_config_path: PathBuf,
    startup: StartupRequest,
    quit_fn: Box<dyn FnOnce() + Send>,
) {
    let mut snapshot = initial_snapshot;

    if snapshot.config.assets_dir.is_empty()
        && let Some(found) = resolve_default_assets_dir()
    {
        snapshot.config.assets_dir = found.to_string_lossy().into_owned();
    }

    let cv_ocr = Arc::new(CvOcrServices::new(
        PathBuf::from(&snapshot.config.assets_dir),
        core.log_publisher(),
    ));

    let (raw_tx, mut raw_rx) = mpsc::unbounded_channel::<RawInputSignal>();
    let raw_hub = match RawInputHub::start(snapshot.config.hotkeys.clone(), move |sig| {
        let _ = raw_tx.send(sig);
    }) {
        Ok(hub) => {
            snapshot.raw_input_active = true;
            core.emit_log(
                LogLevel::Info,
                "RawInputHub",
                "进程级单例 RawInputHub 已就绪 (已启用 hDevice==NULL 回环过滤)",
            );
            Some(hub)
        }
        Err(e) => {
            snapshot.raw_input_active = false;
            snapshot.raw_input_error = Some(e.to_string());
            core.emit_log(LogLevel::Error, "RawInputHub", e.to_string());
            None
        }
    };

    snapshot.available_windows = enumerate_candidate_windows(&snapshot.config.preferred_process);
    if let Some(pref) = snapshot
        .available_windows
        .iter()
        .find(|w| {
            w.process_name
                .eq_ignore_ascii_case(&snapshot.config.preferred_process)
        })
        .cloned()
    {
        snapshot.selected_window = Some(pref);
    }

    // 配置组执行器：User 目录与 config_store 一致（exe 父目录/User）。
    let user_dir = persisted_config_path
        .parent()
        .unwrap_or(Path::new("."))
        .to_path_buf();

    if snapshot.config.pathing_dir.is_empty()
        && let Some(default_dir) = resolve_default_pathing_dir(&user_dir)
    {
        snapshot.config.pathing_dir = default_dir.to_string_lossy().into_owned();
    }

    let (path_scan_tx, mut path_scan_rx) =
        mpsc::unbounded_channel::<(String, Vec<bgi_control::PathSummary>, u128)>();
    if !snapshot.config.pathing_dir.is_empty() {
        let dir = snapshot.config.pathing_dir.clone();
        let tx = path_scan_tx.clone();
        tokio::task::spawn_blocking(move || {
            let started = std::time::Instant::now();
            let scanned = bgi_pathing::scan_path_directory(&dir, usize::MAX);
            let _ = tx.send((dir, scanned, started.elapsed().as_millis()));
        });
    }

    snapshot.fight_strategies = crate::fight_host::list_fight_strategies();
    let domains = crate::domain_leyline::load_domains(Path::new(&snapshot.config.assets_dir));
    snapshot.domain_names = domains.iter().map(|d| d.name.clone()).collect();
    snapshot.domain_catalog = domains
        .into_iter()
        .map(|d| bgi_control::DomainCatalogEntry {
            name: d.name,
            category: d.category,
            country: d.country,
            rewards: d.rewards,
        })
        .collect();

    let repos_dir = crate::config_store::repos_dir();
    let (repo_tx, mut repo_rx) = mpsc::unbounded_channel::<RepoAsyncResult>();
    let (repo_progress_tx, mut repo_progress_rx) = mpsc::unbounded_channel::<String>();
    let repo_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let rdir = repos_dir.clone();
        let udir = user_dir.clone();
        let cfg = snapshot.config.script_repo.clone();
        let rtx = repo_tx.clone();
        tokio::spawn(async move {
            let auto_upd = cfg.auto_update_subscribed;
            let res = tokio::task::spawn_blocking(move || {
                let mut msg = None;
                let mut rescan = false;
                if auto_upd
                    && let Ok((ok, _fail)) =
                        crate::script_repo::checkout::update_all_subscribed(&rdir, &udir, &cfg)
                    && ok > 0
                {
                    rescan = true;
                    msg = Some((
                        LogLevel::Info,
                        format!("启动自动更新完成：已更新 {ok} 个订阅脚本"),
                    ));
                }
                let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                    &rdir,
                    &udir,
                    &cfg,
                    false,
                    String::new(),
                );
                RepoAsyncResult {
                    catalog: cat,
                    rescan_local: rescan,
                    toast_log: msg,
                    updated_config_time: None,
                    add_to_group: None,
                }
            })
            .await;
            if let Ok(r) = res {
                let _ = rtx.send(r);
            }
        });
    }

    let mut group_runner = GroupRunner::new(&user_dir);
    if let Err(err) = group_runner.migrate_one_dragon_if_empty(&snapshot.config.one_dragon) {
        tracing::warn!("迁移默认一条龙到配置组失败: {err}");
    }
    // 当前正在执行的路径任务是否属于配置组（避免与手动寻路的 Finished 混淆）。
    let mut group_task_id: Option<u64> = None;
    snapshot.script_groups = group_runner.summaries();
    let (js_valid, js_invalid) = crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
    snapshot.js_scripts = js_valid;
    snapshot.invalid_js_scripts = js_invalid;
    snapshot.key_mouse_scripts = crate::script_group::list_key_mouse_scripts(&user_dir);

    core.publish_snapshot(Arc::new(snapshot.clone()));
    core.emit_log(
        LogLevel::Info,
        "Core",
        format!(
            "BetterGI-RS 核心启动完成：候选窗口 {} 个，配置组 {} 个，JS {} 个，战斗策略 {} 个，路线正在后台加载，Assets={}",
            snapshot.available_windows.len(),
            snapshot.script_groups.len(),
            snapshot.js_scripts.len(),
            snapshot.fight_strategies.len(),
            snapshot.config.assets_dir
        ),
    );

    let pool = Arc::new(FrameBufferPool::new(4));
    let mut trigger_runtime =
        TriggerRuntime::new(snapshot.config.auto_skip, snapshot.config.auto_eat);
    trigger_runtime.set_auto_skip_options(
        snapshot.config.auto_skip_quick_advance,
        snapshot.config.auto_skip_interval_ms,
    );
    trigger_runtime.set_auto_eat_options(
        snapshot.config.auto_eat_recover_cooldown_ms,
        snapshot.config.auto_eat_revive_cooldown_ms,
    );
    trigger_runtime.set_quick_teleport_enabled(snapshot.config.quick_teleport);
    trigger_runtime.set_auto_fishing_trigger(snapshot.config.auto_fishing_trigger);
    trigger_runtime.set_combat_cd_enabled(snapshot.config.skill_cd.enabled);
    crate::commands::sync_standalone_auto_pick(&snapshot, &mut trigger_runtime, &core);
    let latest_frame_hub = Arc::new(bgi_capture::LatestFrameHub::new());
    crate::pathing_host::set_live_frame_hub(latest_frame_hub.clone());
    let log_pub = core.log_publisher();
    let capturer = CaptureService::with_logger(
        pool.clone(),
        latest_frame_hub.clone(),
        Some(Arc::new(move |level, message| {
            log_pub.emit(level, "Capture", message);
        })),
    );
    let (pathing_tx, mut pathing_rx) = mpsc::unbounded_channel::<PathingEvent>();
    let (script_tx, mut script_rx) = mpsc::unbounded_channel::<ScriptFinished>();
    let mut active_script: Option<ActiveScript> = None;
    let mut active_pathing: Option<ActiveTask> = None;
    let mut next_task_id = 1u64;
    let mut frame_seq = 0u64;
    let mut dbg_seq = 0u64;
    let mut pace = CapturePaceState::new();
    let mut next_capture_at = tokio::time::Instant::now();
    let mut metrics_interval = tokio::time::interval(Duration::from_secs(5));
    let mut scheduler = FrameScheduler::new(Duration::from_millis(50), 4);
    let mut pending_frames: VecDeque<(u64, Option<u64>, Arc<bgi_capture::FrameView>, bool, std::time::Instant)> =
        VecDeque::new();
    let mut pipeline = PipelineMetrics::default();
    let mut last_ui = UiCategory::Unknown;
    let mut last_ui_classification = tokio::time::Instant::now() - Duration::from_secs(1);
    let mut pending_auto_pick: Option<PendingAutoPick> = None;
    let mut last_talk_seen_at: Option<std::time::Instant> = None;
    let mut last_auto_skip_option_probe = std::time::Instant::now() - Duration::from_secs(1);
    let mut option_first_seen_at: Option<std::time::Instant> = None;
    let mut game_loading = crate::game_loading::GameLoadingSession::default();
    let mut last_option_click_at = std::time::Instant::now() - Duration::from_secs(1);
    let mut last_black_click_at = std::time::Instant::now() - Duration::from_secs(2);
    let mut last_tp_candidate_click_at: Option<std::time::Instant> = None;
    let mut last_tp_teleport_click_at = std::time::Instant::now() - Duration::from_secs(1);
    let mut quick_tp_cooldown_until = std::time::Instant::now();
    let mut skill_cd_state = crate::skill_cd::SkillCdTriggerState::default();
    let mut prev_skill_cd_enabled = snapshot.config.skill_cd.enabled;
    let mut last_auto_fishing_launch = std::time::Instant::now() - Duration::from_secs(5);
    let mut last_map_mask_probe = std::time::Instant::now() - Duration::from_secs(2);
    let mut cached_map_markers: Option<(
        bgi_control::MapMaskConfig,
        Vec<crate::overlay_features::MapMarker>,
    )> = None;
    let mut km_recorder = crate::quick_tasks::KeyMouseRecorder::default();
    let mut km_poll_interval = tokio::time::interval(Duration::from_millis(16));
    let mut pending_vision: Option<PendingVision> = None;
    let mut last_preview_sent = tokio::time::Instant::now() - Duration::from_secs(1);
    let mut force_trigger_eval = false;
    let mut last_trigger_enqueue = std::time::Instant::now() - Duration::from_secs(1);
    let mut frame_arrived_rx: Option<tokio::sync::watch::Receiver<u64>> = None;
    let mut last_event_capture = tokio::time::Instant::now() - Duration::from_secs(1);
    let auto_pick_matcher_cache = cv_ocr.auto_pick_matcher_cache();
    let mut auto_pick_fast_active_until: Option<std::time::Instant> = None;
    let mut last_auto_pick_dispatch = std::time::Instant::now() - Duration::from_secs(1);
    let auto_pick_input_in_flight = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let (dialog_tx, mut dialog_rx) = mpsc::unbounded_channel::<CoreCommand>();
    let supports_exit_after = matches!(
        startup.action,
        Some(StartupAction::StartOneDragon { .. } | StartupAction::StartGroups(_))
    );
    if startup.exit_after && !supports_exit_after {
        core.emit_log(
            LogLevel::Warn,
            "CLI",
            "--exit-after 仅配合 --start-one-dragon 或 --start-groups 生效，已忽略",
        );
    }
    let mut startup_queue = StartupQueue::new(startup.exit_after && supports_exit_after, quit_fn);
    let mut pending_startup_action = startup.action;
    let mut startup_cancelled = false;
    let mut finished_non_group_task_id: Option<u64> = None;

    loop {
        if let Some(action) = pending_startup_action.take() {
            match action {
                StartupAction::StartCapture => {
                    let _ = ensure_startup_capture_ready(
                        &mut snapshot,
                        &raw_hub,
                        &capturer,
                        &pool,
                        &mut frame_seq,
                        &mut dbg_seq,
                        &mut pace,
                        &cv_ocr,
                        &mut trigger_runtime,
                        &mut active_pathing,
                        &mut next_task_id,
                        &pathing_tx,
                        &mut game_loading,
                        &core,
                    )
                    .await;
                }
                StartupAction::StartOneDragon { config_name } => {
                    let ready = ensure_startup_capture_ready(
                        &mut snapshot,
                        &raw_hub,
                        &capturer,
                        &pool,
                        &mut frame_seq,
                        &mut dbg_seq,
                        &mut pace,
                        &cv_ocr,
                        &mut trigger_runtime,
                        &mut active_pathing,
                        &mut next_task_id,
                        &pathing_tx,
                        &mut game_loading,
                        &core,
                    )
                    .await;
                    if !ready {
                        startup_queue.finish_and_maybe_exit(&core, "一条龙自动化启动中止");
                    } else {
                        let selected_cfg = if let Some(name) = config_name.as_deref() {
                            if let Some(found) = snapshot.config.find_one_dragon_profile(name) {
                                core.emit_log(
                                    LogLevel::Info,
                                    "CLI",
                                    format!("已按名匹配一条龙方案「{}」", found.profile_name),
                                );
                                found.clone()
                            } else {
                                core.emit_log(
                                    LogLevel::Warn,
                                    "CLI",
                                    format!(
                                        "未找到一条龙方案「{name}」，回退使用当前激活方案「{}」",
                                        snapshot.config.one_dragon.profile_name
                                    ),
                                );
                                snapshot.config.one_dragon.clone()
                            }
                        } else {
                            snapshot.config.one_dragon.clone()
                        };
                        let prev_cfg = snapshot.config.clone();
                        let requested_id = next_task_id;
                        let cmd = CoreCommand::StartOneDragon(selected_cfg);
                        let res = group_commands::handle_group_command(
                            &cmd,
                            &mut snapshot,
                            &raw_hub,
                            &capturer,
                            &pool,
                            &mut frame_seq,
                            &mut dbg_seq,
                            &mut pace,
                            &cv_ocr,
                            &mut trigger_runtime,
                            &mut active_pathing,
                            &mut active_script,
                            &mut next_task_id,
                            &mut group_task_id,
                            &pathing_tx,
                            &script_tx,
                            &dialog_tx,
                            &core,
                            &user_dir,
                            &repos_dir,
                            &repo_tx,
                            &repo_progress_tx,
                            &repo_cancel,
                            &mut group_runner,
                            &mut km_recorder,
                            &persisted_config_path,
                            &prev_cfg,
                        )
                        .await;
                        core.publish_snapshot(Arc::new(snapshot.clone()));
                        match res {
                            Ok(()) => {
                                startup_queue.phase = StartupPhase::RunningOneDragon {
                                    task_id: requested_id,
                                };
                            }
                            Err(err) => {
                                core.emit_log(
                                    LogLevel::Warn,
                                    "CLI",
                                    format!("CLI 启动一条龙失败: {err}"),
                                );
                                startup_queue.finish_and_maybe_exit(&core, "一条龙启动失败");
                            }
                        }
                    }
                }
                StartupAction::StartGroups(names) => {
                    let available = group_runner.summaries();
                    let mut remaining = VecDeque::new();
                    for name in names {
                        if available.iter().any(|g| g.name == name) {
                            remaining.push_back(name);
                        } else {
                            core.emit_log(
                                LogLevel::Warn,
                                "CLI",
                                format!("CLI 启动跳过不存在的配置组「{name}」"),
                            );
                        }
                    }
                    if remaining.is_empty() {
                        core.emit_log(
                            LogLevel::Warn,
                            "CLI",
                            "CLI 启动未找到任何可执行的配置组",
                        );
                        startup_queue.finish_and_maybe_exit(&core, "未找到可执行配置组");
                    } else {
                        let ready = ensure_startup_capture_ready(
                            &mut snapshot,
                            &raw_hub,
                            &capturer,
                            &pool,
                            &mut frame_seq,
                            &mut dbg_seq,
                            &mut pace,
                            &cv_ocr,
                            &mut trigger_runtime,
                            &mut active_pathing,
                            &mut next_task_id,
                            &pathing_tx,
                            &mut game_loading,
                            &core,
                        )
                        .await;
                        if !ready {
                            startup_queue.finish_and_maybe_exit(&core, "配置组自动化启动中止");
                        } else {
                            let prev_cfg = snapshot.config.clone();
                            startup_queue.phase = StartupPhase::RunningGroups { remaining };
                            advance_startup_groups(
                                &mut startup_queue,
                                &mut snapshot,
                                &raw_hub,
                                &capturer,
                                &pool,
                                &mut frame_seq,
                                &mut dbg_seq,
                                &mut pace,
                                &cv_ocr,
                                &mut trigger_runtime,
                                &mut active_pathing,
                                &mut active_script,
                                &mut next_task_id,
                                &mut group_task_id,
                                &pathing_tx,
                                &script_tx,
                                &dialog_tx,
                                &core,
                                &user_dir,
                                &repos_dir,
                                &repo_tx,
                                &repo_progress_tx,
                                &repo_cancel,
                                &mut group_runner,
                                &mut km_recorder,
                                &persisted_config_path,
                                &prev_cfg,
                            )
                            .await;
                        }
                    }
                }
            }
        }
        if active_pathing.is_none()
            && !snapshot.task_state.is_task_active()
            && trigger_runtime.has_pending_pathing()
        {
            let (name, file_path) = trigger_runtime
                .take_pathing_request()
                .expect("pending pathing checked");
            snapshot.active_path_file = Some(file_path);
            let result = handle_command(
                CoreCommand::StartBasicPathing,
                &mut snapshot,
                &raw_hub,
                &capturer,
                &pool,
                &mut frame_seq,
                &mut dbg_seq,
                &mut pace,
                &cv_ocr,
                &mut trigger_runtime,
                &mut active_pathing,
                &mut next_task_id,
                &pathing_tx,
                &core,
            )
            .await;
            if let Err(error) = result {
                core.emit_log(
                    LogLevel::Warn,
                    "Trigger",
                    format!("启动请求任务 {name} 失败: {error}"),
                );
            }
        }
        let skill_cd_toggled = prev_skill_cd_enabled != snapshot.config.skill_cd.enabled;
        prev_skill_cd_enabled = snapshot.config.skill_cd.enabled;
        if skill_cd_toggled {
            trigger_runtime.set_combat_cd_enabled(prev_skill_cd_enabled);
        }
        let triggers_active = trigger_runtime.has_triggers();
        let trigger_leases = trigger_runtime.lease_status();
        let frame_recording = trigger_runtime.is_recording();
        let frame_replaying = trigger_runtime.is_replaying();
        if triggers_active != snapshot.triggers_active
            || trigger_leases != snapshot.trigger_leases
            || frame_recording != snapshot.frame_recording
            || frame_replaying != snapshot.frame_replaying
            || skill_cd_toggled
        {
            if (triggers_active && !snapshot.triggers_active) || (skill_cd_toggled && prev_skill_cd_enabled) {
                force_trigger_eval = true;
            }
            snapshot.triggers_active = triggers_active;
            snapshot.trigger_leases = trigger_leases;
            snapshot.frame_recording = frame_recording;
            snapshot.frame_replaying = frame_replaying;
            crate::capture_host::sync_capturer_interval(&snapshot, &capturer, &core);
            core.publish_snapshot(Arc::new(snapshot.clone()));
        }
        let capture_needed = snapshot.preview_enabled
            || snapshot.capturer_active
            || (snapshot.triggers_active && snapshot.task_state.is_task_active())
            || (trigger_runtime.is_recording() && snapshot.selected_window.is_some())
            || trigger_runtime.is_replaying();
        let preview_period = Duration::from_millis(
            (1000 / snapshot.config.preview_fps.clamp(1, 60)).max(16) as u64,
        );
        let triggers_running = (snapshot.triggers_active || snapshot.config.skill_cd.enabled)
            && (snapshot.capturer_active || snapshot.task_state.is_task_active());
        let trigger_interval = if triggers_running || trigger_runtime.is_replaying() {
            if snapshot.preview_enabled {
                preview_period.min(Duration::from_millis(50))
            } else {
                Duration::from_millis(50)
            }
        } else {
            preview_period
        };
        // 仅当有消费者显式订阅 Hub 推帧时才拉升主循环到租约间隔（如 16ms）；
        // 寻路/小地图/运动状态默认走 WGC 非破坏性 peek 按需拉取，主循环维持触发器节拍（20Hz）。
        let lease_summary = capturer.lease_summary();
        let capture_interval = if lease_summary.publish_to_hub
            && let Some(lease_ms) = lease_summary.min_interval_ms
            && !trigger_runtime.is_replaying()
        {
            Duration::from_millis(lease_ms.max(1) as u64).min(trigger_interval)
        } else {
            trigger_interval
        };
        let capture_interval = if trigger_runtime.is_recording() && !trigger_runtime.is_replaying() {
            capture_interval.min(Duration::from_millis(33))
        } else {
            capture_interval
        };
        // 自动拾取独立高频节拍：常态 30Hz (33ms，与 30fps 录制天然同频零拍频跳帧)，
        // 检测到 `[F]` 提示后的 1.5s 活跃拾取窗口自动拉升至 60Hz (16ms)，将多物品连拾相位抖动压缩 4×。
        let auto_pick_fast_enabled =
            !trigger_runtime.is_replaying() && trigger_runtime.auto_pick_fast_state().is_some();
        let auto_pick_burst_active = auto_pick_fast_enabled
            && auto_pick_fast_active_until.is_some_and(|until| std::time::Instant::now() < until);
        let capture_interval = if auto_pick_burst_active {
            capture_interval.min(Duration::from_millis(16))
        } else if auto_pick_fast_enabled {
            capture_interval.min(Duration::from_millis(33))
        } else {
            capture_interval
        };

        let event_mode_wanted =
            crate::capture_host::is_event_delivery_mode(&snapshot)
                && capture_needed
                && !trigger_runtime.is_replaying();
        if !event_mode_wanted {
            if frame_arrived_rx.take().is_some() {
                latest_frame_hub.clear();
            }
        } else if frame_arrived_rx.is_none() {
            frame_arrived_rx = crate::capture_host::subscribe_wgc_frame_arrived(&capturer);
        }
        let use_event_select = event_mode_wanted && frame_arrived_rx.is_some();

        let next_recognition_at = scheduler
            .next_deadline()
            .map(tokio::time::Instant::from_std);

        let select_action = tokio::select! {
            Some(repo_res) = repo_rx.recv() => {
                snapshot.repo_catalog = repo_res.catalog;
                if let Some(ts) = repo_res.updated_config_time {
                    let prev_cfg = snapshot.config.clone();
                    snapshot.config.script_repo.last_update_epoch_secs = ts;
                    let _ = persist_config(
                        &persisted_config_path,
                        &prev_cfg,
                        &snapshot.config,
                        &core,
                    );
                }
                if repo_res.rescan_local {
                    let (js_valid, js_invalid) =
                        crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
                    snapshot.js_scripts = js_valid;
                    snapshot.invalid_js_scripts = js_invalid;
                    snapshot.fight_strategies = crate::fight_host::list_fight_strategies();
                    if !snapshot.config.pathing_dir.is_empty() {
                        let dir = snapshot.config.pathing_dir.clone();
                        let tx = path_scan_tx.clone();
                        tokio::task::spawn_blocking(move || {
                            let started = std::time::Instant::now();
                            let scanned = bgi_pathing::scan_path_directory(&dir, usize::MAX);
                            let _ = tx.send((dir, scanned, started.elapsed().as_millis()));
                        });
                    }
                }
                if let Some((group_name, items)) = repo_res.add_to_group
                    && !items.is_empty()
                {
                    group_runner.set_pathing_root(resolve_pathing_root(&snapshot));
                    match group_runner.batch_add_projects(&group_name, &items) {
                        Ok(added) => {
                            snapshot.script_groups = group_runner.summaries();
                            core.emit_log(
                                LogLevel::Info,
                                "ScriptGroup",
                                format!("已同步将 {added} 项加入配置组「{group_name}」"),
                            );
                        }
                        Err(err) => {
                            core.emit_log(
                                LogLevel::Warn,
                                "ScriptGroup",
                                format!("同步加入配置组「{group_name}」失败: {err}"),
                            );
                        }
                    }
                }
                if let Some((lvl, msg)) = repo_res.toast_log {
                    core.emit_log(lvl, "ScriptRepo", msg);
                }
                core.publish_snapshot(Arc::new(snapshot.clone()));
                SelectAction::None
            }
            Some(progress_msg) = repo_progress_rx.recv() => {
                if snapshot.repo_catalog.updating {
                    snapshot.repo_catalog.progress_text = progress_msg;
                    core.publish_snapshot(Arc::new(snapshot.clone()));
                }
                SelectAction::None
            }
            Some((scanned_dir, scanned_paths, elapsed_ms)) = path_scan_rx.recv() => {
                if scanned_dir == snapshot.config.pathing_dir {
                    snapshot.paths = scanned_paths;
                    if snapshot.active_path_file.is_none() {
                        snapshot.active_path_file = snapshot.paths.first().map(|p| p.file_path.clone());
                    }
                    core.emit_log(
                        LogLevel::Info,
                        "Pathing",
                        format!(
                            "后台路线扫描完成：{} 条（耗时 {} ms）",
                            snapshot.paths.len(),
                            elapsed_ms
                        ),
                    );
                    core.publish_snapshot(Arc::new(snapshot.clone()));
                }
                SelectAction::None
            }
            maybe_env = async {
                tokio::select! {
                    env = core.cmd_rx.recv() => env,
                    cmd = dialog_rx.recv() => cmd.map(|cmd| {
                        let (reply, _) = tokio::sync::oneshot::channel();
                        bgi_control::CommandEnvelope { cmd, reply }
                    }),
                }
            } => {
                let Some(env) = maybe_env else {
                    break;
                };
                let was_preview = snapshot.preview_enabled;
                let was_capturing = snapshot.capturer_active;
                let is_shutdown = matches!(env.cmd, CoreCommand::ShutdownCore);
                let previous_config = snapshot.config.clone();

                // 配置组 / 异步文件导入 / JS 脚本命令由本层处理。
                if let Some(action) = group_commands::group_command_action(&env.cmd) {
                    if matches!(
                        env.cmd,
                        CoreCommand::StopScriptGroup
                            | CoreCommand::EmergencyStop
                            | CoreCommand::StopActiveScript
                    ) {
                        startup_queue.cancel();
                    }
                    let prev_recording = snapshot.key_mouse_recording;
                    let result = group_commands::handle_group_command(
                        &env.cmd,
                        &mut snapshot,
                        &raw_hub,
                        &capturer,
                        &pool,
                        &mut frame_seq,
                        &mut dbg_seq,
                        &mut pace,
                        &cv_ocr,
                        &mut trigger_runtime,
                        &mut active_pathing,
                        &mut active_script,
                        &mut next_task_id,
                        &mut group_task_id,
                        &pathing_tx,
                        &script_tx,
                        &dialog_tx,
                        &core,
                        &user_dir,
                        &repos_dir,
                        &repo_tx,
                        &repo_progress_tx,
                        &repo_cancel,
                        &mut group_runner,
                        &mut km_recorder,
                        &persisted_config_path,
                        &previous_config,
                    )
                    .await;
                    if let Err(ref err) = result {
                        core.emit_log(LogLevel::Warn, "ScriptGroup", format!("{action} 失败: {err}"));
                    }
                    let should_publish =
                        result.is_ok() || snapshot.key_mouse_recording != prev_recording;
                    let _ = env.reply.send(result);
                    if should_publish {
                        core.publish_snapshot(Arc::new(snapshot.clone()));
                    }
                    continue;
                }

                let is_explicit_capture_start = matches!(
                    env.cmd,
                    CoreCommand::SetCapturerActive(true) | CoreCommand::LaunchGenshinGame
                );
                let mut result = handle_command(
                    env.cmd,
                    &mut snapshot,
                    &raw_hub,
                    &capturer,
                    &pool,
                    &mut frame_seq,
                    &mut dbg_seq,
                    &mut pace,
                    &cv_ocr,
                    &mut trigger_runtime,
                    &mut active_pathing,
                    &mut next_task_id,
                    &pathing_tx,
                    &core,
                ).await;
                if result.is_ok() {
                    result = persist_config(
                        &persisted_config_path,
                        &previous_config,
                        &snapshot.config,
                        &core,
                    );
                }
                if (!was_preview && snapshot.preview_enabled)
                    || (!was_capturing && snapshot.capturer_active)
                    || previous_config.preview_fps != snapshot.config.preview_fps
                    || previous_config.wgc_readback_mode != snapshot.config.wgc_readback_mode
                    || previous_config.capture_delivery_mode != snapshot.config.capture_delivery_mode
                {
                    pace.reset();
                    frame_arrived_rx = None;
                    latest_frame_hub.clear();
                    next_capture_at = tokio::time::Instant::now();
                }
                if !was_capturing && snapshot.capturer_active {
                    if is_explicit_capture_start {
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
                    }
                } else if was_capturing && !snapshot.capturer_active {
                    game_loading.stop();
                }
                crate::capture_host::sync_capturer_interval(&snapshot, &capturer, &core);
                if let Err(ref err) = result {
                    core.emit_log(LogLevel::Warn, "Core", format!("指令执行失败: {err}"));
                }
                let _ = env.reply.send(result);
                core.publish_snapshot(Arc::new(snapshot.clone()));
                if is_shutdown {
                    break;
                }
                SelectAction::None
            }
            Some(sig) = raw_rx.recv() => SelectAction::Raw(sig),
            Some(finished) = script_rx.recv() => SelectAction::Script(finished),
            Some(pev) = pathing_rx.recv() => SelectAction::Pathing(pev),
            result = async {
                let join = &mut pending_auto_pick.as_mut().expect("guarded job").join;
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut *join).poll(cx)).await
            }, if pending_auto_pick.is_some() => SelectAction::AutoPick(result),
            vision_res = async {
                let join = &mut pending_vision.as_mut().expect("guarded vision").join;
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut *join).poll(cx)).await
            }, if pending_vision.is_some() => SelectAction::Vision(vision_res),
            _ = tokio::time::sleep_until(next_recognition_at.unwrap_or(tokio::time::Instant::now())), if next_recognition_at.is_some() => SelectAction::RecognitionTick,
            res = async {
                let rx = frame_arrived_rx.as_mut().expect("guarded event rx");
                rx.changed().await
            }, if use_event_select => {
                match res {
                    Ok(()) => {
                        // Allow ~6ms jitter margin so 60Hz frames (16.67ms) aren't dropped
                        // when capture_interval=16ms, and 20Hz frames (50ms) aren't dropped either.
                        let event_gate = capture_interval
                            .saturating_sub(Duration::from_millis(6))
                            .max(Duration::from_millis(1));
                        if force_trigger_eval || last_event_capture.elapsed() >= event_gate {
                            last_event_capture = tokio::time::Instant::now();
                            SelectAction::CaptureTick
                        } else {
                            SelectAction::None
                        }
                    }
                    Err(_) => {
                        // WGC session dropped/recreated; fall back to Poll until resubscribed.
                        frame_arrived_rx = None;
                        latest_frame_hub.clear();
                        next_capture_at = tokio::time::Instant::now();
                        SelectAction::None
                    }
                }
            }
            _ = tokio::time::sleep_until(next_capture_at), if capture_needed && !use_event_select => SelectAction::CaptureTick,
            _ = km_poll_interval.tick(), if km_recorder.is_active() => {
                km_recorder.poll_mouse();
                SelectAction::None
            }
            _ = metrics_interval.tick() => {
                snapshot.runtime_metrics = metrics_snapshot(&scheduler, &pipeline);
                if !snapshot.task_state.is_task_active() {
                    cv_ocr.unload_idle_models(Duration::from_secs(120));
                }
                core.publish_snapshot(Arc::new(snapshot.clone()));
                SelectAction::None
            }
        };

        if !matches!(select_action, SelectAction::None) {
            let prev_cfg_for_startup = if matches!(startup_queue.phase, StartupPhase::RunningGroups { .. }) {
                Some(snapshot.config.clone())
            } else {
                None
            };
            let mut ctx = LoopCtx {
                snapshot: &mut snapshot,
                persisted_config_path: &persisted_config_path,
                cv_ocr: &cv_ocr,
                raw_hub: &raw_hub,
                group_runner: &mut group_runner,
                group_task_id: &mut group_task_id,
                pool: &pool,
                trigger_runtime: &mut trigger_runtime,
                capturer: &capturer,
                pathing_tx: &pathing_tx,
                script_tx: &script_tx,
                active_script: &mut active_script,
                active_pathing: &mut active_pathing,
                next_task_id: &mut next_task_id,
                frame_seq: &mut frame_seq,
                dbg_seq: &mut dbg_seq,
                pace: &mut pace,
                next_capture_at: &mut next_capture_at,
                scheduler: &mut scheduler,
                pending_frames: &mut pending_frames,
                pipeline: &mut pipeline,
                last_ui: &mut last_ui,
                last_ui_classification: &mut last_ui_classification,
                pending_auto_pick: &mut pending_auto_pick,
                last_talk_seen_at: &mut last_talk_seen_at,
                last_auto_skip_option_probe: &mut last_auto_skip_option_probe,
                option_first_seen_at: &mut option_first_seen_at,
                game_loading: &mut game_loading,
                last_option_click_at: &mut last_option_click_at,
                last_black_click_at: &mut last_black_click_at,
                last_tp_candidate_click_at: &mut last_tp_candidate_click_at,
                last_tp_teleport_click_at: &mut last_tp_teleport_click_at,
                quick_tp_cooldown_until: &mut quick_tp_cooldown_until,
                skill_cd_state: &mut skill_cd_state,
                last_auto_fishing_launch: &mut last_auto_fishing_launch,
                last_map_mask_probe: &mut last_map_mask_probe,
                cached_map_markers: &mut cached_map_markers,
                km_recorder: &mut km_recorder,
                pending_vision: &mut pending_vision,
                last_preview_sent: &mut last_preview_sent,
                force_trigger_eval: &mut force_trigger_eval,
                last_trigger_enqueue: &mut last_trigger_enqueue,
                latest_frame_hub: &latest_frame_hub,
                auto_pick_matcher_cache: &auto_pick_matcher_cache,
                auto_pick_fast_active_until: &mut auto_pick_fast_active_until,
                last_auto_pick_dispatch: &mut last_auto_pick_dispatch,
                auto_pick_input_in_flight: &auto_pick_input_in_flight,
                startup_cancelled: &mut startup_cancelled,
                finished_non_group_task_id: &mut finished_non_group_task_id,
                core: &core,
            };
            match select_action {
                SelectAction::None => {}
                SelectAction::Raw(sig) => capture_tick::process_raw_signal(sig, &mut ctx).await,
                SelectAction::Script(finished) => {
                    task_events::handle_script_finished(finished, &mut ctx).await;
                }
                SelectAction::Pathing(pev) => {
                    task_events::handle_pathing_event(pev, &mut ctx).await;
                }
                SelectAction::AutoPick(result) => {
                    vision_events::handle_auto_pick_result(result, &mut ctx);
                }
                SelectAction::Vision(vision_res) => {
                    vision_events::handle_vision_result(vision_res, &mut ctx).await;
                }
                SelectAction::RecognitionTick => {
                    recognition_tick::handle_recognition_tick(&mut ctx).await;
                }
                SelectAction::CaptureTick => {
                    capture_tick::handle_capture_tick(
                        preview_period,
                        capture_interval,
                        trigger_interval,
                        triggers_running,
                        &mut ctx,
                    );
                }
            }
            drop(ctx);
            if startup_cancelled {
                startup_cancelled = false;
                startup_queue.cancel();
            }
            let finished_od_id = finished_non_group_task_id.take();
            match &startup_queue.phase {
                StartupPhase::Idle => {}
                StartupPhase::RunningOneDragon { task_id }
                    if finished_od_id == Some(*task_id) =>
                {
                    startup_queue.finish_and_maybe_exit(&core, "一条龙任务已完成");
                }
                StartupPhase::RunningGroups { .. }
                    if !group_runner.is_running()
                        && active_script.is_none()
                        && active_pathing.is_none() =>
                {
                    let prev_cfg = prev_cfg_for_startup.unwrap_or_else(|| snapshot.config.clone());
                    advance_startup_groups(
                        &mut startup_queue,
                        &mut snapshot,
                        &raw_hub,
                        &capturer,
                        &pool,
                        &mut frame_seq,
                        &mut dbg_seq,
                        &mut pace,
                        &cv_ocr,
                        &mut trigger_runtime,
                        &mut active_pathing,
                        &mut active_script,
                        &mut next_task_id,
                        &mut group_task_id,
                        &pathing_tx,
                        &script_tx,
                        &dialog_tx,
                        &core,
                        &user_dir,
                        &repos_dir,
                        &repo_tx,
                        &repo_progress_tx,
                        &repo_cancel,
                        &mut group_runner,
                        &mut km_recorder,
                        &persisted_config_path,
                        &prev_cfg,
                    )
                    .await;
                }
                _ => {}
            }
        }
    }

    if let Some(active) = active_script.take() {
        active.cancel.store(true, std::sync::atomic::Ordering::Release);
        let wait_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while tokio::time::Instant::now() < wait_deadline {
            let remaining = wait_deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(remaining, script_rx.recv()).await {
                Ok(Some(finished)) if finished.id == active.id => break,
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => {
                    core.emit_log(
                        LogLevel::Warn,
                        "Core",
                        "退出时等待 JS 脚本结束超时或通道关闭",
                    );
                    break;
                }
            }
        }
    }
    if let Some(job) = pending_auto_pick.take() {
        job.join.abort();
    }
    if let Some(job) = pending_vision.take() {
        job.join.abort();
    }
    if let Some(mut active) = active_pathing.take() {
        active.request_stop();
        if let Some(join) = active.take_join() {
            let _ = join.join();
        }
    }
    crate::html_mask_host::close_all_and_wait(Duration::from_millis(1500));
    if let Err(err) = trigger_runtime.stop_recording() {
        core.emit_log(LogLevel::Warn, "Replay", format!("保存帧录制失败: {err}"));
    }
    capturer.shutdown();
    drop(raw_hub);
    bgi_input::release_all_keys();
}
