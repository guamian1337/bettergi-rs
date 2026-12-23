use std::fs;
use std::path::{Path, PathBuf};

use opencv::core::{self, DMatch, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{BFMatcher, Feature2DTrait, FlannBasedMatcher, SIFT};
use opencv::imgproc::{self, INTER_NEAREST};
use opencv::prelude::{
    DescriptorMatcherTrait, DescriptorMatcherTraitConst, KeyPointTraitConst, MatTraitConstManual,
    MatTraitManual,
};

use crate::CvError;
use crate::orientation::MiniMapPreprocessor;
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::coord::{
    TEYVAT_BLOCK_WIDTH_2048, TEYVAT_MAP_COLS, TEYVAT_MAP_ROWS, TEYVAT_MAP_UP_ROWS_15,
    TEYVAT_MAP_UP_ROWS_19, TeyvatCoordTransform,
};
use super::{
    detect_png_dimensions, fit_translation_scale_ransac, load_descriptors_png_u8,
    load_keypoints_with_response_bin,
};

const GRID_THIN_CELL_PX: f32 = 64.0;
const GRID_THIN_CAP_PER_CELL: usize = 20;

/// Converts SIFT `f32` descriptors in-place to RootSIFT (L1-normalized, element-wise sqrt).
/// Euclidean L2 distance on RootSIFT vectors equals Hellinger distance, improving inlier purity.
pub(super) fn rootsift_f32_inplace(mat: &mut Mat) -> Result<(), CvError> {
    let rows = mat.rows();
    let dim = mat.cols();
    if rows <= 0 || dim <= 0 {
        return Ok(());
    }
    let row_len = dim as usize;
    let data = mat.data_typed_mut::<f32>()?;
    for r in 0..(rows as usize) {
        let row = &mut data[r * row_len..(r + 1) * row_len];
        let mut sum = 0.0f32;
        for &v in row.iter() {
            sum += v.max(0.0);
        }
        let inv = 1.0 / (sum + 1e-7);
        for v in row.iter_mut() {
            *v = (v.max(0.0) * inv).sqrt();
        }
    }
    Ok(())
}

/// Converts selected `CV_8U` descriptor rows into a contiguous RootSIFT `CV_32FC1` matrix.
fn u8_rows_to_rootsift_f32(u8_desc: &Mat, indices: &[usize]) -> Result<Mat, CvError> {
    let dim = u8_desc.cols() as usize;
    let mut out = Mat::new_rows_cols_with_default(
        indices.len() as i32,
        dim as i32,
        core::CV_32FC1,
        core::Scalar::all(0.0),
    )?;
    let src = u8_desc.data_typed::<u8>()?;
    let dst = out.data_typed_mut::<f32>()?;
    for (o, &i) in indices.iter().enumerate() {
        let s = &src[i * dim..(i + 1) * dim];
        let mut sum = 0u32;
        for &v in s {
            sum += v as u32;
        }
        let inv = 1.0 / (sum as f32 + 1e-7);
        let d = &mut dst[o * dim..(o + 1) * dim];
        for j in 0..dim {
            d[j] = ((s[j] as f32) * inv).sqrt();
        }
    }
    Ok(out)
}

/// Keeps at most `cap_per_cell` highest-`response` keypoints in each `cell_px x cell_px` cell.
/// Sparse regions are kept intact while dense clusters are trimmed to save RAM and FLANN build time.
fn thin_keypoints_grid_topk(
    pts: Vec<Point2f>,
    desc_u8: Mat,
    responses: &[f32],
    cell_px: f32,
    cap_per_cell: usize,
    map_w: i32,
    map_h: i32,
) -> Result<(Vec<Point2f>, Mat), CvError> {
    let n = pts.len();
    if n == 0 || cap_per_cell == 0 || n != desc_u8.rows() as usize || n != responses.len() {
        return Ok((pts, desc_u8));
    }
    let cols = ((map_w as f32 / cell_px).ceil() as usize).max(1);
    let rows = ((map_h as f32 / cell_px).ceil() as usize).max(1);
    let mut buckets: Vec<Vec<(f32, u32)>> = vec![Vec::new(); rows * cols];
    for (i, pt) in pts.iter().enumerate() {
        let c = ((pt.x / cell_px).floor() as isize).clamp(0, cols as isize - 1) as usize;
        let r = ((pt.y / cell_px).floor() as isize).clamp(0, rows as isize - 1) as usize;
        buckets[r * cols + c].push((responses[i], i as u32));
    }
    let mut keep = Vec::with_capacity(n);
    for mut list in buckets {
        if list.len() > cap_per_cell {
            list.select_nth_unstable_by(cap_per_cell, |a, b| b.0.total_cmp(&a.0));
            list.truncate(cap_per_cell);
        }
        for (_, idx) in list {
            keep.push(idx as usize);
        }
    }
    if keep.len() == n {
        return Ok((pts, desc_u8));
    }
    keep.sort_unstable();

    let dim = desc_u8.cols() as usize;
    let src_desc = if desc_u8.depth() == core::CV_8U && desc_u8.is_continuous() {
        desc_u8
    } else if desc_u8.depth() == core::CV_8U {
        desc_u8.try_clone()?
    } else {
        let mut u8_mat = Mat::default();
        desc_u8.convert_to(&mut u8_mat, core::CV_8U, 1.0, 0.0)?;
        if u8_mat.is_continuous() {
            u8_mat
        } else {
            u8_mat.try_clone()?
        }
    };
    let mut new_pts = Vec::with_capacity(keep.len());
    let mut new_desc = Mat::new_rows_cols_with_default(
        keep.len() as i32,
        dim as i32,
        core::CV_8UC1,
        core::Scalar::all(0.0),
    )?;
    let src_bytes = src_desc.data_typed::<u8>()?;
    let dst_bytes = new_desc.data_typed_mut::<u8>()?;
    for (o, &i) in keep.iter().enumerate() {
        new_pts.push(pts[i]);
        dst_bytes[o * dim..(o + 1) * dim].copy_from_slice(&src_bytes[i * dim..(i + 1) * dim]);
    }
    Ok((new_pts, new_desc))
}

struct CachedMergedSiftBlock {
    center_row: i32,
    center_col: i32,
    pts: Vec<Point2f>,
    desc: Mat,
    flann: Option<opencv::core::Ptr<FlannBasedMatcher>>,
}

pub(super) struct MiniMapSiftLayer {
    pub(super) floor: i32,
    pub(super) train_pts: Vec<Point2f>,
    train_desc: Mat,
    split_rows: i32,
    split_cols: i32,
    cell_width: i32,
    cell_height: i32,
    cells: Vec<Vec<u32>>,
    cached_block: Option<CachedMergedSiftBlock>,
    global_flann: Option<opencv::core::Ptr<FlannBasedMatcher>>,
}

impl MiniMapSiftLayer {
    pub(super) fn from_features(
        floor: i32,
        train_pts: Vec<Point2f>,
        train_desc: Mat,
        map_rows: i32,
        map_cols: i32,
        block_width: i32,
    ) -> Result<Self, CvError> {
        if train_pts.len() != train_desc.rows() as usize {
            return Err(CvError::InvalidImage(format!(
                "SIFT 特征点数量与描述子行数不一致: pts={}, desc_rows={}",
                train_pts.len(),
                train_desc.rows()
            )));
        }
        let cells_per_block = (block_width / 512).max(2);
        let split_rows = (map_rows * cells_per_block).max(1);
        let split_cols = (map_cols * cells_per_block).max(1);
        let map_w = map_cols * block_width;
        let map_h = map_rows * block_width;
        let cell_width = (map_w / split_cols).max(1);
        let cell_height = (map_h / split_rows).max(1);
        let mut cells = vec![Vec::<u32>::new(); (split_rows * split_cols) as usize];
        for (idx, pt) in train_pts.iter().enumerate() {
            let r = ((pt.y / cell_height as f32) as i32).clamp(0, split_rows - 1);
            let c = ((pt.x / cell_width as f32) as i32).clamp(0, split_cols - 1);
            cells[(r * split_cols + c) as usize].push(idx as u32);
        }
        if train_pts.len() != train_desc.rows() as usize {
            return Err(CvError::InvalidImage(format!(
                "SIFT 特征点与描述符行数不匹配: pts={}, rows={}",
                train_pts.len(),
                train_desc.rows()
            )));
        }
        if train_desc.channels() != 1 || train_desc.cols() <= 0 {
            return Err(CvError::InvalidImage(format!(
                "SIFT 描述符格式非法: channels={}, cols={}",
                train_desc.channels(),
                train_desc.cols()
            )));
        }
        let train_desc = if train_desc.depth() == core::CV_8U {
            if train_desc.is_continuous() {
                train_desc
            } else {
                train_desc.try_clone()?
            }
        } else {
            let mut u8_desc = Mat::default();
            train_desc.convert_to(&mut u8_desc, core::CV_8U, 1.0, 0.0)?;
            if u8_desc.is_continuous() {
                u8_desc
            } else {
                u8_desc.try_clone()?
            }
        };
        Ok(Self {
            floor,
            train_pts,
            train_desc,
            split_rows,
            split_cols,
            cell_width,
            cell_height,
            cells,
            cached_block: None,
            global_flann: None,
        })
    }

    pub(super) fn build(
        floor: i32,
        kp_path: &Path,
        desc_path: &Path,
        map_rows: i32,
        map_cols: i32,
    ) -> Result<Self, CvError> {
        let (raw_pts, responses) = load_keypoints_with_response_bin(kp_path)?;
        let raw_desc = load_descriptors_png_u8(desc_path)?;
        let map_w = map_cols * TEYVAT_BLOCK_WIDTH_2048;
        let map_h = map_rows * TEYVAT_BLOCK_WIDTH_2048;
        let (train_pts, train_desc) = thin_keypoints_grid_topk(
            raw_pts,
            raw_desc,
            &responses,
            GRID_THIN_CELL_PX,
            GRID_THIN_CAP_PER_CELL,
            map_w,
            map_h,
        )?;
        Self::from_features(
            floor,
            train_pts,
            train_desc,
            map_rows,
            map_cols,
            TEYVAT_BLOCK_WIDTH_2048,
        )
    }

    #[cfg(test)]
    pub(super) fn block_for_image_pos(&mut self, img_x: f32, img_y: f32) -> Result<(&[Point2f], &Mat), CvError> {
        let block = self.ensure_cached_block(img_x, img_y)?;
        Ok((block.pts.as_slice(), &block.desc))
    }

    pub(super) fn match_block_knn(
        &mut self,
        img_x: f32,
        img_y: f32,
        query_desc: &Mat,
        bf_matcher: &opencv::core::Ptr<BFMatcher>,
        knn: &mut Vector<Vector<DMatch>>,
    ) -> Result<&[Point2f], CvError> {
        let block = self.ensure_cached_block(img_x, img_y)?;
        if block.desc.empty() {
            knn.clear();
            return Ok(block.pts.as_slice());
        }
        // Use a cached per-block FLANN KD-tree for large blocks (~10-16x faster than brute-force
        // BFMatcher and avoids 10-thread ConcRT CPU fan-out).
        if block.desc.rows() >= 256 {
            if block.flann.is_none() {
                let mut flann = FlannBasedMatcher::create()?;
                let mut train_vec = Vector::<Mat>::new();
                train_vec.push(block.desc.try_clone()?);
                flann.add(&train_vec)?;
                flann.train()?;
                block.flann = Some(flann);
            }
            block
                .flann
                .as_mut()
                .unwrap()
                .knn_match_def(query_desc, knn, 2)?;
        } else {
            bf_matcher.knn_train_match_def(query_desc, &block.desc, knn, 2)?;
        }
        Ok(block.pts.as_slice())
    }

    fn ensure_cached_block(&mut self, img_x: f32, img_y: f32) -> Result<&mut CachedMergedSiftBlock, CvError> {
        let center_row = ((img_y / self.cell_height as f32).floor() as i32).clamp(0, self.split_rows - 1);
        let center_col = ((img_x / self.cell_width as f32).floor() as i32).clamp(0, self.split_cols - 1);
        let cache_hit = self
            .cached_block
            .as_ref()
            .is_some_and(|b| b.center_row == center_row && b.center_col == center_col);
        if !cache_hit {
            let r0 = (center_row - 1).max(0);
            let r1 = (center_row + 1).min(self.split_rows - 1);
            let c0 = (center_col - 1).max(0);
            let c1 = (center_col + 1).min(self.split_cols - 1);
            let mut total = 0usize;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    total += self.cells[(r * self.split_cols + c) as usize].len();
                }
            }
            let mut idxs = Vec::with_capacity(total);
            let mut pts = Vec::with_capacity(total);
            let desc = if total == 0 {
                Mat::default()
            } else {
                for r in r0..=r1 {
                    for c in c0..=c1 {
                        for &idx in &self.cells[(r * self.split_cols + c) as usize] {
                            let i = idx as usize;
                            pts.push(self.train_pts[i]);
                            idxs.push(i);
                        }
                    }
                }
                u8_rows_to_rootsift_f32(&self.train_desc, &idxs)?
            };
            self.cached_block = Some(CachedMergedSiftBlock {
                center_row,
                center_col,
                pts,
                desc,
                flann: None,
            });
        }
        Ok(self.cached_block.as_mut().unwrap())
    }

    pub(super) fn ensure_global_flann(&mut self) -> Result<&mut opencv::core::Ptr<FlannBasedMatcher>, CvError> {
        if self.global_flann.is_none() {
            let mut flann = FlannBasedMatcher::create()?;
            let mut train_desc_f32 = Mat::default();
            self.train_desc
                .convert_to(&mut train_desc_f32, core::CV_32FC1, 1.0, 0.0)?;
            rootsift_f32_inplace(&mut train_desc_f32)?;
            let mut train_vec = Vector::<Mat>::new();
            train_vec.push(train_desc_f32);
            flann.add(&train_vec)?;
            flann.train()?;
            drop(train_vec);
            self.global_flann = Some(flann);
        }
        Ok(self.global_flann.as_mut().unwrap())
    }
}

