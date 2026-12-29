use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CaptureMode, CoreCommand};
use slint::ComponentHandle;

use crate::state_sync::{parse_hotkey_action, sync_logs_to_window};
use crate::{AppWindow, LogsStore, PendingConfirmAction, UiState, CaptureStore, SettingsStore};
use super::{open_confirm_dialog, parse_u32};


pub(super) fn wire_capture_logs(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Capture / CV / Input / Logs ---
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_set_capture_mode(move |idx| {
            let mode = capture_mode_from_idx(idx);
            let mut st = super::try_borrow_state!(st, "capture_logs.set_capture_mode");
            st
                .send_cmd_silent("切换抓屏模式", CoreCommand::SetCaptureMode(mode));
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_set_preview_enabled(move |v| {
            let mut st = super::try_borrow_state!(st, "capture_logs.set_preview_enabled");
            st
                .send_cmd_silent("切换实时预览", CoreCommand::SetPreviewEnabled(v));
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_set_capture_no_render(move |v| {
            let mut st = super::try_borrow_state!(st, "capture_logs.set_capture_no_render");
            st
                .send_cmd_silent("切换后台抓屏模式", CoreCommand::SetCaptureNoRender(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<CaptureStore>().on_set_preview_fps(move || {
            if let Some(w) = w_weak.upgrade() {
                let fps = clamp_preview_fps(&w.global::<CaptureStore>().get_preview_fps());
                let mut st = super::try_borrow_state!(st, "capture_logs.set_preview_fps");
                st
                    .send_cmd_silent("设置预览帧率", CoreCommand::SetPreviewFps(fps));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<CaptureStore>().on_toggle_frame_recording(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.toggle_frame_recording");
            if st.last_snapshot.frame_recording {
                st.send_cmd("停止 AV1 录制", CoreCommand::StopFrameRecording);
            } else if let Some(w) = w_weak.upgrade() {
                st.send_cmd(
                    "开始 AV1 录制",
                    CoreCommand::StartFrameRecording(
                        w.global::<CaptureStore>().get_record_dir_draft().trim().to_string(),
                    ),
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<CaptureStore>().on_toggle_frame_replaying(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.toggle_frame_replaying");
            if st.last_snapshot.frame_replaying {
                st.send_cmd("停止 AV1 回放", CoreCommand::StopFrameReplay);
            } else if let Some(w) = w_weak.upgrade() {
                st.send_cmd(
                    "开始 AV1 回放",
                    CoreCommand::StartFrameReplay(
                        w.global::<CaptureStore>().get_record_dir_draft().trim().to_string(),
                    ),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_begin_hotkey_capture(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                let mut st = super::try_borrow_state!(st, "capture_logs.begin_hotkey_capture");
                st
                    .send_cmd("捕获快捷键", CoreCommand::BeginHotkeyCapture(Some(action)));
            } else {
                tracing::warn!(action_id = %action_id, "unknown hotkey action id");
            }
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_cancel_hotkey_capture(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.cancel_hotkey_capture");
            st
                .send_cmd("取消快捷键捕获", CoreCommand::BeginHotkeyCapture(None));
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_reset_hotkey(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                let mut st = super::try_borrow_state!(st, "capture_logs.reset_hotkey");
                st
                    .send_cmd("重置快捷键", CoreCommand::ResetHotkey { action });
            } else {
                tracing::warn!(action_id = %action_id, "unknown hotkey action id");
            }
        });
    }
    {
        let st = state.clone();
        window.global::<CaptureStore>().on_clear_hotkey(move |action_id| {
            if let Some(action) = parse_hotkey_action(&action_id) {
                let mut st = super::try_borrow_state!(st, "capture_logs.clear_hotkey");
                st.send_cmd_with_ok_toast(
                    "清空快捷键",
                    CoreCommand::ClearHotkey { action },
                    "已清空该快捷键（可点右侧「重置」恢复默认）",
                );
            } else {
                tracing::warn!(action_id = %action_id, "unknown hotkey action id");
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<CaptureStore>().on_reset_all_hotkeys(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "capture_logs.reset_all_hotkeys");
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::ResetAllHotkeys,
                    "确认恢复默认快捷键",
                    "确定将所有快捷键恢复为默认设置吗？自定义修改将被覆盖。",
                    "恢复默认",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<LogsStore>().on_log_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "capture_logs.log_filter_changed");
                let min_rank = w.global::<LogsStore>().get_log_min_level_idx().clamp(0, 3);
                let search_cleared = w.global::<LogsStore>().get_log_filter_text().is_empty();
                let level_changed = st
                    .last_logs_key
                    .as_ref()
                    .is_none_or(|k| k.min_rank != min_rank);
                if level_changed || search_cleared {
                    st.log_filter_due_at = None;
                    sync_logs_to_window(&w, &mut st, true);
                } else {
                    st.log_filter_due_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<LogsStore>().on_clear_logs(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.clear_logs");
            st.logs.clear();
            st.set_toast("已清空当前日志显示（不影响本地日志文件）", false);
            if let Some(w) = w_weak.upgrade() {
                sync_logs_to_window(&w, &mut st, true);
            }
        });
    }
    {
        let st = state.clone();
        window.global::<LogsStore>().on_open_log_dir(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.open_log_dir");
            st
                .send_cmd("打开日志目录", CoreCommand::OpenLogDir);
        });
    }
    {
        let st = state.clone();
        window.global::<SettingsStore>().on_export_diagnostic_bundle(move || {
            let mut st = super::try_borrow_state!(st, "capture_logs.export_diagnostic_bundle");
            st
                .send_cmd("导出诊断包", CoreCommand::ExportDiagnosticBundle);
        });
    }


}

fn capture_mode_from_idx(idx: i32) -> CaptureMode {
    match idx {
        0 => CaptureMode::BitBlt,
        _ => CaptureMode::Wgc,
    }
}

fn clamp_preview_fps(raw: &str) -> u32 {
    parse_u32(raw, 10).clamp(1, 120)
}

#[cfg(test)]
mod tests {
    use super::{capture_mode_from_idx, clamp_preview_fps};
    use bgi_control::CaptureMode;

    #[test]
    fn clamp_preview_fps_defaults_and_clamps_bounds() {
        assert_eq!(clamp_preview_fps("abc"), 10);
        assert_eq!(clamp_preview_fps("0"), 1);
        assert_eq!(clamp_preview_fps(" 60 "), 60);
        assert_eq!(clamp_preview_fps("999"), 120);
    }

    #[test]
    fn capture_mode_from_idx_maps_wgc_and_fallbacks() {
        assert!(matches!(capture_mode_from_idx(1), CaptureMode::Wgc));
        assert!(matches!(capture_mode_from_idx(0), CaptureMode::BitBlt));
        assert!(matches!(capture_mode_from_idx(99), CaptureMode::Wgc));
    }
}


