//! 自动幽境危战状态机（对齐 C# `AutoStygianOnslaughtTask`）。
//!
//! 导航阶段（严禁未进本就在原地直接开打）：
//! `MainWorld` -> (F5) `EventMenu` -> `StygianOnslaughtPage` -> `TeleportMap`
//! -> `DomainEntrance` -> `DifficultySelect` -> `DomainLobby` -> `BossSelect` -> `BattleArena`
//!
//! 战斗与领奖循环：
//! 1. 进入战斗场地后前进 1.2s，调用 `run_stygian_fight_with_config`（禁用大世界 L 检测，按结算页退出）。
//! 2. 识别胜利（「返回」）/失败（「挑战失败」/「重新挑战」）：失败则重选 Boss 重试，胜利则点返回。
//! 3. 寻找并激活地脉之花，按 `prefer_condensed` 优先级点击同行右侧「使用」按钮（严禁误花原石）。
//! 4. 识别继续/退出弹窗，达到轮数或树脂不足时退出秘境并返回主界面。

use std::time::{Duration, Instant};

use bgi_control::{AutoStygianConfig, LogLevel};
use bgi_pathing::PathingHost;

use crate::daily_suite::{find_template_roi, is_in_main_ui, return_main_ui};
use crate::domain_leyline::{
    ocr_find_text, wait_for_f_prompt_while_moving, wait_for_loading_to_clear,
};
use crate::pathing_host::CorePathingHost;

const VK_W: u16 = 0x57;
const VK_F: u16 = 0x46;
const VK_F5: u16 = 0x74;
const VK_ESCAPE: u16 = 0x1B;

/// 幽境危战状态枚举（对齐 C# `StygianState`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StygianState {
    Unknown,
    MainWorld,
    EventMenu,
    StygianOnslaughtPage,
    TeleportMap,
    DomainEntrance,
    DifficultySelect,
    DomainLobby,
    BossSelect,
    BattleArena,
    BattleResultWin,
    BattleResultLose,
    LeylineFlowerPrompt,
    ResinSelect,
    ContinueOrExit,
}

/// 1080p 基准下的 Boss 位置（对齐 C# `SelectBoss`）。
pub(crate) fn boss_position_1080p(boss_num: u32) -> (i32, i32) {
    match boss_num {
        2 => (237, 541),
        3 => (203, 728),
        _ => (196, 346),
    }
}

