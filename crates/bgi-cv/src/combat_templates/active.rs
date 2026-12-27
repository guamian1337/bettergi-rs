use opencv::core::{self, Mat, MatTraitConst, Rect, Scalar, Vec3b};

use crate::CvError;

use super::layout::{CombatLayout, CombatTemplateMatch, LayoutSource, is_intersecting_y};
use super::matcher::{clipped_roi, require_gray};
use super::GRASS_DEW_OFFSET;

pub(crate) fn grass_dew_white_point_count(image: &Mat, index_rects: &[Rect]) -> Result<usize, CvError> {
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

pub(crate) fn apply_grass_dew_offset(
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

/// 零拷贝视图入口：判断编号框灰度图是否为白色选中态。
pub fn is_white_rect_view(image: crate::ImageView<'_>) -> Result<bool, CvError> {
    crate::with_mat_view(image, is_white_rect)
}

pub(crate) fn is_white_rect(image: &Mat) -> Result<bool, CvError> {
    require_gray(image, "编号框")?;
    let white = count_gray_range(image, 251, 255)?;
    let black_text = count_gray_range(image, 50, 54)?;
    Ok(f64::from(white + black_text) / (image.total() as f64) > 0.35)
}

pub(crate) fn calculate_white_edge_pixels_ratio(image: &Mat) -> Result<f64, CvError> {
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

pub(crate) fn find_active_index_by_edge_color(images: &[Mat]) -> Result<ActiveDetection, CvError> {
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
#[cfg(test)]
pub(crate) fn find_most_different_image(images: &[Mat]) -> Result<Option<usize>, CvError> {
    Ok(four_image_votes(images)?
        .iter()
        .position(|count| *count >= 3))
}

pub(crate) fn find_active_index_by_color(gray: &Mat, rects: &[Rect]) -> Result<ActiveDetection, CvError> {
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

pub(crate) fn active_index_from_arrow_rect(arrow: Rect, index_rects: &[Rect]) -> Option<u8> {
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
pub(crate) fn check_active_avatar_with_arrow(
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
