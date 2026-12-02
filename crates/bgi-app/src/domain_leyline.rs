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

use bgi_control::{
    AutoDomainConfig, AutoFightConfig, AutoLeyLineConfig, DomainCategory, LogLevel,
};
use bgi_pathing::{PathExecutor, PathingHost, TpTask};
use serde::Deserialize;

use crate::pathing_host::CorePathingHost;

const VK_W: u16 = 0x57;
const VK_A: u16 = 0x41;
const VK_S: u16 = 0x53;
const VK_D: u16 = 0x44;
const VK_F: u16 = 0x46;
const VK_ESCAPE: u16 = 0x1B;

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
        Some(assets_dir.join("GameTask")),
        assets_dir.parent().map(|p| p.join("GameTask")),
        Some(crate::config_store::app_root().join("assets").join("GameTask")),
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
fn wait_for_f_prompt_while_moving(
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

/// 接近秘境入口并按 F 触发秘境菜单（对齐 C# `ApproachDomainEntrance` + `EnterDomain`）。
fn approach_and_open_domain_entrance(
    host: &mut CorePathingHost,
    domain_name: &str,
    short_movement: bool,
) -> Result<(), String> {
    let found = if host.has_interact_f_prompt().unwrap_or(false) {
        true
    } else if domain_name == "芬德尼尔之顶" {
        wait_for_f_prompt_while_moving(host, Some(VK_S), 10, short_movement)?
    } else if domain_name == "无妄引咎密宫" {
        host.key_down(VK_W);
        host.sleep_ms(500);
        host.key_up(VK_W);
        wait_for_f_prompt_while_moving(host, Some(VK_A), 10, short_movement)?
    } else if domain_name == "太山府" {
        wait_for_f_prompt_while_moving(host, None, 10, false)?
    } else {
        wait_for_f_prompt_while_moving(host, Some(VK_W), 10, short_movement)?
    };

    if !found {
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 未检测到秘境「{domain_name}」门口的 [F] 交互图标，尝试直接按 F"),
        );
    }

    // 按 F 直到交互图标消失（确认已打开秘境菜单）
    for _ in 0..8 {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        host.key_tap(VK_F, 50);
        host.sleep_ms(350);
        if !host.has_interact_f_prompt().unwrap_or(false) {
            break;
        }
    }
    Ok(())
}

/// 关闭进本后的「地脉异常 / 点击任意位置关闭」弹窗（对齐 C# `AutoDomainTask.CloseDomainTip`）。
/// 每次仅点击一次，确认弹窗消失后立刻返回，避免多余左键触发角色普攻位移。
fn dismiss_leyline_disorder_popup(host: &mut CorePathingHost) -> Result<(), String> {
    let popup_kw = ["地脉异常", "点击任意位置", "点击任意处"];
    let mut clicked_any = false;
    // 秘境刚加载完时弹窗可能延迟 2~4 秒弹出，持续检测最多 20 次 × 400ms
    for attempt in 0..20 {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        if let Some((text, x, y)) = ocr_find_text(host, [0.0, 0.20, 1.0, 0.82], &popup_kw)? {
            host.on_log(LogLevel::Info, format!("AutoDomain: 点击关闭秘境提示「{text}」"));
            // 仅点击一次，不无条件补点第二下，避免弹窗关闭后第二下左键触发普攻位移
            host.mouse_left_click_client(x, y);
            host.sleep_ms(500);
            clicked_any = true;
            if ocr_find_text(host, [0.0, 0.20, 1.0, 0.82], &popup_kw)?.is_none() {
                return Ok(());
            }
            continue;
        }
        if clicked_any {
            return Ok(());
        }
        // 已可看到钥匙 [F] 交互提示说明无弹窗，直接早退
        if attempt >= 4 && host.has_interact_f_prompt().unwrap_or(false) {
            return Ok(());
        }
        host.sleep_ms(400);
    }
    if !clicked_any {
        // 兜底最多点击一次右下角安全点（对齐 C# AutoDomainTask.cs:808）
        host.click_1080p(1515, 892);
        host.sleep_ms(400);
    }
    Ok(())
}

fn has_start_challenge_prompt(host: &mut CorePathingHost) -> Result<bool, String> {
    if host.has_interact_f_prompt().unwrap_or(false) {
        return Ok(true);
    }
    Ok(ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], &["开启", "挑战", "启动"])?.is_some())
}

