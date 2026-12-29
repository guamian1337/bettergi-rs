#![allow(unused_imports)]
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use bgi_capture::{FrameBufferPool, enumerate_candidate_windows};
use bgi_control::{
    CoreCommand, CoreEndpoint, CoreEvent, CvDebugResult, HotkeyAction, LogLevel, TaskLimitsConfig,
    TaskOutcome, TaskReport, TaskState, UiSnapshot,
};
use bgi_input::{RawInputHub, RawInputSignal};
use bgi_pathing::{LoopPolicy, LoopRunner, PathingHost};
use bgi_task::{
    AUTO_OPEN_CHEST_TICK, AUTO_WOOD_TICK, AutoCookTaskConfig, AutoOpenChestAction,
    AutoOpenChestConfig, AutoOpenChestController, AutoWoodAction, AutoWoodConfig,
    AutoWoodController, AutoWoodObservation as AutoWoodTaskObservation, AutoWoodOcrSample,
    CHARACTER_ATTRIBUTE_MAX_OCR_ATTEMPTS, CharacterAttributeRecognitionStability,
    CharacterAttributeRecognitionState, CookingBarConfig, CookingBarDetector, CookingBarEvent,
    EXPEDITION_MAX_ATTEMPTS, ExpeditionRecognitionStability, ExpeditionRecognitionState,
    FishingConfig, MINING_MAX_ATTEMPTS, MiningRecognitionStability, MiningRecognitionState,
    ONE_KEY_EXPEDITION_TICK, OneKeyExpeditionAction, OneKeyExpeditionConfig,
    OneKeyExpeditionController, OneKeyExpeditionTarget, REWARD_RESULT_MAX_ATTEMPTS,
    RewardClaimAction, RewardClaimConfig, RewardClaimController, RewardClaimFinish,
    RewardClaimMode, RewardKind, RewardResultRecognitionStability, RewardResultRecognitionState,
    TALENT_MAX_OCR_ATTEMPTS, TalentRecognitionStability, TalentRecognitionState,
    WEAPON_MAX_OCR_ATTEMPTS, WeaponRecognitionStability, WeaponRecognitionState, parse_wood_gain,
};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

use crate::capture_host::{
    CapturePaceState, CaptureService, capture_once, capture_raw_frame, close_capturer,
    release_idle_capturer,
};
use crate::combat_vision::CombatVisionState;
use crate::cv_service::CvOcrServices;
use crate::fishing_host::FishingHost;
use crate::mining_host::{MINING_TASK_NAME, MiningHost, MiningRunConfig};
use crate::pathing_host::{CorePathingHost, PathingEvent};
use crate::task_runtime::{ActiveTask, allocate_task_id};


mod cook_reward;
mod dispatch;
mod expedition_chest;
mod probes;
mod salvage;
mod wood_gather;
#[cfg(test)]
mod tests;

pub(crate) use dispatch::handle_command;
use cook_reward::*;
use expedition_chest::*;
use probes::*;
use salvage::*;
use wood_gather::*;

fn ensure_task_inactive(snapshot: &UiSnapshot) -> Result<(), String> {
    if snapshot.task_state.is_task_active() {
        return Err("寻路任务运行或停止期间不能更改抓图/识别会话".to_string());
    }
    Ok(())
}


fn stop_active_pathing(
    snapshot: &mut UiSnapshot,
    active_pathing: &mut Option<ActiveTask>,
    core: &CoreEndpoint,
    reason: &str,
) {
    if let Some(active) = active_pathing.as_ref() {
        active.request_stop();
        if matches!(snapshot.task_state, TaskState::Stopping { .. }) {
            return;
        }
        match &snapshot.task_state {
            TaskState::Pathing {
                task_id,
                task_name,
                current_index,
                total_points,
            } => {
                snapshot.task_state = TaskState::Stopping {
                    task_id: *task_id,
                    task_name: task_name.clone(),
                    current_index: *current_index,
                    total_points: *total_points,
                };
            }
            TaskState::Cooking { task_id, task_name }
            | TaskState::ClaimingRewards { task_id, task_name }
            | TaskState::OpeningChest { task_id, task_name }
            | TaskState::AutoWood { task_id, task_name }
            | TaskState::OneKeyExpedition { task_id, task_name }
            | TaskState::SalvagePreview { task_id, task_name }
            | TaskState::Fishing { task_id, task_name } => {
                snapshot.task_state = TaskState::Stopping {
                    task_id: *task_id,
                    task_name: task_name.clone(),
                    current_index: 0,
                    total_points: 1,
                };
            }
            _ => {}
        }
        let release_inputs = active_pathing
            .as_ref()
            .is_none_or(|task| task.releases_inputs_on_stop());
        if release_inputs {
            std::thread::spawn(bgi_input::release_all_keys);
        }
        core.emit_log(LogLevel::Warn, "Pathing", reason.to_string());
    }
}

