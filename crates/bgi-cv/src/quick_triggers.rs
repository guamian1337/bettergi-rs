use opencv::core::{self, Mat, MatTrait, MatTraitConst, Rect, Scalar, Size};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, IMREAD_UNCHANGED};
use opencv::imgproc::{self, INTER_AREA, INTER_CUBIC, INTER_NEAREST, THRESH_BINARY, TM_CCOEFF_NORMED};

use crate::CvError;
use crate::ui_templates::{clamp_roi, decode_png, match_scaled_template, roi_to_gray};

const ICON_OPTION_PNG: &[u8] = include_bytes!("../assets/ui/icon_option.png");
const ICON_EXCLAMATION_PNG: &[u8] = include_bytes!("../assets/ui/icon_exclamation.png");

const GO_TELEPORT_PNG: &[u8] = include_bytes!("../assets/ui/GoTeleport.png");
const MAP_SETTINGS_PNG: &[u8] = include_bytes!("../assets/ui/MapSettingsButton.png");
const MAP_CLOSE_PNG: &[u8] = include_bytes!("../assets/ui/MapCloseButton.png");
const MAP_CHOOSE_PNG: &[u8] = include_bytes!("../assets/ui/MapChoose.png");
const TELEPORT_WAYPOINT_PNG: &[u8] = include_bytes!("../assets/ui/TeleportWaypoint.png");
const STATUE_OF_SEVEN_PNG: &[u8] = include_bytes!("../assets/ui/StatueOfTheSeven.png");
const DOMAIN_PNG: &[u8] = include_bytes!("../assets/ui/Domain.png");
const DOMAIN2_PNG: &[u8] = include_bytes!("../assets/ui/Domain2.png");
const OBSIDIAN_TOTEM_PNG: &[u8] = include_bytes!("../assets/ui/ObsidianTotemPole.png");
const PORTABLE_WAYPOINT_PNG: &[u8] = include_bytes!("../assets/ui/PortableWaypoint.png");
const MANSION_PNG: &[u8] = include_bytes!("../assets/ui/Mansion.png");
const SUBSPACE_WAYPOINT_PNG: &[u8] = include_bytes!("../assets/ui/SubSpaceWaypoint.png");
const NODKRAI_MEETING_PNG: &[u8] = include_bytes!("../assets/ui/NodKraiMeetingPoint.png");
const TABLET_OF_TONA_PNG: &[u8] = include_bytes!("../assets/ui/TabletOfTona.png");
const MOON_TOWER_PNG: &[u8] = include_bytes!("../assets/ui/MarkTransPointMoonTower.png");
const SNEZHNAYA_MEETING_PNG: &[u8] = include_bytes!("../assets/ui/SnezhnayaMeetingPoint.png");
const STYGIAN_ONSLAUGHT_PNG: &[u8] = include_bytes!("../assets/ui/StygianOnslaught.png");
const CATS_TAIL_PNG: &[u8] = include_bytes!("../assets/ui/TheCatsTail.png");
const TRAIN_PNG: &[u8] = include_bytes!("../assets/ui/Train.png");