/// 秘境开启钥匙（第 2 轮及以后「继续挑战」重生几乎贴脸钥匙，禁止直接长按 W 冲过头）：
/// 1. 先原地检测 `[F]` /「启动」；
/// 2. `round > 1` 时用小碎步 `W` 逼近（未命中再小步 `S` 回退防冲过头）；
/// 3. `round == 1` 正常前进找钥匙；
/// 4. 按 `F` 启动并在提示未消失时补按一次。
fn approach_and_start_domain_challenge(
    host: &mut CorePathingHost,
    round: u32,
    short_movement: bool,
) -> Result<bool, String> {
    host.sleep_ms(250);
    let mut found = has_start_challenge_prompt(host)?;

    if !found && round > 1 {
        // 第 2 轮及以后重生几乎贴脸钥匙：先小碎步 W 试探，防长按冲过头
        for _ in 0..14 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            host.key_down(VK_W);
            host.sleep_ms(180);
            host.key_up(VK_W);
            host.sleep_ms(100);
            if host.has_interact_f_prompt().unwrap_or(false) {
                found = true;
                break;
            }
        }
        if !found && has_start_challenge_prompt(host)? {
            found = true;
        }
        // 万一冲过钥匙，小碎步 S 往回找
        if !found {
            for _ in 0..12 {
                if host.is_cancelled() {
                    return Err("已取消".into());
                }
                host.key_down(VK_S);
                host.sleep_ms(180);
                host.key_up(VK_S);
                host.sleep_ms(100);
                if host.has_interact_f_prompt().unwrap_or(false) {
                    found = true;
                    break;
                }
            }
            if !found && has_start_challenge_prompt(host)? {
                found = true;
            }
        }
    } else if !found {
        found = walk_until_interact_prompt_mode(
            host,
            12,
            &["开启", "挑战", "启动"],
            short_movement,
        )?;
        if !found {
            // 首轮万一冲过钥匙，回退几步兜底
            for _ in 0..10 {
                if host.is_cancelled() {
                    return Err("已取消".into());
                }
                host.key_down(VK_S);
                host.sleep_ms(200);
                host.key_up(VK_S);
                host.sleep_ms(100);
                if host.has_interact_f_prompt().unwrap_or(false) {
                    found = true;
                    break;
                }
            }
        }
    }

    if found {
        host.key_tap(VK_F, 50);
        host.sleep_ms(600);
        if host.has_interact_f_prompt().unwrap_or(false) {
            host.key_tap(VK_F, 50);
            host.sleep_ms(500);
        }
        host.on_log(
            LogLevel::Info,
            format!("AutoDomain: 已按 F 启动第 {round} 轮秘境挑战"),
        );
    } else {
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 第 {round} 轮未检测到钥匙交互提示，尝试原地按 F"),
        );
        host.key_tap(VK_F, 50);
        host.sleep_ms(500);
    }
    Ok(found)
}

fn walk_until_interact_prompt_mode(
    host: &mut CorePathingHost,
    timeout_secs: u64,
    keywords: &[&str],
    short_movement: bool,
) -> Result<bool, String> {
    // 优先使用毫秒级 `[F]` 交互图标模板检测；若模板命中直接返回，告别 OCR 慢检测撞墙！
    if wait_for_f_prompt_while_moving(host, Some(VK_W), timeout_secs, short_movement)? {
        return Ok(true);
    }
    // 兜底：若 [F] 模板未命中，再用 OCR 复查一次交互文字
    Ok(ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], keywords)?.is_some())
}

fn wait_for_loading_to_clear(host: &mut CorePathingHost, max_wait_secs: u64) -> Result<(), String> {
    let started = Instant::now();
    let deadline = Duration::from_secs(max_wait_secs);
    // 先给一点时间让黑屏/白屏加载开始出现
    host.sleep_ms(900);
    while started.elapsed() < deadline {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        if !host.detect_loading().unwrap_or(false) {
            host.sleep_ms(400);
            if !host.detect_loading().unwrap_or(false) {
                return Ok(());
            }
        }
        host.sleep_ms(300);
    }
    Ok(())
}

fn try_select_sunday_reward(host: &mut CorePathingHost, selected: &str) {
    let idx: usize = match selected.trim() {
        "1" => 0,
        "2" => 1,
        "3" => 2,
        _ => return,
    };
    // 1080p 秘境奖励列表左侧条目 Y 坐标（周日/全开放日 3 行材料）
    let row_y = [295, 385, 475][idx];
    host.on_log(
        LogLevel::Info,
        format!("AutoDomain: 选择周日/全开放奖励序号 {}", idx + 1),
    );
    host.click_1080p(320, row_y);
    host.sleep_ms(500);
}