pub(crate) async fn stop_and_join_active_pathing(
    snapshot: &mut UiSnapshot,
    active_pathing: &mut Option<ActiveTask>,
    core: &CoreEndpoint,
    reason: &str,
) -> Result<(), String> {
    stop_active_pathing(snapshot, active_pathing, core, reason);
    let join_result = if let Some(mut active) = active_pathing.take() {
        if let Some(join) = active.take_join() {
            tokio::task::spawn_blocking(move || join.join())
                .await
                .map_err(|e| format!("等待寻路线程退出失败: {e}"))
                .and_then(|r| r.map_err(|_| "寻路线程异常退出".to_string()))
        } else {
            Ok(())
        }
    } else {
        Ok(())
    };
    bgi_input::release_all_keys();
    snapshot.task_state = if snapshot.preview_enabled {
        TaskState::Previewing
    } else {
        TaskState::Idle
    };
    join_result
}

pub(crate) fn auto_pick_key_vk(key: &str) -> u16 {
    match key.trim().to_ascii_uppercase().as_str() {
        "E" => 0x45,
        "G" => 0x47,
        _ => 0x46,
    }
}

pub(crate) fn load_auto_pick_config_with_options(
    config: &bgi_control::CoreConfig,
) -> Result<bgi_task::AutoPickConfig, String> {
    let assets = PathBuf::from(&config.assets_dir);
    let user_dir = crate::config_store::user_dir();
    load_auto_pick_config_from_dirs(&assets, &user_dir, config)
}

fn load_pick_lines(path: &std::path::Path) -> Result<Vec<String>, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("读取拾取名单失败 {}: {e}", path.display()))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(ToOwned::to_owned)
        .collect())
}

