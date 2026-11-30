//! 战斗 I/O 适配器：`impl FightIo for CorePathingHost` + 队伍识别 + 策略入口。
//!
//! 职责边界（与 bgi-task 纯引擎的分工）：
//! - 本文件实现截图/OCR/模板/输入原语（`FightIo`）与 Windows 键鼠
//! - 引擎（`bgi_task::fight::engine`）只依赖 trait，全部控制流/时序/判定可单测
//!
//! C# 参照：`CombatScenes.InitializeTeam`（OCR 兜底路径）、`Avatar.ReadSkillCdByOcr`、
//! `PartyAvatarSideIndexHelper`（出战判定三法）、`Avatar.SwimmingConfirm`、
//! `AvatarRecognition.FindBloodBars`、`AutoFightTask.CheckFightFinish` 像素读取、
//! `AutoFightHandler.StartFight` / `CombatScriptExecutor`（寻路入口）。

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use opencv::core::{Mat, MatTraitConst, MatTraitConstManual, Rect, Scalar as CvScalar, Vec3b};
use opencv::imgproc;

use bgi_cv::matchers::frame_to_bgr_mat;
use bgi_pathing::PathingHost;
use bgi_task::fight::engine::{FightOutcome, FightParam, execute_once, run};
use bgi_task::fight::io::{ESkillReadiness, FightIo, FightLogLevel, SkillCdState, TeamRecognition};
use bgi_task::fight::parser::{parse_context, read_and_parse};

use crate::combat_vision::{
    active_avatar_index, avatars_from_team, burst_state, has_any_index_rect, prepare_combat_vision,
    read_e_skill_state,
};
use crate::pathing_host::CorePathingHost;

pub(crate) use crate::combat_vision::recognize_team_with_retry;

/// E 技能 CD 矩形（1080p：1679,983,41,18；`AutoFightAssets.cs:70-71`）。
const E_COOLDOWN_X_FROM_RIGHT: i32 = 241;
const E_COOLDOWN_Y_FROM_BOTTOM: i32 = 97;
const E_COOLDOWN_SIZE: (i32, i32) = (41, 18);

/// 编队界面进度条像素（1080p (x,y)，`AutoFightTask.cs:955-956`）。
const PARTY_WHITE_TILE: (i32, i32) = (768, 50);
const PARTY_PROGRESS: (i32, i32) = (790, 50);

/// 游泳检测矩形与颜色（RGB 阈值；`Avatar.cs:232-245`）。
const SWIM_RECT: (i32, i32, i32, i32) = (1819, 1025, 9, 11);
const SWIM_LO: (f64, f64, f64) = (242.0, 223.0, 39.0);
const SWIM_HI: (f64, f64, f64) = (255.0, 233.0, 44.0);

/// 血条颜色（RGB 精确匹配；`AutoFightSeek.cs` Threshold(bloodLower)）与搜索区域。
const BLOOD_RGB: (f64, f64, f64) = (255.0, 90.0, 90.0);
const BLOOD_CROP: (i32, i32) = (1500, 900);
/// 左侧 UI 过滤：x ≤ 200*scale 的连通域不算敌人血条。
const BLOOD_LEFT_UI_X: i32 = 200;

fn asset_scale(width: i32, height: i32) -> f32 {
    (width as f32 / 1920.0).min(height as f32 / 1080.0)
}

