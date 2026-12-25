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

/// 按真实 `AutoLeyLineOutcrop/Assets/pathing/` 布局解析首轮可执行路线：
/// 1. 优先 `target/<strategy>-<order>.json`（对齐 C# / 当前 271 条真实路线，绝不选 `rerun/`）；
/// 2. 次选根目录平铺 `<strategy>-<order>.json`；
/// 3. 兼容旧式 `<strategy>/<order>-*.json` 子目录（排除 `*-rerun.json`）。
fn resolve_ley_line_routes<'a>(
    pathing_dir: &Path,
    spots: &'a [LeyLinePos],
    max_count: usize,
) -> Vec<(PathBuf, &'a LeyLinePos)> {
    let mut routes: Vec<(PathBuf, &'a LeyLinePos)> = Vec::new();
    let target_dir = pathing_dir.join("target");
    for pos in spots {
        if routes.len() >= max_count {
            break;
        }
        let exact_name = format!("{}-{}.json", pos.strategy.trim(), pos.order);
        let target_cand = target_dir.join(&exact_name);
        if target_cand.is_file() {
            routes.push((target_cand, pos));
            continue;
        }
        let root_cand = pathing_dir.join(&exact_name);
        if root_cand.is_file() {
            routes.push((root_cand, pos));
            continue;
        }
        let strat_dir = pathing_dir.join(&pos.strategy);
        if strat_dir.is_dir()
            && let Ok(entries) = std::fs::read_dir(&strat_dir)
        {
            let order_prefix = format!("{}-", pos.order);
            let mut matched: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|s| s.to_str())
                            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
                        && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| {
                            n.starts_with(&order_prefix)
                                && !n.to_ascii_lowercase().ends_with("-rerun.json")
                        })
                })
                .collect();
            matched.sort();
            if let Some(first) = matched.into_iter().next() {
                routes.push((first, pos));
            }
        }
    }
    routes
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

    let pathing_dir = gt_dir.join("AutoLeyLineOutcrop/Assets/pathing");
    let routes = resolve_ley_line_routes(&pathing_dir, spots, target_count as usize);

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
    fn resolve_ley_line_routes_matches_all_builtin_countries_in_target_dir() {
        let assets_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let gt_dir = resolve_game_task_dir(&assets_dir);
        let config_path = gt_dir.join("AutoLeyLineOutcrop/Assets/config.json");
        let pathing_dir = gt_dir.join("AutoLeyLineOutcrop/Assets/pathing");
        let text = std::fs::read_to_string(&config_path).expect("read config.json");
        let parsed: LeyLineConfigRoot =
            serde_json::from_str(&text).expect("parse AutoLeyLineOutcrop config.json");
        assert!(!parsed.ley_line_positions.is_empty());

        for (country, spots) in &parsed.ley_line_positions {
            let routes = resolve_ley_line_routes(&pathing_dir, spots, spots.len());
            assert_eq!(
                routes.len(),
                spots.len(),
                "国家「{country}」解析出的地脉路线数量应与 config.json 一致"
            );
            for (route_path, pos) in &routes {
                assert!(route_path.is_file(), "路线不存在: {}", route_path.display());
                let normalized = route_path.to_string_lossy().replace('\\', "/");
                assert!(
                    normalized.contains("/pathing/target/"),
                    "首轮应优先命中 target/ 目录: {normalized}"
                );
                assert!(
                    !normalized.contains("/rerun/") && !normalized.ends_with("-rerun.json"),
                    "首轮不得选中 rerun 路线: {normalized}"
                );
                let expected_name = format!("{}-{}.json", pos.strategy, pos.order);
                assert_eq!(
                    route_path.file_name().and_then(|s| s.to_str()),
                    Some(expected_name.as_str())
                );
            }
            // 抽样校验每个国家第一条路线可被 load_path_file 正常解析
            let (first_path, _) = &routes[0];
            bgi_pathing::load_path_file(first_path)
                .unwrap_or_else(|e| panic!("解析路线失败 {}: {e}", first_path.display()));
        }
    }

    #[test]
    fn resolve_ley_line_routes_prefers_target_and_skips_rerun() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi_leyline_routes_{nonce}"));
        let target = root.join("target");
        let rerun = root.join("rerun");
        let legacy = root.join("蒙德1-风起地");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(&rerun).unwrap();
        std::fs::create_dir_all(&legacy).unwrap();
        std::fs::write(target.join("蒙德1-风起地-1.json"), "{}").unwrap();
        std::fs::write(rerun.join("蒙德1-风起地-1-rerun.json"), "{}").unwrap();
        std::fs::write(rerun.join("蒙德1-风起地-2-rerun.json"), "{}").unwrap();
        std::fs::write(legacy.join("2-test-rerun.json"), "{}").unwrap();

        let spots = vec![
            LeyLinePos {
                x: 0.0,
                y: 0.0,
                strategy: "蒙德1-风起地".into(),
                order: 1,
            },
            LeyLinePos {
                x: 0.0,
                y: 0.0,
                strategy: "蒙德1-风起地".into(),
                order: 2,
            },
        ];
        let routes = resolve_ley_line_routes(&root, &spots, 10);
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].0, target.join("蒙德1-风起地-1.json"));
        let _ = std::fs::remove_dir_all(&root);
    }
}