fn try_switch_party_in_domain_lobby(host: &mut CorePathingHost, party_name: &str) -> Result<(), String> {
    let target = party_name.trim();
    if target.is_empty() {
        return Ok(());
    }
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.switch_party",
        fsm = "domain",
        party_name = target,
        matched = tracing::field::Empty
    );
    let _g = span.enter();
    host.on_log(LogLevel::Info, format!("AutoDomain: 尝试切换队伍「{target}」"));

    // 若当前顶部已显示该队伍名，直接跳过切换
    if ocr_find_text(host, [0.05, 0.01, 0.40, 0.12], &[target])?.is_some() {
        span.record("matched", true);
        return Ok(());
    }
    // 点击顶部队伍选择按钮（1080p 左上区域），展开队伍列表后通过 OCR 匹配点击
    host.click_1080p(200, 56);
    host.sleep_ms(600);
    if let Some((_, x, y)) = ocr_find_text(host, [0.04, 0.10, 0.42, 0.88], &[target])? {
        host.mouse_left_click_client(x, y);
        host.sleep_ms(500);
        if let Some((_, cx, cy)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["确认", "出战"])? {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(600);
        }
        span.record("matched", true);
        host.on_log(LogLevel::Info, format!("AutoDomain: 已切换队伍为「{target}」"));
    } else {
        span.record("matched", false);
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 未在编队列表找到队伍「{target}」，继续使用当前队伍"),
        );
        host.key_tap(VK_ESCAPE, 40);
        host.sleep_ms(400);
    }
    Ok(())
}

fn adjust_camera_toward_east(host: &mut CorePathingHost, angle: f32) -> bool {
    if !(0.0..=360.0).contains(&angle) {
        return false;
    }
    // 收紧到正东 ±2° 以内，避免远距离直走时角度偏差放大导致擦肩而过
    if angle >= 358.0 || angle <= 2.0 {
        return true;
    }
    if angle <= 180.0 {
        let mut move_angle = angle.round() as i32;
        if move_angle > 2 {
            move_angle *= 2;
        }
        host.mouse_move_rel(-move_angle.clamp(1, 360), 0);
    } else {
        let mut move_angle = (360.0 - angle).round() as i32;
        if move_angle > 2 {
            move_angle *= 2;
        }
        host.mouse_move_rel(move_angle.clamp(1, 360), 0);
    }
    false
}