/// HSV 白字掩膜（`OpenCvCommonHelper.InRangeHsv`，HSV H 0-180 范围）。
pub(crate) fn hsv_white_mask(bgr: &Mat, rect: Rect) -> Result<Mat, String> {
    let view = Mat::roi(bgr, rect).map_err(|e| e.to_string())?;
    let mut hsv = Mat::default();
    imgproc::cvt_color(
        &view,
        &mut hsv,
        imgproc::COLOR_BGR2HSV,
        0,
        opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .map_err(|e| e.to_string())?;
    let mut mask = Mat::default();
    opencv::core::in_range(
        &hsv,
        &CvScalar::new(0.0, 0.0, 235.0, 0.0),
        &CvScalar::new(0.0, 25.0, 255.0, 0.0),
        &mut mask,
    )
    .map_err(|e| e.to_string())?;
    Ok(mask)
}

/// BGR 图裁剪后转 RGB 并按 RGB 精确/范围阈值取掩膜（`OpenCvCommonHelper.Threshold`）。
fn rgb_in_range_mask(
    bgr: &Mat,
    rect: Rect,
    lo: (f64, f64, f64),
    hi: (f64, f64, f64),
) -> Result<Mat, String> {
    let view = Mat::roi(bgr, rect).map_err(|e| e.to_string())?;
    let mut rgb = Mat::default();
    imgproc::cvt_color(
        &view,
        &mut rgb,
        imgproc::COLOR_BGR2RGB,
        0,
        opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .map_err(|e| e.to_string())?;
    let mut mask = Mat::default();
    opencv::core::in_range(
        &rgb,
        &CvScalar::new(lo.0, lo.1, lo.2, 0.0),
        &CvScalar::new(hi.0, hi.1, hi.2, 0.0),
        &mut mask,
    )
    .map_err(|e| e.to_string())?;
    Ok(mask)
}

/// 仅保留中文字符（`StringUtils.ExtractChinese`）。
pub(crate) fn extract_chinese(text: &str) -> String {
    text.chars()
        .filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c))
        .collect()
}

/// 提取文本中的第一个数值（`StringUtils.TryParseDouble`）。
pub(crate) fn try_parse_double(text: &str) -> Option<f64> {
    let mut start: Option<usize> = None;
    let mut end = 0usize;
    for (i, c) in text.char_indices() {
        if c.is_ascii_digit() || c == '.' {
            if start.is_none() {
                start = Some(i);
            }
            end = i + c.len_utf8();
        } else if start.is_some() {
            break;
        }
    }
    let slice = start.map(|s| &text[s..end])?;
    slice.parse::<f64>().ok()
}

/// 连通域数量（标签 0 为背景）。
fn connected_component_count(mask: &Mat) -> i32 {
    let mut labels = Mat::default();
    let mut stats = Mat::default();
    let mut centroids = Mat::default();
    opencv::imgproc::connected_components_with_stats(
        mask,
        &mut labels,
        &mut stats,
        &mut centroids,
        4,
        opencv::core::CV_32S,
    )
    .unwrap_or(0)
}

impl CorePathingHost {
    pub(crate) fn capture_bgr_frame(&self) -> Result<Mat, String> {
        let frame = self
            .capture_raw_frame()?
            .ok_or_else(|| "当前帧尚未就绪".to_string())?;
        frame_to_bgr_mat(
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
        )
        .map_err(|e| e.to_string())
    }

    /// 单次掉落拾取（复用自动拾取提示检测 + F 键），返回是否拾取。
    fn pick_drop_once(&mut self) -> Result<usize, String> {
        const VK_F: u16 = 0x46;
        let frame = PathingHost::capture_auto_pick(self)?.ok_or_else(|| "帧未就绪".to_string())?;
        if frame.prompt.is_none() {
            return Ok(0);
        }
        PathingHost::key_tap_checked(
            self,
            VK_F,
            40,
            (frame.width, frame.height),
            frame.observed_at,
        )?;
        Ok(1)
    }
}

