//! 后台角色技能 CD 悬浮提示（对应 C# `GameTask/SkillCd/SkillCdTrigger.cs` + `SkillCdOverlayRenderer.cs`）。
//!
//! - 仅在游戏大世界/秘境中且前台激活时计时并渲染；离开场景 0.8s 防抖后清空文字但保留计时；
//! - 监听数字键 `1..4` 切人及 `E` 战技按下事件，由视觉线程触发切出位 E CD OCR（白字掩码）或兜底角色默认 CD；
//! - 使用 `MaskKind::Feature` 组名 `"SkillCdText"` 写入 `global_mask_board()`，不受“显示识别框”开关限制。

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use bgi_cv::combat_templates::{asset_scale, combat_rois};
use bgi_mask::{MaskDrawingBoard, MaskGroup, MaskShape, MaskSink, Pt, Rgba, TextStyle};
use bgi_task::fight::avatar::CombatAvatarTable;
use opencv::core::{CV_8UC3, CV_8UC4, Mat, MatTraitConst, MatTraitConstManual, Rect, Scalar, in_range};
use opencv::imgproc;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::combat_vision::global_mask_board;
use crate::cv_service::CvOcrServices;
use crate::fight_host::try_parse_double;

pub const SKILL_CD_OVERLAY_KEY: &str = "SkillCdText";

const READY_THRESHOLD_SECS: f64 = 0.8;
const PROBE_COMPENSATION_SECS: f64 = 0.15;
const SKILL_USE_PROBE_DELAY_MS: u64 = 550;
const FALLBACK_E_WINDOW_SECS: f64 = 1.6;
const MAX_PENDING_PROBES: usize = 4;
const READY_FG: Rgba = Rgba::new(93, 204, 23, 255);
const NORMAL_FG: Rgba = Rgba::new(218, 74, 35, 255);
const BADGE_BG: Rgba = Rgba::new(255, 255, 255, 235);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SkillCdProbeSource {
    /// 切人（`1..4`）：使用切人前缓存的 `e_cooldown` 裁剪帧识别切出角色的 E CD。
    Switch,
    /// 直接按 `E`（开启“释放技能后触发”）：延时后使用当前帧识别当前角色的 E CD。
    SkillUse,
}

#[derive(Debug, Clone)]
pub struct SkillCdCropData {
    pub bgr: Vec<u8>,
    pub width: i32,
    pub height: i32,
}

impl SkillCdCropData {
    pub fn to_mat(&self) -> Option<Mat> {
        let expected = (self.width as usize)
            .checked_mul(self.height as usize)?
            .checked_mul(3)?;
        if self.width <= 0 || self.height <= 0 || self.bgr.len() < expected {
            return None;
        }
        let view = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                self.height,
                self.width,
                CV_8UC3,
                self.bgr.as_ptr() as *mut std::ffi::c_void,
                opencv::core::Mat_AUTO_STEP,
            )
        }
        .ok()?;
        view.try_clone().ok()
    }
}

pub(crate) struct SkillCdPendingProbe {
    pub slot: usize,
    pub source: SkillCdProbeSource,
    /// `Switch` 时为切人前保存的 `e_cooldown` BGR ROI 字节；`SkillUse` 时为 `None`（使用当前帧）。
    pub pre_switch_e_crop: Option<SkillCdCropData>,
}

pub(crate) struct SkillCdTriggerState {
    cds: [f64; 4],
    prev_keys: [bool; 4],
    prev_e: bool,
    last_e_press: Option<(usize, Instant)>,
    delayed_skill_use_probe: Option<(usize, Instant)>,
    last_tick: Instant,
    was_in_context: bool,
    context_leave_at: Option<Instant>,
    active_slot: Option<usize>,
    last_switch_at: Option<Instant>,
    team_synced: bool,
    last_team_sync_attempt: Option<Instant>,
    last_team_sync_at: Option<Instant>,
    team_names: [String; 4],
    prev_e_crop: Option<SkillCdCropData>,
    last_e_crop: Option<SkillCdCropData>,
    pending_probes: VecDeque<SkillCdPendingProbe>,
}

impl Default for SkillCdTriggerState {
    fn default() -> Self {
        Self {
            cds: [0.0; 4],
            prev_keys: [false; 4],
            prev_e: false,
            last_e_press: None,
            delayed_skill_use_probe: None,
            last_tick: Instant::now(),
            was_in_context: false,
            context_leave_at: None,
            active_slot: Some(0),
            last_switch_at: None,
            team_synced: false,
            last_team_sync_attempt: None,
            last_team_sync_at: None,
            team_names: Default::default(),
            prev_e_crop: None,
            last_e_crop: None,
            pending_probes: VecDeque::new(),
        }
    }
}

