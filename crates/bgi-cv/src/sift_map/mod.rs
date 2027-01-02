mod bigmap;
mod coord;
mod hivf;
mod minimap;
mod submap;
#[cfg(test)]
mod tests;

pub use bigmap::{BigMapRectMatch, BigMapSiftMatcher, BigMapUiCheck};
pub use coord::{
    BIGMAP_256_SCALE_TO_2048, SceneMapKind, SubMapSpec, TEYVAT_BLOCK_WIDTH_2048, TEYVAT_MAP_COLS,
    TEYVAT_MAP_LEFT_COLS, TEYVAT_MAP_ROWS, TEYVAT_MAP_UP_ROWS_15, TEYVAT_MAP_UP_ROWS_19,
    TeyvatCoordTransform,
};
pub use crate::math_loc::{BigMapMatchSource, BigMapPoseOutput, MiniMapPoseOutput};
pub use minimap::MiniMapSiftLocalizer;
pub use submap::SubMapSiftMatcher;

pub(super) use crate::math_loc::similarity::fit_similarity_ransac;

use std::fs::{self, File};
use std::io::Read as _;
use std::path::Path;

use opencv::core::{Mat, MatTraitConst, MatTraitConstManual, Point2f};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};

use crate::CvError;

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

/// Loads BetterGI's raw binary `*_SIFT.kp.bin` coordinates along with each keypoint's `response`
/// (bytes `[16..20]`) and quantized `angle` (`u8`, bytes `[12..16]`).
pub fn load_keypoints_with_response_and_angle_bin(
    kp_path: impl AsRef<Path>,
) -> Result<(Vec<Point2f>, Vec<f32>, Vec<u8>), CvError> {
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
    let mut angles = Vec::with_capacity(count);
    for chunk in bytes.as_chunks::<KP_RECORD_BYTES>().0 {
        let x = f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let y = f32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        let angle_deg = f32::from_le_bytes([chunk[12], chunk[13], chunk[14], chunk[15]]);
        let response = f32::from_le_bytes([chunk[16], chunk[17], chunk[18], chunk[19]]);
        pts.push(Point2f::new(x, y));
        responses.push(response);
        angles.push(hivf::angle_deg_to_u8(angle_deg));
    }
    Ok((pts, responses, angles))
}

pub(crate) fn load_descriptors_png_u8(mat_path: impl AsRef<Path>) -> Result<Mat, CvError> {
    let path_str = mat_path.as_ref().to_string_lossy();
    let img = imread(&*path_str, IMREAD_GRAYSCALE)?;
    if img.empty() {
        return Err(CvError::InvalidImage(format!(
            "无法加载 SIFT 描述符图像: {path_str}"
        )));
    }
    Ok(img)
}

