//! 合成浓缩树脂任务（对齐 C# `GoToCraftingBenchTask`）。
//!
//! 执行流程：
//! 1. 若当前已在合成界面或合成台旁可直接交互，则跳过传送；否则先返回主界面并运行 `合成台_{country}.json` 路线。
//! 2. 抵达后核验是否进入合成台对话界面；未进入则重试按 F 或轻退一步（S）再按 F，仍失败则明确报错（不再静默成功）。
//! 3. 推进对话进入合成界面（以 `ui.white_confirm` 出现为准）。
//! 4. 检测浓缩树脂配方条目（`ui.craft_condensed_resin` 模板优先，OCR「浓缩树脂」兜底）：
//!    - 若检测到且未达上限（5/5），点击白底确认 -> 黑底确认完成合成。
//!    - 完成后按 ESC 并返回主界面。

use std::path::{Path, PathBuf};

use bgi_control::LogLevel;
use bgi_pathing::{PathExecutor, PathingHost};

use crate::daily_suite::{find_template_roi, is_in_main_ui, return_main_ui};
use crate::domain_leyline::{ocr_find_text, resolve_game_task_dir};
use crate::pathing_host::CorePathingHost;

const VK_F: u16 = 0x46;
const VK_S: u16 = 0x53;
const VK_SPACE: u16 = 0x20;
const VK_ESCAPE: u16 = 0x1B;

/// 整个「前往合成台并合成」流程的最大尝试次数（对齐 C# `_retryTimes = 2`）。
const MAX_RETRY_TIMES: usize = 2;

/// 定位合成台路线文件：优先 `合成台_{country}.json`，缺失时回退 `合成台_蒙德.json`。
pub(crate) fn resolve_crafting_bench_path(assets_dir: &Path, country: &str) -> Result<PathBuf, String> {
    let json_dir = resolve_game_task_dir(assets_dir).join("Common/Element/Assets/Json");
    let trimmed = country.trim();
    let preferred = if trimmed.is_empty() {
        json_dir.join("合成台_蒙德.json")
    } else {
        json_dir.join(format!("合成台_{trimmed}.json"))
    };
    if preferred.is_file() {
        return Ok(preferred);
    }
    let fallback = json_dir.join("合成台_蒙德.json");
    if fallback.is_file() {
        return Ok(fallback);
    }
    Err(format!(
        "未找到合成台路线文件: {}",
        preferred.display()
    ))
}

/// 从 OCR 文本提取浓缩树脂当前持有量（0..=5），解析失败返回 `None`。
pub(crate) fn parse_condensed_resin_count(text: &str) -> Option<u32> {
    let digits: String = text.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return None;
    }
    let n: u32 = digits.parse().ok()?;
    (n <= 5).then_some(n)
}

/// 判断当前画面是否已处于合成台交互对话界面。
fn is_in_crafting_talk_ui(host: &mut CorePathingHost) -> Result<bool, String> {
    if find_template_roi(host, "ui.talk", [0.0, 0.0, 1.0, 1.0], 0.8)?.is_some() {
        return Ok(true);
    }
    Ok(ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], &["合成", "使用合成台"])?.is_some())
}

/// 判断当前画面是否已进入合成主界面（白底确认按钮可见）。
fn is_in_crafting_ui(host: &mut CorePathingHost) -> Result<bool, String> {
    if find_template_roi(host, "ui.white_confirm", [0.45, 0.78, 0.98, 0.99], 0.75)?.is_some() {
        return Ok(true);
    }
    Ok(ocr_find_text(host, [0.58, 0.82, 0.96, 0.96], &["合成"])?.is_some())
}

/// 检测屏幕右侧是否存在「合成」交互提示。
fn has_crafting_f_prompt(host: &mut CorePathingHost) -> Result<bool, String> {
    Ok(ocr_find_text(host, [0.54, 0.35, 0.86, 0.72], &["合成"])?.is_some())
}

