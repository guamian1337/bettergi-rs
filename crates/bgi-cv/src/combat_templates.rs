//! Combat-side avatar templates and layout/active-slot recognition.
//!
//! Coordinates follow the C# `PartyAvatarSideIndexHelper` / `AutoFightAssets`
//! baseline. Slots and returned active indices are one-based; internal vote and
//! reconstruction arrays are zero-based. This module deliberately performs no
//! OCR and no model inference.

use opencv::core::{
    self, CMP_GE, CV_8UC1, Mat, MatTraitConst, Point, Rect, Scalar, Size, Vec3b, Vector,
};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imdecode};
use opencv::imgproc::{
    self, COLOR_BGR2GRAY, COLOR_BGRA2GRAY, INTER_LINEAR, THRESH_BINARY, TM_CCOEFF_NORMED,
    cvt_color, match_template, threshold,
};
use opencv::prelude::MatTrait;

use crate::CvError;

pub const BASE_WIDTH: i32 = 1920;
pub const BASE_HEIGHT: i32 = 1080;
pub const INDEX_MATCH_THRESHOLD: f64 = 0.8;
pub const P_MATCH_THRESHOLD: f64 = 0.785;
pub const ARROW_BINARY_THRESHOLD: u8 = 200;
pub const INDEX_VERTICAL_DISTANCE: f64 = 96.0;
pub const GRASS_DEW_OFFSET: i32 = 14;

const INDEX_1_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/index_1.png");
const INDEX_2_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/index_2.png");
const INDEX_3_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/index_3.png");
const INDEX_4_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/index_4.png");
const ARROW_PNG: &[u8] =
    include_bytes!("../../../assets/Templates/Combat/current_avatar_threshold.png");
const P_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/p.png");
const ONE_P_PNG: &[u8] = include_bytes!("../../../assets/Templates/Combat/1p.png");

/// C# `(int)value` truncates toward zero, rather than rounding.
pub fn csharp_trunc(value: f64) -> i32 {
    value.trunc() as i32
}

pub fn csharp_scale(value: f64, scale: f64) -> i32 {
    csharp_trunc(value * scale)
}

/// Matches `SystemInfo.AssetScale`: capture is normalized to at most 1080p.
pub fn asset_scale(width: i32, height: i32) -> f64 {
    if width <= 0 || height <= 0 {
        return 0.0;
    }
    (f64::from(width) / f64::from(BASE_WIDTH))
        .min(f64::from(height) / f64::from(BASE_HEIGHT))
        .min(1.0)
}

fn valid_scale(scale: f64) -> Result<(), CvError> {
    if scale.is_finite() && scale > 0.0 {
        Ok(())
    } else {
        Err(CvError::InvalidImage(format!(
            "战斗素材缩放比例无效: {scale}"
        )))
    }
}