impl SkillCdTriggerState {
    /// 缓存最近两帧的 `e_cooldown` 小图（约 41x18 BGR），用于 `1..4` 切人时回溯切出角色切换前瞬间的 CD。
    pub fn push_frame_crop(&mut self, crop: Option<SkillCdCropData>) {
        if let Some(crop) = crop {
            self.prev_e_crop = self.last_e_crop.take();
            self.last_e_crop = Some(crop);
        }
    }

    /// 接收来自 `RawInputHub` 的瞬时按键事件，避免 50~250ms 轮询漏检短按。
    pub fn on_raw_key(
        &mut self,
        vk: u16,
        pressed: bool,
        enabled: bool,
        suspended: bool,
        in_gameplay: bool,
        foreground: bool,
        cfg: &bgi_control::SkillCdConfig,
    ) {
        if vk == 0x45 {
            let was_down = self.prev_e;
            self.prev_e = pressed;
            if pressed
                && !was_down
                && enabled
                && !suspended
                && foreground
                && (in_gameplay || self.was_in_context)
            {
                self.handle_e_key_down(Instant::now(), cfg);
            }
            return;
        }
        if (0x31..=0x34).contains(&vk) {
            let slot = (vk - 0x31) as usize;
            let was_down = self.prev_keys[slot];
            self.prev_keys[slot] = pressed;
            if pressed
                && !was_down
                && enabled
                && !suspended
                && foreground
                && (in_gameplay || self.was_in_context)
            {
                self.handle_slot_key_down(slot, Instant::now());
            }
        }
    }

    fn handle_e_key_down(&mut self, now: Instant, cfg: &bgi_control::SkillCdConfig) {
        if let Some(slot) = self.active_slot {
            self.last_e_press = Some((slot, now));
            if cfg.trigger_on_skill_use {
                self.delayed_skill_use_probe =
                    Some((slot, now + Duration::from_millis(SKILL_USE_PROBE_DELAY_MS)));
            }
        }
    }

    fn handle_slot_key_down(&mut self, new_slot: usize, now: Instant) {
        if new_slot >= 4 {
            return;
        }
        self.last_switch_at = Some(now);
        if let Some(prev_slot) = self.active_slot
            && prev_slot != new_slot
        {
            if self
                .delayed_skill_use_probe
                .is_some_and(|(s, _)| s == prev_slot)
            {
                self.delayed_skill_use_probe = None;
            }
            let pre_switch_e_crop = self
                .prev_e_crop
                .as_ref()
                .or(self.last_e_crop.as_ref())
                .cloned();
            self.enqueue_probe(SkillCdPendingProbe {
                slot: prev_slot,
                source: SkillCdProbeSource::Switch,
                pre_switch_e_crop,
            });
        }
        self.active_slot = Some(new_slot);
    }

    fn enqueue_probe(&mut self, probe: SkillCdPendingProbe) {
        if self.pending_probes.len() >= MAX_PENDING_PROBES {
            self.pending_probes.pop_front();
        }
        self.pending_probes.push_back(probe);
    }

    pub fn take_pending_probe(&mut self) -> Option<SkillCdPendingProbe> {
        self.pending_probes.pop_front()
    }

