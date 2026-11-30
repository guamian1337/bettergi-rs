//! 自动秘境（`AutoDomain`）与自动地脉花（`AutoLeyLineOutcrop`）独立任务实现。
//!
//! 复用 `CorePathingHost`、`TpTask::teleport`、`PathExecutor::run` 与 `fight_host::run_fight_action`：
//! - `AutoDomain`: 从 `AutoTrackPath/Assets/tp.json` 查询秘境传送点 -> 传送靠近入口 F 进本 ->
//!   循环：关提示 -> 前进找钥匙按 F -> `AutoFight` 清怪 -> 回正视角向前找石化古树按 F ->
//!   OCR 选择浓缩/原粹树脂领奖 -> 继续挑战/退出秘境，可选战后自动分解圣遗物。
//! - `AutoLeyLineOutcrop`: 从 `AutoLeyLineOutcrop/Assets/config.json` & `pathing/` 加载地脉路线 ->
//!   传送至路线起点并走完全程 -> 开花 F -> `AutoFight` 清怪 -> 领花消费树脂，按数量/耗尽循环。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use bgi_control::{AutoDomainConfig, AutoLeyLineConfig, LogLevel};
use bgi_pathing::{PathExecutor, PathingHost, TpTask};
use serde::Deserialize;

use crate::pathing_host::CorePathingHost;

const VK_W: u16 = 0x57;
const VK_F: u16 = 0x46;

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
    position: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct DomainInfo {
    pub name: String,
    pub x: f64,
    pub y: f64,
}

