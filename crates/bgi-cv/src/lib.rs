pub mod artifact_salvage;
pub mod assets;
pub mod attribute_page;
pub mod auto_pick_templates;
pub mod auto_wood_templates;
pub mod chest_templates;
pub mod combat_templates;
pub mod expedition;
pub mod fishing_templates;
pub mod image;
pub mod matchers;
pub mod math_loc;
pub mod orientation;
pub mod quick_triggers;
pub mod reward_templates;
pub mod sift_map;
pub mod sparse_tile;
pub mod teyvat_minimap;
pub mod ui_templates;

pub use image::{
    CvImage, ImageError, ImageFormat, ImageView, MinMaxLoc, OwnedImage, PixelRect, color_code,
    crop_roi_to_bgr_owned, hsv_white_mask_view, rgb_in_range_connected_rects_4_view,
    rgb_in_range_mask_view, with_mat_view,
};
pub use teyvat_minimap::{LayerLoadScope, MapLocConfig, MapMemoryStats, MapPerfPreset};

/// 设置 OpenCV 内部线程池线程数并返回实际生效值。
pub fn set_num_threads(n: i32) -> Result<i32, CvError> {
    opencv::core::set_num_threads(n)?;
    Ok(opencv::core::get_num_threads()?)
}

use thiserror::Error;

#[derive(Debug, Error)]
pub enum CvError {
    #[error("图像参数无效: {0}")]
    InvalidImage(String),
    #[error("视觉匹配失败: {0}")]
    MatchFailed(String),
    #[error("I/O 失败: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON 解析失败: {0}")]
    Json(#[from] serde_json::Error),
    #[error("OpenCV 错误: {0}")]
    OpenCv(String),
}

impl From<opencv::Error> for CvError {
    fn from(value: opencv::Error) -> Self {
        Self::OpenCv(value.message)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MatchPoint {
    pub x: f64,
    pub y: f64,
    pub score: f64,
}