/// 2048 分块 SIFT 小地图定位器（对齐 C# `TeyvatMap` / `SceneBaseMap`，用于至冬及 `map_match_method == "SIFT"` 路线）。
pub struct MiniMapSiftLocalizer {
    map_dir: PathBuf,
    pub(super) coord: TeyvatCoordTransform,
    map_rows: i32,
    pub(super) layers: Vec<MiniMapSiftLayer>,
    prev_layer_idx: Option<usize>,
    preprocessor: MiniMapPreprocessor,
    sift: opencv::core::Ptr<SIFT>,
    bf_matcher: opencv::core::Ptr<BFMatcher>,
    mini_gray_buf: Mat,
    query_gray_buf: Mat,
    query_mask_buf: Mat,
    query_kps_buf: Vector<KeyPoint>,
    query_desc_buf: Mat,
    knn_buf: Vector<Vector<DMatch>>,
}

impl MiniMapSiftLocalizer {
    pub fn new(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        // nOctaveLayers=2 + contrastThreshold=0.025 + 130x130 query:
        // keeps 260x260 f32 base octave (~264 KB < 512 KB heap threshold), faster & matches
        // 156x156 accuracy on Teyvat_Map_7.2.png without touching 2048 descriptor assets.
        let sift = SIFT::create(0, 3, 0.025, 10.0, 1.6, false)?;
        let bf_matcher = BFMatcher::create(core::NORM_L2, false)?;
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            coord: TeyvatCoordTransform::default(),
            map_rows: TEYVAT_MAP_ROWS,
            layers: Vec::new(),
            prev_layer_idx: None,
            preprocessor: MiniMapPreprocessor::new()?,
            sift,
            bf_matcher,
            mini_gray_buf: Mat::default(),
            query_gray_buf: Mat::default(),
            query_mask_buf: Mat::default(),
            query_kps_buf: Vector::new(),
            query_desc_buf: Mat::default(),
            knn_buf: Vector::new(),
        })
    }

    pub fn is_loaded(&self) -> bool {
        !self.layers.is_empty()
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
    }

    pub fn ensure_loaded(&mut self) -> Result<(), CvError> {
        if !self.layers.is_empty() {
            return Ok(());
        }
        let mut pairs: Vec<(i32, PathBuf, PathBuf)> = Vec::new();
        for entry in fs::read_dir(&self.map_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with("Teyvat_") || !name.ends_with("_2048_SIFT.kp.bin") {
                continue;
            }
            let middle = &name["Teyvat_".len()..name.len() - "_2048_SIFT.kp.bin".len()];
            let Ok(floor) = middle.parse::<i32>() else {
                continue;
            };
            let mat_path = self
                .map_dir
                .join(format!("Teyvat_{floor}_2048_SIFT.mat.png"));
            if mat_path.is_file() {
                pairs.push((floor, path, mat_path));
            }
        }
        if pairs.is_empty() {
            let missing = self.map_dir.join("Teyvat_0_2048_SIFT.kp.bin");
            return Err(CvError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("未找到 2048 SIFT 地图特征库: {}", missing.display()),
            )));
        }
        // 地表 0 层优先，其次 -1, -2...
        pairs.sort_by(|a, b| b.0.cmp(&a.0));

        let map_256_path = self.map_dir.join("Teyvat_0_256.png");
        let map_rows = if let Some((_, h)) = detect_png_dimensions(&map_256_path) {
            ((h as i32) + 128) / 256
        } else {
            TEYVAT_MAP_ROWS
        };
        let up_rows = if map_rows <= 15 {
            TEYVAT_MAP_UP_ROWS_15
        } else if map_rows >= 19 {
            TEYVAT_MAP_UP_ROWS_19
        } else {
            TEYVAT_MAP_UP_ROWS_15 + (map_rows - 15)
        };
        self.map_rows = map_rows.max(15);
        self.coord = TeyvatCoordTransform::for_up_rows(up_rows);

        let mut layers = Vec::with_capacity(pairs.len());
        for (floor, kp_path, mat_path) in pairs {
            layers.push(MiniMapSiftLayer::build(
                floor,
                &kp_path,
                &mat_path,
                self.map_rows,
                TEYVAT_MAP_COLS,
            )?);
        }
        self.layers = layers;
        Ok(())
    }

    pub fn locate(
        &mut self,
        minimap_bgr: &Mat,
        prev_game_pos: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.ensure_loaded()?;
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        if stddev[0].max(stddev[1]).max(stddev[2]) < 4.0 {
            return Ok(None);
        }

        imgproc::cvt_color(
            &mini_bgr,
            &mut self.mini_gray_buf,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        // 保持 156x156 原尺寸（OpenCV SIFT 内部 2x 放大后单层 312x312 f32 ≈ 380 KB < 512 KB 阈值），
        // 配合复用的 Mat / KeyPoint 容器，兼顾 MapBack_1 实图召回率与低 heap commit。
        const SIFT_QUERY_SIZE: i32 = 156;
        let query_gray: &Mat =
            if self.mini_gray_buf.cols() == SIFT_QUERY_SIZE
                && self.mini_gray_buf.rows() == SIFT_QUERY_SIZE
            {
                &self.mini_gray_buf
            } else {
                imgproc::resize(
                    &self.mini_gray_buf,
                    &mut self.query_gray_buf,
                    Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
                    0.0,
                    0.0,
                    imgproc::INTER_CUBIC,
                )?;
                &self.query_gray_buf
            };
        let query_mask: &Mat =
            if mask.cols() == SIFT_QUERY_SIZE && mask.rows() == SIFT_QUERY_SIZE {
                &mask
            } else {
                imgproc::resize(
                    &mask,
                    &mut self.query_mask_buf,
                    Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
                    0.0,
                    0.0,
                    INTER_NEAREST,
                )?;
                &self.query_mask_buf
            };

        self.query_kps_buf.clear();
        self.sift.detect_and_compute(
            query_gray,
            query_mask,
            &mut self.query_kps_buf,
            &mut self.query_desc_buf,
            false,
        )?;
        if self.query_kps_buf.is_empty() || self.query_desc_buf.empty() {
            return Ok(None);
        }
        rootsift_f32_inplace(&mut self.query_desc_buf)?;

        let order: Vec<usize> = match (prev_game_pos, self.prev_layer_idx) {
            (Some(_), Some(prev_idx)) if prev_idx < self.layers.len() => std::iter::once(prev_idx)
                .chain((0..self.layers.len()).filter(|&i| i != prev_idx))
                .collect(),
            _ => (0..self.layers.len()).collect(),
        };

        let hint_img = prev_game_pos.map(|(gx, gy)| self.coord.game_to_image(gx, gy));
        for layer_idx in order {
            let matched = if let Some((img_x, img_y)) = hint_img {
                self.knn_buf.clear();
                let pts = self.layers[layer_idx].match_block_knn(
                    img_x,
                    img_y,
                    &self.query_desc_buf,
                    &self.bf_matcher,
                    &mut self.knn_buf,
                )?;
                if self.knn_buf.is_empty() {
                    None
                } else {
                    solve_minimap_sift_homography(
                        &self.query_kps_buf,
                        pts,
                        &self.knn_buf,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                        3.0,
                    )?
                }
            } else {
                self.knn_buf.clear();
                {
                    let flann = self.layers[layer_idx].ensure_global_flann()?;
                    flann.knn_match_def(&self.query_desc_buf, &mut self.knn_buf, 2)?;
                }
                let pts = &self.layers[layer_idx].train_pts;
                solve_minimap_sift_homography(
                    &self.query_kps_buf,
                    pts,
                    &self.knn_buf,
                    SIFT_QUERY_SIZE as f32,
                    self.coord,
                    3.0,
                )?
            };

            if let Some((game_x, game_y, confidence)) = matched {
                self.prev_layer_idx = Some(layer_idx);
                return Ok(Some(MiniMapMatchOutput {
                    game_x,
                    game_y,
                    confidence,
                    floor: self.layers[layer_idx].floor,
                    camera_angle: cam_angle,
                    camera_confidence: cam_conf,
                }));
            }
        }

        Ok(None)
    }
}

