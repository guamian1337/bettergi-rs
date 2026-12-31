#![allow(unused_imports)]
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

use crate::capture_host::{
    CapturePaceState, CaptureService, capture_frame, capture_frame_view,
    full_frame_view_to_preview, release_idle_capturer,
};
use crate::commands::{handle_command, handle_raw_signal, stop_and_join_active_pathing};
use crate::cv_service::CvOcrServices;
use crate::pathing_host::PathingEvent;
use crate::script_group::{GroupRunner, Step};
use crate::task_runtime::{ActiveTask, accepts_event};
use crate::trigger_runtime::{AutoPickExecutionContext, TriggerRuntime};
use bgi_task::{
    AUTO_PICK_MAX_OBSERVATION_AGE, FrameScheduler, PipelineMetrics, PipelineStage, UiCategory,
};


mod group_commands;
pub(crate) use group_commands::is_group_command;
mod group_runner;
mod runtime_loop;

use group_runner::advance_group_step;
use runtime_loop::run_core_loop;

struct ActiveScript {
    id: u64,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    _capture_lease: Option<crate::capture_service::CaptureLease>,
}

/// 解析当前 AutoPick 所属任务 ID：`active_pathing` 优先，其次 `active_script`，
/// 两者皆空且开启独立自动拾取时回退到 `STANDALONE_AUTO_PICK_TASK_ID`。
fn resolve_auto_pick_task_id(
    active_pathing: &Option<ActiveTask>,
    active_script: &Option<ActiveScript>,
    snapshot: &UiSnapshot,
) -> Option<u64> {
    active_pathing
        .as_ref()
        .map(|task| task.id)
        .or_else(|| active_script.as_ref().map(|script| script.id))
        .or_else(|| {
            (snapshot.capturer_active && snapshot.config.pathing_auto_pick)
                .then_some(crate::trigger_runtime::STANDALONE_AUTO_PICK_TASK_ID)
        })
}

/// 判断异步 AutoPick OCR 结果是否归属于当前活跃任务（路径、脚本或独立拾取）。
fn accepts_auto_pick_event(
    active_pathing: &Option<ActiveTask>,
    active_script: &Option<ActiveScript>,
    snapshot: &UiSnapshot,
    task_id: u64,
) -> bool {
    resolve_auto_pick_task_id(active_pathing, active_script, snapshot) == Some(task_id)
}

/// 返回当前活跃任务（路径优先，其次脚本）的 `(task_id, cancelled)`；独立拾取模式返回 `None`。
fn active_auto_pick_task(
    active_pathing: &Option<ActiveTask>,
    active_script: &Option<ActiveScript>,
) -> Option<(u64, bool)> {
    active_pathing
        .as_ref()
        .map(|task| {
            (
                task.id,
                task.cancel.load(std::sync::atomic::Ordering::Acquire),
            )
        })
        .or_else(|| {
            active_script.as_ref().map(|script| {
                (
                    script.id,
                    script.cancel.load(std::sync::atomic::Ordering::Acquire),
                )
            })
        })
}

/// 从候选窗口中优先匹配配置进程名，其次匹配国服/国际服原神进程。
fn find_preferred_game_window(
    windows: &[bgi_control::WindowCandidate],
    preferred_process: &str,
) -> Option<bgi_control::WindowCandidate> {
    windows
        .iter()
        .find(|w| w.process_name.eq_ignore_ascii_case(preferred_process))
        .or_else(|| {
            windows.iter().find(|w| {
                w.process_name.eq_ignore_ascii_case("YuanShen.exe")
                    || w.process_name.eq_ignore_ascii_case("GenshinImpact.exe")
            })
        })
        .cloned()
}

