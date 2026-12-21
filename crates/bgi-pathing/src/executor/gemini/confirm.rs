//! Teleport panel confirmation, stacked-pin handling, edge-click retry, and two-stage landing wait.

use std::time::{Duration, Instant};

use bgi_control::LogLevel;

use crate::executor::{PathingHost, VK_ESCAPE, VK_F};
use crate::planner::distance_2d;

use super::delay_profile::GeminiDelayProfile;

pub struct TeleportConfirmExecutor;

impl TeleportConfirmExecutor {
    pub fn normalize_ocr(text: &str) -> String {
        text.trim()
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
            .filter(|c| {
                !matches!(
                    c,
                    '·' | '，' | '。' | '、' | '！' | '？' | '：' | '；' | '（' | '）' | '「' | '」' | '【' | '】'
                )
            })
            .map(|c| match c {
                '傳' => '传',
                '錨' => '锚',
                '點' => '点',
                '標' => '标',
                '記' => '记',
                '祕' => '秘',
                _ => c,
            })
            .collect::<String>()
            .to_ascii_lowercase()
    }

    /// Attempts to confirm the teleport panel via OCR button click or `VK_F` with repress gap.
    /// Returns `Ok(true)` when teleport was triggered, `Ok(false)` when panel was not found.
    pub fn confirm_panel<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
    ) -> Result<bool, String> {
        let mut clicked_candidates: Vec<(String, i32, i32)> = Vec::new();
        let mut last_hits: Vec<String> = Vec::new();

        for attempt in 0..5 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let hits = host.capture_ocr_roi(0.55, 0.25, 0.99, 0.98)?;
            last_hits = hits
                .iter()
                .map(|h| format!("'{}'@({},{})", h.text, h.center_x, h.center_y))
                .collect();

            // Close accidental "添加标记" custom-pin dialog immediately.
            if hits
                .iter()
                .any(|h| Self::normalize_ocr(&h.text).contains("添加标记"))
            {
                host.on_log(
                    LogLevel::Info,
                    "GeminiConfirm: 检测到「添加标记」误触弹窗，按 ESC 关闭".to_string(),
                );
                host.key_tap(VK_ESCAPE, 40);
                host.sleep_ms(profile.repress_gap_ms());
                return Ok(false);
            }

            let exact = hits
                .iter()
                .filter(|h| {
                    let norm = Self::normalize_ocr(&h.text);
                    norm == "传送" || norm == "teleport"
                })
                .max_by_key(|h| h.center_y);

            let fallback = if exact.is_none() {
                hits.iter()
                    .filter(|h| {
                        let norm = Self::normalize_ocr(&h.text);
                        (norm.contains("传送") && !norm.contains("锚点")) || norm == "teleport"
                    })
                    .max_by_key(|h| h.center_y)
            } else {
                None
            };

            if let Some(tp_btn) = exact.or(fallback) {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "GeminiConfirm: 命中传送按钮 '{}' @ ({},{}) (第 {} 次)",
                        tp_btn.text,
                        tp_btn.center_x,
                        tp_btn.center_y,
                        attempt + 1
                    ),
                );
                host.mouse_left_click_client(tp_btn.center_x, tp_btn.center_y);
                host.sleep_ms(profile.repress_gap_ms());
                // Backup VK_F press only if we need fast confirmation on non-responsive frames.
                if let Ok(after_hits) = host.capture_ocr_roi(0.55, 0.25, 0.99, 0.98)
                    && after_hits
                        .iter()
                        .any(|h| matches!(Self::normalize_ocr(&h.text).as_str(), "传送" | "teleport"))
                {
                    host.key_tap(VK_F, 40);
                }
                return Ok(true);
            }

            if attempt < 4
                && let Some(cand) = hits.iter().find(|h| {
                    let norm = Self::normalize_ocr(&h.text);
                    let is_pin = norm.contains("传送锚点")
                        || norm.contains("七天神像")
                        || norm.contains("秘境")
                        || norm.contains("anchor")
                        || norm.contains("statue")
                        || norm.contains("domain");
                    if !is_pin {
                        return false;
                    }
                    !clicked_candidates.iter().any(|(prev_norm, px, py)| {
                        prev_norm == &norm
                            && (h.center_x - px).abs() <= 20
                            && (h.center_y - py).abs() <= 20
                    })
                })
            {
                let norm = Self::normalize_ocr(&cand.text);
                clicked_candidates.push((norm, cand.center_x, cand.center_y));
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "GeminiConfirm: 展开重叠候选 '{}' @ ({},{})",
                        cand.text, cand.center_x, cand.center_y
                    ),
                );
                host.mouse_left_click_client(cand.center_x, cand.center_y);
                host.sleep_ms(profile.after_stacked_pin_click_ms());
                continue;
            }

            host.sleep_ms(profile.ocr_poll_ms());
        }

        host.on_log(
            LogLevel::Warn,
            format!("GeminiConfirm: 未识别到传送按钮，末次 OCR 命中: {last_hits:?}"),
        );
        Ok(false)
    }

    /// Two-stage teleport landing wait:
    /// 1. Silent wait (`1200ms` scaled by `recog_delay_scale`).
    /// 2. Poll every `200ms` (scaled) checking `detect_loading()` and `capture_minimap()`.
    pub fn wait_for_landing<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        host.sleep_ms(profile.landing_silent_wait_ms());
        host.reset_minimap_prev_pos();

        let started = Instant::now();
        let mut saw_loading = false;
        while started.elapsed() < Duration::from_secs(25) {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(true) = host.detect_loading() {
                saw_loading = true;
                host.sleep_ms(profile.landing_poll_ms());
                continue;
            }
            if let Ok(Some(obs)) = host.capture_minimap(Some((tp_x as f32, tp_y as f32))) {
                let arrived_dist = distance_2d(obs.game_x as f64, obs.game_y as f64, tp_x, tp_y);
                let min_conf = if saw_loading { 0.65 } else { 0.72 };
                if obs.confidence >= min_conf && arrived_dist <= 160.0 {
                    host.set_minimap_prev_pos(obs.game_x, obs.game_y);
                    host.sleep_ms(profile.op_ms(200.0, 400.0, 600.0, 800.0));
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "GeminiConfirm: 传送落地 pos=({:.1}, {:.1}) -> target=({tp_x:.1}, {tp_y:.1}) saw_loading={saw_loading}",
                            obs.game_x, obs.game_y
                        ),
                    );
                    return Ok(());
                }
                host.reset_minimap_prev_pos();
            }
            host.sleep_ms(profile.landing_poll_ms());
        }

        Err("GeminiTpTask: 等待传送加载回到大世界超时 (25s)".to_string())
    }
}
