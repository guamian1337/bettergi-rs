//! Combat-side avatar templates and layout/active-slot recognition.
//!
//! Coordinates follow the C# `PartyAvatarSideIndexHelper` / `AutoFightAssets`
//! baseline. Slots and returned active indices are one-based; internal vote and
//! reconstruction arrays are zero-based. This module deliberately performs no
//! OCR and no model inference.


mod active;
mod layout;
mod matcher;
mod skill_state;
#[cfg(test)]
mod tests;

pub use active::*;
pub use layout::*;
pub use matcher::*;
pub use skill_state::*;

use opencv::core::Rect;

use crate::CvError;

pub const BASE_WIDTH: i32 = 1920;
pub const BASE_HEIGHT: i32 = 1080;
pub const INDEX_MATCH_THRESHOLD: f64 = 0.8;
pub const P_MATCH_THRESHOLD: f64 = 0.785;
pub const ARROW_BINARY_THRESHOLD: u8 = 200;
pub const INDEX_VERTICAL_DISTANCE: f64 = 96.0;
pub const GRASS_DEW_OFFSET: i32 = 14;

pub(super) const INDEX_1_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/index_1.png");
pub(super) const INDEX_2_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/index_2.png");
pub(super) const INDEX_3_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/index_3.png");
pub(super) const INDEX_4_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/index_4.png");
pub(super) const ARROW_PNG: &[u8] =
    include_bytes!("../../../../assets/Templates/Combat/current_avatar_threshold.png");
pub(super) const P_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/p.png");
pub(super) const ONE_P_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/1p.png");
pub(super) const CONFIRM_PNG: &[u8] = include_bytes!("../../../../assets/Templates/Combat/confirm.png");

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

pub(super) fn valid_scale(scale: f64) -> Result<(), CvError> {
    if scale.is_finite() && scale > 0.0 {
        Ok(())
    } else {
        Err(CvError::InvalidImage(format!(
            "战斗素材缩放比例无效: {scale}"
        )))
    }
}

#[cfg(test)]
pub(crate) fn scaled_rect(x: f64, y: f64, width: f64, height: f64, scale: f64) -> Result<Rect, CvError> {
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

pub(super) fn right_anchored_rect(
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