pub fn scaled_rect(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Result<Rect, CvError> {
    valid_scale(scale)?;
    let rect = Rect::new(
        csharp_scale(x, scale),
        csharp_scale(y, scale),
        csharp_scale(width, scale),
        csharp_scale(height, scale),
    );
    if rect.width <= 0 || rect.height <= 0 {
        return Err(CvError::InvalidImage(format!(
            "缩放后的战斗矩形无效: {rect:?}"
        )));
    }
    Ok(rect)
}

fn right_anchored_rect(
    capture_width: i32,
    right: f64,
    y: f64,
    width: f64,
    height: f64,
    scale: f64,
) -> Result<Rect, CvError> {
    let rect = Rect::new(
        capture_width.saturating_sub(csharp_scale(right, scale)),
        csharp_scale(y, scale),
        csharp_scale(width, scale),
        csharp_scale(height, scale),
    );
    if rect.width <= 0 || rect.height <= 0 {
        return Err(CvError::InvalidImage("右锚定战斗矩形无效".into()));
    }
    Ok(rect)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MultiplayerSource {
    SinglePlayer,
    OtherPlayers,
    SoloHost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MultiGameStatus {
    pub is_in_multi_game: bool,
    pub is_host: bool,
    /// Includes the local player; always in `1..=4` for a valid status.
    pub player_count: u8,
}

impl Default for MultiGameStatus {
    fn default() -> Self {
        Self {
            is_in_multi_game: false,
            is_host: false,
            player_count: 1,
        }
    }
}

impl MultiGameStatus {
    pub fn max_control_avatar_count(self) -> Result<u8, CvError> {
        if !self.is_in_multi_game {
            return Ok(4);
        }
        let count = match (self.is_host, self.player_count) {
            (true, 1) => 4,
            (true, 2 | 3) | (false, 2) => 2,
            (true, 4) | (false, 3 | 4) => 1,
            _ => {
                return Err(CvError::MatchFailed(format!(
                    "联机人数异常: host={}, players={}",
                    self.is_host, self.player_count
                )));
            }
        };
        Ok(count)
    }

    pub fn from_player_markers(
        other_player_count: usize,
        has_one_p: bool,
    ) -> Result<Self, CvError> {
        if other_player_count > 3 {
            return Err(CvError::MatchFailed(format!(
                "当前处于联机状态，但是队伍人数超过4人: P={other_player_count}"
            )));
        }
        if other_player_count == 0 && !has_one_p {
            return Ok(Self::default());
        }
        Ok(Self {
            is_in_multi_game: true,
            is_host: has_one_p,
            player_count: (other_player_count + 1) as u8,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CombatTemplateMatch {
    pub rect: Rect,
    pub score: f64,
}

#[derive(Debug, Clone)]
pub struct MultiplayerDetection {
    pub status: MultiGameStatus,
    pub source: MultiplayerSource,
    pub p_matches: Vec<CombatTemplateMatch>,
    pub one_p_match: Option<CombatTemplateMatch>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutSource {
    DynamicComplete,
    DynamicMatched,
    DynamicArrowReconstruction,
    DynamicSingleAvatar,
    FixedFallback,
}

#[derive(Debug, Clone)]
pub struct IndexReconstruction {
    pub index_rects: Vec<Rect>,
    /// Same length/order as `index_rects`; true for arrow-derived rectangles.
    pub reconstructed: Vec<bool>,
    pub source: LayoutSource,
}

#[derive(Debug, Clone)]
pub struct CombatLayout {
    pub index_rects: Vec<Rect>,
    pub avatar_rois: Vec<Rect>,
    pub ocr_rois: Vec<Rect>,
    pub source: LayoutSource,
    /// Scores for Index1..4, including misses as `None`.
    pub index_scores: [Option<f64>; 4],
    pub reconstructed: Vec<bool>,
    pub arrow: Option<CombatTemplateMatch>,
    pub grass_dew_offset_applied: bool,
    pub fallback_reason: Option<String>,
}

fn bottom_anchored_rect(
    capture_width: i32,
    capture_height: i32,
    right: f64,
    bottom: f64,
    width: f64,
    height: f64,
    scale: f64,
) -> Result<Rect, CvError> {
    let rect = Rect::new(
        capture_width.saturating_sub(csharp_scale(right, scale)),
        capture_height.saturating_sub(csharp_scale(bottom, scale)),
        csharp_scale(width, scale),
        csharp_scale(height, scale),
    );
    if rect.width <= 0 || rect.height <= 0 {
        return Err(CvError::InvalidImage("底部锚定战斗矩形无效".into()));
    }
    Ok(rect)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CombatRois {
    pub team: Rect,
    pub team_no_index: Rect,
    pub index_search: Rect,
    pub arrow_search: Rect,
    pub player_marker: Rect,
    pub host_marker: Rect,
    pub e_skill: Rect,
    pub e_cooldown: Rect,
    pub e_classify: Rect,
    pub q_skill: Rect,
    pub q_classify: Rect,
}

pub fn combat_rois(width: i32, height: i32, scale: f64) -> Result<CombatRois, CvError> {
    valid_scale(scale)?;
    if width <= 0 || height <= 0 {
        return Err(CvError::InvalidImage("战斗画面尺寸无效".into()));
    }
    // The two multiplayer marker ROIs come from Recognition.json and use
    // capture-width ratios directly, unlike the 1920x1080 asset rectangles.
    let player_marker = Rect::new(
        csharp_trunc(f64::from(width) - f64::from(width) / 12.5),
        csharp_scale(f64::from(height) / 5.0, scale),
        csharp_trunc(f64::from(width) / 12.5),
        csharp_scale(f64::from(height) / 2.0 - f64::from(width) / 7.0, scale),
    );
    let host_marker = Rect::new(
        0,
        0,
        csharp_trunc(f64::from(width) / 4.0),
        csharp_trunc(f64::from(height) / 7.0),
    );
    Ok(CombatRois {
        team: right_anchored_rect(width, 355.0, 220.0, 355.0, 465.0, scale)?,
        team_no_index: right_anchored_rect(width, 355.0, 220.0, 270.0, 465.0, scale)?,
        index_search: right_anchored_rect(width, 65.0, 155.0, 35.0, 600.0, scale)?,
        arrow_search: right_anchored_rect(width, 240.0, 155.0, 210.0, 600.0, scale)?,
        player_marker,
        host_marker,
        e_skill: bottom_anchored_rect(width, height, 267.0, 132.0, 77.0, 77.0, scale)?,
        e_cooldown: bottom_anchored_rect(width, height, 241.0, 97.0, 41.0, 18.0, scale)?,
        e_classify: bottom_anchored_rect(width, height, 262.0, 130.0, 82.0, 82.0, scale)?,
        q_skill: bottom_anchored_rect(width, height, 157.0, 165.0, 110.0, 110.0, scale)?,
        q_classify: bottom_anchored_rect(width, height, 172.0, 166.0, 137.0, 137.0, scale)?,
    })
}

pub fn index_rect_from_known_index_rect(
    known_index: u8,
    known_rect: Rect,
    target_index: u8,
    scale: f64,
) -> Result<Rect, CvError> {
    valid_scale(scale)?;
    if !(1..=4).contains(&known_index) || !(1..=4).contains(&target_index) {
        return Err(CvError::InvalidImage("角色编号必须在 1..=4 之间".into()));
    }
    if known_rect.width <= 0 || known_rect.height <= 0 {
        return Err(CvError::InvalidImage("已知编号框尺寸无效".into()));
    }
    Ok(Rect::new(
        known_rect.x,
        known_rect.y.saturating_add(
            (i32::from(target_index) - i32::from(known_index))
                .saturating_mul(csharp_scale(INDEX_VERTICAL_DISTANCE, scale)),
        ),
        known_rect.width,
        known_rect.height,
    ))
}

pub fn index_rect_from_current_avatar_flag(arrow_rect: Rect, scale: f64) -> Result<Rect, CvError> {
    valid_scale(scale)?;
    let rect = Rect::new(
        arrow_rect.x.saturating_add(csharp_scale(126.0, scale)),
        arrow_rect.y.saturating_sub(csharp_scale(194.0, scale)),
        csharp_scale(16.0, scale),
        csharp_scale(17.0, scale),
    );
    if rect.width <= 0 || rect.height <= 0 {
        return Err(CvError::InvalidImage("出战标识反推的编号框无效".into()));
    }
    Ok(rect)
}

pub fn avatar_side_icon_rect(index_rect: Rect, scale: f64) -> Result<Rect, CvError> {
    valid_scale(scale)?;
    let rect = Rect::new(
        index_rect.x.saturating_sub(csharp_scale(91.0, scale)),
        index_rect.y.saturating_sub(csharp_scale(47.0, scale)),
        csharp_scale(82.0, scale),
        csharp_scale(82.0, scale),
    );
    if rect.width <= 0 || rect.height <= 0 {
        return Err(CvError::InvalidImage("侧边头像矩形无效".into()));
    }
    Ok(rect)
}

/// Legacy OCR fallback: `index.X-240s, index.Y-index.Height, 240s, 3*index.Height`.
pub fn avatar_ocr_rect(index_rect: Rect, scale: f64) -> Result<Rect, CvError> {
    valid_scale(scale)?;
    let width = csharp_scale(240.0, scale);
    if width <= 0 || index_rect.height <= 0 {
        return Err(CvError::InvalidImage("头像 OCR 矩形无效".into()));
    }
    Ok(Rect::new(
        index_rect.x.saturating_sub(width),
        index_rect.y.saturating_sub(index_rect.height),
        width,
        index_rect.height.saturating_mul(3),
    ))
}

pub fn is_intersecting_y(y1: i32, h1: i32, y2: i32, h2: i32) -> bool {
    f64::from(y1) < f64::from(y2) + f64::from(h2) && f64::from(y2) < f64::from(y1) + f64::from(h1)
}

pub fn has_continuous_tail(rects: &[Option<Rect>]) -> bool {
    match rects.iter().position(Option::is_none) {
        None => true,
        Some(first_null) => rects[first_null..].iter().all(Option::is_none),
    }
}

/// Arrow-assisted reconstruction of Index1..4. Missing slots are filled only
/// where the known vertical spacing intersects the active-avatar arrow.
pub fn reconstruct_index_rects(
    matches: &[Option<Rect>],
    arrow: Option<Rect>,
    scale: f64,
    max_control_avatar_count: u8,
) -> Result<IndexReconstruction, CvError> {
    valid_scale(scale)?;
    if matches.len() != 4 || !(1..=4).contains(&max_control_avatar_count) {
        return Err(CvError::InvalidImage(
            "编号框重建需要四个候选和 1..=4 的最大可控人数".into(),
        ));
    }
    let known = matches.iter().position(Option::is_some);
    let Some(known_index) = known else {
        let arrow = arrow
            .ok_or_else(|| CvError::MatchFailed("找不到出战角色编号块与当前出战角色标识".into()))?;
        let rect = index_rect_from_current_avatar_flag(arrow, scale)?;
        return Ok(IndexReconstruction {
            index_rects: vec![rect],
            reconstructed: vec![true],
            source: LayoutSource::DynamicSingleAvatar,
        });
    };

    let known_count = matches.iter().flatten().count();
    if known_count > usize::from(max_control_avatar_count) {
        return Err(CvError::MatchFailed(format!(
            "识别到 {known_count} 个编号框，超过最大可控人数 {max_control_avatar_count}"
        )));
    }
    if known_count == usize::from(max_control_avatar_count) && has_continuous_tail(matches) {
        return Ok(IndexReconstruction {
            index_rects: matches.iter().flatten().copied().collect(),
            reconstructed: vec![false; known_count],
            source: LayoutSource::DynamicComplete,
        });
    }

    let arrow = arrow.ok_or_else(|| {
        CvError::MatchFailed("编号框不完整或存在空洞，且找不到当前出战角色标识".into())
    })?;
    let known_rect = matches[known_index].expect("known index was found");
    let mut filled = [None; 4];
    filled.copy_from_slice(matches);
    let mut reconstructed = [false; 4];
    for slot in 0..4 {
        if filled[slot].is_none() {
            let candidate = index_rect_from_known_index_rect(
                (known_index + 1) as u8,
                known_rect,
                (slot + 1) as u8,
                scale,
            )?;
            if is_intersecting_y(arrow.y, arrow.height, candidate.y, candidate.height) {
                filled[slot] = Some(candidate);
                reconstructed[slot] = true;
            }
        }
    }
    if !has_continuous_tail(&filled) {
        return Err(CvError::MatchFailed(
            "校验角色列表识别结果失败，角色编号不是连续的".into(),
        ));
    }
    let index_rects: Vec<Rect> = filled.iter().flatten().copied().collect();
    if index_rects.len() > usize::from(max_control_avatar_count) {
        return Err(CvError::MatchFailed(
            "箭头重建后的角色数量超过最大可控人数".into(),
        ));
    }
    let source = if reconstructed.iter().any(|value| *value) {
        LayoutSource::DynamicArrowReconstruction
    } else {
        LayoutSource::DynamicMatched
    };
    let reconstructed_count = index_rects.len();
    Ok(IndexReconstruction {
        index_rects,
        reconstructed: reconstructed[..reconstructed_count].to_vec(),
        source,
    })
}

fn fixed_index_rects(
    status: MultiGameStatus,
    capture_width: i32,
    scale: f64,
) -> Result<Vec<Rect>, CvError> {
    let positions: &[f64] = if !status.is_in_multi_game {
        &[256.0, 352.0, 448.0, 544.0]
    } else {
        match (status.is_host, status.player_count) {
            (true, 1) => return Err(CvError::MatchFailed("单人联机没有固定编号框布局".into())),
            (true, 2) | (false, 2) => &[412.0, 508.0],
            (true, 3) => &[459.0, 555.0],
            (true, 4) => &[552.0],
            (false, 3) => &[412.0],
            (false, 4) => &[507.0],
            _ => return Err(CvError::MatchFailed("联机人数异常".into())),
        }
    };
    positions
        .iter()
        .map(|y| right_anchored_rect(capture_width, 61.0, *y, 28.0, 24.0, scale))
        .collect()
}

fn fixed_avatar_rects(
    status: MultiGameStatus,
    capture_width: i32,
    scale: f64,
) -> Result<Vec<Rect>, CvError> {
    let positions: &[f64] = if !status.is_in_multi_game {
        &[225.0, 315.0, 410.0, 500.0]
    } else {
        match (status.is_host, status.player_count) {
            (true, 1) => return Err(CvError::MatchFailed("单人联机没有固定头像布局".into())),
            (true, 2 | 3) | (false, 2) => &[375.0, 470.0],
            (true, 4) | (false, 4) => &[515.0],
            (false, 3) => &[475.0],
            _ => return Err(CvError::MatchFailed("联机人数异常".into())),
        }
    };
    positions
        .iter()
        .map(|y| right_anchored_rect(capture_width, 155.0, *y, 76.0, 76.0, scale))
        .collect()
}

pub fn fixed_combat_layout(
    status: MultiGameStatus,
    capture_width: i32,
    scale: f64,
) -> Result<CombatLayout, CvError> {
    valid_scale(scale)?;
    if capture_width <= 0 {
        return Err(CvError::InvalidImage("固定布局画面宽度无效".into()));
    }
    let _ = status.max_control_avatar_count()?;
    let index_rects = fixed_index_rects(status, capture_width, scale)?;
    let avatar_rois = fixed_avatar_rects(status, capture_width, scale)?;
    let ocr_rois = index_rects
        .iter()
        .map(|rect| avatar_ocr_rect(*rect, scale))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CombatLayout {
        index_rects,
        avatar_rois,
        ocr_rois,
        source: LayoutSource::FixedFallback,
        index_scores: [None; 4],
        reconstructed: vec![],
        arrow: None,
        grass_dew_offset_applied: false,
        fallback_reason: None,
    })
}

fn require_gray(image: &Mat, name: &str) -> Result<(), CvError> {
    if image.empty() || image.typ() != CV_8UC1 {
        return Err(CvError::InvalidImage(format!(
            "{name} 必须是非空 CV_8UC1 灰度图"
        )));
    }
    Ok(())
}

pub fn to_gray(image: &Mat) -> Result<Mat, CvError> {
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

fn resize_template(template: &Mat, scale: f64) -> Result<Mat, CvError> {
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

fn clipped_roi(image: &Mat, rect: Rect) -> Option<Rect> {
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

/// Gray `TM_CCOEFF_NORMED` best match. When `binary_threshold` is set, the
/// search source is thresholded exactly as C# `ImageRegion.GetTemplateMatchSource`.
pub fn match_template_gray(
    image: &Mat,
    template: &Mat,
    threshold_score: f64,
    binary_threshold: Option<u8>,
) -> Result<Option<CombatTemplateMatch>, CvError> {
    Ok(match_gray_multi_in_roi(
        image,
        template,
        Rect::new(0, 0, image.cols(), image.rows()),
        threshold_score,
        1,
        binary_threshold,
    )?
    .into_iter()
    .next())
}

pub fn match_template_gray_multi(
    image: &Mat,
    template: &Mat,
    threshold_score: f64,
    max_count: usize,
) -> Result<Vec<CombatTemplateMatch>, CvError> {
    match_gray_multi_in_roi(
        image,
        template,
        Rect::new(0, 0, image.cols(), image.rows()),
        threshold_score,
        max_count,
        None,
    )
}

#[derive(Debug, Clone)]
pub struct CombatTemplateMatcher {
    index: [Mat; 4],
    arrow: Mat,
    p: Mat,
    one_p: Mat,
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
        })
    }

    /// Useful for deterministic tests and alternate asset pipelines.
    pub fn from_grayscale_templates(
        index: [Mat; 4],
        arrow: Mat,
        p: Mat,
        one_p: Mat,
    ) -> Result<Self, CvError> {
        for (slot, template) in index.iter().enumerate() {
            require_gray(template, &format!("Index{}", slot + 1))?;
        }
        require_gray(&arrow, "CurrentAvatarThreshold")?;
        require_gray(&p, "P")?;
        require_gray(&one_p, "OneP")?;
        Ok(Self {
            index,
            arrow,
            p,
            one_p,
        })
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

    pub fn find_index_matches(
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

    pub fn find_active_arrow(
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

    pub fn discover_dynamic_layout(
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

    pub fn detect_active_avatar(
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

pub fn grass_dew_white_point_count(image: &Mat, index_rects: &[Rect]) -> Result<usize, CvError> {
    if image.empty() || !matches!(image.channels(), 1 | 3 | 4) || image.depth() != core::CV_8U {
        return Err(CvError::InvalidImage(
            "草露检测需要 8 位 BGR/BGRA/灰度图".into(),
        ));
    }
    let mut count = 0;
    for rect in index_rects {
        let x = rect.x + 2;
        let y = rect.y - 5;
        if x < 0 || y < 0 || x >= image.cols() || y >= image.rows() {
            continue;
        }
        let white = match image.channels() {
            1 => *image.at_2d::<u8>(y, x)? == 255,
            3 => {
                let pixel = image.at_2d::<Vec3b>(y, x)?;
                pixel[0] == 255 && pixel[1] == 255 && pixel[2] == 255
            }
            4 => {
                let pixel = image.at_2d::<core::Vec4b>(y, x)?;
                pixel[0] == 255 && pixel[1] == 255 && pixel[2] == 255
            }
            _ => unreachable!(),
        };
        if white {
            count += 1;
        }
    }
    Ok(count)
}

pub fn apply_grass_dew_offset(
    image: &Mat,
    index_rects: &mut [Rect],
    avatar_rois: &mut [Rect],
) -> Result<bool, CvError> {
    if grass_dew_white_point_count(image, index_rects)? < 3 {
        return Ok(false);
    }
    for rect in index_rects.iter_mut().chain(avatar_rois.iter_mut()) {
        rect.y -= GRASS_DEW_OFFSET;
    }
    Ok(true)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActiveMethod {
    SingleSlot,
    WhiteBox,
    Edge,
    FourImageDiff,
    ArrowPending,
    ArrowTwoHit,
    Unknown,
}

#[derive(Debug, Clone)]
pub struct ActiveSlotEvidence {
    pub white_box: bool,
    pub white_box_ratio: f64,
    pub edge_white_ratio: f64,
    pub edge_black_pixels: u32,
}

#[derive(Debug, Clone)]
pub struct ActiveDetection {
    /// One-based slot number.
    pub index: Option<u8>,
    pub method: ActiveMethod,
    pub evidence: Vec<ActiveSlotEvidence>,
    pub votes: Vec<u8>,
    pub arrow: Option<CombatTemplateMatch>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AvatarActiveCheckContext {
    /// C# baseline is cumulative, not consecutive.
    pub active_index_by_arrow_count: [u32; 4],
    pub total_check_failed_count: u32,
}

impl AvatarActiveCheckContext {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn reset_failures_after_success_or_refresh(&mut self) {
        self.total_check_failed_count = 0;
    }
}

#[derive(Debug, Clone)]
pub struct ActiveCheckResult {
    /// C# compatible result: positive slot, `-1` unknown, `-2` retry without input.
    pub code: i32,
    pub detection: ActiveDetection,
    pub context: AvatarActiveCheckContext,
}

fn count_gray_range(image: &Mat, low: u8, high: u8) -> Result<u32, CvError> {
    require_gray(image, "灰度统计图")?;
    let mut mask = Mat::default();
    core::in_range(
        image,
        &Scalar::new(f64::from(low), 0.0, 0.0, 0.0),
        &Scalar::new(f64::from(high), 0.0, 0.0, 0.0),
        &mut mask,
    )?;
    Ok(core::count_non_zero(&mask)? as u32)
}

pub fn is_white_rect(image: &Mat) -> Result<bool, CvError> {
    require_gray(image, "编号框")?;
    let white = count_gray_range(image, 251, 255)?;
    let black_text = count_gray_range(image, 50, 54)?;
    Ok(f64::from(white + black_text) / (image.total() as f64) > 0.35)
}

pub fn calculate_white_edge_pixels_ratio(image: &Mat) -> Result<f64, CvError> {
    require_gray(image, "编号框边缘图")?;
    let (width, height) = (image.cols(), image.rows());
    let total = 2 * (width + height - 2);
    if total <= 0 {
        return Ok(0.0);
    }
    let mut white = 0;
    for x in 0..width {
        white += u32::from(*image.at_2d::<u8>(0, x)? == 255);
        if height > 1 {
            white += u32::from(*image.at_2d::<u8>(height - 1, x)? == 255);
        }
    }
    for y in 1..height.saturating_sub(1) {
        white += u32::from(*image.at_2d::<u8>(y, 0)? == 255);
        if width > 1 {
            white += u32::from(*image.at_2d::<u8>(y, width - 1)? == 255);
        }
    }
    Ok(f64::from(white) / f64::from(total))
}

fn active_evidence(image: &Mat) -> Result<ActiveSlotEvidence, CvError> {
    let white = count_gray_range(image, 251, 255)?;
    let black_text = count_gray_range(image, 50, 54)?;
    Ok(ActiveSlotEvidence {
        white_box: f64::from(white + black_text) / (image.total() as f64) > 0.35,
        white_box_ratio: f64::from(white + black_text) / (image.total() as f64),
        edge_white_ratio: calculate_white_edge_pixels_ratio(image)?,
        edge_black_pixels: count_gray_range(image, 50, 50)?,
    })
}

fn unknown_active(method: ActiveMethod, evidence: Vec<ActiveSlotEvidence>) -> ActiveDetection {
    ActiveDetection {
        index: None,
        method,
        evidence,
        votes: Vec::new(),
        arrow: None,
    }
}

pub fn find_active_index_by_edge_color(images: &[Mat]) -> Result<ActiveDetection, CvError> {
    if images.is_empty() || images.len() > 4 {
        return Err(CvError::InvalidImage("边缘识别需要 1..=4 张编号框".into()));
    }
    let size = images[0].size()?;
    let evidence = images
        .iter()
        .map(|image| {
            require_gray(image, "编号框边缘图")?;
            if image.size()? != size {
                return Err(CvError::InvalidImage("编号框尺寸必须一致".into()));
            }
            active_evidence(image)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let non_white: Vec<usize> = evidence
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (value.edge_white_ratio <= 0.5).then_some(index))
        .collect();
    if non_white.len() == 1 {
        return Ok(ActiveDetection {
            index: Some((non_white[0] + 1) as u8),
            method: ActiveMethod::Edge,
            evidence,
            votes: Vec::new(),
            arrow: None,
        });
    }
    if non_white.is_empty() {
        let non_black: Vec<usize> = evidence
            .iter()
            .enumerate()
            .filter_map(|(index, value)| (value.edge_black_pixels == 0).then_some(index))
            .collect();
        if non_black.len() == 1 {
            return Ok(ActiveDetection {
                index: Some((non_black[0] + 1) as u8),
                method: ActiveMethod::Edge,
                evidence,
                votes: Vec::new(),
                arrow: None,
            });
        }
    }
    Ok(unknown_active(ActiveMethod::Unknown, evidence))
}

fn four_image_votes(images: &[Mat]) -> Result<[u8; 4], CvError> {
    if images.len() != 4 {
        return Err(CvError::InvalidImage("四图差值必须提供四张图片".into()));
    }
    let size = images[0].size()?;
    for image in images {
        require_gray(image, "四图差值输入")?;
        if image.size()? != size {
            return Err(CvError::InvalidImage("四图差值的尺寸必须一致".into()));
        }
    }
    let mut votes = [0u8; 4];
    for i in 0..4 {
        let mut max_difference = 0u32;
        let mut candidate = None;
        for j in 0..4 {
            if i == j {
                continue;
            }
            let mut diff = Mat::default();
            core::absdiff(&images[i], &images[j], &mut diff)?;
            let difference = core::count_non_zero(&diff)? as u32;
            if difference > max_difference {
                max_difference = difference;
                candidate = Some(j);
            }
        }
        if let Some(j) = candidate {
            votes[j] += 1;
        }
    }
    Ok(votes)
}

/// C# voting algorithm, returning a zero-based index. Ties vote for the first
/// encountered image and all-identical images cast no vote.
pub fn find_most_different_image(images: &[Mat]) -> Result<Option<usize>, CvError> {
    Ok(four_image_votes(images)?
        .iter()
        .position(|count| *count >= 3))
}

pub fn find_active_index_by_color(gray: &Mat, rects: &[Rect]) -> Result<ActiveDetection, CvError> {
    require_gray(gray, "当前角色灰度图")?;
    if rects.is_empty() || rects.len() > 4 {
        return Err(CvError::InvalidImage(
            "当前角色识别需要 1..=4 个编号框".into(),
        ));
    }
    let mut images = Vec::with_capacity(rects.len());
    for rect in rects {
        if clipped_roi(gray, *rect) != Some(*rect) {
            return Err(CvError::InvalidImage(format!("编号框超出画面: {rect:?}")));
        }
        images.push(Mat::roi(gray, *rect)?.try_clone()?);
    }
    let evidence = images
        .iter()
        .map(active_evidence)
        .collect::<Result<Vec<_>, _>>()?;
    if images.len() == 1 {
        return Ok(ActiveDetection {
            index: Some(1),
            method: ActiveMethod::SingleSlot,
            evidence,
            votes: Vec::new(),
            arrow: None,
        });
    }
    let non_white: Vec<usize> = evidence
        .iter()
        .enumerate()
        .filter_map(|(index, value)| (!value.white_box).then_some(index))
        .collect();
    if non_white.len() == 1 {
        return Ok(ActiveDetection {
            index: Some((non_white[0] + 1) as u8),
            method: ActiveMethod::WhiteBox,
            evidence,
            votes: Vec::new(),
            arrow: None,
        });
    }
    let edge = find_active_index_by_edge_color(&images)?;
    if edge.index.is_some() {
        return Ok(edge);
    }
    if images.len() == 4 {
        let votes = four_image_votes(&images)?;
        return Ok(ActiveDetection {
            index: votes
                .iter()
                .position(|count| *count >= 3)
                .map(|index| (index + 1) as u8),
            method: ActiveMethod::FourImageDiff,
            evidence,
            votes: votes.to_vec(),
            arrow: None,
        });
    }
    Ok(unknown_active(ActiveMethod::Unknown, evidence))
}

pub fn active_index_from_arrow_rect(arrow: Rect, index_rects: &[Rect]) -> Option<u8> {
    if index_rects.is_empty() || index_rects.len() > 4 {
        return None;
    }
    let matches: Vec<u8> = index_rects
        .iter()
        .enumerate()
        .filter_map(|(index, rect)| {
            is_intersecting_y(arrow.y, arrow.height, rect.y, rect.height)
                .then_some((index + 1) as u8)
        })
        .collect();
    (matches.len() == 1).then_some(matches[0])
}

/// Stateful C#-compatible active check. The first arrow hit returns `-2`; the
/// second cumulative hit for that slot succeeds. Unknown frames do not reset
/// arrow counters, matching the approved baseline.
pub fn check_active_avatar_with_arrow(
    gray: &Mat,
    index_rects: &[Rect],
    arrow: Option<CombatTemplateMatch>,
    context: &mut AvatarActiveCheckContext,
) -> Result<ActiveCheckResult, CvError> {
    let mut color = find_active_index_by_color(gray, index_rects)?;
    color.arrow = arrow;
    if let Some(index) = color.index {
        context.total_check_failed_count = 0;
        return Ok(ActiveCheckResult {
            code: i32::from(index),
            detection: color,
            context: context.clone(),
        });
    }
    let arrow_index = arrow.and_then(|value| active_index_from_arrow_rect(value.rect, index_rects));
    if let Some(index) = arrow_index {
        let counts = &mut context.active_index_by_arrow_count[usize::from(index) - 1];
        *counts = counts.saturating_add(1);
        if *counts >= 2 {
            context.total_check_failed_count = 0;
            return Ok(ActiveCheckResult {
                code: i32::from(index),
                detection: ActiveDetection {
                    index: Some(index),
                    method: ActiveMethod::ArrowTwoHit,
                    evidence: color.evidence,
                    votes: Vec::new(),
                    arrow,
                },
                context: context.clone(),
            });
        }
        return Ok(ActiveCheckResult {
            code: -2,
            detection: ActiveDetection {
                index: None,
                method: ActiveMethod::ArrowPending,
                evidence: color.evidence,
                votes: Vec::new(),
                arrow,
            },
            context: context.clone(),
        });
    }
    context.total_check_failed_count = context.total_check_failed_count.saturating_add(1);
    let mut detection = unknown_active(ActiveMethod::Unknown, color.evidence);
    detection.arrow = arrow;
    Ok(ActiveCheckResult {
        code: -1,
        detection,
        context: context.clone(),
    })
}

pub fn index_rect_refresh_eligible(
    failed_count: u32,
    observed_index_count: usize,
    expected_team_len: usize,
) -> bool {
    failed_count > 0
        && failed_count < 10
        && failed_count.is_multiple_of(3)
        && (1..=4).contains(&expected_team_len)
        && observed_index_count == expected_team_len
}

#[derive(Debug, Clone)]
pub struct IndexRectRefresh {
    pub accepted: bool,
    pub previous: Vec<Rect>,
    pub replacement: Vec<Rect>,
    pub source: LayoutSource,
    pub reason: Option<String>,
}

/// Refresh only after dynamic discovery, never from a fixed fallback. The
/// caller owns side-avatar ROI refresh and failure-image logging.
pub fn refresh_index_rects(
    current: &mut [Rect],
    layout: &CombatLayout,
) -> Result<IndexRectRefresh, CvError> {
    let previous = current.to_vec();
    let reject = |reason: String| IndexRectRefresh {
        accepted: false,
        previous: previous.clone(),
        replacement: layout.index_rects.clone(),
        source: layout.source,
        reason: Some(reason),
    };
    if current.is_empty() || current.len() > 4 {
        return Ok(reject("当前队伍编号框数量无效".into()));
    }
    if layout.source == LayoutSource::FixedFallback {
        return Ok(reject("固定布局不能用于刷新动态编号框".into()));
    }
    if current.len() != layout.index_rects.len() {
        return Ok(reject(format!(
            "重新识别到的角色数量与之前不一致: {} -> {}",
            current.len(),
            layout.index_rects.len()
        )));
    }
    current.copy_from_slice(&layout.index_rects);
    Ok(IndexRectRefresh {
        accepted: true,
        previous,
        replacement: layout.index_rects.clone(),
        source: layout.source,
        reason: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::{core::CV_8UC3, prelude::MatExprTraitConst};

    fn gray_mat(width: i32, height: i32, value: u8) -> Mat {
        let mut mat = Mat::zeros(height, width, CV_8UC1)
            .unwrap()
            .to_mat()
            .unwrap();
        mat.set_to(&Scalar::all(f64::from(value)), &core::no_array())
            .unwrap();
        mat
    }

    fn paste(target: &mut Mat, source: &Mat, x: i32, y: i32) {
        let mut roi = Mat::roi_mut(target, Rect::new(x, y, source.cols(), source.rows())).unwrap();
        source.copy_to(&mut roi).unwrap();
    }

    fn index_rects(count: usize) -> Vec<Rect> {
        (0..count)
            .map(|slot| Rect::new(100, 100 + slot as i32 * 96, 28, 24))
            .collect()
    }

    #[test]
    fn scale_and_rect_geometry_use_csharp_truncation() {
        assert_eq!(csharp_scale(91.0, 0.7), 63);
        assert_eq!(csharp_scale(47.0, 0.7), 32);
        assert_eq!(csharp_scale(82.0, 0.7), 57);
        assert_eq!(csharp_trunc(-194.0 * 0.7), -135);
        assert_eq!(asset_scale(3840, 2160), 1.0);
        assert_eq!(asset_scale(1280, 720), 2.0 / 3.0);
        let known = Rect::new(1200, 200, 18, 16);
        assert_eq!(
            index_rect_from_known_index_rect(2, known, 4, 0.7).unwrap(),
            Rect::new(1200, 334, 18, 16)
        );
        assert_eq!(
            avatar_side_icon_rect(known, 0.7).unwrap(),
            Rect::new(1137, 168, 57, 57)
        );
        assert_eq!(
            avatar_ocr_rect(known, 0.7).unwrap(),
            Rect::new(1032, 184, 168, 48)
        );
        let rois = combat_rois(1280, 720, 2.0 / 3.0).unwrap();
        assert_eq!(rois.index_search, Rect::new(1237, 103, 23, 400));
        assert_eq!(rois.e_classify, Rect::new(1106, 634, 54, 54));
        assert_eq!(rois.player_marker.width, 102);
        assert!(scaled_rect(0.0, 0.0, 1.0, 1.0, 0.0).is_err());
    }

    #[test]
    fn multiplayer_control_table_matches_csharp() {
        let cases = [
            (false, false, 1, 4),
            (true, true, 1, 4),
            (true, true, 2, 2),
            (true, true, 3, 2),
            (true, true, 4, 1),
            (true, false, 2, 2),
            (true, false, 3, 1),
            (true, false, 4, 1),
        ];
        for (multi, host, players, expected) in cases {
            let status = MultiGameStatus {
                is_in_multi_game: multi,
                is_host: host,
                player_count: players,
            };
            assert_eq!(status.max_control_avatar_count().unwrap(), expected);
        }
        assert!(
            MultiGameStatus {
                is_in_multi_game: true,
                is_host: false,
                player_count: 1,
            }
            .max_control_avatar_count()
            .is_err()
        );
        assert!(MultiGameStatus::from_player_markers(4, false).is_err());
        assert_eq!(
            MultiGameStatus::from_player_markers(0, false).unwrap(),
            MultiGameStatus::default()
        );
        assert_eq!(
            MultiGameStatus::from_player_markers(0, true)
                .unwrap()
                .player_count,
            1
        );
    }

    #[test]
    fn reconstruction_validates_continuous_tail_and_arrow_intersection() {
        let rect = Rect::new(100, 200, 28, 24);
        let arrow = Rect::new(226, 394, 14, 17);
        let complete = reconstruct_index_rects(
            &[Some(rect), Some(Rect::new(100, 296, 28, 24)), None, None],
            Some(arrow),
            1.0,
            2,
        )
        .unwrap();
        assert_eq!(complete.source, LayoutSource::DynamicComplete);
        assert_eq!(complete.index_rects.len(), 2);

        let matches = [Some(rect), None, Some(Rect::new(100, 392, 28, 24)), None];
        let arrow = Rect::new(226, 300, 14, 17);
        let result = reconstruct_index_rects(&matches, Some(arrow), 1.0, 4).unwrap();
        assert_eq!(result.index_rects.len(), 3);
        assert_eq!(result.reconstructed, vec![false, true, false]);
        assert_eq!(result.source, LayoutSource::DynamicArrowReconstruction);
        assert!(reconstruct_index_rects(&matches, None, 1.0, 4).is_err());
        assert!(reconstruct_index_rects(&matches, Some(arrow), 1.0, 2).is_err());

        let single = reconstruct_index_rects(&[None; 4], Some(arrow), 1.0, 4).unwrap();
        assert_eq!(
            single.index_rects,
            vec![index_rect_from_current_avatar_flag(arrow, 1.0).unwrap()]
        );
        assert_eq!(single.source, LayoutSource::DynamicSingleAvatar);
        assert!(has_continuous_tail(&[Some(rect), Some(rect), None, None]));
        assert!(!has_continuous_tail(&[Some(rect), None, Some(rect), None]));
    }

    #[test]
    fn fixed_layouts_preserve_every_csharp_table_entry() {
        let single = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
        assert_eq!(single.index_rects[0], Rect::new(1859, 256, 28, 24));
        assert_eq!(single.avatar_rois[3], Rect::new(1765, 500, 76, 76));
        for (host, players, index_y, avatar_y, count) in [
            (true, 2, 412, 375, 2),
            (true, 3, 459, 375, 2),
            (true, 4, 552, 515, 1),
            (false, 2, 412, 375, 2),
            (false, 3, 412, 475, 1),
            (false, 4, 507, 515, 1),
        ] {
            let status = MultiGameStatus {
                is_in_multi_game: true,
                is_host: host,
                player_count: players,
            };
            let layout = fixed_combat_layout(status, BASE_WIDTH, 1.0).unwrap();
            assert_eq!(layout.index_rects.len(), count);
            assert_eq!(layout.index_rects[0].y, index_y);
            assert_eq!(layout.avatar_rois[0].y, avatar_y);
        }
    }

    #[test]
    fn grass_dew_requires_three_exact_white_points_and_shifts_fourteen_pixels() {
        let mut image = Mat::zeros(700, 500, CV_8UC3).unwrap().to_mat().unwrap();
        let mut indexes = (0..3)
            .map(|slot| Rect::new(100, 100 + slot * 100, 28, 24))
            .collect::<Vec<_>>();
        let mut avatars = (0..3)
            .map(|slot| Rect::new(50, 80 + slot * 100, 76, 76))
            .collect::<Vec<_>>();
        for rect in indexes.iter().take(2) {
            *image.at_2d_mut::<Vec3b>(rect.y - 5, rect.x + 2).unwrap() = Vec3b::all(255);
        }
        assert!(!apply_grass_dew_offset(&image, &mut indexes, &mut avatars).unwrap());
        *image
            .at_2d_mut::<Vec3b>(indexes[2].y - 5, indexes[2].x + 2)
            .unwrap() = Vec3b::all(255);
        assert!(apply_grass_dew_offset(&image, &mut indexes, &mut avatars).unwrap());
        assert_eq!(indexes[0].y, 86);
        assert_eq!(avatars[0].y, 66);
        assert_eq!(
            grass_dew_white_point_count(&image, &[Rect::new(-3, 0, 28, 24)]).unwrap(),
            0
        );
    }

    #[test]
    fn active_single_white_box_and_edge_methods_are_deterministic() {
        let mut gray = gray_mat(400, 500, 100);
        let mut rects = index_rects(1);
        assert_eq!(
            find_active_index_by_color(&gray, &rects).unwrap().method,
            ActiveMethod::SingleSlot
        );

        rects = index_rects(3);
        for rect in &rects {
            let mut roi = Mat::roi_mut(&mut gray, *rect).unwrap();
            roi.set_to(&Scalar::all(255.0), &core::no_array()).unwrap();
        }
        Mat::roi_mut(&mut gray, rects[1])
            .unwrap()
            .set_to(&Scalar::all(100.0), &core::no_array())
            .unwrap();
        let result = find_active_index_by_color(&gray, &rects).unwrap();
        assert_eq!(result.index, Some(2));
        assert_eq!(result.method, ActiveMethod::WhiteBox);

        let mut edge_images: Vec<Mat> = (0..3).map(|_| gray_mat(28, 24, 100)).collect();
        for image in &mut edge_images[..2] {
            for x in 0..28 {
                *image.at_2d_mut::<u8>(0, x).unwrap() = 255;
                *image.at_2d_mut::<u8>(23, x).unwrap() = 255;
            }
            for y in 0..24 {
                *image.at_2d_mut::<u8>(y, 0).unwrap() = 255;
                *image.at_2d_mut::<u8>(y, 27).unwrap() = 255;
            }
        }
        let result = find_active_index_by_edge_color(&edge_images).unwrap();
        assert_eq!(result.index, Some(3));
        assert_eq!(result.method, ActiveMethod::Edge);
        assert!(is_white_rect(&gray_mat(28, 24, 255)).unwrap());
        assert!(!is_white_rect(&gray_mat(28, 24, 100)).unwrap());
    }

    #[test]
    fn all_white_edges_require_a_unique_slot_without_black_text() {
        let mut images: Vec<Mat> = (0..3).map(|_| gray_mat(20, 20, 100)).collect();
        for image in &mut images {
            for x in 0..20 {
                *image.at_2d_mut::<u8>(0, x).unwrap() = 255;
                *image.at_2d_mut::<u8>(19, x).unwrap() = 255;
            }
            for y in 0..20 {
                *image.at_2d_mut::<u8>(y, 0).unwrap() = 255;
                *image.at_2d_mut::<u8>(y, 19).unwrap() = 255;
            }
        }
        *images[0].at_2d_mut::<u8>(5, 5).unwrap() = 50;
        *images[1].at_2d_mut::<u8>(5, 5).unwrap() = 50;
        assert_eq!(
            find_active_index_by_edge_color(&images).unwrap().index,
            Some(3)
        );
        *images[2].at_2d_mut::<u8>(5, 5).unwrap() = 50;
        assert_eq!(
            find_active_index_by_edge_color(&images).unwrap().index,
            None
        );
    }

    #[test]
    fn four_image_difference_uses_votes_and_rejects_ties() {
        let mut images = vec![gray_mat(20, 20, 100); 4];
        images[2]
            .set_to(&Scalar::all(110.0), &core::no_array())
            .unwrap();
        assert_eq!(find_most_different_image(&images).unwrap(), Some(2));
        let mut gray = gray_mat(400, 500, 100);
        for (slot, image) in images.iter().enumerate() {
            paste(&mut gray, image, 100, 100 + slot as i32 * 96);
        }
        assert_eq!(
            find_active_index_by_color(&gray, &index_rects(4))
                .unwrap()
                .index,
            Some(3)
        );
        let identical = vec![gray_mat(20, 20, 100); 4];
        assert_eq!(find_most_different_image(&identical).unwrap(), None);
        assert!(find_most_different_image(&identical[..3]).is_err());
    }

    #[test]
    fn arrow_two_hit_is_cumulative_and_preserves_retry_sentinel() {
        let gray = gray_mat(400, 500, 100);
        let rects = index_rects(3);
        let arrow = CombatTemplateMatch {
            rect: Rect::new(150, 196, 14, 17),
            score: 0.99,
        };
        let mut context = AvatarActiveCheckContext::default();
        let first =
            check_active_avatar_with_arrow(&gray, &rects, Some(arrow), &mut context).unwrap();
        assert_eq!(first.code, -2);
        assert_eq!(first.detection.method, ActiveMethod::ArrowPending);
        let unknown = check_active_avatar_with_arrow(&gray, &rects, None, &mut context).unwrap();
        assert_eq!(unknown.code, -1);
        assert_eq!(context.total_check_failed_count, 1);
        let second =
            check_active_avatar_with_arrow(&gray, &rects, Some(arrow), &mut context).unwrap();
        assert_eq!(second.code, 2);
        assert_eq!(second.detection.method, ActiveMethod::ArrowTwoHit);
        assert_eq!(second.detection.arrow.unwrap().score, 0.99);
        assert_eq!(context.total_check_failed_count, 0);
        assert_eq!(context.active_index_by_arrow_count[1], 2);
        assert_eq!(
            active_index_from_arrow_rect(Rect::new(0, 0, 10, 500), &rects),
            None
        );
    }

    #[test]
    fn refresh_eligibility_and_refresh_are_fail_closed() {
        for count in [3, 6, 9] {
            assert!(index_rect_refresh_eligible(count, 4, 4));
        }
        for count in [0, 1, 2, 4, 10, 12] {
            assert!(!index_rect_refresh_eligible(count, 4, 4));
        }
        assert!(!index_rect_refresh_eligible(3, 3, 4));
        assert!(!index_rect_refresh_eligible(3, 0, 0));
        let mut current = index_rects(4);
        let mut layout = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
        assert!(!refresh_index_rects(&mut current, &layout).unwrap().accepted);
        layout.source = LayoutSource::DynamicArrowReconstruction;
        layout.index_rects[0].y -= 14;
        assert!(refresh_index_rects(&mut current, &layout).unwrap().accepted);
        assert_eq!(current[0].y, layout.index_rects[0].y);
        layout.index_rects.pop();
        assert!(!refresh_index_rects(&mut current, &layout).unwrap().accepted);
    }

    #[test]
    fn embedded_templates_match_synthetic_gray_frames_and_count_players() {
        let matcher = CombatTemplateMatcher::new().unwrap();
        let mut gray = gray_mat(1920, 1080, 0);
        paste(&mut gray, &matcher.index[0], 1859, 256);
        paste(&mut gray, &matcher.index[1], 1859, 352);
        paste(&mut gray, &matcher.arrow, 1740, 340);
        let matches = matcher.find_index_matches(&gray, 1.0).unwrap();
        assert_eq!(
            matches[0].unwrap().rect,
            Rect::new(1859, 256, matcher.index[0].cols(), matcher.index[0].rows())
        );
        assert_eq!(matches[1].unwrap().rect.y, 352);
        assert!(matcher.find_active_arrow(&gray, 1.0).unwrap().is_some());
        let layout = matcher
            .discover_dynamic_layout(&gray, MultiGameStatus::default(), 1.0)
            .unwrap();
        assert_eq!(layout.index_rects.len(), 2);
        assert_eq!(
            layout.avatar_rois[0],
            avatar_side_icon_rect(layout.index_rects[0], 1.0).unwrap()
        );

        let mut multiplayer = gray_mat(1920, 1080, 0);
        paste(&mut multiplayer, &matcher.p, 1800, 300);
        paste(&mut multiplayer, &matcher.p, 1800, 400);
        paste(&mut multiplayer, &matcher.one_p, 20, 20);
        let detected = matcher.detect_multiplayer(&multiplayer).unwrap();
        assert_eq!(detected.p_matches.len(), 2);
        assert_eq!(detected.status.player_count, 3);
        assert!(detected.status.is_host);
    }

    #[test]
    fn dynamic_reconstruction_and_fixed_grass_fallback_work_end_to_end() {
        let matcher = CombatTemplateMatcher::new().unwrap();
        let mut gray = gray_mat(1920, 1080, 0);
        paste(&mut gray, &matcher.index[0], 1859, 256);
        paste(&mut gray, &matcher.index[2], 1859, 448);
        // The arrow vertically intersects the missing slot's index box.
        paste(&mut gray, &matcher.arrow, 1733, 352);
        let layout = matcher
            .discover_dynamic_layout(&gray, MultiGameStatus::default(), 1.0)
            .unwrap();
        assert_eq!(layout.source, LayoutSource::DynamicArrowReconstruction);
        assert_eq!(layout.index_rects.len(), 3);
        assert_eq!(layout.reconstructed, vec![false, true, false]);
        assert_eq!(layout.index_rects[1].y, 352);

        let mut fallback_frame = gray_mat(1920, 1080, 0);
        let fixed = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
        for rect in fixed.index_rects.iter().take(3) {
            *fallback_frame
                .at_2d_mut::<u8>(rect.y - 5, rect.x + 2)
                .unwrap() = 255;
        }
        let fallback = matcher
            .discover_layout_or_fixed(&fallback_frame, MultiGameStatus::default(), 1.0)
            .unwrap();
        assert_eq!(fallback.source, LayoutSource::FixedFallback);
        assert!(fallback.grass_dew_offset_applied);
        assert!(fallback.fallback_reason.is_some());
        assert_eq!(fallback.index_rects[0].y, 242);
        assert_eq!(fallback.avatar_rois[0].y, 211);
        assert_eq!(
            fallback.ocr_rois[0],
            avatar_ocr_rect(fallback.index_rects[0], 1.0).unwrap()
        );
    }

    #[test]
    fn embedded_templates_match_at_scaled_resolution() {
        let matcher = CombatTemplateMatcher::new().unwrap();
        let scale = asset_scale(1280, 720);
        let template = resize_template(&matcher.index[0], scale).unwrap();
        let mut gray = gray_mat(1280, 720, 0);
        paste(
            &mut gray,
            &template,
            csharp_scale(1859.0, scale),
            csharp_scale(256.0, scale),
        );
        let matches = matcher.find_index_matches(&gray, scale).unwrap();
        assert_eq!(matches[0].unwrap().rect.x, csharp_scale(1859.0, scale));
        assert_eq!(matches[0].unwrap().rect.y, csharp_scale(256.0, scale));
        assert_eq!(matches[0].unwrap().rect.width, template.cols());
    }

    #[test]
    fn arrow_binary_threshold_is_exact_and_invalid_mats_are_rejected() {
        let mut binary = Mat::default();
        let image = gray_mat(2, 1, 199);
        threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
        assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 0);
        let image = gray_mat(2, 1, 200);
        threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
        // OpenCV THRESH_BINARY uses `value > threshold`, including at 200.
        assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 0);
        let image = gray_mat(2, 1, 201);
        threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
        assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 255);
        assert!(calculate_white_edge_pixels_ratio(&Mat::default()).is_err());
        assert!(find_active_index_by_color(&gray_mat(10, 10, 0), &[]).is_err());
        assert_eq!(
            calculate_white_edge_pixels_ratio(&gray_mat(1, 1, 255)).unwrap(),
            0.0
        );
    }
}
