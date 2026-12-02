//! 战斗结束检测与寻敌旋转（移植 `AutoFightTask.CheckFightFinish` + `AutoFightSeek.SeekAndFightAsync`）。

use std::collections::HashMap;
use std::time::Instant;

use crate::fight::io::{FightIo, FightLogLevel as L, fight_vk};

/// 结束检测配置（`TaskFightFinishDetectConfig`）。
///
/// [`FinishDetectConfig::default`] = C# 字段默认值；
/// 寻路 party 配置入口（`AutoFightConfig`）默认值不同：`delay_time_ms=400`
/// （CheckEndDelay "0.4;钟离,1.4;"）、`detect_delay_time_ms=400`（BeforeDetectDelay 0.4）、
/// `paimon_end_check_enabled=false`，见 [`crate::fight::engine::FightParam::for_pathing_party`]。
#[derive(Debug, Clone)]
pub struct FinishDetectConfig {
    /// 检查前延时（毫秒），默认 1500
    pub delay_time_ms: i32,
    /// 按键后到截屏的延时（毫秒），默认 450
    pub detect_delay_time_ms: i32,
    /// FastCheck：两次检查最小间隔（秒），默认 5
    pub check_time_seconds: f64,
    /// FastCheck：触发检查的角色名
    pub check_names: Vec<String>,
    /// 角色专属检查前延时（毫秒），来自 CheckEndDelay `名字,秒`
    pub delay_times: HashMap<String, i32>,
    pub fast_check_enabled: bool,
    /// 按 L 后派蒙头像仍可见 → L 未生效（主界面）→ 按 X 取消
    pub paimon_end_check_enabled: bool,
    pub paimon_end_check_delay_ms: i32,
    /// 敌人血条可见时跳过检查（连续最多 5 次）
    pub skip_when_enemy_visible: bool,
    /// 旋转寻敌模式（与 skip_when_enemy_visible 互斥）
    pub rotate_find_enemy_enabled: bool,
    /// 开战后 N 秒内一律视为未结束
    pub block_check_before_battle_seconds: u32,
    /// 旋转因子 1-13（映射表见 [`rotary_factor_delay`]）
    pub rotary_factor: i32,
}

impl Default for FinishDetectConfig {
    fn default() -> Self {
        Self {
            delay_time_ms: 1500,
            detect_delay_time_ms: 450,
            check_time_seconds: 5.0,
            check_names: Vec::new(),
            delay_times: HashMap::new(),
            fast_check_enabled: false,
            paimon_end_check_enabled: true,
            paimon_end_check_delay_ms: 75,
            skip_when_enemy_visible: false,
            rotate_find_enemy_enabled: false,
            block_check_before_battle_seconds: 0,
            rotary_factor: 6,
        }
    }
}

/// 跨检查保持的判定状态（C# 静态字段 `_skipCheckCounter`/`RotationCount` 的实例化）。
#[derive(Debug, Clone, Default)]
pub struct FinishState {
    /// 敌人可见跳过检查的连续计数（上限 5）
    pub skip_check_counter: u32,
    /// 旋转寻敌轮数（>=6 时主循环强制结束战斗）
    pub rotation_count: i32,
    /// 最近一次"仍在战斗"的时间
    pub last_fight_flag_time: Option<Instant>,
}

/// 旋转因子 → 每步基础延时（`RotaryFactorMapping`：1→100ms … 13→-60ms）。
pub fn rotary_factor_delay(rotary_factor: i32) -> i32 {
    const MAP: [i32; 13] = [100, 90, 80, 70, 60, 45, 30, 15, 6, 1, -10, -50, -60];
    let idx = rotary_factor.clamp(1, 13) as usize - 1;
    MAP[idx]
}

/// `IsYellow(r,g,b)`：200≤r,g≤255 且 0≤b≤100（入参为 BGR 元组）。
pub fn is_yellow_px(bgr: (u8, u8, u8)) -> bool {
    let (b, g, r) = bgr;
    (200..=255).contains(&r) && (200..=255).contains(&g) && (0..=100).contains(&b)
}

/// `IsWhite(r,g,b)`：三分量均 240-255（入参为 BGR 元组）。
pub fn is_white_px(bgr: (u8, u8, u8)) -> bool {
    let (b, g, r) = bgr;
    (240..=255).contains(&r) && (240..=255).contains(&g) && (240..=255).contains(&b)
}

