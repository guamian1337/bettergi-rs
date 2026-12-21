use std::path::Path;

use opencv::geometry::{RANSAC, find_homography};
use opencv::core::{self, DMatch, KeyPoint, Mat, MatTraitConst, Point2f, Size, Vector};
use opencv::features2d::{Feature2DTrait, FlannBasedMatcher, SIFT};
use opencv::imgproc::{self, INTER_AREA};
use opencv::prelude::{DescriptorMatcherTrait, DescriptorMatcherTraitConst, KeyPointTraitConst, MatTraitConstManual};

use crate::CvError;
use super::coord::{BIGMAP_256_SCALE_TO_2048, TeyvatCoordTransform};
use super::{infer_teyvat_coord_transform, load_descriptors_png_u8, load_keypoint_points_bin};

pub struct BigMapSiftMatcher {
    sift: opencv::core::Ptr<SIFT>,
    matcher: opencv::core::Ptr<FlannBasedMatcher>,
    train_pts: Vec<Point2f>,
    #[cfg(test)]
    pub(super) train_desc: Mat,
    coord: TeyvatCoordTransform,
}

impl BigMapSiftMatcher {
    pub fn load_teyvat_256(map_dir: impl AsRef<Path>) -> Result<Self, CvError> {
        let dir = map_dir.as_ref();
        let kp_path = dir.join("Teyvat_0_256_SIFT.kp.bin");
        let desc_path = dir.join("Teyvat_0_256_SIFT.mat.png");
        let train_pts = load_keypoint_points_bin(kp_path)?;
        let train_desc_u8 = load_descriptors_png_u8(desc_path)?;
        let coord = infer_teyvat_coord_transform(dir, &train_pts);

        let sift = SIFT::create(0, 3, 0.04, 10.0, 1.6, false)?;
        let mut matcher = FlannBasedMatcher::create()?;
        let mut train_desc_f32 = Mat::default();
        train_desc_u8.convert_to(&mut train_desc_f32, core::CV_32FC1, 1.0, 0.0)?;
        let mut train_vec = Vector::<Mat>::new();
        train_vec.push(train_desc_f32);
        matcher.add(&train_vec)?;
        matcher.train()?;
        drop(train_vec);

        Ok(Self {
            sift,
            matcher,
            train_pts,
            #[cfg(test)]
            train_desc: train_desc_u8,
            coord,
        })
    }

    pub fn keypoint_count(&self) -> usize {
        self.train_pts.len()
    }

    pub fn coord_transform(&self) -> TeyvatCoordTransform {
        self.coord
    }

    /// Counts reference SIFT keypoints inside the projected 1080p viewport centered at `(center_x, center_y)`.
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
        let (img_cx, img_cy) = self.coord.game_to_image(center_x, center_y);
        let cx = img_cx / BIGMAP_256_SCALE_TO_2048;
        let cy = img_cy / BIGMAP_256_SCALE_TO_2048;
        let half_w =
            (960.0 * zoom / map_scale_factor) * self.coord.block_scale_to_1024 / BIGMAP_256_SCALE_TO_2048;
        let half_h =
            (540.0 * zoom / map_scale_factor) * self.coord.block_scale_to_1024 / BIGMAP_256_SCALE_TO_2048;
        let min_x = cx - half_w;
        let max_x = cx + half_w;
        let min_y = cy - half_h;
        let max_y = cy + half_h;
        self.train_pts
            .iter()
            .filter(|pt| pt.x >= min_x && pt.x <= max_x && pt.y >= min_y && pt.y <= max_y)
            .count()
    }

    /// Big-map SIFT match with projected viewport bounds in Genshin world coordinates.
    pub fn locate_big_map_rect(
        &mut self,
        frame_bgr_or_gray: &Mat,
    ) -> Result<BigMapRectMatch, CvError> {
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

        // Mirrors C# CaptureContent.DeriveTo1080P() + TeyvatMap.GetBigMapPosition (1/4 for 256-level SIFT map)
        let resize_scale = if frame_height >= 720 {
            (1080.0 / frame_height as f64) * 0.25
        } else {
            0.25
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
                "大地图未提取到 SIFT 特征点 (src={frame_width}x{frame_height}, resized={res_w}x{res_h})"
            )));
        }

        let mut knn_matches = Vector::<Vector<DMatch>>::new();
        self.matcher
            .knn_match_def(&query_desc, &mut knn_matches, 2)?;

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
        let h_mat = find_homography(&src_pts, &dst_pts, RANSAC, 3.0, &mut mask, 2000, 0.995)?;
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
