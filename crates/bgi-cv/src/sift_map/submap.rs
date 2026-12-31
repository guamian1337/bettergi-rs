use std::fs;
use std::path::{Path, PathBuf};

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, CLAHE, INTER_AREA, INTER_CUBIC, INTER_NEAREST};
use opencv::prelude::{CLAHETrait, KeyPointTraitConst};

use crate::CvError;
use crate::math_loc::fast_features::{
    BinaryMatchScratch, FULL_ANGLE_TOL_U8, FeatureMatchPair,
};
use crate::math_loc::similarity::PreparedIciaTemplate;
use crate::math_loc::zncc_kernel::{
    DirectSourceChannels, DirectZnccScratch, PackedZnccTemplate, direct_masked_zncc_window,
};
use crate::math_loc::{
    BigMapMatchSource, BigMapPoseOutput, MiniMapPoseOutput, Similarity2D, wrap_angle_deg_signed,
};
use crate::orientation::{MiniMapPreprocessor, compute_character_orientation};
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::bigmap::{BigMapRectMatch, build_bigmap_ui_mask_480x270};
use super::coord::{SceneMapKind, SubMapSpec, TeyvatCoordTransform};
use super::hivf::angle_deg_to_u8;
use super::minimap::{MiniMapSiftLayer, extract_query_u7_and_angles, solve_minimap_sift_fit};
use super::{
    DenseMapScratch, MapPyramid3, copy_gray_mat_to_tight_vec, extract_fast_features_2level,
    fit_similarity_ransac, fit_translation_scale_ransac, hough_filter_binary_matches,
    load_descriptors_png_u8, load_keypoints_with_angle_bin, refine_pose_icia_on_level,
    rescue_dense_multiscale_on_pyramid, track_dense_pose_on_pyramid, validate_rotated_bigmap_corners,
};

const DARK_SUBMAP_MEAN_THRESH: f64 = 60.0;
const MIN_SUBMAP_STDDEV: f64 = 4.0;
const SUBMAP_SIFT_QUERY_SIZE: i32 = 156;

struct SubMapLayer {
    floor: i32,
    sift_layer: Option<MiniMapSiftLayer>,
    pyramid: Option<MapPyramid3>,
    img_path: Option<PathBuf>,
}