/// `CheckFightFinish` 移植。返回 Ok(true) = 战斗结束。
///
/// `delay_time_ms` 来自主循环（可被角色专属 `DelayTimes` 覆盖），`detect_delay_time_ms`
/// 来自配置。流程：开战阻断 → 敌人可见跳过 → 旋转寻敌(可选) → 延时 → 按 L 打开编队界面
/// → 派蒙检查(可选) → 进度条两像素白/黄判定 → 按 X 关闭，成功再按 L 取消换队。
#[allow(clippy::too_many_arguments)]
pub fn check_fight_finish(
    io: &mut dyn FightIo,
    config: &FinishDetectConfig,
    delay_time_ms: i32,
    detect_delay_time_ms: i32,
    fight_start: Instant,
    state: &mut FinishState,
    now: Instant,
) -> Result<bool, String> {
    // ① 开战阻断：刷新检查时间但不判定
    if config.block_check_before_battle_seconds > 0 {
        let elapsed = now.duration_since(fight_start).as_secs();
        if elapsed < config.block_check_before_battle_seconds as u64 {
            state.last_fight_flag_time = Some(now);
            return Ok(false);
        }
    }
    state.last_fight_flag_time = Some(now);

    // ② 敌人可见跳过：连续最多 5 次
    if config.skip_when_enemy_visible {
        if state.skip_check_counter < 5 && !io.find_blood_bars().is_empty() {
            state.skip_check_counter += 1;
            return Ok(false);
        }
        state.skip_check_counter = 0;
    }

    // ③ 旋转寻敌模式：Some(true)=结束 / Some(false)=有敌人 / None=没找到
    // 与 C# AutoFightTask.CheckFightFinish 一致：此处传 is_end_check = false（retry_count 从 0 起，
    // 才会执行首次编队检查与 rotation_count == 3 中键回正）。
    if config.rotate_find_enemy_enabled {
        match seek_and_fight(
            io,
            false,
            delay_time_ms,
            detect_delay_time_ms,
            config.rotary_factor,
            &mut state.rotation_count,
        ) {
            Some(true) => {
                io.log(L::Info, "识别到战斗结束-旋转".to_string());
                return Ok(true);
            }
            Some(false) => {
                state.rotation_count = 0;
                return Ok(false);
            }
            None => {
                state.rotation_count += 1;
                // 落入下方编队界面像素判定（旋转模式无前置延时）
            }
        }
    } else {
        io.sleep_ms(delay_time_ms.max(0) as u64);
    }

    // ④ 按 L 打开编队界面
    io.key_tap(fight_vk::OPEN_PARTY_SETUP, 40);

    // ⑤ 派蒙辅助检测：按 L 后派蒙头像仍可见 → 未进入编队界面
    if config.paimon_end_check_enabled {
        io.sleep_ms(config.paimon_end_check_delay_ms.max(0) as u64);
        if io.is_in_main_ui() {
            io.key_tap(fight_vk::DROP, 40);
            return Ok(false);
        }
        let rest = detect_delay_time_ms - config.paimon_end_check_delay_ms;
        io.sleep_ms(rest.max(0) as u64);
    } else {
        io.sleep_ms(detect_delay_time_ms.max(0) as u64);
    }

    // ⑥ 编队界面右侧"结束进度条"两像素判定
    let pixels = io.party_progress_pixels();
    io.key_tap(fight_vk::DROP, 40); // 按 X 关闭编队界面
    if let Some([white_tile, progress]) = pixels {
        if is_white_px(white_tile) && is_yellow_px(progress) {
            // 再按一次 L 取消正在进行的换队
            io.key_tap(fight_vk::OPEN_PARTY_SETUP, 40);
            return Ok(true);
        }
    }
    if config.rotate_find_enemy_enabled {
        move_forward_to_enemy(io);
    }
    Ok(false)
}