pub(super) fn solve_minimap_sift_homography(
    query_kps: &Vector<KeyPoint>,
    train_pts: &[Point2f],
    knn_matches: &Vector<Vector<DMatch>>,
    query_size: f32,
    coord: TeyvatCoordTransform,
    reproj_thresh: f64,
) -> Result<Option<(f32, f32, f64)>, CvError> {
    let mut src_pts: Vec<(f64, f64)> = Vec::new();
    let mut dst_pts: Vec<(f64, f64)> = Vec::new();
    for pair in knn_matches.iter() {
        if pair.len() == 2 {
            let m0 = pair.get(0)?;
            let m1 = pair.get(1)?;
            if m0.distance < 0.75 * m1.distance {
                let qp = query_kps.get(m0.query_idx as usize)?.pt();
                let tp = train_pts[m0.train_idx as usize];
                src_pts.push((qp.x as f64, qp.y as f64));
                dst_pts.push((tp.x as f64, tp.y as f64));
            }
        }
    }
    let good_count = src_pts.len();
    if good_count < 7 {
        return Ok(None);
    }

    // 小地图固定北朝上且无透视畸变：3-DOF 平移 + 等比缩放比 8-DOF find_homography
    // 在低内点/动态标点遮挡下显著更稳，且无需额外的 OpenCV 堆分配。
    let Some(fit) = fit_translation_scale_ransac(&src_pts, &dst_pts, reproj_thresh) else {
        return Ok(None);
    };
    let inliers = fit.inliers;
    if inliers < 4 {
        return Ok(None);
    }

    let p_tl = fit.map_point(0.0, 0.0);
    let p_center = fit.map_point(query_size as f64 * 0.5, query_size as f64 * 0.5);
    let p_br = fit.map_point(query_size as f64, query_size as f64);

    let (tl_x, tl_y) = coord.image_to_game(p_tl.x, p_tl.y);
    let (center_x, center_y) = coord.image_to_game(p_center.x, p_center.y);
    let (br_x, br_y) = coord.image_to_game(p_br.x, p_br.y);
    if !center_x.is_finite() || !center_y.is_finite() {
        return Ok(None);
    }
    let span_x = (tl_x - br_x).abs();
    let span_y = (tl_y - br_y).abs();
    if !(40.0..=800.0).contains(&span_x) || !(40.0..=800.0).contains(&span_y) {
        return Ok(None);
    }

    let ratio_conf = (inliers as f64) / (good_count as f64);
    let count_bonus = ((inliers.saturating_sub(4)) as f64 / 20.0).min(1.0);
    let confidence = (0.74 + 0.15 * count_bonus + 0.10 * ratio_conf).clamp(0.74, 0.99);
    Ok(Some((center_x, center_y, confidence)))
}