fn detect_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(e) => {
            tracing::warn!(
                target: "bgi::vision",
                path = %path.display(),
                error = %e,
                "detect_png_dimensions failed to open file; falling back to heuristic"
            );
            return None;
        }
    };
    let mut bytes = [0u8; 24];
    if let Err(e) = file.read_exact(&mut bytes) {
        tracing::warn!(
            target: "bgi::vision",
            path = %path.display(),
            error = %e,
            "detect_png_dimensions failed to read PNG header; falling back to heuristic"
        );
        return None;
    }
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

    let evaluate_pair = |i: usize, j: usize, best_inliers: &mut usize, best_err_sum: &mut f64, best_model: &mut Option<(f64, f64, f64)>| {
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

/// 旋转不变大地图视口校验输出（含世界四角归一化缩放与原神缩放等级）。
#[derive(Debug, Clone, Copy)]
pub(super) struct ValidatedBigMapGeometry {
    pub game_center_x: f32,
    pub game_center_y: f32,
    pub game_tl_x: f32,
    pub game_tl_y: f32,
    pub game_br_x: f32,
    pub game_br_y: f32,
    pub scale: f32,
    pub zoom: f32,
}

/// §3.7 旋转不变边长视口校验：支持任意旋转角 `θ`，按世界边长范数
/// `W_span_x = ||w_tr - w_tl||_2`、`W_span_y = ||w_bl - w_tl||_2` 与纵横比容差 `<= 0.35` 校验，
/// 并通过 `compute_bigmap_scale_zoom(w_tl, w_bl)` 输出归一化 `(scale, zoom)`。
#[allow(clippy::too_many_arguments)]
pub(super) fn validate_rotated_bigmap_corners(
    pose: crate::math_loc::Similarity2D,
    res_w: i32,
    res_h: i32,
    frame_width: u32,
    frame_height: u32,
    coord: TeyvatCoordTransform,
    map_to_coord_scale: f32,
    min_span_x: f32,
    min_span_y: f32,
) -> Result<ValidatedBigMapGeometry, CvError> {
    if !pose.is_valid() || res_w <= 0 || res_h <= 0 || frame_width == 0 || frame_height == 0 {
        return Err(CvError::MatchFailed("大地图相似变换或视口尺寸无效".into()));
    }

    let to_game = |pt: (f64, f64)| -> (f32, f32) {
        coord.image_to_game(
            (pt.0 as f32) * map_to_coord_scale,
            (pt.1 as f32) * map_to_coord_scale,
        )
    };
    let rw = res_w as f64;
    let rh = res_h as f64;
    let w_tl = to_game(pose.map_point(-0.5, -0.5));
    let w_tr = to_game(pose.map_point(rw - 0.5, -0.5));
    let w_bl = to_game(pose.map_point(-0.5, rh - 0.5));
    let w_br = to_game(pose.map_point(rw - 0.5, rh - 0.5));
    let w_center = to_game(pose.map_point((rw - 1.0) * 0.5, (rh - 1.0) * 0.5));

    if !w_center.0.is_finite()
        || !w_center.1.is_finite()
        || !w_tl.0.is_finite()
        || !w_tl.1.is_finite()
        || !w_tr.0.is_finite()
        || !w_tr.1.is_finite()
        || !w_bl.0.is_finite()
        || !w_bl.1.is_finite()
        || !w_br.0.is_finite()
        || !w_br.1.is_finite()
    {
        return Err(CvError::MatchFailed(format!(
            "相似变换世界坐标无效 ({}, {}), inliers={}",
            w_center.0, w_center.1, pose.inliers
        )));
    }

    let w_span_x = (w_tr.0 - w_tl.0).hypot(w_tr.1 - w_tl.1);
    let w_span_y = (w_bl.0 - w_tl.0).hypot(w_bl.1 - w_tl.1);
    if !w_span_x.is_finite()
        || !w_span_y.is_finite()
        || w_span_x <= min_span_x
        || w_span_y <= min_span_y
        || w_span_x > 30000.0
        || w_span_y > 20000.0
    {
        return Err(CvError::MatchFailed(format!(
            "相似变换视口跨度异常 (span=({w_span_x:.1}, {w_span_y:.1}), inliers={})",
            pose.inliers
        )));
    }

    let screen_aspect = frame_width as f32 / frame_height as f32;
    let map_aspect = w_span_x / w_span_y;
    if !map_aspect.is_finite() || (map_aspect / screen_aspect - 1.0).abs() > 0.35 {
        return Err(CvError::MatchFailed(format!(
            "相似变换纵横比失真 (map={map_aspect:.2} vs screen={screen_aspect:.2}, inliers={})",
            pose.inliers
        )));
    }

    let (scale, zoom) = crate::math_loc::compute_bigmap_scale_zoom(w_tl, w_bl);
    if !scale.is_finite() || scale <= 0.0 || !zoom.is_finite() || zoom <= 0.0 {
        return Err(CvError::MatchFailed("计算大地图缩放等级无效".into()));
    }

    Ok(ValidatedBigMapGeometry {
        game_center_x: w_center.0,
        game_center_y: w_center.1,
        game_tl_x: w_tl.0,
        game_tl_y: w_tl.1,
        game_br_x: w_br.0,
        game_br_y: w_br.1,
        scale,
        zoom,
    })
}

/// 面向跨尺度金字塔（`s_q_to_map ≈ q.scale / t.scale`）的 4D Hough 位姿投票剪枝。
pub(super) fn hough_filter_binary_matches(
    query: &[crate::math_loc::fast_features::FastKeypoint],
    index: &crate::math_loc::fast_features::BinaryFeatureIndex,
    pairs: &[crate::math_loc::fast_features::FeatureMatchPair],
    cell_px: f32,
    out_src: &mut Vec<(f64, f64)>,
    out_dst: &mut Vec<(f64, f64)>,
) {
    use std::collections::HashMap;
    use std::f32::consts::TAU;

    out_src.clear();
    out_dst.clear();
    if pairs.is_empty() {
        return;
    }
    if pairs.len() < 12 {
        for p in pairs {
            let q = query[p.query_idx];
            let t = index.pts[p.train_idx];
            out_src.push((q.x as f64, q.y as f64));
            out_dst.push((t[0] as f64, t[1] as f64));
        }
        return;
    }

    let cell = cell_px.max(16.0);
    let mut hist: HashMap<(i32, i32, i32, i32), u32> = HashMap::with_capacity(pairs.len());
    let mut match_bins: Vec<(i32, i32, i32, i32)> = Vec::with_capacity(pairs.len());

    for p in pairs {
        let q = query[p.query_idx];
        let t = index.pts[p.train_idx];
        let t_scale = index.scales[p.train_idx];
        let t_ang = index.angles[p.train_idx];

        let d_ang = t_ang.wrapping_sub(q.angle_u8);
        let ang_bin = ((d_ang as i32 + 8) >> 4) & 15;
        // 查询尺度的 1px 对应地图 (q.scale / t_scale) px
        let rel_scale = (q.scale / t_scale.max(0.05)).clamp(0.1, 10.0);
        let scale_bin = (rel_scale.ln() / 0.35).round() as i32;

        let theta = (d_ang as f32) * (TAU / 256.0);
        let (sin_t, cos_t) = theta.sin_cos();
        let pred_tx = t[0] - rel_scale * (cos_t * q.x - sin_t * q.y);
        let pred_ty = t[1] - rel_scale * (sin_t * q.x + cos_t * q.y);
        let tx_bin = (pred_tx / cell).round() as i32;
        let ty_bin = (pred_ty / cell).round() as i32;

        let key = (ang_bin, scale_bin, tx_bin, ty_bin);
        *hist.entry(key).or_insert(0) += 1;
        match_bins.push(key);
    }

    let Some((&best_key, &best_cnt)) = hist.iter().max_by_key(|&(_, &c)| c) else {
        return;
    };
    if best_cnt < 3 {
        for p in pairs {
            let q = query[p.query_idx];
            let t = index.pts[p.train_idx];
            out_src.push((q.x as f64, q.y as f64));
            out_dst.push((t[0] as f64, t[1] as f64));
        }
        return;
    }

    for (p, &(ab, sb, xb, yb)) in pairs.iter().zip(match_bins.iter()) {
        let da = (ab - best_key.0).rem_euclid(16);
        let ang_ok = da <= 1 || da >= 15;
        let scale_ok = (sb - best_key.1).abs() <= 1;
        let pos_ok = (xb - best_key.2).abs() <= 1 && (yb - best_key.3).abs() <= 1;
        if ang_ok && scale_ok && pos_ok {
            let q = query[p.query_idx];
            let t = index.pts[p.train_idx];
            out_src.push((q.x as f64, q.y as f64));
            out_dst.push((t[0] as f64, t[1] as f64));
        }
    }

    if out_src.len() < 8 {
        out_src.clear();
        out_dst.clear();
        for p in pairs {
            let q = query[p.query_idx];
            let t = index.pts[p.train_idx];
            out_src.push((q.x as f64, q.y as f64));
            out_dst.push((t[0] as f64, t[1] as f64));
        }
    }
}

/// 将任意行步长的 `CV_8UC1` OpenCV `Mat` 拷贝为紧凑连续字节缓冲。
pub(super) fn copy_gray_mat_to_tight_vec(mat: &Mat, out: &mut Vec<u8>) -> Result<(usize, usize), CvError> {
    let w = mat.cols().max(0) as usize;
    let h = mat.rows().max(0) as usize;
    if w == 0 || h == 0 || mat.channels() != 1 {
        return Err(CvError::InvalidImage("灰度图像尺寸或通道数无效".into()));
    }
    out.clear();
    out.reserve(w * h);
    if mat.is_continuous() {
        out.extend_from_slice(&mat.data_bytes()?[..w * h]);
    } else {
        for r in 0..h {
            let row = mat.at_row::<u8>(r as i32)?;
            out.extend_from_slice(&row[..w]);
        }
    }
    Ok((w, h))
}

/// 快速 2 尺度（`1.0x` + `0.5x` 盒式下采样）FAST-9 + rBRIEF 提取：
/// 避免查询端构建冗余的 5 尺度平滑金字塔，在地图端 5 尺度 `BinaryFeatureIndex` 支持下
/// 完整覆盖 `zoom ∈ [1.0, 6.0]` 并显著降低特征提取与汉明匹配耗时。
pub(super) fn extract_fast_features_2level(
    gray: &[u8],
    width: usize,
    height: usize,
    mask: &[u8],
    fast_thresh: u8,
    max_keypoints: usize,
) -> Result<Vec<crate::math_loc::fast_features::FastKeypoint>, CvError> {
    use crate::math_loc::fast_features::{
        GrayPyramid, PyramidLevel, extract_fast_features_from_pyramid,
    };

    if width < 16 || height < 16 || gray.len() < width * height || mask.len() < width * height {
        return Err(CvError::InvalidImage("2 尺度特征提取输入尺寸无效".into()));
    }

    let cw = width / 2;
    let ch = height / 2;
    let mut levels = Vec::with_capacity(2);
    levels.push(PyramidLevel {
        width,
        height,
        scale: 1.0,
        gray: gray[..width * height].to_vec(),
    });
    if cw >= 48 && ch >= 48 {
        let mut half_q = Vec::with_capacity(cw * ch);
        half_q.resize(cw * ch, 0);
        for cy in 0..ch {
            let r0 = &gray[(cy * 2) * width..(cy * 2) * width + width];
            let r1 = &gray[(cy * 2 + 1) * width..(cy * 2 + 1) * width + width];
            let dst = &mut half_q[cy * cw..(cy + 1) * cw];
            for cx in 0..cw {
                let x0 = cx * 2;
                let s = r0[x0] as u16 + r0[x0 + 1] as u16 + r1[x0] as u16 + r1[x0 + 1] as u16;
                dst[cx] = ((s + 2) >> 2) as u8;
            }
        }
        levels.push(PyramidLevel {
            width: cw,
            height: ch,
            scale: 0.5,
            gray: half_q,
        });
    }

    let pyr = GrayPyramid {
        base_width: width,
        base_height: height,
        levels,
    };
    extract_fast_features_from_pyramid(&pyr, Some(mask), width, fast_thresh, max_keypoints)
}

/// 3 级灰度金字塔单层数据（`1.0x / 0.5x / 0.25x`）。
#[derive(Debug, Clone)]
pub(super) struct PyramidPlane {
    pub width: usize,
    pub height: usize,
    pub scale: f32,
    pub gray: Vec<u8>,
}

/// 3 级灰度金字塔 + `BinaryFeatureIndex` + `L3 (0.125x)` OpenCV `FastZnccMatcher` 粗搜（零频谱缓存 + 方差下界保护）。
pub(super) struct MapPyramid3 {
    pub l0: PyramidPlane,
    pub l1: PyramidPlane,
    pub l2: PyramidPlane,
    pub coarse_matcher: crate::matchers::FastZnccMatcher,
    pub coarse_w: usize,
    pub coarse_h: usize,
    pub cached_scale: f32,
    pub fast_index: crate::math_loc::fast_features::BinaryFeatureIndex,
}

/// 与 `BinaryFeatureIndex::build` 的内部 `INDEX_MAX_KEYPOINTS` 保持一致。
const FAST_INDEX_MAX_KEYPOINTS: usize = 25_000;

/// 按 `weights` 比例裁剪各层关键点总量至 `budget`，利用水位线迭代把稀疏层的未用配额回流给稠密层，
/// 确保 `BinaryFeatureIndex::build` 不会触发全局 Harris 截断而饿死高尺度粗层。
fn trim_level_keypoints_to_budget(
    level_kps: &mut [Vec<crate::math_loc::fast_features::FastKeypoint>],
    weights: &[usize],
    budget: usize,
) {
    let n = level_kps.len().min(weights.len());
    let total: usize = level_kps.iter().map(Vec::len).sum();
    if total <= budget || n == 0 {
        return;
    }

    let mut quotas = vec![0usize; n];
    let mut active = vec![true; n];
    let mut remaining = budget;

    loop {
        let mut active_weight: usize = 0;
        for i in 0..n {
            if active[i] {
                active_weight += weights[i].max(1);
            }
        }
        if active_weight == 0 || remaining == 0 {
            break;
        }

        let mut assigned = vec![0usize; n];
        let mut assigned_sum = 0usize;
        let mut remainders: Vec<(u128, usize)> = Vec::with_capacity(n);
        for i in 0..n {
            if !active[i] {
                continue;
            }
            let w = weights[i].max(1) as u128;
            let num = (remaining as u128) * w;
            let denom = active_weight as u128;
            let q = (num / denom) as usize;
            assigned[i] = q;
            assigned_sum += q;
            remainders.push((num % denom, i));
        }

        let mut leftover = remaining.saturating_sub(assigned_sum);
        if leftover > 0 {
            // 按余数降序、层索引升序分配取整余量
            remainders.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
            for &(_, i) in &remainders {
                if leftover == 0 {
                    break;
                }
                assigned[i] += 1;
                leftover -= 1;
            }
        }

        let mut locked_any = false;
        for i in 0..n {
            if active[i] && level_kps[i].len() <= assigned[i] {
                quotas[i] = level_kps[i].len();
                remaining = remaining.saturating_sub(quotas[i]);
                active[i] = false;
                locked_any = true;
            }
        }
        if !locked_any {
            for i in 0..n {
                if active[i] {
                    quotas[i] = assigned[i];
                }
            }
            break;
        }
    }

    for (i, kps) in level_kps.iter_mut().take(n).enumerate() {
        let cap = quotas[i];
        if kps.len() > cap {
            kps.select_nth_unstable_by(cap, |a, b| b.score.total_cmp(&a.score));
            kps.truncate(cap);
        }
    }
}

impl MapPyramid3 {
    pub(super) fn memory_bytes(&self) -> usize {
        let planes = self.l0.gray.capacity() + self.l1.gray.capacity() + self.l2.gray.capacity();
        let coarse_plane = self.coarse_w * self.coarse_h;
        let n = self.fast_index.pts.len();
        let fast_index_bytes = if n == 0 {
            0
        } else {
            // pts(8) + scales(4) + angles(1) + descs(32) + 4*n*u32 entries(16) + 4*65537*u32 offsets
            n * 61 + 4 * 65_537 * std::mem::size_of::<u32>()
        };
        planes + coarse_plane + fast_index_bytes
    }

    pub(super) fn build_from_gray_vec(
        gray_l0: Vec<u8>,
        width: usize,
        height: usize,
        fast_thresh: u8,
        max_kps: usize,
    ) -> Result<Self, CvError> {
        use crate::math_loc::fast_features::{
            BinaryFeatureIndex, FastKeypoint, GrayPyramid, PyramidLevel,
            extract_fast_features_from_pyramid,
        };

        let mut pyr = GrayPyramid::build_owned(gray_l0, width, height)?;
        // 均衡分配 5 个金字塔尺度的特征预算，防止 L0 高频角点挤占 L1/L2 高缩放特征配额；
        // 先按层保留配额再裁剪至 FAST_INDEX_MAX_KEYPOINTS，避免 BinaryFeatureIndex 全局截断饿死粗层。
        // 通过 mem::take 借出各层缓冲再归还，避免克隆 L0（~26 MiB）拉高瞬时峰值 VmHWM。
        const LEVEL_CAPS: [usize; 5] = [10_000, 6_500, 5_000, 3_500, 2_500];
        let mut level_kps: Vec<Vec<FastKeypoint>> = Vec::with_capacity(LEVEL_CAPS.len());
        for (lvl_idx, &cap) in LEVEL_CAPS.iter().enumerate() {
            if lvl_idx < pyr.levels.len() {
                let lw = pyr.levels[lvl_idx].width;
                let lh = pyr.levels[lvl_idx].height;
                let lscale = pyr.levels[lvl_idx].scale;
                let lgray = std::mem::take(&mut pyr.levels[lvl_idx].gray);
                let mut single = GrayPyramid {
                    base_width: pyr.base_width,
                    base_height: pyr.base_height,
                    levels: vec![PyramidLevel {
                        width: lw,
                        height: lh,
                        scale: lscale,
                        gray: lgray,
                    }],
                };
                let extracted =
                    extract_fast_features_from_pyramid(&single, None, width, fast_thresh, cap)
                        .unwrap_or_default();
                level_kps.push(extracted);
                pyr.levels[lvl_idx].gray = std::mem::take(&mut single.levels[0].gray);
            }
        }
        let target_budget = max_kps.min(FAST_INDEX_MAX_KEYPOINTS);
        trim_level_keypoints_to_budget(&mut level_kps, &LEVEL_CAPS, target_budget);
        let total_kps: usize = level_kps.iter().map(Vec::len).sum();
        let mut all_kps: Vec<FastKeypoint> = Vec::with_capacity(total_kps);
        for kps in level_kps {
            all_kps.extend(kps);
        }
        let fast_index = BinaryFeatureIndex::build(all_kps, width, height);

        let lv4 = pyr.levels.swap_remove(4);
        let lv2 = pyr.levels.swap_remove(2);
        let lv0 = pyr.levels.swap_remove(0);

        let l0 = PyramidPlane {
            width: lv0.width,
            height: lv0.height,
            scale: 1.0,
            gray: lv0.gray,
        };
        let l1 = PyramidPlane {
            width: lv2.width,
            height: lv2.height,
            scale: 0.5,
            gray: lv2.gray,
        };
        let l2 = PyramidPlane {
            width: lv4.width,
            height: lv4.height,
            scale: 0.25,
            gray: lv4.gray,
        };

        // 构建 L3 (0.125x) OpenCV `FastZnccMatcher`（零频谱常驻内存，自带平坦区域方差下界），尺寸不足时回退 L2
        let (coarse_matcher, coarse_w, coarse_h, cached_scale) =
            if l2.width >= 256 && l2.height >= 256 {
                let mut l2_pyr = GrayPyramid::build(&l2.gray, l2.width, l2.height, l2.width)?;
                let l3 = l2_pyr.levels.swap_remove(2);
                let mat = Mat::from_slice(&l3.gray)?
                    .reshape(1, l3.height as i32)?
                    .try_clone()?;
                let matcher = crate::matchers::FastZnccMatcher::new(
                    &mat,
                    opencv::core::Size::new(4, 4),
                )?;
                (matcher, l3.width, l3.height, 0.125f32)
            } else {
                let mat = Mat::from_slice(&l2.gray)?
                    .reshape(1, l2.height as i32)?
                    .try_clone()?;
                let matcher = crate::matchers::FastZnccMatcher::new(
                    &mat,
                    opencv::core::Size::new(4, 4),
                )?;
                (matcher, l2.width, l2.height, 0.25f32)
            };

        Ok(Self {
            l0,
            l1,
            l2,
            coarse_matcher,
            coarse_w,
            coarse_h,
            cached_scale,
            fast_index,
        })
    }

    /// 使用 OpenCV `FastZnccMatcher`（内部 IPP FFT + 平坦区域方差下界）执行单通道带掩膜 ZNCC 粗搜（零频谱缓存）。
    pub(super) fn match_coarse_masked_zncc(
        &self,
        tpl_u8: &[u8],
        tpl_mask: &[u8],
        tw: usize,
        th: usize,
        _result_buf: &mut Mat,
    ) -> Option<((usize, usize), f64)> {
        if tw < 4 || th < 4 || tw > self.coarse_w || th > self.coarse_h {
            return None;
        }
        if tpl_u8.len() < tw * th || tpl_mask.len() < tw * th {
            return None;
        }
        let tpl_mat = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                th as i32,
                tw as i32,
                opencv::core::CV_8UC1,
                tpl_u8.as_ptr() as *mut std::ffi::c_void,
                tw,
            )
            .ok()?
        };
        let mask_mat = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                th as i32,
                tw as i32,
                opencv::core::CV_8UC1,
                tpl_mask.as_ptr() as *mut std::ffi::c_void,
                tw,
            )
            .ok()?
        };
        let prepared = crate::matchers::PreparedZnccTemplate::from_bgr(&tpl_mat, &mask_mat)
            .ok()??;
        let (pt, score) = self.coarse_matcher.match_global(&prepared).ok()?;
        if !score.is_finite() || pt.x < 0 || pt.y < 0 {
            return None;
        }
        Some(((pt.x as usize, pt.y as usize), score))
    }

    #[inline]
    pub(super) fn select_level_for_zoom(&self, zoom: f64) -> &PyramidPlane {
        if zoom < 1.6 {
            &self.l0
        } else if zoom <= 3.0 {
            &self.l1
        } else {
            &self.l2
        }
    }
}