/// 按当前画面状态执行优先级检测（快速模板 -> 模板+OCR -> 局部 OCR）。
fn detect_state(host: &mut CorePathingHost) -> Result<StygianState, String> {
    // 第一优先级：纯模板检测（零 OCR 开销）
    let has_af_confirm =
        find_template_roi(host, "ui.auto_fight.confirm", [0.45, 0.65, 0.90, 0.96], 0.78)?
            .is_some();
    let has_af_exit =
        find_template_roi(host, "ui.auto_fight.exit", [0.15, 0.65, 0.60, 0.96], 0.78)?.is_some();
    if has_af_confirm && has_af_exit {
        return Ok(StygianState::ContinueOrExit);
    }

    if host.detect_teleport_confirm_button()?.is_some() {
        return Ok(StygianState::TeleportMap);
    }

    let has_disorder =
        find_template_roi(host, "ui.leyline_disorder_icon", [0.0, 0.0, 0.30, 0.35], 0.78)?
            .is_some();
    if has_disorder {
        let has_inv =
            find_template_roi(host, "ui.inventory", [0.70, 0.0, 1.0, 0.20], 0.78)?.is_some();
        return Ok(if has_inv {
            StygianState::DomainLobby
        } else {
            StygianState::BattleArena
        });
    }

    if is_in_main_ui(host)? {
        return Ok(StygianState::MainWorld);
    }

    // 第二优先级：模板 + 局部 OCR
    if find_template_roi(host, "ui.white_cancel", [0.33, 0.72, 0.67, 0.98], 0.78)?.is_some()
        && ocr_find_text(host, [0.35, 0.70, 0.65, 0.92], &["返回"])?.is_some()
    {
        return Ok(StygianState::BattleResultWin);
    }
    if find_template_roi(host, "ui.white_confirm", [0.25, 0.55, 0.75, 0.95], 0.78)?.is_some()
        && ocr_find_text(host, [0.20, 0.30, 0.80, 0.62], &["挑战失败", "重新挑战"])?.is_some()
    {
        return Ok(StygianState::BattleResultLose);
    }

    // 第三优先级：局部 OCR（坐标对齐 C# AutoStygianOnslaughtTask.cs）
    let mid_hits = host
        .capture_ocr_roi(0.20, 0.20, 0.80, 0.80)
        .unwrap_or_default();
    if mid_hits.iter().any(|h| h.text.contains("地脉之花")) {
        if mid_hits
            .iter()
            .any(|h| h.text.contains("浓缩树脂") || h.text.contains("原粹树脂"))
        {
            return Ok(StygianState::ResinSelect);
        }
        return Ok(StygianState::LeylineFlowerPrompt);
    }

    let right_hits = host
        .capture_ocr_roi(0.50, 0.0, 1.0, 1.0)
        .unwrap_or_default();
    if right_hits.iter().any(|h| h.text.contains("角色预览"))
        && right_hits.iter().any(|h| h.text.contains("开始挑战"))
    {
        return Ok(StygianState::BossSelect);
    }
    if right_hits.iter().any(|h| h.text.contains("单人挑战")) {
        return Ok(StygianState::DifficultySelect);
    }

    // 秘境入口：(1223,510)-(1376,566) @ 1080p，适当放宽 ROI 提高容错
    if ocr_find_text(host, [0.60, 0.44, 0.76, 0.56], &["幽境危战"])?.is_some() {
        return Ok(StygianState::DomainEntrance);
    }
    // 活动菜单：(125,142)-(238,170) @ 1080p
    if ocr_find_text(host, [0.05, 0.11, 0.16, 0.19], &["活动一览"])?.is_some() {
        return Ok(StygianState::EventMenu);
    }
    // 幽境危战活动详情页：(1135,278)-(1400,353) @ 1080p
    if ocr_find_text(host, [0.56, 0.23, 0.76, 0.36], &["幽境危战"])?.is_some() {
        return Ok(StygianState::StygianOnslaughtPage);
    }

    Ok(StygianState::Unknown)
}

/// 在活动菜单左侧列表中查找并点击「幽境危战」。
fn handle_event_menu(host: &mut CorePathingHost) -> Result<(), String> {
    host.on_log(LogLevel::Info, "AutoStygian: 在活动菜单中查找幽境危战".into());
    let (vw, vh) = host.viewport_size();
    let sx = vw.max(1) as f64 / 1920.0;
    let sy = vh.max(1) as f64 / 1080.0;
    let center_x = (343.0 * sx).round() as i32;
    let top_y = (328.0 * sy).round() as i32;
    let bot_y = (728.0 * sy).round() as i32;

    // 先检查当前可见列表
    if let Some((_, x, y)) = ocr_find_text(host, [0.10, 0.18, 0.26, 0.80], &["幽境危战"])? {
        host.mouse_left_click_client(x, y);
        host.sleep_ms(400);
        return Ok(());
    }

    // 最多滑动 2 次（先往下拖动使内容上滚，未命中再反向拖动）
    for attempt in 0..2 {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        let (y1, y2) = if attempt == 0 {
            (top_y, bot_y)
        } else {
            (bot_y, top_y)
        };
        host.mouse_left_click_client(center_x, y1);
        host.sleep_ms(100);
        host.mouse_drag_client(center_x, y1, center_x, y2);
        host.sleep_ms(500);
        if let Some((_, x, y)) = ocr_find_text(host, [0.10, 0.18, 0.26, 0.80], &["幽境危战"])? {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(400);
            return Ok(());
        }
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoStygian: 第 {} 次未找到幽境危战，尝试反向滑动",
                attempt + 1
            ),
        );
    }
    Ok(())
}