pub(crate) fn load_auto_pick_config_from_dirs(
    assets: &std::path::Path,
    user_dir: &std::path::Path,
    config: &bgi_control::CoreConfig,
) -> Result<bgi_task::AutoPickConfig, String> {
    let whitelist_path = assets.join("Config/Pick/default_pick_white_lists.json");
    let mut whitelist: Vec<String> = serde_json::from_slice(
        &std::fs::read(&whitelist_path)
            .map_err(|e| format!("读取默认拾取白名单失败 {}: {e}", whitelist_path.display()))?,
    )
    .map_err(|e| format!("解析默认拾取白名单失败: {e}"))?;
    let mut blacklist: Vec<String> = Vec::new();
    // 对齐 C# AutoPickTrigger.cs:130-134：黑名单模式先加载默认黑名单 `default_pick_black_lists.json`（含「称赞」等非采集交互）。
    if config.auto_pick_mode == bgi_control::AutoPickListMode::Blacklist {
        let default_blacklist_path = assets.join("Config/Pick/default_pick_black_lists.json");
        if default_blacklist_path.is_file() {
            let defaults: Vec<String> = serde_json::from_slice(
                &std::fs::read(&default_blacklist_path).map_err(|e| {
                    format!(
                        "读取默认拾取黑名单失败 {}: {e}",
                        default_blacklist_path.display()
                    )
                })?,
            )
            .map_err(|e| format!("解析默认拾取黑名单失败: {e}"))?;
            blacklist.extend(defaults);
        }
    }
    for (file_name, remove) in [
        ("pick_whitelist_mode_pick_lists.txt", false),
        ("pick_whitelist_mode_do_not_pick_lists.txt", true),
    ] {
        let path = user_dir.join(file_name);
        if !path.is_file() {
            continue;
        }
        for item in load_pick_lines(&path)? {
            if remove {
                whitelist.retain(|existing| existing != &item);
            } else if !whitelist.iter().any(|existing| existing == &item) {
                whitelist.push(item);
            }
        }
    }
    // 对齐 C# BetterGI 文件名 `User\pick_black_lists.txt`；仅在其不存在时兼容旧 RS 名 `pick_blacklist_mode_do_not_pick_lists.txt`。
    let csharp_blacklist_path = user_dir.join("pick_black_lists.txt");
    let legacy_rs_blacklist_path = user_dir.join("pick_blacklist_mode_do_not_pick_lists.txt");
    let blacklist_path = if csharp_blacklist_path.is_file() {
        Some(csharp_blacklist_path)
    } else if legacy_rs_blacklist_path.is_file() {
        Some(legacy_rs_blacklist_path)
    } else {
        None
    };
    if let Some(path) = blacklist_path {
        for item in load_pick_lines(&path)? {
            if !blacklist.iter().any(|existing| existing == &item) {
                blacklist.push(item);
            }
        }
    }
    let extra_words = config
        .auto_pick_custom_words
        .split(['\n', '\r', ';', '；', ',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let mode = match config.auto_pick_mode {
        bgi_control::AutoPickListMode::Whitelist => {
            for word in extra_words {
                if !whitelist.iter().any(|existing| existing == word) {
                    whitelist.push(word.to_string());
                }
            }
            bgi_task::AutoPickMode::Whitelist
        }
        bgi_control::AutoPickListMode::Blacklist => {
            for word in extra_words {
                if !blacklist.iter().any(|existing| existing == word) {
                    blacklist.push(word.to_string());
                }
            }
            bgi_task::AutoPickMode::Blacklist
        }
    };
    Ok(bgi_task::AutoPickConfig {
        mode,
        whitelist,
        blacklist,
        allow_fuzzy: config.auto_pick_fuzzy,
        ..Default::default()
    })
}

pub(crate) fn load_auto_pick_config(assets_dir: &str) -> Result<bgi_task::AutoPickConfig, String> {
    let mut cfg = bgi_control::CoreConfig::default();
    cfg.assets_dir = assets_dir.to_string();
    load_auto_pick_config_with_options(&cfg)
}

#[cfg(test)]
mod auto_pick_list_tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("bgi_pick_lists_{tag}_{nonce}"));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_assets(dir: &std::path::Path) {
        let pick_dir = dir.join("Config/Pick");
        std::fs::create_dir_all(&pick_dir).unwrap();
        std::fs::write(
            pick_dir.join("default_pick_white_lists.json"),
            r#"["甜甜花","薄荷"]"#,
        )
        .unwrap();
    }

    #[test]
    fn loads_csharp_pick_black_lists_and_prefers_it_over_legacy_rs_name() {
        let root = temp_dir("csharp");
        let assets = root.join("assets");
        let user_dir = root.join("User");
        setup_assets(&assets);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            user_dir.join("pick_black_lists.txt"),
            "\u{feff}日落果\n  松果  \n",
        )
        .unwrap();
        std::fs::write(
            user_dir.join("pick_blacklist_mode_do_not_pick_lists.txt"),
            "旧项\n",
        )
        .unwrap();
        std::fs::write(user_dir.join("pick_whitelist_mode_pick_lists.txt"), "霓裳花\n").unwrap();
        std::fs::write(
            user_dir.join("pick_whitelist_mode_do_not_pick_lists.txt"),
            "薄荷\n",
        )
        .unwrap();

        let cfg = bgi_control::CoreConfig::default();
        let parsed = load_auto_pick_config_from_dirs(&assets, &user_dir, &cfg).unwrap();
        assert_eq!(parsed.blacklist, vec!["日落果", "松果"]);
        assert!(parsed.whitelist.iter().any(|x| x == "甜甜花"));
        assert!(parsed.whitelist.iter().any(|x| x == "霓裳花"));
        assert!(!parsed.whitelist.iter().any(|x| x == "薄荷"));

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn falls_back_to_legacy_rs_blacklist_when_csharp_file_absent() {
        let root = temp_dir("legacy");
        let assets = root.join("assets");
        let user_dir = root.join("User");
        setup_assets(&assets);
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(
            user_dir.join("pick_blacklist_mode_do_not_pick_lists.txt"),
            "\u{feff}树莓\n",
        )
        .unwrap();

        let cfg = bgi_control::CoreConfig::default();
        let parsed = load_auto_pick_config_from_dirs(&assets, &user_dir, &cfg).unwrap();
        assert_eq!(parsed.blacklist, vec!["树莓"]);

        let _ = std::fs::remove_dir_all(&root);
    }
}