/// 稠密追踪与多尺度救援复用工作区。
pub(super) struct DenseMapScratch {
    pub pc_plan_128: Option<crate::math_loc::fft2d::FftPlan2D>,
    pub pc_scratch: crate::math_loc::fft2d::PhaseCorrelateScratch,
    pub icia_scratch: crate::math_loc::similarity::IciaScratch,
    pub zncc_result: Mat,
    pub warped_q: Vec<f32>,
    pub ref_patch: Vec<f32>,
    pub tpl_u8: Vec<u8>,
    pub tpl_mask: Vec<u8>,
    pub coarse_q_u8: Vec<u8>,
    pub coarse_mask_u8: Vec<u8>,
}

impl Default for DenseMapScratch {
    fn default() -> Self {
        Self {
            pc_plan_128: crate::math_loc::fft2d::FftPlan2D::new(128, 128).ok(),
            pc_scratch: Default::default(),
            icia_scratch: Default::default(),
            zncc_result: Mat::default(),
            warped_q: Vec::new(),
            ref_patch: Vec::new(),
            tpl_u8: Vec::new(),
            tpl_mask: Vec::new(),
            coarse_q_u8: Vec::new(),
            coarse_mask_u8: Vec::new(),
        }
    }
}

#[inline]
fn sample_u8_bilinear_clamp(src: &[u8], w: usize, h: usize, x: f64, y: f64) -> f32 {
    let cx = x.clamp(0.0, (w - 1) as f64);
    let cy = y.clamp(0.0, (h - 1) as f64);
    let x0 = cx.floor() as usize;
    let y0 = cy.floor() as usize;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(h - 1);
    let fx = (cx - x0 as f64) as f32;
    let fy = (cy - y0 as f64) as f32;
    let v00 = src[y0 * w + x0] as f32;
    let v10 = src[y0 * w + x1] as f32;
    let v01 = src[y1 * w + x0] as f32;
    let v11 = src[y1 * w + x1] as f32;
    v00 * (1.0 - fx) * (1.0 - fy)
        + v10 * fx * (1.0 - fy)
        + v01 * (1.0 - fx) * fy
        + v11 * fx * fy
}

