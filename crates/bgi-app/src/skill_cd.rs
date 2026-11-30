//! 后台角色技能 CD 悬浮提示（对应 C# `GameTask/SkillCd/SkillCdTrigger.cs` + `SkillCdOverlayRenderer.cs`）。
//!
//! - 仅在游戏大世界/秘境中且前台激活时计时并渲染；离开场景 0.8s 防抖后清空文字但保留计时；
//! - 监听数字键 `1..4` 切人及 `E` 战技按下事件，由视觉线程触发切出位 E CD OCR（白字掩码）或兜底角色默认 CD；
//! - 使用 `MaskKind::Feature` 组名 `"SkillCdText"` 写入 `global_mask_board()`，不受“显示识别框”开关限制。

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bgi_cv::combat_templates::{asset_scale, combat_rois};
use bgi_mask::{MaskDrawingBoard, MaskGroup, MaskShape, MaskSink, Pt, Rgba, TextStyle};
use bgi_task::fight::avatar::CombatAvatarTable;
use opencv::core::{Mat, MatTraitConst, Scalar, in_range};
use opencv::imgproc;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::combat_vision::global_mask_board;
use crate::cv_service::CvOcrServices;

pub const SKILL_CD_OVERLAY_KEY: &str = "SkillCdText";

const READY_THRESHOLD_SECS: f64 = 0.8;
const READY_FG: Rgba = Rgba::new(93, 204, 23, 255);
const NORMAL_FG: Rgba = Rgba::new(218, 74, 35, 255);
const BADGE_BG: Rgba = Rgba::new(255, 255, 255, 235);

pub(crate) struct SkillCdTriggerState {
    cds: [f64; 4],
    prev_keys: [bool; 4],
    prev_e: bool,
    last_e_press: Option<Instant>,
    last_tick: Instant,
    was_in_context: bool,
    context_leave_at: Option<Instant>,
    active_slot: Option<usize>,
    last_team_sync_at: Option<Instant>,
    team_names: [String; 4],
}

impl Default for SkillCdTriggerState {
    fn default() -> Self {
        Self {
            cds: [0.0; 4],
            prev_keys: [false; 4],
            prev_e: false,
            last_e_press: None,
            last_tick: Instant::now(),
            was_in_context: false,
            context_leave_at: None,
            active_slot: Some(0),
            last_team_sync_at: None,
            team_names: Default::default(),
        }
    }
}

impl SkillCdTriggerState {
    pub fn advance_and_poll_input(
        &mut self,
        enabled: bool,
        suspended: bool,
        in_gameplay: bool,
        foreground: bool,
        frame_size: (u32, u32),
        cfg: &bgi_control::SkillCdConfig,
    ) -> Option<usize> {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;

        if !enabled || suspended {
            if self.was_in_context {
                self.was_in_context = false;
                clear_overlay(&global_mask_board());
            }
            return None;
        }

        if (0.0..5.0).contains(&dt) {
            for cd in &mut self.cds {
                if *cd > 0.0 {
                    *cd = (*cd - dt).max(0.0);
                }
            }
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
                self.was_in_context = false;
                clear_overlay(&global_mask_board());
                false
            }
        } else {
            false
        };

        if !visible_context {
            return None;
        }

        let mut triggered_slot: Option<usize> = None;
        if foreground {
            let e_down = unsafe { GetAsyncKeyState(0x45) } < 0; // VK_E
            if e_down && !self.prev_e {
                self.last_e_press = Some(now);
                if cfg.trigger_on_skill_use {
                    triggered_slot = self.active_slot;
                }
            }
            self.prev_e = e_down;

            for i in 0..4 {
                let down = unsafe { GetAsyncKeyState(0x31 + i as i32) } < 0;
                if down && !self.prev_keys[i] {
                    if let Some(prev_slot) = self.active_slot
                        && prev_slot != i
                    {
                        triggered_slot = Some(prev_slot);
                    }
                    self.active_slot = Some(i);
                }
                self.prev_keys[i] = down;
            }
        }

        render_overlay(&global_mask_board(), frame_size, cfg, &self.cds);
        triggered_slot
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
        // 刚刚按过 E 且 OCR 未识别到数字时，尝试按自定义规则或角色表兜底 CD
        if self
            .last_e_press
            .is_some_and(|t| t.elapsed() <= Duration::from_secs_f64(1.3))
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

pub fn ocr_e_cooldown_from_bgr(cv: &mut CvOcrServices, bgr: &Mat) -> Option<f64> {
    let w = bgr.cols();
    let h = bgr.rows();
    if w <= 0 || h <= 0 {
        return None;
    }
    let scale = asset_scale(w, h);
    let rois = combat_rois(w, h, scale).ok()?;
    let r = rois.e_cooldown;
    if r.x < 0 || r.y < 0 || r.width <= 0 || r.height <= 0 || r.x + r.width > w || r.y + r.height > h {
        return None;
    }
    let crop = Mat::roi(bgr, r).ok()?;
    let mut white_mask = Mat::default();
    in_range(
        &crop,
        &Scalar::all(225.0),
        &Scalar::all(255.0),
        &mut white_mask,
    )
    .ok()?;
    let mut mask_bgr = Mat::default();
    imgproc::cvt_color(
        &white_mask,
        &mut mask_bgr,
        imgproc::COLOR_GRAY2BGR,
        0,
        opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .ok()?;
    let ocr = cv.ocr_script_mat(&mask_bgr, None).ok()?;
    let token: String = ocr
        .text
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let val = token.parse::<f64>().ok()?;
    if val > 0.0 && val < 60.0 {
        Some((val - 0.15).max(0.1))
    } else {
        None
    }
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

    let group = MaskGroup::feature(SKILL_CD_OVERLAY_KEY);
    if shapes.is_empty() {
        board.clear(&group);
    } else {
        board.set(group, shapes);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_cd_rules_parse_overrides_and_bare_names() {
        let map = parse_custom_cd_rules("钟离:12, 纳西妲：5.5; 班尼特");
        assert_eq!(map.get("钟离").copied().flatten(), Some(12.0));
        assert_eq!(map.get("纳西妲").copied().flatten(), Some(5.5));
        assert_eq!(map.get("班尼特").copied(), Some(None));
        assert_eq!(lookup_custom_or_default_cd("钟离", "钟离:12"), Some(12.0));
    }
}
