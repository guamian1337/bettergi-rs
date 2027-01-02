#[allow(unused_imports)]
use crate::commands::*;
use super::DispatchCtx;

#[allow(unused_variables)]
pub(super) async fn try_handle(
    cmd: CoreCommand,
    ctx: &mut DispatchCtx<'_>,
) -> Result<Option<CoreCommand>, String> {
    let DispatchCtx {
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
    } = ctx;
    let res: Result<(), String> = match cmd {
        CoreCommand::RefreshWindows => {
            ensure_task_inactive(snapshot)?;
            let pref = snapshot.config.preferred_process.clone();
            let list = tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref))
                .await
                .map_err(|e| e.to_string())?;
            if let Some(sel) = &snapshot.selected_window {
                snapshot.selected_window = list.iter().find(|w| w.hwnd == sel.hwnd).cloned();
            }
            if snapshot.selected_window.is_none() {
                snapshot.selected_window = list
                    .iter()
                    .find(|w| {
                        w.process_name
                            .eq_ignore_ascii_case(&snapshot.config.preferred_process)
                    })
                    .cloned();
            }
            snapshot.available_windows = Arc::new(list);
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("已刷新桌面候选窗口 {} 个", snapshot.available_windows.len()),
            );
            Ok(())
        }
        CoreCommand::SelectWindow { hwnd } => {
            ensure_task_inactive(snapshot)?;
            close_capturer(capturer, core);
            snapshot.selected_window = hwnd.and_then(|id| {
                snapshot
                    .available_windows
                    .iter()
                    .find(|w| w.hwnd == id)
                    .cloned()
            });
            if let Some(w) = &snapshot.selected_window {
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    format!("已绑定窗口: {} ({}x{})", w.title, w.width, w.height),
                );
            } else {
                snapshot.capturer_active = false;
            }
            Ok(())
        }
        CoreCommand::SetCapturerActive(enabled) => {
            if enabled {
                if snapshot.selected_window.is_none() {
                    let pref = snapshot.config.preferred_process.clone();
                    let list =
                        tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref))
                            .await
                            .map_err(|e| e.to_string())?;
                    snapshot.selected_window = list
                        .iter()
                        .find(|w| {
                            w.process_name
                                .eq_ignore_ascii_case(&snapshot.config.preferred_process)
                                || w.process_name.eq_ignore_ascii_case("YuanShen.exe")
                                || w.process_name.eq_ignore_ascii_case("GenshinImpact.exe")
                        })
                        .cloned();
                    snapshot.available_windows = Arc::new(list);
                }
                if snapshot.selected_window.is_none()
                    && snapshot.config.genshin_start.linked_start_enabled
                {
                    let start_cfg = snapshot.config.genshin_start.clone();
                    let log_pub = core.log_publisher();
                    let pref = snapshot.config.preferred_process.clone();
                    let (exe_path, found_win, list) = tokio::task::spawn_blocking(move || {
                        let exe = crate::game_loading::launch_genshin_process(&start_cfg, &log_pub)?;
                        let mut last_list = Vec::new();
                        let mut matched = None;
                        for _ in 0..45 {
                            std::thread::sleep(Duration::from_secs(1));
                            let wins = enumerate_candidate_windows(&pref);
                            if let Some(w) = wins.iter().find(|w| {
                                w.process_name.eq_ignore_ascii_case(&pref)
                                    || w.process_name.eq_ignore_ascii_case("YuanShen.exe")
                                    || w.process_name.eq_ignore_ascii_case("GenshinImpact.exe")
                            }) {
                                matched = Some(w.clone());
                                last_list = wins;
                                break;
                            }
                            last_list = wins;
                        }
                        Ok::<_, String>((exe, matched, last_list))
                    })
                    .await
                    .map_err(|e| e.to_string())??;
                    if snapshot.config.genshin_start.install_path.trim().is_empty() {
                        snapshot.config.genshin_start.install_path =
                            exe_path.to_string_lossy().into_owned();
                    }
                    snapshot.available_windows = Arc::new(list);
                    snapshot.selected_window = found_win;
                }
                let Some(win) = &snapshot.selected_window else {
                    return Err("未找到目标游戏窗口，请先启动游戏或手动选择窗口".to_string());
                };
                snapshot.capturer_active = true;
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    format!("截图器已启动 -> {} ({}x{})", win.title, win.width, win.height),
                );
            } else {
                snapshot.capturer_active = false;
                release_idle_capturer(snapshot, capturer, core);
                core.emit_log(LogLevel::Info, "Capture", "截图器已停止");
            }
            Ok(())
        }
        CoreCommand::SetCaptureMode(mode) => {
            ensure_task_inactive(snapshot)?;
            close_capturer(capturer, core);
            snapshot.config.capture_mode = mode;
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("切换截图后端 -> {}", mode.label()),
            );
            Ok(())
        }
        CoreCommand::SetPreviewEnabled(enabled) => {
            if enabled && snapshot.selected_window.is_none() {
                return Err("请先在「抓图预览」中选择一个目标窗口".to_string());
            }
            snapshot.preview_enabled = enabled;
            if !enabled {
                release_idle_capturer(snapshot, capturer, core);
            }
            if !snapshot.task_state.is_task_active() {
                snapshot.task_state = if enabled {
                    TaskState::Previewing
                } else {
                    TaskState::Idle
                };
            }
            Ok(())
        }
        CoreCommand::SetCaptureNoRender(enabled) => {
            snapshot.config.capture_only_no_render = enabled;
            if enabled {
                core.clear_preview();
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    "已开启「只捕获不渲染」：跳过 BGRA->RGBA 缩放、纹理上传与预览绘制",
                );
            } else {
                core.emit_log(LogLevel::Info, "Capture", "已恢复实时预览画面渲染");
            }
            Ok(())
        }
        CoreCommand::SetPreviewFps(fps) => {
            snapshot.config.preview_fps = fps.clamp(1, 60);
            crate::capture_host::sync_capturer_interval(snapshot, capturer, core);
            Ok(())
        }
        CoreCommand::CaptureSingleFrame => {
            ensure_task_inactive(snapshot)?;
            let res = capture_once(snapshot, capturer, pool, frame_seq, pace, core);
            release_idle_capturer(snapshot, capturer, core);
            res
        }
        CoreCommand::StartFrameRecording(path) => {
            if snapshot.selected_window.is_none() {
                return Err("请先选择目标窗口后再开始录制".into());
            }
            let out_path = trigger_runtime.start_recording(path)?;
            snapshot.frame_recording = true;
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("已开始 AV1 CPU (libsvtav1) 录制: {}", out_path.display()),
            );
            Ok(())
        }
        CoreCommand::StopFrameRecording => {
            let summary = trigger_runtime.stop_recording()?;
            snapshot.frame_recording = false;
            if let Some(summary) = summary {
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    format!(
                        "AV1 录制已保存: {}（已编码 {} 帧，丢弃 {} 帧）",
                        summary.path.display(),
                        summary.frames,
                        summary.dropped_frames
                    ),
                );
            }
            Ok(())
        }
        CoreCommand::StartFrameReplay(path) => {
            ensure_task_inactive(snapshot)?;
            let replay_path = trigger_runtime.set_replay(path)?;
            snapshot.frame_replaying = true;
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("已开始 AV1 回放: {}", replay_path.display()),
            );
            Ok(())
        }
        CoreCommand::StopFrameReplay => {
            trigger_runtime.clear_replay();
            snapshot.frame_replaying = false;
            core.emit_log(LogLevel::Info, "Capture", "已停止 AV1 回放");
            Ok(())
        }
        other => return Ok(Some(other)),
    };
    res.map(|()| None)
}
