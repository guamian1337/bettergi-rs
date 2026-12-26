use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, NotificationConfig, TaskLimitsConfig};
use slint::ComponentHandle;

use crate::{AppWindow, UiState, SettingsStore};
use super::{parse_i32, parse_u64, parse_u8, parse_usize};


pub(super) fn wire_settings(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Settings ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<SettingsStore>().on_save_general_settings(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "settings.save_general_settings");
                let cur_cfg = st.last_snapshot.config.clone();
                let proc_name = w.global::<SettingsStore>().get_preferred_process().trim().to_string();
                if !proc_name.is_empty() && proc_name != cur_cfg.preferred_process {
                    st.send_cmd_silent("保存首选游戏进程", CoreCommand::SetPreferredProcess(proc_name));
                }
                let assets_dir = w.global::<SettingsStore>().get_assets_dir().trim().to_string();
                if assets_dir != cur_cfg.assets_dir {
                    st.send_cmd_silent("保存资源目录", CoreCommand::SetAssetsDir(assets_dir));
                }
                let restore = w.global::<SettingsStore>().get_restore_focus_on_lost();
                if restore != cur_cfg.restore_focus_on_lost {
                    st.send_cmd_silent("保存失焦自动激活", CoreCommand::SetRestoreFocusOnLost(restore));
                }
                let render_mode = ui_render_mode_from_idx(w.global::<SettingsStore>().get_ui_render_mode_idx());
                let cur_render_mode = cur_cfg.ui_render_mode.trim().to_ascii_lowercase();
                if render_mode != cur_render_mode {
                    st.send_cmd_silent(
                        "保存界面渲染方式",
                        CoreCommand::SetUiRenderMode(render_mode.to_string()),
                    );
                }
                let readback_mode =
                    wgc_readback_mode_from_idx(w.global::<SettingsStore>().get_wgc_readback_mode_idx());
                let cur_readback_mode = cur_cfg.wgc_readback_mode.trim().to_ascii_lowercase();
                if readback_mode != cur_readback_mode {
                    st.send_cmd_silent(
                        "保存抓屏缓冲策略",
                        CoreCommand::SetWgcReadbackMode(readback_mode.to_string()),
                    );
                }
                let ocr_backend = ocr_backend_from_idx(w.global::<SettingsStore>().get_ocr_backend_idx());
                let cur_ocr_backend = cur_cfg.ocr_backend.trim().to_ascii_lowercase();
                if ocr_backend != cur_ocr_backend {
                    st.send_cmd_silent(
                        "保存文字识别引擎",
                        CoreCommand::SetOcrBackend(ocr_backend.to_string()),
                    );
                }
                let opencv_threads =
                    opencv_threads_from_idx(w.global::<SettingsStore>().get_opencv_threads_idx());
                if opencv_threads != cur_cfg.opencv_threads {
                    st.send_cmd_silent(
                        "保存 OpenCV 并行线程数",
                        CoreCommand::SetOpenCvThreads(opencv_threads),
                    );
                }
                let zoom_wheel_ms = map_zoom_wheel_interval_from_idx(
                    w.global::<SettingsStore>().get_map_zoom_wheel_speed_idx(),
                );
                if zoom_wheel_ms != cur_cfg.map_zoom_wheel_interval_ms {
                    st.send_cmd_silent(
                        "保存大地图滚轮速度",
                        CoreCommand::SetMapZoomWheelIntervalMs(zoom_wheel_ms),
                    );
                }
                let e_cls = w.global::<SettingsStore>().get_enable_e_skill_classify();
                if e_cls != cur_cfg.enable_e_skill_classify {
                    st.send_cmd_silent("保存 E 技能冷却识别", CoreCommand::SetEnableESkillClassify(e_cls));
                }
            }
        });
    }
    {
        let st = state.clone();
        window.global::<SettingsStore>().on_toggle_telemetry(move |v| {
            let mut st = super::try_borrow_state!(st, "settings.toggle_telemetry");
            st
                .send_cmd_silent("切换全量诊断日志录制", CoreCommand::SetTelemetryJsonlEnabled(v));
        });
    }
    {
        let st = state.clone();
        window
            .global::<SettingsStore>()
            .on_toggle_debug_waypoint_screenshots(move |v| {
                let mut st = super::try_borrow_state!(st, "settings.toggle_debug_waypoint_screenshots");
                st.send_cmd_silent(
                    "切换点位截图保存",
                    CoreCommand::SetDebugSaveWaypointScreenshots(v),
                );
            });
    }
    {
        let st = state.clone();
        window.global::<SettingsStore>().on_open_traces_dir(move || {
            let mut st = super::try_borrow_state!(st, "settings.open_traces_dir");
            st
                .send_cmd("打开诊断目录", CoreCommand::OpenTracesDir);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<SettingsStore>().on_save_task_limits(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "settings.save_task_limits");
                let mut lim: TaskLimitsConfig = st.last_snapshot.config.task_limits.clone();
                lim.reward_claim_max_clicks = parse_usize(&w.global::<SettingsStore>().get_limit_reward_clicks(), 30);
                lim.reward_claim_timeout_ms = parse_u64(&w.global::<SettingsStore>().get_limit_reward_timeout(), 30_000);
                lim.auto_open_chest_timeout_ms = parse_u64(&w.global::<SettingsStore>().get_limit_chest_timeout(), 60_000);
                lim.auto_wood_total_timeout_ms = parse_u64(&w.global::<SettingsStore>().get_limit_wood_timeout(), 120_000);
                lim.fishing_total_timeout_ms = parse_u64(&w.get_limit_fishing_timeout(), 300_000);
                lim.mining_total_timeout_ms = parse_u64(&w.global::<SettingsStore>().get_limit_mining_timeout(), 180_000);
                lim.mining_max_shots = parse_u8(&w.global::<SettingsStore>().get_limit_mining_shots(), 3);
                st.send_cmd_silent("保存任务超时与上限", CoreCommand::SetTaskLimits(lim));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<SettingsStore>().on_save_notification_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "settings.save_notification_config");
                let mut n: NotificationConfig = st.last_snapshot.config.notification.clone();
                n.allow_js_http = w.global::<SettingsStore>().get_notify_allow_js_http();
                n.js_notification_enabled = w.global::<SettingsStore>().get_notify_js_enabled();
                n.include_task_events = w.global::<SettingsStore>().get_notify_include_task_events();
                n.server_time_offset_minutes = parse_i32(&w.global::<SettingsStore>().get_notify_server_tz_offset(), 480);
                n.webhook_enabled = w.global::<SettingsStore>().get_notify_webhook_enabled();
                n.webhook_endpoint = w.global::<SettingsStore>().get_notify_webhook_url().trim().to_string();
                n.discord_enabled = w.global::<SettingsStore>().get_notify_discord_enabled();
                n.discord_webhook_url = w.global::<SettingsStore>().get_notify_discord_url().trim().to_string();
                n.feishu_enabled = w.global::<SettingsStore>().get_notify_feishu_enabled();
                n.feishu_webhook_url = w.global::<SettingsStore>().get_notify_feishu_url().trim().to_string();
                n.bark_enabled = w.global::<SettingsStore>().get_notify_bark_enabled();
                n.bark_api_endpoint = w.global::<SettingsStore>().get_notify_bark_endpoint().trim().to_string();
                n.bark_device_keys = w.global::<SettingsStore>().get_notify_bark_keys().trim().to_string();
                n.telegram_enabled = w.global::<SettingsStore>().get_notify_telegram_enabled();
                n.telegram_bot_token = w.global::<SettingsStore>().get_notify_telegram_token().trim().to_string();
                n.telegram_chat_id = w.global::<SettingsStore>().get_notify_telegram_chat_id().trim().to_string();
                st.send_cmd_silent("保存通知设置", CoreCommand::SetNotificationConfig(n));
            }
        });
    }
    {
        let st = state.clone();
        window.global::<SettingsStore>().on_test_notification(move |ch| {
            let channel = ch.trim().to_string();
            let mut st = super::try_borrow_state!(st, "settings.test_notification");
            if channel.is_empty() {
                st.set_toast("请先选择要测试的通知渠道", true);
                return;
            }
            let display = notification_channel_label(&channel);
            st.send_cmd(
                format!("发送 {display} 测试通知"),
                CoreCommand::TestNotification { channel },
            );
        });
    }


}