/// 处理幽境危战活动详情页：返回 `Ok(true)` 表示活动已结束。
fn handle_stygian_page(host: &mut CorePathingHost) -> Result<bool, String> {
    let status_hits = host
        .capture_ocr_roi(0.32, 0.68, 0.48, 0.78)
        .unwrap_or_default();
    if status_hits.iter().any(|h| h.text.contains("紊乱爆发期"))
        && status_hits.iter().any(|h| h.text.contains("已结束"))
    {
        host.on_log(
            LogLevel::Info,
            "AutoStygian: 检测到紊乱爆发期已结束，按 Esc 返回主界面".into(),
        );
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(400);
        return Ok(true);
    }
    if let Some((_, x, y)) = ocr_find_text(host, [0.50, 0.0, 1.0, 1.0], &["前往挑战"])? {
        host.on_log(LogLevel::Info, "AutoStygian: 点击前往挑战".into());
        host.mouse_left_click_client(x, y);
        host.sleep_ms(600);
    } else {
        host.on_log(LogLevel::Warn, "AutoStygian: 未找到「前往挑战」按钮".into());
    }
    Ok(false)
}

/// 在难度选择界面切换到「困难」模式并点击确认进入。
fn handle_difficulty_select(host: &mut CorePathingHost) -> Result<(), String> {
    host.on_log(LogLevel::Info, "AutoStygian: 选择困难难度并进入".into());
    let mut confirmed_hard = false;
    for _ in 0..10 {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        if ocr_find_text(host, [0.0, 0.0, 1.0, 0.22], &["困难"])?.is_some() {
            confirmed_hard = true;
            break;
        }
        if let Some((_, x, y)) = ocr_find_text(host, [0.0, 0.0, 0.50, 0.20], &["至危挑战"])? {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(500);
            continue;
        }
        if let Some((_, x, y)) = ocr_find_text(host, [0.0, 0.0, 0.50, 0.20], &["常规挑战"])? {
            let (vw, _) = host.viewport_size();
            let offset_x = (400.0 * (vw.max(1) as f64 / 1920.0)).round() as i32;
            host.mouse_left_click_client(x + offset_x, y);
            host.sleep_ms(500);
        } else {
            host.click_1080p(1300, 190);
            host.sleep_ms(500);
        }
        if let Some((_, x, y)) = ocr_find_text(host, [0.20, 0.10, 0.90, 0.80], &["困难"])? {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(300);
        }
    }
    if confirmed_hard {
        host.on_log(LogLevel::Info, "AutoStygian: 已确认困难模式".into());
    } else {
        host.on_log(
            LogLevel::Warn,
            "AutoStygian: 切换困难模式未确认，继续尝试进入".into(),
        );
    }

    let enter_btn = find_template_roi(host, "ui.white_confirm", [0.45, 0.72, 0.98, 0.99], 0.75)?
        .map(|(x, y, _, _, _)| (x, y))
        .or_else(|| {
            ocr_find_text(host, [0.50, 0.70, 1.0, 1.0], &["单人挑战"])
                .ok()
                .flatten()
                .map(|(_, x, y)| (x, y))
        });
    if let Some((x, y)) = enter_btn {
        host.mouse_left_click_client(x, y);
        wait_for_loading_to_clear(host, 20)?;
    } else {
        host.on_log(LogLevel::Warn, "AutoStygian: 未找到进入确认按钮".into());
    }
    Ok(())
}

/// 在秘境门厅向前走到钥匙并按 F 交互。
fn handle_domain_lobby(host: &mut CorePathingHost) -> Result<(), String> {
    host.on_log(LogLevel::Info, "AutoStygian: 步行前往钥匙".into());
    let found = wait_for_f_prompt_while_moving(host, Some(VK_W), 14, false)?;
    if found {
        host.key_tap(VK_F, 50);
        host.sleep_ms(700);
    } else {
        host.on_log(
            LogLevel::Warn,
            "AutoStygian: 门厅内未检测到钥匙 [F] 提示，尝试原地按 F".into(),
        );
        host.key_tap(VK_F, 50);
        host.sleep_ms(600);
    }
    Ok(())
}

