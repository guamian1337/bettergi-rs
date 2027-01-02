use std::path::{Path, PathBuf};

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, MatTraitConstManual, Point2f, Rect, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, CLAHE, INTER_AREA};
use opencv::prelude::{CLAHETrait, KeyPointTraitConst, MatTrait};

use crate::CvError;
use crate::math_loc::fast_features::{
    BinaryMatchScratch, FULL_ANGLE_TOL_U8, FeatureMatchPair,
};
use crate::math_loc::similarity::PreparedIciaTemplate;
use crate::math_loc::{BigMapMatchSource, BigMapPoseOutput, Similarity2D, wrap_angle_deg_signed};
use super::coord::{BIGMAP_256_SCALE_TO_2048, TeyvatCoordTransform};
use super::hivf::{
    DEFAULT_ANGLE_TOL_U8, HIvfIndex, SIFT_DIM, angle_deg_to_u8, quantize_f32_rows_to_u7_into,
};
use super::{
    DenseMapScratch, MapPyramid3, copy_gray_mat_to_tight_vec, extract_fast_features_2level,
    fit_similarity_ransac, fit_translation_scale_ransac, hough_filter_binary_matches,
    infer_teyvat_coord_transform, load_descriptors_png_u8, load_keypoints_with_angle_bin,
    refine_pose_icia_on_level, track_dense_pose_on_pyramid, validate_rotated_bigmap_corners,
};

const BIGMAP_HIVF_K1: usize = 16;
const BIGMAP_HIVF_K2: usize = 16;
const BIGMAP_HIVF_NPROBE1: usize = 2;
const BIGMAP_HIVF_NPROBE2: usize = 8;
/// Lowe's ratio `0.75` 的平方比值：`0.75^2 = 9 / 16`。
const RATIO_SQ_NUM: u64 = 9;
const RATIO_SQ_DEN: u64 = 16;
/// 暗图/分层地图均值门限：低于此值时直接启用 CLAHE 增强回退。
const DARK_BIGMAP_MEAN_THRESH: f64 = 60.0;
/// 首轮内点数低于此值时触发 CLAHE 增强回退以救援海面/迷雾或暗层地图。
const CLAHE_RESCUE_INLIER_THRESH: usize = 10;
/// 零对比度退化帧标准差门限。
const MIN_BIGMAP_STDDEV: f64 = 4.0;

pub struct BigMapSiftMatcher {
    map_dir: PathBuf,
    sift: opencv::core::Ptr<SIFT>,
    sift_clahe: opencv::core::Ptr<SIFT>,
    clahe: opencv::core::Ptr<CLAHE>,
    ui_mask_480x270: Mat,
    hivf: HIvfIndex,
    train_pts: Vec<Point2f>,
    #[cfg(test)]
    pub(super) train_desc: Mat,
    coord: TeyvatCoordTransform,
    fast_index_attempted: bool,
    fast_data: Option<MapPyramid3>,
    prev_match: Option<BigMapPoseOutput>,
    gray_buf: Mat,
    resized_buf: Mat,
    scaled_mask_buf: Mat,
    clahe_buf: Mat,
    query_kps_buf: Vector<KeyPoint>,
    query_desc_buf: Mat,
    desc_contig_buf: Mat,
    q_pts_buf: Vec<[f32; 2]>,
    q_ang_buf: Vec<u8>,
    q_u7_buf: Vec<[u8; SIFT_DIM]>,
    q_norms_buf: Vec<u32>,
    src_pts_buf: Vec<(f64, f64)>,
    dst_pts_buf: Vec<(f64, f64)>,
    query_u8_buf: Vec<u8>,
    clahe_u8_buf: Vec<u8>,
    mask_u8_buf: Vec<u8>,
    bin_scratch: BinaryMatchScratch,
    bin_pairs_buf: Vec<FeatureMatchPair>,
    dense_scratch: DenseMapScratch,
}

struct MatchScratch<'a> {
    query_kps: &'a mut Vector<KeyPoint>,
    query_desc: &'a mut Mat,
    desc_contig: &'a mut Mat,
    q_pts: &'a mut Vec<[f32; 2]>,
    q_ang: &'a mut Vec<u8>,
    q_u7: &'a mut Vec<[u8; SIFT_DIM]>,
    q_norms: &'a mut Vec<u32>,
    src_pts: &'a mut Vec<(f64, f64)>,
    dst_pts: &'a mut Vec<(f64, f64)>,
}

