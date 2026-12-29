use std::fs;
use std::path::{Path, PathBuf};

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA, INTER_CUBIC, INTER_NEAREST};
use opencv::prelude::KeyPointTraitConst;

use crate::CvError;
use crate::orientation::MiniMapPreprocessor;
use crate::teyvat_minimap::MiniMapMatchOutput;
use super::bigmap::BigMapRectMatch;
use super::coord::{SceneMapKind, SubMapSpec, TeyvatCoordTransform};
use super::hivf::angle_deg_to_u8;
use super::minimap::{MiniMapSiftLayer, extract_query_u7_and_angles, solve_minimap_sift_fit};
use super::{fit_translation_scale_ransac, load_descriptors_png_u8, load_keypoints_with_angle_bin};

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
    minimap_sift: opencv::core::Ptr<SIFT>,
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
        Ok(Self {
            kind,
            spec,
            map_dir: map_dir.as_ref().to_path_buf(),
            coord: kind.coord_transform(),
            layers: Vec::new(),
            prev_layer_idx: None,
            preprocessor: MiniMapPreprocessor::new()?,
            sift,
            minimap_sift,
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
                layers.push(MiniMapSiftLayer::from_features(
                    floor,
                    pts,
                    angles,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?);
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
            let mut kps = Vector::<KeyPoint>::new();
            let mut desc = Mat::default();
            self.sift
                .detect_and_compute(&img, &core::no_array(), &mut kps, &mut desc, false)?;
            if kps.is_empty() || desc.empty() {
                tracing::warn!(
                    target: "bgi::vision",
                    kind = self.kind.as_str(),
                    floor,
                    path = %img_path.display(),
                    kps = kps.len(),
                    "skipping submap 1024 image with no extracted SIFT features"
                );
                continue;
            }
            let mut pts = Vec::with_capacity(kps.len());
            let mut angles = Vec::with_capacity(kps.len());
            for kp in kps.iter() {
                pts.push(kp.pt());
                angles.push(angle_deg_to_u8(kp.angle()));
            }
            if pts.len() == desc.rows() as usize {
                loaded_floors.insert(floor);
                layers.push(MiniMapSiftLayer::from_features(
                    floor,
                    pts,
                    angles,
                    desc,
                    self.spec.rows,
                    self.spec.cols,
                    self.spec.block_width,
                )?);
            } else {
                tracing::warn!(
                    target: "bgi::vision",
                    kind = self.kind.as_str(),
                    floor,
                    pts = pts.len(),
                    desc_rows = desc.rows(),
                    path = %img_path.display(),
                    "skipping submap 1024 image due to keypoint/descriptor row mismatch"
                );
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

    /// 零拷贝视图入口：执行子地图大地图 SIFT 定位并返回视口范围。
    pub fn locate_big_map_rect_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_rect(m))
    }

    pub(crate) fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        self.ensure_loaded()?;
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
            self.layers[layer_idx].match_global_ratio(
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

    /// 零拷贝视图入口：执行子地图小地图 SIFT 定位。
    pub fn locate_minimap_view(
        &mut self,
        minimap: crate::ImageView<'_>,
        prev_world: Option<(f32, f32)>,
    ) -> Result<Option<MiniMapMatchOutput>, CvError> {
        crate::with_mat_view(minimap, |m| self.locate_minimap(m, prev_world))
    }

    pub(crate) fn locate_minimap(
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
        let max_stddev = stddev[0].max(stddev[1]).max(stddev[2]);
        if max_stddev < 4.0 {
            tracing::debug!(
                target: "bgi::vision",
                kind = self.kind.as_str(),
                flat_stddev = max_stddev,
                "submap minimap SIFT skipped: low terrain contrast"
            );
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
        // 子地图底图为 1024 级：直接用 156x156 原尺寸 + contrastThreshold=0.025 + 3-DOF 拟合，
        // 避免无意义的 156->260 放大导致 SIFT 内部 2x 层超 512 KB 阈值。
        const SIFT_QUERY_SIZE: i32 = 156;
        let resized_img;
        let query_img = if mini_gray.cols() == SIFT_QUERY_SIZE && mini_gray.rows() == SIFT_QUERY_SIZE
        {
            &mini_gray
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mini_gray,
                &mut tmp,
                Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
                0.0,
                0.0,
                INTER_CUBIC,
            )?;
            resized_img = tmp;
            &resized_img
        };
        let resized_mask;
        let query_mask = if mask.cols() == SIFT_QUERY_SIZE && mask.rows() == SIFT_QUERY_SIZE {
            &mask
        } else {
            let mut tmp = Mat::default();
            imgproc::resize(
                &mask,
                &mut tmp,
                Size::new(SIFT_QUERY_SIZE, SIFT_QUERY_SIZE),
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
            tracing::debug!(
                target: "bgi::vision",
                kind = self.kind.as_str(),
                kps = query_kps.len(),
                desc_empty = query_desc.empty(),
                "submap minimap SIFT missed: insufficient query keypoints"
            );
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
        let mut last_block_len: Option<usize> = None;
        for layer_idx in order {
            let matched = if let Some((px, py)) = prev_world {
                let (img_x, img_y) = self.coord.game_to_image(px, py);
                let block_len = self.layers[layer_idx].match_block_ratio(
                    img_x,
                    img_y,
                    &q_pts,
                    &q_angles,
                    &q_u7,
                    &q_norms,
                    &mut src_pts,
                    &mut dst_pts,
                );
                last_block_len = Some(block_len);
                if block_len >= 7 {
                    solve_minimap_sift_fit(
                        &src_pts,
                        &dst_pts,
                        SIFT_QUERY_SIZE as f32,
                        self.coord,
                        2.0,
                    )
                } else {
                    None
                }
            } else {
                self.layers[layer_idx].match_global_ratio(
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
                    SIFT_QUERY_SIZE as f32,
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

        tracing::debug!(
            target: "bgi::vision",
            kind = self.kind.as_str(),
            kps = query_kps.len(),
            layers = self.layers.len(),
            local = prev_world.is_some(),
            last_block_len = ?last_block_len,
            good_matches = src_pts.len(),
            "submap minimap SIFT missed across all layers"
        );
        Ok(None)
    }
}