/// 尝试在合成台旁按 F 触发交互。
fn try_press_crafting(host: &mut CorePathingHost) -> Result<bool, String> {
    if has_crafting_f_prompt(host)? {
        host.key_tap(VK_F, 50);
        host.sleep_ms(1000);
        return Ok(true);
    }
    Ok(false)
}

/// 推进合成台对话并选择「合成」选项，直到出现白底确认按钮（进入合成界面）。
fn advance_to_crafting_ui(host: &mut CorePathingHost) -> Result<(), String> {
    let _pause = host.pauses.pause().map_err(|e| e.to_string())?;
    for _ in 0..24 {
        if host.is_cancelled() {
            return Err("合成浓缩树脂已取消".to_string());
        }
        if is_in_crafting_ui(host)? {
            host.sleep_ms(800);
            return Ok(());
        }
        if let Some((_, x, y)) =
            ocr_find_text(host, [0.55, 0.30, 0.90, 0.85], &["合成", "使用合成台"])?
        {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(400);
            continue;
        }
        if is_in_crafting_talk_ui(host)? {
            host.key_tap(VK_SPACE, 50);
            host.sleep_ms(300);
            continue;
        }
        // 若既不在对话也不在合成界面，补按一次空格并稍作等待
        host.key_tap(VK_SPACE, 50);
        host.sleep_ms(250);
    }
    if is_in_crafting_ui(host)? {
        host.sleep_ms(800);
        return Ok(());
    }
    Err("未能从合成台对话进入合成界面".to_string())
}

/// 前往指定国家合成台并进入合成界面（不重试）。
fn go_to_crafting_bench_once(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    // 若用户已经站在合成台旁且能看到「合成」提示，或已在对话/合成界面，则跳过传送。
    if is_in_crafting_ui(host)? {
        host.on_log(LogLevel::Info, "CraftCondensedResin: 当前已在合成界面，跳过传送".into());
        return Ok(());
    }
    if !has_crafting_f_prompt(host)? && !is_in_crafting_talk_ui(host)? {
        if !is_in_main_ui(host)? {
            return_main_ui(host, 8)?;
        }
        let path = resolve_crafting_bench_path(assets_dir, country)?;
        host.on_log(
            LogLevel::Info,
            format!("CraftCondensedResin: 前往合成台（{}）：{}", country, path.display()),
        );
        let (_, ps) = bgi_pathing::load_path_file(&path)
            .map_err(|e| format!("加载合成台路线失败 ({}): {e}", path.display()))?;
        PathExecutor::run(host, &path.display().to_string(), &ps)?;
        host.sleep_ms(700);
    } else {
        host.on_log(
            LogLevel::Info,
            "CraftCondensedResin: 当前已靠近合成台，跳过传送".into(),
        );
    }

    // 核验并进入对话界面（责任链：原地检测 -> 直接按 F -> 后退一步再按 F -> 报错）。
    if !is_in_crafting_ui(host)? && !is_in_crafting_talk_ui(host)? {
        let _ = try_press_crafting(host)?;
        if !is_in_crafting_ui(host)? && !is_in_crafting_talk_ui(host)? {
            host.key_down(VK_S);
            host.sleep_ms(200);
            host.key_up(VK_S);
            host.sleep_ms(150);
            let _ = try_press_crafting(host)?;
            if !is_in_crafting_ui(host)? && !is_in_crafting_talk_ui(host)? {
                return Err("未进入和合成台交互对话界面".to_string());
            }
        }
    }

    advance_to_crafting_ui(host)
}

