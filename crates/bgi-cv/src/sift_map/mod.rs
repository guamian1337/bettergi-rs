mod bigmap;
mod coord;
mod minimap;
mod submap;
#[cfg(test)]
mod tests;

pub use bigmap::{BigMapRectMatch, BigMapSiftMatcher};
pub use coord::{
    BIGMAP_256_SCALE_TO_2048, SceneMapKind, SubMapSpec, TEYVAT_BLOCK_WIDTH_2048, TEYVAT_MAP_COLS,
    TEYVAT_MAP_LEFT_COLS, TEYVAT_MAP_ROWS, TEYVAT_MAP_UP_ROWS_15, TEYVAT_MAP_UP_ROWS_19,
    TeyvatCoordTransform,
};
pub use minimap::MiniMapSiftLocalizer;
pub use submap::SubMapSiftMatcher;

use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use opencv::core::{CV_32FC1, Mat, MatTraitConst, Point2f};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};

use crate::CvError;

/// Loads BetterGI's raw binary `*_SIFT.kp.bin` (28-byte `cv::KeyPoint` records) safely.
pub fn load_keypoint_points_bin(kp_path: impl AsRef<Path>) -> Result<Vec<Point2f>, CvError> {
    const KP_RECORD_BYTES: usize = 28;
    let bytes = fs::read(kp_path)?;
    if bytes.is_empty() || bytes.len() % KP_RECORD_BYTES != 0 {
        return Err(CvError::InvalidImage(format!(
            "KeyPoint 二进制大小 {} 不是 {KP_RECORD_BYTES} 的整数倍",
            bytes.len(),
        )));
    }
    let mut pts = Vec::with_capacity(bytes.len() / KP_RECORD_BYTES);
    for chunk in bytes.as_chunks::<KP_RECORD_BYTES>().0 {
        let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        pts.push(Point2f::new(x, y));
    }
    Ok(pts)
}

pub fn load_descriptors_png_u8(mat_path: impl AsRef<Path>) -> Result<Mat, CvError> {
    let path_str = mat_path.as_ref().to_string_lossy();
    let img = imread(&*path_str, IMREAD_GRAYSCALE)?;
    if img.empty() {
        return Err(CvError::InvalidImage(format!(
            "无法加载 SIFT 描述符图像: {path_str}"
        )));
    }
    Ok(img)
}

pub fn load_descriptors_png(mat_path: impl AsRef<Path>) -> Result<Mat, CvError> {
    let img = load_descriptors_png_u8(mat_path)?;
    let mut f32_mat = Mat::default();
    img.convert_to(&mut f32_mat, CV_32FC1, 1.0, 0.0)?;
    Ok(f32_mat)
}

fn detect_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut bytes = [0u8; 24];
    file.read_exact(&mut bytes).ok()?;
    if &bytes[0..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

pub(self) fn infer_teyvat_coord_transform(map_dir: &Path, train_pts: &[Point2f]) -> TeyvatCoordTransform {
    let map_256_path = map_dir.join("Teyvat_0_256.png");
    let map_rows = if let Some((_, h)) = detect_png_dimensions(&map_256_path) {
        ((h as i32) + 128) / 256
    } else {
        let max_y = train_pts.iter().map(|p| p.y).fold(0.0f32, f32::max);
        if max_y <= 3900.0 { 15 } else { TEYVAT_MAP_ROWS }
    };

    let up_rows = if map_rows <= 15 {
        TEYVAT_MAP_UP_ROWS_15
    } else if map_rows >= 19 {
        TEYVAT_MAP_UP_ROWS_19
    } else {
        // Fallback linear shift (256px row = 1 row above/below): keep anchor consistent.
        TEYVAT_MAP_UP_ROWS_15 + (map_rows - 15)
    };
    TeyvatCoordTransform::for_up_rows(up_rows)
}
