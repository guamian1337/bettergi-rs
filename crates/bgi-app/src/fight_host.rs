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

use bgi_control::AutoFightConfig;
use bgi_cv::{
    CvImage, ImageFormat, ImageView, PixelRect, color_code, crop_roi_to_bgr_owned,
    hsv_white_mask_view, rgb_in_range_connected_rects_4_view,
};
use bgi_pathing::PathingHost;
use bgi_task::fight::avatar::Avatar;
use bgi_task::fight::engine::{
    FightOutcome, FightParam, execute_command, run, script_needs_team,
};
use bgi_task::fight::finish::FinishDetectConfig;
use bgi_task::fight::io::{ESkillReadiness, FightIo, FightLogLevel, SkillCdState, TeamRecognition};
use bgi_task::fight::json_strategy::{
    JsonCombatStrategy, parse_json_strategy_file, run_json_strategy,
};
use bgi_task::fight::parser::{
    CURRENT_AVATAR_NAME, CombatMethod, CombatScript, CombatScriptBag, parse_context,
    parse_fast_check_end_delay_string, read_and_parse,
};

use crate::combat_vision::{
    active_avatar_index, avatars_from_team, burst_state, has_any_index_rect, prepare_combat_vision,
    read_e_skill_state,
};
use crate::pathing_host::CorePathingHost;

pub(crate) use crate::combat_vision::{recognize_team_cached, recognize_team_with_retry};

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

impl CorePathingHost {
    pub(crate) fn capture_bgr_frame(&self) -> Result<CvImage, String> {
        let frame = self
            .capture_raw_frame()?
            .ok_or_else(|| "当前帧尚未就绪".to_string())?;
        let format = if frame.format.is_bgr24() {
            ImageFormat::Bgr24
        } else {
            ImageFormat::Bgra32
        };
        let view = ImageView::from_tight(frame.data.as_slice(), frame.width, frame.height, format)
            .map_err(|e| e.to_string())?;
        if format == ImageFormat::Bgr24 {
            CvImage::from_view(view).map_err(|e| e.to_string())
        } else {
            let owned = crop_roi_to_bgr_owned(view, PixelRect::new(0, 0, frame.width, frame.height))
                .map_err(|e| e.to_string())?;
            CvImage::from_owned(&owned).map_err(|e| e.to_string())
        }
    }

    /// 扫描拾取相机回正并下移视角（对齐 C# `ScanPickTask.ResetCamera`）。
    fn scan_pick_reset_camera(&mut self) {
        let dpi = FightIo::dpi_scale(self);
        FightIo::mouse_middle_click(self);
        PathingHost::sleep_ms(self, 500);
        PathingHost::mouse_move_rel(self, 0, (500.0 * dpi) as i32);
        PathingHost::sleep_ms(self, 100);
    }