#[inline]
fn sample_u8_bilinear_zero(src: &[u8], w: usize, h: usize, x: f64, y: f64) -> Option<f32> {
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 || x > (w - 1) as f64 || y > (h - 1) as f64 {
        return None;
    }
    Some(sample_u8_bilinear_clamp(src, w, h, x, y))
}

/// 在指定金字塔层上执行 4-DOF ICIA 精修并精确补偿 `GrayPyramid` 半像素采样偏置回算至 `L0` 尺度。
pub(super) fn refine_pose_icia_on_level(
    level: &PyramidPlane,
    icia_tpl: &crate::math_loc::similarity::PreparedIciaTemplate,
    init_pose_l0: crate::math_loc::Similarity2D,
    scratch: &mut DenseMapScratch,
) -> Result<(crate::math_loc::Similarity2D, f64), CvError> {
    refine_pose_icia_on_level_iters(level, icia_tpl, init_pose_l0, 6, scratch)
}

fn refine_pose_icia_on_level_iters(
    level: &PyramidPlane,
    icia_tpl: &crate::math_loc::similarity::PreparedIciaTemplate,
    init_pose_l0: crate::math_loc::Similarity2D,
    max_iters: usize,
    scratch: &mut DenseMapScratch,
) -> Result<(crate::math_loc::Similarity2D, f64), CvError> {
    use crate::math_loc::Similarity2D;
    use crate::math_loc::similarity::{IciaConfig, IciaSource, refine_similarity_icia};

    let s = level.scale as f64;
    let shift_to_lvl = 0.5 * (s - 1.0);
    let init_lvl = Similarity2D {
        tx: init_pose_l0.tx * s + shift_to_lvl,
        ty: init_pose_l0.ty * s + shift_to_lvl,
        scale: init_pose_l0.scale * s,
        rotation_rad: init_pose_l0.rotation_rad,
        inliers: init_pose_l0.inliers,
    };
    let cfg = IciaConfig {
        max_iters,
        scale_bounds: (0.12, 8.0),
        ..Default::default()
    };
    let res = refine_similarity_icia(
        IciaSource::U8 {
            planes: &[&level.gray],
            width: level.width,
            height: level.height,
            stride: level.width,
        },
        icia_tpl,
        init_lvl,
        cfg,
        &mut scratch.icia_scratch,
    )?;
    let inv_s = 1.0 / s;
    let shift_to_l0 = 0.5 * (inv_s - 1.0);
    let refined_l0 = Similarity2D {
        tx: res.pose.tx * inv_s + shift_to_l0,
        ty: res.pose.ty * inv_s + shift_to_l0,
        scale: res.pose.scale * inv_s,
        rotation_rad: res.pose.rotation_rad,
        inliers: init_pose_l0.inliers,
    };
    Ok((refined_l0, res.zncc))
}