/// `MoveForwardTask.MoveForwardAsync`（`AutoFightSeek.cs:30-221`）移植：
/// 按首个敌人血条的画面区域与血条高度（≤6 视为远处）沿对应方向移动 1s 靠近敌人。
pub fn move_forward_to_enemy(io: &mut dyn FightIo) {
    let bars = io.find_blood_bars();
    let Some(&(x, y, _, height)) = bars.first() else {
        return;
    };
    let move_dir = |io: &mut dyn FightIo, vks: &[u16]| {
        for &vk in vks {
            io.key_down(vk);
        }
        io.sleep_ms(1000);
        for &vk in vks {
            io.key_up(vk);
        }
    };
    if x < 580 || x > 1315 || y > 800 {
        if height <= 6 {
            if x < 500 && y < 800 {
                move_dir(io, &[fight_vk::MOVE_FORWARD, fight_vk::MOVE_LEFT]);
            } else if x > 1315 && y < 800 {
                move_dir(io, &[fight_vk::MOVE_FORWARD, fight_vk::MOVE_RIGHT]);
            } else if x < 500 && y > 800 {
                move_dir(io, &[fight_vk::MOVE_BACKWARD, fight_vk::MOVE_LEFT]);
            } else if x > 1315 && y > 800 {
                move_dir(io, &[fight_vk::MOVE_BACKWARD, fight_vk::MOVE_RIGHT]);
            } else if y < 800 {
                move_dir(io, &[fight_vk::MOVE_FORWARD]);
            } else if y > 800 {
                move_dir(io, &[fight_vk::MOVE_BACKWARD]);
            }
        } else {
            io.key_tap(fight_vk::MOVE_BACKWARD, 40);
        }
    } else if height > 6 {
        io.key_tap(fight_vk::MOVE_BACKWARD, 40);
    } else if x < 1315 && x > 500 && y < 800 && height > 2 {
        move_dir(io, &[fight_vk::MOVE_FORWARD]);
    } else if x < 1315 && x > 500 && y > 800 && height > 2 {
        move_dir(io, &[fight_vk::MOVE_BACKWARD]);
    } else {
        io.key_tap(fight_vk::MOVE_BACKWARD, 40);
    }
}

/// `AutoFightSeek.SeekAndFightAsync` 移植。
///
/// 返回 `Some(true)`=战斗结束（编队像素判定），`Some(false)`=画面内有敌人，
/// `None`=没找到敌人。血条 CV（1500×900 裁剪 + 阈值 BGR(255,90,90) + 连通域 + 左侧 UI 过滤）
/// 由 [`FightIo::find_blood_bars`] 提供；首条血条参与高度分类（C# `stats.Row(1)`）。
pub fn seek_and_fight(
    io: &mut dyn FightIo,
    is_end_check: bool,
    delay_time_ms: i32,
    detect_delay_time_ms: i32,
    rotary_factor: i32,
    rotation_count: &mut i32,
) -> Option<bool> {
    let adjusted_x = rotary_factor_delay(rotary_factor);
    let adjusted_divisor = if rotary_factor <= 12 { 2.0 } else { 1.3 };
    let max_retry = 25 + (adjusted_x / 5).max(0);
    let mut retry_count: i32 = if is_end_check { 1 } else { 0 };

    let (width, height) = io.viewport_size();

    // 血条高度分类（C# 阈值分支）：返回 Some(false)=有敌人 / None=没有
    let classify =
        |bars: &[(i32, i32, i32, i32)], io: &mut dyn FightIo, is_end_check: bool| -> Option<bool> {
            let Some(&(x, _, _, h)) = bars.first() else {
                return None;
            };
            if is_end_check {
                // 朝敌人方向走一小步再判定
                io.key_down(fight_vk::MOVE_FORWARD);
                io.sleep_ms(100);
                io.key_up(fight_vk::MOVE_FORWARD);
            } else {
                io.key_tap(fight_vk::MOVE_FORWARD, 40);
                io.key_tap(fight_vk::MOVE_FORWARD, 40);
            }
            if h > 2 && h < 7 {
                // 远处敌人：按 MoveForwardTask 靠近后继续战斗
                move_forward_to_enemy(io);
                return Some(false);
            }
            if h > 6 && h < 25 {
                // 固定血条的怪物（如恒常机关阵列）：旋转半圈再中键锁定
                if (x == 758 || x == 722) && (h == 7 || h == 8) {
                    io.mouse_move_rel(width / 2, 0);
                    io.sleep_ms(200);
                    io.mouse_middle_click();
                }
                return Some(false);
            }
            if h < 3 || h > 25 {
                return None;
            }
            Some(false)
        };

    while retry_count < max_retry {
        if let Some(result) = classify(&io.find_blood_bars(), io, is_end_check) {
            return Some(result);
        }

        if retry_count == 0 {
            io.sleep_ms(delay_time_ms.max(0) as u64);
            io.log(L::Info, "打开编队界面检查战斗是否结束".to_string());
            io.key_tap(fight_vk::OPEN_PARTY_SETUP, 40);
            io.sleep_ms(detect_delay_time_ms.max(0) as u64);
            if let Some([white_tile, progress]) = io.party_progress_pixels() {
                io.key_tap(fight_vk::DROP, 40);
                if is_white_px(white_tile) && is_yellow_px(progress) {
                    io.log(L::Info, "识别到战斗结束-s".to_string());
                    io.key_tap(fight_vk::OPEN_PARTY_SETUP, 40);
                    return Some(true);
                }
            } else {
                io.key_tap(fight_vk::DROP, 40);
            }
        }

        if *rotation_count == 3 && retry_count == 0 {
            io.mouse_middle_click();
            io.sleep_ms(500);
        }

        // 旋转视角：前 3 轮带纵向偏移（逐轮抬头），之后水平旋转
        if retry_count <= 2 {
            let offsets: [(i32, i32); 4] = [
                (width / 6, height / 7),
                (width / 6, 0),
                (width / 6, -(height / 5)),
                (width / 6, -height),
            ];
            let index = if *rotation_count < 2 {
                0
            } else if *rotation_count == 2 {
                1
            } else {
                2
            };
            let (dx, dy) = offsets[index];
            io.mouse_move_rel(dx, dy);
        } else {
            io.mouse_move_rel(width / 6, 0);
        }

        io.sleep_ms((50 + (adjusted_x as f32 / adjusted_divisor) as i32).max(0) as u64);

        if let Some(result) = classify(&io.find_blood_bars(), io, is_end_check) {
            return Some(result);
        }

        retry_count += 1;
    }

    io.log(L::Info, "寻找敌人：无".to_string());
    None
}