/// 对齐 C# `AutoDomainTask.FindPetrifiedTree` + `WalkToPressF`：
/// 1. 中键回正视角；
/// 2. 借助小地图相机朝向将视角锁定到正东方向（360°/0°）；
/// 3. 借助 `bgi_tree.onnx` 检测石化古树，持续保持正东视角并左右移动使树居中；
/// 4. 径直前进直至出现石化古树 `[F]` 交互提示。
fn walk_to_petrified_tree(
    host: &mut CorePathingHost,
    cfg: &AutoDomainConfig,
) -> Result<bool, String> {
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.find_tree",
        fsm = "domain",
        short_movement = cfg.short_movement,
        found = tracing::field::Empty
    );
    let _g = span.enter();
    let tree_kw = ["石化古树", "接触", "领取", "古树"];

    // 1. 中键回正视角
    host.mouse_middle_click();
    host.sleep_ms(900);

    // 2. 先将相机朝向锁定到正东方向（对齐 C# LockCameraToEastTask）
    let mut continuous_east = 0u32;
    let east_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < east_deadline {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        if let Ok(Some(frame)) = host.capture_raw_frame() {
            let angle_opt = {
                let mut guard = host.cv_ocr.lock().unwrap();
                guard
                    .detect_camera_orientation_step(
                        frame.data.as_slice(),
                        frame.width,
                        frame.height,
                        frame.format.is_bgr24(),
                    )
                    .ok()
                    .flatten()
            };
            if let Some(angle) = angle_opt {
                if adjust_camera_toward_east(host, angle) {
                    continuous_east += 1;
                    if continuous_east >= 4 {
                        host.on_log(
                            LogLevel::Info,
                            format!("AutoDomain: 已锁定东方向视角 (angle={angle:.1}°)"),
                        );
                        break;
                    }
                } else {
                    continuous_east = 0;
                }
            }
        }
        host.sleep_ms(80);
    }

    // 3. YOLO 检测石化古树并横向对齐到屏幕中心（对齐 C# MoveAvatarHorizontallyTask）
    let mut left_down = false;
    let mut right_down = false;
    let mut no_detect_count = 0u32;
    let mut prev_key = VK_A;
    let mut oscillate_count = 0u32;
    let target_oscillate = u32::from(cfg.left_right_move_times.clamp(2, 8));
    let align_deadline = Instant::now() + Duration::from_secs(24);
    let mut aligned = false;
    let mut yolo_failed = false;

    while Instant::now() < align_deadline {
        if host.is_cancelled() {
            if left_down {
                host.key_up(VK_A);
            }
            if right_down {
                host.key_up(VK_D);
            }
            return Err("已取消".into());
        }
        let Some(frame) = host.capture_raw_frame()? else {
            host.sleep_ms(60);
            continue;
        };
        let middle_x = (frame.width as f32) * 0.5;
        let detect_res = {
            let mut guard = host.cv_ocr.lock().unwrap();
            guard.detect_petrified_tree_and_camera_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        };
        let (tree_box, cam_angle) = match detect_res {
            Ok(v) => v,
            Err(err) => {
                host.on_log(
                    LogLevel::Warn,
                    format!("AutoDomain: 石化古树视觉模型不可用，回退直走试探: {err}"),
                );
                yolo_failed = true;
                break;
            }
        };

        // 持续保持正东视角
        let east_aligned = cam_angle
            .map(|angle| adjust_camera_toward_east(host, angle))
            .unwrap_or(true);

        if let Some((tx, _ty, tw, _th, conf)) = tree_box {
            no_detect_count = 0;
            let tree_mid_x = tx + tw * 0.5;
            if tx + tw < middle_x && !cfg.short_movement {
                oscillate_count = 0;
                if right_down {
                    host.key_up(VK_D);
                    right_down = false;
                }
                if !left_down {
                    host.key_down(VK_A);
                    left_down = true;
                }
            } else if tx > middle_x && !cfg.short_movement {
                oscillate_count = 0;
                if left_down {
                    host.key_up(VK_A);
                    left_down = false;
                }
                if !right_down {
                    host.key_down(VK_D);
                    right_down = true;
                }
            } else {
                // 古树已覆盖屏幕中线：松开长按，小碎步精确居中（对齐 C# MoveAvatarHorizontallyTask）
                if right_down {
                    host.key_up(VK_D);
                    prev_key = VK_D;
                    right_down = false;
                }
                if left_down {
                    host.key_up(VK_A);
                    prev_key = VK_A;
                    left_down = false;
                }
                if (tree_mid_x - middle_x).abs() <= 3.0 && east_aligned {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "AutoDomain: 已精准对准石化古树中心 (tree_x={tree_mid_x:.0}, mid={middle_x:.0}, conf={conf:.2})"
                        ),
                    );
                    aligned = true;
                    break;
                } else if tree_mid_x < middle_x {
                    if prev_key == VK_D {
                        oscillate_count += 1;
                    }
                    host.key_down(VK_A);
                    host.sleep_ms(60);
                    host.key_up(VK_A);
                    prev_key = VK_A;
                } else {
                    if prev_key == VK_A {
                        oscillate_count += 1;
                    }
                    host.key_down(VK_D);
                    host.sleep_ms(60);
                    host.key_up(VK_D);
                    prev_key = VK_D;
                }
                if oscillate_count >= target_oscillate && east_aligned {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "AutoDomain: 石化古树小碎步居中完成 (tree_x={tree_mid_x:.0}, mid={middle_x:.0}, oscillate={oscillate_count}, conf={conf:.2})"
                        ),
                    );
                    aligned = true;
                    break;
                }
            }
        } else {
            oscillate_count = 0;
            no_detect_count += 1;
            // 视野未看到古树：先向左巡逻，再向右巡逻
            let patrol_right = (no_detect_count / 30) % 2 == 1;
            if patrol_right {
                if left_down {
                    host.key_up(VK_A);
                    left_down = false;
                }
                if !right_down {
                    host.key_down(VK_D);
                    right_down = true;
                }
            } else {
                if right_down {
                    host.key_up(VK_D);
                    right_down = false;
                }
                if !left_down {
                    host.key_down(VK_A);
                    left_down = true;
                }
            }
        }
        host.sleep_ms(60);
    }

    if left_down {
        host.key_up(VK_A);
    }
    if right_down {
        host.key_up(VK_D);
    }

    if aligned {
        host.key_down(VK_W);
        host.sleep_ms(60);
        host.key_up(VK_W);
        host.sleep_ms(400);
    } else if !yolo_failed {
        host.on_log(
            LogLevel::Warn,
            "AutoDomain: 寻树居中超时，尝试直接向前接近石化古树".into(),
        );
    }

    // 4. 走到石化古树前直到出现 [F] 交互提示（对齐 C# WalkToPressF）
    if walk_until_interact_prompt_mode(host, 14, &tree_kw, cfg.short_movement)? {
        span.record("found", true);
        return Ok(true);
    }
    span.record("found", false);
    Ok(false)
}

