use opencv::core::Rect;

use crate::CvError;

use super::{
    INDEX_VERTICAL_DISTANCE, csharp_scale, csharp_trunc, right_anchored_rect, valid_scale,
};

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
    pub index_search: Rect,
    pub arrow_search: Rect,
    pub player_marker: Rect,
    pub host_marker: Rect,
    pub e_cooldown: Rect,
    pub e_classify: Rect,
    pub q_classify: Rect,
}

impl CombatLayout {
    /// 返回与 `index_rects` 槽位下标一一对应的 `Option<PixelRect>`（越界/非正矩形保留为 `None`，避免错位）。
    pub fn index_pixel_rects(&self) -> Vec<Option<crate::PixelRect>> {
        self.index_rects
            .iter()
            .copied()
            .map(crate::image::cv_rect_to_pixel_rect)
            .collect()
    }

    /// 返回与 `avatar_rois` 槽位下标一一对应的 `Option<PixelRect>`（避免后续槽位错位）。
    pub fn avatar_pixel_rois(&self) -> Vec<Option<crate::PixelRect>> {
        self.avatar_rois
            .iter()
            .copied()
            .map(crate::image::cv_rect_to_pixel_rect)
            .collect()
    }

    /// 返回与 `ocr_rois` 槽位下标一一对应的 `Option<PixelRect>`（避免后续槽位错位）。
    pub fn ocr_pixel_rois(&self) -> Vec<Option<crate::PixelRect>> {
        self.ocr_rois
            .iter()
            .copied()
            .map(crate::image::cv_rect_to_pixel_rect)
            .collect()
    }
}

/// [`CombatRois`] 的无 OpenCV [`crate::PixelRect`] 镜像，供不依赖 `opencv` 的调用方使用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CombatRoisPixel {
    pub index_search: crate::PixelRect,
    pub arrow_search: crate::PixelRect,
    pub player_marker: crate::PixelRect,
    pub host_marker: crate::PixelRect,
    pub e_cooldown: crate::PixelRect,
    pub e_classify: crate::PixelRect,
    pub q_classify: crate::PixelRect,
}

/// [`combat_rois`] 的无 OpenCV [`CombatRoisPixel`] 变体。
pub fn combat_rois_pixel(
    width: i32,
    height: i32,
    scale: f64,
) -> Result<CombatRoisPixel, CvError> {
    let rois = combat_rois(width, height, scale)?;
    let conv = |name: &str, r: Rect| {
        crate::image::cv_rect_to_pixel_rect(r)
            .ok_or_else(|| CvError::InvalidImage(format!("战斗 ROI {name} 无效: {r:?}")))
    };
    Ok(CombatRoisPixel {
        index_search: conv("index_search", rois.index_search)?,
        arrow_search: conv("arrow_search", rois.arrow_search)?,
        player_marker: conv("player_marker", rois.player_marker)?,
        host_marker: conv("host_marker", rois.host_marker)?,
        e_cooldown: conv("e_cooldown", rois.e_cooldown)?,
        e_classify: conv("e_classify", rois.e_classify)?,
        q_classify: conv("q_classify", rois.q_classify)?,
    })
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
        index_search: right_anchored_rect(width, 65.0, 155.0, 35.0, 600.0, scale)?,
        arrow_search: right_anchored_rect(width, 240.0, 155.0, 210.0, 600.0, scale)?,
        player_marker,
        host_marker,
        e_cooldown: bottom_anchored_rect(width, height, 241.0, 97.0, 41.0, 18.0, scale)?,
        e_classify: bottom_anchored_rect(width, height, 262.0, 130.0, 82.0, 82.0, scale)?,
        q_classify: bottom_anchored_rect(width, height, 172.0, 166.0, 137.0, 137.0, scale)?,
    })
}

pub(crate) fn index_rect_from_known_index_rect(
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

pub(crate) fn index_rect_from_current_avatar_flag(arrow_rect: Rect, scale: f64) -> Result<Rect, CvError> {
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

pub(crate) fn has_continuous_tail(rects: &[Option<Rect>]) -> bool {
    match rects.iter().position(Option::is_none) {
        None => true,
        Some(first_null) => rects[first_null..].iter().all(Option::is_none),
    }
}

/// Arrow-assisted reconstruction of Index1..4. Missing slots are filled only
/// where the known vertical spacing intersects the active-avatar arrow.
pub(crate) fn reconstruct_index_rects(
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

pub(crate) fn fixed_combat_layout(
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