/// 琴-长E 聚怪拾取动作串（`PickUpCollectHandler.PickUpActions` 原文，
/// 战后拾取与 pick_up_collect 处理共用）。
pub const QIN_LONG_E_ACTIONS: &str = "wait(0.1),click(middle),keydown(E),click(middle),wait(0.4),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),moveby(1000,3500),wait(1.8),keyup(E),wait(0.3),click(middle),wait(0.3)";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotary_factor_mapping_matches_csharp() {
        assert_eq!(rotary_factor_delay(1), 100);
        assert_eq!(rotary_factor_delay(6), 45);
        assert_eq!(rotary_factor_delay(10), 1);
        assert_eq!(rotary_factor_delay(13), -60);
        assert_eq!(rotary_factor_delay(99), -60); // clamp
        assert_eq!(rotary_factor_delay(0), 100); // clamp
    }

    #[test]
    fn pixel_classifiers_match_csharp() {
        // 黄：r,g ∈ 200-255，b ≤ 100（BGR 入参）
        assert!(is_yellow_px((50, 220, 240)));
        assert!(!is_yellow_px((220, 220, 240))); // b 超标
        assert!(!is_yellow_px((50, 220, 150))); // r 不足
        // 白：三分量 240-255
        assert!(is_white_px((250, 250, 250)));
        assert!(!is_white_px((230, 250, 250)));
    }

    #[test]
    fn qin_long_e_string_parses() {
        let script = crate::fight::parser::parse_context(QIN_LONG_E_ACTIONS, false, None).unwrap();
        assert_eq!(script.commands.len(), 102);
        assert_eq!(
            script.commands[0].method,
            crate::fight::parser::CombatMethod::Wait
        );
        let moveby: Vec<_> = script
            .commands
            .iter()
            .filter(|c| c.method == crate::fight::parser::CombatMethod::MoveBy)
            .collect();
        // 46 个 moveby(500,0) + 1 个 moveby(1000,3500)
        assert_eq!(moveby.len(), 47);
        let keyup = script
            .commands
            .iter()
            .find(|c| c.method == crate::fight::parser::CombatMethod::KeyUp)
            .unwrap();
        assert_eq!(keyup.args, vec!["E"]);
    }
}