fn notification_channel_label(channel: &str) -> &str {
    match channel.trim().to_ascii_lowercase().as_str() {
        "webhook" => "Webhook",
        "discord" => "Discord",
        "feishu" => "飞书",
        "bark" => "Bark",
        "telegram" => "Telegram",
        _ => channel.trim(),
    }
}

fn ui_render_mode_from_idx(idx: i32) -> &'static str {
    match idx {
        0 => "auto",
        _ => "cpu",
    }
}

fn wgc_readback_mode_from_idx(idx: i32) -> &'static str {
    match idx {
        1 => "sync",
        2 => "pingpong",
        _ => "auto",
    }
}

fn ocr_backend_from_idx(idx: i32) -> &'static str {
    match idx {
        1 => "opencv_dnn",
        _ => "ort",
    }
}

pub(crate) fn opencv_threads_from_idx(idx: i32) -> i32 {
    match idx {
        1 => 1,
        2 => 2,
        3 => 4,
        _ => 0,
    }
}

pub(crate) fn map_zoom_wheel_interval_from_idx(idx: i32) -> u64 {
    match idx {
        0 => 20,
        2 => 8,
        3 => 4,
        4 => 0,
        _ => 15,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        map_zoom_wheel_interval_from_idx, ocr_backend_from_idx, opencv_threads_from_idx,
        ui_render_mode_from_idx, wgc_readback_mode_from_idx,
    };

    #[test]
    fn settings_mode_selectors_map_indices_and_fallbacks() {
        assert_eq!(ui_render_mode_from_idx(0), "auto");
        assert_eq!(ui_render_mode_from_idx(1), "cpu");
        assert_eq!(ui_render_mode_from_idx(99), "cpu");
        assert_eq!(wgc_readback_mode_from_idx(1), "sync");
        assert_eq!(wgc_readback_mode_from_idx(2), "pingpong");
        assert_eq!(wgc_readback_mode_from_idx(-1), "auto");
        assert_eq!(ocr_backend_from_idx(1), "opencv_dnn");
        assert_eq!(ocr_backend_from_idx(0), "ort");
    }

    #[test]
    fn map_zoom_wheel_interval_maps_expected_presets() {
        assert_eq!(map_zoom_wheel_interval_from_idx(0), 20);
        assert_eq!(map_zoom_wheel_interval_from_idx(1), 15);
        assert_eq!(map_zoom_wheel_interval_from_idx(2), 8);
        assert_eq!(map_zoom_wheel_interval_from_idx(3), 4);
        assert_eq!(map_zoom_wheel_interval_from_idx(4), 0);
        assert_eq!(map_zoom_wheel_interval_from_idx(99), 15);
    }

    #[test]
    fn opencv_threads_from_idx_maps_expected_presets() {
        assert_eq!(opencv_threads_from_idx(0), 0);
        assert_eq!(opencv_threads_from_idx(1), 1);
        assert_eq!(opencv_threads_from_idx(2), 2);
        assert_eq!(opencv_threads_from_idx(3), 4);
        assert_eq!(opencv_threads_from_idx(-1), 0);
        assert_eq!(opencv_threads_from_idx(99), 0);
    }
}


