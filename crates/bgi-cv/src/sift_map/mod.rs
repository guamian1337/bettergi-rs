mod bigmap;
mod coord;
mod hivf;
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

/// Loads BetterGI's raw binary `*_SIFT.kp.bin` coordinates along with each keypoint's `response`
/// (bytes `[16..20]`) for density-aware thinning.
pub fn load_keypoints_with_response_bin(
    kp_path: impl AsRef<Path>,
) -> Result<(Vec<Point2f>, Vec<f32>), CvError> {
    const KP_RECORD_BYTES: usize = 28;
    let bytes = fs::read(kp_path)?;
    if bytes.is_empty() || bytes.len() % KP_RECORD_BYTES != 0 {
        return Err(CvError::InvalidImage(format!(
            "KeyPoint 二进制大小 {} 不是 {KP_RECORD_BYTES} 的整数倍",
            bytes.len(),
        )));
    }
    let count = bytes.len() / KP_RECORD_BYTES;
    let mut pts = Vec::with_capacity(count);
    let mut responses = Vec::with_capacity(count);
    for chunk in bytes.as_chunks::<KP_RECORD_BYTES>().0 {
        let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let response = f32::from_le_bytes([chunk[16], chunk[17], chunk[18], chunk[19]]);
        pts.push(Point2f::new(x, y));
        responses.push(response);
    }
    Ok((pts, responses))
}

