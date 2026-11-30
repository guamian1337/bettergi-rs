use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bgi_capture::{CapturedFrame, FrameBufferPool, enumerate_candidate_windows, frame_to_preview};
use bgi_control::{
    CoreCommand, CoreConfig, CoreEndpoint, LogLevel, RuntimeMetricsSnapshot, StageMetricsSnapshot,
    TaskOutcome, TaskState, UiSnapshot,
};
use bgi_input::{RawInputHub, RawInputSignal};
use tokio::sync::mpsc;

use crate::capture_host::{ActiveCapturer, CapturePaceState, capture_frame, release_idle_capturer};
use crate::commands::{handle_command, handle_raw_signal, stop_and_join_active_pathing};
use crate::cv_service::CvOcrServices;
use crate::pathing_host::PathingEvent;
use crate::script_group::{GroupRunner, Step};
use crate::task_runtime::{ActiveTask, accepts_event};
use crate::trigger_runtime::{AutoPickExecutionContext, TriggerRuntime};
use bgi_task::{
    AUTO_PICK_MAX_OBSERVATION_AGE, AutoPickGateState, FrameScheduler, PipelineMetrics,
    PipelineStage, UiCategory,
};

struct ActiveScript {
    id: u64,
    cancel: Arc<std::sync::atomic::AtomicBool>,
}

struct ScriptFinished {
    id: u64,
    result: Result<bgi_script::ScriptOutcome, bgi_script::ScriptError>,
    elapsed_ms: u128,
}

struct PendingAutoPick {
    frame_id: u64,
    frame_size: (u32, u32),
    hwnd: isize,
    task_id: u64,
    observed_at: std::time::Instant,
    join: tokio::task::JoinHandle<Result<(Option<bgi_task::AutoPickPrompt>, Vec<bgi_pathing::OcrHit>), String>>,
    started: std::time::Instant,
    force: bool,
}

struct VisionStepOutput {
    ui: Option<UiCategory>,
    auto_eat: Option<bgi_task::AutoEatObservation>,
    skip_option: Option<(i32, i32, String, Vec<String>)>,
    skip_option_checked: bool,
    black_screen: Option<(i32, i32)>,
    quick_tp: Option<bgi_cv::quick_triggers::QuickTeleportProbe>,
    skill_cd_probe: Option<(usize, Option<f64>)>,
    skill_cd_team: Option<crate::cv_service::SkillCdTeamSnapshot>,
    fishing_entry: bool,
    map_mask_proj: Option<Option<bgi_pathing::BigMapProjection>>,
    elapsed: Duration,
}

fn is_game_foreground(snapshot: &UiSnapshot) -> bool {
    snapshot.selected_window.as_ref().is_some_and(|w| {
        let active = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        !active.is_invalid() && active == windows::Win32::Foundation::HWND(w.hwnd as *mut _)
    })
}

struct PendingVision {
    hwnd: Option<isize>,
    foreground: bool,
    join: tokio::task::JoinHandle<VisionStepOutput>,
}

pub struct CoreHandle {
    join: Option<std::thread::JoinHandle<()>>,
}