/// 2×2 盒式平滑下采样，输出像素 `(cx, cy)` 严格对应输入 `(2*cx + 0.5, 2*cy + 0.5)`。
fn build_half_query_u8(
    query_u8: &[u8],
    mask_u8: &[u8],
    w: usize,
    h: usize,
    out_q: &mut Vec<u8>,
    out_m: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    let cw = w / 2;
    let ch = h / 2;
    if cw < 16 || ch < 12 {
        return None;
    }
    out_q.resize(cw * ch, 0);
    out_m.resize(cw * ch, 0);
    for cy in 0..ch {
        let r0 = &query_u8[(cy * 2) * w..(cy * 2) * w + w];
        let r1 = &query_u8[(cy * 2 + 1) * w..(cy * 2 + 1) * w + w];
        let m0 = &mask_u8[(cy * 2) * w..(cy * 2) * w + w];
        let m1 = &mask_u8[(cy * 2 + 1) * w..(cy * 2 + 1) * w + w];
        let dst_q = &mut out_q[cy * cw..(cy + 1) * cw];
        let dst_m = &mut out_m[cy * cw..(cy + 1) * cw];
        for cx in 0..cw {
            let x0 = cx * 2;
            let x1 = x0 + 1;
            let all_m = m0[x0] > 0 && m0[x1] > 0 && m1[x0] > 0 && m1[x1] > 0;
            if all_m {
                let s = r0[x0] as u16 + r0[x1] as u16 + r1[x0] as u16 + r1[x1] as u16;
                dst_q[cx] = ((s + 2) >> 2) as u8;
                dst_m[cx] = 255;
            } else {
                dst_q[cx] = 0;
                dst_m[cx] = 0;
            }
        }
    }
    Some((cw, ch))
}

