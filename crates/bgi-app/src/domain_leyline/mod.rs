//! 自动秘境（`AutoDomain`）与自动地脉花（`AutoLeyLineOutcrop`）独立任务实现。
//!
//! 复用 `CorePathingHost`、`TpTask::teleport`、`PathExecutor::run` 与 `fight_host::run_fight_action`：
//! - `AutoDomain`: 从 `AutoTrackPath/Assets/tp.json` 查询秘境传送点 -> 传送靠近入口 F 进本 ->
//!   循环：关提示 -> 前进找钥匙按 F -> `AutoFight` 清怪 -> 回正视角向前找石化古树按 F ->
//!   OCR 选择浓缩/原粹树脂领奖 -> 继续挑战/退出秘境，可选战后自动分解圣遗物。
//! - `AutoLeyLineOutcrop`: 从 `AutoLeyLineOutcrop/Assets/config.json` & `pathing/` 加载地脉路线 ->
//!   传送至路线起点并走完全程 -> 开花 F -> `AutoFight` 清怪 -> 领花消费树脂，按数量/耗尽循环。

use std::collections::BTreeMap;
mod domain_entry;
mod domain_reward;
mod domain_runner;
mod leyline;
#[cfg(test)]
mod tests;

pub(crate) use domain_entry::wait_for_loading_to_clear;
pub(crate) use domain_runner::{run_auto_domain, run_auto_domain_with_fight_cfg};
pub(crate) use leyline::run_auto_ley_line;

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bgi_control::{
    AutoDomainConfig, AutoFightConfig, AutoLeyLineConfig, DomainCategory, LogLevel,
};
use bgi_pathing::{PathExecutor, PathingHost};
use serde::Deserialize;

use crate::pathing_host::CorePathingHost;

pub(super) const VK_W: u16 = 0x57;
pub(super) const VK_A: u16 = 0x41;
pub(super) const VK_S: u16 = 0x53;
pub(super) const VK_D: u16 = 0x44;
pub(super) const VK_F: u16 = 0x46;
pub(super) const VK_ESCAPE: u16 = 0x1B;