/// 在 Boss 选择界面点击目标 Boss 并开始挑战。
fn handle_boss_select(host: &mut CorePathingHost, boss_num: u32) -> Result<(), String> {
    let (bx, by) = boss_position_1080p(boss_num);
    host.on_log(
        LogLevel::Info,
        format!("AutoStygian: 选择 BOSS #{boss_num} 并开始挑战"),
    );
    host.click_1080p(bx, by);
    host.sleep_ms(300);

    let start_btn = find_template_roi(host, "ui.white_confirm", [0.45, 0.72, 0.98, 0.99], 0.75)?
        .map(|(x, y, _, _, _)| (x, y))
        .or_else(|| {
            ocr_find_text(host, [0.50, 0.70, 1.0, 1.0], &["开始挑战"])
                .ok()
                .flatten()
                .map(|(_, x, y)| (x, y))
        });
    if let Some((x, y)) = start_btn {
        host.mouse_left_click_client(x, y);
        wait_for_loading_to_clear(host, 20)?;
    } else {
        host.on_log(LogLevel::Warn, "AutoStygian: 未找到「开始挑战」按钮".into());
    }
    Ok(())
}

/// 阶段 1：导航并进入 `BattleArena`。返回 `Ok(false)` 表示活动已结束。
fn navigate_to_battle_arena(host: &mut CorePathingHost) -> Result<bool, String> {
    let deadline = Instant::now() + Duration::from_secs(120);
    let mut last_state = StygianState::Unknown;
    let mut unknown_streak = 0u32;
    let mut event_menu_attempts = 0u32;

    while Instant::now() < deadline {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        if host.detect_loading().unwrap_or(false) {
            host.sleep_ms(500);
            continue;
        }
        let state = detect_state(host)?;
        if state != last_state {
            host.on_log(
                LogLevel::Info,
                format!("AutoStygian: 状态 {last_state:?} -> {state:?}"),
            );
            last_state = state;
        }

        match state {
            StygianState::BattleArena => return Ok(true),
            StygianState::MainWorld => {
                unknown_streak = 0;
                host.on_log(LogLevel::Info, "AutoStygian: 打开活动菜单 (F5)".into());
                host.key_tap(VK_F5, 50);
                host.sleep_ms(800);
            }
            StygianState::EventMenu => {
                unknown_streak = 0;
                event_menu_attempts += 1;
                if event_menu_attempts > 3 {
                    return Err("幽境危战导航失败：活动菜单中未找到幽境危战入口".to_string());
                }
                handle_event_menu(host)?;
            }
            StygianState::StygianOnslaughtPage => {
                unknown_streak = 0;
                if handle_stygian_page(host)? {
                    return Ok(false);
                }
            }
            StygianState::TeleportMap => {
                unknown_streak = 0;
                if let Some((x, y)) = host.detect_teleport_confirm_button()? {
                    host.on_log(LogLevel::Info, "AutoStygian: 点击传送按钮".into());
                    host.mouse_left_click_client(x, y);
                    wait_for_loading_to_clear(host, 18)?;
                }
            }
            StygianState::DomainEntrance => {
                unknown_streak = 0;
                host.on_log(LogLevel::Info, "AutoStygian: 交互秘境入口".into());
                host.key_tap(VK_F, 50);
                host.sleep_ms(800);
            }
            StygianState::DifficultySelect => {
                unknown_streak = 0;
                handle_difficulty_select(host)?;
            }
            StygianState::DomainLobby => {
                unknown_streak = 0;
                handle_domain_lobby(host)?;
            }
            StygianState::BossSelect => {
                unknown_streak = 0;
                handle_boss_select(host, 1)?;
            }
            StygianState::LeylineFlowerPrompt | StygianState::ResinSelect => {
                return Err("AutoStygian: 当前处于地脉花领奖界面，请先退出秘境再启动".to_string());
            }
            StygianState::BattleResultWin => {
                unknown_streak = 0;
                if let Some((_, x, y)) = ocr_find_text(host, [0.35, 0.70, 0.65, 0.92], &["返回"])?
                {
                    host.mouse_left_click_client(x, y);
                    host.sleep_ms(800);
                }
            }
            StygianState::BattleResultLose => {
                unknown_streak = 0;
                if let Some((x, y, _, _, _)) =
                    find_template_roi(host, "ui.white_confirm", [0.25, 0.55, 0.75, 0.95], 0.75)?
                {
                    host.mouse_left_click_client(x, y);
                    host.sleep_ms(800);
                }
            }
            StygianState::ContinueOrExit => {
                unknown_streak = 0;
                if let Some((x, y, _, _, _)) =
                    find_template_roi(host, "ui.auto_fight.exit", [0.15, 0.65, 0.60, 0.96], 0.75)?
                {
                    host.mouse_left_click_client(x, y);
                    host.sleep_ms(800);
                }
            }
            StygianState::Unknown => {
                unknown_streak += 1;
                if unknown_streak == 4 {
                    host.on_log(
                        LogLevel::Warn,
                        "AutoStygian: 未知界面，尝试返回主界面".into(),
                    );
                    let _ = return_main_ui(host, 6);
                } else {
                    host.sleep_ms(500);
                }
            }
        }
    }
    Err(format!(
        "幽境危战导航超时：未能进入战斗场地（最后状态={last_state:?}）"
    ))
}