fn to_gray_for_bigmap<'a>(
    frame_bgr_or_gray: &'a Mat,
    gray_buf: &'a mut Mat,
) -> Result<&'a Mat, CvError> {
    match frame_bgr_or_gray.channels() {
        1 => Ok(frame_bgr_or_gray),
        3 => {
            imgproc::cvt_color(
                frame_bgr_or_gray,
                gray_buf,
                imgproc::COLOR_BGR2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            Ok(gray_buf)
        }
        4 => {
            imgproc::cvt_color(
                frame_bgr_or_gray,
                gray_buf,
                imgproc::COLOR_BGRA2GRAY,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            Ok(gray_buf)
        }
        ch => Err(CvError::InvalidImage(format!(
            "大地图定位不支持 {ch} 通道图像"
        ))),
    }
}

impl BigMapSiftMatcher {
    pub fn load_teyvat_256(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        let dir = map_dir.as_ref();
        let kp_path = dir.join("Teyvat_0_256_SIFT.kp.bin");
        let desc_path = dir.join("Teyvat_0_256_SIFT.mat.png");
        let (train_pts, train_angles) = load_keypoints_with_angle_bin(kp_path)?;
        let train_desc_u8 = load_descriptors_png_u8(desc_path)?;
        let coord = infer_teyvat_coord_transform(dir, &train_pts);

        let desc_contig;
        let desc_mat = if train_desc_u8.is_continuous() {
            &train_desc_u8
        } else {
            desc_contig = train_desc_u8.try_clone()?;
            &desc_contig
        };
        let raw_bytes = desc_mat.data_bytes()?;
        let expected_bytes = train_pts.len() * SIFT_DIM;
        if raw_bytes.len() < expected_bytes {
            return Err(CvError::InvalidImage(format!(
                "大地图 SIFT 描述子字节不足: {} < {expected_bytes}",
                raw_bytes.len()
            )));
        }

        let pts_arr: Vec<[f32; 2]> = train_pts.iter().map(|p| [p.x, p.y]).collect();
        let hivf = HIvfIndex::build(
            &pts_arr,
            &train_angles,
            &raw_bytes[..expected_bytes],
            BIGMAP_HIVF_K1,
            BIGMAP_HIVF_K2,
        );

        // 实测真实 1080p 大地图不可截断 nfeatures（传送点/图标会抢光配额），
        // 保持 nfeatures=0 并将 octave_layers 降至 2、sigma 降至 1.4，提取提速 ~20% 且召回无损。
        let sift = SIFT::create(0, 2, 0.04, 10.0, 1.4, false)?;
        let sift_clahe = SIFT::create(0, 2, 0.03, 10.0, 1.4, false)?;
        let clahe = imgproc::create_clahe(3.0, Size::new(8, 8))?;
        let ui_mask_480x270 = build_bigmap_ui_mask_480x270()?;

        Ok(Self {
            map_dir: dir.to_path_buf(),
            sift,
            sift_clahe,
            clahe,
            ui_mask_480x270,
            hivf,
            train_pts,
            #[cfg(test)]
            train_desc: train_desc_u8,
            coord,
            fast_index_attempted: false,
            fast_data: None,
            prev_match: None,
            gray_buf: Mat::default(),
            resized_buf: Mat::default(),
            scaled_mask_buf: Mat::default(),
            clahe_buf: Mat::default(),
            query_kps_buf: Vector::new(),
            query_desc_buf: Mat::default(),
            desc_contig_buf: Mat::default(),
            q_pts_buf: Vec::new(),
            q_ang_buf: Vec::new(),
            q_u7_buf: Vec::new(),
            q_norms_buf: Vec::new(),
            src_pts_buf: Vec::new(),
            dst_pts_buf: Vec::new(),
            query_u8_buf: Vec::new(),
            clahe_u8_buf: Vec::new(),
            mask_u8_buf: Vec::new(),
            bin_scratch: BinaryMatchScratch::default(),
            bin_pairs_buf: Vec::new(),
            dense_scratch: DenseMapScratch::default(),
        })
    }

    /// 重置时序追踪缓存（大地图关闭、切回主世界、切区或识别异常时调用）。
    pub fn reset_tracking(&mut self) {
        self.prev_match = None;
    }

    /// 按需从 `Teyvat_0_256.png` 构建 3 级金字塔（`1.0x/0.5x/0.25x`）、`BinaryFeatureIndex` 与 `L2` 缓存频谱 ZNCC。
    pub fn ensure_fast_index_loaded(&mut self) -> Result<bool, CvError> {
        if self.fast_data.is_some() {
            return Ok(true);
        }
        if self.fast_index_attempted {
            return Ok(false);
        }
        self.fast_index_attempted = true;

        let map_256_path = self.map_dir.join("Teyvat_0_256.png");
        if !map_256_path.is_file() {
            return Ok(false);
        }
        let img = imread(&*map_256_path.to_string_lossy(), IMREAD_GRAYSCALE)?;
        if img.empty() {
            return Ok(false);
        }
        let mut buf = Vec::new();
        let (w, h) = copy_gray_mat_to_tight_vec(&img, &mut buf)?;
        drop(img);
        let pyr = MapPyramid3::build_from_gray_vec(buf, w, h, 11, 27_500)?;
        self.fast_data = Some(pyr);
        Ok(true)
    }

    pub fn keypoint_count(&self) -> usize {
        self.train_pts.len()
    }

    /// 金字塔与二值特征索引（来自 `Teyvat_0_256.png`）是否已按需加载。
    pub fn has_fast_index_loaded(&self) -> bool {
        self.fast_data.is_some()
    }

    /// 基于常驻无图标底图 `fast_data.l0`（零额外内存），在 `points` 中按顺序查找首个
    /// 无图标/无文字遮挡的干净拖拽起点。直接在原图 `Gray8`/`Bgr24`/`Bgra32` 局部 `±24px`
    /// patch 内采样并做 Bilinear `stride=1` 均值去偏移残差，平均早退耗时 ~12~36µs（最坏 25 点 ~0.30ms）。
    ///
    /// 当底图未加载时直接返回 `Some(0)`（不做过滤）。
    pub fn find_first_clean_bigmap_point_view(
        &self,
        full: crate::ImageView<'_>,
        game_tl: (f32, f32),
        game_br: (f32, f32),
        points: &[(i32, i32)],
    ) -> Option<usize> {
        if points.is_empty() {
            return None;
        }
        let Some(pyr) = self.fast_data.as_ref() else {
            return Some(0);
        };
        let fw = full.width as i32;
        let fh = full.height as i32;
        if fw < 320 || fh < 240 {
            return Some(0);
        }
        let scale = (fw as f32 / 1920.0).min(fh as f32 / 1080.0).max(0.25);
        let rad = (24.0 * scale).round().clamp(16.0, 32.0) as i32;
        let span_gx = game_br.0 - game_tl.0;
        let span_gy = game_br.1 - game_tl.1;
        if span_gx.abs() < 1.0 || span_gy.abs() < 1.0 {
            return Some(0);
        }
        // `game_to_image` 返回 2048 级像素坐标，再除以 8.0 得到 `Teyvat_0_256` 坐标。
        let (tl_img_x, tl_img_y) = self.coord.game_to_image(game_tl.0, game_tl.1);
        let (br_img_x, br_img_y) = self.coord.game_to_image(game_br.0, game_br.1);
        let tl_bx = tl_img_x / BIGMAP_256_SCALE_TO_2048;
        let tl_by = tl_img_y / BIGMAP_256_SCALE_TO_2048;
        let step_bx = (br_img_x / BIGMAP_256_SCALE_TO_2048 - tl_bx) / (fw as f32);
        let step_by = (br_img_y / BIGMAP_256_SCALE_TO_2048 - tl_by) / (fh as f32);

        let mut q_buf = Vec::with_capacity(((rad * 2 + 1) * (rad * 2 + 1)) as usize);
        let mut b_buf = Vec::with_capacity(q_buf.capacity());

        for (idx, &(cx, cy)) in points.iter().enumerate() {
            if is_bigmap_patch_clean_bilinear(
                &pyr.l0.gray,
                pyr.l0.width,
                pyr.l0.height,
                full,
                tl_bx,
                tl_by,
                step_bx,
                step_by,
                cx,
                cy,
                rad,
                &mut q_buf,
                &mut b_buf,
            ) {
                return Some(idx);
            }
        }
        None
    }

    /// 估算大地图匹配器核心数据（H-IVF、关键点、UI 掩膜及可选 `MapPyramid3`）的字节数（下界）。
    pub fn memory_bytes(&self) -> usize {
        let n = self.train_pts.len();
        let hivf_centroids = (BIGMAP_HIVF_K1 + BIGMAP_HIVF_K1 * BIGMAP_HIVF_K2)
            * (SIFT_DIM + std::mem::size_of::<u32>())
            + (BIGMAP_HIVF_K1 * BIGMAP_HIVF_K2 + 1) * std::mem::size_of::<usize>();
        let hivf_bytes = if n == 0 {
            0
        } else {
            // perm_pts([f32;2]) + perm_ang(u8) + perm_desc([u8;128]) + perm_norms(u32) + centroids
            n * (std::mem::size_of::<[f32; 2]>() + 1 + SIFT_DIM + std::mem::size_of::<u32>())
                + hivf_centroids
        };
        let pts_bytes = self.train_pts.capacity() * std::mem::size_of::<Point2f>();
        let mask_bytes = (self.ui_mask_480x270.rows().max(0) as usize)
            * (self.ui_mask_480x270.cols().max(0) as usize);
        let fast_bytes = self
            .fast_data
            .as_ref()
            .map_or(0, MapPyramid3::memory_bytes);
        hivf_bytes + pts_bytes + mask_bytes + fast_bytes
    }

    pub fn coord_transform(&self) -> TeyvatCoordTransform {
        self.coord
    }

    /// 极轻量大地图 UI 预检（`< 0.05 ms`）：通过 1080p 缩放坐标下左下齿轮、右上关闭钮 `X`、
    /// 零拷贝视图入口：检测帧是否包含完整大地图 UI 并返回三处按钮占比。
    pub fn inspect_bigmap_ui_visible_view(
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapUiCheck, CvError> {
        crate::with_mat_view(frame, |m| Ok(Self::inspect_bigmap_ui_visible(m)))
    }

    /// 检测帧是否包含完整大地图 UI，并返回三处固定米白按钮实测像素占比。
    ///
    /// 对单通道灰度测试图、小图、非 16:9 裁剪图或 ROI 越界默认放行 (`visible: true`，占比记 `-1.0`)。
    pub(crate) fn inspect_bigmap_ui_visible(frame_bgr: &Mat) -> BigMapUiCheck {
        let bypass = BigMapUiCheck {
            visible: true,
            bl_gear: -1.0,
            tr_close: -1.0,
            br_switch: -1.0,
        };
        if frame_bgr.channels() != 3 {
            return bypass;
        }
        let w = frame_bgr.cols();
        let h = frame_bgr.rows();
        if w < 640 || h < 360 {
            return bypass;
        }
        let aspect = w as f32 / h as f32;
        if (aspect - 16.0 / 9.0).abs() > 0.12 {
            return bypass;
        }
        let sx = w as f32 / 1920.0;
        let sy = h as f32 / 1080.0;
        let cream_ratio = |x0: i32, y0: i32, x1: i32, y1: i32| -> Option<f32> {
            let rx = ((x0 as f32) * sx).round() as i32;
            let ry = ((y0 as f32) * sy).round() as i32;
            let rw = (((x1 - x0) as f32) * sx).round().max(1.0) as i32;
            let rh = (((y1 - y0) as f32) * sy).round().max(1.0) as i32;
            if rx < 0 || ry < 0 || rx + rw > w || ry + rh > h {
                return None;
            }
            let roi = match Mat::roi(frame_bgr, Rect::new(rx, ry, rw, rh)) {
                Ok(roi) => roi,
                Err(e) => {
                    tracing::debug!(target: "bgi::vision", rx, ry, rw, rh, error = %e, "is_bigmap_ui_visible Mat::roi failed");
                    return None;
                }
            };
            let mut hits = 0u32;
            let mut total = 0u32;
            for r in 0..roi.rows() {
                let row = match roi.at_row::<core::Vec3b>(r) {
                    Ok(row) => row,
                    Err(e) => {
                        tracing::debug!(target: "bgi::vision", r, error = %e, "is_bigmap_ui_visible at_row failed");
                        return None;
                    }
                };
                for px in row {
                    let b = px[0];
                    let g = px[1];
                    let red = px[2];
                    if red > 180 && g > 175 && b > 155 && red.abs_diff(g) < 25 {
                        hits += 1;
                    }
                    total += 1;
                }
            }
            if total == 0 {
                None
            } else {
                Some(hits as f32 / total as f32)
            }
        };

        let Some(bl_gear) = cream_ratio(24, 1008, 70, 1054) else {
            return bypass;
        };
        let Some(tr_close) = cream_ratio(1822, 28, 1868, 74) else {
            return bypass;
        };
        let Some(br_switch) = cream_ratio(1822, 986, 1872, 1036) else {
            return bypass;
        };
        // 实测 14/14 真大地图: bl_gear=0.37, tr_close=0.53~0.54, br_switch=0.37~0.39
        // 当系统弹出顶部防沉迷/游玩时长横幅（如「累计游玩时长已达5小时」）时，米白横幅覆盖右上角 X 按钮
        // 使 tr_close 升至 ~0.81，但左下齿轮与右下切区钮仍严格落在 [0.31,0.45] 与 [0.30,0.46]；
        // 主世界误入帧: bl_gear=0.27~0.28, br_switch=0.04~0.18; 抽屉展开/无 HUD: 全 0.00; 纯白屏: 全 1.00。
        let visible = (0.31..=0.45).contains(&bl_gear)
            && tr_close >= 0.45
            && (0.30..=0.46).contains(&br_switch);
        BigMapUiCheck {
            visible,
            bl_gear,
            tr_close,
            br_switch,
        }
    }

    /// 右下切区钮三处固定米白按钮像素占比，拦截主世界误入帧与右侧地区抽屉展开帧。
    ///
    /// 对单通道灰度测试图或非 16:9 裁剪测试图默认放行 (`true`)，避免影响离线单测。
    #[cfg(test)]
    pub(crate) fn is_bigmap_ui_visible(frame_bgr: &Mat) -> bool {
        Self::inspect_bigmap_ui_visible(frame_bgr).visible
    }

    fn run_sift_match_pass(
        sift: &mut opencv::core::Ptr<SIFT>,
        hivf: &HIvfIndex,
        coord: TeyvatCoordTransform,
        input_gray: &Mat,
        mask: Option<&Mat>,
        frame_width: u32,
        frame_height: u32,
        scratch: &mut MatchScratch<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        let res_w = input_gray.cols();
        let res_h = input_gray.rows();
        scratch.query_kps.clear();
        if let Some(m) = mask {
            sift.detect_and_compute(
                input_gray,
                m,
                scratch.query_kps,
                scratch.query_desc,
                false,
            )?;
        } else {
            sift.detect_and_compute(
                input_gray,
                &core::no_array(),
                scratch.query_kps,
                scratch.query_desc,
                false,
            )?;
        }

        let kp_count = scratch.query_kps.len();
        if kp_count == 0 || scratch.query_desc.empty() {
            return Err(CvError::MatchFailed(format!(
                "大地图未提取到 SIFT 特征点 (src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let desc_mat = if scratch.query_desc.is_continuous() {
            &*scratch.query_desc
        } else {
            scratch.query_desc.copy_to(scratch.desc_contig)?;
            &*scratch.desc_contig
        };
        let desc_f32 = desc_mat.data_typed::<f32>()?;
        quantize_f32_rows_to_u7_into(desc_f32, scratch.q_u7, scratch.q_norms);
        scratch.q_pts.clear();
        scratch.q_ang.clear();
        scratch.q_pts.reserve(kp_count);
        scratch.q_ang.reserve(kp_count);
        for kp in scratch.query_kps.iter() {
            let p = kp.pt();
            scratch.q_pts.push([p.x, p.y]);
            scratch.q_ang.push(angle_deg_to_u8(kp.angle()));
        }

        hivf.match_ratio(
            scratch.q_pts,
            scratch.q_ang,
            scratch.q_u7,
            scratch.q_norms,
            BIGMAP_HIVF_NPROBE1,
            BIGMAP_HIVF_NPROBE2,
            DEFAULT_ANGLE_TOL_U8,
            RATIO_SQ_NUM,
            RATIO_SQ_DEN,
            scratch.src_pts,
            scratch.dst_pts,
        );
        // 若正北角过滤后候选不足，放宽至全角度 (±180°) 重试一次
        if scratch.src_pts.len() < 7 {
            hivf.match_ratio(
                scratch.q_pts,
                scratch.q_ang,
                scratch.q_u7,
                scratch.q_norms,
                BIGMAP_HIVF_NPROBE1,
                BIGMAP_HIVF_NPROBE2,
                128,
                RATIO_SQ_NUM,
                RATIO_SQ_DEN,
                scratch.src_pts,
                scratch.dst_pts,
            );
        }

        let good_count = scratch.src_pts.len();
        if good_count < 7 {
            return Err(CvError::MatchFailed(format!(
                "有效 SIFT 匹配点不足 ({good_count} < 7, query_kps={kp_count}, src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let Some(fit) = fit_translation_scale_ransac(scratch.src_pts, scratch.dst_pts, 3.0) else {
            return Err(CvError::MatchFailed(format!(
                "RANSAC 平移缩放拟合失败 (good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})"
            )));
        };
        let inliers = fit.inliers;
        if inliers < 4 {
            return Err(CvError::MatchFailed(format!(
                "RANSAC 内点数过少 ({inliers} < 4, good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})"
            )));
        }

        let to_game = |p256: Point2f| -> (f32, f32) {
            coord.image_to_game(
                p256.x * BIGMAP_256_SCALE_TO_2048,
                p256.y * BIGMAP_256_SCALE_TO_2048,
            )
        };
        let (game_tl_x, game_tl_y) = to_game(fit.map_point(0.0, 0.0));
        let (game_center_x, game_center_y) =
            to_game(fit.map_point(res_w as f64 * 0.5, res_h as f64 * 0.5));
        let (game_br_x, game_br_y) = to_game(fit.map_point(res_w as f64, res_h as f64));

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

    /// 基线入口：保留原始 OpenCV SIFT + H-IVF + 3-DOF `fit_translation_scale_ransac` 路径供基准评测对比。
    pub fn locate_big_map_rect_baseline_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_rect_baseline(m))
    }

    /// 零拷贝视图入口：执行大地图定位（含时序追踪快路、纯 Rust 多尺度特征、SIFT 回退与全局稠密救援），返回完整位姿。
    pub fn locate_big_map_pose_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapPoseOutput, CvError> {
        let res = crate::with_mat_view(frame, |m| self.locate_big_map_pose_internal(m, true));
        match res {
            Ok(pose) => {
                self.prev_match = Some(pose);
                Ok(pose)
            }
            Err(e) => {
                self.prev_match = None;
                Err(e)
            }
        }
    }

    /// 无状态位姿定位入口：不读取也不写入 `prev_match`，确保多次调用结果可复现且与单次基准一致。
    pub fn locate_big_map_pose_stateless_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapPoseOutput, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_pose_internal(m, false))
    }

    /// 无状态视口定位入口：不读取也不写入 `prev_match`。
    pub fn locate_big_map_rect_stateless_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        self.locate_big_map_pose_stateless_view(frame).map(|p| p.rect)
    }

    /// 零拷贝视图入口：执行大地图定位并返回视口范围（使用升级后的新引擎）。
    pub fn locate_big_map_rect_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        self.locate_big_map_pose_view(frame).map(|p| p.rect)
    }

    /// 零拷贝视图入口：执行大地图定位并返回中心坐标与内点数（使用升级后的新引擎）。
    pub fn locate_big_map_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<(f32, f32, usize), CvError> {
        let m = self.locate_big_map_rect_view(frame)?;
        Ok((m.game_center_x, m.game_center_y, m.inliers))
    }

    fn preprocess_bigmap_frame(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<(u32, u32, i32, i32, bool, f64, f64), CvError> {
        if frame_bgr_or_gray.empty() || frame_bgr_or_gray.cols() < 16 || frame_bgr_or_gray.rows() < 16 {
            return Err(CvError::InvalidImage("大地图输入图像为空或尺寸过小".into()));
        }
        let frame_width = frame_bgr_or_gray.cols() as u32;
        let frame_height = frame_bgr_or_gray.rows() as u32;

        let gray = to_gray_for_bigmap(frame_bgr_or_gray, &mut self.gray_buf)?;

        // 保留先转灰度再缩放的顺序（实测比先缩 BGR 再转灰度快 ~1.8ms）
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.25
        } else {
            0.25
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
                "大地图缩放后尺寸过小: {res_w}x{res_h}"
            )));
        }

        // 仅在 16:9 完整游戏视口启用静态 UI 掩膜（1080p 下为精确 480x270，零额外缩放分配）
        let has_mask = if res_w == 480 && res_h == 270 {
            true
        } else if res_w >= 320
            && res_h >= 180
            && ((res_w as f32 / res_h as f32) - 16.0 / 9.0).abs() <= 0.12
        {
            imgproc::resize(
                &self.ui_mask_480x270,
                &mut self.scaled_mask_buf,
                Size::new(res_w, res_h),
                0.0,
                0.0,
                imgproc::INTER_NEAREST,
            )?;
            true
        } else {
            false
        };

        let mut mean_sc = core::Scalar::default();
        let mut std_sc = core::Scalar::default();
        if has_mask {
            let mask_ref = if res_w == 480 && res_h == 270 {
                &self.ui_mask_480x270
            } else {
                &self.scaled_mask_buf
            };
            core::mean_std_dev(&self.resized_buf, &mut mean_sc, &mut std_sc, mask_ref)?;
        } else {
            core::mean_std_dev(&self.resized_buf, &mut mean_sc, &mut std_sc, &core::no_array())?;
        }
        let mean_luma = mean_sc[0];
        let stddev = std_sc[0];
        if !mean_luma.is_finite() || !stddev.is_finite() {
            return Err(CvError::InvalidImage("大地图图像像素均值/方差非有限值".into()));
        }

        Ok((frame_width, frame_height, res_w, res_h, has_mask, mean_luma, stddev))
    }

    fn run_sift_similarity_pass(
        sift: &mut opencv::core::Ptr<SIFT>,
        hivf: &HIvfIndex,
        coord: TeyvatCoordTransform,
        input_gray: &Mat,
        mask: Option<&Mat>,
        frame_width: u32,
        frame_height: u32,
        scratch: &mut MatchScratch<'_>,
    ) -> Result<(Similarity2D, usize, usize), CvError> {
        let res_w = input_gray.cols();
        let res_h = input_gray.rows();
        scratch.query_kps.clear();
        if let Some(m) = mask {
            sift.detect_and_compute(
                input_gray,
                m,
                scratch.query_kps,
                scratch.query_desc,
                false,
            )?;
        } else {
            sift.detect_and_compute(
                input_gray,
                &core::no_array(),
                scratch.query_kps,
                scratch.query_desc,
                false,
            )?;
        }

        let kp_count = scratch.query_kps.len();
        if kp_count == 0 || scratch.query_desc.empty() {
            return Err(CvError::MatchFailed(format!(
                "大地图未提取到 SIFT 特征点 (src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let desc_mat = if scratch.query_desc.is_continuous() {
            &*scratch.query_desc
        } else {
            scratch.query_desc.copy_to(scratch.desc_contig)?;
            &*scratch.desc_contig
        };
        let desc_f32 = desc_mat.data_typed::<f32>()?;
        quantize_f32_rows_to_u7_into(desc_f32, scratch.q_u7, scratch.q_norms);
        scratch.q_pts.clear();
        scratch.q_ang.clear();
        scratch.q_pts.reserve(kp_count);
        scratch.q_ang.reserve(kp_count);
        for kp in scratch.query_kps.iter() {
            let p = kp.pt();
            scratch.q_pts.push([p.x, p.y]);
            scratch.q_ang.push(angle_deg_to_u8(kp.angle()));
        }

        hivf.match_ratio(
            scratch.q_pts,
            scratch.q_ang,
            scratch.q_u7,
            scratch.q_norms,
            BIGMAP_HIVF_NPROBE1,
            BIGMAP_HIVF_NPROBE2,
            DEFAULT_ANGLE_TOL_U8,
            RATIO_SQ_NUM,
            RATIO_SQ_DEN,
            scratch.src_pts,
            scratch.dst_pts,
        );
        if scratch.src_pts.len() < 7 {
            hivf.match_ratio(
                scratch.q_pts,
                scratch.q_ang,
                scratch.q_u7,
                scratch.q_norms,
                BIGMAP_HIVF_NPROBE1,
                BIGMAP_HIVF_NPROBE2,
                128,
                RATIO_SQ_NUM,
                RATIO_SQ_DEN,
                scratch.src_pts,
                scratch.dst_pts,
            );
        }

        let good_count = scratch.src_pts.len();
        if good_count < 7 {
            return Err(CvError::MatchFailed(format!(
                "有效 SIFT 匹配点不足 ({good_count} < 7, query_kps={kp_count}, src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let Some(fit) = fit_similarity_ransac(scratch.src_pts, scratch.dst_pts, 3.0, (0.12, 8.0), None) else {
            return Err(CvError::MatchFailed(format!(
                "4-DOF 相似变换 RANSAC 拟合失败 (good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})"
            )));
        };
        if fit.inliers < 4 {
            return Err(CvError::MatchFailed(format!(
                "RANSAC 内点数过少 ({} < 4, good={good_count}, query_kps={kp_count}, src={frame_width}x{frame_height})",
                fit.inliers
            )));
        }

        // 先校验视口几何避免无效假设浪费后续精修
        validate_rotated_bigmap_corners(
            fit,
            res_w,
            res_h,
            frame_width,
            frame_height,
            coord,
            BIGMAP_256_SCALE_TO_2048,
            100.0,
            60.0,
        )?;
        Ok((fit, kp_count, good_count))
    }

    fn build_pose_from_similarity(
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
            BIGMAP_256_SCALE_TO_2048,
            100.0,
            60.0,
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

    fn try_fast_features_stage(
        query_u8: &[u8],
        mask_u8: &[u8],
        res_w: usize,
        res_h: usize,
        frame_width: u32,
        frame_height: u32,
        coord: TeyvatCoordTransform,
        pyr: &MapPyramid3,
        icia_tpl_opt: &mut Option<PreparedIciaTemplate>,
        fast_thresh: u8,
        max_kps: usize,
        full_angle: bool,
        max_hamming: u32,
        bin_scratch: &mut BinaryMatchScratch,
        bin_pairs: &mut Vec<FeatureMatchPair>,
        src_pts: &mut Vec<(f64, f64)>,
        dst_pts: &mut Vec<(f64, f64)>,
        dense_scratch: &mut DenseMapScratch,
    ) -> Option<(Similarity2D, usize, usize)> {
        let q_kps = extract_fast_features_2level(
            query_u8,
            res_w,
            res_h,
            mask_u8,
            fast_thresh,
            max_kps,
        )
        .ok()?;
        if q_kps.len() < 8 {
            return None;
        }
        if full_angle {
            pyr.fast_index.match_query(
                &q_kps,
                FULL_ANGLE_TOL_U8,
                max_hamming,
                0.88,
                bin_scratch,
                bin_pairs,
            );
        } else {
            pyr.fast_index
                .match_query_with_fallback(&q_kps, max_hamming, 0.88, bin_scratch, bin_pairs);
        }
        if bin_pairs.len() < 8 {
            return None;
        }

        hough_filter_binary_matches(&q_kps, &pyr.fast_index, bin_pairs, 64.0, src_pts, dst_pts);
        let fit = fit_similarity_ransac(src_pts, dst_pts, 4.0, (0.15, 6.0), None)?;
        if fit.inliers < 8 {
            return None;
        }

        let geom = validate_rotated_bigmap_corners(
            fit,
            res_w as i32,
            res_h as i32,
            frame_width,
            frame_height,
            coord,
            BIGMAP_256_SCALE_TO_2048,
            100.0,
            60.0,
        )
        .ok()?;

        // 仅在 RANSAC 通过后按需构建 ICIA 模板精修亚像素位姿
        if icia_tpl_opt.is_none() {
            *icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                &[query_u8],
                res_w,
                res_h,
                res_w,
                mask_u8,
                res_w,
                4,
            )
            .ok()
            .flatten();
        }

        let mut final_fit = fit;
        let mut verified_zncc = None;
        if let Some(icia_tpl) = icia_tpl_opt.as_ref() {
            let level = pyr.select_level_for_zoom(geom.zoom as f64);
            if let Ok((refined, zncc)) =
                refine_pose_icia_on_level(level, icia_tpl, fit, dense_scratch)
                && validate_rotated_bigmap_corners(
                    refined,
                    res_w as i32,
                    res_h as i32,
                    frame_width,
                    frame_height,
                    coord,
                    BIGMAP_256_SCALE_TO_2048,
                    100.0,
                    60.0,
                )
                .is_ok()
            {
                final_fit = refined;
                verified_zncc = Some(zncc);
            }
        }

        // 若内点数处于边缘区间且 ZNCC 过低，视为伪匹配继续回退 SIFT / 稠密救援
        if final_fit.inliers < 12 && verified_zncc.is_some_and(|z| z < 0.35) {
            return None;
        }
        Some((final_fit, q_kps.len(), bin_pairs.len()))
    }

    fn locate_big_map_pose_internal(
        &mut self,
        frame_bgr_or_gray: &Mat,
        use_tracking: bool,
    ) -> Result<BigMapPoseOutput, CvError> {
        let (frame_width, frame_height, res_w_i32, res_h_i32, has_mask, mean_luma, stddev) =
            self.preprocess_bigmap_frame(frame_bgr_or_gray)?;
        if stddev < MIN_BIGMAP_STDDEV {
            return Err(CvError::MatchFailed(format!(
                "大地图画面对比度过低 (stddev={stddev:.2} < {MIN_BIGMAP_STDDEV})"
            )));
        }
        let res_w = res_w_i32 as usize;
        let res_h = res_h_i32 as usize;
        let is_dark_frame = mean_luma < DARK_BIGMAP_MEAN_THRESH;

        self.ensure_fast_index_loaded()?;
        copy_gray_mat_to_tight_vec(&self.resized_buf, &mut self.query_u8_buf)?;
        if has_mask {
            let mask_ref = if res_w_i32 == 480 && res_h_i32 == 270 {
                &self.ui_mask_480x270
            } else {
                &self.scaled_mask_buf
            };
            copy_gray_mat_to_tight_vec(mask_ref, &mut self.mask_u8_buf)?;
        } else {
            self.mask_u8_buf.clear();
            self.mask_u8_buf.resize(res_w * res_h, 255);
        }

        // 惰性构造 ICIA 模板（step=3），仅在追踪/特征精修/稠密救援需要时分配一次
        let mut icia_tpl_opt: Option<PreparedIciaTemplate> = None;

        // Step 2: 时序追踪快路（仅在 use_tracking && prev_match 有效时触发，目标 < 2 ms）
        if use_tracking
            && let Some(prev) = self.prev_match
            && let Some(pyr) = self.fast_data.as_ref()
        {
            icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                &[&self.query_u8_buf],
                res_w,
                res_h,
                res_w,
                &self.mask_u8_buf,
                res_w,
                4,
            )?;
            if let Some(icia_tpl) = icia_tpl_opt.as_ref()
                && let Ok(Some(tracked)) = track_dense_pose_on_pyramid(
                    pyr,
                    prev,
                    &self.query_u8_buf,
                    &self.mask_u8_buf,
                    res_w,
                    res_h,
                    frame_width,
                    frame_height,
                    self.coord,
                    BIGMAP_256_SCALE_TO_2048,
                    100.0,
                    60.0,
                    icia_tpl,
                    &mut self.dense_scratch,
                )
            {
                return Ok(tracked);
            }
            self.prev_match = None;
        }

        // Step 3A: 纯 Rust 多尺度 FastFeatures + BinaryFeatureIndex + 4-DOF 相似变换
        if !is_dark_frame
            && let Some(pyr) = self.fast_data.as_ref()
        {
            if let Some((fit, q_kps, good)) = Self::try_fast_features_stage(
                &self.query_u8_buf,
                &self.mask_u8_buf,
                res_w,
                res_h,
                frame_width,
                frame_height,
                self.coord,
                pyr,
                &mut icia_tpl_opt,
                14,
                700,
                false,
                76,
                &mut self.bin_scratch,
                &mut self.bin_pairs_buf,
                &mut self.src_pts_buf,
                &mut self.dst_pts_buf,
                &mut self.dense_scratch,
            ) {
                return self.build_pose_from_similarity(
                    fit,
                    q_kps,
                    good,
                    res_w_i32,
                    res_h_i32,
                    frame_width,
                    frame_height,
                    BigMapMatchSource::Features,
                );
            }
        }

        // Step 3B: CLAHE 增强 FastFeatures (±180°)
        self.clahe.apply(&self.resized_buf, &mut self.clahe_buf)?;
        copy_gray_mat_to_tight_vec(&self.clahe_buf, &mut self.clahe_u8_buf)?;
        let mut clahe_icia_opt: Option<PreparedIciaTemplate> = None;

        if let Some(pyr) = self.fast_data.as_ref() {
            if let Some((fit, q_kps, good)) = Self::try_fast_features_stage(
                &self.clahe_u8_buf,
                &self.mask_u8_buf,
                res_w,
                res_h,
                frame_width,
                frame_height,
                self.coord,
                pyr,
                &mut clahe_icia_opt,
                10,
                1000,
                true,
                78,
                &mut self.bin_scratch,
                &mut self.bin_pairs_buf,
                &mut self.src_pts_buf,
                &mut self.dst_pts_buf,
                &mut self.dense_scratch,
            ) {
                return self.build_pose_from_similarity(
                    fit,
                    q_kps,
                    good,
                    res_w_i32,
                    res_h_i32,
                    frame_width,
                    frame_height,
                    BigMapMatchSource::Features,
                );
            }
        }

        // 惰性补全 ICIA 模板供稠密救援与 SIFT 精修使用
        if icia_tpl_opt.is_none() && self.fast_data.is_some() {
            icia_tpl_opt = PreparedIciaTemplate::from_u8_channels(
                &[&self.query_u8_buf],
                res_w,
                res_h,
                res_w,
                &self.mask_u8_buf,
                res_w,
                4,
            )?;
        }
        if icia_tpl_opt.is_none() && clahe_icia_opt.is_none() && self.fast_data.is_some() {
            clahe_icia_opt = PreparedIciaTemplate::from_u8_channels(
                &[&self.clahe_u8_buf],
                res_w,
                res_h,
                res_w,
                &self.mask_u8_buf,
                res_w,
                4,
            )?;
        }
        let active_icia = icia_tpl_opt.as_ref().or(clahe_icia_opt.as_ref());

        // Step 3C: OpenCV SIFT + H-IVF 4-DOF 兜底（仅当 FastFeatures 未命中时运行；
        // 不再前置无先验 DenseRescue，避免在稻妻/黑海等低纹理区域误匹配跨区或地图外）。
        let active_mask: Option<&Mat> = if has_mask {
            if res_w_i32 == 480 && res_h_i32 == 270 {
                Some(&self.ui_mask_480x270)
            } else {
                Some(&self.scaled_mask_buf)
            }
        } else {
            None
        };
        let mut scratch = MatchScratch {
            query_kps: &mut self.query_kps_buf,
            query_desc: &mut self.query_desc_buf,
            desc_contig: &mut self.desc_contig_buf,
            q_pts: &mut self.q_pts_buf,
            q_ang: &mut self.q_ang_buf,
            q_u7: &mut self.q_u7_buf,
            q_norms: &mut self.q_norms_buf,
            src_pts: &mut self.src_pts_buf,
            dst_pts: &mut self.dst_pts_buf,
        };
        let sift_best = if is_dark_frame {
            Self::run_sift_similarity_pass(
                &mut self.sift_clahe,
                &self.hivf,
                self.coord,
                &self.clahe_buf,
                active_mask,
                frame_width,
                frame_height,
                &mut scratch,
            )
        } else {
            Self::run_sift_similarity_pass(
                &mut self.sift,
                &self.hivf,
                self.coord,
                &self.resized_buf,
                active_mask,
                frame_width,
                frame_height,
                &mut scratch,
            )
        };

        let mut low_inlier_sift_fallback: Option<BigMapPoseOutput> = None;
        if let Ok((mut fit, q_kps, good)) = sift_best {
            if let (Some(pyr), Some(icia_tpl)) = (self.fast_data.as_ref(), active_icia)
                && let Ok(geom) = validate_rotated_bigmap_corners(
                    fit,
                    res_w_i32,
                    res_h_i32,
                    frame_width,
                    frame_height,
                    self.coord,
                    BIGMAP_256_SCALE_TO_2048,
                    100.0,
                    60.0,
                )
            {
                let level = pyr.select_level_for_zoom(geom.zoom as f64);
                if let Ok((refined, _)) =
                    refine_pose_icia_on_level(level, icia_tpl, fit, &mut self.dense_scratch)
                    && validate_rotated_bigmap_corners(
                        refined,
                        res_w_i32,
                        res_h_i32,
                        frame_width,
                        frame_height,
                        self.coord,
                        BIGMAP_256_SCALE_TO_2048,
                        100.0,
                        60.0,
                    )
                    .is_ok()
                {
                    fit = refined;
                }
            }
            let pose = self.build_pose_from_similarity(
                fit,
                q_kps,
                good,
                res_w_i32,
                res_h_i32,
                frame_width,
                frame_height,
                BigMapMatchSource::Features,
            )?;
            if fit.inliers >= 8 {
                return Ok(pose);
            }
            low_inlier_sift_fallback = Some(pose);
        }

        if let Some(fallback) = low_inlier_sift_fallback {
            return Ok(fallback);
        }
        Err(CvError::MatchFailed(format!(
            "大地图多阶段定位全部失败 (src={frame_width}x{frame_height}, resized={res_w_i32}x{res_h_i32})"
        )))
    }

    /// 原始基线大地图 SIFT 定位实现（供基准评测对比调用）。
    fn locate_big_map_rect_baseline(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        let (frame_width, frame_height, res_w, res_h, has_mask, mean_luma, _) =
            self.preprocess_bigmap_frame(frame_bgr_or_gray)?;
        let active_mask: Option<&Mat> = if has_mask {
            if res_w == 480 && res_h == 270 {
                Some(&self.ui_mask_480x270)
            } else {
                Some(&self.scaled_mask_buf)
            }
        } else {
            None
        };
        let is_dark_frame = mean_luma < DARK_BIGMAP_MEAN_THRESH;

        let mut scratch = MatchScratch {
            query_kps: &mut self.query_kps_buf,
            query_desc: &mut self.query_desc_buf,
            desc_contig: &mut self.desc_contig_buf,
            q_pts: &mut self.q_pts_buf,
            q_ang: &mut self.q_ang_buf,
            q_u7: &mut self.q_u7_buf,
            q_norms: &mut self.q_norms_buf,
            src_pts: &mut self.src_pts_buf,
            dst_pts: &mut self.dst_pts_buf,
        };

        let primary = if is_dark_frame {
            None
        } else {
            Some(Self::run_sift_match_pass(
                &mut self.sift,
                &self.hivf,
                self.coord,
                &self.resized_buf,
                active_mask,
                frame_width,
                frame_height,
                &mut scratch,
            ))
        };

        let need_clahe_rescue = match &primary {
            None => true,
            Some(Ok(hit)) => hit.inliers < CLAHE_RESCUE_INLIER_THRESH,
            Some(Err(_)) => true,
        };

        if !need_clahe_rescue {
            return primary.unwrap();
        }

        // 条件触发 CLAHE(3.0, 8x8) + contrastThreshold=0.03 回退：
        // 实测将分层压暗大地图从 0~3 内点救援至 144~337 内点，海面边界低内点帧翻倍至 9~16 内点。
        self.clahe.apply(&self.resized_buf, &mut self.clahe_buf)?;
        let rescued = Self::run_sift_match_pass(
            &mut self.sift_clahe,
            &self.hivf,
            self.coord,
            &self.clahe_buf,
            active_mask,
            frame_width,
            frame_height,
            &mut scratch,
        );

        match (primary, rescued) {
            (Some(Ok(p)), Ok(r)) => Ok(if r.inliers >= p.inliers { r } else { p }),
            (_, Ok(r)) => Ok(r),
            (Some(Ok(p)), Err(_)) => Ok(p),
            (Some(Err(e)), Err(_)) => Err(e),
            (None, Err(e)) => Err(e),
        }
    }

    /// Big-map match with projected viewport bounds in Genshin world coordinates.
    #[allow(dead_code)]
    pub(crate) fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        let res = self.locate_big_map_pose_internal(frame_bgr_or_gray, true);
        match res {
            Ok(pose) => {
                self.prev_match = Some(pose);
                Ok(pose.rect)
            }
            Err(e) => {
                self.prev_match = None;
                Err(e)
            }
        }
    }

    /// Locates big-map screenshot (grayscale or BGR) and returns `(game_x, game_y)` plus `inliers`.
    #[allow(dead_code)]
    pub(crate) fn locate_big_map(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<(f32, f32, usize), CvError> {
        let m = self.locate_big_map_rect(frame_bgr_or_gray)?;
        Ok((m.game_center_x, m.game_center_y, m.inliers))
    }
}

/// 经真实 1080p 大地图失败帧校准的 `480×270` 静态 UI 掩膜（覆盖 16.4% 视口，砍掉 28%~91% HUD 废点）。
pub(super) fn build_bigmap_ui_mask_480x270() -> Result<Mat, CvError> {
    let mut mask = Mat::new_rows_cols_with_default(270, 480, core::CV_8UC1, core::Scalar::all(255.0))?;
    let rects = [
        Rect::new(0, 0, 106, 95),     // 左上活动横幅 + 任务/探索通知栏
        Rect::new(240, 0, 240, 24),   // 右上树脂/深渊/剧诗状态栏 + 关闭按钮 X
        Rect::new(0, 65, 20, 125),    // 左侧缩放滑条
        Rect::new(0, 242, 24, 28),    // 左下设置齿轮
        Rect::new(384, 234, 96, 36),  // 右下地区名/探索度/UID/切区钮
    ];
    for r in rects {
        let mut roi = Mat::roi_mut(&mut mask, r)?;
        roi.set_to(&core::Scalar::all(0.0), &core::no_array())?;
    }
    Ok(mask)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BigMapUiCheck {
    pub visible: bool,
    pub bl_gear: f32,
    pub tr_close: f32,
    pub br_switch: f32,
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

/// 无图标底图局部 `±rad` 均值去偏移残差检查：
/// - 实测游戏画面相对 `Teyvat_0_256.png` 整体暗 23~28 灰阶，故先减 patch 均值偏移；
/// - 超过 20% 采样落在底图缺块（`bv < 5`）时直接放行，避免未收录地区误杀全部候选点；
/// - 残差 `>= 26` 的像素占比 `< 12%` 判定为干净地形。
#[allow(clippy::too_many_arguments)]
fn is_bigmap_patch_clean_bilinear(
    base: &[u8],
    bw: usize,
    bh: usize,
    frame: crate::ImageView<'_>,
    tl_bx: f32,
    tl_by: f32,
    step_bx: f32,
    step_by: f32,
    cx: i32,
    cy: i32,
    rad: i32,
    q_buf: &mut Vec<u8>,
    b_buf: &mut Vec<u8>,
) -> bool {
    let fw = frame.width as i32;
    let fh = frame.height as i32;
    let x0 = (cx - rad).max(0);
    let y0 = (cy - rad).max(0);
    let x1 = (cx + rad).min(fw);
    let y1 = (cy + rad).min(fh);
    if x1 - x0 < 8 || y1 - y0 < 8 || bw < 2 || bh < 2 {
        return true;
    }
    let ch = frame.format.channels();
    let max_bx = (bw - 2) as i32;
    let max_by = (bh - 2) as i32;

    q_buf.clear();
    b_buf.clear();
    let mut sum_q = 0i32;
    let mut sum_b = 0i32;
    let mut black_count = 0usize;

    for y in y0..y1 {
        let row_off = (y as usize) * frame.stride;
        let row = &frame.data[row_off..];
        let mut bx = tl_bx + (x0 as f32) * step_bx;
        let by = tl_by + (y as f32) * step_by;
        let byi = by.floor() as i32;
        if byi < 0 || byi > max_by {
            continue;
        }
        let fy = by - (byi as f32);
        let row_b0 = (byi as usize) * bw;
        let row_b1 = row_b0 + bw;
        for x in x0..x1 {
            let bxi = bx.floor() as i32;
            if bxi >= 0 && bxi <= max_bx {
                let fx = bx - (bxi as f32);
                let bxi_u = bxi as usize;
                let p00 = base[row_b0 + bxi_u] as f32;
                let p10 = base[row_b0 + bxi_u + 1] as f32;
                let p01 = base[row_b1 + bxi_u] as f32;
                let p11 = base[row_b1 + bxi_u + 1] as f32;
                let top = p00 + (p10 - p00) * fx;
                let bot = p01 + (p11 - p01) * fx;
                let bv = (top + (bot - top) * fy).round().clamp(0.0, 255.0) as u8;
                if bv < 5 {
                    black_count += 1;
                }
                let qv = match ch {
                    1 => row[x as usize],
                    _ => {
                        let i = (x as usize) * ch;
                        // BT.601 快速整数灰度（BGR/BGRA 通道顺序）
                        ((row[i] as u32 * 29 + row[i + 1] as u32 * 150 + row[i + 2] as u32 * 77)
                            >> 8) as u8
                    }
                };
                q_buf.push(qv);
                b_buf.push(bv);
                sum_q += qv as i32;
                sum_b += bv as i32;
            }
            bx += step_bx;
        }
    }

    let count = q_buf.len();
    if count < 64 || black_count * 5 > count {
        return true;
    }
    let shift = (sum_q - sum_b) / (count as i32);
    let mut bad_count = 0usize;
    for (&qv, &bv) in q_buf.iter().zip(b_buf.iter()) {
        if (qv as i32 - bv as i32 - shift).abs() >= 26 {
            bad_count += 1;
        }
    }
    bad_count * 100 < count * 12
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_gray_for_bigmap_converts_bgr_and_bgra_and_rejects_invalid_channels() {
        let mut buf = Mat::default();
        let gray = Mat::new_rows_cols_with_default(8, 8, core::CV_8UC1, core::Scalar::all(42.0))
            .unwrap();
        assert_eq!(to_gray_for_bigmap(&gray, &mut buf).unwrap().channels(), 1);

        let bgr = Mat::new_rows_cols_with_default(
            8,
            8,
            core::CV_8UC3,
            core::Scalar::new(50.0, 100.0, 150.0, 0.0),
        )
        .unwrap();
        assert_eq!(to_gray_for_bigmap(&bgr, &mut buf).unwrap().channels(), 1);

        let bgra = Mat::new_rows_cols_with_default(
            8,
            8,
            core::CV_8UC4,
            core::Scalar::new(50.0, 100.0, 150.0, 255.0),
        )
        .unwrap();
        assert_eq!(to_gray_for_bigmap(&bgra, &mut buf).unwrap().channels(), 1);
    }

    #[test]
    fn inspect_bigmap_ui_visible_matches_bool_and_reports_ratios() {
        let small =
            Mat::new_rows_cols_with_default(16, 16, core::CV_8UC3, core::Scalar::all(0.0)).unwrap();
        let small_check = BigMapSiftMatcher::inspect_bigmap_ui_visible(&small);
        assert!(small_check.visible);
        assert_eq!(
            small_check.visible,
            BigMapSiftMatcher::is_bigmap_ui_visible(&small)
        );
        assert_eq!(small_check.bl_gear, -1.0);

        let dark =
            Mat::new_rows_cols_with_default(1080, 1920, core::CV_8UC3, core::Scalar::all(0.0))
                .unwrap();
        let dark_check = BigMapSiftMatcher::inspect_bigmap_ui_visible(&dark);
        assert!(!dark_check.visible);
        assert_eq!(
            dark_check.visible,
            BigMapSiftMatcher::is_bigmap_ui_visible(&dark)
        );
        assert_eq!(dark_check.bl_gear, 0.0);
        assert_eq!(dark_check.tr_close, 0.0);
        assert_eq!(dark_check.br_switch, 0.0);

        let white =
            Mat::new_rows_cols_with_default(1080, 1920, core::CV_8UC3, core::Scalar::all(240.0))
                .unwrap();
        let white_check = BigMapSiftMatcher::inspect_bigmap_ui_visible(&white);
        assert!(!white_check.visible);
        assert_eq!(
            white_check.visible,
            BigMapSiftMatcher::is_bigmap_ui_visible(&white)
        );
        assert!((white_check.bl_gear - 1.0).abs() < 1e-5);
        assert!((white_check.tr_close - 1.0).abs() < 1e-5);
        assert!((white_check.br_switch - 1.0).abs() < 1e-5);

        // 模拟顶部防沉迷横幅盖住右上关闭按钮（bl_gear≈0.37, br_switch≈0.38, tr_close≈0.85）：必须判定为真大地图
        let mut with_banner =
            Mat::new_rows_cols_with_default(1080, 1920, core::CV_8UC3, core::Scalar::all(30.0))
                .unwrap();
        let cream = core::Scalar::new(210.0, 225.0, 235.0, 0.0);
        // bl_gear (24..70, 1008..1054) 填充约 37%（17/46 行）
        Mat::roi_mut(&mut with_banner, Rect::new(24, 1008, 46, 17))
            .unwrap()
            .set_to(&cream, &core::no_array())
            .unwrap();
        // br_switch (1822..1872, 986..1036) 填充约 38%（19/50 行）
        Mat::roi_mut(&mut with_banner, Rect::new(1822, 986, 50, 19))
            .unwrap()
            .set_to(&cream, &core::no_array())
            .unwrap();
        // 顶部防沉迷横幅覆盖右上 tr_close (1822..1868, 28..74) 达 ~85%
        Mat::roi_mut(&mut with_banner, Rect::new(1822, 28, 46, 39))
            .unwrap()
            .set_to(&cream, &core::no_array())
            .unwrap();
        let banner_check = BigMapSiftMatcher::inspect_bigmap_ui_visible(&with_banner);
        assert!(
            banner_check.visible,
            "top anti-addiction banner must not break bigmap UI precheck: {banner_check:?}"
        );
    }

    #[test]
    fn validate_rotated_bigmap_corners_handles_rotations_and_rejects_bad_aspect() {
        let coord = TeyvatCoordTransform::default();
        for &deg in &[0.0f64, 25.0, -30.0, 90.0, 180.0] {
            let pose = Similarity2D {
                tx: 2200.0,
                ty: 1400.0,
                scale: 1.0,
                rotation_rad: deg.to_radians(),
                inliers: 24,
            };
            let geom = validate_rotated_bigmap_corners(
                pose,
                480,
                270,
                1920,
                1080,
                coord,
                BIGMAP_256_SCALE_TO_2048,
                100.0,
                60.0,
            )
            .unwrap_or_else(|e| panic!("failed for deg={deg}: {e}"));
            assert!((geom.scale - 1.0).abs() < 1e-4, "deg={deg} scale={}", geom.scale);
            assert!((geom.zoom - 2.361).abs() < 1e-3, "deg={deg} zoom={}", geom.zoom);
        }

        let tiny = Similarity2D {
            tx: 2200.0,
            ty: 1400.0,
            scale: 0.02,
            rotation_rad: 0.0,
            inliers: 10,
        };
        assert!(
            validate_rotated_bigmap_corners(
                tiny,
                480,
                270,
                1920,
                1080,
                coord,
                BIGMAP_256_SCALE_TO_2048,
                100.0,
                60.0,
            )
            .is_err()
        );
    }

    #[test]
    fn bigmap_pose_tracking_rotation_dark_rescue_and_reset_if_assets_present() {
        let dir = crate::assets::teyvat_map_dir_override().unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("..")
                .join("..")
                .join("assets")
                .join("Map")
                .join("Teyvat")
        });
        if !dir.join("Teyvat_0_256_SIFT.kp.bin").is_file() || !dir.join("Teyvat_0_256.png").is_file() {
            return;
        }

        let mut matcher = BigMapSiftMatcher::load_teyvat_256(&dir).unwrap();
        assert!(matcher.ensure_fast_index_loaded().unwrap());

        let full_256 = imread(&*dir.join("Teyvat_0_256.png").to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        if full_256.rows() < 4864 {
            return;
        }
        // 从蒙德区域裁取 1080p 缩放帧，测试正常全局、追踪快路、平移、旋转、暗图、缩放跳变回退及零对比度报错
        let make_frame = |cx: f64, cy: f64, scale_256: f64, rot_deg: f64, luma_scale: f64| -> Mat {
            let mut dst = Mat::default();
            let rad = rot_deg.to_radians();
            let (sin_t, cos_t) = rad.sin_cos();
            let qcx = 959.5f64;
            let qcy = 539.5f64;
            let s = scale_256 * 0.25;
            // warp_affine 逆映射: map = cx + s * R(rot) * (q - q_center)
            // 即 dst(q) = src(a*qx - b*qy + tx, b*qx + a*qy + ty)
            let a = s * cos_t;
            let b = s * sin_t;
            let tx = cx - (a * qcx - b * qcy);
            let ty = cy - (b * qcx + a * qcy);
            let m_arr = [a, -b, tx, b, a, ty];
            let m_base = Mat::from_slice(&m_arr).unwrap();
            let m = m_base.reshape(1, 2).unwrap();
            imgproc::warp_affine(
                &full_256,
                &mut dst,
                &m,
                Size::new(1920, 1080),
                imgproc::INTER_LINEAR | imgproc::WARP_INVERSE_MAP,
                core::BORDER_CONSTANT,
                core::Scalar::all(0.0),
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )
            .unwrap();
            if (luma_scale - 1.0).abs() > 1e-3 {
                let mut dark = Mat::default();
                dst.convert_to(&mut dark, core::CV_8UC1, luma_scale, 0.0).unwrap();
                dark
            } else {
                dst
            }
        };

        fn wrap_view(m: &Mat) -> crate::ImageView<'_> {
            crate::ImageView {
                data: m.data_bytes().unwrap(),
                width: m.cols() as u32,
                height: m.rows() as u32,
                stride: m.step1(0).unwrap(),
                format: crate::ImageFormat::Gray8,
            }
        }

        // 1. 全局定位 (zoom ≈ 2.361)
        let f1 = make_frame(2520.0, 660.0, 1.0, 0.0, 1.0);
        let p1 = matcher.locate_big_map_pose_view(wrap_view(&f1)).unwrap();
        let (gt1_x, gt1_y) = matcher.coord_transform().image_to_game(2520.0 * 8.0, 660.0 * 8.0);
        assert!((p1.rect.game_center_x - gt1_x).abs() < 4.0 && (p1.rect.game_center_y - gt1_y).abs() < 4.0);
        assert!((p1.zoom - 2.361).abs() < 0.1);
        assert!(p1.rotation_deg.abs() < 1.5);

        // 2. 时序追踪（平移 + 轻微缩放）
        let f2 = make_frame(2545.0, 680.0, 1.10, 0.0, 1.0);
        let p2 = matcher.locate_big_map_pose_view(wrap_view(&f2)).unwrap();
        let (gt2_x, gt2_y) = matcher.coord_transform().image_to_game(2545.0 * 8.0, 680.0 * 8.0);
        assert_eq!(p2.match_source, BigMapMatchSource::DenseTracking);
        assert!((p2.rect.game_center_x - gt2_x).abs() < 4.0 && (p2.rect.game_center_y - gt2_y).abs() < 4.0);
        assert!(p2.rect.inliers >= 16);

        // 3. 缩放跳变（> 1.6x）自动清追踪并全局重定位
        let f3 = make_frame(2560.0, 690.0, 2.20, 0.0, 1.0);
        let p3 = matcher.locate_big_map_pose_view(wrap_view(&f3)).unwrap();
        assert_ne!(p3.match_source, BigMapMatchSource::DenseTracking);
        let (gt3_x, gt3_y) = matcher.coord_transform().image_to_game(2560.0 * 8.0, 690.0 * 8.0);
        assert!((p3.rect.game_center_x - gt3_x).abs() < 8.0 && (p3.rect.game_center_y - gt3_y).abs() < 8.0);

        // 4. 无状态旋转定位（θ = 22°）
        matcher.reset_tracking();
        let f4 = make_frame(2520.0, 660.0, 1.0, 22.0, 1.0);
        let p4 = matcher.locate_big_map_pose_stateless_view(wrap_view(&f4)).unwrap();
        assert!((p4.rect.game_center_x - gt1_x).abs() < 6.0 && (p4.rect.game_center_y - gt1_y).abs() < 6.0);
        assert!((p4.rotation_deg - 22.0).abs() < 2.0, "rot={}", p4.rotation_deg);

        // 5. 暗图救援（mean_luma < 60）
        let f5 = make_frame(2520.0, 660.0, 1.0, 0.0, 0.25);
        let p5 = matcher.locate_big_map_pose_stateless_view(wrap_view(&f5)).unwrap();
        assert!((p5.rect.game_center_x - gt1_x).abs() < 6.0 && (p5.rect.game_center_y - gt1_y).abs() < 6.0);

        // 6. 零对比度退化帧必须返回 Err 且清空 prev_match
        let _ = matcher.locate_big_map_pose_view(wrap_view(&f1)).unwrap();
        assert!(matcher.prev_match.is_some());
        let flat = Mat::new_rows_cols_with_default(1080, 1920, core::CV_8UC1, core::Scalar::all(128.0)).unwrap();
        assert!(matcher.locate_big_map_pose_view(wrap_view(&flat)).is_err());
        assert!(matcher.prev_match.is_none());

        // 7. 模拟 teyvat_seq 10 帧连续平移+缩放序列，验证全部后续帧命中 DenseTracking
        matcher.reset_tracking();
        let mut sx = 2500.0f64;
        let mut sy = 650.0f64;
        let mut sz = 2.20f64;
        for step in 0..10 {
            let fs = make_frame(sx, sy, sz / 2.361, 0.0, 1.0);
            let ps = matcher.locate_big_map_pose_view(wrap_view(&fs)).unwrap();
            let (gx, gy) = matcher.coord_transform().image_to_game((sx as f32) * 8.0, (sy as f32) * 8.0);
            let err = (ps.rect.game_center_x - gx).hypot(ps.rect.game_center_y - gy);
            assert!(err < 4.0, "step={step} err={err:.2}");
            if step > 0 {
                assert_eq!(ps.match_source, BigMapMatchSource::DenseTracking, "step={step} missed DenseTracking");
            }
            sx += 18.0;
            sy += 12.0;
            sz += 0.10;
        }
    }

    #[test]
    fn bigmap_patch_clean_bilinear_handles_tone_shift_icons_and_missing_tiles() {
        let (bw, bh) = (256usize, 256usize);
        let mut base = vec![120u8; bw * bh];
        for y in 0..bh {
            for x in 0..bw {
                // Smooth terrain gradient
                base[y * bw + x] = (90 + ((x * 40) / bw) + ((y * 30) / bh)) as u8;
            }
        }
        // Darken frame by -26 gray levels (matches real game vs Teyvat_0_256.png tone offset)
        let (fw, fh) = (320u32, 240u32);
        let mut bgra = vec![0u8; (fw * fh * 4) as usize];
        for y in 0..fh as usize {
            for x in 0..fw as usize {
                let g = base[y * bw / fh as usize * bw + x * bw / fw as usize].saturating_sub(26);
                let i = (y * fw as usize + x) * 4;
                bgra[i] = g;
                bgra[i + 1] = g;
                bgra[i + 2] = g;
                bgra[i + 3] = 255;
            }
        }
        let step_bx = bw as f32 / fw as f32;
        let step_by = bh as f32 / fh as f32;
        let mut q_buf = Vec::new();
        let mut b_buf = Vec::new();

        // 1. Clean terrain with global -26 brightness offset -> clean (true)
        let view_clean = crate::ImageView::try_new(
            &bgra,
            fw,
            fh,
            (fw * 4) as usize,
            crate::ImageFormat::Bgra32,
        )
        .unwrap();
        assert!(is_bigmap_patch_clean_bilinear(
            &base, bw, bh, view_clean, 0.0, 0.0, step_bx, step_by, 120, 120, 24, &mut q_buf, &mut b_buf
        ));

        // 2. Draw a bright icon square (24x24) over (120, 120) -> dirty (false)
        for y in 108..132 {
            for x in 108..132 {
                let i = (y * fw as usize + x) * 4;
                bgra[i] = 250;
                bgra[i + 1] = 250;
                bgra[i + 2] = 250;
            }
        }
        let view_icon = crate::ImageView::try_new(
            &bgra,
            fw,
            fh,
            (fw * 4) as usize,
            crate::ImageFormat::Bgra32,
        )
        .unwrap();
        assert!(!is_bigmap_patch_clean_bilinear(
            &base, bw, bh, view_icon, 0.0, 0.0, step_bx, step_by, 120, 120, 24, &mut q_buf, &mut b_buf
        ));

        // 3. Missing black tile in base map (>20% zero) -> bypassed (true)
        let black_base = vec![0u8; bw * bh];
        assert!(is_bigmap_patch_clean_bilinear(
            &black_base, bw, bh, view_icon, 0.0, 0.0, step_bx, step_by, 120, 120, 24, &mut q_buf, &mut b_buf
        ));
    }
}
