use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use opencv::calib3d::{RANSAC, find_homography};
use opencv::core::{self, CV_32FC1, DMatch, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{BFMatcher, Feature2DTrait, FlannBasedMatcher, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_CUBIC, INTER_NEAREST};
use opencv::prelude::{
    DescriptorMatcherTrait, DescriptorMatcherTraitConst, KeyPointTraitConst, MatTraitConstManual,
};

use crate::CvError;
use crate::orientation::MiniMapPreprocessor;
use crate::teyvat_minimap::MiniMapMatchOutput;

/// Teyvat map layout defaults (`BetterGenshinImpact/GameTask/Common/Map/Maps/TeyvatMap.cs`).
/// Note: 15-row (`3840px`) 256-level assets use `TEYVAT_MAP_UP_ROWS_15 = 7`;
/// newer 19-row (`4864px`) Snezhnaya assets use `TEYVAT_MAP_UP_ROWS_19 = 11`.
pub const TEYVAT_MAP_ROWS: i32 = 19;
pub const TEYVAT_MAP_COLS: i32 = 22;
pub const TEYVAT_MAP_UP_ROWS_15: i32 = 7;
pub const TEYVAT_MAP_UP_ROWS_19: i32 = 11;
pub const TEYVAT_MAP_LEFT_COLS: i32 = 15;
pub const TEYVAT_BLOCK_WIDTH_2048: i32 = 2048;
pub const BIGMAP_256_SCALE_TO_2048: f32 = 8.0;

#[derive(Debug, Clone, Copy)]
pub struct TeyvatCoordTransform {
    pub origin_x: f32,
    pub origin_y: f32,
    pub block_scale_to_1024: f32,
}

impl Default for TeyvatCoordTransform {
    fn default() -> Self {
        Self::for_up_rows(TEYVAT_MAP_UP_ROWS_19)
    }
}

impl TeyvatCoordTransform {
    pub fn for_up_rows(up_rows: i32) -> Self {
        Self {
            origin_x: ((TEYVAT_MAP_LEFT_COLS + 1) * TEYVAT_BLOCK_WIDTH_2048) as f32,
            origin_y: ((up_rows + 1) * TEYVAT_BLOCK_WIDTH_2048) as f32,
            block_scale_to_1024: (TEYVAT_BLOCK_WIDTH_2048 as f32) / 1024.0,
        }
    }

    pub fn image_to_game(&self, img_x: f32, img_y: f32) -> (f32, f32) {
        (
            (self.origin_x - img_x) / self.block_scale_to_1024,
            (self.origin_y - img_y) / self.block_scale_to_1024,
        )
    }

    pub fn game_to_image(&self, game_x: f32, game_y: f32) -> (f32, f32) {
        (
            self.origin_x - game_x * self.block_scale_to_1024,
            self.origin_y - game_y * self.block_scale_to_1024,
        )
    }
}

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

pub fn load_descriptors_png(mat_path: impl AsRef<Path>) -> Result<Mat, CvError> {
    let path_str = mat_path.as_ref().to_string_lossy();
    let img = imread(&*path_str, IMREAD_GRAYSCALE)?;
    if img.empty() {
        return Err(CvError::InvalidImage(format!(
            "无法加载 SIFT 描述符图像: {path_str}"
        )));
    }
    let mut f32_mat = Mat::default();
    img.convert_to(&mut f32_mat, CV_32FC1, 1.0, 0.0)?;
    Ok(f32_mat)
}

fn detect_png_dimensions(path: &Path) -> Option<(u32, u32)> {
    let bytes = fs::read(path).ok()?;
    if bytes.len() < 24 || &bytes[0..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    Some((w, h))
}

fn infer_teyvat_coord_transform(map_dir: &Path, train_pts: &[Point2f]) -> TeyvatCoordTransform {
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

pub struct BigMapSiftMatcher {
    sift: opencv::core::Ptr<SIFT>,
    matcher: opencv::core::Ptr<FlannBasedMatcher>,
    train_pts: Vec<Point2f>,
    train_desc: Mat,
    coord: TeyvatCoordTransform,
}

impl BigMapSiftMatcher {
    pub fn load_teyvat_256(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        let dir = map_dir.as_ref();
        let kp_path = dir.join("Teyvat_0_256_SIFT.kp.bin");
        let desc_path = dir.join("Teyvat_0_256_SIFT.mat.png");
        let train_pts = load_keypoint_points_bin(kp_path)?;
        let train_desc = load_descriptors_png(desc_path)?;
        let coord = infer_teyvat_coord_transform(dir, &train_pts);

        let sift = SIFT::create(0, 3, 0.04, 10.0, 1.6, false)?;
        let matcher = FlannBasedMatcher::create()?;

        Ok(Self {
            sift,
            matcher,
            train_pts,
            train_desc,
            coord,
        })
    }

    pub fn keypoint_count(&self) -> usize {
        self.train_pts.len()
    }

    pub fn coord_transform(&self) -> TeyvatCoordTransform {
        self.coord
    }

    /// Big-map SIFT match with projected viewport bounds in Genshin world coordinates.
    pub fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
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

        // Mirrors C# CaptureContent.DeriveTo1080P() + TeyvatMap.GetBigMapPosition (1/4 for 256-level SIFT map)
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.25
        } else {
            0.25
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
                "大地图未提取到 SIFT 特征点 (src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let mut knn_matches = Vector::<Vector<DMatch>>::new();
        self.matcher
            .knn_train_match_def(&query_desc, &self.train_desc, &mut knn_matches, 2)?;

        let mut src_pts = Vector::<Point2f>::new();
        let mut dst_pts = Vector::<Point2f>::new();
        for pair in knn_matches {
            if pair.len() == 2 {
                let m0 = pair.get(0)?;
                let m1 = pair.get(1)?;
                if m0.distance < 0.75 * m1.distance {
                    src_pts.push(query_kps.get(m0.query_idx as usize)?.pt());
                    dst_pts.push(self.train_pts[m0.train_idx as usize]);
                }
            }
        }

        let good_count = src_pts.len();
        if good_count < 7 {
            return Err(CvError::MatchFailed(format!(
                "有效 SIFT 匹配点不足 ({good_count} < 7, query_kps={kp_count}, src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let mut mask = Mat::default();
        let h_mat = find_homography(&src_pts, &dst_pts, &mut mask, RANSAC, 3.0)?;
        if h_mat.empty() {
            return Err(CvError::MatchFailed(format!(
                "RANSAC 单应矩阵计算失败 (good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})"
            )));
        }

        let mut inliers = 0usize;
        if let Ok(mask_bytes) = mask.data_bytes() {
            inliers = mask_bytes.iter().filter(|&&b| b != 0).count();
        }
        if inliers < 4 {
            return Err(CvError::MatchFailed(format!(
                "RANSAC 内点数过少 ({inliers} < 4, good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})"
            )));
        }

        let mut pts_in = Vector::<Point2f>::new();
        pts_in.push(Point2f::new(0.0, 0.0));
        pts_in.push(Point2f::new(res_w as f32 / 2.0, res_h as f32 / 2.0));
        pts_in.push(Point2f::new(res_w as f32, res_h as f32));
        let mut pts_out = Vector::<Point2f>::new();
        core::perspective_transform(&pts_in, &mut pts_out, &h_mat)?;

        let to_game = |p256: Point2f| -> (f32, f32) {
            self.coord.image_to_game(
                p256.x * BIGMAP_256_SCALE_TO_2048,
                p256.y * BIGMAP_256_SCALE_TO_2048,
            )
        };
        let (game_tl_x, game_tl_y) = to_game(pts_out.get(0)?);
        let (game_center_x, game_center_y) = to_game(pts_out.get(1)?);
        let (game_br_x, game_br_y) = to_game(pts_out.get(2)?);

        if !game_center_x.is_finite()
            || !game_center_y.is_finite()
            || !game_tl_x.is_finite()
            || !game_tl_y.is_finite()
            || !game_br_x.is_finite()
            || !game_br_y.is_finite()
        {
            return Err(CvError::MatchFailed(format!(
                "单应变换坐标无效 ({game_center_x}, {game_center_y}), inliers={inliers}"
            )));
        }

        let span_x = game_tl_x - game_br_x;
        let span_y = game_tl_y - game_br_y;
        if span_x <= 100.0 || span_y <= 60.0 || span_x > 30000.0 || span_y > 20000.0 {
            return Err(CvError::MatchFailed(format!(
                "单应视口跨度异常 (span=({span_x:.1}, {span_y:.1}), inliers={inliers})"
            )));
        }

        let screen_aspect = frame_width as f32 / frame_height as f32;
        let map_aspect = span_x / span_y;
        if (map_aspect / screen_aspect - 1.0).abs() > 0.35 {
            return Err(CvError::MatchFailed(format!(
                "单应纵横比失真 (map={map_aspect:.2} vs screen={screen_aspect:.2}, inliers={inliers})"
            )));
        }

        Ok(BigMapRectMatch {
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
        })
    }

    /// Locates big-map screenshot (grayscale or BGR) and returns `(game_x, game_y)` plus `inliers`.
    pub fn locate_big_map(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<(f32, f32, usize), CvError> {
        let m = self.locate_big_map_rect(frame_bgr_or_gray)?;
        Ok((m.game_center_x, m.game_center_y, m.inliers))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigMapRectMatch {
    pub game_center_x: f32,
    pub game_center_y: f32,
    pub game_tl_x: f32,
    pub game_tl_y: f32,
    pub game_br_x: f32,
    pub game_br_y: f32,
    pub frame_width: u32,
    pub frame_height: u32,
    pub inliers: usize,
    pub query_kps: usize,
    pub good_matches: usize,
}

struct CachedMergedSiftBlock {
    center_row: i32,
    center_col: i32,
    pts: Vec<Point2f>,
    desc: Mat,
}

struct MiniMapSiftLayer {
    floor: i32,
    train_pts: Vec<Point2f>,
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
    fn build(
        floor: i32,
        kp_path: &Path,
        desc_path: &Path,
        map_rows: i32,
        map_cols: i32,
    ) -> Result<Self, CvError> {
        let train_pts = load_keypoint_points_bin(kp_path)?;
        let train_desc = load_descriptors_png(desc_path)?;
        if train_pts.len() != train_desc.rows() as usize {
            return Err(CvError::InvalidImage(format!(
                "SIFT 特征点数量与描述子行数不一致: pts={}, desc_rows={}",
                train_pts.len(),
                train_desc.rows()
            )));
        }
        let split_rows = (map_rows * 2).max(1);
        let split_cols = (map_cols * 2).max(1);
        let map_w = map_cols * TEYVAT_BLOCK_WIDTH_2048;
        let map_h = map_rows * TEYVAT_BLOCK_WIDTH_2048;
        let cell_width = (map_w / split_cols).max(1);
        let cell_height = (map_h / split_rows).max(1);
        let mut cells = vec![Vec::<u32>::new(); (split_rows * split_cols) as usize];
        for (idx, pt) in train_pts.iter().enumerate() {
            let r = ((pt.y / cell_height as f32) as i32).clamp(0, split_rows - 1);
            let c = ((pt.x / cell_width as f32) as i32).clamp(0, split_cols - 1);
            cells[(r * split_cols + c) as usize].push(idx as u32);
        }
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

    fn block_for_image_pos(&mut self, img_x: f32, img_y: f32) -> Result<(&[Point2f], &Mat), CvError> {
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
            let mut buf = Vec::with_capacity(total * dim);
            let src_slice = self.train_desc.data_typed::<f32>()?;
            for r in r0..=r1 {
                for c in c0..=c1 {
                    for &idx in &self.cells[(r * self.split_cols + c) as usize] {
                        let i = idx as usize;
                        pts.push(self.train_pts[i]);
                        let row_start = i * dim;
                        buf.extend_from_slice(&src_slice[row_start..row_start + dim]);
                    }
                }
            }
            let desc = if total == 0 {
                Mat::default()
            } else {
                Mat::from_slice(&buf)?.reshape(1, total as i32)?.try_clone()?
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

    fn ensure_global_flann(&mut self) -> Result<&mut opencv::core::Ptr<FlannBasedMatcher>, CvError> {
        if self.global_flann.is_none() {
            let mut flann = FlannBasedMatcher::create()?;
            let mut train_vec = Vector::<Mat>::new();
            train_vec.push(self.train_desc.try_clone()?);
            flann.add(&train_vec)?;
            flann.train()?;
            self.global_flann = Some(flann);
        }
        Ok(self.global_flann.as_mut().unwrap())
    }
}

/// 2048 分块 SIFT 小地图定位器（对齐 C# `TeyvatMap` / `SceneBaseMap`，用于至冬及 `map_match_method == "SIFT"` 路线）。
pub struct MiniMapSiftLocalizer {
    map_dir: PathBuf,
    idle_ttl: Duration,
    last_used: Option<Instant>,
    coord: TeyvatCoordTransform,
    map_rows: i32,
    layers: Vec<MiniMapSiftLayer>,
    prev_layer_idx: Option<usize>,
    preprocessor: MiniMapPreprocessor,
    sift: opencv::core::Ptr<SIFT>,
    bf_matcher: opencv::core::Ptr<BFMatcher>,
}

impl MiniMapSiftLocalizer {
    pub fn new(map_dir: impl AsRef<Path>, idle_ttl: Duration) -> Result<Self, CvError> {
        let sift = SIFT::create(0, 3, 0.04, 10.0, 1.6, false)?;
        let bf_matcher = BFMatcher::create(core::NORM_L2, false)?;
        Ok(Self {
            map_dir: map_dir.as_ref().to_path_buf(),
            idle_ttl,
            last_used: None,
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

    pub fn unload_if_idle(&mut self) -> bool {
        if !self.is_loaded() {
            return false;
        }
        let idle = self
            .last_used
            .is_some_and(|t| t.elapsed() >= self.idle_ttl);
        if idle {
            self.layers.clear();
            self.prev_layer_idx = None;
            self.last_used = None;
            return true;
        }
        false
    }

    pub fn ensure_loaded(&mut self) -> Result<(), CvError> {
        self.last_used = Some(Instant::now());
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
        self.last_used = Some(Instant::now());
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

fn solve_minimap_sift_homography(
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
    let h_mat = find_homography(&src_pts, &dst_pts, &mut mask, RANSAC, 3.0)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::prelude::MatExprTraitConst;

    #[test]
    fn loads_real_teyvat_256_sift_features_if_present() {
        let owned_dir = crate::assets::teyvat_map_dir_override()
            .or_else(crate::assets::nuget_teyvat_map_dir)
            .unwrap_or_else(|| {
                Path::new(r"d:\bgiprro\bgi_publish_new\Assets\Map\Teyvat").to_path_buf()
            });
        let dir = owned_dir.as_path();
        if !dir.join("Teyvat_0_256_SIFT.kp.bin").exists() {
            return;
        }
        let mut matcher = BigMapSiftMatcher::load_teyvat_256(dir).unwrap();
        assert!(matcher.keypoint_count() > 1000);
        assert_eq!(matcher.train_desc.rows() as usize, matcher.keypoint_count());
        assert_eq!(matcher.train_desc.cols(), 128);

        // Self-localization regression test against Mondstadt region of Teyvat_0_256.png.
        // Verifies SIFT matching and UpRows origin alignment. NuGet BetterGI.Assets.Map 1.0.28
        // uses a 19-row 5632x4864 Teyvat_0_256.png (UpRows=11); older bgi_publish_new used
        // 15-row 5632x3840 (UpRows=7). Choose a crop that exists in both maps' SIFT kp.bin.
        let map_256_path = dir.join("Teyvat_0_256.png");
        if map_256_path.exists() {
            let full_256 = imread(&*map_256_path.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
            let (crop_rect, expected_x, expected_y) = if full_256.rows() >= 4864 {
                // NuGet 1.0.28 / 19-row Teyvat: kp.bin has a dense Mondstadt cluster here.
                // image_to_game(2519.6877*8, 656.6989*8) with origin=(32768,24576), scale=2.
                (core::Rect::new(2309, 526, 420, 260), 6305.0, 9661.0)
            } else {
                // Older 15-row Teyvat: verify not +4096 off.
                (core::Rect::new(4105, 1348, 420, 260), -876.0, 2278.0)
            };
            let crop = Mat::roi(&full_256, crop_rect).unwrap().clone_pointee();
            // Upscale 4x to mimic 1080p game screenshot before locate_big_map's 0.25x resize
            let mut upscaled = Mat::default();
            imgproc::resize(
                &crop,
                &mut upscaled,
                Size::new(1680, 1040),
                0.0,
                0.0,
                imgproc::INTER_LINEAR,
            )
            .unwrap();

            let (gx, gy, inliers) = matcher.locate_big_map(&upscaled).unwrap();
            assert!(inliers >= 20, "expected >=20 RANSAC inliers, got {inliers}");
            assert!(
                (gx - expected_x).abs() < 4.0 && (gy - expected_y).abs() < 4.0,
                "expected ({expected_x}, {expected_y}), got ({gx}, {gy})"
            );
        }
    }

    #[test]
    fn loads_real_teyvat_2048_minimap_sift_and_blocks() {
        let owned_dir = crate::assets::teyvat_map_dir_override()
            .or_else(crate::assets::nuget_teyvat_map_dir)
            .unwrap_or_else(|| {
                Path::new(r"d:\bgiprro\bettergi-rs\assets\Map\Teyvat").to_path_buf()
            });
        let dir = owned_dir.as_path();
        if !dir.join("Teyvat_0_2048_SIFT.kp.bin").exists() {
            return;
        }
        let started = Instant::now();
        let mut localizer = MiniMapSiftLocalizer::new(dir, Duration::from_secs(60)).unwrap();
        localizer.ensure_loaded().unwrap();
        let load_ms = started.elapsed().as_millis();
        let layer_count = localizer.loaded_layer_count();
        assert!(layer_count >= 1);

        // 验证至冬目标坐标 (6940.2, 8730.3) 附近在 2048 分块特征库中具备足够特征点。
        let (img_x, img_y) = localizer.coord.game_to_image(6940.2, 8730.3);
        let (pts, desc) = localizer.layers[0].block_for_image_pos(img_x, img_y).unwrap();
        eprintln!(
            "[2048 SIFT] loaded {} layers in {}ms, block around Snezhnaya (6940.2, 8730.3) has {} kps, desc={}x{}",
            layer_count,
            load_ms,
            pts.len(),
            desc.rows(),
            desc.cols(),
        );
        assert!(pts.len() > 100, "expected SIFT keypoints near Snezhnaya, got {}", pts.len());
        assert_eq!(pts.len(), desc.rows() as usize);

        let mapback1 = dir.join("MapBack_1_gray.webp");
        if mapback1.is_file() {
            let full_gray = imread(&*mapback1.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
            let crop_x = 2000.min((full_gray.cols() - 300).max(0));
            let crop_y = 3000.min((full_gray.rows() - 300).max(0));
            let scale_x = full_gray.cols() as f32 / 1024.0;
            let world_per_px = 5.0 / scale_x;
            let expected_x = 7168.0 - (crop_x as f32 + 130.0) * world_per_px;
            let expected_y = 6144.0 - (crop_y as f32 + 130.0) * world_per_px;
            let roi = Mat::roi(&full_gray, core::Rect::new(crop_x, crop_y, 260, 260)).unwrap();
            let mut roi_bgr = Mat::default();
            imgproc::cvt_color(
                &roi,
                &mut roi_bgr,
                imgproc::COLOR_GRAY2BGR,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )
            .unwrap();
            let mut mini_156 = Mat::default();
            imgproc::resize(
                &roi_bgr,
                &mut mini_156,
                Size::new(156, 156),
                0.0,
                0.0,
                INTER_AREA,
            )
            .unwrap();
            let mut canvas_212 = Mat::zeros(212, 212, core::CV_8UC3)
                .unwrap()
                .to_mat()
                .unwrap();
            let mut center_roi =
                Mat::roi_mut(&mut canvas_212, core::Rect::new(28, 28, 156, 156)).unwrap();
            mini_156.copy_to(&mut center_roi).unwrap();

            let local_hit = localizer
                .locate(&canvas_212, Some((expected_x + 25.0, expected_y - 25.0)))
                .unwrap()
                .expect("expected local SIFT match on MapBack_1_gray crop");
            assert!(
                (local_hit.game_x - expected_x).abs() < 4.0
                    && (local_hit.game_y - expected_y).abs() < 4.0,
                "local mismatch: expected ({expected_x}, {expected_y}), got ({}, {})",
                local_hit.game_x,
                local_hit.game_y
            );
        }
    }
}