fn clear_script_task_state(snapshot: &mut UiSnapshot) {
    if matches!(snapshot.task_state, TaskState::Script { .. }) {
        snapshot.task_state = if snapshot.preview_enabled {
            TaskState::Previewing
        } else {
            TaskState::Idle
        };
    }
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

pub(super) struct RepoAsyncResult {
    pub catalog: bgi_control::RepoCatalogSnapshot,
    pub rescan_local: bool,
    pub toast_log: Option<(LogLevel, String)>,
    pub updated_config_time: Option<u64>,
    pub add_to_group: Option<(String, Vec<bgi_control::BatchScriptGroupProject>)>,
}

pub(super) fn repo_paths_to_batch_items(
    paths: &[String],
    user_dir: &Path,
) -> Vec<bgi_control::BatchScriptGroupProject> {
    let mut items = Vec::new();
    for raw in paths {
        let norm = crate::script_repo::index::normalize_repo_rel_path(raw);
        let Some((cat, rest)) = norm.split_once('/') else {
            continue;
        };
        if cat.eq_ignore_ascii_case("js") {
            let folder_name = rest.split('/').next().unwrap_or(rest).to_string();
            let mut display_name = folder_name.clone();
            let manifest_path = user_dir.join("JsScript").join(&folder_name).join("manifest.json");
            if let Ok(text) = std::fs::read_to_string(manifest_path)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&text)
                && let Some(n) = val.get("name").and_then(serde_json::Value::as_str)
                && !n.trim().is_empty()
            {
                display_name = n.trim().to_string();
            }
            items.push(bgi_control::BatchScriptGroupProject {
                project_type: "Javascript".to_string(),
                folder_name,
                name: display_name,
                js_script_settings: None,
            });
        } else if cat.eq_ignore_ascii_case("pathing") {
            if norm.to_ascii_lowercase().ends_with(".json") {
                let (folder_name, file_name) = match rest.rsplit_once('/') {
                    Some((f, n)) => (f.to_string(), n.to_string()),
                    None => (String::new(), rest.to_string()),
                };
                items.push(bgi_control::BatchScriptGroupProject {
                    project_type: "Pathing".to_string(),
                    folder_name,
                    name: file_name,
                    js_script_settings: None,
                });
            }
        }
    }
    items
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupAction {
    /// 自动绑定窗口（必要时按配置联动启动原神）并开启抓帧。
    StartCapture,
    /// 执行一条龙配置（当前仅单份配置，`config_name` 不匹配时记 Warn 并回退）。
    StartOneDragon { config_name: Option<String> },
    /// 顺序执行一个或多个配置组。
    StartGroups(Vec<String>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartupRequest {
    pub action: Option<StartupAction>,
    pub exit_after: bool,
}

pub fn spawn_core_actor(
    core: CoreEndpoint,
    initial_snapshot: UiSnapshot,
    persisted_config_path: PathBuf,
    startup: StartupRequest,
    quit_fn: Box<dyn FnOnce() + Send>,
) -> CoreHandle {
    let join = std::thread::Builder::new()
        .name("bgi-core-rt".to_string())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("build tokio runtime");
            rt.block_on(run_core_loop(
                core,
                initial_snapshot,
                persisted_config_path,
                startup,
                quit_fn,
            ));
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


fn resolve_pathing_root(snapshot: &UiSnapshot) -> String {
    if !snapshot.config.pathing_dir.is_empty() {
        return snapshot.config.pathing_dir.clone();
    }
    crate::config_store::user_dir()
        .join("AutoPathing")
        .to_string_lossy()
        .into_owned()
}

/// 推进配置组的一步：RunPath 时启动路径任务；Unsupported/Done 时记日志并自动推进。


fn is_complete_assets_dir(dir: &Path) -> bool {
    dir.join("Model").join("PaddleOCR").is_dir()
        && dir.join("Templates").is_dir()
        && dir.join("Config").join("Pick").is_dir()
        && dir.join("Map").join("Teyvat").is_dir()
}

fn has_game_task_assets(dir: &Path) -> bool {
    dir.join("GameTask")
        .join("AutoTrackPath")
        .join("Assets")
        .join("tp.json")
        .is_file()
        && dir
            .join("GameTask")
            .join("AutoLeyLineOutcrop")
            .join("Assets")
            .join("config.json")
            .is_file()
        && dir
            .join("GameTask")
            .join("Common")
            .join("Element")
            .join("Assets")
            .join("Json")
            .join("冒险家协会_蒙德.json")
            .is_file()
}

fn resolve_default_assets_dir() -> Option<PathBuf> {
    let mut candidates = vec![crate::config_store::app_root().join("assets")];
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        candidates.push(exe_dir.join("assets"));
        candidates.push(exe_dir.join("Assets"));
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("assets"));
    }
    let mut fallback = None;
    for candidate in candidates {
        if is_complete_assets_dir(&candidate) {
            if has_game_task_assets(&candidate) {
                return Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
            }
            if fallback.is_none() {
                fallback = Some(std::fs::canonicalize(&candidate).unwrap_or(candidate));
            }
        }
    }
    if let Some(ref dir) = fallback {
        tracing::warn!(
            target: "bgi::core",
            dir = %dir.display(),
            "assets 目录缺少 GameTask 关键文件（tp.json / AutoLeyLineOutcrop / 冒险家协会），部分任务将不可用"
        );
    }
    fallback
}

fn resolve_default_pathing_dir(user_dir: &Path) -> Option<PathBuf> {
    let own = user_dir.join("AutoPathing");
    let _ = std::fs::create_dir_all(&own);
    Some(std::fs::canonicalize(&own).unwrap_or(own))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use bgi_control::UiSnapshot;

    use super::{
        ActiveScript, accepts_auto_pick_event, active_auto_pick_task, has_game_task_assets,
        is_complete_assets_dir, resolve_auto_pick_task_id,
    };
    use crate::task_runtime::ActiveTask;
    use crate::trigger_runtime::STANDALONE_AUTO_PICK_TASK_ID;

    #[test]
    fn auto_pick_task_id_and_acceptance_support_active_script_without_capturer() {
        let cancel = Arc::new(AtomicBool::new(false));
        let active_pathing: Option<ActiveTask> = None;
        let active_script = Some(ActiveScript {
            id: 42,
            cancel: cancel.clone(),
            _capture_lease: None,
        });
        let mut snapshot = UiSnapshot::default();
        snapshot.capturer_active = false;
        snapshot.config.pathing_auto_pick = false;

        assert_eq!(
            resolve_auto_pick_task_id(&active_pathing, &active_script, &snapshot),
            Some(42)
        );
        assert!(accepts_auto_pick_event(
            &active_pathing,
            &active_script,
            &snapshot,
            42
        ));
        assert!(!accepts_auto_pick_event(
            &active_pathing,
            &active_script,
            &snapshot,
            41
        ));
        assert!(!accepts_auto_pick_event(
            &active_pathing,
            &active_script,
            &snapshot,
            STANDALONE_AUTO_PICK_TASK_ID
        ));
        assert_eq!(
            active_auto_pick_task(&active_pathing, &active_script),
            Some((42, false))
        );

        cancel.store(true, Ordering::Release);
        assert_eq!(
            active_auto_pick_task(&active_pathing, &active_script),
            Some((42, true))
        );
    }

    #[test]
    fn auto_pick_task_id_prioritizes_pathing_and_falls_back_to_standalone() {
        let pathing_cancel = Arc::new(AtomicBool::new(false));
        let mut active_pathing = Some(ActiveTask::new(
            10,
            pathing_cancel,
            std::thread::spawn(|| {}),
        ));
        let active_script = Some(ActiveScript {
            id: 42,
            cancel: Arc::new(AtomicBool::new(false)),
            _capture_lease: None,
        });
        let mut snapshot = UiSnapshot::default();

        assert_eq!(
            resolve_auto_pick_task_id(&active_pathing, &active_script, &snapshot),
            Some(10)
        );
        assert!(accepts_auto_pick_event(
            &active_pathing,
            &active_script,
            &snapshot,
            10
        ));
        assert!(!accepts_auto_pick_event(
            &active_pathing,
            &active_script,
            &snapshot,
            42
        ));

        if let Some(mut task) = active_pathing.take()
            && let Some(join) = task.take_join()
        {
            join.join().unwrap();
        }
        let no_script: Option<ActiveScript> = None;
        snapshot.capturer_active = false;
        snapshot.config.pathing_auto_pick = true;
        assert_eq!(
            resolve_auto_pick_task_id(&active_pathing, &no_script, &snapshot),
            None
        );

        snapshot.capturer_active = true;
        assert_eq!(
            resolve_auto_pick_task_id(&active_pathing, &no_script, &snapshot),
            Some(STANDALONE_AUTO_PICK_TASK_ID)
        );
        assert!(accepts_auto_pick_event(
            &active_pathing,
            &no_script,
            &snapshot,
            STANDALONE_AUTO_PICK_TASK_ID
        ));
        assert!(!accepts_auto_pick_event(
            &active_pathing,
            &no_script,
            &snapshot,
            42
        ));
        assert_eq!(active_auto_pick_task(&active_pathing, &no_script), None);
    }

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
        assert!(!has_game_task_assets(&root));

        std::fs::create_dir_all(root.join("GameTask").join("AutoTrackPath").join("Assets")).unwrap();
        std::fs::write(
            root.join("GameTask").join("AutoTrackPath").join("Assets").join("tp.json"),
            "{}",
        )
        .unwrap();
        std::fs::create_dir_all(root.join("GameTask").join("AutoLeyLineOutcrop").join("Assets"))
            .unwrap();
        std::fs::write(
            root.join("GameTask")
                .join("AutoLeyLineOutcrop")
                .join("Assets")
                .join("config.json"),
            "{}",
        )
        .unwrap();
        std::fs::create_dir_all(
            root.join("GameTask")
                .join("Common")
                .join("Element")
                .join("Assets")
                .join("Json"),
        )
        .unwrap();
        std::fs::write(
            root.join("GameTask")
                .join("Common")
                .join("Element")
                .join("Assets")
                .join("Json")
                .join("冒险家协会_蒙德.json"),
            "{}",
        )
        .unwrap();
        assert!(has_game_task_assets(&root));
        let _ = std::fs::remove_dir_all(&root);
    }
}
