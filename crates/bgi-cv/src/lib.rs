pub mod artifact_salvage;
pub mod assets;
pub mod attribute_page;
pub mod auto_pick_templates;
pub mod auto_wood_templates;
pub mod chest_templates;
pub mod combat_templates;
pub mod expedition;
pub mod fishing_templates;
pub mod matchers;
pub mod orientation;
pub mod quick_triggers;
pub mod reward_cards;
pub mod reward_templates;
pub mod sift_map;
pub mod sparse_tile;
pub mod teyvat_minimap;
pub mod ui_templates;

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