fn try_claim_domain_reward(
    host: &mut CorePathingHost,
    cfg: &AutoDomainConfig,
) -> Result<bool, String> {
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.claim_reward",
        fsm = "domain",
        resin_used = tracing::field::Empty,
        out_of_resin = tracing::field::Empty
    );
    let _g = span.enter();

    // 检查是否直接弹出体力不足/补充弹窗
    if ocr_find_text(host, [0.22, 0.18, 0.78, 0.82], &["补充原粹树脂", "补充", "树脂不足"])?
        .is_some()
    {
        let refill_prefs: Vec<&str> = [
            cfg.use_transient_resin.then_some("须臾树脂"),
            cfg.use_fragile_resin.then_some("脆弱树脂"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut refilled = false;
        for kw in refill_prefs {
            if let Some((_, rx, ry)) = ocr_find_text(host, [0.20, 0.22, 0.80, 0.78], &[kw])? {
                host.mouse_left_click_client(rx, ry);
                host.sleep_ms(400);
                if let Some((_, cx, cy)) =
                    ocr_find_text(host, [0.45, 0.65, 0.82, 0.88], &["使用", "确认"])?
                {
                    host.mouse_left_click_client(cx, cy);
                    host.sleep_ms(900);
                    span.record("resin_used", kw);
                    refilled = true;
                    break;
                }
            }
        }
        if !refilled {
            span.record("out_of_resin", true);
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(400);
            return Ok(false);
        }
    }

    let resin_pref = effective_resin_priority(cfg);
    let hits = host.capture_ocr_roi(0.18, 0.22, 0.84, 0.82).unwrap_or_default();
    let find_right_use_button = |resin_hit: &bgi_pathing::OcrHit| -> Option<&bgi_pathing::OcrHit> {
        hits.iter()
            .filter(|h| {
                h.center_x > resin_hit.center_x + 120
                    && (h.center_y - resin_hit.center_y).abs() < 60
                    && h.text.contains("使用")
            })
            .min_by_key(|h| (h.center_y - resin_hit.center_y).abs())
    };

    for target_resin in &resin_pref {
        if let Some(resin_hit) = hits
            .iter()
            .find(|h| h.text.contains(target_resin.as_str()) && !h.text.contains("原石"))
        {
            // 优先匹配同行右侧独立「使用」按钮（对齐 C# PressUseResin，避免误点左侧说明文字）
            if let Some(use_btn) = find_right_use_button(resin_hit) {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "AutoDomain: 使用「{target_resin}」，点击右侧「使用」按钮 ({}, {})",
                        use_btn.center_x, use_btn.center_y
                    ),
                );
                host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                host.sleep_ms(60);
                host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                span.record("resin_used", target_resin.as_str());
                span.record("out_of_resin", false);
                return Ok(true);
            }
            // 兼容无独立右侧按钮的旧版样式（短按钮文案本身为“使用浓缩树脂 / 使用原粹树脂”）
            if resin_hit.text.contains("使用") && resin_hit.text.chars().count() <= 8 {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "AutoDomain: 点击「{}」({}, {})",
                        resin_hit.text, resin_hit.center_x, resin_hit.center_y
                    ),
                );
                host.mouse_left_click_client(resin_hit.center_x, resin_hit.center_y);
                host.sleep_ms(60);
                host.mouse_left_click_client(resin_hit.center_x, resin_hit.center_y);
                span.record("resin_used", target_resin.as_str());
                span.record("out_of_resin", false);
                return Ok(true);
            }
        }
    }

    // 安全兜底：仅在存在含「树脂」（且非原石）的行时点击其右侧「使用」按钮，绝不误花原石
    if let Some(resin_hit) = hits
        .iter()
        .find(|h| h.text.contains("树脂") && !h.text.contains("原石"))
        && let Some(use_btn) = find_right_use_button(resin_hit)
    {
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoDomain: 兜底使用「{}」，点击右侧「使用」按钮 ({}, {})",
                resin_hit.text, use_btn.center_x, use_btn.center_y
            ),
        );
        host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
        host.sleep_ms(60);
        host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
        span.record("resin_used", "fallback");
        span.record("out_of_resin", false);
        return Ok(true);
    }

    span.record("out_of_resin", true);
    host.key_tap(VK_ESCAPE, 40);
    host.sleep_ms(400);
    Ok(false)
}

