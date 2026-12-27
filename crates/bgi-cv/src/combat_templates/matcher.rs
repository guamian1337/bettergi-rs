use opencv::core::{
    self, CMP_GE, CV_8UC1, Mat, MatTraitConst, Point, Rect, Scalar, Size, Vector,
};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imdecode};
use opencv::imgproc::{
    self, COLOR_BGR2GRAY, COLOR_BGRA2GRAY, INTER_LINEAR, THRESH_BINARY, TM_CCOEFF_NORMED,
    cvt_color, match_template, threshold,
};
use opencv::prelude::MatTrait;

use crate::CvError;

use super::active::{
    ActiveCheckResult, AvatarActiveCheckContext, apply_grass_dew_offset,
    check_active_avatar_with_arrow,
};
use super::layout::*;
use super::{
    ARROW_BINARY_THRESHOLD, ARROW_PNG, CONFIRM_PNG, INDEX_1_PNG, INDEX_2_PNG, INDEX_3_PNG,
    INDEX_4_PNG, INDEX_MATCH_THRESHOLD, ONE_P_PNG, P_MATCH_THRESHOLD, P_PNG, asset_scale,
    valid_scale,
};

pub(super) fn require_gray(image: &Mat, name: &str) -> Result<(), CvError> {
    if image.empty() || image.typ() != CV_8UC1 {
        return Err(CvError::InvalidImage(format!(
            "{name} 必须是非空 CV_8UC1 灰度图"
        )));
    }
    Ok(())
}