impl FightIo for CorePathingHost {
    fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }

    fn sleep_ms(&mut self, ms: u64) {
        PathingHost::sleep_ms(self, ms)
    }

    fn log(&mut self, level: FightLogLevel, message: String) {
        let level = match level {
            FightLogLevel::Error => bgi_control::LogLevel::Error,
            FightLogLevel::Warn => bgi_control::LogLevel::Warn,
            FightLogLevel::Info => bgi_control::LogLevel::Info,
            FightLogLevel::Debug => bgi_control::LogLevel::Debug,
        };
        PathingHost::on_log(self, level, message);
    }

    fn record_combat_failure(&mut self, tag: &str, state: &str) {
        crate::combat_vision::record_combat_failure(self, tag, state);
    }

    fn release_all_keys(&mut self) {
        PathingHost::release_all_keys(self);
    }

    fn key_down(&mut self, vk: u16) {
        PathingHost::key_down(self, vk);
    }

    fn key_up(&mut self, vk: u16) {
        PathingHost::key_up(self, vk);
    }

    fn key_tap(&mut self, vk: u16, hold_ms: u64) {
        PathingHost::key_tap(self, vk, hold_ms);
    }

    fn mouse_left_click(&mut self) {
        PathingHost::mouse_left_click(self);
    }

    fn mouse_left_down(&mut self) {
        bgi_input::mouse_left_down();
    }

    fn mouse_left_up(&mut self) {
        bgi_input::mouse_left_up();
    }

    fn mouse_right_down(&mut self) {
        PathingHost::mouse_right_down(self);
    }

    fn mouse_right_up(&mut self) {
        PathingHost::mouse_right_up(self);
    }

    fn mouse_middle_click(&mut self) {
        bgi_input::mouse_middle_down();
        std::thread::sleep(Duration::from_millis(40));
        bgi_input::mouse_middle_up();
    }

    fn mouse_move_rel(&mut self, dx: i32, dy: i32) {
        PathingHost::mouse_move_rel(self, dx, dy);
    }

    fn mouse_wheel(&mut self, notches: i32) {
        PathingHost::mouse_wheel(self, notches);
    }

    fn viewport_size(&mut self) -> (i32, i32) {
        bgi_input::window_client_size(self.hwnd)
            .map(|(w, h)| (w as i32, h as i32))
            .unwrap_or((1920, 1080))
    }

    fn prepare_combat_vision(&mut self) -> Result<(), String> {
        prepare_combat_vision(self)
    }

    fn recognize_team(&mut self) -> Result<TeamRecognition, String> {
        recognize_team_with_retry(self)
    }

    fn active_avatar_index(&mut self) -> i32 {
        active_avatar_index(self)
    }

    fn has_any_index_rect(&mut self) -> bool {
        has_any_index_rect(self)
    }

    fn read_e_skill_state(
        &mut self,
        config: &bgi_task::fight::avatar::CombatAvatar,
    ) -> Option<ESkillReadiness> {
        read_e_skill_state(self, config)
    }

    fn burst_state(&mut self) -> SkillCdState {
        burst_state(self)
    }

    fn read_skill_cd(&mut self, config: &bgi_task::fight::avatar::CombatAvatar) -> Option<f64> {
        let frame = self.capture_bgr_frame().ok()?;
        let width = frame.cols();
        let height = frame.rows();
        let scale = asset_scale(width, height);
        let s = |v: i32| (v as f32 * scale).round() as i32;
        let rect = Rect::new(
            (width - s(E_COOLDOWN_X_FROM_RIGHT)).max(0),
            (height - s(E_COOLDOWN_Y_FROM_BOTTOM)).max(0),
            s(E_COOLDOWN_SIZE.0).max(1),
            s(E_COOLDOWN_SIZE.1).max(1),
        );
        let mask = hsv_white_mask(&frame, rect).ok()?;
        let mut bgr_mask = Mat::default();
        imgproc::cvt_color(
            &mask,
            &mut bgr_mask,
            imgproc::COLOR_GRAY2BGR,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .ok()?;
        let text = {
            let mut guard = self.cv_ocr.lock().unwrap();
            guard.ocr_rec_only_mat(&bgr_mask).ok()?.text
        };
        let cd = try_parse_double(&text)?;
        // 合法性校验（0 < cd ≤ 配置技能CD）与 C# ReadSkillCdByOcr 一致
        (cd > 0.0 && cd <= config.skill_cd).then_some(cd)
    }

    fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
        let frame = self.capture_bgr_frame().ok()?;
        let scale = asset_scale(frame.cols(), frame.rows());
        let read_px = |x: i32, y: i32| -> Option<(u8, u8, u8)> {
            let px_x = (x as f32 * scale).round() as i32;
            let px_y = (y as f32 * scale).round() as i32;
            if px_x < 0 || px_y < 0 || px_x >= frame.cols() || px_y >= frame.rows() {
                return None;
            }
            let px: &Vec3b = frame.at_2d(px_y, px_x).ok()?;
            Some((px[0], px[1], px[2]))
        };
        Some([
            read_px(PARTY_WHITE_TILE.0, PARTY_WHITE_TILE.1)?,
            read_px(PARTY_PROGRESS.0, PARTY_PROGRESS.1)?,
        ])
    }

    fn is_in_main_ui(&mut self) -> bool {
        // 派蒙图标可见（`Bv.IsInMainUi` 主判定；死亡界面由引擎的 revive 分支另行处理）
        let Ok(frame) = self.capture_bgr_frame() else {
            return false;
        };
        let mut guard = self.cv_ocr.lock().unwrap();
        guard.detect_paimon_visible_step(&frame).unwrap_or(false)
    }

    fn is_in_revive_prompt(&mut self) -> bool {
        // 复苏界面图标（Resurrection 模板，`Bv.IsInRevivePrompt`）
        let Ok(frame) = self.capture_bgr_frame() else {
            return false;
        };
        let mut guard = self.cv_ocr.lock().unwrap();
        guard
            .detect_resurrection_visible_step(&frame)
            .unwrap_or(false)
    }

    fn swimming_confirm(&mut self) -> bool {
        let Ok(frame) = self.capture_bgr_frame() else {
            return false;
        };
        let scale = asset_scale(frame.cols(), frame.rows());
        let s = |v: i32| (v as f32 * scale).round() as i32;
        let rect = Rect::new(
            s(SWIM_RECT.0),
            s(SWIM_RECT.1),
            s(SWIM_RECT.2).max(1),
            s(SWIM_RECT.3).max(1),
        );
        rgb_in_range_mask(&frame, rect, SWIM_LO, SWIM_HI)
            .map(|mask| connected_component_count(&mask) > 1)
            .unwrap_or(false)
    }

    fn find_blood_bars(&mut self) -> Vec<(i32, i32, i32, i32)> {
        let Ok(frame) = self.capture_bgr_frame() else {
            return Vec::new();
        };
        let scale = asset_scale(frame.cols(), frame.rows());
        let s = |v: i32| (v as f32 * scale).round() as i32;
        let crop_w = s(BLOOD_CROP.0).min(frame.cols()).max(1);
        let crop_h = s(BLOOD_CROP.1).min(frame.rows()).max(1);
        let rect = Rect::new(0, 0, crop_w, crop_h);
        let Ok(mask) = rgb_in_range_mask(&frame, rect, BLOOD_RGB, BLOOD_RGB) else {
            return Vec::new();
        };
        let count = connected_component_count(&mask);
        let left_ui_x = (BLOOD_LEFT_UI_X as f32 * scale).round() as i32;
        let mut bars = Vec::new();
        let Ok(stats) = stats_of_last_cc(&mask) else {
            return Vec::new();
        };
        for label in 1..count {
            let Ok(row) = stats.at_row::<i32>(label) else {
                continue;
            };
            let (x, y, w, h) = (row[0], row[1], row[2], row[3]);
            if x > left_ui_x {
                bars.push((x, y, w, h));
            }
        }
        bars
    }

    fn tp_for_recover(&mut self) -> Result<(), String> {
        // C# TpForRecover = TpTask.TpToStatueOfTheSeven()（大地图找最近神像）；
        // 神像识别未移植：记日志后中止战斗（与 C# 最终抛 RetryException 中止的语义一致）。
        self.log(
            FightLogLevel::Warn,
            "角色被击败：自动传送七天神像复活尚未实现，中止本场战斗".to_string(),
        );
        Err("检测到复苏界面，存在角色被击败，前往七天神像复活".to_string())
    }

    fn pick_drops(&mut self, seconds: u64) {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < deadline && !FightIo::is_cancelled(self) {
            match self.pick_drop_once() {
                Ok(0) => PathingHost::sleep_ms(self, 400),
                Ok(_) => {}
                Err(_) => return,
            }
        }
    }
}