pub(crate) fn sync_standalone_auto_pick(
    snapshot: &UiSnapshot,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    core: &CoreEndpoint,
) {
    let vk = auto_pick_key_vk(&snapshot.config.auto_pick_key);
    if !snapshot.config.pathing_auto_pick {
        trigger_runtime.set_standalone_auto_pick(false, None, vk);
        return;
    }
    match load_auto_pick_config_with_options(&snapshot.config) {
        Ok(cfg) => trigger_runtime.set_standalone_auto_pick(true, Some(cfg), vk),
        Err(error) => {
            trigger_runtime.set_standalone_auto_pick(false, None, vk);
            core.emit_log(
                LogLevel::Warn,
                "AutoPick",
                format!("加载独立自动拾取配置失败: {error}"),
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]

pub(crate) fn spawn_host_task<F>(
    snapshot: &mut UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    thread_name: &str,
    task_name: &str,
    stage: &str,
    runs_requested: u32,
    f: F,
) -> Result<(), String>
where
    F: FnOnce(&mut CorePathingHost) -> Result<u32, String> + Send + 'static,
{
    if active_pathing.is_some() || snapshot.task_state.is_task_active() {
        return Err("已有任务正在执行或停止".into());
    }
    let Some(win) = &snapshot.selected_window else {
        return Err("请先选择目标游戏窗口".into());
    };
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
        mining_limits: crate::mining_host::MiningActionLimits::from(&snapshot.config.task_limits),
        combat_vision: CombatVisionState::new(snapshot.config.enable_e_skill_classify),
        minimap_filter: Default::default(),
    };
    let tx = pathing_tx.clone();
    let task_name_owned = task_name.to_string();
    let stage_owned = stage.to_string();
    trigger_runtime.set_task_mode(true);
    let join = std::thread::Builder::new()
        .name(thread_name.to_string())
        .spawn(move || {
            let started = Instant::now();
            let res = f(&mut host);
            bgi_input::release_all_keys();
            let (outcome, runs_completed, failure) = match res {
                Ok(n) => (TaskOutcome::Success, n, None),
                Err(e) if e.contains("取消") => (TaskOutcome::Cancelled, 0, Some(e)),
                Err(e) => (TaskOutcome::Failed, 0, Some(e)),
            };
            let report = TaskReport {
                task_id,
                task_name: task_name_owned,
                outcome,
                runs_completed,
                runs_requested: runs_requested.max(1),
                current_index: None,
                total_points: runs_requested.max(1) as usize,
                failure,
                stage: stage_owned,
                elapsed_ms: started.elapsed().as_millis() as u64,
            };
            let _ = tx.send(PathingEvent::Finished {
                task_id,
                result: Ok(report),
            });
        })
        .map_err(|e| e.to_string())?;
    *active_pathing = Some(ActiveTask::with_input_policy(task_id, cancel, join, true));
    snapshot.task_state = TaskState::Fighting {
        task_id,
        task_name: task_name.to_string(),
    };
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_raw_signal(
    sig: RawInputSignal,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
) {
    match sig {
        RawInputSignal::KeyObserved {
            vk,
            scan_code,
            extended,
            pressed,
            combo,
        } => {
            if pressed {
                snapshot.last_raw_key = Some(combo.clone());
            }
            core.emit_event(CoreEvent::RawKeyObserved {
                vk,
                scan_code,
                extended,
                pressed,
                combo,
            });
        }
        RawInputSignal::HotkeyCaptured(binding) => {
            snapshot.capturing_hotkey_for = None;
            if let Some(slot) = snapshot
                .config
                .hotkeys
                .iter_mut()
                .find(|b| b.action == binding.action)
            {
                *slot = binding.clone();
            } else {
                snapshot.config.hotkeys.push(binding.clone());
            }
            if let Some(hub) = raw_hub {
                hub.set_bindings(snapshot.config.hotkeys.clone());
            }
            core.emit_log(
                LogLevel::Info,
                "RawInputHub",
                format!(
                    "已绑定热键「{}」-> {}",
                    binding.action.label(),
                    binding.display_combo()
                ),
            );
        }
        RawInputSignal::HotkeyTriggered { action, combo } => {
            core.emit_event(CoreEvent::HotkeyTriggered {
                action,
                combo: combo.clone(),
            });
            core.emit_log(
                LogLevel::Info,
                "Hotkey",
                format!("命中全局热键 [{combo}] -> {}", action.label()),
            );
            match action {
                HotkeyAction::EmergencyStop => {
                    snapshot.preview_enabled = false;
                    stop_active_pathing(snapshot, active_pathing, core, "全局急停中断寻路");
                    std::thread::spawn(bgi_input::release_all_keys);
                }
                HotkeyAction::TogglePreview => {
                    if snapshot.selected_window.is_some() {
                        snapshot.preview_enabled = !snapshot.preview_enabled;
                        if !snapshot.preview_enabled {
                            release_idle_capturer(snapshot, capturer, core);
                        }
                        if !snapshot.task_state.is_task_active() {
                            snapshot.task_state = if snapshot.preview_enabled {
                                TaskState::Previewing
                            } else {
                                TaskState::Idle
                            };
                        }
                    }
                }
                HotkeyAction::StartStopPathing => {
                    if active_pathing.is_some() {
                        stop_active_pathing(snapshot, active_pathing, core, "热键触发停止寻路");
                    } else if let Err(err) = start_basic_pathing_task(
                        snapshot,
                        capturer,
                        pool,
                        cv_ocr,
                        trigger_runtime,
                        active_pathing,
                        next_task_id,
                        pathing_tx,
                        core,
                    ) {
                        core.emit_log(LogLevel::Warn, "Pathing", format!("无法启动寻路: {err}"));
                    }
                }
                HotkeyAction::TestPing => {}
            }
        }
    }
}