    pub fn should_sync_team(
        &self,
        enabled: bool,
        suspended: bool,
        in_gameplay: bool,
        foreground: bool,
    ) -> bool {
        enabled
            && !suspended
            && in_gameplay
            && foreground
            && !self.team_synced
            && self
                .last_team_sync_attempt
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(2))
    }

    pub fn mark_team_sync_started(&mut self) {
        self.last_team_sync_attempt = Some(Instant::now());
    }

    pub fn apply_team_sync(
        &mut self,
        names: [String; 4],
        detected_active_slot: Option<usize>,
        complete: bool,
    ) {
        self.team_names = names;
        self.team_synced = complete;
        self.last_team_sync_at = Some(Instant::now());
        if let Some(slot) = detected_active_slot
            && slot < 4
            && self
                .last_switch_at
                .is_none_or(|t| t.elapsed() >= Duration::from_secs_f64(1.5))
        {
            self.active_slot = Some(slot);
        }
    }

    pub fn team_names(&self) -> &[String; 4] {
        &self.team_names
    }

    #[cfg(test)]
    pub fn active_slot(&self) -> Option<usize> {
        self.active_slot
    }

    pub fn cds(&self) -> &[f64; 4] {
        &self.cds
    }

    pub fn advance_and_poll_input(
        &mut self,
        enabled: bool,
        suspended: bool,
        in_gameplay: bool,
        foreground: bool,
        frame_size: (u32, u32),
        cfg: &bgi_control::SkillCdConfig,
    ) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;

        if !enabled {
            if self.was_in_context {
                self.reset_context_state();
            }
            return;
        }

        if (0.0..5.0).contains(&dt) {
            for cd in &mut self.cds {
                if *cd > 0.0 {
                    *cd = (*cd - dt).max(0.0);
                }
            }
        }

        if suspended {
            if self.was_in_context {
                self.was_in_context = false;
                clear_overlay(&global_mask_board());
            }
            return;
        }

        let visible_context = if in_gameplay {
            self.context_leave_at = None;
            self.was_in_context = true;
            true
        } else if self.was_in_context {
            let left = *self.context_leave_at.get_or_insert(now);
            if now.duration_since(left) < Duration::from_secs_f64(0.8) {
                true
            } else {
                self.reset_context_state();
                false
            }
        } else {
            false
        };

        if !visible_context {
            return;
        }

        if foreground {
            let e_down = unsafe { GetAsyncKeyState(0x45) } < 0; // VK_E
            if e_down && !self.prev_e {
                self.handle_e_key_down(now, cfg);
            }
            self.prev_e = e_down;

            for i in 0..4 {
                let down = unsafe { GetAsyncKeyState(0x31 + i as i32) } < 0;
                if down && !self.prev_keys[i] {
                    self.handle_slot_key_down(i, now);
                }
                self.prev_keys[i] = down;
            }
        }

        if let Some((slot, fire_at)) = self.delayed_skill_use_probe
            && now >= fire_at
        {
            self.delayed_skill_use_probe = None;
            self.enqueue_probe(SkillCdPendingProbe {
                slot,
                source: SkillCdProbeSource::SkillUse,
                pre_switch_e_crop: None,
            });
        }

        render_overlay(&global_mask_board(), frame_size, cfg, &self.cds);
    }

    fn reset_context_state(&mut self) {
        self.was_in_context = false;
        self.context_leave_at = None;
        self.team_synced = false;
        self.prev_e_crop = None;
        self.last_e_crop = None;
        self.delayed_skill_use_probe = None;
        self.pending_probes.clear();
        clear_overlay(&global_mask_board());
    }

    pub fn apply_cd_probe(
        &mut self,
        slot: usize,
        ocr_cd: Option<f64>,
        fallback_team: Option<[String; 4]>,
        custom_rules_text: &str,
    ) {
        if slot >= 4 {
            return;
        }
        if let Some(names) = fallback_team {
            self.team_names = names;
            self.last_team_sync_at = Some(Instant::now());
        }
        if let Some(val) = ocr_cd
            && val > 0.0
            && val < 60.0
        {
            self.cds[slot] = val;
            return;
        }
        // 刚刚按过 E 且 OCR 未识别到数字时，按对应槽位角色表或自定义规则兜底 CD
        if self
            .last_e_press
            .is_some_and(|(e_slot, t)| {
                e_slot == slot && t.elapsed() <= Duration::from_secs_f64(FALLBACK_E_WINDOW_SECS)
            })
        {
            let name = self.team_names[slot].as_str();
            if let Some(val) = lookup_custom_or_default_cd(name, custom_rules_text)
                && val > 0.0
            {
                self.cds[slot] = val;
            }
        }
    }
}

pub fn lookup_custom_or_default_cd(role_name: &str, rules_text: &str) -> Option<f64> {
    let trimmed_role = role_name.trim();
    if trimmed_role.is_empty() {
        return None;
    }
    let rules = parse_custom_cd_rules(rules_text);
    if let Some(explicit) = rules.get(trimmed_role) {
        if let Some(val) = explicit {
            return Some(*val);
        }
        return CombatAvatarTable::global()
            .get(trimmed_role)
            .map(|a| a.skill_cd);
    }
    CombatAvatarTable::global()
        .get(trimmed_role)
        .map(|a| a.skill_cd)
}