/// 取出连通域 stats 矩阵（供 find_blood_bars 复用）。
fn stats_of_last_cc(mask: &Mat) -> Result<Mat, String> {
    let mut labels = Mat::default();
    let mut stats = Mat::default();
    let mut centroids = Mat::default();
    opencv::imgproc::connected_components_with_stats(
        mask,
        &mut labels,
        &mut stats,
        &mut centroids,
        4,
        opencv::core::CV_32S,
    )
    .map_err(|e| e.to_string())?;
    Ok(stats)
}

// ---------------------------------------------------------------------------
// 寻路动作入口（AutoFightHandler / CombatScriptExecutor）
// ---------------------------------------------------------------------------

/// 策略目录：exe 目录/User/AutoFight（与 C# User\AutoFight 一致），缺省回退开发目录。
fn resolve_strategy_root() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(parent) = exe.parent()
    {
        let candidate = parent.join("User").join("AutoFight");
        if candidate.is_dir() {
            return candidate;
        }
    }
    PathBuf::from(r"d:\bgiprro\better-genshin-impact\BetterGenshinImpact\User\AutoFight")
}

/// 枚举当前可用的战斗策略脚本文件名（`.txt`）。
pub(crate) fn list_fight_strategies() -> Vec<String> {
    let root = resolve_strategy_root();
    let Ok(entries) = std::fs::read_dir(&root) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|entry| entry.ok())
        .filter_map(|entry| {
            let path = entry.path();
            if path.is_file()
                && path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("txt"))
            {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(str::to_string)
            } else {
                None
            }
        })
        .collect();
    names.sort_unstable();
    names
}

