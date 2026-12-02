#[allow(unused_imports)]
use super::*;

pub(super) async fn run_core_loop(
    mut core: CoreEndpoint,
    initial_snapshot: UiSnapshot,
    persisted_config_path: PathBuf,
) {
    let mut snapshot = initial_snapshot;

    if snapshot.config.assets_dir.is_empty()
        && let Some(found) = resolve_default_assets_dir()
    {
        snapshot.config.assets_dir = found.to_string_lossy().into_owned();
    }

    let cv_ocr = Arc::new(Mutex::new(CvOcrServices::new(
        PathBuf::from(&snapshot.config.assets_dir),
        core.log_publisher(),
        bgi_cv::teyvat_minimap::FineGrayMode::parse(&snapshot.config.map_gray_mode),
    )));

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
    crate::commands::sync_standalone_auto_pick(&snapshot, &mut trigger_runtime, &core);
    let capturer: Arc<Mutex<ActiveCapturer>> = Arc::new(Mutex::new(None));
    let (pathing_tx, mut pathing_rx) = mpsc::unbounded_channel::<PathingEvent>();
    let (script_tx, mut script_rx) = mpsc::unbounded_channel::<ScriptFinished>();
    let mut active_script: Option<ActiveScript> = None;
    let mut active_pathing: Option<ActiveTask> = None;
    let mut next_task_id = 1u64;
    let mut frame_seq = 0u64;
    let mut dbg_seq = 0u64;
    let mut pace = CapturePaceState::new();
    let mut next_capture_at = tokio::time::Instant::now();
    let mut idle_gc_interval = tokio::time::interval(Duration::from_secs(5));
    let mut scheduler = FrameScheduler::new(Duration::from_millis(50), 4);
    let mut pending_frames: VecDeque<(u64, Option<u64>, CapturedFrame, std::time::Instant)> =
        VecDeque::new();
    let mut pipeline = PipelineMetrics::default();
    let mut last_ui = UiCategory::Unknown;
    let mut last_ui_classification = tokio::time::Instant::now() - Duration::from_secs(1);
    let mut pending_auto_pick: Option<PendingAutoPick> = None;
    let mut last_talk_seen_at: Option<std::time::Instant> = None;
    let mut last_auto_skip_option_probe = std::time::Instant::now() - Duration::from_secs(1);
    let mut option_first_seen_at: Option<std::time::Instant> = None;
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
    let auto_pick_matcher_cache = cv_ocr.lock().unwrap().auto_pick_matcher_cache();

    let (dialog_tx, mut dialog_rx) = mpsc::unbounded_channel::<CoreCommand>();

    loop {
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
        let triggers_active = trigger_runtime.has_triggers();
        let trigger_leases = trigger_runtime.lease_status();
        let skill_cd_toggled = prev_skill_cd_enabled != snapshot.config.skill_cd.enabled;
        prev_skill_cd_enabled = snapshot.config.skill_cd.enabled;
        if triggers_active != snapshot.triggers_active
            || trigger_leases != snapshot.trigger_leases
            || skill_cd_toggled
        {
            if (triggers_active && !snapshot.triggers_active) || (skill_cd_toggled && prev_skill_cd_enabled) {
                force_trigger_eval = true;
            }
            snapshot.triggers_active = triggers_active;
            snapshot.trigger_leases = trigger_leases;
            if let Ok(mut cap_guard) = capturer.try_lock() {
                crate::capture_host::sync_capturer_interval(&snapshot, &mut cap_guard, &core);
            }
            core.publish_snapshot(Arc::new(snapshot.clone()));
        }
        let capture_needed = snapshot.preview_enabled
            || snapshot.capturer_active
            || (snapshot.triggers_active && snapshot.task_state.is_task_active())
            || trigger_runtime.is_replaying();
        let preview_period = Duration::from_millis(
            (1000 / snapshot.config.preview_fps.clamp(1, 60)).max(16) as u64,
        );
        let triggers_running = (snapshot.triggers_active || snapshot.config.skill_cd.enabled)
            && (snapshot.capturer_active || snapshot.task_state.is_task_active());
        let preview_interval = if triggers_running || trigger_runtime.is_replaying() {
            if snapshot.preview_enabled {
                preview_period.min(Duration::from_millis(50))
            } else {
                Duration::from_millis(50)
            }
        } else {
            preview_period
        };

        let next_recognition_at = scheduler
            .next_deadline()
            .map(tokio::time::Instant::from_std);

        tokio::select! {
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
                    if let Ok(added) = group_runner.batch_add_projects(&group_name, &items) {
                        snapshot.script_groups = group_runner.summaries();
                        core.emit_log(
                            LogLevel::Info,
                            "ScriptGroup",
                            format!("已同步将 {added} 项加入配置组「{group_name}」"),
                        );
                    }
                }
                if let Some((lvl, msg)) = repo_res.toast_log {
                    core.emit_log(lvl, "ScriptRepo", msg);
                }
                core.publish_snapshot(Arc::new(snapshot.clone()));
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
                        &mut group_runner,
                        &mut km_recorder,
                        &persisted_config_path,
                        &previous_config,
                    )
                    .await;
                    if let Err(ref err) = result {
                        core.emit_log(LogLevel::Warn, "ScriptGroup", format!("{action} 失败: {err}"));
                    }
                    let _ = env.reply.send(result);
                    core.publish_snapshot(Arc::new(snapshot.clone()));
                    continue;
                }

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
                {
                    pace.reset();
                    next_capture_at = tokio::time::Instant::now();
                }
                if let Ok(mut cap_guard) = capturer.try_lock() {
                    crate::capture_host::sync_capturer_interval(&snapshot, &mut cap_guard, &core);
                }
                if let Err(ref err) = result {
                    core.emit_log(LogLevel::Warn, "Core", format!("指令执行失败: {err}"));
                }
                let _ = env.reply.send(result);
                core.publish_snapshot(Arc::new(snapshot.clone()));
                if is_shutdown {
                    break;
                }
            }
            Some(sig) = raw_rx.recv() => {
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
                        group_task_id = None;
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
                    &mut snapshot,
                    &raw_hub,
                    &capturer,
                    &pool,
                    &cv_ocr,
                    &mut trigger_runtime,
                    &mut active_pathing,
                    &mut next_task_id,
                    &pathing_tx,
                    &core,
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
                    next_capture_at = tokio::time::Instant::now();
                }
                core.publish_snapshot(Arc::new(snapshot.clone()));
            }
            Some(finished) = script_rx.recv() => {
                if active_script.as_ref().map(|active| active.id) != Some(finished.id) {
                    continue;
                }
                active_script = None;
                snapshot.active_script_name = None;
                trigger_runtime.set_task_mode(false);
                let success = matches!(&finished.result, Ok(outcome) if outcome.completed && outcome.error.is_none());
                match &finished.result {
                    Ok(outcome) => {
                        if let Some(error) = &outcome.error {
                            core.emit_log(LogLevel::Warn, "ScriptGroup", format!("JS 脚本异常: {error}（{}ms）", finished.elapsed_ms));
                        }
                    }
                    Err(error) => {
                        if matches!(error, bgi_script::ScriptError::Cancelled) {
                            core.emit_log(LogLevel::Info, "ScriptGroup", "JS 脚本已取消");
                        } else {
                            core.emit_log(LogLevel::Warn, "ScriptGroup", format!("JS 脚本失败: {error}（{}ms）", finished.elapsed_ms));
                        }
                    }
                }
                if group_runner.is_running() {
                    let step = group_runner.on_finished(success).unwrap_or(Step::Done);
                    let advance = advance_group_step(
                        step, &mut group_runner, &mut snapshot, &raw_hub, &capturer,
                        &pool, &mut frame_seq, &mut dbg_seq, &mut pace, &cv_ocr,
                        &mut trigger_runtime, &mut active_pathing, &mut next_task_id,
                        &pathing_tx, &mut active_script, &script_tx, &core, &mut group_task_id,
                    ).await;
                    if let Err(error) = advance {
                        core.emit_log(LogLevel::Warn, "ScriptGroup", format!("推进配置组失败: {error}"));
                        group_runner.stop();
                        group_task_id = None;
                        snapshot.script_group_progress = None;
                    }
                }
                core.publish_snapshot(Arc::new(snapshot.clone()));
            }
            Some(pev) = pathing_rx.recv() => {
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
                    PathingEvent::Log { task_id: _, level, message } => {
                        // 不做 accepts_event 过滤：脚本 runFile 的寻路 host 不在
                        // active_pathing 里，过滤会把执行器全部过程日志（卡住/重试/
                        // 失焦恢复）静默吞掉。
                        core.emit_log(level, "Pathing", message);
                    }
                    PathingEvent::SalvagePreviewFinished { task_id, result, preview } => {
                        if !accepts_event(&active_pathing, task_id) {
                            continue;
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
                        {
                            let mut cap_guard = capturer.lock().unwrap();
                            release_idle_capturer(&snapshot, &mut cap_guard, &core);
                            crate::capture_host::sync_capturer_interval(&snapshot, &mut cap_guard, &core);
                        }
                        core.publish_snapshot(Arc::new(snapshot.clone()));
                    }
                    PathingEvent::Finished { task_id, result } => {
                        if !accepts_event(&active_pathing, task_id) {
                            continue;
                        }
                        let stopping = matches!(snapshot.task_state, TaskState::Stopping { .. });
                        if let Some(mut active) = active_pathing.take()
                            && let Some(join) = active.take_join()
                        {
                            let _ = join.join();
                        }
                        // 判断是否是配置组驱动的任务，决定成功后是否推进下一项目。
                        let is_group_task = group_task_id == Some(task_id);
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
                        {
                            let mut cap_guard = capturer.lock().unwrap();
                            release_idle_capturer(&snapshot, &mut cap_guard, &core);
                            crate::capture_host::sync_capturer_interval(&snapshot, &mut cap_guard, &core);
                        }
                        // 配置组：写执行记录并推进下一项。失败或非组任务则结束组。
                        if is_group_task {
                            if !group_success || stopping {
                                group_runner.stop();
                                group_task_id = None;
                                snapshot.script_group_progress = None;
                                core.emit_log(LogLevel::Warn, "ScriptGroup", "配置组因当前项目失败/停止而终止");
                            } else if let Ok(step) = group_runner.on_finished(true) {
                                let advance = advance_group_step(
                                    step, &mut group_runner, &mut snapshot, &raw_hub, &capturer,
                                    &pool, &mut frame_seq, &mut dbg_seq, &mut pace, &cv_ocr,
                                    &mut trigger_runtime, &mut active_pathing, &mut next_task_id,
                                    &pathing_tx, &mut active_script, &script_tx, &core, &mut group_task_id,
                                ).await;
                                if let Err(error) = advance {
                                    core.emit_log(LogLevel::Warn, "ScriptGroup", format!("推进配置组失败: {error}"));
                                    group_runner.stop();
                                    group_task_id = None;
                                    snapshot.script_group_progress = None;
                                }
                            }
                        }
                        core.publish_snapshot(Arc::new(snapshot.clone()));
                    }
                }
            }
            result = async {
                let join = &mut pending_auto_pick.as_mut().expect("guarded job").join;
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut *join).poll(cx)).await
            }, if pending_auto_pick.is_some() => {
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
                            let cancelled = active_pathing.as_ref().is_some_and(|task| {
                                task.cancel.load(std::sync::atomic::Ordering::Acquire)
                            });
                            let picked = if job.force {
                                trigger_runtime.apply_auto_pick_force(
                                    &context,
                                    active_pathing.as_ref().map(|task| task.id),
                                    snapshot.selected_window.as_ref().map(|window| window.hwnd),
                                    cancelled,
                                    &core,
                                )
                            } else {
                                trigger_runtime.apply_auto_pick_hits(
                                    &context,
                                    active_pathing.as_ref().map(|task| task.id),
                                    snapshot.selected_window.as_ref().map(|window| window.hwnd),
                                    hits,
                                    cancelled,
                                    &core,
                                )
                            };
                            if picked > 0 {
                                force_trigger_eval = true;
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
            vision_res = async {
                let join = &mut pending_vision.as_mut().expect("guarded vision").join;
                std::future::poll_fn(|cx| std::pin::Pin::new(&mut *join).poll(cx)).await
            }, if pending_vision.is_some() => {
                let job = pending_vision.take().expect("guarded vision");
                if let Ok(out) = vision_res {
                    pipeline.observe(PipelineStage::Recognition, out.elapsed);
                    let now = std::time::Instant::now();
                    if let Some(ui_cat) = out.ui {
                        last_ui = ui_cat;
                        last_ui_classification = tokio::time::Instant::now();
                    }
                    if last_ui == UiCategory::Talk {
                        last_talk_seen_at = Some(now);
                    }
                    if let Some(obs) = out.auto_eat {
                        trigger_runtime.set_auto_eat_observation(obs);
                    }
                    if snapshot.config.auto_skip && job.foreground {
                        if let Some((cx, cy, reason, ocr_texts)) = out.skip_option {
                            trigger_runtime.set_auto_skip_option_present(true);
                            if !ocr_texts.is_empty() {
                                dbg_seq += 1;
                                snapshot.cv_debug = bgi_control::CvDebugResult {
                                    updated_seq: dbg_seq,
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
                                last_option_click_at = now;
                                option_first_seen_at = None;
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
                            option_first_seen_at = None;
                        }
                        if last_ui != UiCategory::Talk
                            && last_talk_seen_at
                                .is_some_and(|t| t.elapsed() <= Duration::from_secs(8))
                            && last_black_click_at.elapsed() >= Duration::from_millis(1200)
                            && let Some((bx, by)) = out.black_screen
                            && let Some(hwnd_val) = job.hwnd
                            && bgi_input::mouse_left_click_client_checked(hwnd_val, bx, by)
                        {
                            last_black_click_at = now;
                            core.emit_log(LogLevel::Info, "AutoSkip", "自动剧情：点击黑屏过场");
                        }
                    } else {
                        trigger_runtime.set_auto_skip_option_present(false);
                        option_first_seen_at = None;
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
                                    cached_map_markers =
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
                        last_auto_fishing_launch = now;
                        core.emit_log(
                            LogLevel::Info,
                            "AutoFishing",
                            "实时触发器检测到钓鱼界面，自动启动钓鱼控制",
                        );
                        if let Err(err) = handle_command(
                            CoreCommand::StartFishing {
                                dry_run: snapshot.config.fishing_dry_run,
                            },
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
                            last_tp_candidate_click_at = None;
                        }
                        if probe.in_big_map && wall_now >= quick_tp_cooldown_until {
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
                                    last_tp_teleport_click_at = clicked_at;
                                    last_tp_candidate_click_at = None;
                                    quick_tp_cooldown_until =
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
                                    last_tp_candidate_click_at = Some(clicked_at);
                                    quick_tp_cooldown_until = clicked_at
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
            _ = tokio::time::sleep_until(next_recognition_at.unwrap_or(tokio::time::Instant::now())), if next_recognition_at.is_some() => {
                let now = std::time::Instant::now();
                if let Some(ticket) = scheduler.poll(now) {
                    let position = pending_frames
                        .iter()
                        .position(|(frame_id, _, _, _)| *frame_id == ticket.frame_id)
                        .expect("scheduled frame is retained");
                    let (_, captured_task_id, frame, captured_at) =
                        pending_frames.remove(position).unwrap();
                    let decision_started = std::time::Instant::now();
                    let game_hwnd = snapshot.selected_window.as_ref().map(|w| w.hwnd);
                    let game_foreground = is_game_foreground(&snapshot);
                    if last_ui == UiCategory::Talk {
                        last_talk_seen_at = Some(now);
                    }
                    match trigger_runtime.dispatch(
                        ticket.frame_id,
                        &frame,
                        &snapshot,
                        last_ui,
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

                    let want_ui_classify = last_ui_classification.elapsed() >= Duration::from_millis(250);
                    let want_auto_eat = snapshot.config.auto_eat && game_foreground;
                    let want_skip_options = snapshot.config.auto_skip
                        && game_foreground
                        && last_ui == UiCategory::Talk
                        && (snapshot.config.auto_skip_option_mode
                            != bgi_control::AutoSkipOptionMode::Disabled
                            || !snapshot.config.auto_skip_custom_options.trim().is_empty())
                        && last_auto_skip_option_probe.elapsed() >= Duration::from_millis(250);
                    let want_black_screen = snapshot.config.auto_skip
                        && game_foreground
                        && last_ui != UiCategory::Talk
                        && last_talk_seen_at.is_some_and(|t| t.elapsed() <= Duration::from_secs(8))
                        && last_black_click_at.elapsed() >= Duration::from_millis(1200);
                    let want_quick_tp = pending_vision.is_none()
                        && std::time::Instant::now() >= quick_tp_cooldown_until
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
                        && !snapshot.task_state.is_task_active()
                        && in_gameplay
                        && !frame.reused
                    {
                        skill_cd_state.push_frame_crop(
                            crate::skill_cd::extract_e_cooldown_crop_from_raw(
                                frame.data.as_slice(),
                                frame.width,
                                frame.height,
                                frame.format.is_bgr24(),
                            ),
                        );
                    }
                    skill_cd_state.advance_and_poll_input(
                        snapshot.config.skill_cd.enabled,
                        snapshot.task_state.is_task_active(),
                        in_gameplay,
                        game_foreground,
                        (frame.width, frame.height),
                        &snapshot.config.skill_cd,
                    );
                    let want_skill_cd_team = skill_cd_state.should_sync_team(
                        snapshot.config.skill_cd.enabled,
                        snapshot.task_state.is_task_active(),
                        in_gameplay,
                        game_foreground,
                    );
                    let want_auto_fishing_probe = trigger_runtime.take_auto_fishing_request()
                        && snapshot.config.auto_fishing_trigger
                        && game_foreground
                        && !snapshot.task_state.is_task_active()
                        && active_script.is_none()
                        && last_auto_fishing_launch.elapsed() >= Duration::from_secs(3);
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
                            (frame.width, frame.height),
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
                            last_auto_skip_option_probe = now;
                        }
                        if want_skill_cd_team {
                            skill_cd_state.mark_team_sync_started();
                        }
                        if want_map_mask {
                            last_map_mask_probe = now;
                        }
                        let cv = cv_ocr.clone();
                        let data = frame.data.as_slice().to_vec();
                        let width = frame.width;
                        let height = frame.height;
                        let is_bgr24 = frame.format.is_bgr24();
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
                                let Ok(mut guard) = cv.try_lock() else {
                                    return VisionStepOutput {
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
                                        elapsed: started.elapsed(),
                                    };
                                };
                                let ui = want_ui_classify.then(|| {
                                    guard.classify_ui_step(&data, width, height, is_bgr24)
                                });
                                let auto_eat = want_auto_eat.then(|| {
                                    guard.detect_auto_eat_step(&data, width, height, is_bgr24)
                                });
                                let skip_option = if want_skip_options {
                                    guard.detect_auto_skip_option_target(
                                        &data,
                                        width,
                                        height,
                                        is_bgr24,
                                        option_mode,
                                        &custom_kws,
                                    )
                                } else {
                                    None
                                };
                                let black_screen = if want_black_screen {
                                    guard.detect_auto_skip_black_screen(&data, width, height, is_bgr24)
                                } else {
                                    None
                                };
                                let quick_tp = if want_quick_tp {
                                    guard
                                        .detect_quick_teleport_step(&data, width, height, is_bgr24)
                                        .ok()
                                } else {
                                    None
                                };
                                let skill_cd_team = if want_skill_cd_team {
                                    guard
                                        .detect_skill_cd_team_step(&data, width, height, is_bgr24)
                                        .ok()
                                } else {
                                    None
                                };
                                let skill_cd_probe = if let Some(probe) = skill_cd_probe_req {
                                    let ocr_cd = if probe.source
                                        == crate::skill_cd::SkillCdProbeSource::Switch
                                        && let Some(crop_data) = probe.pre_switch_e_crop
                                        && let Some(crop_mat) = crop_data.to_mat()
                                    {
                                        crate::skill_cd::ocr_e_cooldown_from_crop(
                                            &mut guard, &crop_mat,
                                        )
                                    } else {
                                        bgi_cv::matchers::frame_to_bgr_mat(
                                            &data, width, height, is_bgr24,
                                        )
                                        .ok()
                                        .and_then(|mat| {
                                            crate::skill_cd::ocr_e_cooldown_from_bgr(
                                                &mut guard, &mat,
                                            )
                                        })
                                    };
                                    Some((probe.slot, ocr_cd))
                                } else {
                                    None
                                };
                                let fishing_entry = if want_auto_fishing_probe {
                                    guard
                                        .detect_fishing_step(&data, width, height, is_bgr24)
                                        .ok()
                                        .is_some_and(|obs| obs.in_fishing)
                                } else {
                                    false
                                };
                                let map_mask_proj = if want_map_mask {
                                    let is_big_map = quick_tp
                                        .as_ref()
                                        .map(|p| p.in_big_map)
                                        .unwrap_or_else(|| {
                                            guard
                                                .detect_quick_teleport_step(
                                                    &data, width, height, is_bgr24,
                                                )
                                                .ok()
                                                .is_some_and(|p| p.in_big_map)
                                        });
                                    if is_big_map {
                                        let proj = guard
                                            .locate_bigmap_step(&data, width, height, is_bgr24)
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
                        pending_vision = Some(PendingVision {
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
                        let width = frame.width;
                        let height = frame.height;
                        let is_bgr24 = frame.format.is_bgr24();
                        let started = std::time::Instant::now();
                        let force = trigger_runtime.take_auto_pick_force();
                        let rec_only = snapshot.config.auto_pick_rec_only;
                        let cv = cv_ocr.clone();
                        let matcher_cache = auto_pick_matcher_cache.clone();
                        let join = tokio::spawn(async move {
                            tokio::task::spawn_blocking(move || {
                                let bytes = frame.data.as_slice();
                                let (obs, fast_crop) = {
                                    let mut cache_guard = matcher_cache.lock().unwrap();
                                    if cache_guard.is_none() {
                                        let matcher =
                                            cv.lock().unwrap().clone_auto_pick_matcher()?;
                                        *cache_guard = Some(matcher);
                                    }
                                    let matcher = cache_guard.as_ref().unwrap();
                                    if force || !rec_only {
                                        (
                                            matcher
                                                .observe_frame(bytes, width, height, is_bgr24)
                                                .map_err(|e| e.to_string())?,
                                            None,
                                        )
                                    } else {
                                        matcher
                                            .observe_frame_with_ocr_crop(
                                                bytes, width, height, is_bgr24,
                                            )
                                            .map_err(|e| e.to_string())?
                                    }
                                };
                                if force {
                                    Ok((obs.prompt, Vec::new()))
                                } else if let Some(prompt) = obs.prompt {
                                    let hits = if let Some(crop) = fast_crop
                                        && let Some(rec_bgr) = crop.rec_only_bgr
                                    {
                                        cv.lock().unwrap().ocr_rec_only_auto_pick_step(
                                            &rec_bgr,
                                            crop.center_x,
                                            crop.center_y,
                                        )?
                                    } else {
                                        let roi = prompt.text_roi;
                                        cv.lock().unwrap().ocr_roi_step_with_level(
                                            bytes,
                                            width,
                                            height,
                                            is_bgr24,
                                            roi.x0,
                                            roi.y0,
                                            roi.x1,
                                            roi.y1,
                                            LogLevel::Debug,
                                        )?
                                    };
                                    Ok((Some(prompt), hits))
                                } else {
                                    Ok((None, Vec::new()))
                                }
                            })
                            .await
                            .map_err(|e| format!("实时拾取 OCR 线程失败: {e}"))?
                        });
                        pending_auto_pick = Some(PendingAutoPick {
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
            _ = tokio::time::sleep_until(next_capture_at), if capture_needed => {
                let capture_started = std::time::Instant::now();
                let now = tokio::time::Instant::now();
                next_capture_at = if now.duration_since(next_capture_at) > preview_interval.saturating_mul(2) {
                    now + preview_interval
                } else {
                    next_capture_at + preview_interval
                };
                let captured = if trigger_runtime.is_replaying() {
                    trigger_runtime.next_frame()
                } else if let Ok(mut cap_guard) = capturer.try_lock() {
                    capture_frame(
                        &mut snapshot,
                        &mut cap_guard,
                        &pool,
                        &mut frame_seq,
                        &mut pace,
                        &core,
                    )
                } else {
                    Ok(None)
                };
                match captured {
                    Ok(Some((seq, frame))) => {
                        pipeline.observe(PipelineStage::Capture, capture_started.elapsed());
                        if !frame.reused
                            && snapshot.preview_enabled
                            && !snapshot.config.capture_only_no_render
                        {
                            if last_preview_sent.elapsed()
                                >= preview_period.saturating_sub(Duration::from_millis(2))
                            {
                                last_preview_sent = tokio::time::Instant::now();
                                core.publish_preview(frame_to_preview(
                                    seq,
                                    &frame,
                                    960,
                                    540,
                                    snapshot.capture_stats.last_capture_ms,
                                ));
                            }
                        }
                        if snapshot.preview_enabled
                            && pace.last_stats_publish.elapsed() >= Duration::from_millis(500)
                        {
                            pace.last_stats_publish = std::time::Instant::now();
                            core.publish_snapshot(Arc::new(snapshot.clone()));
                        }
                        if (snapshot.triggers_active || snapshot.config.skill_cd.enabled)
                            && (!frame.reused || force_trigger_eval)
                            && (snapshot.capturer_active || snapshot.task_state.is_task_active())
                        {
                            let enqueued_at = std::time::Instant::now();
                            let deadline = enqueued_at + scheduler.interval();
                            if let Err(error) = scheduler.submit_immediate(seq, deadline, enqueued_at) {
                                core.emit_log(
                                    LogLevel::Debug,
                                    "Scheduler",
                                    format!("丢弃触发帧 {seq}: {error}"),
                                );
                            } else {
                                force_trigger_eval = false;
                                let task_id = active_pathing.as_ref().map(|task| task.id).or_else(|| {
                                    (snapshot.capturer_active && snapshot.config.pathing_auto_pick)
                                        .then_some(
                                            crate::trigger_runtime::STANDALONE_AUTO_PICK_TASK_ID,
                                        )
                                });
                                pending_frames.push_back((seq, task_id, frame, capture_started));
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
            _ = km_poll_interval.tick(), if km_recorder.is_active() => {
                km_recorder.poll_mouse();
            }
            _ = idle_gc_interval.tick() => {
                snapshot.runtime_metrics = metrics_snapshot(&scheduler, &pipeline);
                core.publish_snapshot(Arc::new(snapshot.clone()));
                let unloaded = {
                    let mut guard = cv_ocr.lock().unwrap();
                    guard.unload_idle()
                };
                if !unloaded.is_empty() {
                    core.emit_log(
                        LogLevel::Info,
                        "IdleUnload",
                        format!("空闲超时已自动卸载缓存: {}", unloaded.join(", ")),
                    );
                }
            }
        }
    }

    if let Some(mut active) = active_pathing.take() {
        active.request_stop();
        if let Some(join) = active.take_join() {
            let _ = join.join();
        }
    }
    if let Err(err) = trigger_runtime.stop_recording() {
        core.emit_log(LogLevel::Warn, "Replay", format!("保存帧录制失败: {err}"));
    }
    if let Ok(mut guard) = capturer.lock() {
        *guard = None;
    }
    drop(raw_hub);
    bgi_input::release_all_keys();
}