/// Step 2 时序追踪快路：提取无黑边、无 HUD 遮挡的 `128×128` 中心有效内接区执行 2D 相位相关，
/// 随后执行 **两级粗到精 4-DOF ICIA**（先 0.5× 平滑粗层扩展缩放/旋转收敛盆，再细层亚像素精修），
/// 在缩放偏移时尝试 `[1.0, 0.91, 1.10, 0.80, 1.25]` 探针。
#[allow(clippy::too_many_arguments)]
pub(super) fn track_dense_pose_on_pyramid(
    pyr: &MapPyramid3,
    prev: crate::math_loc::BigMapPoseOutput,
    query_u8: &[u8],
    mask_u8: &[u8],
    res_w: usize,
    res_h: usize,
    frame_width: u32,
    frame_height: u32,
    coord: TeyvatCoordTransform,
    map_to_coord_scale: f32,
    min_span_x: f32,
    min_span_y: f32,
    icia_tpl: &crate::math_loc::similarity::PreparedIciaTemplate,
    scratch: &mut DenseMapScratch,
) -> Result<Option<crate::math_loc::BigMapPoseOutput>, CvError> {
    use crate::math_loc::fft2d::phase_correlate_2d_with_plan;
    use crate::math_loc::similarity::PreparedIciaTemplate;
    use crate::math_loc::{
        BigMapMatchSource, BigMapPoseOutput, Similarity2D, calibrated_dense_tracking_inliers,
        wrap_angle_deg_signed,
    };

    const PC_SIZE: usize = 128;

    let Some(plan_128) = scratch.pc_plan_128.as_ref().cloned() else {
        return Ok(None);
    };

    let (prev_cx_coord, prev_cy_coord) =
        coord.game_to_image(prev.rect.game_center_x, prev.rect.game_center_y);
    let prev_cx_l0 = (prev_cx_coord / map_to_coord_scale) as f64;
    let prev_cy_l0 = (prev_cy_coord / map_to_coord_scale) as f64;

    let prev_span_y_world = 1080.0 / (prev.scale as f64).max(1e-3);
    let prev_span_y_l0 =
        prev_span_y_world * (coord.block_scale_to_1024 as f64) / (map_to_coord_scale as f64);
    let prev_s_l0 = prev_span_y_l0 / (res_h as f64);
    if !prev_cx_l0.is_finite()
        || !prev_cy_l0.is_finite()
        || !prev_s_l0.is_finite()
        || prev_s_l0 <= 0.05
    {
        return Ok(None);
    }
    let prev_theta = (prev.rotation_deg as f64).to_radians();

    let (level, coarse_level) = if prev_s_l0 < 1.45 {
        (&pyr.l0, &pyr.l1)
    } else if prev_s_l0 < 2.90 {
        (&pyr.l1, &pyr.l2)
    } else {
        (&pyr.l2, &pyr.l2)
    };
    let lvl_s = level.scale as f64;
    let inv_lvl_s = 1.0 / lvl_s;
    let cx_lvl = (prev_cx_l0 + 0.5) * lvl_s - 0.5;
    let cy_lvl = (prev_cy_l0 + 0.5) * lvl_s - 0.5;
    let s_lvl_base = prev_s_l0 * lvl_s;

    if cx_lvl < -128.0
        || cy_lvl < -128.0
        || cx_lvl > level.width as f64 + 128.0
        || cy_lvl > level.height as f64 + 128.0
    {
        return Ok(None);
    }

    let coarse_icia_opt = if let Some((cw, ch)) = build_half_query_u8(
        query_u8,
        mask_u8,
        res_w,
        res_h,
        &mut scratch.coarse_q_u8,
        &mut scratch.coarse_mask_u8,
    ) {
        let c_step = if cw * ch > 60_000 { 4 } else { 3 };
        PreparedIciaTemplate::from_u8_channels(
            &[&scratch.coarse_q_u8],
            cw,
            ch,
            cw,
            &scratch.coarse_mask_u8,
            cw,
            c_step,
        )
        .ok()
        .flatten()
    } else {
        None
    };

    let q_cx = (res_w as f64 - 1.0) * 0.5;
    let q_cy = (res_h as f64 - 1.0) * 0.5;
    // 严格取中心无 UI 遮挡内接方形区域（在 480x270 下约 148x148，旋转任意角度均 100% 有效无黑边）
    let crop_q = (res_h as f64 * 0.55).min(res_w as f64 * 0.50).max(24.0);

    let pc_len = PC_SIZE * PC_SIZE;
    if scratch.warped_q.len() != pc_len {
        scratch.warped_q.resize(pc_len, 0.0);
        scratch.ref_patch.resize(pc_len, 0.0);
    }
    let pc_half = (PC_SIZE as f64 - 1.0) * 0.5;

    let mut try_scale = |s_lvl: f64| -> Option<(Similarity2D, f64)> {
        let patch_span_lvl = crop_q * s_lvl;
        let inv_ds = patch_span_lvl / (PC_SIZE as f64);
        let inv_s_lvl = 1.0 / s_lvl;
        let (sin_t, cos_t) = prev_theta.sin_cos();

        let mut valid_sum = 0.0f64;
        let mut valid_cnt = 0usize;
        for py in 0..PC_SIZE {
            let uy = (py as f64 - pc_half) * inv_ds;
            for px in 0..PC_SIZE {
                let ux = (px as f64 - pc_half) * inv_ds;
                let rx = cx_lvl + ux;
                let ry = cy_lvl + uy;
                scratch.ref_patch[py * PC_SIZE + px] =
                    sample_u8_bilinear_clamp(&level.gray, level.width, level.height, rx, ry);

                let qx = q_cx + inv_s_lvl * (cos_t * ux + sin_t * uy);
                let qy = q_cy + inv_s_lvl * (-sin_t * ux + cos_t * uy);
                let v = sample_u8_bilinear_zero(query_u8, res_w, res_h, qx, qy);
                let val = if let Some(vv) = v {
                    let mx = (qx.round() as usize).min(res_w - 1);
                    let my = (qy.round() as usize).min(res_h - 1);
                    if mask_u8[my * res_w + mx] > 0 {
                        valid_sum += vv as f64;
                        valid_cnt += 1;
                        vv
                    } else {
                        f32::NAN
                    }
                } else {
                    f32::NAN
                };
                scratch.warped_q[py * PC_SIZE + px] = val;
            }
        }
        if valid_cnt < 64 {
            return None;
        }
        let q_mean = (valid_sum / valid_cnt as f64) as f32;
        for v in &mut scratch.warped_q {
            if v.is_nan() {
                *v = q_mean;
            }
        }

        let pc_res = phase_correlate_2d_with_plan(
            &plan_128,
            &scratch.warped_q,
            &scratch.ref_patch,
            true,
            true,
            &mut scratch.pc_scratch,
        )
        .ok()?;

        let pred_cx_lvl = cx_lvl + (pc_res.dx as f64) * inv_ds;
        let pred_cy_lvl = cy_lvl + (pc_res.dy as f64) * inv_ds;

        let make_pose_l0 = |cx_l: f64, cy_l: f64| -> Similarity2D {
            let s_l0 = s_lvl * inv_lvl_s;
            let cx_0 = (cx_l + 0.5) * inv_lvl_s - 0.5;
            let cy_0 = (cy_l + 0.5) * inv_lvl_s - 0.5;
            Similarity2D {
                tx: cx_0 - s_l0 * (cos_t * q_cx - sin_t * q_cy),
                ty: cy_0 - s_l0 * (sin_t * q_cx + cos_t * q_cy),
                scale: s_l0,
                rotation_rad: prev_theta,
                inliers: 0,
            }
        };

        let mut init_fine = make_pose_l0(pred_cx_lvl, pred_cy_lvl);
        if pc_res.psr < 3.5 && (pc_res.dx.hypot(pc_res.dy) * (inv_ds as f32)) > 4.0 {
            // 低 PSR 时优先保守起点再由粗层 ICIA 拉回
            if let Some(c_tpl) = coarse_icia_opt.as_ref() {
                let p0 = make_pose_l0(cx_lvl, cy_lvl);
                let (s0, c0) = p0.rotation_rad.sin_cos();
                let c_init = Similarity2D {
                    tx: p0.tx + p0.scale * (c0 * 0.5 - s0 * 0.5),
                    ty: p0.ty + p0.scale * (s0 * 0.5 + c0 * 0.5),
                    scale: p0.scale * 2.0,
                    rotation_rad: p0.rotation_rad,
                    inliers: 0,
                };
                if let Ok((rc, zc)) =
                    refine_pose_icia_on_level_iters(coarse_level, c_tpl, c_init, 8, scratch)
                    && zc > 0.5
                {
                    let (sr, cr) = rc.rotation_rad.sin_cos();
                    let s_f = rc.scale * 0.5;
                    init_fine = Similarity2D {
                        tx: rc.tx - s_f * (cr * 0.5 - sr * 0.5),
                        ty: rc.ty - s_f * (sr * 0.5 + cr * 0.5),
                        scale: s_f,
                        rotation_rad: rc.rotation_rad,
                        inliers: 0,
                    };
                }
            }
        }

        // 粗层 0.5x ICIA：4× 更宽收敛盆，可从 ±12% 缩放偏差直接拉入细层盆内
        if let Some(c_tpl) = coarse_icia_opt.as_ref() {
            let (s0, c0) = init_fine.rotation_rad.sin_cos();
            let c_init = Similarity2D {
                tx: init_fine.tx + init_fine.scale * (c0 * 0.5 - s0 * 0.5),
                ty: init_fine.ty + init_fine.scale * (s0 * 0.5 + c0 * 0.5),
                scale: init_fine.scale * 2.0,
                rotation_rad: init_fine.rotation_rad,
                inliers: 0,
            };
            if let Ok((rc, _)) =
                refine_pose_icia_on_level_iters(coarse_level, c_tpl, c_init, 10, scratch)
            {
                let (sr, cr) = rc.rotation_rad.sin_cos();
                let s_f = rc.scale * 0.5;
                init_fine = Similarity2D {
                    tx: rc.tx - s_f * (cr * 0.5 - sr * 0.5),
                    ty: rc.ty - s_f * (sr * 0.5 + cr * 0.5),
                    scale: s_f,
                    rotation_rad: rc.rotation_rad,
                    inliers: 0,
                };
            }
        }

        refine_pose_icia_on_level_iters(level, icia_tpl, init_fine, 6, scratch).ok()
    };

    let mut best_fit: Option<(Similarity2D, f64)> = None;
    for &factor in &[1.0f64, 0.91, 1.10, 0.80, 1.25] {
        if let Some(cand) = try_scale(s_lvl_base * factor)
            && best_fit.is_none_or(|(_, bz)| cand.1 > bz)
        {
            best_fit = Some(cand);
        }
        if best_fit.is_some_and(|(_, z)| z >= 0.78) {
            break;
        }
    }

    let Some((mut pose_l0, zncc)) = best_fit else {
        return Ok(None);
    };
    if !zncc.is_finite() || zncc < 0.72 {
        return Ok(None);
    }

    let geom = match validate_rotated_bigmap_corners(
        pose_l0,
        res_w as i32,
        res_h as i32,
        frame_width,
        frame_height,
        coord,
        map_to_coord_scale,
        min_span_x,
        min_span_y,
    ) {
        Ok(g) => g,
        Err(_) => return Ok(None),
    };

    let zoom_ratio = geom.zoom / prev.zoom.max(1e-3);
    if !zoom_ratio.is_finite() || !(0.625..=1.6).contains(&zoom_ratio) {
        return Ok(None);
    }

    let inliers = calibrated_dense_tracking_inliers(zncc);
    pose_l0.inliers = inliers;
    let rotation_deg = wrap_angle_deg_signed(pose_l0.rotation_rad.to_degrees() as f32);
    if wrap_angle_deg_signed(rotation_deg - prev.rotation_deg).abs() > 0.8 {
        return Ok(None);
    }

    Ok(Some(BigMapPoseOutput {
        rect: bigmap::BigMapRectMatch {
            game_center_x: geom.game_center_x,
            game_center_y: geom.game_center_y,
            game_tl_x: geom.game_tl_x,
            game_tl_y: geom.game_tl_y,
            game_br_x: geom.game_br_x,
            game_br_y: geom.game_br_y,
            frame_width,
            frame_height,
            inliers,
            query_kps: 0,
            good_matches: inliers,
        },
        scale: geom.scale,
        zoom: geom.zoom,
        rotation_deg,
        match_source: BigMapMatchSource::DenseTracking,
    }))
}