/// 尝试读取浓缩树脂当前持有数量（通过 `ui.condensed_resin_count` 右侧区域 OCR）。
fn read_condensed_resin_count(host: &mut CorePathingHost) -> Option<u32> {
    let (cx, cy, tw, th, _) =
        find_template_roi(host, "ui.condensed_resin_count", [0.0, 0.0, 1.0, 0.25], 0.75)
            .ok()
            .flatten()?;
    let (vw, vh) = host.viewport_size();
    if vw == 0 || vh == 0 {
        return None;
    }
    let left_px = cx + (tw / 2) as i32;
    let top_px = cy - (th / 2) as i32;
    let right_px = left_px + ((tw * 5) / 3) as i32;
    let bot_px = top_px + th as i32;
    let roi = [
        (left_px as f32 / vw as f32).clamp(0.0, 0.99),
        (top_px as f32 / vh as f32).clamp(0.0, 0.99),
        (right_px as f32 / vw as f32).clamp(0.01, 1.0),
        (bot_px as f32 / vh as f32).clamp(0.01, 1.0),
    ];
    let hits = host.capture_ocr_roi(roi[0], roi[1], roi[2], roi[3]).ok()?;
    hits.into_iter()
        .find_map(|h| parse_condensed_resin_count(&h.text))
}

/// 单次完整流程：前往合成台 -> 识别浓缩树脂 -> 合成 -> 返回主界面。
fn craft_resin_once(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    go_to_crafting_bench_once(host, assets_dir, country)?;

    // 1. 检测浓缩树脂条目（模板优先，OCR 兜底）
    let recipe_hit =
        find_template_roi(host, "ui.craft_condensed_resin", [0.0, 0.05, 0.75, 0.92], 0.72)?
            .map(|(x, y, _, _, _)| (x, y))
            .or_else(|| {
                ocr_find_text(host, [0.05, 0.12, 0.65, 0.88], &["浓缩树脂"])
                    .ok()
                    .flatten()
                    .map(|(_, x, y)| (x, y))
            });

    let Some((rx, ry)) = recipe_hit else {
        host.on_log(
            LogLevel::Info,
            "CraftCondensedResin: 合成界面未检测到浓缩树脂条目，无需合成".into(),
        );
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(400);
        let _ = return_main_ui(host, 6);
        return Ok(());
    };

    // 选中浓缩树脂配方
    host.mouse_left_click_client(rx, ry);
    host.sleep_ms(400);

    // 若能读出浓缩树脂持有量且已达上限 5/5，直接退出避免误点。
    if let Some(count) = read_condensed_resin_count(host) {
        host.on_log(
            LogLevel::Info,
            format!("CraftCondensedResin: 当前浓缩树脂数量 {count}/5"),
        );
        if count >= 5 {
            host.on_log(
                LogLevel::Info,
                "CraftCondensedResin: 浓缩树脂已达上限，无需合成".into(),
            );
            host.key_tap(VK_ESCAPE, 50);
            host.sleep_ms(400);
            let _ = return_main_ui(host, 6);
            return Ok(());
        }
    }

    // 2. 点击白底「合成」按钮（模板优先，OCR 兜底）
    let confirm_pos =
        find_template_roi(host, "ui.white_confirm", [0.45, 0.78, 0.98, 0.99], 0.75)?
            .map(|(x, y, _, _, _)| (x, y))
            .or_else(|| {
                ocr_find_text(host, [0.58, 0.82, 0.96, 0.96], &["合成"])
                    .ok()
                    .flatten()
                    .map(|(_, x, y)| (x, y))
            });

    let Some((cx, cy)) = confirm_pos else {
        host.key_tap(VK_ESCAPE, 50);
        return Err("合成界面未找到「合成」确认按钮".to_string());
    };

    host.mouse_left_click_client(cx, cy);
    host.on_log(LogLevel::Info, "CraftCondensedResin: 已点击合成浓缩树脂".into());
    host.sleep_ms(300);

    // 3. 点击黑底「确认」弹窗按钮（模板优先，OCR 兜底）
    let black_confirm = find_template_roi(
        host,
        "ui.artifact_salvage.black_confirm",
        [0.25, 0.45, 0.80, 0.90],
        0.75,
    )?
    .map(|(x, y, _, _, _)| (x, y))
    .or_else(|| {
        ocr_find_text(host, [0.35, 0.50, 0.75, 0.85], &["确认", "确定"])
            .ok()
            .flatten()
            .map(|(_, x, y)| (x, y))
    });
    if let Some((kx, ky)) = black_confirm {
        host.mouse_left_click_client(kx, ky);
    }

    host.sleep_ms(1300);
    host.key_tap(VK_ESCAPE, 50);
    host.sleep_ms(400);
    let _ = return_main_ui(host, 6);
    Ok(())
}