pub fn parse_custom_cd_rules(raw: &str) -> HashMap<String, Option<f64>> {
    let mut map = HashMap::new();
    for item in raw.split([',', '，', ';', '\n']) {
        let entry = item.trim();
        if entry.is_empty() {
            continue;
        }
        if let Some((name, val_str)) = entry.split_once([':', '：', '=']) {
            let key = name.trim();
            if key.is_empty() {
                continue;
            }
            let val = val_str.trim().parse::<f64>().ok().filter(|v| *v >= 0.0 && *v < 120.0);
            map.insert(key.to_string(), val);
        } else {
            map.insert(entry.to_string(), None);
        }
    }
    map
}

pub fn e_cooldown_roi_for_size(width: i32, height: i32) -> Option<Rect> {
    if width <= 0 || height <= 0 {
        return None;
    }
    let scale = asset_scale(width, height);
    let rois = combat_rois(width, height, scale).ok()?;
    let r = rois.e_cooldown;
    if r.x < 0 || r.y < 0 || r.width <= 0 || r.height <= 0 || r.x + r.width > width || r.y + r.height > height {
        return None;
    }
    Some(r)
}

pub fn e_cooldown_roi_rect(width: u32, height: u32) -> Option<bgi_capture::RoiRect> {
    let r = e_cooldown_roi_for_size(width as i32, height as i32)?;
    Some(bgi_capture::RoiRect {
        x: r.x as u32,
        y: r.y as u32,
        width: r.width as u32,
        height: r.height as u32,
    })
}

/// 仅从 `FrameView`（支持完整帧或 Multi-ROI 局部帧）提取 tiny `e_cooldown` BGR ROI。
pub fn extract_e_cooldown_crop_from_view(
    view: &bgi_capture::FrameView,
) -> Option<SkillCdCropData> {
    let rect = e_cooldown_roi_rect(view.full_width, view.full_height)?;
    let (sub_slice, stride) = view.subrect_view(rect)?;
    let is_bgr24 = view.format.is_bgr24();
    let channels = if is_bgr24 { 3usize } else { 4usize };
    let row_bytes = (rect.width as usize).checked_mul(channels)?;
    let required = (rect.height as usize)
        .checked_sub(1)?
        .checked_mul(stride)?
        .checked_add(row_bytes)?;
    if sub_slice.len() < required {
        return None;
    }
    let src_type = if is_bgr24 { CV_8UC3 } else { CV_8UC4 };
    let roi = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            rect.height as i32,
            rect.width as i32,
            src_type,
            sub_slice.as_ptr() as *mut std::ffi::c_void,
            stride,
        )
    }
    .ok()?;
    let bgr = if is_bgr24 {
        roi.try_clone().ok()?
    } else {
        let mut dst = Mat::default();
        imgproc::cvt_color(
            &roi,
            &mut dst,
            imgproc::COLOR_BGRA2BGR,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .ok()?;
        dst
    };
    let bytes = bgr.data_bytes().ok()?;
    Some(SkillCdCropData {
        bgr: bytes.to_vec(),
        width: rect.width as i32,
        height: rect.height as i32,
    })
}

/// 仅从原始帧字节复制 tiny `e_cooldown` BGR ROI（约 41x18），避免整帧转换/克隆开销。
pub fn extract_e_cooldown_crop_from_raw(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
) -> Option<SkillCdCropData> {
    let r = e_cooldown_roi_for_size(width as i32, height as i32)?;
    let channels = if is_bgr24 { 3usize } else { 4usize };
    let expected = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(channels)?;
    if bytes.len() < expected {
        return None;
    }
    let src_type = if is_bgr24 { CV_8UC3 } else { CV_8UC4 };
    let full = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            height as i32,
            width as i32,
            src_type,
            bytes.as_ptr() as *mut std::ffi::c_void,
            opencv::core::Mat_AUTO_STEP,
        )
    }
    .ok()?;
    let roi = Mat::roi(&full, r).ok()?;
    let bgr = if is_bgr24 {
        roi.try_clone().ok()?
    } else {
        let mut dst = Mat::default();
        imgproc::cvt_color(
            &roi,
            &mut dst,
            imgproc::COLOR_BGRA2BGR,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .ok()?;
        dst
    };
    let bytes = bgr.data_bytes().ok()?;
    Some(SkillCdCropData {
        bgr: bytes.to_vec(),
        width: r.width,
        height: r.height,
    })
}