/// 将查询图按尺度 `s_coarse` 与旋转角 `rot_rad` 重采样为紧凑小模板，供 `CachedMapZncc` 检索。
fn build_scaled_rotated_template_u8(
    query_u8: &[u8],
    mask_u8: &[u8],
    res_w: usize,
    res_h: usize,
    s_coarse: f64,
    rot_rad: f64,
    out_u8: &mut Vec<u8>,
    out_mask: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    let abs_cos = rot_rad.cos().abs();
    let abs_sin = rot_rad.sin().abs();
    let bw = ((res_w as f64 * abs_cos + res_h as f64 * abs_sin) * s_coarse).round() as usize;
    let bh = ((res_w as f64 * abs_sin + res_h as f64 * abs_cos) * s_coarse).round() as usize;
    if bw < 16 || bh < 12 {
        return None;
    }

    let total = bw * bh;
    out_u8.resize(total, 0);
    out_mask.resize(total, 0);

    let q_cx = (res_w as f64 - 1.0) * 0.5;
    let q_cy = (res_h as f64 - 1.0) * 0.5;
    let t_cx = (bw as f64 - 1.0) * 0.5;
    let t_cy = (bh as f64 - 1.0) * 0.5;
    let inv_s = 1.0 / s_coarse;
    let (sin_t, cos_t) = rot_rad.sin_cos();

    let mut active = 0usize;
    for ty in 0..bh {
        let uy = ty as f64 - t_cy;
        for tx in 0..bw {
            let ux = tx as f64 - t_cx;
            let qx = q_cx + inv_s * (cos_t * ux + sin_t * uy);
            let qy = q_cy + inv_s * (-sin_t * ux + cos_t * uy);
            let dst_idx = ty * bw + tx;
            if let Some(v) = sample_u8_bilinear_zero(query_u8, res_w, res_h, qx, qy) {
                let mx = (qx.round() as usize).min(res_w - 1);
                let my = (qy.round() as usize).min(res_h - 1);
                if mask_u8[my * res_w + mx] > 0 {
                    out_u8[dst_idx] = v.round().clamp(0.0, 255.0) as u8;
                    out_mask[dst_idx] = 255;
                    active += 1;
                    continue;
                }
            }
            out_u8[dst_idx] = 0;
            out_mask[dst_idx] = 0;
        }
    }

    if active < 32 {
        return None;
    }
    Some((bw, bh))
}