fn exit_domain_cleanly(host: &mut CorePathingHost) -> Result<(), String> {
    // 1. 若当前在奖励结算页，优先点击底部「退出秘境 / 离开秘境 / 退出挑战」按钮
    //    注意排除底部倒计时提示「xxx秒后自动退出」，避免误点倒计时条后直接返回。
    for _ in 0..4 {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        let hits = host.capture_ocr_roi(0.12, 0.70, 0.88, 0.96).unwrap_or_default();
        if let Some(btn) = hits.iter().find(|h| {
            !h.text.contains("自动")
                && !h.text.contains("秒")
                && ["退出秘境", "离开秘境", "退出挑战"]
                    .iter()
                    .any(|kw| h.text.contains(kw))
        }) {
            host.on_log(
                LogLevel::Info,
                format!("AutoDomain: 点击结算页「{}」({}, {})", btn.text, btn.center_x, btn.center_y),
            );
            host.mouse_left_click_client(btn.center_x, btn.center_y);
            host.sleep_ms(400);
            if let Some((_, cx, cy)) =
                ocr_find_text(host, [0.35, 0.50, 0.80, 0.85], &["确认", "确定", "离开"])?
            {
                host.mouse_left_click_client(cx, cy);
            }
            let _ = wait_for_loading_to_clear(host, 18);
            return Ok(());
        }
        host.sleep_ms(300);
    }

    // 2. 兜底：不在结算页时逐次按 ESC（避免连按两次把刚弹出的确认框关掉）
    host.on_log(
        LogLevel::Info,
        "AutoDomain: 未检测到结算页退出按钮，尝试 ESC 呼出退出确认".into(),
    );
    for _ in 0..3 {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(700);
        let hits = host.capture_ocr_roi(0.35, 0.50, 0.80, 0.85).unwrap_or_default();
        if let Some(btn) = hits.iter().find(|h| {
            !h.text.contains("自动")
                && !h.text.contains("秒")
                && ["确认", "确定", "离开秘境", "退出秘境"]
                    .iter()
                    .any(|kw| h.text.contains(kw))
        }) {
            host.on_log(
                LogLevel::Info,
                format!("AutoDomain: 点击退出确认「{}」({}, {})", btn.text, btn.center_x, btn.center_y),
            );
            host.mouse_left_click_client(btn.center_x, btn.center_y);
            let _ = wait_for_loading_to_clear(host, 18);
            return Ok(());
        }
    }
    host.on_log(
        LogLevel::Warn,
        "AutoDomain: 未能确认点击退出秘境弹窗".into(),
    );
    Ok(())
}

pub(crate) fn run_auto_domain(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
) -> Result<u32, String> {
    run_auto_domain_with_fight_cfg(host, assets_dir, cfg, &AutoFightConfig::default())
}

pub(crate) fn run_auto_domain_with_fight_cfg(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
    fight_cfg: &AutoFightConfig,
) -> Result<u32, String> {
    let task_span = tracing::info_span!(
        target: "bgi::task",
        "domain.run",
        task_kind = "auto_domain",
        task_name = %if cfg.domain_name.trim().is_empty() {
            "current_domain"
        } else {
            cfg.domain_name.trim()
        },
        rounds = cfg.rounds as u64,
        party_name = %cfg.party_name,
        completed = tracing::field::Empty,
        ok = tracing::field::Empty,
        error = tracing::field::Empty
    );
    let _task_guard = task_span.enter();
    let res = run_auto_domain_inner(host, assets_dir, cfg, fight_cfg);
    match &res {
        Ok(completed) => {
            task_span.record("completed", *completed as u64);
            task_span.record("ok", true);
        }
        Err(err) => {
            task_span.record("ok", false);
            task_span.record("error", err.as_str());
        }
    }
    res
}

