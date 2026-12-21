use std::fs;
use std::path::{Path, PathBuf};

use opencv::geometry::{RANSAC, find_homography};
use opencv::core::{self, DMatch, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{BFMatcher, Feature2DTrait, FlannBasedMatcher, SIFT};
use opencv::imgproc::{self, INTER_CUBIC, INTER_NEAREST};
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
use super::{detect_png_dimensions, load_descriptors_png_u8, load_keypoint_points_bin};

struct CachedMergedSiftBlock {
    center_row: i32,
    center_col: i32,
    pts: Vec<Point2f>,
    desc: Mat,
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
        let split_rows = (map_rows * 2).max(1);
        let split_cols = (map_cols * 2).max(1);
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
        let train_pts = load_keypoint_points_bin(kp_path)?;
        let train_desc = load_descriptors_png_u8(desc_path)?;
        Self::from_features(
            floor,
            train_pts,
            train_desc,
            map_rows,
            map_cols,
            TEYVAT_BLOCK_WIDTH_2048,
        )
    }

    pub(super) fn block_for_image_pos(&mut self, img_x: f32, img_y: f32) -> Result<(&[Point2f], &Mat), CvError> {
        let center_row = ((img_y / self.cell_height as f32).round() as i32).clamp(0, self.split_rows - 1);
        let center_col = ((img_x / self.cell_width as f32).round() as i32).clamp(0, self.split_cols - 1);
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
            let dim = self.train_desc.cols() as usize;
            let mut pts = Vec::with_capacity(total);
            let desc = if total == 0 {
                Mat::default()
            } else {
                let mut desc = Mat::new_rows_cols_with_default(total as i32, dim as i32, core::CV_32FC1, core::Scalar::all(0.0))?;
                let src_slice = self.train_desc.data_typed::<u8>()?;
                let dst_slice = desc.data_typed_mut::<f32>()?;
                let mut out_row = 0usize;
                for r in r0..=r1 {
                    for c in c0..=c1 {
                        for &idx in &self.cells[(r * self.split_cols + c) as usize] {
                            let i = idx as usize;
                            pts.push(self.train_pts[i]);
                            let row_start = i * dim;
                            let dst_start = out_row * dim;
                            for j in 0..dim {
                                dst_slice[dst_start + j] = src_slice[row_start + j] as f32;
                            }
                            out_row += 1;
                        }
                    }
                }
                desc
            };
            self.cached_block = Some(CachedMergedSiftBlock {
                center_row,
                center_col,
                pts,
                desc,
            });
        }
        let block = self.cached_block.as_ref().unwrap();
        Ok((block.pts.as_slice(), &block.desc))
    }

    pub(super) fn ensure_global_flann(&mut self) -> Result<&mut opencv::core::Ptr<FlannBasedMatcher>, CvError> {
        if self.global_flann.is_none() {
            let mut flann = FlannBasedMatcher::create()?;
            let mut train_desc_f32 = Mat::default();
            self.train_desc
                .convert_to(&mut train_desc_f32, core::CV_32FC1, 1.0, 0.0)?;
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
}

impl MiniMapSiftLocalizer {
    pub fn new(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        let sift = SIFT::create(0, 3, 0.04, 10.0, 1.6, false)?;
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

        let mut mini_gray = Mat::default();
        imgproc::cvt_color(
            &mini_bgr,
            &mut mini_gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        // 将 156x156 预清洗小地图缩放到 260x260（匹配 2048 底图尺度，同时保留圆形 mask 过滤玩家箭头和边框）。
        const SIFT_QUERY_SIZE: i32 = 260;
        let mut query_gray = Mat::default();
        let mut query_mask = Mat::default();
        imgproc::resize(
            &mini_gray,
            &mut query_gray,
            Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
            0.0,
            0.0,
            INTER_CUBIC,
        )?;
        imgproc::resize(
            &mask,
            &mut query_mask,
            Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
            0.0,
            0.0,
            INTER_NEAREST,
        )?;

        let mut query_kps = Vector::<KeyPoint>::new();
        let mut query_desc = Mat::default();
        self.sift.detect_and_compute(
            &query_gray,
            &query_mask,
            &mut query_kps,
            &mut query_desc,
            false,
        )?;
        if query_kps.is_empty() || query_desc.empty() {
            return Ok(None);
        }

        let order: Vec<usize> = match (prev_game_pos, self.prev_layer_idx) {
            (Some(_), Some(prev_idx)) if prev_idx < self.layers.len() => std::iter::once(prev_idx)
                .chain((0..self.layers.len()).filter(|&i| i != prev_idx))
                .collect(),
            _ => (0..self.layers.len()).collect(),
        };

        let hint_img = prev_game_pos.map(|(gx, gy)| self.coord.game_to_image(gx, gy));
        for layer_idx in order {
            let matched = if let Some((img_x, img_y)) = hint_img {
                let (pts, desc) = self.layers[layer_idx].block_for_image_pos(img_x, img_y)?;
                if desc.empty() {
                    None
                } else {
                    let mut knn = Vector::<Vector<DMatch>>::new();
                    self.bf_matcher
                        .knn_train_match_def(&query_desc, desc, &mut knn, 2)?;
                    solve_minimap_sift_homography(
                        &query_kps,
                        pts,
                        &knn,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                    )?
                }
            } else {
                let mut knn = Vector::<Vector<DMatch>>::new();
                {
                    let flann = self.layers[layer_idx].ensure_global_flann()?;
                    flann.knn_match_def(&query_desc, &mut knn, 2)?;
                }
                let pts = &self.layers[layer_idx].train_pts;
                solve_minimap_sift_homography(
                    &query_kps,
                    pts,
                    &knn,
                    SIFT_QUERY_SIZE as f32,
                    self.coord,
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
) -> Result<Option<(f32, f32, f64)>, CvError> {
    let mut src_pts = Vector::<Point2f>::new();
    let mut dst_pts = Vector::<Point2f>::new();
    for pair in knn_matches.iter() {
        if pair.len() == 2 {
            let m0 = pair.get(0)?;
            let m1 = pair.get(1)?;
            if m0.distance < 0.75 * m1.distance {
                src_pts.push(query_kps.get(m0.query_idx as usize)?.pt());
                dst_pts.push(train_pts[m0.train_idx as usize]);
            }
        }
    }
    let good_count = src_pts.len();
    if good_count < 7 {
        return Ok(None);
    }

    let mut mask = Mat::default();
    let h_mat = find_homography(&src_pts, &dst_pts, RANSAC, 3.0, &mut mask, 2000, 0.995)?;
    if h_mat.empty() {
        return Ok(None);
    }
    let inliers = mask
        .data_bytes()
        .map(|b| b.iter().filter(|&&v| v != 0).count())
        .unwrap_or(0);
    if inliers < 4 {
        return Ok(None);
    }

    let mut pts_in = Vector::<Point2f>::new();
    pts_in.push(Point2f::new(0.0, 0.0));
    pts_in.push(Point2f::new(query_size / 2.0, query_size / 2.0));
    pts_in.push(Point2f::new(query_size, query_size));
    let mut pts_out = Vector::<Point2f>::new();
    core::perspective_transform(&pts_in, &mut pts_out, &h_mat)?;

    let (tl_x, tl_y) = coord.image_to_game(pts_out.get(0)?.x, pts_out.get(0)?.y);
    let (center_x, center_y) = coord.image_to_game(pts_out.get(1)?.x, pts_out.get(1)?.y);
    let (br_x, br_y) = coord.image_to_game(pts_out.get(2)?.x, pts_out.get(2)?.y);
    if !center_x.is_finite() || !center_y.is_finite() {
        return Ok(None);
    }
    let span_x = (tl_x - br_x).abs();
    let span_y = (tl_y - br_y).abs();
    if !(40.0..=800.0).contains(&span_x)
        || !(40.0..=800.0).contains(&span_y)
        || (span_x / span_y - 1.0).abs() > 0.45
    {
        return Ok(None);
    }

    let ratio_conf = (inliers as f64) / (good_count as f64);
    let count_bonus = ((inliers.saturating_sub(4)) as f64 / 20.0).min(1.0);
    let confidence = (0.74 + 0.15 * count_bonus + 0.10 * ratio_conf).clamp(0.74, 0.99);
    Ok(Some((center_x, center_y, confidence)))
}