pub(crate) fn to_gray(image: &Mat) -> Result<Mat, CvError> {
    if image.empty() {
        return Err(CvError::InvalidImage("战斗画面为空".into()));
    }
    match image.channels() {
        1 => {
            require_gray(image, "战斗画面")?;
            Ok(image.clone())
        }
        3 => {
            let mut gray = Mat::default();
            cvt_color(
                image,
                &mut gray,
                COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            Ok(gray)
        }
        4 => {
            let mut gray = Mat::default();
            cvt_color(
                image,
                &mut gray,
                COLOR_BGRA2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            Ok(gray)
        }
        _ => Err(CvError::InvalidImage(format!(
            "战斗画面通道数不支持: {}",
            image.channels()
        ))),
    }
}

fn decode_gray_png(bytes: &[u8], name: &str) -> Result<Mat, CvError> {
    let decoded = imdecode(&Vector::<u8>::from_slice(bytes), IMREAD_GRAYSCALE)?;
    require_gray(&decoded, name)?;
    Ok(decoded)
}

pub(super) fn resize_template(template: &Mat, scale: f64) -> Result<Mat, CvError> {
    if (scale - 1.0).abs() <= 0.00001 {
        return Ok(template.clone());
    }
    let mut resized = Mat::default();
    imgproc::resize(
        template,
        &mut resized,
        Size::new(
            (f64::from(template.cols()) * scale).trunc().max(1.0) as i32,
            (f64::from(template.rows()) * scale).trunc().max(1.0) as i32,
        ),
        0.0,
        0.0,
        INTER_LINEAR,
    )?;
    Ok(resized)
}

pub(super) fn clipped_roi(image: &Mat, rect: Rect) -> Option<Rect> {
    let x = i64::from(rect.x).max(0);
    let y = i64::from(rect.y).max(0);
    let right = (i64::from(rect.x) + i64::from(rect.width)).min(i64::from(image.cols()));
    let bottom = (i64::from(rect.y) + i64::from(rect.height)).min(i64::from(image.rows()));
    (right > x && bottom > y).then_some(Rect::new(
        x as i32,
        y as i32,
        (right - x) as i32,
        (bottom - y) as i32,
    ))
}

fn overlap_iou(a: Rect, b: Rect) -> f64 {
    let width = (i64::from(a.x) + i64::from(a.width)).min(i64::from(b.x) + i64::from(b.width))
        - i64::from(a.x).max(i64::from(b.x));
    let height = (i64::from(a.y) + i64::from(a.height)).min(i64::from(b.y) + i64::from(b.height))
        - i64::from(a.y).max(i64::from(b.y));
    if width <= 0 || height <= 0 {
        return 0.0;
    }
    let intersection = width as f64 * height as f64;
    let union = f64::from(a.width) * f64::from(a.height) + f64::from(b.width) * f64::from(b.height)
        - intersection;
    intersection / union
}

fn match_gray_multi_in_roi(
    image: &Mat,
    template: &Mat,
    roi: Rect,
    threshold_score: f64,
    max_count: usize,
    binary_threshold: Option<u8>,
) -> Result<Vec<CombatTemplateMatch>, CvError> {
    require_gray(image, "模板匹配源图")?;
    require_gray(template, "模板")?;
    if !threshold_score.is_finite() || max_count == 0 {
        return Ok(Vec::new());
    }
    let Some(roi) = clipped_roi(image, roi) else {
        return Ok(Vec::new());
    };
    if template.cols() > roi.width || template.rows() > roi.height {
        return Ok(Vec::new());
    }
    let roi_mat = Mat::roi(image, roi)?.try_clone()?;
    let binary_storage: Mat;
    let source = if let Some(value) = binary_threshold {
        let mut binary = Mat::default();
        threshold(
            &roi_mat,
            &mut binary,
            f64::from(value),
            255.0,
            THRESH_BINARY,
        )?;
        binary_storage = binary;
        &binary_storage
    } else {
        &roi_mat
    };
    let mut result = Mat::default();
    match_template(
        source,
        template,
        &mut result,
        TM_CCOEFF_NORMED,
        &core::no_array(),
    )?;
    if result.rows() == 1 && result.cols() == 1 {
        let score = *result.at_2d::<f32>(0, 0)?;
        return Ok(
            if score.is_finite() && f64::from(score) >= threshold_score {
                vec![CombatTemplateMatch {
                    rect: roi,
                    score: f64::from(score),
                }]
            } else {
                Vec::new()
            },
        );
    }

    let mut candidates = Mat::default();
    core::compare(
        &result,
        &Scalar::new(threshold_score, 0.0, 0.0, 0.0),
        &mut candidates,
        CMP_GE,
    )?;
    let mut matches = Vec::new();
    while matches.len() < max_count {
        let mut score = 0.0;
        let mut location = Point::default();
        core::min_max_loc(
            &result,
            None,
            Some(&mut score),
            None,
            Some(&mut location),
            &candidates,
        )?;
        if !score.is_finite()
            || location.x < 0
            || location.y < 0
            || location.x >= candidates.cols()
            || location.y >= candidates.rows()
            || *candidates.at_2d::<u8>(location.y, location.x)? == 0
        {
            break;
        }
        let rect = Rect::new(
            roi.x + location.x,
            roi.y + location.y,
            template.cols(),
            template.rows(),
        );
        matches.push(CombatTemplateMatch { rect, score });
        // Same IoU >= 0.5 NMS neighborhood as the C# template matcher.
        let delta_x = template.cols() / 3 + 1;
        let delta_y = template.rows() / 3 + 1;
        for y in (location.y - delta_y).max(0)..=(location.y + delta_y).min(candidates.rows() - 1) {
            for x in
                (location.x - delta_x).max(0)..=(location.x + delta_x).min(candidates.cols() - 1)
            {
                let candidate = Rect::new(roi.x + x, roi.y + y, template.cols(), template.rows());
                if overlap_iou(rect, candidate) >= 0.5 {
                    *candidates.at_2d_mut::<u8>(y, x)? = 0;
                }
            }
        }
    }
    matches.sort_by_key(|value| (value.rect.y, value.rect.x));
    Ok(matches)
}

#[derive(Debug, Clone)]
pub struct CombatTemplateMatcher {
    pub(super) index: [Mat; 4],
    pub(super) arrow: Mat,
    pub(super) p: Mat,
    pub(super) one_p: Mat,
    pub(super) confirm: Mat,
}

impl CombatTemplateMatcher {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            index: [
                decode_gray_png(INDEX_1_PNG, "Index1")?,
                decode_gray_png(INDEX_2_PNG, "Index2")?,
                decode_gray_png(INDEX_3_PNG, "Index3")?,
                decode_gray_png(INDEX_4_PNG, "Index4")?,
            ],
            arrow: decode_gray_png(ARROW_PNG, "CurrentAvatarThreshold")?,
            p: decode_gray_png(P_PNG, "P")?,
            one_p: decode_gray_png(ONE_P_PNG, "OneP")?,
            confirm: decode_gray_png(CONFIRM_PNG, "Confirm")?,
        })
    }

    /// 零拷贝视图入口：匹配复活确认按钮。
    pub fn has_revive_confirm_view(&self, image: crate::ImageView<'_>) -> Result<bool, CvError> {
        crate::with_mat_view(image, |m| self.has_revive_confirm(m))
    }

    /// 零拷贝视图入口：检测多人联机状态。
    pub fn detect_multiplayer_view(
        &self,
        image: crate::ImageView<'_>,
    ) -> Result<MultiplayerDetection, CvError> {
        crate::with_mat_view(image, |m| self.detect_multiplayer(m))
    }

    /// 零拷贝视图入口：在单通道灰度视图上动态发现战斗队伍布局。
    ///
    /// 仅接受 `ImageFormat::Gray8`，避免调用方为避开固定布局回退而退回 `discover_layout_or_fixed_view`
    /// 造成整帧 `to_gray` 克隆与无谓的草露偏移计算。
    pub fn discover_dynamic_layout_view(
        &self,
        gray_view: crate::ImageView<'_>,
        status: MultiGameStatus,
        scale: f64,
    ) -> Result<CombatLayout, CvError> {
        if gray_view.format != crate::ImageFormat::Gray8 {
            return Err(CvError::InvalidImage(format!(
                "discover_dynamic_layout_view 需要 Gray8 图像，当前 {:?}",
                gray_view.format
            )));
        }
        crate::with_mat_view(gray_view, |m| {
            self.discover_dynamic_layout(m, status, scale)
        })
    }

    /// 零拷贝视图入口：动态发现或回退固定战斗队伍布局。
    pub fn discover_layout_or_fixed_view(
        &self,
        image: crate::ImageView<'_>,
        status: MultiGameStatus,
        scale: f64,
    ) -> Result<CombatLayout, CvError> {
        crate::with_mat_view(image, |m| self.discover_layout_or_fixed(m, status, scale))
    }

    /// 零拷贝视图入口：在灰度视图上检测当前出战角色。
    pub fn detect_active_avatar_view(
        &self,
        gray: crate::ImageView<'_>,
        index_rects: &[Rect],
        scale: f64,
        context: &mut AvatarActiveCheckContext,
    ) -> Result<ActiveCheckResult, CvError> {
        crate::with_mat_view(gray, |m| {
            self.detect_active_avatar(m, index_rects, scale, context)
        })
    }

    /// 匹配 `AutoFight/confirm.png`（`AutoFight/Assets/Recognition.json` `Confirm`，
    /// ROI 为右下四分之一 `rect(cw/2, ch/2, cw/2, ch/2)`，默认阈值 `0.8`）。
    /// 供 `Bv.IsInRevivePrompt` 前置模板判定使用，不复用 `AutoEat` 营养袋图标。
    pub(crate) fn has_revive_confirm(&self, image: &Mat) -> Result<bool, CvError> {
        let gray = to_gray(image)?;
        let scale = asset_scale(gray.cols(), gray.rows());
        valid_scale(scale)?;
        let template = resize_template(&self.confirm, scale)?;
        let roi = Rect::new(
            gray.cols() / 2,
            gray.rows() / 2,
            gray.cols() - gray.cols() / 2,
            gray.rows() - gray.rows() / 2,
        );
        let hits = match_gray_multi_in_roi(&gray, &template, roi, INDEX_MATCH_THRESHOLD, 1, None)?;
        Ok(!hits.is_empty())
    }

    pub fn detect_multiplayer(&self, image: &Mat) -> Result<MultiplayerDetection, CvError> {
        let gray = to_gray(image)?;
        let scale = asset_scale(gray.cols(), gray.rows());
        let rois = combat_rois(gray.cols(), gray.rows(), scale)?;
        let p_template = resize_template(&self.p, scale)?;
        let one_p_template = resize_template(&self.one_p, scale)?;
        // Five matches are enough to diagnose the C# "more than four players" error.
        let p_matches = match_gray_multi_in_roi(
            &gray,
            &p_template,
            rois.player_marker,
            P_MATCH_THRESHOLD,
            5,
            None,
        )?;
        let one_p_match = match_gray_multi_in_roi(
            &gray,
            &one_p_template,
            rois.host_marker,
            INDEX_MATCH_THRESHOLD,
            1,
            None,
        )?
        .into_iter()
        .next();
        let status = MultiGameStatus::from_player_markers(p_matches.len(), one_p_match.is_some())?;
        let source = if !status.is_in_multi_game {
            MultiplayerSource::SinglePlayer
        } else if status.player_count == 1 {
            MultiplayerSource::SoloHost
        } else {
            MultiplayerSource::OtherPlayers
        };
        Ok(MultiplayerDetection {
            status,
            source,
            p_matches,
            one_p_match,
        })
    }

    pub(crate) fn find_index_matches(
        &self,
        gray: &Mat,
        scale: f64,
    ) -> Result<[Option<CombatTemplateMatch>; 4], CvError> {
        require_gray(gray, "编号框搜索图")?;
        let rois = combat_rois(gray.cols(), gray.rows(), scale)?;
        let mut matches = [None; 4];
        for (slot, template) in self.index.iter().enumerate() {
            let template = resize_template(template, scale)?;
            matches[slot] = match_gray_multi_in_roi(
                gray,
                &template,
                rois.index_search,
                INDEX_MATCH_THRESHOLD,
                1,
                None,
            )?
            .into_iter()
            .next();
        }
        Ok(matches)
    }

    pub(crate) fn find_active_arrow(
        &self,
        gray: &Mat,
        scale: f64,
    ) -> Result<Option<CombatTemplateMatch>, CvError> {
        require_gray(gray, "出战标识搜索图")?;
        let rois = combat_rois(gray.cols(), gray.rows(), scale)?;
        let template = resize_template(&self.arrow, scale)?;
        Ok(match_gray_multi_in_roi(
            gray,
            &template,
            rois.arrow_search,
            INDEX_MATCH_THRESHOLD,
            1,
            Some(ARROW_BINARY_THRESHOLD),
        )?
        .into_iter()
        .next())
    }

    pub(crate) fn discover_dynamic_layout(
        &self,
        gray: &Mat,
        status: MultiGameStatus,
        scale: f64,
    ) -> Result<CombatLayout, CvError> {
        let max_count = status.max_control_avatar_count()?;
        let matches = self.find_index_matches(gray, scale)?;
        let arrow = self.find_active_arrow(gray, scale)?;
        let match_rects: [Option<Rect>; 4] = matches.map(|value| value.map(|found| found.rect));
        let reconstruction = reconstruct_index_rects(
            &match_rects,
            arrow.map(|value| value.rect),
            scale,
            max_count,
        )?;
        for rect in &reconstruction.index_rects {
            if clipped_roi(gray, *rect).is_none() {
                return Err(CvError::MatchFailed(format!(
                    "动态编号框超出画面: {rect:?}"
                )));
            }
        }
        let avatar_rois = reconstruction
            .index_rects
            .iter()
            .map(|rect| avatar_side_icon_rect(*rect, scale))
            .collect::<Result<Vec<_>, _>>()?;
        let ocr_rois = reconstruction
            .index_rects
            .iter()
            .map(|rect| avatar_ocr_rect(*rect, scale))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CombatLayout {
            index_rects: reconstruction.index_rects,
            avatar_rois,
            ocr_rois,
            source: reconstruction.source,
            index_scores: matches.map(|value| value.map(|found| found.score)),
            reconstructed: reconstruction.reconstructed,
            arrow,
            grass_dew_offset_applied: false,
            fallback_reason: None,
        })
    }

    /// Dynamic discovery first, then the C# fixed table and grass-dew offset.
    pub fn discover_layout_or_fixed(
        &self,
        image: &Mat,
        status: MultiGameStatus,
        scale: f64,
    ) -> Result<CombatLayout, CvError> {
        let gray = to_gray(image)?;
        match self.discover_dynamic_layout(&gray, status, scale) {
            Ok(layout) => Ok(layout),
            Err(error) => {
                let mut layout = fixed_combat_layout(status, gray.cols(), scale)?;
                layout.grass_dew_offset_applied = apply_grass_dew_offset(
                    &gray,
                    &mut layout.index_rects,
                    &mut layout.avatar_rois,
                )?;
                if layout.grass_dew_offset_applied {
                    layout.ocr_rois = layout
                        .index_rects
                        .iter()
                        .map(|rect| avatar_ocr_rect(*rect, scale))
                        .collect::<Result<Vec<_>, _>>()?;
                }
                layout.fallback_reason = Some(error.to_string());
                Ok(layout)
            }
        }
    }

    pub(crate) fn detect_active_avatar(
        &self,
        gray: &Mat,
        index_rects: &[Rect],
        scale: f64,
        context: &mut AvatarActiveCheckContext,
    ) -> Result<ActiveCheckResult, CvError> {
        let arrow = self.find_active_arrow(gray, scale)?;
        check_active_avatar_with_arrow(gray, index_rects, arrow, context)
    }
}
