use std::fs;
use std::path::{Path, PathBuf};

use opencv::geometry::{RANSAC, find_homography};
use opencv::core::{self, DMatch, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{BFMatcher, Feature2DTrait, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_CUBIC, INTER_NEAREST};
use opencv::prelude::{
    DescriptorMatcherTrait, DescriptorMatcherTraitConst, KeyPointTraitConst, MatTraitConstManual,
};

use crate::CvError;
use crate::orientation::MiniMapPreprocessor;
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::bigmap::BigMapRectMatch;
use super::coord::{SceneMapKind, SubMapSpec, TeyvatCoordTransform};
use super::minimap::{MiniMapSiftLayer, solve_minimap_sift_homography};
use super::{load_descriptors_png_u8, load_keypoint_points_bin};

/// 非提瓦特子地图统一 SIFT 定位器（同时支持大地图与小地图，覆盖渊下宫/层岩/旧日之海/远古圣山/空之神殿/霜月）。
///
/// 加载策略：
/// 1. 若目录存在 `{MapName}_{floor}_1024_SIFT.kp.bin` + `.mat.png`（如 `MoonCanon`），直接加载预提取特征；
/// 2. 否则扫描 `{MapName}_{floor}_1024.png` / `.webp`，按需提取 SIFT 特征并在会话内常驻缓存。
pub struct SubMapSiftMatcher {
    kind: SceneMapKind,
    spec: SubMapSpec,
    map_dir: PathBuf,
    coord: TeyvatCoordTransform,
    layers: Vec<MiniMapSiftLayer>,
    prev_layer_idx: Option<usize>,
    preprocessor: MiniMapPreprocessor,
    sift: opencv::core::Ptr<SIFT>,
    bf_matcher: opencv::core::Ptr<BFMatcher>,
}

impl SubMapSiftMatcher {
    pub fn new(
        kind: SceneMapKind,
        map_dir: impl AsRef<Path>,
    ) -> Result<Self, CvError> {
        let spec = kind.submap_spec().ok_or_else(|| {
            CvError::InvalidImage("SubMapSiftMatcher 仅用于非提瓦特子地图".to_string())
        })?;
        let sift = SIFT::create(0, 3, 0.04, 10.0, 1.6, false)?;
        let bf_matcher = BFMatcher::create(core::NORM_L2, false)?;
        Ok(Self {
            kind,
            spec,
            map_dir: map_dir.as_ref().to_path_buf(),
            coord: kind.coord_transform(),
            layers: Vec::new(),
            prev_layer_idx: None,
            preprocessor: MiniMapPreprocessor::new()?,
            sift,
            bf_matcher,
        })
    }

    pub fn kind(&self) -> SceneMapKind {
        self.kind
    }

    pub fn coord_transform(&self) -> TeyvatCoordTransform {
        self.coord
    }

    pub fn is_loaded(&self) -> bool {
        !self.layers.is_empty()
    }

    pub fn loaded_layer_count(&self) -> usize {
        self.layers.len()
    }

    /// Counts reference SIFT keypoints inside the projected 1080p viewport across loaded submap layers.
    pub fn count_viewport_keypoints(
        &self,
        center_x: f32,
        center_y: f32,
        zoom: f32,
        map_scale_factor: f32,
    ) -> usize {
        if !center_x.is_finite()
            || !center_y.is_finite()
            || !zoom.is_finite()
            || !map_scale_factor.is_finite()
            || zoom <= 0.0
            || map_scale_factor <= 0.0
        {
            return 0;
        }
        let (cx, cy) = self.coord.game_to_image(center_x, center_y);
        let half_w = (960.0 * zoom / map_scale_factor) * self.coord.block_scale_to_1024;
        let half_h = (540.0 * zoom / map_scale_factor) * self.coord.block_scale_to_1024;
        let min_x = cx - half_w;
        let max_x = cx + half_w;
        let min_y = cy - half_h;
        let max_y = cy + half_h;
        self.layers
            .first()
            .map(|layer| {
                layer
                    .train_pts
                    .iter()
                    .filter(|pt| pt.x >= min_x && pt.x <= max_x && pt.y >= min_y && pt.y <= max_y)
                    .count()
            })
            .unwrap_or(0)
    }

    pub fn ensure_loaded(&mut self) -> Result<(), CvError> {
        if !self.layers.is_empty() {
            return Ok(());
        }
        let prefix = format!("{}_", self.kind.as_str());
        let mut precomputed: Vec<(i32, PathBuf, PathBuf)> = Vec::new();
        let mut raw_images: Vec<(i32, PathBuf)> = Vec::new();

        for entry in fs::read_dir(&self.map_dir)? {
            let entry = entry?;
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !name.starts_with(&prefix) {
                continue;
            }
            if let Some(middle) = name
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix("_1024_SIFT.kp.bin"))
                && let Ok(floor) = middle.parse::<i32>()
            {
                let mat_path = self
                    .map_dir
                    .join(format!("{prefix}{floor}_1024_SIFT.mat.png"));
                if mat_path.is_file() {
                    precomputed.push((floor, path, mat_path));
                }
                continue;
            }
            let floor_str = name
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix("_1024.png").or_else(|| s.strip_suffix("_1024.webp")));
            if let Some(middle) = floor_str
                && let Ok(floor) = middle.parse::<i32>()
            {
                raw_images.push((floor, path));
            }
        }

        let mut loaded_floors = std::collections::HashSet::new();
        let mut layers = Vec::new();

        precomputed.sort_by(|a, b| b.0.cmp(&a.0));
        for (floor, kp_path, mat_path) in precomputed {
            let pts = load_keypoint_points_bin(&kp_path)?;
            let desc = load_descriptors_png_u8(&mat_path)?;
            if pts.len() == desc.rows() as usize && !pts.is_empty() {
                loaded_floors.insert(floor);
                layers.push(MiniMapSiftLayer::from_features(
                    floor,
                    pts,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?);
            }
        }

        raw_images.sort_by(|a, b| b.0.cmp(&a.0));
        for (floor, img_path) in raw_images {
            if loaded_floors.contains(&floor) {
                continue;
            }
            let path_str = img_path.to_string_lossy();
            let img = imread(&*path_str, IMREAD_GRAYSCALE)?;
            if img.empty() {
                continue;
            }
            let mut kps = Vector::<KeyPoint>::new();
            let mut desc = Mat::default();
            self.sift
                .detect_and_compute(&img, &core::no_array(), &mut kps, &mut desc, false)?;
            if kps.is_empty() || desc.empty() {
                continue;
            }
            let mut pts = Vec::with_capacity(kps.len());
            for kp in kps.iter() {
                pts.push(kp.pt());
            }
            if pts.len() == desc.rows() as usize {
                loaded_floors.insert(floor);
                layers.push(MiniMapSiftLayer::from_features(
                    floor,
                    pts,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?);
            }
        }

        if layers.is_empty() {
            return Err(CvError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "未找到子地图 {} 的 1024 地图资源或 SIFT 特征: {}",
                    self.kind.as_str(),
                    self.map_dir.display()
                ),
            )));
        }

        // 地表 0 层优先，其次 -1, -2...
        layers.sort_by(|a, b| b.floor.cmp(&a.floor));
        self.layers = layers;
        Ok(())
    }

    pub fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        self.ensure_loaded()?;
        let frame_width = frame_bgr_or_gray.cols().max(1) as u32;
        let frame_height = frame_bgr_or_gray.rows().max(1) as u32;

        let mut gray = Mat::default();
        if frame_bgr_or_gray.channels() == 3 {
            imgproc::cvt_color(
                frame_bgr_or_gray,
                &mut gray,
                imgproc::COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
        } else {
            gray = frame_bgr_or_gray.try_clone()?;
        }

        // 1024 级子地图使用 0.5x 缩放（相对 1080p）提取特征，兼顾速度与精度。
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.5
        } else {
            0.5
        };
        let mut resized = Mat::default();
        imgproc::resize(
            &gray,
            &mut resized,
            Size::new(0, 0),
            resize_scale,
            resize_scale,
            INTER_AREA,
        )?;
        let res_w = resized.cols();
        let res_h = resized.rows();

        let mut query_kps = Vector::<KeyPoint>::new();
        let mut query_desc = Mat::default();
        self.sift.detect_and_compute(
            &resized,
            &core::no_array(),
            &mut query_kps,
            &mut query_desc,
            false,
        )?;
        let kp_count = query_kps.len();
        if kp_count == 0 || query_desc.empty() {
            return Err(CvError::MatchFailed(format!(
                "子地图 {} 大地图未提取到 SIFT 特征点 (src={frame_width}x{frame_height})",
                self.kind.as_str()
            )));
        }

        let mut best_match: Option<BigMapRectMatch> = None;
        let mut last_err = None;
        for layer_idx in 0..self.layers.len() {
            let mut knn_matches = Vector::<Vector<DMatch>>::new();
            {
                let flann = self.layers[layer_idx].ensure_global_flann()?;
                flann.knn_match_def(&query_desc, &mut knn_matches, 2)?;
            }
            let train_pts = &self.layers[layer_idx].train_pts;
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
                last_err = Some(format!("有效 SIFT 匹配点不足 ({good_count} < 7)"));
                continue;
            }
            let mut mask = Mat::default();
            let h_mat = find_homography(&src_pts, &dst_pts, RANSAC, 3.0, &mut mask, 2000, 0.995)?;
            if h_mat.empty() {
                last_err = Some("RANSAC 单应矩阵计算失败".to_string());
                continue;
            }
            let inliers = mask
                .data_bytes()
                .map(|b| b.iter().filter(|&&v| v != 0).count())
                .unwrap_or(0);
            if inliers < 4 {
                last_err = Some(format!("RANSAC 内点数过少 ({inliers} < 4)"));
                continue;
            }

            let mut pts_in = Vector::<Point2f>::new();
            pts_in.push(Point2f::new(0.0, 0.0));
            pts_in.push(Point2f::new(res_w as f32 / 2.0, res_h as f32 / 2.0));
            pts_in.push(Point2f::new(res_w as f32, res_h as f32));
            let mut pts_out = Vector::<Point2f>::new();
            core::perspective_transform(&pts_in, &mut pts_out, &h_mat)?;

            let (game_tl_x, game_tl_y) = self.coord.image_to_game(pts_out.get(0)?.x, pts_out.get(0)?.y);
            let (game_center_x, game_center_y) =
                self.coord.image_to_game(pts_out.get(1)?.x, pts_out.get(1)?.y);
            let (game_br_x, game_br_y) = self.coord.image_to_game(pts_out.get(2)?.x, pts_out.get(2)?.y);
            if !game_center_x.is_finite()
                || !game_center_y.is_finite()
                || !game_tl_x.is_finite()
                || !game_tl_y.is_finite()
                || !game_br_x.is_finite()
                || !game_br_y.is_finite()
            {
                last_err = Some("单应变换坐标无效".to_string());
                continue;
            }

            let span_x = game_tl_x - game_br_x;
            let span_y = game_tl_y - game_br_y;
            if span_x <= 80.0 || span_y <= 50.0 || span_x > 30000.0 || span_y > 20000.0 {
                last_err = Some(format!("单应视口跨度异常 ({span_x:.1}, {span_y:.1})"));
                continue;
            }
            let screen_aspect = frame_width as f32 / frame_height as f32;
            let map_aspect = span_x / span_y;
            if (map_aspect / screen_aspect - 1.0).abs() > 0.35 {
                last_err = Some(format!("单应纵横比失真 ({map_aspect:.2} vs {screen_aspect:.2})"));
                continue;
            }

            let candidate = BigMapRectMatch {
                game_center_x,
                game_center_y,
                game_tl_x,
                game_tl_y,
                game_br_x,
                game_br_y,
                frame_width,
                frame_height,
                inliers,
                query_kps: kp_count,
                good_matches: good_count,
            };
            if best_match
                .as_ref()
                .is_none_or(|prev| candidate.inliers > prev.inliers)
            {
                best_match = Some(candidate);
            }
            if candidate.inliers >= 20 {
                break;
            }
        }

        best_match.ok_or_else(|| {
            CvError::MatchFailed(format!(
                "子地图 {} 大地图匹配失败: {}",
                self.kind.as_str(),
                last_err.unwrap_or_else(|| "无匹配层".to_string())
            ))
        })
    }

    pub fn locate_minimap(
        &mut self,
        minimap_bgr: &Mat,
        prev_world: Option<(f32, f32)>,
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
        const SIFT_QUERY_SIZE: i32 = 260;
        let mut query_img = Mat::default();
        imgproc::resize(
            &mini_gray,
            &mut query_img,
            Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
            0.0,
            0.0,
            INTER_CUBIC,
        )?;
        let mut query_mask = Mat::default();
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
        self.sift
            .detect_and_compute(&query_img, &query_mask, &mut query_kps, &mut query_desc, false)?;
        if query_kps.len() < 7 || query_desc.empty() {
            return Ok(None);
        }

        let mut order: Vec<usize> = (0..self.layers.len()).collect();
        if let Some(prev_idx) = self.prev_layer_idx
            && let Some(pos) = order.iter().position(|&i| i == prev_idx)
        {
            order.swap(0, pos);
        }

        for layer_idx in order {
            let matched = if let Some((px, py)) = prev_world {
                let (img_x, img_y) = self.coord.game_to_image(px, py);
                let (pts, desc) = self.layers[layer_idx].block_for_image_pos(img_x, img_y)?;
                if pts.len() >= 7 && !desc.empty() {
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
                } else {
                    None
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