#[derive(Debug, Deserialize)]
struct TpRoot {
    data: Vec<TpMapScene>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpMapScene {
    map_name: String,
    #[serde(default)]
    points: Vec<TpMapPoint>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpMapPoint {
    #[serde(rename = "type")]
    point_type: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    country: String,
    #[serde(default)]
    rewards: Vec<String>,
    #[serde(default)]
    position: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct DomainInfo {
    pub name: String,
    pub category: DomainCategory,
    pub country: String,
    pub rewards: Vec<String>,
    pub x: f64,
    pub y: f64,
}

pub fn resolve_game_task_dir(assets_dir: &Path) -> PathBuf {
    let candidates = [
        assets_dir.join("GameTask"),
        crate::config_store::app_root().join("assets").join("GameTask"),
    ];
    for cand in candidates {
        if cand.is_dir() {
            return cand;
        }
    }
    assets_dir.to_path_buf()
}

pub fn load_domains(assets_dir: &Path) -> Vec<DomainInfo> {
    let candidates = [
        resolve_game_task_dir(assets_dir).join("AutoTrackPath/Assets/tp.json"),
        assets_dir.join("tp.json"),
    ];
    let Some(tp_path) = candidates.into_iter().find(|p| p.is_file()) else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(&tp_path) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<TpRoot>(&text) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for scene in parsed.data {
        if !scene.map_name.eq_ignore_ascii_case("Teyvat") {
            continue;
        }
        for pt in scene.points {
            let category = match pt.point_type.as_str() {
                "BlessDomain" => DomainCategory::Bless,
                "MasteryDomain" => DomainCategory::Mastery,
                "ForgeryDomain" => DomainCategory::Forgery,
                _ => continue,
            };
            if !pt.name.trim().is_empty() && pt.position.len() >= 3 {
                out.push(DomainInfo {
                    name: pt.name.trim().to_string(),
                    category,
                    country: pt.country.trim().to_string(),
                    rewards: pt
                        .rewards
                        .into_iter()
                        .map(|r| r.trim().to_string())
                        .filter(|r| !r.is_empty())
                        .collect(),
                    x: pt.position[2],
                    y: pt.position[0],
                });
            }
        }
    }
    out
}

pub(crate) fn ocr_find_text(
    host: &mut CorePathingHost,
    roi: [f32; 4],
    keywords: &[&str],
) -> Result<Option<(String, i32, i32)>, String> {
    let hits = host.capture_ocr_roi(roi[0], roi[1], roi[2], roi[3])?;
    for hit in hits {
        if keywords.iter().any(|kw| hit.text.contains(kw)) {
            return Ok(Some((hit.text, hit.center_x, hit.center_y)));
        }
    }
    Ok(None)
}

pub(crate) fn walk_until_interact_prompt(
    host: &mut CorePathingHost,
    timeout_secs: u64,
    keywords: &[&str],
) -> Result<bool, String> {
    let started = Instant::now();
    let deadline = Duration::from_secs(timeout_secs);
    host.key_down(VK_W);
    let result = loop {
        if host.is_cancelled() {
            break Err("已取消".to_string());
        }
        if started.elapsed() >= deadline {
            break Ok(false);
        }
        let hits = host.capture_ocr_roi(0.54, 0.35, 0.84, 0.72).unwrap_or_default();
        if hits
            .iter()
            .any(|h| keywords.is_empty() || keywords.iter().any(|kw| h.text.contains(kw)))
        {
            break Ok(true);
        }
        host.sleep_ms(120);
    };
    host.key_up(VK_W);
    result
}

pub(crate) fn effective_resin_priority(cfg: &AutoDomainConfig) -> Vec<String> {
    let mut list: Vec<String> = cfg
        .resin_priority_list
        .iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    if list.is_empty() {
        list = if cfg.prefer_condensed {
            vec!["浓缩树脂".to_string(), "原粹树脂".to_string()]
        } else {
            vec!["原粹树脂".to_string(), "浓缩树脂".to_string()]
        };
    }
    if cfg.use_transient_resin && !list.iter().any(|s| s.contains("须臾")) {
        list.push("须臾树脂".to_string());
    }
    if cfg.use_fragile_resin && !list.iter().any(|s| s.contains("脆弱")) {
        list.push("脆弱树脂".to_string());
    }
    list
}

/// 毫秒级检测 `[F]` 交互键图标：可选按住某个方向键移动，一旦检测到 `[F]` 立即松键返回 `Ok(true)`。
pub(crate) fn wait_for_f_prompt_while_moving(
    host: &mut CorePathingHost,
    move_vk: Option<u16>,
    timeout_secs: u64,
    short_movement: bool,
) -> Result<bool, String> {
    if host.has_interact_f_prompt().unwrap_or(false) {
        return Ok(true);
    }
    let started = Instant::now();
    let deadline = Duration::from_secs(timeout_secs);

    if short_movement
        && let Some(vk) = move_vk
    {
        while started.elapsed() < deadline {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            host.key_down(vk);
            host.sleep_ms(320);
            host.key_up(vk);
            host.sleep_ms(120);
            if host.has_interact_f_prompt().unwrap_or(false) {
                return Ok(true);
            }
        }
        return Ok(false);
    }

    if let Some(vk) = move_vk {
        host.key_down(vk);
    }
    let result = loop {
        if host.is_cancelled() {
            break Err("已取消".to_string());
        }
        if host.has_interact_f_prompt().unwrap_or(false) {
            break Ok(true);
        }
        if started.elapsed() >= deadline {
            break Ok(false);
        }
        host.sleep_ms(40);
    };
    if let Some(vk) = move_vk {
        host.key_up(vk);
    }
    result
}