/// 等待目标状态之一出现（用于战斗结果、奖励界面、继续/退出等转场）。
fn wait_for_any_state(
    host: &mut CorePathingHost,
    targets: &[StygianState],
    timeout_secs: u64,
) -> Result<StygianState, String> {
    let deadline = Instant::now() + Duration::from_secs(timeout_secs);
    while Instant::now() < deadline {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        let s = detect_state(host)?;
        if targets.contains(&s) {
            return Ok(s);
        }
        host.sleep_ms(400);
    }
    Ok(StygianState::Unknown)
}

/// 寻找地脉之花并按 F 交互直到打开树脂选择弹窗。
fn has_activate_prompt(host: &mut CorePathingHost) -> Result<bool, String> {
    if host.has_interact_f_prompt().unwrap_or(false) {
        return Ok(true);
    }
    Ok(ocr_find_text(host, [0.54, 0.35, 0.86, 0.72], &["激活", "地脉", "之花"])?.is_some())
}

fn find_and_interact_leyline_flower(host: &mut CorePathingHost) -> Result<bool, String> {
    if !has_activate_prompt(host)? {
        // 先朝 `ui.chest_tip` 指示方向或正前方行走直至出现交互提示（最多 20s）。
        let deadline = Instant::now() + Duration::from_secs(20);
        host.key_down(VK_W);
        let walk_res = loop {
            if host.is_cancelled() {
                break Err("幽境危战已取消".to_string());
            }
            if Instant::now() >= deadline {
                break Ok(false);
            }
            if host.has_interact_f_prompt().unwrap_or(false) {
                break Ok(true);
            }
            if let Some((tx, _, _, _, _)) =
                find_template_roi(host, "ui.chest_tip", [0.15, 0.15, 0.85, 0.85], 0.72)
                    .ok()
                    .flatten()
            {
                let (vw, _) = host.viewport_size();
                let dx = ((tx - (vw as i32 / 2)) / 6).clamp(-180, 180);
                if dx.abs() > 15 {
                    host.mouse_move_rel(dx, 0);
                }
            }
            host.sleep_ms(120);
        };
        host.key_up(VK_W);
        if !walk_res? && !has_activate_prompt(host)? {
            host.on_log(LogLevel::Warn, "AutoStygian: 未检测到地脉之花交互提示".into());
            return Ok(false);
        }
    }

    for _ in 0..10 {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        host.key_tap(VK_F, 50);
        host.sleep_ms(300);
        if ocr_find_text(host, [0.20, 0.20, 0.80, 0.80], &["地脉之花"])?.is_some() {
            host.on_log(LogLevel::Info, "AutoStygian: 成功交互地脉之花".into());
            return Ok(true);
        }
    }
    Ok(false)
}