pub fn extract_e_cooldown_crop_from_bgr(bgr: &Mat) -> Option<Mat> {
    let r = e_cooldown_roi_for_size(bgr.cols(), bgr.rows())?;
    Mat::roi(bgr, r).ok()?.try_clone().ok()
}

fn ocr_masked_cooldown(cv: &mut CvOcrServices, mask_gray: &Mat) -> Option<f64> {
    let mut mask_bgr = Mat::default();
    imgproc::cvt_color(
        mask_gray,
        &mut mask_bgr,
        imgproc::COLOR_GRAY2BGR,
        0,
        opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .ok()?;
    // 必须走 rec-only（`OcrWithoutDetector` 口径），DBNet 检测器无法在 41x18 二值小图上框出数字
    let ocr = cv.ocr_rec_only_mat(&mask_bgr).ok()?;
    let val = try_parse_double(&ocr.text)?;
    (val > 0.0 && val < 60.0).then(|| (val - PROBE_COMPENSATION_SECS).max(0.1))
}

pub fn ocr_e_cooldown_from_crop(cv: &mut CvOcrServices, crop: &Mat) -> Option<f64> {
    if crop.empty() || crop.cols() <= 0 || crop.rows() <= 0 {
        return None;
    }
    // 优先使用 HSV 白字阈值（H: 0..180 全部色相，低饱和度、高亮度），过滤技能底色干扰
    let mut hsv = Mat::default();
    if imgproc::cvt_color(
        crop,
        &mut hsv,
        imgproc::COLOR_BGR2HSV,
        0,
        opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .is_ok()
    {
        let mut hsv_mask = Mat::default();
        if in_range(
            &hsv,
            &Scalar::new(0.0, 0.0, 230.0, 0.0),
            &Scalar::new(180.0, 35.0, 255.0, 0.0),
            &mut hsv_mask,
        )
        .is_ok()
            && let Some(val) = ocr_masked_cooldown(cv, &hsv_mask)
        {
            return Some(val);
        }
    }

    // 回退 BGR 纯白字阈值（对应 C# `SkillCdTrigger` 的 `InRange(230..255)`）
    let mut bgr_mask = Mat::default();
    in_range(
        crop,
        &Scalar::all(225.0),
        &Scalar::all(255.0),
        &mut bgr_mask,
    )
    .ok()?;
    ocr_masked_cooldown(cv, &bgr_mask)
}

pub fn ocr_e_cooldown_from_bgr(cv: &mut CvOcrServices, bgr: &Mat) -> Option<f64> {
    let crop = extract_e_cooldown_crop_from_bgr(bgr)?;
    ocr_e_cooldown_from_crop(cv, &crop)
}

fn clear_overlay(board: &MaskDrawingBoard) {
    board.clear(&MaskGroup::feature(SKILL_CD_OVERLAY_KEY));
}

fn render_overlay(
    board: &MaskDrawingBoard,
    frame_size: (u32, u32),
    cfg: &bgi_control::SkillCdConfig,
    cds: &[f64; 4],
) {
    let (w, h) = frame_size;
    if w == 0 || h == 0 {
        return;
    }
    let factor = w as f32 / 1920.0;
    let font_size = (24.0 * factor * cfg.scale.clamp(0.4, 3.0)).max(11.0);
    let base_px = cfg.px.clamp(0.0, 1920.0) * factor;
    let base_py = cfg.py.clamp(0.0, 1080.0) * (h as f32 / 1080.0);
    let interval_y = cfg.gap.clamp(0.0, 200.0) * (h as f32 / 1080.0);

    let mut shapes = Vec::with_capacity(4);
    for (i, &cd) in cds.iter().enumerate() {
        if cfg.hide_when_zero && cd <= 0.0 {
            continue;
        }
        let text = format!("{cd:.1}");
        let shown = text.parse::<f64>().unwrap_or(cd);
        let ready = shown.abs() < READY_THRESHOLD_SECS;
        let style = TextStyle {
            fg: Some(if ready { READY_FG } else { NORMAL_FG }),
            font_size_px: Some(font_size),
            bg: Some(BADGE_BG),
            numeric: true,
        };
        shapes.push(MaskShape::Text {
            text,
            origin: Pt::new(base_px, base_py + interval_y * i as f32),
            style: Some(style),
        });
    }

    let group = MaskGroup::feature(SKILL_CD_OVERLAY_KEY)
        .with_z_index(crate::overlay_features::Z_SKILL_CD);
    if shapes.is_empty() {
        board.clear(&group);
    } else {
        board.set(group, shapes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::{SkillCdConfig, create_control_bus};
    use bgi_cv::teyvat_minimap::FineGrayMode;

    #[test]
    fn custom_cd_rules_parse_overrides_and_bare_names() {
        let map = parse_custom_cd_rules("钟离:12, 纳西妲：5.5; 班尼特");
        assert_eq!(map.get("钟离").copied().flatten(), Some(12.0));
        assert_eq!(map.get("纳西妲").copied().flatten(), Some(5.5));
        assert_eq!(map.get("班尼特").copied(), Some(None));
        assert_eq!(lookup_custom_or_default_cd("钟离", "钟离:12"), Some(12.0));
    }

    #[test]
    fn raw_key_switch_captures_pre_switch_crop_and_avoids_cross_slot_fallback() {
        let mut state = SkillCdTriggerState::default();
        let cfg = SkillCdConfig {
            enabled: true,
            ..SkillCdConfig::default()
        };
        state.apply_team_sync(
            [
                "钟离".to_string(),
                "纳西妲".to_string(),
                "班尼特".to_string(),
                "行秋".to_string(),
            ],
            Some(0),
            true,
        );
        // 模拟捕获两帧 tiny crop（标记首字节区分 prev/last）
        state.push_frame_crop(Some(SkillCdCropData {
            bgr: vec![11; 41 * 18 * 3],
            width: 41,
            height: 18,
        }));
        state.push_frame_crop(Some(SkillCdCropData {
            bgr: vec![22; 41 * 18 * 3],
            width: 41,
            height: 18,
        }));

        // 快速按下并松开 E，再快速按下并松开 2
        state.on_raw_key(0x45, true, true, false, true, true, &cfg);
        state.on_raw_key(0x45, false, true, false, true, true, &cfg);
        state.on_raw_key(0x32, true, true, false, true, true, &cfg);
        state.on_raw_key(0x32, false, true, false, true, true, &cfg);

        assert_eq!(state.active_slot(), Some(1));
        let probe = state.take_pending_probe().expect("switch probe queued");
        assert_eq!(probe.slot, 0);
        assert_eq!(probe.source, SkillCdProbeSource::Switch);
        // 优先取 _penultimate (prev_e_crop)
        assert_eq!(probe.pre_switch_e_crop.as_ref().unwrap().bgr[0], 11);

        // OCR 未读到数字时，因刚在 slot 0 按过 E，兜底应用钟离默认 CD (skill_cd = 4.0)
        state.apply_cd_probe(probe.slot, None, None, "");
        assert!((state.cds()[0] - 4.0).abs() < 0.01, "got {}", state.cds()[0]);

        // 再切到 slot 3（未在 slot 1 按 E）-> OCR 为 None 时绝不误给纳西妲加满 CD
        state.on_raw_key(0x33, true, true, false, true, true, &cfg);
        let probe2 = state.take_pending_probe().expect("second switch probe");
        assert_eq!(probe2.slot, 1);
        state.apply_cd_probe(probe2.slot, None, None, "");
        assert_eq!(state.cds()[1], 0.0);
    }

    #[test]
    fn rec_only_reads_white_cooldown_digits_on_tiny_crop() {
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets");
        if !assets.join("Model").join("PaddleOCR").exists() {
            return;
        }
        let (_, _, core) = create_control_bus(bgi_control::UiSnapshot::default());
        let mut cv = CvOcrServices::new(assets, core.log_publisher(), FineGrayMode::LazyLru);
        // 模拟带青绿色底纹、41x18 的白色冷却数字 "12.5"
        let mut crop = Mat::new_rows_cols_with_default(
            18,
            41,
            CV_8UC3,
            Scalar::new(90.0, 120.0, 40.0, 0.0),
        )
        .unwrap();
        imgproc::put_text(
            &mut crop,
            "12.5",
            opencv::core::Point::new(2, 14),
            imgproc::FONT_HERSHEY_SIMPLEX,
            0.48,
            Scalar::all(255.0),
            1,
            imgproc::LINE_AA,
            false,
        )
        .unwrap();

        let parsed = ocr_e_cooldown_from_crop(&mut cv, &crop);
        assert!(
            parsed.is_some_and(|v| (v - 12.35).abs() < 0.6),
            "expected ~12.35 from rec-only e_cooldown crop, got {parsed:?}"
        );
    }
}