impl CoreHandle {
    pub fn join(mut self) {
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

pub fn spawn_core_actor(
    core: CoreEndpoint,
    initial_snapshot: UiSnapshot,
    persisted_config_path: PathBuf,
) -> CoreHandle {
    let join = std::thread::Builder::new()
        .name("bgi-core-rt".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("build tokio runtime");
            rt.block_on(run_core_loop(core, initial_snapshot, persisted_config_path));
        })
        .expect("spawn core thread");

    CoreHandle { join: Some(join) }
}

fn idle_or_previewing(preview_enabled: bool) -> TaskState {
    if preview_enabled {
        TaskState::Previewing
    } else {
        TaskState::Idle
    }
}

fn stage_snapshot(stats: &bgi_task::scheduler::StageStats) -> StageMetricsSnapshot {
    StageMetricsSnapshot {
        samples: stats.samples,
        total_ms: stats.total.as_secs_f32() * 1000.0,
        max_ms: stats.max.as_secs_f32() * 1000.0,
    }
}

fn metrics_snapshot(
    scheduler: &FrameScheduler,
    pipeline: &PipelineMetrics,
) -> RuntimeMetricsSnapshot {
    let stats = scheduler.stats();
    RuntimeMetricsSnapshot {
        submitted: stats.submitted,
        completed: stats.completed,
        dropped: stats.dropped,
        deadline_hits: stats.deadline_hits,
        deadline_misses: stats.deadline_misses,
        deadline_hit_rate: stats.deadline_hit_rate(),
        average_queue_delay_us: stats.average_queue_delay().as_micros() as u64,
        max_queue_delay_us: stats.queue_delay_max_us as u64,
        capture: stage_snapshot(pipeline.stage(PipelineStage::Capture)),
        recognition: stage_snapshot(pipeline.stage(PipelineStage::Recognition)),
        decision: stage_snapshot(pipeline.stage(PipelineStage::Decision)),
        input: stage_snapshot(pipeline.stage(PipelineStage::Input)),
    }
}

fn persist_config(
    path: &Path,
    previous: &CoreConfig,
    current: &CoreConfig,
    core: &CoreEndpoint,
) -> Result<(), String> {
    if previous == current {
        return Ok(());
    }
    crate::config_store::save_config(path, current).map_err(|error| {
        core.emit_log(
            LogLevel::Error,
            "Config",
            format!("设置已在本次运行生效，但保存失败: {error}"),
        );
        error
    })
}

async fn run_core_loop(
    mut core: CoreEndpoint,
    initial_snapshot: UiSnapshot,
    persisted_config_path: PathBuf,
) {
    let mut snapshot = initial_snapshot;

    if snapshot.config.pathing_dir.is_empty() {
        for candidate in [
            r"d:\bgiprro\bettergi-scripts-list\repo\pathing",
            r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\User\AutoPathing",
        ] {
            if PathBuf::from(candidate).is_dir() {
                snapshot.config.pathing_dir = candidate.to_string();
                break;
            }
        }
    }

    if snapshot.config.assets_dir.is_empty() {
        if let Some(found) = resolve_default_assets_dir() {
            snapshot.config.assets_dir = found.to_string_lossy().into_owned();
        }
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
    snapshot.domain_names = crate::domain_leyline::load_domains(Path::new(&snapshot.config.assets_dir))
        .into_iter()
        .map(|d| d.name)
        .collect();

    let mut group_runner = GroupRunner::new(&user_dir);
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
                let group_cmd = match &env.cmd {
                    CoreCommand::RefreshScriptGroups => Some("refresh".to_string()),
                    CoreCommand::RefreshJsScripts => Some("refresh_js".to_string()),
                    CoreCommand::OpenJsScriptDir => Some("open_js_dir".to_string()),
                    CoreCommand::BrowseImportJsScriptDir => Some("browse_import_js".to_string()),
                    CoreCommand::ImportJsScriptDirs { .. } => Some("import_js".to_string()),
                    CoreCommand::SaveJsStandaloneSettings { folder_name, .. } => {
                        Some(format!("save_js_settings:{folder_name}"))
                    }
                    CoreCommand::BrowsePathingDir => Some("browse_pathing_dir".to_string()),
                    CoreCommand::OpenPathingDir => Some("open_pathing_dir".to_string()),
                    CoreCommand::BrowseImportPathingFiles => {
                        Some("browse_import_pathing".to_string())
                    }
                    CoreCommand::ImportPathingFiles { .. } => Some("import_pathing".to_string()),
                    CoreCommand::StartJsScript { folder_name } => {
                        Some(format!("start_js:{folder_name}"))
                    }
                    CoreCommand::StopActiveScript => Some("stop_active_script".to_string()),
                    CoreCommand::StartKeyMouseScript { name } => {
                        Some(format!("start_km:{name}"))
                    }
                    CoreCommand::StartKeyMouseRecording => Some("start_km_rec".to_string()),
                    CoreCommand::StopKeyMouseRecording { .. } => Some("stop_km_rec".to_string()),
                    CoreCommand::StartOneDragon(_) => Some("start_one_dragon".to_string()),
                    CoreCommand::StartScriptGroup { name, from_index } => {
                        Some(format!("start:{name}:{}", from_index.unwrap_or(-1)))
                    }
                    CoreCommand::StopScriptGroup => Some("stop".to_string()),
                    CoreCommand::CreateScriptGroup { name } => Some(format!("create:{name}")),
                    CoreCommand::DeleteScriptGroup { name } => Some(format!("delete:{name}")),
                    CoreCommand::RenameScriptGroup { old_name, new_name } => {
                        Some(format!("rename:{old_name}->{new_name}"))
                    }
                    CoreCommand::DuplicateScriptGroup {
                        source_name,
                        new_name,
                    } => Some(format!("duplicate:{source_name}->{new_name}")),
                    CoreCommand::AddScriptGroupProject { group, name, .. } => {
                        Some(format!("add:{group}/{name}"))
                    }
                    CoreCommand::BatchAddScriptGroupProjects { group, items } => {
                        Some(format!("batch_add:{group}:{}", items.len()))
                    }
                    CoreCommand::ToggleScriptGroupProject { group, index, .. } => {
                        Some(format!("toggle:{group}/{index}"))
                    }
                    CoreCommand::MoveScriptGroupProject {
                        group,
                        index,
                        target_index,
                    } => Some(format!("move:{group}/{index}->{target_index}")),
                    CoreCommand::UpdateScriptGroupProject { group, index, .. } => {
                        Some(format!("update:{group}/{index}"))
                    }
                    CoreCommand::RemoveScriptGroupProject { group, index } => {
                        Some(format!("remove:{group}/{index}"))
                    }
                    _ => None,
                };
                if let Some(action) = group_cmd {
                    let result = match &env.cmd {
                        CoreCommand::RefreshScriptGroups => group_runner
                            .reload()
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                let (js_valid, js_invalid) =
                                    crate::script_group::list_js_scripts_with_diagnostics(
                                        &user_dir,
                                    );
                                snapshot.js_scripts = js_valid;
                                snapshot.invalid_js_scripts = js_invalid;
                                snapshot.key_mouse_scripts =
                                    crate::script_group::list_key_mouse_scripts(&user_dir);
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!(
                                        "已刷新 {} 个配置组、{} 个 JS 脚本、{} 个键鼠宏",
                                        snapshot.script_groups.len(),
                                        snapshot.js_scripts.len(),
                                        snapshot.key_mouse_scripts.len(),
                                    ),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        CoreCommand::RefreshJsScripts => {
                            let (js_valid, js_invalid) =
                                crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
                            snapshot.js_scripts = js_valid;
                            snapshot.invalid_js_scripts = js_invalid;
                            snapshot.key_mouse_scripts =
                                crate::script_group::list_key_mouse_scripts(&user_dir);
                            core.emit_log(
                                LogLevel::Info,
                                "Script",
                                format!(
                                    "已扫描 {} 个 JS 脚本、{} 个键鼠宏（异常 {} 个）",
                                    snapshot.js_scripts.len(),
                                    snapshot.key_mouse_scripts.len(),
                                    snapshot.invalid_js_scripts.len(),
                                ),
                            );
                            Ok(())
                        }
                        CoreCommand::OpenJsScriptDir => {
                            let dir = user_dir.join("JsScript");
                            crate::shell_dialogs::open_dir_in_explorer(&dir).map(|_| {
                                core.emit_log(
                                    LogLevel::Info,
                                    "Script",
                                    format!("已打开 JS 脚本目录: {}", dir.display()),
                                );
                            })
                        }
                        CoreCommand::BrowseImportJsScriptDir => {
                            let tx = dialog_tx.clone();
                            let initial = Some(user_dir.join("JsScript"));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_folder(
                                        "选择 JS 脚本项目文件夹（含 manifest.json）",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(Some(folder))) => {
                                        let _ = tx.send(CoreCommand::ImportJsScriptDirs {
                                            paths: vec![folder.to_string_lossy().into_owned()],
                                        });
                                    }
                                    Ok(Ok(None)) => {}
                                    Ok(Err(e)) => {
                                        log_pub.emit(LogLevel::Warn, "Script", e);
                                    }
                                    Err(e) => {
                                        log_pub.emit(
                                            LogLevel::Warn,
                                            "Script",
                                            format!("文件夹选择线程异常: {e}"),
                                        );
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportJsScriptDirs { paths } => {
                            match crate::script_group::import_js_script_dirs(&user_dir, paths) {
                                Ok(imported) => {
                                    let (js_valid, js_invalid) =
                                        crate::script_group::list_js_scripts_with_diagnostics(
                                            &user_dir,
                                        );
                                    snapshot.js_scripts = js_valid;
                                    snapshot.invalid_js_scripts = js_invalid;
                                    core.emit_log(
                                        LogLevel::Info,
                                        "Script",
                                        format!("已导入 {} 个 JS 脚本: {}", imported.len(), imported.join(", ")),
                                    );
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        CoreCommand::SaveJsStandaloneSettings {
                            folder_name,
                            settings,
                        } => crate::script_group::save_standalone_js_settings(
                            &user_dir,
                            folder_name,
                            settings,
                        )
                        .map(|_| {
                            let (js_valid, js_invalid) =
                                crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
                            snapshot.js_scripts = js_valid;
                            snapshot.invalid_js_scripts = js_invalid;
                            core.emit_log(
                                LogLevel::Info,
                                "Script",
                                format!("已保存 JS 脚本「{folder_name}」参数设置"),
                            );
                        }),
                        CoreCommand::BrowsePathingDir => {
                            let tx = dialog_tx.clone();
                            let initial = (!snapshot.config.pathing_dir.trim().is_empty())
                                .then(|| PathBuf::from(&snapshot.config.pathing_dir));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_folder(
                                        "选择地图追踪路径文件夹",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(Some(folder))) => {
                                        let _ = tx.send(CoreCommand::SetPathingDir(
                                            folder.to_string_lossy().into_owned(),
                                        ));
                                    }
                                    Ok(Ok(None)) => {}
                                    Ok(Err(e)) => log_pub.emit(LogLevel::Warn, "Pathing", e),
                                    Err(e) => log_pub.emit(
                                        LogLevel::Warn,
                                        "Pathing",
                                        format!("目录选择线程异常: {e}"),
                                    ),
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::OpenPathingDir => {
                            let dir = if snapshot.config.pathing_dir.trim().is_empty() {
                                user_dir.join("AutoPathing")
                            } else {
                                PathBuf::from(&snapshot.config.pathing_dir)
                            };
                            crate::shell_dialogs::open_dir_in_explorer(&dir).map(|_| {
                                core.emit_log(
                                    LogLevel::Info,
                                    "Pathing",
                                    format!("已打开路径目录: {}", dir.display()),
                                );
                            })
                        }
                        CoreCommand::BrowseImportPathingFiles => {
                            let tx = dialog_tx.clone();
                            let initial = (!snapshot.config.pathing_dir.trim().is_empty())
                                .then(|| PathBuf::from(&snapshot.config.pathing_dir));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_json_files(
                                        "选择要导入的地图追踪路线 (.json)",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(files)) if !files.is_empty() => {
                                        let paths = files
                                            .into_iter()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .collect();
                                        let _ = tx.send(CoreCommand::ImportPathingFiles { paths });
                                    }
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => log_pub.emit(LogLevel::Warn, "Pathing", e),
                                    Err(e) => log_pub.emit(
                                        LogLevel::Warn,
                                        "Pathing",
                                        format!("文件选择线程异常: {e}"),
                                    ),
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportPathingFiles { paths } => {
                            let dest = if snapshot.config.pathing_dir.trim().is_empty() {
                                let auto_dir = user_dir.join("AutoPathing");
                                snapshot.config.pathing_dir =
                                    auto_dir.to_string_lossy().into_owned();
                                let _ = persist_config(
                                    &persisted_config_path,
                                    &previous_config,
                                    &snapshot.config,
                                    &core,
                                );
                                auto_dir
                            } else {
                                PathBuf::from(&snapshot.config.pathing_dir)
                            };
                            match crate::script_group::import_pathing_files(&dest, paths) {
                                Ok(count) => {
                                    let scan_dir = dest.to_string_lossy().into_owned();
                                    let scanned = tokio::task::spawn_blocking(move || {
                                        bgi_pathing::scan_path_directory(scan_dir, usize::MAX)
                                    })
                                    .await
                                    .unwrap_or_default();
                                    snapshot.paths = scanned;
                                    if snapshot.active_path_file.is_none() {
                                        snapshot.active_path_file =
                                            snapshot.paths.first().map(|p| p.file_path.clone());
                                    }
                                    core.emit_log(
                                        LogLevel::Info,
                                        "Pathing",
                                        format!(
                                            "已导入 {count} 条路线至 {}（当前共 {} 条）",
                                            dest.display(),
                                            snapshot.paths.len()
                                        ),
                                    );
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        CoreCommand::StartJsScript { folder_name } => {
                            if active_script.is_some()
                                || active_pathing.is_some()
                                || snapshot.task_state.is_task_active()
                            {
                                Err("已有任务或脚本正在运行，请先停止".to_string())
                            } else {
                                match crate::script_group::load_standalone_js(
                                    &user_dir,
                                    folder_name,
                                ) {
                                    Ok((project_dir, main, settings)) => advance_group_step(
                                        Step::RunScript {
                                            project_dir,
                                            main,
                                            settings,
                                        },
                                        &mut group_runner,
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
                                        &mut active_script,
                                        &script_tx,
                                        &core,
                                        &mut group_task_id,
                                    )
                                    .await,
                                    Err(e) => Err(e),
                                }
                            }
                        }
                        CoreCommand::StartKeyMouseScript { name } => {
                            if active_script.is_some()
                                || active_pathing.is_some()
                                || snapshot.task_state.is_task_active()
                            {
                                Err("已有任务或脚本正在运行，请先停止".to_string())
                            } else {
                                let km_dir = user_dir.join("KeyMouseScript");
                                let mut path = km_dir.join(name);
                                if !path.is_file() && !name.to_ascii_lowercase().ends_with(".json") {
                                    path = km_dir.join(format!("{name}.json"));
                                }
                                if !path.is_file() {
                                    Err(format!("找不到键鼠脚本: {}", path.display()))
                                } else {
                                    advance_group_step(
                                        Step::RunKeyMouse {
                                            name: name.clone(),
                                            path,
                                        },
                                        &mut group_runner,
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
                                        &mut active_script,
                                        &script_tx,
                                        &core,
                                        &mut group_task_id,
                                    )
                                    .await
                                }
                            }
                        }
                        CoreCommand::StartKeyMouseRecording => {
                            if km_recorder.is_active() {
                                Err("键鼠宏正在录制中".to_string())
                            } else {
                                let hwnd = snapshot
                                    .selected_window
                                    .as_ref()
                                    .map(|w| w.hwnd)
                                    .unwrap_or(0);
                                km_recorder.start(hwnd);
                                snapshot.key_mouse_recording = true;
                                core.emit_log(
                                    LogLevel::Info,
                                    "KeyMouseRecord",
                                    "已开始录制全局键盘与鼠标操作",
                                );
                                Ok(())
                            }
                        }
                        CoreCommand::StopKeyMouseRecording { name } => {
                            if !km_recorder.is_active() {
                                Err("当前未在录制键鼠宏".to_string())
                            } else {
                                match km_recorder.stop_and_save(&user_dir, name.as_deref()) {
                                    Ok(saved) => {
                                        snapshot.key_mouse_recording = false;
                                        snapshot.key_mouse_scripts =
                                            crate::script_group::list_key_mouse_scripts(&user_dir);
                                        core.emit_log(
                                            LogLevel::Info,
                                            "KeyMouseRecord",
                                            format!("已保存键鼠宏: {}", saved.display()),
                                        );
                                        Ok(())
                                    }
                                    Err(e) => {
                                        snapshot.key_mouse_recording = false;
                                        Err(e)
                                    }
                                }
                            }
                        }
                        CoreCommand::StartOneDragon(cfg) => {
                            let cfg = cfg.clone();
                            snapshot.config.one_dragon = cfg.clone();
                            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
                            let user_dir_clone = user_dir.clone();
                            let domain_cfg = snapshot.config.auto_domain.clone();
                            let boss_cfg = snapshot.config.auto_boss.clone();
                            let stygian_cfg = snapshot.config.auto_stygian.clone();
                            let ley_line_cfg = snapshot.config.auto_ley_line.clone();
                            let notif_cfg = snapshot.config.notification.clone();
                            let log_pub = core.log_publisher();
                            let requested = cfg.steps.iter().filter(|s| s.enabled).count().max(1) as u32;
                            let title = format!("一条龙：{}", cfg.profile_name);
                            crate::commands::spawn_host_task(
                                &mut snapshot,
                                &capturer,
                                &pool,
                                &cv_ocr,
                                &mut trigger_runtime,
                                &mut active_pathing,
                                &mut next_task_id,
                                &pathing_tx,
                                "bgi-one-dragon",
                                &title,
                                "one_dragon",
                                requested,
                                move |host| {
                                    crate::daily_suite::run_one_dragon(
                                        host,
                                        &assets_dir,
                                        &user_dir_clone,
                                        &cfg,
                                        &domain_cfg,
                                        &boss_cfg,
                                        &stygian_cfg,
                                        &ley_line_cfg,
                                        &notif_cfg,
                                        &log_pub,
                                    )
                                },
                            )
                        }
                        CoreCommand::StopActiveScript => {
                            if let Some(active) = active_script.take() {
                                active.cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            if group_runner.is_running() {
                                group_runner.stop();
                                group_task_id = None;
                                snapshot.script_group_progress = None;
                            }
                            snapshot.active_script_name = None;
                            trigger_runtime.set_task_mode(false);
                            core.emit_log(LogLevel::Info, "Script", "已请求停止当前脚本");
                            Ok(())
                        }
                        CoreCommand::StopScriptGroup => {
                            if let Some(active) = active_script.take() {
                                active.cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            snapshot.active_script_name = None;
                            group_runner.stop();
                            trigger_runtime.set_task_mode(false);
                            group_task_id = None;
                            snapshot.script_group_progress = None;
                            // 若当前路径任务属于配置组，一并停止。
                            if active_pathing.is_some() {
                                stop_and_join_active_pathing(
                                    &mut snapshot,
                                    &mut active_pathing,
                                    &core,
                                    "配置组已停止",
                                )
                                .await
                                .ok();
                                trigger_runtime.set_task_mode(false);
                            }
                            core.emit_log(LogLevel::Info, "ScriptGroup", "已停止配置组");
                            Ok(())
                        }
                        CoreCommand::StartScriptGroup { name, from_index } => {
                            if active_script.is_some() || active_pathing.is_some() || snapshot.task_state.is_task_active() {
                                Err("已有任务或 JS 脚本在执行，无法启动配置组".to_string())
                            } else {
                                group_runner.set_pathing_root(resolve_pathing_root(&snapshot));
                                match group_runner.start(name, *from_index) {
                                    Ok(step) => {
                                        snapshot.script_group_progress = group_runner.progress();
                                        advance_group_step(
                                            step,
                                            &mut group_runner,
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
                                            &mut active_script,
                                            &script_tx,
                                            &core,
                                            &mut group_task_id,
                                        )
                                        .await
                                    }
                                    Err(error) => Err(error),
                                }
                            }
                        }
                        CoreCommand::CreateScriptGroup { name } => {
                            group_runner
                                .create_group(name)
                                .map(|_| {
                                    snapshot.script_groups = group_runner.summaries();
                                    core.emit_log(
                                        LogLevel::Info,
                                        "ScriptGroup",
                                        format!("已新建配置组「{name}」"),
                                    );
                                })
                                .map_err(|e| e.to_string())
                        }
                        CoreCommand::DeleteScriptGroup { name } => {
                            group_runner
                                .delete_group(name)
                                .map(|_| {
                                    snapshot.script_groups = group_runner.summaries();
                                    core.emit_log(
                                        LogLevel::Info,
                                        "ScriptGroup",
                                        format!("已删除配置组「{name}」"),
                                    );
                                })
                                .map_err(|e| e.to_string())
                        }
                        CoreCommand::RenameScriptGroup { old_name, new_name } => group_runner
                            .rename_group(old_name, new_name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已重命名配置组「{old_name}」->「{new_name}」"),
                                );
                            }),
                        CoreCommand::DuplicateScriptGroup {
                            source_name,
                            new_name,
                        } => group_runner
                            .duplicate_group(source_name, new_name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已复制配置组「{source_name}」->「{new_name}」"),
                                );
                            }),
                        CoreCommand::AddScriptGroupProject {
                            group,
                            project_type,
                            folder_name,
                            name,
                        } => group_runner
                            .add_project(group, project_type, folder_name, name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已往「{group}」添加项目「{name}」（{project_type}）"),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        CoreCommand::BatchAddScriptGroupProjects { group, items } => group_runner
                            .batch_add_projects(group, items)
                            .map(|count| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已批量往「{group}」添加 {count} 个项目"),
                                );
                            }),
                        CoreCommand::ToggleScriptGroupProject {
                            group,
                            index,
                            enabled,
                        } => group_runner
                            .toggle_project(group, *index, *enabled)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                            }),
                        CoreCommand::MoveScriptGroupProject {
                            group,
                            index,
                            target_index,
                        } => group_runner
                            .move_project(group, *index, *target_index)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                            }),
                        CoreCommand::UpdateScriptGroupProject {
                            group,
                            index,
                            run_num,
                            js_script_settings,
                        } => group_runner
                            .update_project(group, *index, *run_num, js_script_settings.clone())
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已更新配置组「{group}」项目 #{index} 设置"),
                                );
                            }),
                        CoreCommand::RemoveScriptGroupProject { group, index } => group_runner
                            .remove_project(group, *index)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已从「{group}」删除项目序号 {index}"),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        _ => Ok(()),
                    };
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

/// 解析配置组 Pathing 项目使用的路径根目录。
fn resolve_pathing_root(snapshot: &UiSnapshot) -> String {
    if !snapshot.config.pathing_dir.is_empty() {
        return snapshot.config.pathing_dir.clone();
    }
    r"d:/bgiprro/better-genshin-impact/BetterGenshinImpact/User/AutoPathing".to_string()
}

/// 推进配置组的一步：RunPath 时启动路径任务；Unsupported/Done 时记日志并自动推进。
#[allow(clippy::too_many_arguments)]
async fn advance_group_step(
    mut step: Step,
    group_runner: &mut GroupRunner,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<bgi_input::RawInputHub>,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    trigger_runtime: &mut TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    active_script: &mut Option<ActiveScript>,
    script_tx: &mpsc::UnboundedSender<ScriptFinished>,
    core: &CoreEndpoint,
    group_task_id: &mut Option<u64>,
) -> Result<(), String> {
    // 非 Pathing 项目：记录日志后自动推进，不占用任务槽。
    loop {
        match step {
            Step::Unsupported { project_type } => {
                core.emit_log(
                    LogLevel::Warn,
                    "ScriptGroup",
                    format!("项目类型 {project_type} 暂不支持，跳过该项"),
                );
                step = group_runner.on_finished(false).unwrap_or(Step::Done);
            }
            Step::RunKeyMouse { name, path } => {
                let Some(window) = snapshot.selected_window.as_ref() else {
                    return Err("执行键鼠脚本前请先绑定游戏窗口".to_string());
                };
                let hwnd = window.hwnd;
                let json = std::fs::read_to_string(&path)
                    .map_err(|e| format!("读取键鼠脚本 {} 失败: {e}", path.display()))?;
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let script_id = *next_task_id;
                *next_task_id += 1;
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                });
                snapshot.active_script_name = Some(format!("键鼠: {name}"));
                trigger_runtime.set_task_mode(true);
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("开始执行键鼠脚本「{name}」"),
                );
                let finished_tx = script_tx.clone();
                tokio::spawn(async move {
                    let started = std::time::Instant::now();
                    let run_res = tokio::task::spawn_blocking(move || {
                        bgi_input::focus_window(hwnd);
                        crate::script_host::play_key_mouse_standalone(hwnd, &cancel, &json)
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                    let outcome = match run_res {
                        Ok(()) => Ok(bgi_script::ScriptOutcome {
                            completed: true,
                            error: None,
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                        Err(err) if err.contains("取消") => Err(bgi_script::ScriptError::Cancelled),
                        Err(err) => Ok(bgi_script::ScriptOutcome {
                            completed: false,
                            error: Some(err),
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                    };
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result: outcome,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::RunShell {
                command,
                disable,
                timeout_secs,
                output,
            } => {
                if disable || command.trim().is_empty() {
                    core.emit_log(
                        LogLevel::Warn,
                        "ScriptGroup",
                        "Shell 任务为空或已被禁用，跳过",
                    );
                    step = group_runner.on_finished(false).unwrap_or(Step::Done);
                    continue;
                }
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let script_id = *next_task_id;
                *next_task_id += 1;
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                });
                snapshot.active_script_name = Some(format!("Shell: {command}"));
                core.emit_log(
                    LogLevel::Info,
                    "Shell",
                    format!("执行 Shell: {command} (超时 {}s)", timeout_secs),
                );
                let finished_tx = script_tx.clone();
                let log_pub = core.log_publisher();
                tokio::spawn(async move {
                    let started = std::time::Instant::now();
                    let mut cmd = tokio::process::Command::new("cmd");
                    cmd.args(["/C", &command]);
                    #[cfg(windows)]
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                    let res = if timeout_secs <= 0 {
                        cmd.spawn()
                            .map(|_child| String::new())
                            .map_err(|e| e.to_string())
                    } else {
                        let deadline = Duration::from_secs(timeout_secs.max(1) as u64);
                        tokio::select! {
                            out = tokio::time::timeout(deadline, cmd.output()) => match out {
                                Ok(Ok(o)) if o.status.success() => {
                                    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
                                }
                                Ok(Ok(o)) => Err(format!(
                                    "Shell 退出码 {:?}: {}",
                                    o.status.code(),
                                    String::from_utf8_lossy(&o.stderr).trim()
                                )),
                                Ok(Err(e)) => Err(e.to_string()),
                                Err(_) => Err(format!("Shell 执行超时 ({timeout_secs}s)")),
                            },
                            _ = async {
                                while !cancel.load(std::sync::atomic::Ordering::Acquire) {
                                    tokio::time::sleep(Duration::from_millis(80)).await;
                                }
                            } => Err("已取消".to_string()),
                        }
                    };
                    if output && let Ok(ref text) = res {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            log_pub.emit(LogLevel::Info, "Shell", trimmed.to_string());
                        }
                    }
                    let outcome = match res {
                        Ok(_) => Ok(bgi_script::ScriptOutcome {
                            completed: true,
                            error: None,
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                        Err(e) if e == "已取消" => Err(bgi_script::ScriptError::Cancelled),
                        Err(e) => Ok(bgi_script::ScriptOutcome {
                            completed: false,
                            error: Some(e),
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                    };
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result: outcome,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::RunScript {
                project_dir,
                main,
                settings,
            } => {
                use crate::script_host::CoreHostKernel;
                use bgi_script::{Engine, QuickJsEngine};

                let script_run = bgi_script::ScriptRun {
                    project_dir: project_dir.clone(),
                    main: main.clone(),
                    settings: match settings {
                        serde_json::Value::Object(map) => {
                            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                        }
                        _ => std::collections::BTreeMap::new(),
                    },
                    cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    allowed_methods: Vec::new(),
                };
                let cancel = script_run.cancel.clone();
                let mut script_kernel = CoreHostKernel::new(
                    core.log_publisher(),
                    project_dir.clone(),
                    cancel.clone(),
                )
                .with_notification_config(snapshot.config.notification.clone());
                if let Some(window) = snapshot.selected_window.as_ref() {
                    script_kernel = script_kernel.with_runtime(
                        window.hwnd,
                        window.process_name.clone(),
                        snapshot.config.restore_focus_on_lost,
                        snapshot.config.capture_mode,
                        capturer.clone(),
                        pool.clone(),
                        cv_ocr.clone(),
                        std::path::PathBuf::from(&snapshot.config.assets_dir),
                        std::path::PathBuf::from(&snapshot.config.pathing_dir),
                        pathing_tx.clone(),
                        trigger_runtime.task_pauses(),
                        trigger_runtime.task_leases(),
                        crate::mining_host::MiningActionLimits::from(&snapshot.config.task_limits),
                        snapshot.config.enable_e_skill_classify,
                    );
                }
                let kernel = std::sync::Arc::new(script_kernel);
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("执行 JS 脚本「{}」", project_dir.display()),
                );
                let script_id = *next_task_id;
                *next_task_id += 1;
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                });
                let script_label = project_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("JS")
                    .to_string();
                snapshot.active_script_name = Some(format!("JS: {script_label}"));
                trigger_runtime.set_task_mode(true);
                match crate::commands::load_auto_pick_config(&snapshot.config.assets_dir) {
                    Ok(config) => trigger_runtime.set_auto_pick_config(Some(config)),
                    Err(error) => {
                        core.emit_log(
                            LogLevel::Warn,
                            "AutoPick",
                            format!("JS 拾取配置加载失败，使用默认配置: {error}"),
                        );
                        trigger_runtime.set_auto_pick_config(Some(Default::default()));
                    }
                }
                let finished_tx = script_tx.clone();
                tokio::spawn(async move {
                    let started = std::time::Instant::now();
                    let result = QuickJsEngine.run(&script_run, kernel).await;
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::Done => {
                let group_name = group_runner.current_group_name().to_string();
                group_runner.stop();
                snapshot.script_group_progress = None;
                *group_task_id = None;
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("配置组「{group_name}」执行结束"),
                );
                if snapshot.config.notification.include_task_events {
                    crate::notifier::notify_async(
                        snapshot.config.notification.clone(),
                        core.log_publisher(),
                        crate::notifier::NotificationPayload::new(
                            "ScriptGroupEnd",
                            "Success",
                            format!("配置组「{group_name}」执行结束"),
                        ),
                    );
                }
                return Ok(());
            }
            Step::RunPath(path) => {
                // 记录即将启动的任务 id，供 Finished 分支识别。
                let requested_id = *next_task_id;
                let previous_file = snapshot.active_path_file.clone();
                snapshot.active_path_file = Some(path.clone());
                let result = handle_command(
                    CoreCommand::StartBasicPathing,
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
                .await;
                snapshot.active_path_file = previous_file;
                if let Err(error) = result {
                    snapshot.active_path_file = Some(path);
                    return Err(error);
                }
                *group_task_id = Some(requested_id);
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
        }
    }
}

fn is_complete_assets_dir(dir: &Path) -> bool {
    dir.join("Model").join("PaddleOCR").is_dir()
        && dir.join("Templates").is_dir()
        && dir.join("Config").join("Pick").is_dir()
        && dir.join("Map").join("Teyvat").is_dir()
}

fn resolve_default_assets_dir() -> Option<PathBuf> {
    let mut nuget_ready_candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        nuget_ready_candidates.push(exe_dir.join("assets"));
        if let Some(repo_root) = exe_dir.parent().and_then(Path::parent) {
            nuget_ready_candidates.push(repo_root.join("assets"));
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        nuget_ready_candidates.push(cwd.join("assets"));
    }
    for candidate in nuget_ready_candidates {
        if is_complete_assets_dir(&candidate) {
            return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    for legacy in [
        r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\bin\Debug\net8.0-windows10.0.22621.0\Assets",
        r"d:\bgiprro\bgi_publish_new\Assets",
        r"Assets",
    ] {
        let p = PathBuf::from(legacy);
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

fn resolve_default_pathing_dir(user_dir: &Path) -> Option<PathBuf> {
    let mut candidates = vec![user_dir.join("AutoPathing")];
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("User").join("AutoPathing"));
    }
    for legacy in [
        r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\User\AutoPathing",
        r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\bin\Debug\net8.0-windows10.0.22621.0\User\AutoPathing",
        r"d:\bgiprro\bgi_publish_new\User\AutoPathing",
    ] {
        candidates.push(PathBuf::from(legacy));
    }
    for candidate in candidates {
        if candidate.is_dir() {
            return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::is_complete_assets_dir;

    #[test]
    fn complete_assets_dir_requires_templates_and_all_nuget_subdirs() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi_complete_assets_{nonce}"));
        std::fs::create_dir_all(root.join("Model").join("PaddleOCR")).unwrap();
        std::fs::create_dir_all(root.join("Templates")).unwrap();
        std::fs::create_dir_all(root.join("Config").join("Pick")).unwrap();
        assert!(!is_complete_assets_dir(&root));

        std::fs::create_dir_all(root.join("Map").join("Teyvat")).unwrap();
        assert!(is_complete_assets_dir(&root));
        let _ = std::fs::remove_dir_all(&root);
    }
}