/// 在树脂选择弹窗中按优先级点击同行右侧「使用」按钮（严禁误花原石）。
fn claim_stygian_reward(host: &mut CorePathingHost, prefer_condensed: bool) -> Result<bool, String> {
    let hits = host
        .capture_ocr_roi(0.20, 0.20, 0.82, 0.80)
        .unwrap_or_default();
    let prefs: &[&str] = if prefer_condensed {
        &["浓缩树脂", "原粹树脂"]
    } else {
        &["原粹树脂", "浓缩树脂"]
    };

    for kw in prefs {
        if let Some(rh) = hits
            .iter()
            .find(|h| h.text.contains(kw) && !h.text.contains("原石"))
            && let Some(use_btn) = hits
                .iter()
                .filter(|h| {
                    h.center_x > rh.center_x + 120
                        && (h.center_y - rh.center_y).abs() < 60
                        && h.text.contains("使用")
                })
                .min_by_key(|h| (h.center_y - rh.center_y).abs())
        {
            host.on_log(
                LogLevel::Info,
                format!(
                    "AutoStygian: 使用「{kw}」，点击右侧「使用」按钮 ({}, {})",
                    use_btn.center_x, use_btn.center_y
                ),
            );
            host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
            host.sleep_ms(60);
            host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
            return Ok(true);
        }
    }

    host.on_log(
        LogLevel::Info,
        "AutoStygian: 树脂不足或无可用领取选项，退出循环".into(),
    );
    Ok(false)
}