const OPTION_THRESHOLD: f64 = 0.80;
const TELEPORT_BUTTON_THRESHOLD: f64 = 0.76;
const TELEPORT_CORE_THRESHOLD: f64 = 0.80;
/// `TpTask` 快速确认传送专用阈值：高于自定义标记空心圆环（实测 full=0.54, core=0.51），
/// 低于传送面板图标（实测 full=0.97, core=0.99）。
const TELEPORT_CONFIRM_BUTTON_THRESHOLD: f64 = 0.82;
const TELEPORT_CONFIRM_CORE_THRESHOLD: f64 = 0.84;
const MAP_SETTINGS_THRESHOLD: f64 = 0.74;
const MAP_CHROME_THRESHOLD: f64 = 0.78;
const MAP_SNAP_ICON_THRESHOLD: f64 = 0.72;

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct BigMapIconSnapResult {
    /// 吸附到的最近可点击传送图标像素中心（未在误差窗内命中时为 `None`）。
    pub snapped_center: Option<(i32, i32)>,
    /// 目标周围半径内（1080p 约 36px）去重后的可点击图标总数；`>= 2` 表示拥挤/可能重叠。
    pub nearby_icon_count: usize,
    /// 拥挤时目标最近图标与其余相邻图标之间的最小 1080p 归一化屏距（用于一步缩放到位）。
    pub min_icon_dist_1080: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DialogueOptionRow {
    pub click_x: i32,
    pub click_y: i32,
    pub ocr_x: i32,
    pub ocr_y: i32,
    pub ocr_w: i32,
    pub ocr_h: i32,
}

pub struct AutoSkipTemplateMatcher {
    icon_option_gray: Mat,
    icon_exclamation_gray: Mat,
}

impl AutoSkipTemplateMatcher {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            icon_option_gray: decode_png(ICON_OPTION_PNG, IMREAD_GRAYSCALE)?,
            icon_exclamation_gray: decode_png(ICON_EXCLAMATION_PNG, IMREAD_GRAYSCALE)?,
        })
    }

    /// 零拷贝视图入口：检测对话感叹号按钮位置。
    pub fn detect_exclamation_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<Option<(i32, i32)>, CvError> {
        crate::with_mat_view(full, |m| self.detect_exclamation(m))
    }

    /// 零拷贝视图入口：返回按屏幕从上到下排序的对话气泡选项行。
    pub fn detect_option_rows_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<Vec<DialogueOptionRow>, CvError> {
        crate::with_mat_view(full, |m| self.detect_option_rows(m))
    }

    /// 零拷贝视图入口：检查对话后屏幕中段黑屏比例是否落入可点击过场区间。
    pub fn black_screen_click_target_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<Option<(i32, i32)>, CvError> {
        crate::with_mat_view(full, |m| self.black_screen_click_target(m))
    }

    pub(crate) fn detect_exclamation(&self, full_bgr: &Mat) -> Result<Option<(i32, i32)>, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 320 || ch < 240 {
            return Ok(None);
        }
        let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
        let Some(roi) = clamp_roi(cw / 2, ch / 12, cw / 3, ch - ch / 12 - 10, cw, ch) else {
            return Ok(None);
        };
        let mut gray = Mat::default();
        imgproc::cvt_color(
            &Mat::roi(full_bgr, roi)?,
            &mut gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        Ok(
            match_scaled_template(
                &gray,
                &self.icon_exclamation_gray,
                roi,
                scale,
                OPTION_THRESHOLD,
            )?
            .map(|(x, y, _)| (x, y)),
        )
    }

    /// 返回按屏幕从上到下排序的对话气泡选项行。
    pub(crate) fn detect_option_rows(&self, full_bgr: &Mat) -> Result<Vec<DialogueOptionRow>, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 320 || ch < 240 {
            return Ok(Vec::new());
        }
        let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
        let Some(roi) = clamp_roi(cw / 2, ch / 12, cw / 3, ch - ch / 12 - 10, cw, ch) else {
            return Ok(Vec::new());
        };
        let mut gray = Mat::default();
        imgproc::cvt_color(
            &Mat::roi(full_bgr, roi)?,
            &mut gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let (hits, tw, th) =
            match_scaled_multi(&gray, &self.icon_option_gray, roi, scale, OPTION_THRESHOLD, 8)?;
        let mut rows: Vec<DialogueOptionRow> = hits
            .into_iter()
            .map(|(x, y, _)| {
                let ocr_x = (x + tw + (8.0 * scale).round() as i32).clamp(0, cw.saturating_sub(1));
                let ocr_y = (y - (8.0 * scale).round() as i32).clamp(0, ch.saturating_sub(1));
                let ocr_w = ((500.0 * scale).round() as i32).min(cw - ocr_x).max(1);
                let ocr_h = (th + (16.0 * scale).round() as i32)
                    .min(ch - ocr_y)
                    .max(1);
                DialogueOptionRow {
                    click_x: (x + tw + (90.0 * scale).round() as i32).clamp(0, cw - 1),
                    click_y: (y + th / 2).clamp(0, ch - 1),
                    ocr_x,
                    ocr_y,
                    ocr_w,
                    ocr_h,
                }
            })
            .collect();
        rows.sort_by_key(|row| row.click_y);
        Ok(rows)
    }

    /// 检查对话后屏幕中段黑屏比例是否落入可点击过场的区间 `[0.50, 0.99)`。
    pub(crate) fn black_screen_click_target(&self, full_bgr: &Mat) -> Result<Option<(i32, i32)>, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 320 || ch < 240 {
            return Ok(None);
        }
        let Some(roi) = clamp_roi(0, ch / 3, cw, ch / 3, cw, ch) else {
            return Ok(None);
        };
        let mut gray = Mat::default();
        imgproc::cvt_color(
            &Mat::roi(full_bgr, roi)?,
            &mut gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let mut black_mask = Mat::default();
        core::in_range(
            &gray,
            &Scalar::all(0.0),
            &Scalar::all(2.0),
            &mut black_mask,
        )?;
        let total = (gray.rows() * gray.cols()) as f64;
        if total <= 0.0 {
            return Ok(None);
        }
        let ratio = core::count_non_zero(&black_mask)? as f64 / total;
        if (0.50..0.99).contains(&ratio) {
            Ok(Some((cw / 2, ch / 2)))
        } else {
            Ok(None)
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QuickTeleportProbe {
    pub in_big_map: bool,
    pub teleport_button: Option<(i32, i32)>,
    pub has_map_close: bool,
    pub has_map_choose: bool,
    pub top_candidate: Option<(i32, i32)>,
    pub candidate_label: Option<&'static str>,
}

pub struct QuickTeleportMatcher {
    go_teleport_gray: Mat,
    /// Inner core (`x: 7..34, y: 7..35`) inside the dark circular icon, immune to dark vs cream button background corners.
    go_teleport_core_gray: Mat,
    map_settings_gray: Mat,
    map_close_gray: Mat,
    map_choose_gray: Mat,
    candidate_icons: Vec<(&'static str, Mat, f64)>,
    /// BGR + 二值 alpha 掩膜，用于点击前局部 ROI（`±60px`）图标质心吸附与拥挤检测。
    map_snap_icons: Vec<(Mat, Mat)>,
}

impl QuickTeleportMatcher {
    pub fn new() -> Result<Self, CvError> {
        let go_teleport_gray = decode_png(GO_TELEPORT_PNG, IMREAD_GRAYSCALE)?;
        let go_teleport_core_gray =
            Mat::roi(&go_teleport_gray, Rect::new(7, 7, 27, 28))?.try_clone()?;
        Ok(Self {
            go_teleport_gray,
            go_teleport_core_gray,
            map_settings_gray: decode_png(MAP_SETTINGS_PNG, IMREAD_GRAYSCALE)?,
            map_close_gray: decode_png(MAP_CLOSE_PNG, IMREAD_GRAYSCALE)?,
            map_choose_gray: decode_png(MAP_CHOOSE_PNG, IMREAD_GRAYSCALE)?,
            candidate_icons: vec![
                (
                    "TeleportWaypoint",
                    decode_png(TELEPORT_WAYPOINT_PNG, IMREAD_GRAYSCALE)?,
                    0.72,
                ),
                (
                    "StatueOfTheSeven",
                    decode_png(STATUE_OF_SEVEN_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                ("Domain", decode_png(DOMAIN_PNG, IMREAD_GRAYSCALE)?, 0.80),
                ("Domain2", decode_png(DOMAIN2_PNG, IMREAD_GRAYSCALE)?, 0.80),
                (
                    "ObsidianTotemPole",
                    decode_png(OBSIDIAN_TOTEM_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "PortableWaypoint",
                    decode_png(PORTABLE_WAYPOINT_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                ("Mansion", decode_png(MANSION_PNG, IMREAD_GRAYSCALE)?, 0.80),
                (
                    "SubSpaceWaypoint",
                    decode_png(SUBSPACE_WAYPOINT_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "NodKraiMeetingPoint",
                    decode_png(NODKRAI_MEETING_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "TabletOfTona",
                    decode_png(TABLET_OF_TONA_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "MarkTransPointMoonTower",
                    decode_png(MOON_TOWER_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "SnezhnayaMeetingPoint",
                    decode_png(SNEZHNAYA_MEETING_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "StygianOnslaught",
                    decode_png(STYGIAN_ONSLAUGHT_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                (
                    "TheCatsTail",
                    decode_png(CATS_TAIL_PNG, IMREAD_GRAYSCALE)?,
                    0.80,
                ),
                ("Train", decode_png(TRAIN_PNG, IMREAD_GRAYSCALE)?, 0.80),
            ],
            map_snap_icons: vec![
                decode_bgra_template_and_mask(TELEPORT_WAYPOINT_PNG)?,
                decode_bgra_template_and_mask(STATUE_OF_SEVEN_PNG)?,
                decode_bgra_template_and_mask(DOMAIN_PNG)?,
            ],
        })
    }

    /// 零拷贝视图入口：探测快速传送相关按钮。
    pub fn detect_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<QuickTeleportProbe, CvError> {
        crate::with_mat_view(full, |m| self.detect(m))
    }

    /// 零拷贝视图入口：仅检测右下角传送按钮图标（`GoTeleport.png`），
    /// 无需 OCR、跨多语言通用且耗时 < 0.1ms，用于 `TpTask` 点击锚点后的快速确认轮询。
    pub fn detect_teleport_confirm_button_view(
        &self,
        full: crate::ImageView<'_>,
    ) -> Result<Option<(i32, i32)>, CvError> {
        crate::with_mat_view(full, |m| self.detect_teleport_confirm_button(m))
    }

    /// 零拷贝视图入口：在投影点 `(cx, cy)` 附近小窗口内用内置图标模板做吸附与拥挤检测（<0.5ms）。
    pub fn snap_bigmap_teleport_icon_view(
        &self,
        full: crate::ImageView<'_>,
        cx: f32,
        cy: f32,
    ) -> Result<BigMapIconSnapResult, CvError> {
        crate::with_mat_view(full, |m| self.snap_bigmap_teleport_icon(m, cx, cy))
    }

    /// 宽窗吸附入口：仅用于 SIFT 失配后的相似变换直点兜底（zoom 放大 5~6x 时误差可达 ±45px）。
    pub fn snap_bigmap_teleport_icon_wide_view(
        &self,
        full: crate::ImageView<'_>,
        cx: f32,
        cy: f32,
    ) -> Result<BigMapIconSnapResult, CvError> {
        crate::with_mat_view(full, |m| self.snap_bigmap_teleport_icon_ex(m, cx, cy, 72.0, 56.0))
    }

    pub(crate) fn snap_bigmap_teleport_icon(
        &self,
        full_bgr: &Mat,
        cx: f32,
        cy: f32,
    ) -> Result<BigMapIconSnapResult, CvError> {
        self.snap_bigmap_teleport_icon_ex(full_bgr, cx, cy, 60.0, 24.0)
    }

    fn snap_bigmap_teleport_icon_ex(
        &self,
        full_bgr: &Mat,
        cx: f32,
        cy: f32,
        roi_rad_1080: f64,
        snap_rad_1080: f64,
    ) -> Result<BigMapIconSnapResult, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 640 || ch < 360 || !cx.is_finite() || !cy.is_finite() {
            return Ok(BigMapIconSnapResult::default());
        }
        let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
        let rad = (roi_rad_1080 * scale).round() as i32;
        let x0 = (cx.round() as i32 - rad).max(0);
        let y0 = (cy.round() as i32 - rad).max(0);
        let x1 = (cx.round() as i32 + rad).min(cw);
        let y1 = (cy.round() as i32 + rad).min(ch);
        if x1 - x0 < 16 || y1 - y0 < 16 {
            return Ok(BigMapIconSnapResult::default());
        }
        let roi = Rect::new(x0, y0, x1 - x0, y1 - y0);
        let roi_mat = Mat::roi(full_bgr, roi)?;
        let mut cands: Vec<(f64, f64, f64)> = Vec::new();
        let mut scaled_bgr = Mat::default();
        let mut scaled_mask = Mat::default();
        let mut res = Mat::default();

        for (tpl_bgr, tpl_mask) in &self.map_snap_icons {
            let (t_bgr, t_mask) = if (scale - 1.0).abs() > 0.02 {
                let tw = ((tpl_bgr.cols() as f64) * scale).round().max(4.0) as i32;
                let th = ((tpl_bgr.rows() as f64) * scale).round().max(4.0) as i32;
                let interp = if scale < 1.0 { INTER_AREA } else { INTER_CUBIC };
                imgproc::resize(tpl_bgr, &mut scaled_bgr, Size::new(tw, th), 0.0, 0.0, interp)?;
                imgproc::resize(
                    tpl_mask,
                    &mut scaled_mask,
                    Size::new(tw, th),
                    0.0,
                    0.0,
                    INTER_NEAREST,
                )?;
                (&scaled_bgr, &scaled_mask)
            } else {
                (tpl_bgr, tpl_mask)
            };
            if roi_mat.cols() < t_bgr.cols() || roi_mat.rows() < t_bgr.rows() {
                continue;
            }
            imgproc::match_template(
                &roi_mat,
                t_bgr,
                &mut res,
                TM_CCOEFF_NORMED,
                t_mask,
            )?;
            let rw = res.cols();
            let rh = res.rows();
            let tw_half = t_bgr.cols() as f64 * 0.5;
            let th_half = t_bgr.rows() as f64 * 0.5;
            for r in 0..rh {
                for c in 0..rw {
                    let v = f64::from(*res.at_2d::<f32>(r, c)?);
                    if v.is_finite() && v >= MAP_SNAP_ICON_THRESHOLD {
                        cands.push((v, x0 as f64 + c as f64 + tw_half, y0 as f64 + r as f64 + th_half));
                    }
                }
            }
        }
        if cands.is_empty() {
            return Ok(BigMapIconSnapResult::default());
        }
        cands.sort_by(|a, b| b.0.total_cmp(&a.0));
        let nms_r2 = (18.0 * scale) * (18.0 * scale);
        let mut kept: Vec<(f64, f64)> = Vec::new();
        for (_, ix, iy) in cands {
            if kept
                .iter()
                .all(|&(kx, ky)| (ix - kx) * (ix - kx) + (iy - ky) * (iy - ky) > nms_r2)
            {
                kept.push((ix, iy));
            }
        }
        let cx_f = cx as f64;
        let cy_f = cy as f64;
        let snap_r = snap_rad_1080 * scale;
        let crowd_r = 36.0 * scale;
        let mut best: Option<(f64, i32, i32)> = None;
        let mut nearby: Vec<(f64, f64)> = Vec::new();
        for (ix, iy) in kept {
            let d = (ix - cx_f).hypot(iy - cy_f);
            if d <= crowd_r {
                nearby.push((ix, iy));
            }
            if d <= snap_r && best.is_none_or(|(bd, _, _)| d < bd) {
                best = Some((d, ix.round() as i32, iy.round() as i32));
            }
        }
        let nearby_icon_count = nearby.len();
        let min_icon_dist_1080 = if nearby_icon_count >= 2 && scale > 1e-6 {
            let (ax, ay) = match best {
                Some((_, sx, sy)) => (sx as f64, sy as f64),
                None => nearby
                    .iter()
                    .copied()
                    .min_by(|a, b| {
                        (a.0 - cx_f)
                            .hypot(a.1 - cy_f)
                            .total_cmp(&(b.0 - cx_f).hypot(b.1 - cy_f))
                    })
                    .unwrap_or((cx_f, cy_f)),
            };
            // Exclude the anchor icon itself (rounded `sx, sy` can differ from `ix, iy` by <= 0.71px).
            let self_eps = (4.0 * scale).max(2.0);
            let min_d = nearby
                .iter()
                .map(|&(ix, iy)| (ix - ax).hypot(iy - ay))
                .filter(|&d| d > self_eps)
                .fold(f64::INFINITY, f64::min);
            min_d.is_finite().then_some((min_d / scale) as f32)
        } else {
            None
        };
        Ok(BigMapIconSnapResult {
            snapped_center: best.map(|(_, x, y)| (x, y)),
            nearby_icon_count,
            min_icon_dist_1080,
        })
    }

    pub(crate) fn detect_teleport_confirm_button(
        &self,
        full_bgr: &Mat,
    ) -> Result<Option<(i32, i32)>, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 640 || ch < 360 {
            return Ok(None);
        }
        let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
        Ok(self.match_teleport_button_in_bottom_right(
            full_bgr,
            cw,
            ch,
            scale,
            TELEPORT_CONFIRM_BUTTON_THRESHOLD,
            TELEPORT_CONFIRM_CORE_THRESHOLD,
        ))
    }

    fn match_teleport_button_in_bottom_right(
        &self,
        full_bgr: &Mat,
        cw: i32,
        ch: i32,
        scale: f64,
        full_threshold: f64,
        core_threshold: f64,
    ) -> Option<(i32, i32)> {
        let log_cv_err = |stage: &'static str, err: CvError| {
            tracing::debug!(target: "bgi::vision", stage, error = %err, "QuickTeleportMatcher OpenCV call failed");
        };
        let roi = clamp_roi(
            (1430.0 * scale).round() as i32,
            ch - (125.0 * scale).round() as i32,
            ((cw as f64) - 1600.0 * scale).max(200.0 * scale).round() as i32,
            (125.0 * scale).round() as i32,
            cw,
            ch,
        )?;
        let sub = roi_to_gray(full_bgr, roi)
            .map_err(|e| log_cv_err("go_teleport.gray", e))
            .ok()?;
        if let Some((x, y, _)) =
            match_scaled_template(&sub, &self.go_teleport_gray, roi, scale, full_threshold)
                .map_err(|e| log_cv_err("go_teleport.match", e))
                .ok()?
        {
            return Some((x, y));
        }
        let (cx, cy, _) = match_scaled_template(
            &sub,
            &self.go_teleport_core_gray,
            roi,
            scale,
            core_threshold,
        )
        .map_err(|e| log_cv_err("go_teleport_core.match", e))
        .ok()??;
        let half_w = (14.0 * scale).round() as i32;
        let half_h = (14.0 * scale).round() as i32;
        let patch_roi = clamp_roi(cx - half_w, cy - half_h, half_w * 2, half_h * 2, cw, ch)?;
        region_has_yellow_teleport_pin(full_bgr, patch_roi).then_some((cx, cy))
    }

    pub(crate) fn detect(&self, full_bgr: &Mat) -> Result<QuickTeleportProbe, CvError> {
        let cw = full_bgr.cols();
        let ch = full_bgr.rows();
        if cw < 640 || ch < 360 {
            return Ok(QuickTeleportProbe::default());
        }
        let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);

        let log_cv_err = |stage: &'static str, err: CvError| {
            tracing::debug!(target: "bgi::vision", stage, error = %err, "QuickTeleportMatcher OpenCV call failed");
        };

        // 先确认在大地图界面（左下角设置按钮），避免在主界面/菜单/加载动画误触。
        let in_big_map = clamp_roi(
            (10.0 * scale).round() as i32,
            ch - (110.0 * scale).round() as i32,
            (95.0 * scale).round() as i32,
            (100.0 * scale).round() as i32,
            cw,
            ch,
        )
        .and_then(|roi| {
            let sub = roi_to_gray(full_bgr, roi)
                .map_err(|e| log_cv_err("map_settings.gray", e))
                .ok()?;
            match_scaled_template(
                &sub,
                &self.map_settings_gray,
                roi,
                scale,
                MAP_SETTINGS_THRESHOLD,
            )
            .map_err(|e| log_cv_err("map_settings.match", e))
            .ok()?
        })
        .is_some();

        if !in_big_map {
            return Ok(QuickTeleportProbe::default());
        }

        let teleport_button = self.match_teleport_button_in_bottom_right(
            full_bgr,
            cw,
            ch,
            scale,
            TELEPORT_BUTTON_THRESHOLD,
            TELEPORT_CORE_THRESHOLD,
        );

        if teleport_button.is_some() {
            return Ok(QuickTeleportProbe {
                in_big_map: true,
                teleport_button,
                has_map_close: false,
                has_map_choose: false,
                top_candidate: None,
                candidate_label: None,
            });
        }

        let has_map_close = clamp_roi(
            cw - (125.0 * scale).round() as i32,
            (10.0 * scale).round() as i32,
            (115.0 * scale).round() as i32,
            (80.0 * scale).round() as i32,
            cw,
            ch,
        )
        .and_then(|roi| {
            let sub = roi_to_gray(full_bgr, roi)
                .map_err(|e| log_cv_err("map_close.gray", e))
                .ok()?;
            match_scaled_template(&sub, &self.map_close_gray, roi, scale, MAP_CHROME_THRESHOLD)
                .map_err(|e| log_cv_err("map_close.match", e))
                .ok()?
        })
        .is_some();
        if has_map_close {
            return Ok(QuickTeleportProbe {
                in_big_map: true,
                has_map_close: true,
                ..Default::default()
            });
        }

        let has_map_choose = clamp_roi(
            cw - (490.0 * scale).round() as i32,
            0,
            (120.0 * scale).round() as i32,
            (75.0 * scale).round() as i32,
            cw,
            ch,
        )
        .and_then(|roi| {
            let sub = roi_to_gray(full_bgr, roi)
                .map_err(|e| log_cv_err("map_choose.gray", e))
                .ok()?;
            match_scaled_template(&sub, &self.map_choose_gray, roi, scale, MAP_CHROME_THRESHOLD)
                .map_err(|e| log_cv_err("map_choose.match", e))
                .ok()?
        })
        .is_some();
        if has_map_choose {
            return Ok(QuickTeleportProbe {
                in_big_map: true,
                has_map_choose: true,
                ..Default::default()
            });
        }

        let Some(cand_roi) = clamp_roi(
            (1270.0 * scale).round() as i32,
            (100.0 * scale).round() as i32,
            (50.0 * scale).round() as i32,
            ch - (200.0 * scale).round() as i32,
            cw,
            ch,
        ) else {
            return Ok(QuickTeleportProbe {
                in_big_map: true,
                ..Default::default()
            });
        };
        let sub = roi_to_gray(full_bgr, cand_roi)?;
        let mut candidates: Vec<(i32, i32, i32, &'static str)> = Vec::new();
        for (name, tpl, thresh) in &self.candidate_icons {
            let (hits, tw, th) = match_scaled_multi(&sub, tpl, cand_roi, scale, *thresh, 4)?;
            for (x, y, _) in hits {
                // 对照 C# QuickTeleportTrigger：图标右侧必须存在白色选项文本，避免误点地图底图上的图标。
                let label_roi = clamp_roi(
                    x + tw,
                    y - (6.0 * scale).round() as i32,
                    (190.0 * scale).round() as i32,
                    th + (12.0 * scale).round() as i32,
                    cw,
                    ch,
                );
                let has_white_label = label_roi
                    .is_some_and(|lr| region_has_white_candidate_text(full_bgr, lr));
                if !has_white_label {
                    continue;
                }
                let click_x = (x + tw + (95.0 * scale).round() as i32).clamp(0, cw - 1);
                let click_y = (y + th / 2).clamp(0, ch - 1);
                candidates.push((click_y, click_x, y, *name));
            }
        }
        candidates.sort_by_key(|c| c.0);
        let top = candidates.first().map(|c| ((c.1, c.0), c.3));

        Ok(QuickTeleportProbe {
            in_big_map: true,
            teleport_button: None,
            has_map_close: false,
            has_map_choose: false,
            top_candidate: top.map(|(pt, _)| pt),
            candidate_label: top.map(|(_, name)| name),
        })
    }
}

fn region_has_white_candidate_text(full_bgr: &Mat, roi: Rect) -> bool {
    let Ok(view) = Mat::roi(full_bgr, roi) else {
        return false;
    };
    let mut white_count = 0usize;
    let rows = view.rows();
    let cols = view.cols();
    let total = (rows as usize).saturating_mul(cols as usize);
    if total == 0 {
        return false;
    }
    for r in 0..rows {
        for c in 0..cols {
            let Ok(px) = view.at_2d::<core::Vec3b>(r, c) else {
                continue;
            };
            let [b, g, r_ch] = px.0;
            let min_c = b.min(g).min(r_ch);
            let max_c = b.max(g).max(r_ch);
            if min_c >= 220 && (max_c - min_c) <= 25 {
                white_count += 1;
            }
        }
    }
    // 候选文字在深色列表卡片上形成亮白像素条（约 15 像素以上且不超过整块区域的 45%）。
    white_count >= 15 && (white_count * 100) <= total * 45
}

fn region_has_yellow_teleport_pin(full_bgr: &Mat, roi: Rect) -> bool {
    let Ok(view) = Mat::roi(full_bgr, roi) else {
        return false;
    };
    let mut yellow_count = 0usize;
    let rows = view.rows();
    let cols = view.cols();
    for r in 0..rows {
        for c in 0..cols {
            let Ok(px) = view.at_2d::<core::Vec3b>(r, c) else {
                continue;
            };
            let [b, g, r_ch] = px.0;
            if r_ch >= 180 && g >= 135 && b <= 125 && r_ch > b.saturating_add(70) {
                yellow_count += 1;
                if yellow_count >= 12 {
                    return true;
                }
            }
        }
    }
    false
}

fn decode_bgra_template_and_mask(bytes: &[u8]) -> Result<(Mat, Mat), CvError> {
    let raw = decode_png(bytes, IMREAD_UNCHANGED)?;
    if raw.channels() == 4 {
        let mut chs = opencv::core::Vector::<Mat>::new();
        core::split(&raw, &mut chs)?;
        let mut bgr_chs = opencv::core::Vector::<Mat>::new();
        bgr_chs.push(chs.get(0)?);
        bgr_chs.push(chs.get(1)?);
        bgr_chs.push(chs.get(2)?);
        let mut bgr = Mat::default();
        core::merge(&bgr_chs, &mut bgr)?;
        let alpha = chs.get(3)?;
        let mut mask = Mat::default();
        imgproc::threshold(&alpha, &mut mask, 128.0, 255.0, THRESH_BINARY)?;
        Ok((bgr, mask))
    } else {
        let bgr = if raw.channels() == 3 {
            raw
        } else {
            let mut out = Mat::default();
            imgproc::cvt_color(
                &raw,
                &mut out,
                imgproc::COLOR_GRAY2BGR,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            out
        };
        let mask = Mat::new_rows_cols_with_default(
            bgr.rows(),
            bgr.cols(),
            core::CV_8UC1,
            Scalar::all(255.0),
        )?;
        Ok((bgr, mask))
    }
}

fn match_scaled_multi(
    roi_gray: &impl core::ToInputArray,
    tpl: &Mat,
    roi: Rect,
    scale: f64,
    threshold: f64,
    max_hits: usize,
) -> Result<(Vec<(i32, i32, f64)>, i32, i32), CvError> {
    let scaled_storage: Mat;
    let tpl_ref: &Mat = if (scale - 1.0).abs() > 0.02 {
        let tw = ((tpl.cols() as f64) * scale).round().max(4.0) as i32;
        let th = ((tpl.rows() as f64) * scale).round().max(4.0) as i32;
        let interp = if scale < 1.0 { INTER_AREA } else { INTER_CUBIC };
        let mut out = Mat::default();
        imgproc::resize(tpl, &mut out, Size::new(tw, th), 0.0, 0.0, interp)?;
        scaled_storage = out;
        &scaled_storage
    } else {
        tpl
    };

    if tpl_ref.cols() > roi.width || tpl_ref.rows() > roi.height {
        return Ok((Vec::new(), tpl_ref.cols(), tpl_ref.rows()));
    }

    let mut res = Mat::default();
    imgproc::match_template(
        roi_gray,
        tpl_ref,
        &mut res,
        TM_CCOEFF_NORMED,
        &core::no_array(),
    )?;

    let mut hits = Vec::new();
    let suppress_w = (tpl_ref.cols() / 2).max(4);
    let suppress_h = (tpl_ref.rows() / 2).max(4);

    for _ in 0..max_hits {
        let mut max_val = 0.0f64;
        let mut max_loc = core::Point::default();
        core::min_max_loc(
            &res,
            None,
            Some(&mut max_val),
            None,
            Some(&mut max_loc),
            &core::no_array(),
        )?;
        if !max_val.is_finite() || max_val < threshold {
            break;
        }
        hits.push((roi.x + max_loc.x, roi.y + max_loc.y, max_val));
        if let Some(clear_rect) = clamp_roi(
            max_loc.x - suppress_w,
            max_loc.y - suppress_h,
            suppress_w * 2 + 1,
            suppress_h * 2 + 1,
            res.cols(),
            res.rows(),
        ) {
            let mut patch = Mat::roi_mut(&mut res, clear_rect)?;
            patch.set_to(&Scalar::all(0.0), &core::no_array())?;
        }
    }

    Ok((hits, tpl_ref.cols(), tpl_ref.rows()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::prelude::MatExprTraitConst;

    #[test]
    fn matchers_initialize_embedded_templates() {
        AutoSkipTemplateMatcher::new().expect("AutoSkip templates decode");
        QuickTeleportMatcher::new().expect("QuickTeleport templates decode");
    }

    #[test]
    fn teleport_core_matches_cream_background_and_shifted_close_button() {
        use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
        let matcher = QuickTeleportMatcher::new().unwrap();
        let settings_bgr = imdecode(
            &opencv::core::Vector::<u8>::from_slice(MAP_SETTINGS_PNG),
            IMREAD_COLOR,
        )
        .unwrap();
        let teleport_bgr = imdecode(
            &opencv::core::Vector::<u8>::from_slice(GO_TELEPORT_PNG),
            IMREAD_COLOR,
        )
        .unwrap();
        let close_bgr = imdecode(
            &opencv::core::Vector::<u8>::from_slice(MAP_CLOSE_PNG),
            IMREAD_COLOR,
        )
        .unwrap();

        let mut canvas = Mat::new_rows_cols_with_default(
            1080,
            1920,
            opencv::core::CV_8UC3,
            Scalar::new(216.0, 229.0, 236.0, 0.0), // #ECE5D8 cream button background
        )
        .unwrap();
        settings_bgr
            .copy_to(&mut Mat::roi_mut(&mut canvas, Rect::new(35, 1000, settings_bgr.cols(), settings_bgr.rows())).unwrap())
            .unwrap();
        // Copy only the inner circular portion of GoTeleport onto the cream canvas (cream outer corners).
        let core_src = Mat::roi(&teleport_bgr, Rect::new(4, 4, 33, 34)).unwrap();
        core_src
            .copy_to(&mut Mat::roi_mut(&mut canvas, Rect::new(1485, 986, 33, 34)).unwrap())
            .unwrap();

        let probe = matcher.detect(&canvas).unwrap();
        assert!(probe.in_big_map, "expected big map detection");
        assert!(
            probe.teleport_button.is_some(),
            "expected core teleport button match on cream background: {probe:?}"
        );

        // Remove teleport button and place MapCloseButton at x=1877 center (shifted right).
        Mat::roi_mut(&mut canvas, Rect::new(1480, 980, 50, 50))
            .unwrap()
            .set_to(&Scalar::new(216.0, 229.0, 236.0, 0.0), &core::no_array())
            .unwrap();
        close_bgr
            .copy_to(&mut Mat::roi_mut(&mut canvas, Rect::new(1858, 18, close_bgr.cols(), close_bgr.rows())).unwrap())
            .unwrap();
        let probe_close = matcher.detect(&canvas).unwrap();
        assert!(probe_close.in_big_map);
        assert_eq!(probe_close.teleport_button, None);
        assert!(
            probe_close.has_map_close,
            "expected shifted MapCloseButton detection near x=1877: {probe_close:?}"
        );
    }

    #[test]
    fn teleport_confirm_button_matches_go_teleport_and_ignores_hollow_ring() {
        use opencv::imgcodecs::{IMREAD_COLOR, imdecode};
        use opencv::imgproc;
        let matcher = QuickTeleportMatcher::new().unwrap();
        let teleport_bgr = imdecode(
            &opencv::core::Vector::<u8>::from_slice(GO_TELEPORT_PNG),
            IMREAD_COLOR,
        )
        .unwrap();

        let mut canvas = Mat::new_rows_cols_with_default(
            1080,
            1920,
            opencv::core::CV_8UC3,
            Scalar::new(90.0, 80.0, 70.0, 0.0),
        )
        .unwrap();
        teleport_bgr
            .copy_to(
                &mut Mat::roi_mut(
                    &mut canvas,
                    Rect::new(1452, 987, teleport_bgr.cols(), teleport_bgr.rows()),
                )
                .unwrap(),
            )
            .unwrap();
        assert!(
            matcher.detect_teleport_confirm_button(&canvas).unwrap().is_some(),
            "expected GoTeleport icon to match without map settings check"
        );

        // 模拟自定义标记面板左侧的黄色空心圆环，不得误判为传送按钮。
        let mut ring_canvas = Mat::new_rows_cols_with_default(
            1080,
            1920,
            opencv::core::CV_8UC3,
            Scalar::new(90.0, 80.0, 70.0, 0.0),
        )
        .unwrap();
        imgproc::circle(
            &mut ring_canvas,
            core::Point::new(1473, 1007),
            16,
            Scalar::new(40.0, 210.0, 240.0, 0.0),
            3,
            imgproc::LINE_AA,
            0,
        )
        .unwrap();
        assert_eq!(
            matcher.detect_teleport_confirm_button(&ring_canvas).unwrap(),
            None,
            "hollow ring from AddPinPopup must not match GoTeleport"
        );
    }

    #[test]
    fn black_screen_click_respects_ratio_bounds() {
        let matcher = AutoSkipTemplateMatcher::new().unwrap();
        let pure_black = Mat::zeros(360, 640, opencv::core::CV_8UC3)
            .unwrap()
            .to_mat()
            .unwrap();
        assert_eq!(matcher.black_screen_click_target(&pure_black).unwrap(), None);

        let mut mid = Mat::zeros(360, 640, opencv::core::CV_8UC3)
            .unwrap()
            .to_mat()
            .unwrap();
        let white_roi = Mat::roi_mut(&mut mid, Rect::new(0, 120, 200, 120)).unwrap();
        let mut patch = white_roi;
        patch.set_to(&Scalar::all(240.0), &core::no_array()).unwrap();
        assert_eq!(
            matcher.black_screen_click_target(&mid).unwrap(),
            Some((320, 180))
        );
    }

    #[test]
    fn snap_bigmap_teleport_icon_snaps_offset_and_counts_crowded_icons() {
        let matcher = QuickTeleportMatcher::new().unwrap();
        let (tpl_bgr, tpl_mask) = decode_bgra_template_and_mask(TELEPORT_WAYPOINT_PNG).unwrap();
        let mut canvas = Mat::new_rows_cols_with_default(
            1080,
            1920,
            core::CV_8UC3,
            Scalar::new(90.0, 120.0, 80.0, 0.0),
        )
        .unwrap();
        let tw = tpl_bgr.cols();
        let th = tpl_bgr.rows();
        let x1 = 960 - tw / 2;
        let y1 = 540 - th / 2;
        let mut dst1 = Mat::roi_mut(&mut canvas, Rect::new(x1, y1, tw, th)).unwrap();
        tpl_bgr.copy_to_masked(&mut dst1, &tpl_mask).unwrap();

        let single = matcher
            .snap_bigmap_teleport_icon(&canvas, 960.0 + 7.0, 540.0 - 5.0)
            .unwrap();
        assert_eq!(single.nearby_icon_count, 1);
        let (sx, sy) = single.snapped_center.expect("expected snapped icon center");
        assert!((sx - 960).abs() <= 2 && (sy - 540).abs() <= 2, "got ({sx},{sy})");

        // Place a second icon 28px away to trigger crowding detection (`nearby_icon_count >= 2`).
        let mut dst2 = Mat::roi_mut(&mut canvas, Rect::new(x1 + 28, y1, tw, th)).unwrap();
        tpl_bgr.copy_to_masked(&mut dst2, &tpl_mask).unwrap();
        let crowded = matcher
            .snap_bigmap_teleport_icon(&canvas, 960.0, 540.0)
            .unwrap();
        assert!(
            crowded.nearby_icon_count >= 2,
            "expected >= 2 nearby icons, got {}",
            crowded.nearby_icon_count
        );
        let d_min = crowded
            .min_icon_dist_1080
            .expect("expected min_icon_dist_1080 when crowded");
        assert!((24.0..=32.0).contains(&d_min), "unexpected d_min={d_min}");
    }
}