fn run_auto_domain_inner(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
    fight_cfg: &AutoFightConfig,
) -> Result<u32, String> {
    let unlimited = cfg.rounds == 0;
    let max_rounds = if unlimited { u32::MAX } else { cfg.rounds };
    host.focus_game_window();
    host.on_log(
        LogLevel::Info,
        format!(
            "AutoDomain: 启动自动秘境（秘境={}，轮数={}，队伍={}，树脂优先级={}）",
            if cfg.domain_name.trim().is_empty() {
                "当前位置直接进入"
            } else {
                cfg.domain_name.trim()
            },
            if unlimited {
                "刷到树脂耗尽".to_string()
            } else {
                cfg.rounds.to_string()
            },
            if cfg.party_name.trim().is_empty() {
                "当前队伍"
            } else {
                cfg.party_name.trim()
            },
            effective_resin_priority(cfg).join(" > ")
        ),
    );

    if !cfg.domain_name.trim().is_empty() {
        let enter_span = tracing::debug_span!(
            target: "bgi::fsm",
            "domain.teleport_and_enter",
            fsm = "domain",
            domain_name = %cfg.domain_name.trim()
        );
        let _eg = enter_span.enter();
        let domains = load_domains(assets_dir);
        let domain = domains
            .iter()
            .find(|d| d.name == cfg.domain_name.trim() || d.name.contains(cfg.domain_name.trim()))
            .ok_or_else(|| format!("未在 tp.json 中找到秘境: {}", cfg.domain_name))?;
        TpTask::teleport(host, domain.x, domain.y)?;
        host.sleep_ms(900);

        approach_and_open_domain_entrance(host, &domain.name, cfg.short_movement)?;
        host.sleep_ms(900);

        // 等待秘境界面加载后，若配置了周日奖励序号则先选中
        let mut entered = false;
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["单人挑战"])? {
                try_select_sunday_reward(host, &cfg.sunday_selected_value);
                host.mouse_left_click_client(x, y);
                host.sleep_ms(1000);
                entered = true;
                break;
            }
            host.sleep_ms(400);
        }
        if !entered {
            host.on_log(
                LogLevel::Warn,
                "AutoDomain: 未检测到单人挑战按钮，尝试直接确认开始挑战".into(),
            );
        }

        // 编队确认页：按配置切换队伍 -> 点击开始挑战
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["开始挑战"])? {
                try_switch_party_in_domain_lobby(host, &cfg.party_name)?;
                host.mouse_left_click_client(x, y);
                wait_for_loading_to_clear(host, 20)?;
                break;
            }
            host.sleep_ms(400);
        }
    }

    let mut completed = 0u32;
    let mut revive_retries = 0u8;
    let mut round = 1u32;
    while round <= max_rounds {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        let round_span = tracing::info_span!(
            target: "bgi::fsm",
            "domain.round",
            fsm = "domain",
            round = round as u64,
            branch = tracing::field::Empty
        );
        let _rg = round_span.enter();
        host.on_log(
            LogLevel::Info,
            if unlimited {
                format!("AutoDomain: 第 {round} 轮开始（刷到树脂耗尽）")
            } else {
                format!("AutoDomain: 第 {round}/{max_rounds} 轮开始")
            },
        );

        // 关闭地脉异常提示（宽区域多轮检测 + 右下角安全点兜底）
        dismiss_leyline_disorder_popup(host)?;

        // 前进至秘境钥匙并按 F 开启（第 2 轮及以后贴脸钥匙：先原地检 F + 小碎步防冲过）
        let _ = approach_and_start_domain_challenge(host, round, cfg.short_movement)?;

        // 执行秘境战斗（关闭大世界 L 键结束检测，改由「挑战达成 / 自动退出」OCR 判定）
        let strategy_override = (!cfg.strategy.trim().is_empty()).then_some(cfg.strategy.as_str());
        let fight_res =
            crate::fight_host::run_domain_fight_with_config(host, fight_cfg, strategy_override);

        // 检查是否挑战失败/角色全灭
        let failed_screen = ocr_find_text(
            host,
            [0.20, 0.15, 0.80, 0.88],
            &["挑战失败", "重新挑战", "复苏"],
        )?;
        if failed_screen.is_some() {
            if revive_retries < cfg.revive_retry_count {
                revive_retries += 1;
                round_span.record("branch", "revive_retry");
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "AutoDomain: 检测到挑战失败，尝试第 {revive_retries}/{} 次重新挑战",
                        cfg.revive_retry_count
                    ),
                );
                if let Some((_, rx, ry)) =
                    ocr_find_text(host, [0.20, 0.68, 0.85, 0.96], &["重新挑战", "再次挑战"])?
                {
                    host.mouse_left_click_client(rx, ry);
                    wait_for_loading_to_clear(host, 18)?;
                    continue;
                }
            }
            round_span.record("branch", "challenge_failed");
            let _ = exit_domain_cleanly(host);
            return Err("自动秘境挑战失败且已达到重试上限".into());
        }
        fight_res?;
        revive_retries = 0;

        // 战后延时后再寻找石化古树
        host.sleep_ms(cfg.fight_end_delay_ms.clamp(500, 15_000));
        if walk_to_petrified_tree(host, cfg)? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(900);
        } else {
            round_span.record("branch", "tree_not_found");
            let _ = exit_domain_cleanly(host);
            return Err("自动秘境战斗结束后未能找到石化古树".into());
        }

        // 领奖（按树脂优先级消费；树脂耗尽则优雅退出）
        if !try_claim_domain_reward(host, cfg)? {
            round_span.record("branch", "out_of_resin");
            host.on_log(LogLevel::Info, "AutoDomain: 树脂不足，退出秘境".into());
            exit_domain_cleanly(host)?;
            break;
        }

        completed += 1;
        round_span.record("branch", "claimed");
        host.sleep_ms(1600);
        // 轻点空白处跳过可能的圣遗物获得结算遮挡
        host.click_1080p(960, 200);
        host.sleep_ms(400);

        let want_continue = unlimited || round < max_rounds;
        if !want_continue {
            exit_domain_cleanly(host)?;
            break;
        }

        let mut continued = false;
        for _ in 0..10 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, bx, by)) =
                ocr_find_text(host, [0.20, 0.75, 0.85, 0.96], &["再次挑战", "继续挑战"])?
            {
                host.mouse_left_click_client(bx, by);
                host.sleep_ms(700);
                // 点击再次挑战后若弹出树脂不足弹窗，则关闭并退出秘境
                if ocr_find_text(host, [0.22, 0.18, 0.78, 0.82], &["补充原粹树脂", "补充", "树脂不足"])?
                    .is_some()
                {
                    host.on_log(LogLevel::Info, "AutoDomain: 树脂耗尽，结束秘境循环".into());
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(400);
                    exit_domain_cleanly(host)?;
                    break;
                }
                wait_for_loading_to_clear(host, 20)?;
                continued = true;
                break;
            }
            host.sleep_ms(400);
        }
        if !continued {
            let _ = exit_domain_cleanly(host);
            break;
        }
        round += 1;
    }

    if cfg.auto_salvage && completed > 0 && !host.is_cancelled() {
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoDomain: 秘境完成 {completed} 轮，开始战后自动分解 {}★及以下圣遗物",
                cfg.salvage_max_star
            ),
        );
        let salvage_log = host
            .cv_ocr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .log_publisher();
        if let Err(err) = crate::quick_tasks::run_artifact_salvage_execute(
            host.hwnd,
            host.mode,
            &host.capturer,
            &host.pool,
            &host.cv_ocr,
            &host.cancel,
            cfg.salvage_max_star,
            &salvage_log,
        ) {
            host.on_log(LogLevel::Warn, format!("AutoDomain: 战后圣遗物分解未完成: {err}"));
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

    #[test]
    fn effective_resin_priority_respects_flags_and_fallback() {
        let mut cfg = AutoDomainConfig {
            prefer_condensed: false,
            resin_priority_list: Vec::new(),
            use_transient_resin: true,
            use_fragile_resin: true,
            ..Default::default()
        };
        assert_eq!(
            effective_resin_priority(&cfg),
            vec!["原粹树脂", "浓缩树脂", "须臾树脂", "脆弱树脂"]
        );

        cfg.resin_priority_list = vec!["浓缩树脂".into(), "原粹树脂".into()];
        cfg.use_fragile_resin = false;
        assert_eq!(
            effective_resin_priority(&cfg),
            vec!["浓缩树脂", "原粹树脂", "须臾树脂"]
        );
    }

    #[test]
    fn auto_fight_config_maps_all_finish_and_guardian_fields() {
        let cfg = AutoFightConfig {
            timeout_secs: 240,
            team_names: "纳西妲, 久岐忍，行秋, 夜兰".into(),
            fast_check_enabled: true,
            fast_check_params: "4.5;白术;钟离".into(),
            rotate_find_enemy_enabled: true,
            skip_when_enemy_visible: true, // 互斥，应被旋转寻敌压制
            rotary_factor: 10,
            check_end_delay: "0.5;钟离,1.6;".into(),
            before_detect_delay_ms: 550,
            guardian_slot: 2,
            guardian_hold: true,
            guardian_combat_skip: true,
            burst_enabled: true,
            kazuha_pickup_enabled: false,
            pick_drops_after_fight_enabled: true,
            pick_drops_after_fight_secs: 20,
            battle_threshold_for_loot: 3,
            ..Default::default()
        };
        let param = crate::fight_host::build_fight_param(&cfg);
        assert_eq!(param.timeout_seconds, 240);
        assert_eq!(param.forced_team_names, vec!["纳西妲", "久岐忍", "行秋", "夜兰"]);
        assert!(param.finish.fast_check_enabled);
        assert!((param.finish.check_time_seconds - 4.5).abs() < 1e-6);
        assert_eq!(param.finish.check_names, vec!["白术", "钟离"]);
        assert!(param.finish.rotate_find_enemy_enabled);
        assert!(!param.finish.skip_when_enemy_visible);
        assert_eq!(param.finish.rotary_factor, 10);
        assert_eq!(param.finish.delay_time_ms, 500);
        assert_eq!(param.finish.delay_times.get("钟离"), Some(&1600));
        assert_eq!(param.finish.detect_delay_time_ms, 550);
        assert_eq!(param.guardian_slot, Some(2));
        assert!(param.guardian_hold);
        assert!(param.guardian_combat_skip);
        assert!(param.burst_enabled);
        assert!(!param.kazuha_pickup_enabled);
        assert_eq!(param.pick_drops_after_fight_seconds, 20);
        assert_eq!(param.battle_threshold_for_loot, 3);
    }
}