/// 合成浓缩树脂入口（带重试）。
pub(crate) fn run_craft_condensed_resin(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    country: &str,
) -> Result<(), String> {
    host.ensure_focus()?;
    let target_country = if country.trim().is_empty() {
        "蒙德"
    } else {
        country.trim()
    };
    host.on_log(
        LogLevel::Info,
        format!("CraftCondensedResin: → 前往合成台（{target_country}）开始"),
    );

    let mut last_err = String::new();
    for attempt in 0..MAX_RETRY_TIMES {
        if host.is_cancelled() {
            return Err("合成浓缩树脂已取消".to_string());
        }
        match craft_resin_once(host, assets_dir, target_country) {
            Ok(()) => {
                host.on_log(
                    LogLevel::Info,
                    "CraftCondensedResin: → 前往合成台结束".into(),
                );
                return Ok(());
            }
            Err(e) => {
                if host.is_cancelled() {
                    return Err(e);
                }
                host.on_log(
                    LogLevel::Error,
                    format!("CraftCondensedResin: 执行异常：{e}"),
                );
                last_err = e;
                if attempt + 1 < MAX_RETRY_TIMES {
                    host.sleep_ms(1000);
                    host.on_log(
                        LogLevel::Info,
                        "CraftCondensedResin: 重试前往合成台".into(),
                    );
                }
            }
        }
    }
    Err(format!("前往合成台合成浓缩树脂失败：{last_err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_condensed_resin_handles_valid_and_invalid() {
        assert_eq!(parse_condensed_resin_count("0"), Some(0));
        assert_eq!(parse_condensed_resin_count(" 3 "), Some(3));
        assert_eq!(parse_condensed_resin_count("5/5"), None);
        assert_eq!(parse_condensed_resin_count("9"), None);
        assert_eq!(parse_condensed_resin_count("abc"), None);
    }

    #[test]
    fn resolve_crafting_bench_finds_bundled_json() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let mondstadt = resolve_crafting_bench_path(&root, "蒙德").unwrap();
        assert!(mondstadt.ends_with("合成台_蒙德.json"));
        let fontaine = resolve_crafting_bench_path(&root, "枫丹").unwrap();
        assert!(fontaine.ends_with("合成台_枫丹.json"));
        let fallback = resolve_crafting_bench_path(&root, "不存在的国家").unwrap();
        assert!(fallback.ends_with("合成台_蒙德.json"));
    }

    #[test]
    fn required_templates_exist_in_assets_index() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets");
        let index: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("index.json")).unwrap())
                .unwrap();
        let templates = index["locales"]["zh-CN"]["templates"].as_object().unwrap();
        for key in [
            "ui.white_confirm",
            "ui.white_cancel",
            "ui.exit_door",
            "ui.leyline_disorder_icon",
            "ui.craft_condensed_resin",
            "ui.condensed_resin_count",
            "ui.fragile_resin_count",
            "ui.key_increase",
            "ui.key_reduce",
            "ui.chest_tip",
            "ui.auto_fight.confirm",
            "ui.auto_fight.exit",
            "ui.paimon_menu",
            "ui.inventory",
            "ui.talk",
            "ui.artifact_salvage.black_confirm",
        ] {
            let rel = templates
                .get(key)
                .and_then(|v| v.as_str())
                .unwrap_or_else(|| panic!("index.json missing key {key}"));
            assert!(
                root.join(rel).is_file(),
                "template file missing for {key}: {}",
                root.join(rel).display()
            );
        }
    }
}