/// Loads BetterGI's raw binary `*_SIFT.kp.bin` coordinates along with each keypoint's quantized
/// `angle` (`u8`, `256 == 360°`, bytes `[12..16]`) for North-Up angular pre-filtering.
pub fn load_keypoints_with_angle_bin(
    kp_path: impl AsRef<Path>,
) -> Result<(Vec<Point2f>, Vec<u8>), CvError> {
    const KP_RECORD_BYTES: usize = 28;
    let bytes = fs::read(kp_path)?;
    if bytes.is_empty() || bytes.len() % KP_RECORD_BYTES != 0 {
        return Err(CvError::InvalidImage(format!(
            "KeyPoint 二进制大小 {} 不是 {KP_RECORD_BYTES} 的整数倍",
            bytes.len(),
        )));
    }
    let count = bytes.len() / KP_RECORD_BYTES;
    let mut pts = Vec::with_capacity(count);
    let mut angles = Vec::with_capacity(count);
    for chunk in bytes.as_chunks::<KP_RECORD_BYTES>().0 {
        let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let angle_deg = f32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
        pts.push(Point2f::new(x, y));
        angles.push(hivf::angle_deg_to_u8(angle_deg));
    }
    Ok((pts, angles))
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

/// 3-DOF 平移 + 等比缩放模型：`x' = scale * x + tx, y' = scale * y + ty`（无旋转、无透视畸变）。
#[derive(Debug, Clone, Copy)]
pub(self) struct TranslationScaleFit {
    pub scale: f64,
    pub tx: f64,
    pub ty: f64,
    pub inliers: usize,
}

impl TranslationScaleFit {
    #[inline]
    pub(self) fn map_point(self, x: f64, y: f64) -> Point2f {
        Point2f::new((self.scale * x + self.tx) as f32, (self.scale * y + self.ty) as f32)
    }
}

/// 对大地图/子地图 SIFT 匹配点拟合纯平移 + 等比缩放变换（RANSAC + 内点最小二乘精修）。
///
/// 相比 8 自由度 `find_homography`，3 自由度模型在内点偏少或分布集中在半边屏幕时
/// 不会引入透视梯形畸变，保证视口角点 `(tl + br) / 2` 与屏幕中心投影严格一致。
pub(self) fn fit_translation_scale_ransac(
    src: &[(f64, f64)],
    dst: &[(f64, f64)],
    reproj_thresh: f64,
) -> Option<TranslationScaleFit> {
    let n = src.len();
    if n < 2 || n != dst.len() || !reproj_thresh.is_finite() || reproj_thresh <= 0.0 {
        return None;
    }
    let thresh_sq = reproj_thresh * reproj_thresh;

    let mut best_inliers = 0usize;
    let mut best_err_sum = f64::INFINITY;
    let mut best_model: Option<(f64, f64, f64)> = None;

    let mut evaluate_pair = |i: usize, j: usize, best_inliers: &mut usize, best_err_sum: &mut f64, best_model: &mut Option<(f64, f64, f64)>| {
        let (sx0, sy0) = src[i];
        let (sx1, sy1) = src[j];
        let dsx = sx1 - sx0;
        let dsy = sy1 - sy0;
        let denom = dsx * dsx + dsy * dsy;
        if denom < 16.0 {
            return;
        }
        let (dx0, dy0) = dst[i];
        let (dx1, dy1) = dst[j];
        let ddx = dx1 - dx0;
        let ddy = dy1 - dy0;
        let scale = (dsx * ddx + dsy * ddy) / denom;
        if !scale.is_finite() || !(0.01..=100.0).contains(&scale) {
            return;
        }
        let tx = dx0 - scale * sx0;
        let ty = dy0 - scale * sy0;
        // 拒绝方向/旋转不一致的样本对
        let ex1 = scale * sx1 + tx - dx1;
        let ey1 = scale * sy1 + ty - dy1;
        if ex1 * ex1 + ey1 * ey1 > thresh_sq {
            return;
        }

        let mut inliers = 0usize;
        let mut err_sum = 0.0f64;
        for k in 0..n {
            let ex = scale * src[k].0 + tx - dst[k].0;
            let ey = scale * src[k].1 + ty - dst[k].1;
            let e2 = ex * ex + ey * ey;
            if e2 <= thresh_sq {
                inliers += 1;
                err_sum += e2;
            }
        }
        if inliers > *best_inliers || (inliers == *best_inliers && err_sum < *best_err_sum) {
            *best_inliers = inliers;
            *best_err_sum = err_sum;
            *best_model = Some((scale, tx, ty));
        }
    };

    if n <= 45 {
        for i in 0..n {
            for j in (i + 1)..n {
                evaluate_pair(i, j, &mut best_inliers, &mut best_err_sum, &mut best_model);
            }
        }
    } else {
        // 确定性 xorshift64 采样，避免非确定性抖动且无额外依赖
        let mut rng: u64 = 0x9E37_79B9_7F4A_7C15 ^ (n as u64);
        let max_iters = 1000usize;
        for iter in 0..max_iters {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let i = (rng as usize) % n;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let mut j = (rng as usize) % (n - 1);
            if j >= i {
                j += 1;
            }
            evaluate_pair(i, j, &mut best_inliers, &mut best_err_sum, &mut best_model);
            if iter >= 200 && best_inliers * 100 >= n * 85 {
                break;
            }
        }
    }

    let (mut scale, mut tx, mut ty) = best_model?;
    if best_inliers < 4 {
        return Some(TranslationScaleFit {
            scale,
            tx,
            ty,
            inliers: best_inliers,
        });
    }

    // 两轮内点闭式最小二乘精修
    let mut final_inliers = best_inliers;
    for _ in 0..2 {
        let mut cnt = 0usize;
        let mut sum_sx = 0.0;
        let mut sum_sy = 0.0;
        let mut sum_dx = 0.0;
        let mut sum_dy = 0.0;
        for k in 0..n {
            let ex = scale * src[k].0 + tx - dst[k].0;
            let ey = scale * src[k].1 + ty - dst[k].1;
            if ex * ex + ey * ey <= thresh_sq {
                cnt += 1;
                sum_sx += src[k].0;
                sum_sy += src[k].1;
                sum_dx += dst[k].0;
                sum_dy += dst[k].1;
            }
        }
        if cnt < 2 {
            break;
        }
        let inv = 1.0 / (cnt as f64);
        let mean_sx = sum_sx * inv;
        let mean_sy = sum_sy * inv;
        let mean_dx = sum_dx * inv;
        let mean_dy = sum_dy * inv;

        let mut num = 0.0;
        let mut den = 0.0;
        for k in 0..n {
            let ex = scale * src[k].0 + tx - dst[k].0;
            let ey = scale * src[k].1 + ty - dst[k].1;
            if ex * ex + ey * ey <= thresh_sq {
                let csx = src[k].0 - mean_sx;
                let csy = src[k].1 - mean_sy;
                let cdx = dst[k].0 - mean_dx;
                let cdy = dst[k].1 - mean_dy;
                num += csx * cdx + csy * cdy;
                den += csx * csx + csy * csy;
            }
        }
        if den < 1e-6 {
            break;
        }
        let new_scale = num / den;
        if !new_scale.is_finite() || !(0.01..=100.0).contains(&new_scale) {
            break;
        }
        scale = new_scale;
        tx = mean_dx - scale * mean_sx;
        ty = mean_dy - scale * mean_sy;

        final_inliers = (0..n)
            .filter(|&k| {
                let ex = scale * src[k].0 + tx - dst[k].0;
                let ey = scale * src[k].1 + ty - dst[k].1;
                ex * ex + ey * ey <= thresh_sq
            })
            .count();
    }

    Some(TranslationScaleFit {
        scale,
        tx,
        ty,
        inliers: final_inliers,
    })
}