/// 退出幽境危战并返回主界面（对齐 C# `ExitDomain`）。
fn exit_stygian_domain(host: &mut CorePathingHost) -> Result<(), String> {
    if is_in_main_ui(host)? {
        return Ok(());
    }
    for _ in 0..5 {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(700);
        if let Some((x, y, _, _, _)) =
            find_template_roi(host, "ui.exit_door", [0.0, 0.0, 0.25, 1.0], 0.78)?
        {
            host.on_log(LogLevel::Info, "AutoStygian: 点击退出秘境按钮".into());
            host.mouse_left_click_client(x, y);
            host.sleep_ms(600);
            break;
        }
        if let Some((_, x, y)) =
            ocr_find_text(host, [0.30, 0.50, 0.80, 0.85], &["离开", "退出", "确认"])?
        {
            host.mouse_left_click_client(x, y);
            host.sleep_ms(600);
            break;
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        if is_in_main_ui(host)? {
            host.on_log(LogLevel::Info, "AutoStygian: 退出秘境完成".into());
            host.sleep_ms(1000);
            return Ok(());
        }
        host.sleep_ms(400);
    }
    Ok(())
}

/// 幽境危战完整入口（对齐 C# `AutoStygianOnslaughtTask`）。
pub(crate) fn run_auto_stygian(
    host: &mut CorePathingHost,
    cfg: &AutoStygianConfig,
) -> Result<u32, String> {
    let target = cfg.rounds.max(1);
    let strategy = (!cfg.strategy.trim().is_empty()).then_some(cfg.strategy.as_str());
    let fight_cfg = host.fight_config_override.clone().unwrap_or_else(|| {
        crate::config_store::load_config(&crate::config_store::config_path())
            .map(|c| c.auto_fight)
            .unwrap_or_default()
    });

    host.ensure_focus()?;
    host.on_log(
        LogLevel::Info,
        format!("AutoStygian: 启动幽境危战状态机（目标 {target} 轮）"),
    );

    // 阶段 1：必须真正导航进入 BattleArena 才能开打。
    if !navigate_to_battle_arena(host)? {
        return Ok(0);
    }

    // 阶段 2：战斗与领奖循环。
    let mut completed = 0u32;
    let mut lose_retries = 0u32;
    while completed < target {
        if host.is_cancelled() {
            return Err("幽境危战已取消".to_string());
        }
        host.on_log(
            LogLevel::Info,
            format!("AutoStygian: 第 {}/{} 轮挑战", completed + 1, target),
        );

        // 对齐 C# PrepareForBattleLoop：延时 1.5s 后向前移动 1.2s 靠近 Boss
        host.sleep_ms(1500);
        host.key_down(VK_W);
        host.sleep_ms(1200);
        host.key_up(VK_W);

        crate::fight_host::run_stygian_fight_with_config(host, &fight_cfg, strategy)?;

        // 等待结算页（胜利返回 / 挑战失败）
        let result_state = wait_for_any_state(
            host,
            &[
                StygianState::BattleResultWin,
                StygianState::BattleResultLose,
            ],
            60,
        )?;

        if result_state == StygianState::BattleResultLose {
            lose_retries += 1;
            host.on_log(
                LogLevel::Warn,
                format!("AutoStygian: 挑战失败（第 {lose_retries} 次），返回 Boss 选择重开"),
            );
            if let Some((x, y, _, _, _)) =
                find_template_roi(host, "ui.white_confirm", [0.25, 0.55, 0.75, 0.95], 0.75)?
            {
                host.mouse_left_click_client(x, y);
            }
            if lose_retries >= 3 {
                let _ = exit_stygian_domain(host);
                return Err("幽境危战连续挑战失败 3 次，已停止".to_string());
            }
            if wait_for_any_state(host, &[StygianState::BossSelect], 30)?
                == StygianState::BossSelect
            {
                handle_boss_select(host, 1)?;
                let _ = wait_for_any_state(host, &[StygianState::BattleArena], 30)?;
                continue;
            }
            break;
        }
        lose_retries = 0;

        // 胜利：点击返回按钮
        if let Some((x, y, _, _, _)) =
            find_template_roi(host, "ui.white_cancel", [0.33, 0.72, 0.67, 0.98], 0.75)?
        {
            host.mouse_left_click_client(x, y);
        } else if let Some((_, x, y)) = ocr_find_text(host, [0.35, 0.70, 0.65, 0.92], &["返回"])?
        {
            host.mouse_left_click_client(x, y);
        }
        host.sleep_ms(600);

        // 对齐 C#：向前迈一步避免直接站在地脉花正中，等 2s 后寻找地脉花
        host.key_down(VK_W);
        host.sleep_ms(200);
        host.key_up(VK_W);
        host.sleep_ms(2000);

        if !find_and_interact_leyline_flower(host)? {
            host.on_log(
                LogLevel::Warn,
                "AutoStygian: 本轮未能成功打开地脉之花界面，退出循环".into(),
            );
            break;
        }

        let resin_state = wait_for_any_state(host, &[StygianState::ResinSelect], 10)?;
        if resin_state != StygianState::ResinSelect {
            host.on_log(
                LogLevel::Warn,
                "AutoStygian: 未检测到树脂选择弹窗，退出循环".into(),
            );
            break;
        }

        if !claim_stygian_reward(host, cfg.prefer_condensed)? {
            break;
        }
        completed += 1;
        host.sleep_ms(1000);

        // 等待继续/退出弹窗
        let next_state = wait_for_any_state(host, &[StygianState::ContinueOrExit], 10)?;
        let is_last = completed >= target;
        if next_state == StygianState::ContinueOrExit {
            if is_last {
                if let Some((x, y, _, _, _)) =
                    find_template_roi(host, "ui.auto_fight.exit", [0.15, 0.65, 0.60, 0.96], 0.75)?
                {
                    host.mouse_left_click_client(x, y);
                }
                break;
            }
            if let Some((x, y, _, _, _)) =
                find_template_roi(host, "ui.auto_fight.confirm", [0.45, 0.65, 0.90, 0.96], 0.75)?
            {
                host.mouse_left_click_client(x, y);
                host.sleep_ms(60);
                host.mouse_left_click_client(x, y);
            }
            let _ = wait_for_any_state(host, &[StygianState::BattleArena], 60)?;
        } else if is_last {
            break;
        }
    }

    // 阶段 3：退出秘境回到大世界。
    let _ = exit_stygian_domain(host);
    Ok(completed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boss_positions_match_csharp_reference() {
        assert_eq!(boss_position_1080p(1), (196, 346));
        assert_eq!(boss_position_1080p(2), (237, 541));
        assert_eq!(boss_position_1080p(3), (203, 728));
        assert_eq!(boss_position_1080p(99), (196, 346));
    }
}