/// 非提瓦特子地图统一定位器（同时支持大地图与小地图，覆盖渊下宫/层岩/旧日之海/远古圣山/空之神殿/霜月）。
///
/// 加载策略：
/// 1. 若目录存在 `{MapName}_{floor}_1024_SIFT.kp.bin` + `.mat.png`（如 `MoonCanon`），直接加载预提取特征；
/// 2. 否则扫描 `{MapName}_{floor}_1024.png` / `.webp`，直接构建 3 级灰度金字塔 + `BinaryFeatureIndex` +
///    `CachedMapZncc`（跳过耗时的运行时全图 OpenCV SIFT 提取；仅基线方法按需懒加载 SIFT）。
pub struct SubMapSiftMatcher {
    kind: SceneMapKind,
    spec: SubMapSpec,
    map_dir: PathBuf,
    coord: TeyvatCoordTransform,
    layers: Vec<SubMapLayer>,
    prev_layer_idx: Option<usize>,
    prev_bigmap_match: Option<(usize, BigMapPoseOutput)>,
    preprocessor: MiniMapPreprocessor,
    sift: opencv::core::Ptr<SIFT>,
    minimap_sift: opencv::core::Ptr<SIFT>,
    clahe: opencv::core::Ptr<CLAHE>,
    ui_mask_480x270: Mat,
    gray_buf: Mat,
    resized_buf: Mat,
    scaled_mask_buf: Mat,
    clahe_buf: Mat,
    query_u8_buf: Vec<u8>,
    clahe_u8_buf: Vec<u8>,
    mask_u8_buf: Vec<u8>,
    bin_scratch: BinaryMatchScratch,
    bin_pairs_buf: Vec<FeatureMatchPair>,
    src_pts_buf: Vec<(f64, f64)>,
    dst_pts_buf: Vec<(f64, f64)>,
    dense_scratch: DenseMapScratch,
    direct_zncc_scratch: DirectZnccScratch,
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
        let minimap_sift = SIFT::create(0, 3, 0.025, 10.0, 1.6, false)?;
        let clahe = imgproc::create_clahe(3.0, Size::new(8, 8))?;
        let ui_mask_480x270 = build_bigmap_ui_mask_480x270()?;
        Ok(Self {
            kind,
            spec,
            map_dir: map_dir.as_ref().to_path_buf(),
            coord: kind.coord_transform(),
            layers: Vec::new(),
            prev_layer_idx: None,
            prev_bigmap_match: None,
            preprocessor: MiniMapPreprocessor::new()?,
            sift,
            minimap_sift,
            clahe,
            ui_mask_480x270,
            gray_buf: Mat::default(),
            resized_buf: Mat::default(),
            scaled_mask_buf: Mat::default(),
            clahe_buf: Mat::default(),
            query_u8_buf: Vec::new(),
            clahe_u8_buf: Vec::new(),
            mask_u8_buf: Vec::new(),
            bin_scratch: BinaryMatchScratch::default(),
            bin_pairs_buf: Vec::new(),
            src_pts_buf: Vec::new(),
            dst_pts_buf: Vec::new(),
            dense_scratch: DenseMapScratch::default(),
            direct_zncc_scratch: DirectZnccScratch::default(),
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

    /// 重置子地图时序追踪状态（大地图关闭、切换区域或匹配异常时调用）。
    pub fn reset_tracking(&mut self) {
        self.prev_bigmap_match = None;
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
            {
                if let Ok(floor) = middle.parse::<i32>() {
                    let mat_path = self
                        .map_dir
                        .join(format!("{prefix}{floor}_1024_SIFT.mat.png"));
                    if mat_path.is_file() {
                        precomputed.push((floor, path, mat_path));
                    } else {
                        tracing::warn!(
                            target: "bgi::vision",
                            kp_path = %path.display(),
                            mat_path = %mat_path.display(),
                            "skipping submap SIFT keypoint file missing descriptor mat.png"
                        );
                    }
                } else {
                    tracing::warn!(
                        target: "bgi::vision",
                        file = %name,
                        "skipping submap SIFT keypoint file with unparseable floor"
                    );
                }
                continue;
            }
            let floor_str = name
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix("_1024.png").or_else(|| s.strip_suffix("_1024.webp")));
            if let Some(middle) = floor_str {
                if let Ok(floor) = middle.parse::<i32>() {
                    raw_images.push((floor, path));
                } else {
                    tracing::warn!(
                        target: "bgi::vision",
                        file = %name,
                        "skipping submap 1024 image with unparseable floor"
                    );
                }
            }
        }

        let mut loaded_floors = std::collections::HashSet::new();
        let mut layers = Vec::new();

        precomputed.sort_by(|a, b| b.0.cmp(&a.0));
        for (floor, kp_path, mat_path) in precomputed {
            let (pts, angles) = load_keypoints_with_angle_bin(&kp_path)?;
            let desc = load_descriptors_png_u8(&mat_path)?;
            if pts.len() == desc.rows() as usize && !pts.is_empty() {
                loaded_floors.insert(floor);
                let sift_layer = MiniMapSiftLayer::from_features(
                    floor,
                    pts,
                    angles,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?;
                layers.push(SubMapLayer {
                    floor,
                    sift_layer: Some(sift_layer),
                    pyramid: None,
                    img_path: None,
                });
            } else {
                tracing::warn!(
                    target: "bgi::vision",
                    kind = self.kind.as_str(),
                    floor,
                    pts = pts.len(),
                    desc_rows = desc.rows(),
                    kp_path = %kp_path.display(),
                    mat_path = %mat_path.display(),
                    "skipping precomputed submap SIFT layer due to empty or mismatched features"
                );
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
                tracing::warn!(
                    target: "bgi::vision",
                    kind = self.kind.as_str(),
                    floor,
                    path = %img_path.display(),
                    "skipping empty submap 1024 image"
                );
                continue;
            }
            let mut l0_buf = Vec::new();
            let (w, h) = copy_gray_mat_to_tight_vec(&img, &mut l0_buf)?;
            let pyramid = MapPyramid3::build_from_gray_u8(&l0_buf, w, h, 11, 25_000)?;
            loaded_floors.insert(floor);
            layers.push(SubMapLayer {
                floor,
                sift_layer: None,
                pyramid: Some(pyramid),
                img_path: Some(img_path),
            });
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

    /// 仅为基线评测按需构建缺失的 OpenCV SIFT 层，不影响正常生产加载速度。
    fn ensure_baseline_sift_loaded(&mut self) -> Result<(), CvError> {
        self.ensure_loaded()?;
        for layer in &mut self.layers {
            if layer.sift_layer.is_some() {
                continue;
            }
            let img_mat = if let Some(pyr) = &layer.pyramid {
                unsafe {
                    Mat::new_rows_cols_with_data_unsafe(
                        pyr.l0.height as i32,
                        pyr.l0.width as i32,
                        core::CV_8UC1,
                        pyr.l0.gray.as_ptr() as *mut std::ffi::c_void,
                        pyr.l0.width,
                    )?
                }
            } else if let Some(path) = &layer.img_path {
                imread(&*path.to_string_lossy(), IMREAD_GRAYSCALE)?
            } else {
                continue;
            };
            if img_mat.empty() {
                continue;
            }
            let mut kps = Vector::<KeyPoint>::new();
            let mut desc = Mat::default();
            self.sift
                .detect_and_compute(&img_mat, &core::no_array(), &mut kps, &mut desc, false)?;
            if kps.is_empty() || desc.empty() {
                continue;
            }
            let mut pts = Vec::with_capacity(kps.len());
            let mut angles = Vec::with_capacity(kps.len());
            for kp in kps.iter() {
                pts.push(kp.pt());
                angles.push(angle_deg_to_u8(kp.angle()));
            }
            if pts.len() == desc.rows() as usize {
                layer.sift_layer = Some(MiniMapSiftLayer::from_features(
                    layer.floor,
                    pts,
                    angles,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?);
            }
        }
        Ok(())
    }

    fn preprocess_bigmap_frame(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<(u32, u32, i32, i32, bool, f64, f64), CvError> {
        if frame_bgr_or_gray.empty() || frame_bgr_or_gray.cols() < 16 || frame_bgr_or_gray.rows() < 16 {
            return Err(CvError::InvalidImage("子地图大地图输入图像为空或尺寸过小".into()));
        }
        let frame_width = frame_bgr_or_gray.cols() as u32;
        let frame_height = frame_bgr_or_gray.rows() as u32;

        let gray: &Mat = match frame_bgr_or_gray.channels() {
            1 => frame_bgr_or_gray,
            3 => {
                imgproc::cvt_color(
                    frame_bgr_or_gray,
                    &mut self.gray_buf,
                    imgproc::COLOR_BGR2GRAY,
                    0,
                    core::AlgorithmHint::ALGO_HINT_DEFAULT,
                )?;
                &self.gray_buf
            }
            4 => {
                imgproc::cvt_color(
                    frame_bgr_or_gray,
                    &mut self.gray_buf,
                    imgproc::COLOR_BGRA2GRAY,
                    0,
                    core::AlgorithmHint::ALGO_HINT_DEFAULT,
                )?;
                &self.gray_buf
            }
            ch => {
                return Err(CvError::InvalidImage(format!(
                    "子地图定位不支持 {ch} 通道图像"
                )));
            }
        };

        // 1024 级子地图使用 0.5x 缩放（相对 1080p）
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.5
        } else {
            0.5
        };
        imgproc::resize(
            gray,
            &mut self.resized_buf,
            Size::new(0, 0),
            resize_scale,
            resize_scale,
            INTER_AREA,
        )?;
        let res_w = self.resized_buf.cols();
        let res_h = self.resized_buf.rows();
        if res_w < 16 || res_h < 12 {
            return Err(CvError::InvalidImage(format!(
                "子地图缩放后尺寸过小: {res_w}x{res_h}"
            )));
        }

        let has_mask = res_w >= 320
            && res_h >= 180
            && ((res_w as f32 / res_h as f32) - 16.0 / 9.0).abs() <= 0.12;
        if has_mask {
            imgproc::resize(
                &self.ui_mask_480x270,
                &mut self.scaled_mask_buf,
                Size::new(res_w, res_h),
                0.0,
                0.0,
                INTER_NEAREST,
            )?;
        }

        let mut mean_sc = core::Scalar::default();
        let mut std_sc = core::Scalar::default();
        if has_mask {
            core::mean_std_dev(
                &self.resized_buf,
                &mut mean_sc,
                &mut std_sc,
                &self.scaled_mask_buf,
            )?;
        } else {
            core::mean_std_dev(
                &self.resized_buf,
                &mut mean_sc,
                &mut std_sc,
                &core::no_array(),
            )?;
        }
        let mean_luma = mean_sc[0];
        let stddev = std_sc[0];
        if !mean_luma.is_finite() || !stddev.is_finite() {
            return Err(CvError::InvalidImage("子地图像素统计为非有限值".into()));
        }

        Ok((frame_width, frame_height, res_w, res_h, has_mask, mean_luma, stddev))
    }

    fn build_bigmap_pose_output(
        &self,
        fit: Similarity2D,
        query_kps: usize,
        good_matches: usize,
        res_w: i32,
        res_h: i32,
        frame_width: u32,
        frame_height: u32,
        match_source: BigMapMatchSource,
    ) -> Result<BigMapPoseOutput, CvError> {
        let geom = validate_rotated_bigmap_corners(
            fit,
            res_w,
            res_h,
            frame_width,
            frame_height,
            self.coord,
            1.0,
            80.0,
            50.0,
        )?;
        Ok(BigMapPoseOutput {
            rect: BigMapRectMatch {
                game_center_x: geom.game_center_x,
                game_center_y: geom.game_center_y,
                game_tl_x: geom.game_tl_x,
                game_tl_y: geom.game_tl_y,
                game_br_x: geom.game_br_x,
                game_br_y: geom.game_br_y,
                frame_width,
                frame_height,
                inliers: fit.inliers,
                query_kps,
                good_matches,
            },
            scale: geom.scale,
            zoom: geom.zoom,
            rotation_deg: wrap_angle_deg_signed(fit.rotation_rad.to_degrees() as f32),
            match_source,
        })
    }

    /// 基线入口：保留原始子地图大地图 OpenCV SIFT + 3-DOF 定位路径供基准评测对比。
    pub fn locate_big_map_rect_baseline_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_rect_baseline(m))
    }

    /// 零拷贝视图入口：执行子地图大地图定位（含时序追踪、纯 Rust 多尺度特征、4-DOF 相似变换与全局稠密救援），返回完整位姿。
    pub fn locate_big_map_pose_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapPoseOutput, CvError> {
        let res = crate::with_mat_view(frame, |m| self.locate_big_map_pose_internal(m, true));
        match res {
            Ok((layer_idx, pose)) => {
                self.prev_layer_idx = Some(layer_idx);
                self.prev_bigmap_match = Some((layer_idx, pose));
                Ok(pose)
            }
            Err(e) => {
                self.prev_bigmap_match = None;
                Err(e)
            }
        }
    }

    /// 无状态子地图大地图位姿定位入口：不读取也不更新追踪缓存。
    pub fn locate_big_map_pose_stateless_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapPoseOutput, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_pose_internal(m, false))
            .map(|(_, pose)| pose)
    }