pub fn resolve_game_task_dir(assets_dir: &Path) -> PathBuf {
    // 常见目录结构：<GameTaskRoot>/GameTask/AutoTrackPath/Assets/tp.json 或 assets_dir/../GameTask
    let candidates = [
        assets_dir.parent().map(|p| p.join("GameTask")),
        Some(PathBuf::from(r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\GameTask")),
    ];
    for cand in candidates.into_iter().flatten() {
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
            if matches!(
                pt.point_type.as_str(),
                "BlessDomain" | "ForgeryDomain" | "MasteryDomain"
            ) && !pt.name.trim().is_empty()
                && pt.position.len() >= 3
            {
                out.push(DomainInfo {
                    name: pt.name.trim().to_string(),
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

pub(crate) fn run_auto_domain(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
) -> Result<u32, String> {
    let rounds = cfg.rounds.max(1);
    host.focus_game_window();
    host.on_log(
        LogLevel::Info,
        format!(
            "AutoDomain: 启动自动秘境（秘境={}，轮数={}，优先浓缩={}）",
            if cfg.domain_name.trim().is_empty() {
                "当前位置直接进入"
            } else {
                cfg.domain_name.trim()
            },
            rounds,
            cfg.prefer_condensed
        ),
    );

    if !cfg.domain_name.trim().is_empty() {
        let domains = load_domains(assets_dir);
        let domain = domains
            .iter()
            .find(|d| d.name == cfg.domain_name.trim() || d.name.contains(cfg.domain_name.trim()))
            .ok_or_else(|| format!("未在 tp.json 中找到秘境: {}", cfg.domain_name))?;
        TpTask::teleport(host, domain.x, domain.y)?;
        host.sleep_ms(900);

        if ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], &["秘境", "进入"])?.is_none() {
            let _ = walk_until_interact_prompt(host, 8, &["秘境", "进入"]);
        }
        host.key_tap(VK_F, 50);
        host.sleep_ms(1500);

        // 等待“单人挑战”并进入
        let mut entered = false;
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["单人挑战"])? {
                host.mouse_left_click_client(x, y);
                host.sleep_ms(900);
                entered = true;
                break;
            }
            host.sleep_ms(400);
        }
        if !entered {
            host.on_log(LogLevel::Warn, "AutoDomain: 未检测到单人挑战按钮，尝试直接确认开始挑战".into());
        }

        // 若配置了队伍名称则可选切队前直接点“开始挑战”
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["开始挑战"])? {
                host.mouse_left_click_client(x, y);
                host.sleep_ms(1800);
                break;
            }
            host.sleep_ms(400);
        }
    }

    let mut completed = 0u32;
    for round in 1..=rounds {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        host.on_log(LogLevel::Info, format!("AutoDomain: 第 {round}/{rounds} 轮开始"));

        // 关闭地脉异常提示
        for _ in 0..6 {
            if ocr_find_text(host, [0.20, 0.15, 0.80, 0.85], &["地脉异常", "点击任意处"])?
                .is_some()
            {
                host.mouse_left_click_client(960, 540);
                host.sleep_ms(400);
                break;
            }
            host.sleep_ms(300);
        }

        // 前进至秘境钥匙并按 F 开启
        if walk_until_interact_prompt(host, 12, &["开启", "挑战", "启动"])? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(600);
        }

        // 执行战斗
        let fight_param = if cfg.strategy.trim().is_empty() {
            None
        } else {
            Some(cfg.strategy.as_str())
        };
        crate::fight_host::run_fight_action(host, fight_param)?;
        host.sleep_ms(1200);

        // 回正视角并走向石化古树按 F
        host.mouse_middle_click();
        host.sleep_ms(600);
        if walk_until_interact_prompt(host, 12, &["石化古树", "接触", "领取", "古树"])? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(900);
        }

        // 检查是否提示体力不足
        if ocr_find_text(host, [0.25, 0.20, 0.75, 0.80], &["补充", "不足"])?.is_some() {
            host.on_log(LogLevel::Info, "AutoDomain: 树脂不足，退出秘境".into());
            if let Some((_, ex, ey)) =
                ocr_find_text(host, [0.15, 0.75, 0.60, 0.96], &["退出秘境", "退出"])?
            {
                host.mouse_left_click_client(ex, ey);
            }
            break;
        }

        // 选择浓缩树脂或原粹树脂对应的“使用”按钮
        let resin_pref = if cfg.prefer_condensed {
            ["浓缩树脂", "原粹树脂"]
        } else {
            ["原粹树脂", "浓缩树脂"]
        };
        let mut claimed = false;
        let hits = host.capture_ocr_roi(0.20, 0.25, 0.82, 0.78).unwrap_or_default();
        for target_resin in resin_pref {
            if let Some(resin_hit) = hits.iter().find(|h| h.text.contains(target_resin)) {
                // 查找同高度右侧“使用”按钮
                if let Some(use_btn) = hits
                    .iter()
                    .find(|h| h.text.contains("使用") && (h.center_y - resin_hit.center_y).abs() < 80)
                {
                    host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                    claimed = true;
                    break;
                }
            }
        }
        if !claimed {
            let _ = ocr_find_text(host, [0.20, 0.25, 0.85, 0.82], &["使用"]).map(|opt| {
                if let Some((_, ux, uy)) = opt {
                    host.mouse_left_click_client(ux, uy);
                }
            });
        }

        completed += 1;
        host.sleep_ms(1600);

        let want_continue = round < rounds;
        let btn_kw = if want_continue {
            &["再次挑战", "继续挑战"][..]
        } else {
            &["退出秘境"][..]
        };
        for _ in 0..10 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, bx, by)) = ocr_find_text(host, [0.20, 0.75, 0.85, 0.96], btn_kw)? {
                host.mouse_left_click_client(bx, by);
                host.sleep_ms(if want_continue { 1800 } else { 1200 });
                break;
            }
            host.sleep_ms(400);
        }
    }

    Ok(completed)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LeyLineConfigRoot {
    #[serde(default)]
    ley_line_positions: BTreeMap<String, Vec<LeyLinePos>>,
}

#[derive(Debug, Deserialize)]
struct LeyLinePos {
    x: f64,
    y: f64,
    strategy: String,
    #[serde(default)]
    order: u32,
}