    /// Zero-copy BGR24 `ImageView` scoped to closure `f` (avoids 1080p full-frame copy in hot loops).
    pub(crate) fn with_captured_bgr<R>(&self, f: impl FnOnce(ImageView<'_>) -> R) -> Result<R, String> {
        let frame = self
            .capture_raw_frame()?
            .ok_or_else(|| "当前帧尚未就绪".to_string())?;
        if frame.format.is_bgr24() {
            let view = ImageView::from_tight(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                ImageFormat::Bgr24,
            )
            .map_err(|e| e.to_string())?;
            Ok(f(view))
        } else {
            let bgra = ImageView::from_tight(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                ImageFormat::Bgra32,
            )
            .map_err(|e| e.to_string())?;
            let owned = crop_roi_to_bgr_owned(bgra, PixelRect::new(0, 0, frame.width, frame.height))
                .map_err(|e| e.to_string())?;
            Ok(f(owned.as_view()))
        }
    }

    /// 使用 `BgiWorld` YOLO 检测当前画面可拾取物品（`"drops"` / `"ore"`，对齐 `ScanPickTask.DetectPickableItems`）。
    fn scan_pick_detect_items(&mut self) -> Result<(Vec<(f32, f32, f32, f32)>, (f32, f32)), String> {
        self.with_captured_bgr(|frame| {
            let scale_x = 1920.0 / (frame.width.max(1) as f32);
            let scale_y = 1080.0 / (frame.height.max(1) as f32);
            let dets = self.cv_ocr.detect_world_items_step(frame)?;
            let items: Vec<(f32, f32, f32, f32)> = dets
                .into_iter()
                .filter(|d| d.label == "drops" || d.label == "ore")
                .map(|d| (d.x * scale_x, d.y * scale_y, d.width * scale_x, d.height * scale_y))
                .collect();
            Ok((items, (scale_x, scale_y)))
        })?
    }

    /// 朝目标掉落物控制移动按键（对齐 C# `ScanPickTask.MoveTowardsItem`）。
    fn scan_pick_move_towards(&mut self, item: (f32, f32, f32, f32)) {
        use bgi_task::fight::io::fight_vk;
        let (x, y, w, h) = item;
        let center_x = x + w / 2.0;
        let bottom = y + h;

        if center_x < 880.0 {
            PathingHost::key_up(self, fight_vk::MOVE_RIGHT);
            PathingHost::key_down(self, fight_vk::MOVE_LEFT);
        } else if center_x > 1040.0 {
            PathingHost::key_up(self, fight_vk::MOVE_LEFT);
            PathingHost::key_down(self, fight_vk::MOVE_RIGHT);
        } else {
            PathingHost::key_up(self, fight_vk::MOVE_LEFT);
            PathingHost::key_up(self, fight_vk::MOVE_RIGHT);
        }

        if bottom < 770.0 {
            PathingHost::key_up(self, fight_vk::MOVE_BACKWARD);
            PathingHost::key_down(self, fight_vk::MOVE_FORWARD);
        } else if bottom > 900.0 {
            PathingHost::key_up(self, fight_vk::MOVE_FORWARD);
            PathingHost::key_down(self, fight_vk::MOVE_BACKWARD);
        } else {
            PathingHost::key_up(self, fight_vk::MOVE_FORWARD);
            PathingHost::key_up(self, fight_vk::MOVE_BACKWARD);
        }
    }

    /// 传送至最近七天神像（对齐 C# `Avatar.TpForRecover` → `TpTask.TpToStatueOfTheSeven`）。
    fn tp_to_nearest_statue(&mut self) -> Result<(), String> {
        #[derive(serde::Deserialize)]
        struct TpFile {
            data: Vec<TpScene>,
        }
        #[derive(serde::Deserialize)]
        struct TpScene {
            #[serde(rename = "mapName", default)]
            map_name: String,
            #[serde(default)]
            points: Vec<TpPoint>,
        }
        #[derive(serde::Deserialize)]
        struct TpPoint {
            #[serde(rename = "type", default)]
            point_type: String,
            #[serde(default)]
            position: Vec<f64>,
            #[serde(rename = "tranPosition", default)]
            tran_position: Vec<f64>,
        }

        // 若处于复苏弹窗，先按 Esc 关闭，避免大地图 SIFT 首次匹配被弹窗遮挡。
        if self.is_in_revive_prompt() {
            PathingHost::key_tap(self, bgi_task::fight::io::fight_vk::ESC, 50);
            PathingHost::sleep_ms(self, 350);
        }

        let frame = self
            .capture_raw_frame()?
            .ok_or_else(|| "当前帧尚未就绪".to_string())?;
        let position = {
            let guard = &self.cv_ocr;
            guard
                .locate_minimap_step(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                    None,
                )?
                .ok_or_else(|| "小地图定位失败，无法确定最近七天神像".to_string())?
        };
        let assets_dir = {
            let guard = &self.cv_ocr;
            guard.assets_root().to_path_buf()
        };
        let tp_candidates = [
            crate::domain_leyline::resolve_game_task_dir(&assets_dir)
                .join("AutoTrackPath")
                .join("Assets")
                .join("tp.json"),
            assets_dir.join("tp.json"),
        ];
        let tp_path = tp_candidates
            .iter()
            .find(|p| p.is_file())
            .ok_or_else(|| "未找到 tp.json，无法查询七天神像坐标".to_string())?;
        let text = std::fs::read_to_string(tp_path)
            .map_err(|e| format!("读取 {} 失败: {e}", tp_path.display()))?;
        let file: TpFile =
            serde_json::from_str(&text).map_err(|e| format!("解析 tp.json 失败: {e}"))?;
        let (tx, ty, tran_x, tran_y) = file
            .data
            .iter()
            .filter(|scene| scene.map_name == "Teyvat")
            .flat_map(|scene| &scene.points)
            // C# GiWorldPosition: Position = [a(Y), b(高度), c(X)] → X = Position[2], Y = Position[0]
            .filter(|pt| pt.point_type == "Goddess" && pt.position.len() >= 3)
            .map(|pt| {
                let x = pt.position[2];
                let y = pt.position[0];
                let (trx, try_) = if pt.tran_position.len() >= 3 {
                    (pt.tran_position[2], pt.tran_position[0])
                } else {
                    (x, y)
                };
                (x, y, trx, try_)
            })
            .min_by(|(ax, ay, _, _), (bx, by, _, _)| {
                let ad =
                    (ax - position.game_x as f64).powi(2) + (ay - position.game_y as f64).powi(2);
                let bd =
                    (bx - position.game_x as f64).powi(2) + (by - position.game_y as f64).powi(2);
                ad.total_cmp(&bd)
            })
            .ok_or_else(|| "tp.json 中未找到七天神像坐标".to_string())?;
        bgi_pathing::TpTask::teleport(self, tx, ty)?;
        PathingHost::release_all_keys(self);

        // 对齐 C# TpTask.TpToStatueOfTheSeven (GetClosestPoint(tranX, tranY, x, y, 5) + MoveTo + Drop)：
        // 传送落点（tranPosition）常在神像回血光环外，需步行靠近神像后再等待回血/复活。
        let dx = tx - tran_x;
        let dy = ty - tran_y;
        let dist = (dx * dx + dy * dy).sqrt();
        let (walk_x, walk_y) = if dist > 5.0 {
            let ratio = 5.0 / dist;
            (tx - dx * ratio, ty - dy * ratio)
        } else {
            (tx, ty)
        };
        if dist > 2.5 {
            let walk_json = serde_json::json!({
                "info": { "name": "靠近七天神像回血", "type": "collect", "map_name": "Teyvat" },
                "positions": [{
                    "id": 1,
                    "x": walk_x,
                    "y": walk_y,
                    "type": "path",
                    "move_mode": "walk",
                    "action": "",
                    "action_params": ""
                }]
            });
            if let Ok(task) = serde_json::from_value::<bgi_pathing::PathingTaskFile>(walk_json) {
                let _ = bgi_pathing::PathExecutor::run(self, "靠近七天神像回血", &task);
            }
            PathingHost::release_all_keys(self);
            PathingHost::key_tap(self, bgi_task::fight::io::fight_vk::DROP, 40);
        }
        PathingHost::sleep_ms(self, 5000);
        Ok(())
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

    fn is_current_avatar_low_hp(&mut self) -> bool {
        self.with_captured_bgr(|frame| self.cv_ocr.detect_auto_eat_from_bgr(frame).low_hp)
            .unwrap_or(false)
    }

    fn read_skill_cd(&mut self, config: &bgi_task::fight::avatar::CombatAvatar) -> Option<f64> {
        let bgr_mask = self
            .with_captured_bgr(|frame| {
                let width = frame.width as i32;
                let height = frame.height as i32;
                let scale = asset_scale(width, height);
                let s = |v: i32| (v as f32 * scale).round() as i32;
                let rect = PixelRect::new(
                    (width - s(E_COOLDOWN_X_FROM_RIGHT)).max(0) as u32,
                    (height - s(E_COOLDOWN_Y_FROM_BOTTOM)).max(0) as u32,
                    s(E_COOLDOWN_SIZE.0).max(1) as u32,
                    s(E_COOLDOWN_SIZE.1).max(1) as u32,
                )
                .clamp_to(frame.width, frame.height)?;
                let mask = hsv_white_mask_view(frame, rect).ok()?;
                mask.cvt_color(color_code::GRAY2BGR).ok()
            })
            .ok()??;
        let text = self
            .cv_ocr
            .ocr_rec_only_view(bgr_mask.as_image_view().ok()?)
            .ok()?
            .text;
        let cd = try_parse_double(&text)?;
        // 合法性校验（0 < cd ≤ 配置技能CD）与 C# ReadSkillCdByOcr 一致
        (cd > 0.0 && cd <= config.skill_cd).then_some(cd)
    }

    fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
        self.with_captured_bgr(|frame| {
            let scale = asset_scale(frame.width as i32, frame.height as i32);
            let read_px = |x: i32, y: i32| -> Option<(u8, u8, u8)> {
                let px_x = (x as f32 * scale).round() as i32;
                let px_y = (y as f32 * scale).round() as i32;
                if px_x < 0 || px_y < 0 || px_x >= frame.width as i32 || px_y >= frame.height as i32
                {
                    return None;
                }
                let row = frame.row(px_y as u32)?;
                let off = (px_x as usize) * 3;
                Some((row[off], row[off + 1], row[off + 2]))
            };
            Some([
                read_px(PARTY_WHITE_TILE.0, PARTY_WHITE_TILE.1)?,
                read_px(PARTY_PROGRESS.0, PARTY_PROGRESS.1)?,
            ])
        })
        .ok()?
    }

    fn is_in_main_ui(&mut self) -> bool {
        // 派蒙图标可见（`Bv.IsInMainUi` 主判定；死亡界面由引擎的 revive 分支另行处理）
        self.with_captured_bgr(|frame| {
            self.cv_ocr.detect_paimon_visible_step(frame).unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn is_in_revive_prompt(&mut self) -> bool {
        // 复苏确认弹窗（AutoFight/confirm.png + 上半屏 OCR「复苏」，严格对齐 C# BvStatus.IsInRevivePrompt）
        self.with_captured_bgr(|frame| {
            self.cv_ocr.detect_revive_prompt_step(frame).unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn dpi_scale(&mut self) -> f64 {
        let (w, h) = self.viewport_size();
        (f64::from(w) / 1920.0).min(f64::from(h) / 1080.0).max(0.5)
    }

    fn is_skill_icon_on_cd_by_white_pixels(&mut self, is_burst: bool) -> bool {
        self.with_captured_bgr(|frame| {
            bgi_cv::combat_templates::is_skill_icon_on_cd_by_white_pixels_view(frame, is_burst)
                .unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn is_background_burst_ready(&mut self, slot: usize) -> bool {
        self.with_captured_bgr(|frame| {
            bgi_cv::combat_templates::is_background_burst_ready_by_hough_view(frame, slot)
                .unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn is_sandrone_overheated(&mut self) -> bool {
        self.with_captured_bgr(|frame| {
            bgi_cv::combat_templates::is_sandrone_overheated_view(frame).unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn has_raw_f_key(&mut self) -> bool {
        let Ok(Some(frame)) = self.capture_raw_frame() else {
            return false;
        };
        let guard = &self.cv_ocr;
        guard
            .has_raw_interact_f_key(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
            .unwrap_or(false)
    }

    fn swimming_confirm(&mut self) -> bool {
        self.with_captured_bgr(|frame| {
            let scale = asset_scale(frame.width as i32, frame.height as i32);
            let s = |v: i32| (v as f32 * scale).round() as i32;
            let Some(rect) = PixelRect::new(
                s(SWIM_RECT.0).max(0) as u32,
                s(SWIM_RECT.1).max(0) as u32,
                s(SWIM_RECT.2).max(1) as u32,
                s(SWIM_RECT.3).max(1) as u32,
            )
            .clamp_to(frame.width, frame.height) else {
                return false;
            };
            rgb_in_range_connected_rects_4_view(
                frame,
                rect,
                [SWIM_LO.0, SWIM_LO.1, SWIM_LO.2],
                [SWIM_HI.0, SWIM_HI.1, SWIM_HI.2],
            )
            .map(|rects| !rects.is_empty())
            .unwrap_or(false)
        })
        .unwrap_or(false)
    }

    fn find_blood_bars(&mut self) -> Vec<(i32, i32, i32, i32)> {
        self.with_captured_bgr(|frame| {
            let scale = asset_scale(frame.width as i32, frame.height as i32);
            let s = |v: i32| (v as f32 * scale).round() as i32;
            let crop_w = (s(BLOOD_CROP.0).max(1) as u32).min(frame.width);
            let crop_h = (s(BLOOD_CROP.1).max(1) as u32).min(frame.height);
            let rect = PixelRect::new(0, 0, crop_w, crop_h);
            let Ok(rects) = rgb_in_range_connected_rects_4_view(
                frame,
                rect,
                [BLOOD_RGB.0, BLOOD_RGB.1, BLOOD_RGB.2],
                [BLOOD_RGB.0, BLOOD_RGB.1, BLOOD_RGB.2],
            ) else {
                return Vec::new();
            };
            let left_ui_x = (BLOOD_LEFT_UI_X as f32 * scale).round() as i32;
            rects
                .into_iter()
                .filter(|[x, _, _, _]| *x > left_ui_x)
                .map(|[x, y, w, h]| (x, y, w, h))
                .collect()
        })
        .unwrap_or_default()
    }

    fn is_domain_end(&mut self) -> bool {
        let Ok(Some(frame)) = self.capture_raw_frame() else {
            return false;
        };
        let (upper_hits, lower_hits) = {
            let guard = &self.cv_ocr;
            // 对齐 C# AutoFightAssets.EndTipsUpperRect (860..1060, 243..293 @ 1080p)
            let upper = guard
                .ocr_roi_step_with_level(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                    0.42,
                    0.20,
                    0.58,
                    0.29,
                    bgi_control::LogLevel::Debug,
                )
                .unwrap_or_default();
            // 对齐 C# AutoFightAssets.EndTipsRect (760..1160, 920..1000 @ 1080p)
            let lower = guard
                .ocr_roi_step_with_level(
                    frame.data.as_slice(),
                    frame.width,
                    frame.height,
                    frame.format.is_bgr24(),
                    0.37,
                    0.84,
                    0.63,
                    0.94,
                    bgi_control::LogLevel::Debug,
                )
                .unwrap_or_default();
            (upper, lower)
        };
        if upper_hits
            .iter()
            .any(|h| h.text.contains("挑战达成") || h.text.contains("挑戰達成"))
        {
            self.log(
                FightLogLevel::Info,
                "检测到秘境结束提示(挑战达成)，结束秘境战斗".to_string(),
            );
            return true;
        }
        if lower_hits
            .iter()
            .any(|h| h.text.contains("自动退出") || h.text.contains("自動退出"))
        {
            self.log(
                FightLogLevel::Info,
                "检测到秘境结束提示(自动退出)，结束秘境战斗".to_string(),
            );
            return true;
        }
        // 幽境危战胜利/失败结算页（对齐 C# AutoStygianOnslaughtTask.DomainEndDetectionTask）：
        // 先用轻量模板守卫（btn_white_cancel / btn_white_confirm）避免战斗中每帧空跑 OCR。
        let bytes = frame.data.as_slice();
        let fw = frame.width;
        let fh = frame.height;
        let bgr24 = frame.format.is_bgr24();
        let has_white_cancel = self
            .cv_ocr
            .find_template_scaled_in_roi(
                bytes,
                fw,
                fh,
                bgr24,
                "ui.white_cancel",
                [0.33, 0.72, 0.67, 0.98],
                0.8,
            )
            .ok()
            .flatten()
            .is_some();
        if has_white_cancel {
            let hits = self
                .cv_ocr
                .ocr_roi_step_with_level(
                    bytes,
                    fw,
                    fh,
                    bgr24,
                    0.35,
                    0.70,
                    0.65,
                    0.92,
                    bgi_control::LogLevel::Debug,
                )
                .unwrap_or_default();
            if hits.iter().any(|h| h.text.contains("返回")) {
                self.log(
                    FightLogLevel::Info,
                    "检测到挑战胜利返回按钮，结束战斗".to_string(),
                );
                return true;
            }
        }
        let has_white_confirm = self
            .cv_ocr
            .find_template_scaled_in_roi(
                bytes,
                fw,
                fh,
                bgr24,
                "ui.white_confirm",
                [0.25, 0.55, 0.75, 0.95],
                0.8,
            )
            .ok()
            .flatten()
            .is_some();
        if has_white_confirm {
            let hits = self
                .cv_ocr
                .ocr_roi_step_with_level(
                    bytes,
                    fw,
                    fh,
                    bgr24,
                    0.20,
                    0.30,
                    0.80,
                    0.62,
                    bgi_control::LogLevel::Debug,
                )
                .unwrap_or_default();
            if hits
                .iter()
                .any(|h| h.text.contains("挑战失败") || h.text.contains("重新挑战"))
            {
                self.log(
                    FightLogLevel::Info,
                    "检测到挑战失败提示，结束战斗".to_string(),
                );
                return true;
            }
        }
        false
    }

    fn tp_for_recover(&mut self) -> Result<(), String> {
        self.log(
            FightLogLevel::Warn,
            "检测到复苏界面，正在传送至最近七天神像恢复".to_string(),
        );
        self.tp_to_nearest_statue()?;
        self.log(
            FightLogLevel::Info,
            "血量恢复完成，中止本场战斗以触发上层重试".to_string(),
        );
        Ok(())
    }

    fn recover_swimming(&mut self) -> Result<(), String> {
        self.log(
            FightLogLevel::Warn,
            "战斗过程检测到游泳，正在传送至最近七天神像重试".to_string(),
        );
        self.tp_to_nearest_statue()?;
        Ok(())
    }

    fn pick_drops(&mut self, seconds: u64) {
        use bgi_task::fight::io::fight_vk;
        let deadline = Instant::now() + Duration::from_secs(seconds);
        PathingHost::key_tap(self, fight_vk::DROP, 40);
        self.scan_pick_reset_camera();

        while Instant::now() < deadline && !FightIo::is_cancelled(self) {
            let mut items = match self.scan_pick_detect_items() {
                Ok((items, _)) => items,
                Err(error) => {
                    self.log(
                        FightLogLevel::Error,
                        format!("BgiWorld 掉落物检测不可用，终止扫描拾取（不静默降级）: {error}"),
                    );
                    break;
                }
            };

            if items.is_empty() {
                PathingHost::release_all_keys(self);
                self.scan_pick_reset_camera();
                for i in 0..10 {
                    if Instant::now() >= deadline || FightIo::is_cancelled(self) {
                        break;
                    }
                    PathingHost::mouse_move_rel(self, 400, 0);
                    if i > 5 {
                        PathingHost::key_down(self, fight_vk::MOVE_FORWARD);
                        PathingHost::sleep_ms(self, 100);
                        PathingHost::key_up(self, fight_vk::MOVE_FORWARD);
                    }
                    PathingHost::key_tap(self, fight_vk::DROP, 40);
                    PathingHost::sleep_ms(self, 300);
                    match self.scan_pick_detect_items() {
                        Ok((found, _)) if !found.is_empty() => {
                            items = found;
                            break;
                        }
                        Ok(_) => {}
                        Err(error) => {
                            self.log(
                                FightLogLevel::Error,
                                format!("BgiWorld 掉落物检测异常，终止扫描拾取: {error}"),
                            );
                            PathingHost::release_all_keys(self);
                            return;
                        }
                    }
                }
            }

            if items.is_empty() {
                continue;
            }

            // C# ScanPickTask 距离公式：dist = (x - 960)^2 + 14 * (bottom - 888.88)^2
            items.sort_by(|a, b| {
                let da = (a.0 - 960.0).powi(2) + 14.0 * ((a.1 + a.3) - 888.88).powi(2);
                let db = (b.0 - 960.0).powi(2) + 14.0 * ((b.1 + b.3) - 888.88).powi(2);
                da.total_cmp(&db)
            });
            self.scan_pick_move_towards(items[0]);
            PathingHost::sleep_ms(self, 200);
            PathingHost::key_tap(self, fight_vk::DROP, 40);
        }

        self.log(
            FightLogLevel::Info,
            "超时或视野内没有可拾取物品，结束扫描".to_string(),
        );
        PathingHost::release_all_keys(self);
        PathingHost::key_tap(self, fight_vk::DROP, 40);
    }
}

// ---------------------------------------------------------------------------
// 寻路动作入口（AutoFightHandler / CombatScriptExecutor）
// ---------------------------------------------------------------------------

/// 策略目录：统一使用 BetterGI-RS 自有 `User/AutoFight`（与配置组/订阅系统共用）。
pub(crate) fn resolve_strategy_root() -> PathBuf {
    let own = crate::config_store::user_dir().join("AutoFight");
    let _ = std::fs::create_dir_all(&own);
    own
}

/// 枚举当前可用的战斗策略脚本（递归 `.json` 与 `.txt`，对齐 C# `AutoFightParam`）。
pub(crate) fn list_fight_strategies() -> Vec<String> {
    fn collect(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                collect(root, &path, out);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("json")
                })
            {
                if let Ok(rel) = path.strip_prefix(root) {
                    out.push(rel.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    let root = resolve_strategy_root();
    let mut names = Vec::new();
    collect(&root, &root, &mut names);
    names.sort_unstable();
    names
}

/// 将持久化的 `AutoFightConfig` 转换为纯引擎 `FightParam`（100% 对齐 C# `AutoFightParam`）。
pub(crate) fn build_fight_param(cfg: &AutoFightConfig) -> FightParam {
    let mut finish = FinishDetectConfig::default();
    let delay_str = if cfg.check_end_delay.trim().is_empty() {
        "0.4;钟离,1.4;"
    } else {
        cfg.check_end_delay.as_str()
    };
    let delays = parse_fast_check_end_delay_string(delay_str);
    finish.delay_time_ms = delays.delay_time_ms;
    finish.delay_times = delays.delay_times;
    finish.detect_delay_time_ms = cfg.before_detect_delay_ms.clamp(50, 5000) as i32;
    finish.fast_check_enabled = cfg.fast_check_enabled;
    if !cfg.fast_check_params.trim().is_empty() {
        for token in cfg
            .fast_check_params
            .split([';', '；'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(sec) = token.parse::<f64>()
                && sec.is_finite()
                && sec > 0.0
            {
                finish.check_time_seconds = sec;
            } else {
                finish.check_names.push(token.to_string());
            }
        }
    }
    finish.rotate_find_enemy_enabled = cfg.rotate_find_enemy_enabled;
    finish.skip_when_enemy_visible =
        !cfg.rotate_find_enemy_enabled && cfg.skip_when_enemy_visible;
    finish.rotary_factor = (cfg.rotary_factor as i32).clamp(1, 13);
    finish.paimon_end_check_enabled = cfg.paimon_end_check_enabled;
    finish.paimon_end_check_delay_ms = cfg.paimon_end_check_delay_ms.clamp(50, 2000) as i32;
    finish.block_check_before_battle_seconds =
        cfg.block_check_before_battle_secs.min(300) as u32;

    let forced_team_names: Vec<String> = cfg
        .team_names
        .split([',', '，'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();

    FightParam {
        timeout_seconds: cfg.timeout_secs.clamp(5, 3600),
        finish_detect_enabled: cfg.finish_detect_enabled,
        domain_end_detect_enabled: false,
        finish,
        action_scheduler_by_cd: cfg.action_scheduler_by_cd.clone(),
        guardian_slot: (1..=4).contains(&cfg.guardian_slot).then_some(cfg.guardian_slot as usize),
        guardian_hold: cfg.guardian_hold,
        guardian_combat_skip: cfg.guardian_combat_skip,
        burst_enabled: cfg.burst_enabled,
        kazuha_pickup_enabled: cfg.kazuha_pickup_enabled,
        pick_drops_after_fight_enabled: cfg.pick_drops_after_fight_enabled,
        pick_drops_after_fight_seconds: cfg.pick_drops_after_fight_secs.clamp(1, 120),
        battle_threshold_for_loot: cfg.battle_threshold_for_loot,
        is_first_check: false,
        check_before_burst: false,
        qin_double_pick_up: false,
        forced_team_names,
    }
}

enum ResolvedStrategy {
    Txt(CombatScriptBag),
    Json(JsonCombatStrategy),
}

fn resolve_strategy_path_in(
    root: &std::path::Path,
    trimmed: &str,
    allow_external_absolute: bool,
) -> Result<PathBuf, String> {
    let direct = PathBuf::from(trimmed);
    if direct.is_absolute() {
        if allow_external_absolute && direct.is_file() {
            return Ok(direct);
        }
        return Err(format!("不允许使用外部绝对策略路径: {trimmed}"));
    }
    let Some(rel) = bgi_script::safe_relative(trimmed) else {
        return Err(format!("非法战斗策略路径: {trimmed}"));
    };
    let lower = trimmed.to_ascii_lowercase();
    let candidate = {
        let with_root = root.join(&rel);
        if with_root.is_file() {
            with_root
        } else if !lower.ends_with(".json") && !lower.ends_with(".txt") {
            let json_cand = root.join(format!("{}.json", rel.to_string_lossy()));
            if json_cand.is_file() {
                json_cand
            } else {
                root.join(format!("{}.txt", rel.to_string_lossy()))
            }
        } else {
            with_root
        }
    };
    if !candidate.starts_with(root) {
        return Err(format!("战斗策略路径越界: {trimmed}"));
    }
    let canonical_root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
    if candidate.exists() {
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("无法规范化战斗策略路径 {trimmed}: {e}"))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(format!("战斗策略路径越界（符号链接）: {trimmed}"));
        }
        return Ok(canonical);
    }
    Ok(candidate)
}

/// 解析战斗策略路径（对齐 C# `AutoFightParam.ResolveStrategyPath`：无后缀时优先 `.json`，未命中回退 `.txt`）。
fn resolve_strategy(strategy_name: &str, allow_external_absolute: bool) -> Result<ResolvedStrategy, String> {
    let root = resolve_strategy_root();
    let trimmed = strategy_name.trim();
    if trimmed.is_empty() || trimmed == "根据队伍自动选择" {
        return read_and_parse(&root).map(ResolvedStrategy::Txt);
    }
    let path = resolve_strategy_path_in(&root, trimmed, allow_external_absolute)?;
    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        return parse_json_strategy_file(&path).map(ResolvedStrategy::Json);
    }
    let text = std::fs::read_to_string(&path)
        .map_err(|e| format!("读取战斗策略 {} 失败: {e}", path.display()))?;
    let mut script = parse_context(&text, true, None)?;
    script.name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(trimmed)
        .to_string();
    Ok(ResolvedStrategy::Txt(CombatScriptBag::single(script)))
}

/// 完整配置入口：独立自动战斗 / 地脉花统一调用。
pub(crate) fn run_fight_with_config(
    host: &mut CorePathingHost,
    cfg: &AutoFightConfig,
    strategy_override: Option<&str>,
) -> Result<(), String> {
    run_fight_with_config_inner(host, cfg, strategy_override, true)
}

fn run_fight_with_config_inner(
    host: &mut CorePathingHost,
    cfg: &AutoFightConfig,
    strategy_override: Option<&str>,
    allow_external_absolute: bool,
) -> Result<(), String> {
    let _combat_mask_guard = crate::combat_vision::CombatMaskGuard;
    let strategy = strategy_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.strategy_name.as_str());
    let resolved = resolve_strategy(strategy, allow_external_absolute)?;
    let param = build_fight_param(cfg);
    let result = match &resolved {
        ResolvedStrategy::Txt(bag) => run(host, &param, bag)?,
        ResolvedStrategy::Json(json_strategy) => run_json_strategy(host, &param, json_strategy)?,
    };
    match result.outcome {
        FightOutcome::Finished => {
            host.log(FightLogLevel::Info, "自动战斗已结束".to_string());
            Ok(())
        }
        FightOutcome::Timeout => Err("自动战斗超时结束".to_string()),
        FightOutcome::Cancelled => Err("自动战斗已取消".to_string()),
    }
}

/// 自动秘境专属战斗入口（对齐 C# `AutoDomainTask`）：
/// 秘境内无法按 `L` 打开编队界面，因此关闭大世界 `finish_detect_enabled` 与战后地面拾取，
/// 改为每 1s 检测「挑战达成」/「自动退出」提示结束战斗。
pub(crate) fn run_domain_fight_with_config(
    host: &mut CorePathingHost,
    cfg: &AutoFightConfig,
    strategy_override: Option<&str>,
) -> Result<(), String> {
    let _combat_mask_guard = crate::combat_vision::CombatMaskGuard;
    let strategy = strategy_override
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.strategy_name.as_str());
    let resolved = resolve_strategy(strategy, true)?;
    let mut param = build_fight_param(cfg);
    param.finish_detect_enabled = false;
    param.domain_end_detect_enabled = true;
    param.pick_drops_after_fight_enabled = false;
    param.kazuha_pickup_enabled = false;
    let result = match &resolved {
        ResolvedStrategy::Txt(bag) => run(host, &param, bag)?,
        ResolvedStrategy::Json(json_strategy) => run_json_strategy(host, &param, json_strategy)?,
    };
    match result.outcome {
        FightOutcome::Finished => {
            host.log(FightLogLevel::Info, "自动秘境战斗已结束".to_string());
            Ok(())
        }
        FightOutcome::Timeout => Err("自动战斗超时结束".to_string()),
        FightOutcome::Cancelled => Err("自动战斗已取消".to_string()),
    }
}

/// 幽境危战专属战斗入口（对齐 C# `AutoStygianOnslaughtTask.StartFight`）：
/// 禁用大世界 `L` 编队结束检测与战后地面拾取，超时放宽到至少 600s，
/// 改由 `is_domain_end` 的结算页「返回」/「挑战失败」检测结束战斗。
pub(crate) fn run_stygian_fight_with_config(
    host: &mut CorePathingHost,
    cfg: &AutoFightConfig,
    strategy_override: Option<&str>,
) -> Result<(), String> {
    let mut stygian_cfg = cfg.clone();
    stygian_cfg.timeout_secs = stygian_cfg.timeout_secs.max(600);
    run_domain_fight_with_config(host, &stygian_cfg, strategy_override)
}

/// 独立任务入口（JS 脚本调用）：禁止策略路径逃逸 `User/AutoFight`。
pub(crate) fn run_standalone_fight(
    host: &mut CorePathingHost,
    strategy_name: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    let mut cfg = AutoFightConfig::default();
    if !strategy_name.trim().is_empty() {
        cfg.strategy_name = strategy_name.trim().to_string();
    }
    if timeout_secs > 0 {
        cfg.timeout_secs = timeout_secs;
    }
    run_fight_with_config_inner(host, &cfg, None, false)
}

/// 独立任务入口：兼容旧参数签名，同时合并完整 `AutoFightConfig`。
pub(crate) fn run_standalone_fight_with_config(
    host: &mut CorePathingHost,
    base_cfg: &AutoFightConfig,
    strategy_name: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    let mut cfg = base_cfg.clone();
    if !strategy_name.trim().is_empty() {
        cfg.strategy_name = strategy_name.trim().to_string();
    }
    if timeout_secs > 0 {
        cfg.timeout_secs = timeout_secs;
    }
    run_fight_with_config(host, &cfg, None)
}

/// fight 动作入口（`AutoFightHandler.StartFight`）：加载持久化 `AutoFightConfig` 并支持参数覆盖策略 → 引擎主循环。
pub(crate) fn run_fight_action(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    let cfg = host.fight_config_override.clone().unwrap_or_else(|| {
        crate::config_store::load_config(&crate::config_store::config_path())
            .map(|core| core.auto_fight)
            .unwrap_or_default()
    });
    run_fight_with_config(host, &cfg, params)
}

/// 对齐 C# `CombatScriptExecutor.ExecuteAsync` 的单遍执行，并返回实际成功执行的动作条数。
/// - 队伍缺失某命名角色时按角色告警并跳过其指令（不计入执行条数）；
/// - 非动作标记（`Round` / `Check`）或失败指令不计入执行条数；
/// - 仅恢复类 typed error（复活/游泳重试）向上传播。
pub(crate) fn execute_combat_script_once(
    io: &mut dyn FightIo,
    script: &CombatScript,
    mut team: Option<&mut [Avatar]>,
) -> Result<usize, String> {
    let mut missing_names = Vec::new();
    for command in &script.commands {
        let present = team
            .as_ref()
            .is_some_and(|t| t.iter().any(|avatar| avatar.name == command.name));
        if command.name != CURRENT_AVATAR_NAME && !present && !missing_names.contains(&command.name)
        {
            missing_names.push(command.name.clone());
        }
    }
    for name in missing_names {
        io.log(
            FightLogLevel::Warn,
            format!("队伍中不存在角色 {name}，跳过该角色的战斗命令"),
        );
    }

    let mut executed = 0usize;
    for i in 0..script.commands.len() {
        if io.is_cancelled() {
            break;
        }
        let command = &script.commands[i];
        let command_missing = command.name != CURRENT_AVATAR_NAME
            && !team
                .as_ref()
                .is_some_and(|t| t.iter().any(|avatar| avatar.name == command.name));
        if command_missing {
            continue;
        }
        let last_command_name = if i == 0 {
            command.name.clone()
        } else {
            script.commands[i - 1].name.clone()
        };
        let empty: &mut [Avatar] = &mut [];
        let avatars: &mut [Avatar] = match team.as_deref_mut() {
            Some(t) => t,
            None => empty,
        };
        match execute_command(io, avatars, command, &last_command_name, false) {
            Ok(()) => {
                if !matches!(command.method, CombatMethod::Round | CombatMethod::Check) {
                    executed += 1;
                }
            }
            Err(e) if e.is_retry() => {
                io.log(
                    FightLogLevel::Warn,
                    format!("简易策略脚本执行时出现重试异常，原因：{e}，重试中..."),
                );
                return Err(e.to_string());
            }
            Err(e) => {
                io.log(FightLogLevel::Error, format!("执行简易策略脚本时发生错误！{e}"));
            }
        }
    }
    Ok(executed)
}

/// 提取脚本涉及的去重命名角色列表（不含 `"当前角色"`）。
fn script_required_avatar_names(script: &CombatScript) -> Vec<&str> {
    let mut names = Vec::new();
    for cmd in &script.commands {
        if cmd.name != CURRENT_AVATAR_NAME && !names.contains(&cmd.name.as_str()) {
            names.push(cmd.name.as_str());
        }
    }
    names
}

/// 判断脚本在给定队伍下是否至少存在一条可执行的动作命令。
fn script_has_executable_command(script: &CombatScript, team: &TeamRecognition) -> bool {
    script.commands.iter().any(|cmd| {
        !matches!(cmd.method, CombatMethod::Round | CombatMethod::Check)
            && (cmd.name == CURRENT_AVATAR_NAME
                || team
                    .slots
                    .iter()
                    .any(|slot| slot.name.as_deref() == Some(cmd.name.as_str())))
    })
}

/// combat_script 动作入口（对齐 C# `CombatScriptHandler` + `RunnerContext.GetCombatScenes`）：
/// - 纯键鼠/等待宏直接执行，不触发队伍识图；
/// - 涉及命名角色或技能时优先复用已缓存的队伍角色（全部识别后零重复 OCR/分类）；
/// - 真实返回实际执行的动作条数（全跳过或无动作返回 `Ok(0)`）。
pub(crate) fn run_combat_script_action(
    host: &mut CorePathingHost,
    script: &str,
    default_avatar: Option<&str>,
) -> Result<usize, String> {
    let parsed = parse_context(script, false, default_avatar)?;
    if parsed.commands.is_empty() {
        return Ok(0);
    }
    if !script_needs_team(&parsed) {
        return execute_combat_script_once(host, &parsed, None);
    }

    let required_names = script_required_avatar_names(&parsed);
    if let Some(cached) = host
        .cv_ocr
        .cached_team_for_script(host.hwnd, &required_names)
    {
        host.combat_vision.last_team = Some(cached.clone());
        FightIo::log(
            host,
            FightLogLevel::Debug,
            format!(
                "[combat_script] 复用缓存队伍: [{}]",
                cached.names().join(", ")
            ),
        );
        let mut team = avatars_from_team(&cached);
        if !script_has_executable_command(&parsed, &cached) {
            // 缓存队伍明确不含所需角色：零识图、零加载直接告警跳过并返回 0。
            return execute_combat_script_once(host, &parsed, Some(&mut team.as_mut_slice()));
        }
        let _combat_mask_guard = crate::combat_vision::CombatMaskGuard;
        prepare_combat_vision(host)?;
        return execute_combat_script_once(host, &parsed, Some(&mut team.as_mut_slice()));
    }

    let _combat_mask_guard = crate::combat_vision::CombatMaskGuard;
    prepare_combat_vision(host)?;
    match recognize_team_with_retry(host) {
        Ok(recognition) => {
            if !recognition.identities_complete {
                let unknown_slots: Vec<String> = recognition
                    .slots
                    .iter()
                    .filter(|slot| slot.name.is_none())
                    .map(|slot| slot.position.to_string())
                    .collect();
                FightIo::log(
                    host,
                    FightLogLevel::Warn,
                    format!(
                        "[combat_script] 队伍身份不完整（未知槽位: [{}]），将按已识别槽位继续执行",
                        unknown_slots.join(", ")
                    ),
                );
            }
            let mut team = avatars_from_team(&recognition);
            execute_combat_script_once(host, &parsed, Some(&mut team.as_mut_slice()))
        }
        Err(error) => {
            if FightIo::is_cancelled(host) {
                return Err(error);
            }
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!(
                    "[combat_script] 队伍识别失败（{error}），跳过命名角色并仅执行无前缀命令"
                ),
            );
            execute_combat_script_once(host, &parsed, None)
        }
    }
}

#[cfg(test)]
mod strategy_path_tests {
    use super::*;

    #[test]
    fn resolve_strategy_path_in_blocks_js_escape_and_allows_valid_relative() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("bgi-fight-path-{}-{nonce}", std::process::id()));
        let auto_fight = root.join("AutoFight");
        let outside = root.join("secret.txt");
        let team_file = auto_fight.join("sub/my_team.json");
        std::fs::create_dir_all(team_file.parent().unwrap()).unwrap();
        std::fs::write(&outside, "secret").unwrap();
        std::fs::write(&team_file, "{}").unwrap();

        // JS mode blocks traversal and absolute paths.
        assert!(resolve_strategy_path_in(&auto_fight, "../secret.txt", false).is_err());
        assert!(
            resolve_strategy_path_in(&auto_fight, &outside.to_string_lossy(), false).is_err()
        );
        // Valid relative path without extension resolves to .json inside AutoFight.
        let resolved = resolve_strategy_path_in(&auto_fight, "sub/my_team", false).unwrap();
        assert_eq!(
            resolved,
            std::fs::canonicalize(&team_file).unwrap()
        );
        // UI mode permits explicit absolute file, still blocks relative traversal.
        assert!(
            resolve_strategy_path_in(&auto_fight, &outside.to_string_lossy(), true).is_ok()
        );
        assert!(resolve_strategy_path_in(&auto_fight, "../secret.txt", true).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[derive(Default)]
    struct MockCombatScriptIo {
        active_slot: i32,
        taps: Vec<u16>,
        clicks: usize,
        logs: Vec<(FightLogLevel, String)>,
    }

    impl FightIo for MockCombatScriptIo {
        fn sleep_ms(&mut self, _ms: u64) {}

        fn log(&mut self, level: FightLogLevel, message: String) {
            self.logs.push((level, message));
        }

        fn key_tap(&mut self, vk: u16, _hold_ms: u64) {
            self.taps.push(vk);
        }

        fn mouse_left_click(&mut self) {
            self.clicks += 1;
        }

        fn active_avatar_index(&mut self) -> i32 {
            self.active_slot
        }
    }

    #[test]
    fn execute_combat_script_once_reports_actual_executed_command_count() {
        // 1. 纯短宏（如 keypress(t)、jump、click）无需队伍，返回真实执行条数
        let mut io = MockCombatScriptIo::default();
        let macro_script = parse_context("keypress(t),jump,click", false, None).unwrap();
        assert!(!script_needs_team(&macro_script));
        let count = execute_combat_script_once(&mut io, &macro_script, None).unwrap();
        assert_eq!(count, 3);
        assert_eq!(io.taps.len(), 2);
        assert_eq!(io.clicks, 1);

        // 2. 队伍中无脚本指定角色：全部跳过，返回 0 并打告警
        let team_rec = TeamRecognition::from_names(&["钟离", "枫原万叶", "班尼特", "香菱"]);
        let mut avatars = avatars_from_team(&team_rec);
        let mut io = MockCombatScriptIo {
            active_slot: 1,
            ..Default::default()
        };
        let missing_script = parse_context("玛薇卡 e(hold)", false, None).unwrap();
        assert!(!script_has_executable_command(&missing_script, &team_rec));
        let count =
            execute_combat_script_once(&mut io, &missing_script, Some(avatars.as_mut_slice()))
                .unwrap();
        assert_eq!(count, 0);
        assert!(io.taps.is_empty());
        assert!(
            io.logs
                .iter()
                .any(|(lvl, msg)| *lvl == FightLogLevel::Warn && msg.contains("玛薇卡"))
        );

        // 3. 混合脚本（1 缺失 + 1 命中）：仅计入真正执行的动作条数
        let mut io = MockCombatScriptIo {
            active_slot: 1,
            ..Default::default()
        };
        let mixed_script = parse_context("玛薇卡 e; 钟离 jump", false, None).unwrap();
        assert!(script_has_executable_command(&mixed_script, &team_rec));
        let count =
            execute_combat_script_once(&mut io, &mixed_script, Some(avatars.as_mut_slice()))
                .unwrap();
        assert_eq!(count, 1);

        // 4. 切人失败时不计入执行条数
        let mut io = MockCombatScriptIo {
            active_slot: 2, // 永远无法切到 1 号位钟离 -> switch_avatar 返回 Err(Switch)
            ..Default::default()
        };
        let switch_fail_script = parse_context("钟离 e", false, None).unwrap();
        let count = execute_combat_script_once(
            &mut io,
            &switch_fail_script,
            Some(avatars.as_mut_slice()),
        )
        .unwrap();
        assert_eq!(count, 0);
    }
}