/// 独立任务入口：支持指定策略脚本文件，或留空由队伍自动匹配策略。
pub(crate) fn run_standalone_fight(
    host: &mut CorePathingHost,
    strategy_name: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    let root = resolve_strategy_root();
    let bag = if !strategy_name.trim().is_empty() {
        let path = root.join(strategy_name.trim());
        let text = std::fs::read_to_string(&path)
            .map_err(|e| format!("读取战斗策略 {} 失败: {e}", path.display()))?;
        let mut script = parse_context(&text, true, None)?;
        script.name = strategy_name.trim().to_string();
        bgi_task::fight::parser::CombatScriptBag::single(script)
    } else {
        read_and_parse(&root)?
    };
    let mut param = FightParam::for_pathing_party();
    param.timeout_seconds = timeout_secs.clamp(5, 3600);
    let result = run(host, &param, &bag)?;
    match result.outcome {
        FightOutcome::Finished => {
            host.log(FightLogLevel::Info, "自动战斗已结束".to_string());
            Ok(())
        }
        FightOutcome::Timeout => Err("自动战斗超时结束".to_string()),
        FightOutcome::Cancelled => Err("自动战斗已取消".to_string()),
    }
}

/// fight 动作入口（`AutoFightHandler.StartFight`）：解析策略 → 引擎主循环。
pub(crate) fn run_fight_action(
    host: &mut CorePathingHost,
    _params: Option<&str>,
) -> Result<(), String> {
    let bag = read_and_parse(&resolve_strategy_root())?;
    let param = FightParam::for_pathing_party();
    let result = run(host, &param, &bag)?;
    match result.outcome {
        FightOutcome::Finished => {
            host.log(FightLogLevel::Info, "战斗结束".to_string());
            Ok(())
        }
        FightOutcome::Timeout => Err("战斗超时结束".to_string()),
        FightOutcome::Cancelled => Err("已取消".to_string()),
    }
}

/// combat_script 动作入口（`CombatScriptExecutor.ExecuteAsync`）：单遍执行。
/// 战斗脚本要求完整队伍身份；识别失败时直接返回错误，不降级为空队伍。
pub(crate) fn run_combat_script_action(
    host: &mut CorePathingHost,
    script: &str,
    default_avatar: Option<&str>,
) -> Result<(), String> {
    let parsed = parse_context(script, false, default_avatar)?;
    if parsed.commands.is_empty() {
        return Ok(());
    }
    prepare_combat_vision(host)?;
    let recognition = recognize_team_with_retry(host)?;
    if !recognition.identities_complete {
        return Err("战斗脚本队伍身份不完整，已停止执行".to_string());
    }
    let mut team = avatars_from_team(&recognition);
    execute_once(host, &parsed, Some(&mut team.as_mut_slice()))
}