pub(crate) fn run_auto_ley_line(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoLeyLineConfig,
) -> Result<u32, String> {
    let target_count = cfg.count.max(1);
    let gt_dir = resolve_game_task_dir(assets_dir);
    let config_path = gt_dir.join("AutoLeyLineOutcrop/Assets/config.json");
    let text = std::fs::read_to_string(&config_path)
        .map_err(|e| format!("读取地脉花配置 {} 失败: {e}", config_path.display()))?;
    let parsed: LeyLineConfigRoot =
        serde_json::from_str(&text).map_err(|e| format!("解析地脉花 config.json 失败: {e}"))?;

    let spots = parsed
        .ley_line_positions
        .get(cfg.country.trim())
        .ok_or_else(|| format!("config.json 中不包含国家「{}」的地脉配置", cfg.country))?;
    if spots.is_empty() {
        return Err(format!("国家「{}」下没有地脉花坐标", cfg.country));
    }

    // 扫描对应国家的 pathing JSON（按 strategy 归类）
    let pathing_dir = gt_dir.join("AutoLeyLineOutcrop/Assets/pathing");
    let mut routes: Vec<(PathBuf, &LeyLinePos)> = Vec::new();
    for pos in spots {
        let strat_dir = pathing_dir.join(&pos.strategy);
        if strat_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&strat_dir)
        {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|s| s.to_str()) == Some("json")
                    && p.file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.starts_with(&format!("{}-", pos.order)))
                {
                    routes.push((p, pos));
                    break;
                }
            }
        }
        if routes.len() >= target_count as usize {
            break;
        }
    }

    if routes.is_empty() {
        return Err(format!(
            "未在 {} 中找到「{}」的可执行地脉花路线",
            pathing_dir.display(),
            cfg.country
        ));
    }

    host.on_log(
        LogLevel::Info,
        format!(
            "AutoLeyLine: 准备刷取 {} · {}（目标 {} 次，已加载 {} 条路线）",
            cfg.country,
            cfg.ley_line_type,
            target_count,
            routes.len()
        ),
    );

    let mut completed = 0u32;
    for (route_path, pos) in routes.into_iter().take(target_count as usize) {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        let (_, task) = bgi_pathing::load_path_file(&route_path)
            .map_err(|e| format!("读取地脉路线 {} 失败: {e}", route_path.display()))?;
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoLeyLine: 前往地脉点 {} ({:.0}, {:.0})",
                pos.strategy, pos.x, pos.y
            ),
        );
        PathExecutor::run(host, &route_path.display().to_string(), &task)?;

        // 触发开怪 F -> 战斗 -> 领花 F
        host.sleep_ms(300);
        host.key_tap(VK_F, 50);
        host.sleep_ms(500);
        let fight_param = if cfg.strategy.trim().is_empty() {
            None
        } else {
            Some(cfg.strategy.as_str())
        };
        crate::fight_host::run_fight_action(host, fight_param)?;
        host.sleep_ms(900);

        if walk_until_interact_prompt(host, 6, &["地脉", "之花", "接触"])? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(800);
        }

        if ocr_find_text(host, [0.25, 0.20, 0.75, 0.80], &["补充", "不足"])?.is_some() {
            host.on_log(LogLevel::Info, "AutoLeyLine: 树脂不足，停止地脉花任务".into());
            break;
        }
        let resin_kw = if cfg.prefer_condensed {
            &["浓缩树脂", "原粹树脂"][..]
        } else {
            &["原粹树脂", "浓缩树脂"][..]
        };
        let hits = host.capture_ocr_roi(0.20, 0.25, 0.82, 0.78).unwrap_or_default();
        for rk in resin_kw {
            if let Some(rh) = hits.iter().find(|h| h.text.contains(rk))
                && let Some(use_btn) = hits
                    .iter()
                    .find(|h| h.text.contains("使用") && (h.center_y - rh.center_y).abs() < 80)
            {
                host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                break;
            }
        }
        completed += 1;
        host.sleep_ms(1000);
    }

    Ok(completed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_domains_parses_official_tp_assets_if_present() {
        let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets");
        let list = load_domains(&assets);
        if resolve_game_task_dir(&assets).join("AutoTrackPath/Assets/tp.json").exists() {
            assert!(!list.is_empty(), "tp.json 存在时应能加载秘境列表");
        }
        assert!(list.iter().all(|d| !d.name.trim().is_empty()));
    }
}