    /// 无状态子地图大地图视口定位入口：不读取也不更新追踪缓存。
    pub fn locate_big_map_rect_stateless_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        self.locate_big_map_pose_stateless_view(frame).map(|p| p.rect)
    }

    /// 零拷贝视图入口：执行子地图大地图定位并返回视口范围。
    pub fn locate_big_map_rect_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        self.locate_big_map_pose_view(frame).map(|p| p.rect)
    }

    fn locate_big_map_pose_internal(
        &mut self,
        frame_bgr_or_gray: &Mat,
        use_tracking: bool,
    ) -> Result<(usize, BigMapPoseOutput), CvError> {
        self.ensure_loaded()?;
        let (frame_width, frame_height, res_w_i32, res_h_i32, has_mask, mean_luma, stddev) =
            self.preprocess_bigmap_frame(frame_bgr_or_gray)?;
        if stddev < MIN_SUBMAP_STDDEV {
            return Err(CvError::MatchFailed(format!(
                "子地图 {} 大地图对比度过低 (stddev={stddev:.2})",
                self.kind.as_str()
            )));
        }

        let res_w = res_w_i32 as usize;
        let res_h = res_h_i32 as usize;
        let is_dark_frame = mean_luma < DARK_SUBMAP_MEAN_THRESH;

        copy_gray_mat_to_tight_vec(&self.resized_buf, &mut self.query_u8_buf)?;
        if has_mask {
            copy_gray_mat_to_tight_vec(&self.scaled_mask_buf, &mut self.mask_u8_buf)?;
        } else {
            self.mask_u8_buf.clear();
            self.mask_u8_buf.resize(res_w * res_h, 255);
        }

        let icia_step = if res_w * res_h > 200_000 { 6 } else { 3 };
        let mut icia_tpl_opt: Option<PreparedIciaTemplate> = None;

        // Step 2: 时序追踪快路
        if use_tracking
            && let Some((prev_idx, prev_pose)) = self.prev_bigmap_match
            && let Some(pyr) = self.layers.get(prev_idx).and_then(|l| l.pyramid.as_ref())
        {
            icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                &[&self.query_u8_buf],
                res_w,
                res_h,
                res_w,
                &self.mask_u8_buf,
                res_w,
                icia_step,
            )?;
            if let Some(icia_tpl) = icia_tpl_opt.as_ref()
                && let Ok(Some(tracked)) = track_dense_pose_on_pyramid(
                    pyr,
                    prev_pose,
                    &self.query_u8_buf,
                    &self.mask_u8_buf,
                    res_w,
                    res_h,
                    frame_width,
                    frame_height,
                    self.coord,
                    1.0,
                    80.0,
                    50.0,
                    icia_tpl,
                    &mut self.dense_scratch,
                )
            {
                return Ok((prev_idx, tracked));
            }
            self.prev_bigmap_match = None;
        }

        let mut order: Vec<usize> = (0..self.layers.len()).collect();
        if use_tracking
            && let Some(prev_idx) = self.prev_layer_idx
            && let Some(pos) = order.iter().position(|&i| i == prev_idx)
        {
            order.swap(0, pos);
        }

        // 准备 CLAHE 灰度图（暗图或主特征失败时复用）
        let mut clahe_prepared = false;
        let mut ensure_clahe = |clahe: &mut opencv::core::Ptr<CLAHE>,
                                resized_buf: &Mat,
                                clahe_buf: &mut Mat,
                                clahe_u8_buf: &mut Vec<u8>|
         -> Result<(), CvError> {
            if !clahe_prepared {
                clahe.apply(resized_buf, clahe_buf)?;
                copy_gray_mat_to_tight_vec(clahe_buf, clahe_u8_buf)?;
                clahe_prepared = true;
            }
            Ok(())
        };

        let mut best_pose: Option<(usize, BigMapPoseOutput)> = None;
        let mut sift_query_prepared: Option<(usize, Vec<[f32; 2]>, Vec<u8>, Vec<[u8; 128]>, Vec<u32>)> =
            None;

        // 预提取一次查询 FastFeatures（正常图，2 尺度快速提取）
        let q_fast_normal = if !is_dark_frame && self.layers.iter().any(|l| l.pyramid.is_some()) {
            extract_fast_features_2level(
                &self.query_u8_buf,
                res_w,
                res_h,
                &self.mask_u8_buf,
                13,
                1000,
            )
            .ok()
        } else {
            None
        };

        for &layer_idx in &order {
            if let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() {
                if let Some(q_kps) = q_fast_normal.as_ref()
                    && q_kps.len() >= 8
                {
                    pyr.fast_index.match_query_with_fallback(
                        q_kps,
                        76,
                        0.88,
                        &mut self.bin_scratch,
                        &mut self.bin_pairs_buf,
                    );
                    if self.bin_pairs_buf.len() >= 8 {
                        hough_filter_binary_matches(
                            q_kps,
                            &pyr.fast_index,
                            &self.bin_pairs_buf,
                            64.0,
                            &mut self.src_pts_buf,
                            &mut self.dst_pts_buf,
                        );
                        if let Some(mut fit) = fit_similarity_ransac(
                            &self.src_pts_buf,
                            &self.dst_pts_buf,
                            4.0,
                            (0.15, 8.0),
                            None,
                        ) && fit.inliers >= 8
                        {
                            if let Ok(geom) = validate_rotated_bigmap_corners(
                                fit,
                                res_w_i32,
                                res_h_i32,
                                frame_width,
                                frame_height,
                                self.coord,
                                1.0,
                                80.0,
                                50.0,
                            ) {
                                if icia_tpl_opt.is_none() {
                                    icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                                        &[&self.query_u8_buf],
                                        res_w,
                                        res_h,
                                        res_w,
                                        &self.mask_u8_buf,
                                        res_w,
                                        icia_step,
                                    )?;
                                }
                                let mut zncc_ok = true;
                                if let Some(icia_tpl) = icia_tpl_opt.as_ref() {
                                    let level = pyr.select_level_for_zoom(geom.zoom as f64);
                                    if let Ok((refined, zncc)) = refine_pose_icia_on_level(
                                        level,
                                        icia_tpl,
                                        fit,
                                        &mut self.dense_scratch,
                                    ) && validate_rotated_bigmap_corners(
                                        refined,
                                        res_w_i32,
                                        res_h_i32,
                                        frame_width,
                                        frame_height,
                                        self.coord,
                                        1.0,
                                        80.0,
                                        50.0,
                                    )
                                    .is_ok()
                                    {
                                        fit = refined;
                                        if fit.inliers < 12 && zncc < 0.35 {
                                            zncc_ok = false;
                                        }
                                    }
                                }
                                if zncc_ok {
                                    let pose = self.build_bigmap_pose_output(
                                        fit,
                                        q_kps.len(),
                                        self.bin_pairs_buf.len(),
                                        res_w_i32,
                                        res_h_i32,
                                        frame_width,
                                        frame_height,
                                        BigMapMatchSource::Features,
                                    )?;
                                    if best_pose
                                        .as_ref()
                                        .is_none_or(|(_, p)| pose.rect.inliers > p.rect.inliers)
                                    {
                                        best_pose = Some((layer_idx, pose));
                                    }
                                    if pose.rect.inliers >= 20 {
                                        return Ok((layer_idx, pose));
                                    }
                                }
                            }
                        }
                    }
                }
                continue;
            }

            // 预计算 SIFT 层（如 MoonCanon）
            if self.layers[layer_idx].sift_layer.is_some() {
                if sift_query_prepared.is_none() {
                    let mut query_kps = Vector::<KeyPoint>::new();
                    let mut query_desc = Mat::default();
                    if has_mask {
                        self.sift.detect_and_compute(
                            &self.resized_buf,
                            &self.scaled_mask_buf,
                            &mut query_kps,
                            &mut query_desc,
                            false,
                        )?;
                    } else {
                        self.sift.detect_and_compute(
                            &self.resized_buf,
                            &core::no_array(),
                            &mut query_kps,
                            &mut query_desc,
                            false,
                        )?;
                    }
                    if !query_kps.is_empty() && !query_desc.empty() {
                        let mut q_pts = Vec::new();
                        let mut q_angles = Vec::new();
                        let (q_u7, q_norms) = extract_query_u7_and_angles(
                            &query_kps,
                            &query_desc,
                            &mut q_pts,
                            &mut q_angles,
                        )?;
                        sift_query_prepared =
                            Some((query_kps.len(), q_pts, q_angles, q_u7, q_norms));
                    }
                }
                if let (Some((kp_count, q_pts, q_angles, q_u7, q_norms)), Some(sift_layer)) =
                    (sift_query_prepared.as_ref(), self.layers[layer_idx].sift_layer.as_mut())
                {
                    sift_layer.match_global_ratio(
                        q_pts,
                        q_angles,
                        q_u7,
                        q_norms,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                    if self.src_pts_buf.len() >= 7
                        && let Some(fit) = fit_similarity_ransac(
                            &self.src_pts_buf,
                            &self.dst_pts_buf,
                            3.0,
                            (0.15, 8.0),
                            None,
                        )
                        && fit.inliers >= 4
                        && let Ok(pose) = self.build_bigmap_pose_output(
                            fit,
                            *kp_count,
                            self.src_pts_buf.len(),
                            res_w_i32,
                            res_h_i32,
                            frame_width,
                            frame_height,
                            BigMapMatchSource::Features,
                        )
                    {
                        if best_pose
                            .as_ref()
                            .is_none_or(|(_, p)| pose.rect.inliers > p.rect.inliers)
                        {
                            best_pose = Some((layer_idx, pose));
                        }
                        if pose.rect.inliers >= 20 {
                            return Ok((layer_idx, pose));
                        }
                    }
                }
            }
        }

        if let Some((idx, pose)) = best_pose
            && pose.rect.inliers >= 8
        {
            return Ok((idx, pose));
        }

        // Step 3B: CLAHE 增强 FastFeatures (±180°) 回退
        let has_raster = self.layers.iter().any(|l| l.pyramid.is_some());
        if has_raster {
            ensure_clahe(
                &mut self.clahe,
                &self.resized_buf,
                &mut self.clahe_buf,
                &mut self.clahe_u8_buf,
            )?;
            let mut clahe_icia_opt: Option<PreparedIciaTemplate> = None;

            if let Ok(q_kps_clahe) = extract_fast_features_2level(
                &self.clahe_u8_buf,
                res_w,
                res_h,
                &self.mask_u8_buf,
                10,
                1200,
            ) && q_kps_clahe.len() >= 8
            {
                for &layer_idx in &order {
                    let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() else {
                        continue;
                    };
                    pyr.fast_index.match_query(
                        &q_kps_clahe,
                        FULL_ANGLE_TOL_U8,
                        78,
                        0.88,
                        &mut self.bin_scratch,
                        &mut self.bin_pairs_buf,
                    );
                    if self.bin_pairs_buf.len() < 8 {
                        continue;
                    }
                    hough_filter_binary_matches(
                        &q_kps_clahe,
                        &pyr.fast_index,
                        &self.bin_pairs_buf,
                        64.0,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                    if let Some(mut fit) = fit_similarity_ransac(
                        &self.src_pts_buf,
                        &self.dst_pts_buf,
                        4.0,
                        (0.15, 8.0),
                        None,
                    ) && fit.inliers >= 8
                        && let Ok(geom) = validate_rotated_bigmap_corners(
                            fit,
                            res_w_i32,
                            res_h_i32,
                            frame_width,
                            frame_height,
                            self.coord,
                            1.0,
                            80.0,
                            50.0,
                        )
                    {
                        if icia_tpl_opt.is_none() && clahe_icia_opt.is_none() {
                            clahe_icia_opt = PreparedIciaTemplate::from_u8_channels(
                                &[&self.clahe_u8_buf],
                                res_w,
                                res_h,
                                res_w,
                                &self.mask_u8_buf,
                                res_w,
                                icia_step,
                            )?;
                        }
                        if let Some(icia_tpl) = icia_tpl_opt.as_ref().or(clahe_icia_opt.as_ref()) {
                            let level = pyr.select_level_for_zoom(geom.zoom as f64);
                            if let Ok((refined, _)) = refine_pose_icia_on_level(
                                level,
                                icia_tpl,
                                fit,
                                &mut self.dense_scratch,
                            ) && validate_rotated_bigmap_corners(
                                refined,
                                res_w_i32,
                                res_h_i32,
                                frame_width,
                                frame_height,
                                self.coord,
                                1.0,
                                80.0,
                                50.0,
                            )
                            .is_ok()
                            {
                                fit = refined;
                            }
                        }
                        let pose = self.build_bigmap_pose_output(
                            fit,
                            q_kps_clahe.len(),
                            self.bin_pairs_buf.len(),
                            res_w_i32,
                            res_h_i32,
                            frame_width,
                            frame_height,
                            BigMapMatchSource::Features,
                        )?;
                        return Ok((layer_idx, pose));
                    }
                }
            }

            // Step 3C: 全局多尺度稠密相位/ZNCC 救援（使用 L3 缓存频谱）
            if icia_tpl_opt.is_none() {
                icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                    &[&self.query_u8_buf],
                    res_w,
                    res_h,
                    res_w,
                    &self.mask_u8_buf,
                    res_w,
                    icia_step,
                )?;
            }
            if icia_tpl_opt.is_none() && clahe_icia_opt.is_none() {
                clahe_icia_opt = PreparedIciaTemplate::from_u8_channels(
                    &[&self.clahe_u8_buf],
                    res_w,
                    res_h,
                    res_w,
                    &self.mask_u8_buf,
                    res_w,
                    icia_step,
                )?;
            }
            if let Some(icia_tpl) = icia_tpl_opt.as_ref().or(clahe_icia_opt.as_ref()) {
                let dense_query: &[u8] = if icia_tpl_opt.is_some() {
                    &self.query_u8_buf
                } else {
                    &self.clahe_u8_buf
                };
                const SUBMAP_RESCUE_ZOOMS: [f64; 4] = [1.20, 2.0, 3.0, 4.0];
                let mut best_dense: Option<(usize, BigMapPoseOutput)> = None;
                for &layer_idx in &order {
                    let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() else {
                        continue;
                    };
                    if let Ok(Some(rescued)) = rescue_dense_multiscale_on_pyramid(
                        pyr,
                        dense_query,
                        &self.mask_u8_buf,
                        res_w,
                        res_h,
                        frame_width,
                        frame_height,
                        self.coord,
                        1.0,
                        80.0,
                        50.0,
                        &SUBMAP_RESCUE_ZOOMS,
                        true,
                        icia_tpl,
                        &mut self.dense_scratch,
                    ) {
                        if best_dense
                            .as_ref()
                            .is_none_or(|(_, p)| rescued.rect.inliers > p.rect.inliers)
                        {
                            best_dense = Some((layer_idx, rescued));
                        }
                    }
                }
                if let Some(hit) = best_dense {
                    return Ok(hit);
                }
            }
        }

        if let Some(fallback) = best_pose {
            return Ok(fallback);
        }

        Err(CvError::MatchFailed(format!(
            "子地图 {} 大地图匹配失败 (src={frame_width}x{frame_height})",
            self.kind.as_str()
        )))
    }

    pub(crate) fn locate_big_map_rect_baseline(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        self.ensure_baseline_sift_loaded()?;
        let frame_width = frame_bgr_or_gray.cols().max(1) as u32;
        let frame_height = frame_bgr_or_gray.rows().max(1) as u32;

        let gray_buf;
        let gray: &Mat = if frame_bgr_or_gray.channels() == 3 {
            let mut m = Mat::default();
            imgproc::cvt_color(
                frame_bgr_or_gray,
                &mut m,
                imgproc::COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            gray_buf = m;
            &gray_buf
        } else {
            frame_bgr_or_gray
        };

        // 1024 级子地图使用 0.5x 缩放（相对 1080p）提取特征，兼顾速度与精度。
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.5
        } else {
            0.5
        };
        let mut resized = Mat::default();
        imgproc::resize(
            gray,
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
        let mut q_pts = Vec::new();
        let mut q_angles = Vec::new();
        let (q_u7, q_norms) =
            extract_query_u7_and_angles(&query_kps, &query_desc, &mut q_pts, &mut q_angles)?;

        let mut best_match: Option<BigMapRectMatch> = None;
        let mut last_err = None;
        let mut src_pts: Vec<(f64, f64)> = Vec::new();
        let mut dst_pts: Vec<(f64, f64)> = Vec::new();
        for layer_idx in 0..self.layers.len() {
            let Some(sift_layer) = self.layers[layer_idx].sift_layer.as_mut() else {
                continue;
            };
            sift_layer.match_global_ratio(
                &q_pts,
                &q_angles,
                &q_u7,
                &q_norms,
                &mut src_pts,
                &mut dst_pts,
            );
            let good_count = src_pts.len();
            if good_count < 7 {
                last_err = Some(format!("有效 SIFT 匹配点不足 ({good_count} < 7)"));
                continue;
            }
            let Some(fit) = fit_translation_scale_ransac(&src_pts, &dst_pts, 3.0) else {
                last_err = Some("RANSAC 平移缩放拟合失败".to_string());
                continue;
            };
            let inliers = fit.inliers;
            if inliers < 4 {
                last_err = Some(format!("RANSAC 内点数过少 ({inliers} < 4)"));
                continue;
            }

            let p_tl = fit.map_point(0.0, 0.0);
            let p_center = fit.map_point(res_w as f64 * 0.5, res_h as f64 * 0.5);
            let p_br = fit.map_point(res_w as f64, res_h as f64);
            let (game_tl_x, game_tl_y) = self.coord.image_to_game(p_tl.x, p_tl.y);
            let (game_center_x, game_center_y) = self.coord.image_to_game(p_center.x, p_center.y);
            let (game_br_x, game_br_y) = self.coord.image_to_game(p_br.x, p_br.y);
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

    #[allow(dead_code)]
    pub(crate) fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        let res = self.locate_big_map_pose_internal(frame_bgr_or_gray, true);
        match res {
            Ok((layer_idx, pose)) => {
                self.prev_layer_idx = Some(layer_idx);
                self.prev_bigmap_match = Some((layer_idx, pose));
                Ok(pose.rect)
            }
            Err(e) => {
                self.prev_bigmap_match = None;
                Err(e)
            }
        }
    }

    /// 基线入口：保留原始子地图小地图 OpenCV SIFT + 3-DOF 定位路径供基准评测对比。
    pub fn locate_minimap_baseline_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate_minimap_baseline(m, prev_world))
    }

    /// 零拷贝视图入口：执行子地图小地图定位并输出完整位姿（`map_scale`、`map_rotation_deg`、`character_angle`）。
    pub fn locate_minimap_pose_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate_minimap_pose(m, prev_world))
    }

    /// 零拷贝视图入口：执行子地图小地图定位。
    pub fn locate_minimap_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.locate_minimap_pose_view(minimap, prev_world)
            .map(|opt| opt.map(|p| p.base))
    }

    fn build_minimap_pose_from_similarity(
        &self,
        fit: Similarity2D,
        query_size: f32,
        confidence: f64,
        floor: i32,
        cam_angle: f32,
        cam_conf: f32,
        character_angle: Option<f32>,
    ) -> Option<MiniMapPoseOutput> {
        if !fit.is_valid() {
            return None;
        }
        let world_span = (fit.scale as f32) * query_size / self.coord.block_scale_to_1024;
        if !world_span.is_finite() || !(40.0..=800.0).contains(&world_span) {
            return None;
        }
        let half_q = (query_size as f64) * 0.5;
        let (ix, iy) = fit.map_point(half_q, half_q);
        let (game_x, game_y) = self.coord.image_to_game(ix as f32, iy as f32);
        if !game_x.is_finite() || !game_y.is_finite() {
            return None;
        }
        let map_scale = 260.0 / world_span;
        if !map_scale.is_finite() || map_scale <= 0.0 {
            return None;
        }
        Some(MiniMapPoseOutput {
            base: MiniMapMatchOutput {
                game_x,
                game_y,
                confidence,
                floor,
                camera_angle: cam_angle,
                camera_confidence: cam_conf,
                used_camera_prior: false,
            },
            map_scale,
            map_rotation_deg: fit.rotation_deg(),
            character_angle,
        })
    }

    fn locate_minimap_pose(
        &mut self,
        minimap_bgr: &Mat,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapPoseOutput>, CvError> {
        self.ensure_loaded()?;
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;
        let char_angle = compute_character_orientation(minimap_bgr)
            .ok()
            .flatten()
            .map(|a| a as f32);

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if !max_stddev.is_finite() || max_stddev < 4.0 {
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
        let resized_img;
        let query_img = if mini_gray.cols() == SUBMAP_SIFT_QUERY_SIZE
            && mini_gray.rows() == SUBMAP_SIFT_QUERY_SIZE
        {
            &mini_gray
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mini_gray,
                &mut tmp,
                Size::new(SUBMAP_SIFT_QUERY_SIZE, SUBMAP_SIFT_QUERY_SIZE),
                0.0,
                0.0,
                INTER_CUBIC,
            )?;
            resized_img = tmp;
            &resized_img
        };
        let resized_mask;
        let query_mask = if mask.cols() == SUBMAP_SIFT_QUERY_SIZE
            && mask.rows() == SUBMAP_SIFT_QUERY_SIZE
        {
            &mask
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mask,
                &mut tmp,
                Size::new(SUBMAP_SIFT_QUERY_SIZE, SUBMAP_SIFT_QUERY_SIZE),
                0.0,
                0.0,
                INTER_NEAREST,
            )?;
            resized_mask = tmp;
            &resized_mask
        };

        let q_sz = SUBMAP_SIFT_QUERY_SIZE as usize;
        copy_gray_mat_to_tight_vec(query_img, &mut self.query_u8_buf)?;
        copy_gray_mat_to_tight_vec(query_mask, &mut self.mask_u8_buf)?;

        let mut icia_tpl_opt: Option<PreparedIciaTemplate> = None;
        let query_u8_ref = &self.query_u8_buf;
        let mask_u8_ref = &self.mask_u8_buf;
        fn get_or_build_icia<'a>(
            opt: &'a mut Option<PreparedIciaTemplate>,
            q: &[u8],
            m: &[u8],
            q_sz: usize,
        ) -> Option<&'a PreparedIciaTemplate> {
            if opt.is_none() {
                *opt = PreparedIciaTemplate::from_u8_channels(
                    &[q],
                    q_sz,
                    q_sz,
                    q_sz,
                    m,
                    q_sz,
                    2,
                )
                .ok()
                .flatten();
            }
            opt.as_ref()
        }

        let mut order: Vec<usize> = (0..self.layers.len()).collect();
        if let Some(prev_idx) = self.prev_layer_idx
            && let Some(pos) = order.iter().position(|&i| i == prev_idx)
        {
            order.swap(0, pos);
        }

        let canonical_s_l0 = (260.0 * self.coord.block_scale_to_1024 as f64) / (q_sz as f64);

        // 1. 局部追踪优先：在 L1 扫描局部直接 ZNCC 候选，随后仅对最佳候选在 L0 上执行 4-DOF ICIA 精修
        if let Some((px, py)) = prev_world {
            let (img_x, img_y) = self.coord.game_to_image(px, py);
            let mut tpl_l1_u8: Vec<u8> = Vec::new();
            let mut tpl_l1_mask: Vec<u8> = Vec::new();
            let mut best_local_seed: Option<(usize, Similarity2D, f64)> = None;

            for &layer_idx in &order {
                let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() else {
                    continue;
                };
                let l1 = &pyr.l1;
                let s_l1_canon = canonical_s_l0 * (l1.scale as f64);
                let inv_l1 = 1.0 / (l1.scale as f64);
                let l1_shift = 0.5 * (inv_l1 - 1.0);
                let cx_l1 = (img_x as f64 + 0.5) * (l1.scale as f64) - 0.5;
                let cy_l1 = (img_y as f64 + 0.5) * (l1.scale as f64) - 0.5;
                let tpl_l1_sz = ((q_sz as f64) * s_l1_canon).round() as usize;
                let search_rad = 18usize;

                if tpl_l1_sz >= 32
                    && l1.width >= tpl_l1_sz + 2
                    && l1.height >= tpl_l1_sz + 2
                {
                    if tpl_l1_u8.len() != tpl_l1_sz * tpl_l1_sz {
                        tpl_l1_u8.resize(tpl_l1_sz * tpl_l1_sz, 0);
                        tpl_l1_mask.resize(tpl_l1_sz * tpl_l1_sz, 0);
                        let scale_back = (q_sz as f64) / (tpl_l1_sz as f64);
                        for ty in 0..tpl_l1_sz {
                            let sy0 = ((ty as f64 + 0.5) * scale_back - 0.5)
                                .round()
                                .clamp(0.0, (q_sz - 1) as f64)
                                as usize;
                            for tx in 0..tpl_l1_sz {
                                let sx0 = ((tx as f64 + 0.5) * scale_back - 0.5)
                                    .round()
                                    .clamp(0.0, (q_sz - 1) as f64)
                                    as usize;
                                tpl_l1_u8[ty * tpl_l1_sz + tx] = query_u8_ref[sy0 * q_sz + sx0];
                                tpl_l1_mask[ty * tpl_l1_sz + tx] = mask_u8_ref[sy0 * q_sz + sx0];
                            }
                        }
                    }

                    let ideal_x0 = (cx_l1 - (tpl_l1_sz as f64) * 0.5).round() as isize;
                    let ideal_y0 = (cy_l1 - (tpl_l1_sz as f64) * 0.5).round() as isize;
                    let max_x0 = (l1.width - tpl_l1_sz) as isize;
                    let max_y0 = (l1.height - tpl_l1_sz) as isize;
                    let x0 = (ideal_x0 - search_rad as isize).clamp(0, max_x0) as usize;
                    let y0 = (ideal_y0 - search_rad as isize).clamp(0, max_y0) as usize;
                    let x1 = (ideal_x0 + search_rad as isize).clamp(0, max_x0) as usize;
                    let y1 = (ideal_y0 + search_rad as isize).clamp(0, max_y0) as usize;
                    let win_w = (x1 - x0 + 1).max(1);
                    let win_h = (y1 - y0 + 1).max(1);

                    if let Ok(Some(packed)) = PackedZnccTemplate::from_u8_channels(
                        &[&tpl_l1_u8],
                        tpl_l1_sz,
                        tpl_l1_sz,
                        tpl_l1_sz,
                        &tpl_l1_mask,
                        tpl_l1_sz,
                    ) && let Ok(((sub_x, sub_y), coarse_score)) = direct_masked_zncc_window(
                        DirectSourceChannels::U8 {
                            planes: &[&l1.gray],
                            width: l1.width,
                            height: l1.height,
                            stride: l1.width,
                        },
                        &packed,
                        x0,
                        y0,
                        win_w,
                        win_h,
                        &mut self.direct_zncc_scratch,
                    ) {
                        let init_l0 = Similarity2D::from_translation_scale(
                            (x0 as f64 + sub_x as f64) * inv_l1 + l1_shift,
                            (y0 as f64 + sub_y as f64) * inv_l1 + l1_shift,
                            canonical_s_l0,
                            0,
                        );
                        if best_local_seed.is_none_or(|(_, _, s)| coarse_score > s) {
                            best_local_seed = Some((layer_idx, init_l0, coarse_score));
                        }
                    }
                }
            }

            if let Some((layer_idx, init_l0, coarse_score)) = best_local_seed
                && coarse_score >= 0.35
                && let Some(pyr) = self.layers[layer_idx].pyramid.as_ref()
                && let Some(icia_tpl) = get_or_build_icia(&mut icia_tpl_opt, query_u8_ref, mask_u8_ref, q_sz)
                && let Ok((refined, zncc)) = refine_pose_icia_on_level(
                    &pyr.l0,
                    icia_tpl,
                    init_l0,
                    &mut self.dense_scratch,
                )
                && zncc >= 0.62
                && let Some(out) = self.build_minimap_pose_from_similarity(
                    refined,
                    q_sz as f32,
                    zncc.clamp(0.62, 0.99),
                    self.layers[layer_idx].floor,
                    cam_angle,
                    cam_conf,
                    char_angle,
                )
            {
                self.prev_layer_idx = Some(layer_idx);
                return Ok(Some(out));
            }
        }

        // 2A. 全局特征匹配优先跨全部栅格层运行（覆盖 ±180° 旋转，避免盲目触发全局 ZNCC）
        let has_pyramid = self.layers.iter().any(|l| l.pyramid.is_some());
        let q_fast = if has_pyramid {
            extract_fast_features_2level(
                query_u8_ref,
                q_sz,
                q_sz,
                mask_u8_ref,
                8,
                500,
            )
            .ok()
        } else {
            None
        };

        if let Some(q_kps) = q_fast.as_ref()
            && q_kps.len() >= 7
        {
            for &layer_idx in &order {
                let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() else {
                    continue;
                };
                pyr.fast_index.match_query_with_fallback(
                    q_kps,
                    78,
                    0.88,
                    &mut self.bin_scratch,
                    &mut self.bin_pairs_buf,
                );
                if self.bin_pairs_buf.len() < 7 {
                    continue;
                }
                hough_filter_binary_matches(
                    q_kps,
                    &pyr.fast_index,
                    &self.bin_pairs_buf,
                    32.0,
                    &mut self.src_pts_buf,
                    &mut self.dst_pts_buf,
                );
                if let Some(mut fit) = fit_similarity_ransac(
                    &self.src_pts_buf,
                    &self.dst_pts_buf,
                    3.0,
                    (0.4, 4.5),
                    None,
                ) && fit.inliers >= 4
                {
                    let mut conf = 0.74
                        + 0.15 * ((fit.inliers.saturating_sub(4)) as f64 / 20.0).min(1.0)
                        + 0.10 * (fit.inliers as f64 / (self.bin_pairs_buf.len().max(1) as f64));
                    let mut zncc_ok = true;
                    if let Some(icia_tpl) = get_or_build_icia(&mut icia_tpl_opt, query_u8_ref, mask_u8_ref, q_sz)
                        && let Ok((refined, zncc)) = refine_pose_icia_on_level(
                            &pyr.l0,
                            icia_tpl,
                            fit,
                            &mut self.dense_scratch,
                        )
                    {
                        let span = (refined.scale as f32) * (q_sz as f32)
                            / self.coord.block_scale_to_1024;
                        if (40.0..=800.0).contains(&span) {
                            if zncc >= 0.55 {
                                fit = refined;
                                conf = conf.max(zncc.clamp(0.55, 0.99));
                            } else if fit.inliers < 8 && zncc < 0.35 {
                                zncc_ok = false;
                            }
                        }
                    }
                    if zncc_ok
                        && let Some(out) = self.build_minimap_pose_from_similarity(
                            fit,
                            q_sz as f32,
                            conf.clamp(0.74, 0.99),
                            self.layers[layer_idx].floor,
                            cam_angle,
                            cam_conf,
                            char_angle,
                        )
                    {
                        self.prev_layer_idx = Some(layer_idx);
                        return Ok(Some(out));
                    }
                }
            }
        }

        // 2B. 全局缓存 L3/L2 频谱 ZNCC 回退：先扫所有栅格层取最优峰值，再在 L0 执行一次 ICIA 验证
        if has_pyramid {
            let mut packed_opt: Option<(usize, PackedZnccTemplate)> = None;
            let mut best_coarse: Option<(usize, Similarity2D, f64)> = None;

            for &layer_idx in &order {
                let Some(pyr) = self.layers[layer_idx].pyramid.as_ref() else {
                    continue;
                };
                let coarse_s = pyr.cached_scale as f64;
                let inv_coarse_s = 1.0 / coarse_s;
                let coarse_shift = 0.5 * (inv_coarse_s - 1.0);
                let s_coarse = canonical_s_l0 * coarse_s;
                let tw = ((q_sz as f64) * s_coarse).round() as usize;
                if tw < 16 || tw > pyr.cached_zncc.map_w || tw > pyr.cached_zncc.map_h {
                    continue;
                }
                let packed_ref = if let Some((cached_tw, ref p)) = packed_opt
                    && cached_tw == tw
                {
                    p
                } else {
                    let mut tpl_u8 = vec![0u8; tw * tw];
                    let mut tpl_m = vec![0u8; tw * tw];
                    let scale_back = (q_sz as f64) / (tw as f64);
                    for ty in 0..tw {
                        let sy0 = ((ty as f64 + 0.5) * scale_back - 0.5)
                            .round()
                            .clamp(0.0, (q_sz - 1) as f64)
                            as usize;
                        for tx in 0..tw {
                            let sx0 = ((tx as f64 + 0.5) * scale_back - 0.5)
                                .round()
                                .clamp(0.0, (q_sz - 1) as f64)
                                as usize;
                            tpl_u8[ty * tw + tx] = query_u8_ref[sy0 * q_sz + sx0];
                            tpl_m[ty * tw + tx] = mask_u8_ref[sy0 * q_sz + sx0];
                        }
                    }
                    let Ok(Some(packed)) = PackedZnccTemplate::from_u8_channels(
                        &[&tpl_u8],
                        tw,
                        tw,
                        tw,
                        &tpl_m,
                        tw,
                    ) else {
                        continue;
                    };
                    packed_opt = Some((tw, packed));
                    &packed_opt.as_ref().expect("packed_opt just initialized").1
                };

                if let Ok(((bx, by), coarse_score)) = pyr
                    .cached_zncc
                    .correlate_masked_zncc(packed_ref, &mut self.dense_scratch.cached_scratch)
                {
                    let init_l0 = Similarity2D::from_translation_scale(
                        (bx as f64) * inv_coarse_s + coarse_shift,
                        (by as f64) * inv_coarse_s + coarse_shift,
                        canonical_s_l0,
                        0,
                    );
                    if best_coarse.is_none_or(|(_, _, s)| coarse_score > s) {
                        best_coarse = Some((layer_idx, init_l0, coarse_score));
                    }
                }
            }

            if let Some((layer_idx, init_l0, coarse_score)) = best_coarse
                && coarse_score >= 0.30
                && let Some(pyr) = self.layers[layer_idx].pyramid.as_ref()
                && let Some(icia_tpl) = get_or_build_icia(&mut icia_tpl_opt, query_u8_ref, mask_u8_ref, q_sz)
                && let Ok((refined, zncc)) = refine_pose_icia_on_level(
                    &pyr.l0,
                    icia_tpl,
                    init_l0,
                    &mut self.dense_scratch,
                )
                && zncc >= 0.64
                && let Some(out) = self.build_minimap_pose_from_similarity(
                    refined,
                    q_sz as f32,
                    zncc.clamp(0.64, 0.99),
                    self.layers[layer_idx].floor,
                    cam_angle,
                    cam_conf,
                    char_angle,
                )
            {
                self.prev_layer_idx = Some(layer_idx);
                return Ok(Some(out));
            }
        }

        // 3. 预计算 SIFT 层（如 MoonCanon）：使用 4-DOF fit_similarity_ransac + 旋转不变世界跨度校验
        for &layer_idx in &order {
            if self.layers[layer_idx].pyramid.is_some() {
                continue;
            }
            if let Some(sift_layer) = self.layers[layer_idx].sift_layer.as_mut() {
                let mut query_kps = Vector::<KeyPoint>::new();
                let mut query_desc = Mat::default();
                self.minimap_sift.detect_and_compute(
                    query_img,
                    query_mask,
                    &mut query_kps,
                    &mut query_desc,
                    false,
                )?;
                if query_kps.len() < 7 || query_desc.empty() {
                    continue;
                }
                let mut q_pts = Vec::new();
                let mut q_angles = Vec::new();
                let (q_u7, q_norms) =
                    extract_query_u7_and_angles(&query_kps, &query_desc, &mut q_pts, &mut q_angles)?;

                if let Some((px, py)) = prev_world {
                    let (img_x, img_y) = self.coord.game_to_image(px, py);
                    let block_len = sift_layer.match_block_ratio(
                        img_x,
                        img_y,
                        &q_pts,
                        &q_angles,
                        &q_u7,
                        &q_norms,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                    if block_len < 7 {
                        continue;
                    }
                } else {
                    sift_layer.match_global_ratio(
                        &q_pts,
                        &q_angles,
                        &q_u7,
                        &q_norms,
                        &mut self.src_pts_buf,
                        &mut self.dst_pts_buf,
                    );
                }

                if self.src_pts_buf.len() < 7 {
                    continue;
                }
                if let Some(fit) = fit_similarity_ransac(
                    &self.src_pts_buf,
                    &self.dst_pts_buf,
                    2.0,
                    (0.4, 4.5),
                    None,
                ) && fit.inliers >= 4
                {
                    let conf = (0.74
                        + 0.15 * ((fit.inliers.saturating_sub(4)) as f64 / 20.0).min(1.0)
                        + 0.10 * (fit.inliers as f64 / self.src_pts_buf.len() as f64))
                        .clamp(0.74, 0.99);
                    if let Some(out) = self.build_minimap_pose_from_similarity(
                        fit,
                        q_sz as f32,
                        conf,
                        self.layers[layer_idx].floor,
                        cam_angle,
                        cam_conf,
                        char_angle,
                    ) {
                        self.prev_layer_idx = Some(layer_idx);
                        return Ok(Some(out));
                    }
                }
            }
        }

        Ok(None)
    }

    pub(crate) fn locate_minimap_baseline(
        &mut self,
        minimap_bgr: &Mat,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        self.ensure_baseline_sift_loaded()?;
        let (mini_bgr, mask, cam_angle, cam_conf) =
            self.preprocessor.get_minimap_and_mask(minimap_bgr)?;

        let mut mean = core::Scalar::default();
        let mut stddev = core::Scalar::default();
        core::mean_std_dev(&mini_bgr, &mut mean, &mut stddev, &mask)?;
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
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
        let resized_img;
        let query_img = if mini_gray.cols() == SUBMAP_SIFT_QUERY_SIZE
            && mini_gray.rows() == SUBMAP_SIFT_QUERY_SIZE
        {
            &mini_gray
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mini_gray,
                &mut tmp,
                Size::new(SUBMAP_SIFT_QUERY_SIZE, SUBMAP_SIFT_QUERY_SIZE),
                0.0,
                0.0,
                INTER_CUBIC,
            )?;
            resized_img = tmp;
            &resized_img
        };
        let resized_mask;
        let query_mask = if mask.cols() == SUBMAP_SIFT_QUERY_SIZE
            && mask.rows() == SUBMAP_SIFT_QUERY_SIZE
        {
            &mask
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mask,
                &mut tmp,
                Size::new(SUBMAP_SIFT_QUERY_SIZE, SUBMAP_SIFT_QUERY_SIZE),
                0.0,
                0.0,
                INTER_NEAREST,
            )?;
            resized_mask = tmp;
            &resized_mask
        };

        let mut query_kps = Vector::<KeyPoint>::new();
        let mut query_desc = Mat::default();
        self.minimap_sift
            .detect_and_compute(query_img, query_mask, &mut query_kps, &mut query_desc, false)?;
        if query_kps.len() < 7 || query_desc.empty() {
            return Ok(None);
        }
        let mut q_pts = Vec::new();
        let mut q_angles = Vec::new();
        let (q_u7, q_norms) =
            extract_query_u7_and_angles(&query_kps, &query_desc, &mut q_pts, &mut q_angles)?;

        let mut order: Vec<usize> = (0..self.layers.len()).collect();
        if let Some(prev_idx) = self.prev_layer_idx
            && let Some(pos) = order.iter().position(|&i| i == prev_idx)
        {
            order.swap(0, pos);
        }

        let mut src_pts = Vec::new();
        let mut dst_pts = Vec::new();
        for layer_idx in order {
            let Some(sift_layer) = self.layers[layer_idx].sift_layer.as_mut() else {
                continue;
            };
            let matched = if let Some((px, py)) = prev_world {
                let (img_x, img_y) = self.coord.game_to_image(px, py);
                let block_len = sift_layer.match_block_ratio(
                    img_x,
                    img_y,
                    &q_pts,
                    &q_angles,
                    &q_u7,
                    &q_norms,
                    &mut src_pts,
                    &mut dst_pts,
                );
                if block_len >= 7 {
                    solve_minimap_sift_fit(
                        &src_pts,
                        &dst_pts,
                        SUBMAP_SIFT_QUERY_SIZE as f32,
                        self.coord,
                        2.0,
                    )
                } else {
                    None
                }
            } else {
                sift_layer.match_global_ratio(
                    &q_pts,
                    &q_angles,
                    &q_u7,
                    &q_norms,
                    &mut src_pts,
                    &mut dst_pts,
                );
                solve_minimap_sift_fit(
                    &src_pts,
                    &dst_pts,
                    SUBMAP_SIFT_QUERY_SIZE as f32,
                    self.coord,
                    2.0,
                )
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
                    used_camera_prior: false,
                }));
            }
        }

        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use opencv::core::MatTraitConstManual;

    #[test]
    fn submap_loads_raster_without_sift_and_locates_bigmap_if_present() {
        let map_root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Map");
        let enk_dir = map_root.join("Enkanomiya");
        let enk_img_path = enk_dir.join("Enkanomiya_0_1024.png");
        if !enk_img_path.is_file() {
            return;
        }

        let mut matcher = SubMapSiftMatcher::new(SceneMapKind::Enkanomiya, &enk_dir).unwrap();
        matcher.ensure_loaded().unwrap();
        assert_eq!(matcher.loaded_layer_count(), 1);
        // 正常加载阶段不应提取 OpenCV SIFT（应走金字塔 + FastFeatures）
        assert!(matcher.layers[0].pyramid.is_some());
        assert!(matcher.layers[0].sift_layer.is_none());

        let full = imread(&*enk_img_path.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        let mut frame = Mat::default();
        let cx = (full.cols() as f64) * 0.5;
        let cy = (full.rows() as f64) * 0.5;
        let s = 1.0f64;
        let rad = (-18.0f64).to_radians();
        let (sin_t, cos_t) = rad.sin_cos();
        let qcx = 959.5f64;
        let qcy = 539.5f64;
        let a = s * cos_t;
        let b = s * sin_t;
        let tx = cx - (a * qcx - b * qcy);
        let ty = cy - (b * qcx + a * qcy);
        let m_arr = [a, -b, tx, b, a, ty];
        let m_base = Mat::from_slice(&m_arr).unwrap();
        let m = m_base.reshape(1, 2).unwrap();
        imgproc::warp_affine(
            &full,
            &mut frame,
            &m,
            Size::new(1920, 1080),
            imgproc::INTER_LINEAR | imgproc::WARP_INVERSE_MAP,
            core::BORDER_CONSTANT,
            core::Scalar::all(0.0),
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();

        let view = crate::ImageView {
            data: frame.data_bytes().unwrap(),
            width: 1920,
            height: 1080,
            stride: frame.step1(0).unwrap(),
            format: crate::ImageFormat::Gray8,
        };
        let pose = matcher.locate_big_map_pose_view(view).unwrap();
        let (gt_x, gt_y) = matcher.coord_transform().image_to_game(cx as f32, cy as f32);
        assert!(
            (pose.rect.game_center_x - gt_x).abs() < 6.0
                && (pose.rect.game_center_y - gt_y).abs() < 6.0,
            "expected ({gt_x}, {gt_y}), got ({}, {})",
            pose.rect.game_center_x,
            pose.rect.game_center_y
        );
        assert!((pose.rotation_deg - (-18.0)).abs() < 2.0, "rot={}", pose.rotation_deg);

        // 第二帧触发 DenseTracking
        let pose2 = matcher.locate_big_map_pose_view(view).unwrap();
        assert_eq!(pose2.match_source, BigMapMatchSource::DenseTracking);

        // 验证 reset_tracking 与无状态入口
        matcher.reset_tracking();
        assert!(matcher.prev_bigmap_match.is_none());
        let p_stateless = matcher.locate_big_map_pose_stateless_view(view).unwrap();
        assert!(matcher.prev_bigmap_match.is_none());
        assert!((p_stateless.rect.game_center_x - gt_x).abs() < 6.0);
    }
}
