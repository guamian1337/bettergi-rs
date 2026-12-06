#[allow(unused_imports)]
use super::*;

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

