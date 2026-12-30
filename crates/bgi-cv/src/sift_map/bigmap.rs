use std::path::Path;

use opencv::core::{self, KeyPoint, Mat, MatTraitConst, MatTraitConstManual, Point2f, Rect, Size, Vector};
use opencv::features2d::{Feature2DTrait, SIFT};
use opencv::imgproc::{self, CLAHE, INTER_AREA};
use opencv::prelude::{CLAHETrait, KeyPointTraitConst, MatTrait};

use crate::CvError;
use super::coord::{BIGMAP_256_SCALE_TO_2048, TeyvatCoordTransform};
use super::hivf::{
    DEFAULT_ANGLE_TOL_U8, HIvfIndex, SIFT_DIM, angle_deg_to_u8, quantize_f32_rows_to_u7_into,
};
use super::{
    fit_translation_scale_ransac, infer_teyvat_coord_transform, load_descriptors_png_u8,
    load_keypoints_with_angle_bin,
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

pub struct BigMapSiftMatcher {
    sift: opencv::core::Ptr<SIFT>,
    sift_clahe: opencv::core::Ptr<SIFT>,
    clahe: opencv::core::Ptr<CLAHE>,
    ui_mask_480x270: Mat,
    hivf: HIvfIndex,
    train_pts: Vec<Point2f>,
    #[cfg(test)]
    pub(super) train_desc: Mat,
    coord: TeyvatCoordTransform,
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
            sift,
            sift_clahe,
            clahe,
            ui_mask_480x270,
            hivf,
            train_pts,
            #[cfg(test)]
            train_desc: train_desc_u8,
            coord,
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
        })
    }

    pub fn keypoint_count(&self) -> usize {
        self.train_pts.len()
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

    /// 零拷贝视图入口：执行大地图 SIFT 定位并返回视口范围。
    pub fn locate_big_map_rect_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<BigMapRectMatch, CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map_rect(m))
    }

    /// 零拷贝视图入口：执行大地图 SIFT 定位并返回中心坐标与内点数。
    pub fn locate_big_map_view(
        &mut self,
        frame: crate::ImageView<'_>,
    ) -> Result<(f32, f32, usize), CvError> {
        crate::with_mat_view(frame, |m| self.locate_big_map(m))
    }

    /// Big-map SIFT match with projected viewport bounds in Genshin world coordinates.
    pub(crate) fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
        let frame_width = frame_bgr_or_gray.cols().max(1) as u32;
        let frame_height = frame_bgr_or_gray.rows().max(1) as u32;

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

        // 仅在 16:9 完整游戏视口启用静态 UI 掩膜（1080p 下为精确 480x270，零额外缩放分配）
        let active_mask: Option<&Mat> = if res_w == 480 && res_h == 270 {
            Some(&self.ui_mask_480x270)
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
            Some(&self.scaled_mask_buf)
        } else {
            None
        };

        let mean_luma = core::mean(&self.resized_buf, &core::no_array())
            .map(|s| s[0])
            .unwrap_or(128.0);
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

    /// Locates big-map screenshot (grayscale or BGR) and returns `(game_x, game_y)` plus `inliers`.
    pub(crate) fn locate_big_map(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<(f32, f32, usize), CvError> {
        let m = self.locate_big_map_rect(frame_bgr_or_gray)?;
        Ok((m.game_center_x, m.game_center_y, m.inliers))
    }
}

/// 经真实 1080p 大地图失败帧校准的 `480×270` 静态 UI 掩膜（覆盖 16.4% 视口，砍掉 28%~91% HUD 废点）。
fn build_bigmap_ui_mask_480x270() -> Result<Mat, CvError> {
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
}