/// Step 3C 全局多尺度稠密相位/ZNCC 救援：覆盖低纹理海面、沙漠、暗图、`zoom ~ 1.0` 及旋转帧。
///
/// 利用 `L3 (0.125x)` 缓存频谱 `CachedMapZncc` 搜索候选位姿（命中 `zncc >= 0.64` 立即早停），
/// 随后在对应金字塔层上执行 4-DOF ICIA 精修，精修后掩膜 ZNCC `>= 0.58` 时输出 `DenseRescue`。
#[allow(clippy::too_many_arguments)]
pub(super) fn rescue_dense_multiscale_on_pyramid(
    pyr: &MapPyramid3,
    query_u8: &[u8],
    mask_u8: &[u8],
    res_w: usize,
    res_h: usize,
    frame_width: u32,
    frame_height: u32,
    coord: TeyvatCoordTransform,
    map_to_coord_scale: f32,
    min_span_x: f32,
    min_span_y: f32,
    zoom_candidates: &[f64],
    try_rotated: bool,
    icia_tpl: &crate::math_loc::similarity::PreparedIciaTemplate,
    scratch: &mut DenseMapScratch,
) -> Result<Option<crate::math_loc::BigMapPoseOutput>, CvError> {
    use crate::math_loc::{
        BigMapMatchSource, BigMapPoseOutput, Similarity2D, calibrated_dense_rescue_inliers,
        wrap_angle_deg_signed,
    };

    let q_cx = (res_w as f64 - 1.0) * 0.5;
    let q_cy = (res_h as f64 - 1.0) * 0.5;
    let coarse_s = pyr.cached_scale as f64;
    let inv_coarse_s = 1.0 / coarse_s;
    let coarse_shift = 0.5 * (inv_coarse_s - 1.0);
    let mut best: Option<(Similarity2D, ValidatedBigMapGeometry, f64)> = None;

    let mut run_angle_pass = |rot_deg: f64,
                              zooms: &[f64],
                              best_out: &mut Option<(Similarity2D, ValidatedBigMapGeometry, f64)>|
     -> Result<(), CvError> {
        let rot_rad = rot_deg.to_radians();
        let (sin_t, cos_t) = rot_rad.sin_cos();

        for &zoom in zooms {
            let s_l0 = (1080.0 * zoom / 2.361) * (coord.block_scale_to_1024 as f64)
                / ((map_to_coord_scale as f64) * (res_h as f64));
            let s_coarse = s_l0 * coarse_s;
            if !s_coarse.is_finite() || s_coarse <= 0.015 {
                continue;
            }
            let Some((tw, th)) = build_scaled_rotated_template_u8(
                query_u8,
                mask_u8,
                res_w,
                res_h,
                s_coarse,
                rot_rad,
                &mut scratch.tpl_u8,
                &mut scratch.tpl_mask,
            ) else {
                continue;
            };
            let Some(((bx, by), _coarse_zncc)) = pyr.match_coarse_masked_zncc(
                &scratch.tpl_u8,
                &scratch.tpl_mask,
                tw,
                th,
                &mut scratch.zncc_result,
            ) else {
                continue;
            };

            let est_cx_coarse = bx as f64 + (tw as f64 - 1.0) * 0.5;
            let est_cy_coarse = by as f64 + (th as f64 - 1.0) * 0.5;
            let est_cx_l0 = est_cx_coarse * inv_coarse_s + coarse_shift;
            let est_cy_l0 = est_cy_coarse * inv_coarse_s + coarse_shift;
            let init_l0 = Similarity2D {
                tx: est_cx_l0 - s_l0 * (cos_t * q_cx - sin_t * q_cy),
                ty: est_cy_l0 - s_l0 * (sin_t * q_cx + cos_t * q_cy),
                scale: s_l0,
                rotation_rad: rot_rad,
                inliers: 0,
            };

            let level = pyr.select_level_for_zoom(zoom);
            let Ok((pose_l0, zncc)) = refine_pose_icia_on_level(level, icia_tpl, init_l0, scratch)
            else {
                continue;
            };
            if !zncc.is_finite() || zncc < 0.45 {
                continue;
            }
            if let Ok(geom) = validate_rotated_bigmap_corners(
                pose_l0,
                res_w as i32,
                res_h as i32,
                frame_width,
                frame_height,
                coord,
                map_to_coord_scale,
                min_span_x,
                min_span_y,
            ) {
                if best_out.as_ref().is_none_or(|(_, _, bz)| zncc > *bz) {
                    *best_out = Some((pose_l0, geom, zncc));
                }
                if zncc >= 0.64 {
                    break;
                }
            }
        }
        Ok(())
    };

    run_angle_pass(0.0, zoom_candidates, &mut best)?;
    if try_rotated && best.as_ref().is_none_or(|(_, _, z)| *z < 0.58) {
        let fallback_zooms = if zoom_candidates.len() >= 2 {
            [zoom_candidates[zoom_candidates.len() / 2], zoom_candidates[zoom_candidates.len() - 1]]
        } else {
            [2.0, 3.4]
        };
        run_angle_pass(-22.0, &fallback_zooms, &mut best)?;
        if best.as_ref().is_none_or(|(_, _, z)| *z < 0.64) {
            run_angle_pass(22.0, &fallback_zooms, &mut best)?;
        }
    }

    let Some((mut pose_l0, geom, zncc)) = best else {
        return Ok(None);
    };
    if !zncc.is_finite() || zncc < 0.58 {
        return Ok(None);
    }

    let inliers = calibrated_dense_rescue_inliers(zncc);
    pose_l0.inliers = inliers;
    let rotation_deg = wrap_angle_deg_signed(pose_l0.rotation_rad.to_degrees() as f32);

    Ok(Some(BigMapPoseOutput {
        rect: bigmap::BigMapRectMatch {
            game_center_x: geom.game_center_x,
            game_center_y: geom.game_center_y,
            game_tl_x: geom.game_tl_x,
            game_tl_y: geom.game_tl_y,
            game_br_x: geom.game_br_x,
            game_br_y: geom.game_br_y,
            frame_width,
            frame_height,
            inliers,
            query_kps: 0,
            good_matches: inliers,
        },
        scale: geom.scale,
        zoom: geom.zoom,
        rotation_deg,
        match_source: BigMapMatchSource::DenseRescue,
    }))
}
