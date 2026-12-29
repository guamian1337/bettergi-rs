use opencv::core::{
    self, BORDER_CONSTANT, CMP_EQ, CMP_LT, CV_8UC1, CV_8UC3, CV_32F, Mat, MatTraitConst,
    MatTraitConstManual, Point, Point2f, Rect, Scalar, Size, Vector,
};
use opencv::imgproc::{
    self, CHAIN_APPROX_SIMPLE, COLOR_BGR2GRAY, COLOR_BGR2HSV, COLOR_GRAY2BGR,
    INTER_LINEAR, MORPH_CLOSE, MORPH_ELLIPSE, MORPH_OPEN,
    RETR_EXTERNAL, THRESH_BINARY, WARP_POLAR_LINEAR,
};
use opencv::prelude::{MatExprTraitConst, MatTrait};

use crate::CvError;

pub const MINIMAP_SIZE: i32 = 156;
const TPL_OUT_RAD: f32 = 75.0;
const TPL_INN_RAD: f32 = 19.0;
const THETA_LENGTH: usize = 360;
const ORIENT_SCALE: usize = 2;
const SCALED_LENGTH: usize = THETA_LENGTH * ORIENT_SCALE;
const TANGENT_STEP_PX: f32 = 1.5;
const RESIDUAL_SIGMA: f32 = 7.0;
const MIN_PURITY: f32 = 0.25;
const MIN_VALID_WEIGHT: f32 = 0.35;
const SINGLE_SIDE_WEIGHT: f32 = 0.15;
const GENERATIVE_CONSISTENCY_WEIGHT: f32 = 0.25;
const GEN_INNER_RADIUS: f32 = 65.0;
const VIOLATION_ALPHA_SCALE: f32 = 0.90;
const VIOLATION_PENALTY_SCALE: f32 = 100.0;
const GRAY_BINS: usize = 32;
const LUT_SIZE: usize = 256;
const LUT_SCALE: f32 = 4.0;
const SMOOTH_KERNEL: [f32; 5] = [0.15, 0.20, 0.30, 0.20, 0.15];

const ALPHA_PARAMS1: [f32; 13] = [
    18.632, 20.157, 24.093, 34.617, 38.566, 41.94, 47.654, 51.087, 58.561, 63.925, 67.759, 71.77,
    75.214,
];

fn linear_spaced(a: f32, b: f32, n: usize, endpoint: bool) -> Vec<f32> {
    if n == 0 {
        return Vec::new();
    }
    let denom = if endpoint && n > 1 {
        (n - 1) as f32
    } else {
        n as f32
    };
    (0..n).map(|i| a + (b - a) * (i as f32) / denom).collect()
}

fn alpha1_lut_value(v: f32) -> f32 {
    let idx = match ALPHA_PARAMS1.binary_search_by(|p| p.total_cmp(&v)) {
        Ok(i) | Err(i) => i,
    };
    (229 + idx).min(255) as f32
}

fn apply_mask_inplace_buf(
    input_f32: &mut Mat,
    mask: &Mat,
    bkg: Scalar,
    sub: &mut Mat,
    div: &mut Mat,
) -> Result<(), CvError> {
    core::subtract(input_f32, &bkg, sub, &core::no_array(), -1)?;
    core::divide2(sub, mask, div, 255.0, CV_32F)?;
    core::add(div, &bkg, input_f32, &core::no_array(), -1)?;
    Ok(())
}

pub struct MaskCalculator {
    alpha_mask1: Mat,
    alpha_mask2: Mat,
    radius_u8: Mat,
    angle_u8: Mat,
    circle_mask: Mat,
    kernel2: Mat,
    kernel5: Mat,
    out_mat_f: Mat,
    out_mask: Mat,
    mask_sub_buf: Mat,
    mask_div_buf: Mat,
}

impl MaskCalculator {
    pub fn new() -> Result<Self, CvError> {
        let x_arr = linear_spaced(
            -(MINIMAP_SIZE as f32) / 2.0,
            (MINIMAP_SIZE as f32) / 2.0,
            MINIMAP_SIZE as usize,
            false,
        );
        let x_base = Mat::from_slice(&x_arr)?;
        let x_row = x_base.reshape(1, 1)?;
        let x_mat = core::repeat(&x_row, MINIMAP_SIZE, 1)?;
        let mut y_mat = Mat::default();
        core::transpose(&x_mat, &mut y_mat)?;
        let mut radius_f = Mat::default();
        let mut angle_f = Mat::default();
        core::cart_to_polar(&x_mat, &y_mat, &mut radius_f, &mut angle_f, true)?;

        let mut radius_u8 = Mat::default();
        radius_f.convert_to(&mut radius_u8, CV_8UC1, 1.0, 0.0)?;

        let mut angle_half = Mat::default();
        core::divide2(&angle_f, &Scalar::all(2.0), &mut angle_half, 1.0, -1)?;
        let mut angle_u8 = Mat::default();
        angle_half.convert_to(&mut angle_u8, CV_8UC1, 1.0, 0.0)?;

        let lut_data1: Vec<u8> = (0..256).map(|v| alpha1_lut_value(v as f32) as u8).collect();
        let lut_data2: Vec<u8> = (0..256)
            .map(|v| (137.0 + 1.43 * (v as f64)).min(255.0) as u8)
            .collect();
        let lut1_base = Mat::from_slice(&lut_data1)?;
        let lut1 = lut1_base.reshape(1, 1)?;
        let lut2_base = Mat::from_slice(&lut_data2)?;
        let lut2 = lut2_base.reshape(1, 1)?;

        let mut alpha1_gray = Mat::default();
        let mut alpha2_gray = Mat::default();
        core::lut(&radius_u8, &lut1, &mut alpha1_gray)?;
        core::lut(&radius_u8, &lut2, &mut alpha2_gray)?;

        let mut alpha_mask1 = Mat::default();
        let mut alpha_mask2 = Mat::default();
        imgproc::cvt_color(
            &alpha1_gray,
            &mut alpha_mask1,
            COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        imgproc::cvt_color(
            &alpha2_gray,
            &mut alpha_mask2,
            COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;

        let mut circle_mask = Mat::zeros(MINIMAP_SIZE, MINIMAP_SIZE, CV_8UC1)?.to_mat()?;
        imgproc::circle(
            &mut circle_mask,
            Point::new(MINIMAP_SIZE / 2, MINIMAP_SIZE / 2),
            MINIMAP_SIZE / 2,
            Scalar::all(255.0),
            -1,
            imgproc::LINE_8,
            0,
        )?;

        let kernel2 = Mat::ones(2, 2, CV_8UC1)?.to_mat()?;
        let kernel5 =
            imgproc::get_structuring_element(MORPH_ELLIPSE, Size::new(5, 5), Point::new(-1, -1))?;
        let out_mat_f = Mat::zeros(MINIMAP_SIZE, MINIMAP_SIZE, core::CV_32FC3)?.to_mat()?;
        let out_mask = Mat::zeros(MINIMAP_SIZE, MINIMAP_SIZE, CV_8UC1)?.to_mat()?;

        Ok(Self {
            alpha_mask1,
            alpha_mask2,
            radius_u8,
            angle_u8,
            circle_mask,
            kernel2,
            kernel5,
            out_mat_f,
            out_mask,
            mask_sub_buf: Mat::default(),
            mask_div_buf: Mat::default(),
        })
    }

    /// 零拷贝视角识别快速路径：仅计算图标掩膜，不克隆 `src` / `out_mask`、不做 `CV_32FC3` 转换。
    fn process1_and_predict(
        &mut self,
        bgr: &Mat,
        co_calc: &CameraOrientationCalculator,
    ) -> Result<(f32, f32), CvError> {
        let off = (bgr.cols() - MINIMAP_SIZE).max(0) / 2;
        let roi = Mat::roi(bgr, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE))?;
        let roi_mat = roi.try_clone()?;
        self.create_icon_mask(&roi_mat)?;
        co_calc.predict_rotation(&roi_mat, &self.out_mask)
    }

    pub(crate) fn process1(&mut self, bgr: &Mat) -> Result<(Mat, Mat), CvError> {
        let off = (bgr.cols() - MINIMAP_SIZE).max(0) / 2;
        let roi = Mat::roi(bgr, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE))?;
        let src = roi.try_clone()?;
        src.convert_to(&mut self.out_mat_f, core::CV_32FC3, 1.0, 0.0)?;
        self.create_icon_mask(&src)?;
        Ok((src, self.out_mask.try_clone()?))
    }

    pub(crate) fn process2(&mut self, angle: f32) -> Result<(Mat, Mat), CvError> {
        let mut sector_mask = self.alpha_mask2.try_clone()?;
        // 保留浮点精度，避免 angle.round() 平白吃掉 ±0.5°（约 1/3 接缝预算）。
        let a = angle as f64;
        imgproc::ellipse(
            &mut sector_mask,
            Point::new(MINIMAP_SIZE / 2, MINIMAP_SIZE / 2),
            Size::new(MINIMAP_SIZE, MINIMAP_SIZE),
            0.0,
            a + 45.5,
            a + 314.5,
            Scalar::new(255.0, 255.0, 255.0, 0.0),
            -1,
            imgproc::LINE_8,
            0,
        )?;

        apply_mask_inplace_buf(
            &mut self.out_mat_f,
            &sector_mask,
            Scalar::all(255.0),
            &mut self.mask_sub_buf,
            &mut self.mask_div_buf,
        )?;
        apply_mask_inplace_buf(
            &mut self.out_mat_f,
            &self.alpha_mask1,
            Scalar::all(0.0),
            &mut self.mask_sub_buf,
            &mut self.mask_div_buf,
        )?;

        let mut out_mat = Mat::default();
        self.out_mat_f.convert_to(&mut out_mat, CV_8UC3, 1.0, 0.0)?;

        let mut inv_mask = Mat::default();
        core::bitwise_not(&self.out_mask, &mut inv_mask, &core::no_array())?;
        self.out_mask = inv_mask;

        self.create_bg_mask(&out_mat)?;

        let mut final_mask = Mat::default();
        core::bitwise_and(
            &self.circle_mask,
            &self.out_mask,
            &mut final_mask,
            &core::no_array(),
        )?;
        // 闵可夫斯基和接缝遮罩 w(r) = r·σ_θ + w_AA：
        // 1) 半角 ±1.5° 三角楔形覆盖外缘角度抖动；
        // 2) thickness=3 恒定像素宽覆盖抗锯齿与内圈（α2≈0.643，错分 TM_SQDIFF 能量是外圈的 75×~166×）。
        let center_px = MINIMAP_SIZE / 2;
        let center_f = center_px as f64;
        let outer_r = (MINIMAP_SIZE / 2 + 1) as f64;
        const EDGE_FEATHER_HALF_DEG: f64 = 1.5;
        for edge_deg in [a + 45.5, a - 45.5] {
            let rad_mid = edge_deg.to_radians();
            let rad1 = (edge_deg - EDGE_FEATHER_HALF_DEG).to_radians();
            let rad2 = (edge_deg + EDGE_FEATHER_HALF_DEG).to_radians();
            let wedge = Vector::<Point>::from_iter([
                Point::new(center_px, center_px),
                Point::new(
                    (center_f + rad1.cos() * outer_r).round() as i32,
                    (center_f + rad1.sin() * outer_r).round() as i32,
                ),
                Point::new(
                    (center_f + rad2.cos() * outer_r).round() as i32,
                    (center_f + rad2.sin() * outer_r).round() as i32,
                ),
            ]);
            imgproc::fill_convex_poly(
                &mut final_mask,
                &wedge,
                Scalar::all(0.0),
                imgproc::LINE_8,
                0,
            )?;
            imgproc::line(
                &mut final_mask,
                Point::new(center_px, center_px),
                Point::new(
                    (center_f + rad_mid.cos() * outer_r).round() as i32,
                    (center_f + rad_mid.sin() * outer_r).round() as i32,
                ),
                Scalar::all(0.0),
                3,
                imgproc::LINE_8,
                0,
            )?;
        }
        self.out_mask = final_mask.try_clone()?;
        Ok((out_mat, final_mask))
    }

    fn create_icon_mask(&mut self, bgr: &Mat) -> Result<(), CvError> {
        let mut ch = Vector::<Mat>::new();
        core::split(bgr, &mut ch)?;
        let (b, g, r) = (ch.get(0)?, ch.get(1)?, ch.get(2)?);

        let mut rg_max = Mat::default();
        let mut cmax = Mat::default();
        core::max(&r, &g, &mut rg_max)?;
        core::max(&rg_max, &b, &mut cmax)?;

        let mut rg_min = Mat::default();
        let mut cmin = Mat::default();
        core::min(&r, &g, &mut rg_min)?;
        core::min(&rg_min, &b, &mut cmin)?;

        let mut eq_mask = Mat::default();
        core::compare(&cmax, &cmin, &mut eq_mask, CMP_EQ)?;
        let mut range_mask = Mat::default();
        core::in_range(
            &cmax,
            &Scalar::all(50.0),
            &Scalar::all(127.0),
            &mut range_mask,
        )?;
        core::bitwise_and(&range_mask, &eq_mask, &mut self.out_mask, &core::no_array())?;

        let mut diff = Mat::default();
        core::subtract(&cmax, &cmin, &mut diff, &core::no_array(), -1)?;
        let mut inv_cmax = Mat::default();
        core::subtract(
            &Scalar::all(255.0),
            &cmax,
            &mut inv_cmax,
            &core::no_array(),
            -1,
        )?;
        let mut inv_div = Mat::default();
        core::divide2(&inv_cmax, &Scalar::all(6.0), &mut inv_div, 1.0, -1)?;
        let mut min_diff = Mat::default();
        core::min(&inv_div, &diff, &mut min_diff)?;
        let mut denom = Mat::default();
        core::add(
            &min_diff,
            &Scalar::all(10.0),
            &mut denom,
            &core::no_array(),
            -1,
        )?;

        cmax.set_to(&Scalar::all(255.0), &self.out_mask)?;
        let mut ratio = Mat::default();
        core::divide2(&cmax, &denom, &mut ratio, 10.0, -1)?;

        let mut thresh = Mat::default();
        imgproc::threshold(&ratio, &mut thresh, 200.0, 255.0, THRESH_BINARY)?;
        let mut dilated = Mat::default();
        imgproc::dilate(
            &thresh,
            &mut dilated,
            &self.kernel5,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        imgproc::morphology_ex(
            &dilated,
            &mut self.out_mask,
            MORPH_CLOSE,
            &self.kernel5,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        Ok(())
    }

    fn create_bg_mask(&mut self, bgr: &Mat) -> Result<(), CvError> {
        let mut temp = Mat::default();
        core::in_range(
            bgr,
            &Scalar::new(165.0, 165.0, 55.0, 0.0),
            &Scalar::new(180.0, 180.0, 75.0, 0.0),
            &mut temp,
        )?;
        let mut opened = Mat::default();
        imgproc::morphology_ex(
            &temp,
            &mut opened,
            MORPH_OPEN,
            &self.kernel2,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            Scalar::default(),
        )?;
        if core::count_non_zero(&opened)? == 0 {
            return Ok(());
        }

        let mut min_dist = [255u8; 256];
        let mask_bytes = opened.data_bytes()?;
        let angle_bytes = self.angle_u8.data_bytes()?;
        let radius_bytes = self.radius_u8.data_bytes()?;
        let total = (MINIMAP_SIZE * MINIMAP_SIZE) as usize;
        for i in 0..total {
            if mask_bytes[i] == 255 {
                let a = angle_bytes[i] as usize;
                let r = radius_bytes[i];
                if min_dist[a] > r {
                    min_dist[a] = r;
                }
            }
        }

        let lut_base = Mat::from_slice(&min_dist)?;
        let lut = lut_base.reshape(1, 1)?;
        let mut lut_out = Mat::default();
        core::lut(&self.angle_u8, &lut, &mut lut_out)?;
        let mut radius_lt = Mat::default();
        core::compare(&self.radius_u8, &lut_out, &mut radius_lt, CMP_LT)?;

        let mut temp1 = Mat::default();
        core::in_range(bgr, &Scalar::all(100.0), &Scalar::all(255.0), &mut temp1)?;
        let mut combined = self.out_mask.try_clone()?;
        core::bitwise_or(&temp1, &radius_lt, &mut combined, &self.out_mask)?;
        self.out_mask = combined;
        Ok(())
    }
}

#[derive(Clone, Copy)]
struct RingSample {
    y: u8,
    x: u8,
    ym: u8,
    xm: u8,
    yp: u8,
    xp: u8,
    theta_bin: u16,
    ux: f32,
    uy: f32,
    one_minus_alpha: f32,
    white_alpha: f32,
    weight_norm: f32,
    inner_weight_norm: f32,
    alpha1_inv_scale: f32,
    inv_one_minus_alpha_scaled: f32,
}

/// 小地图视角物理边界识别器（移植自 PR #4024 `PredictRotationCartesian`）。
/// 纯 Rust 栈上计算：零 OpenCV 调用、零每帧堆分配，修复雪地/亮白区域视角识别失败。
pub struct CameraOrientationCalculator {
    samples: Vec<RingSample>,
    exp_lut: [f32; LUT_SIZE],
}

impl CameraOrientationCalculator {
    pub fn new() -> Result<Self, CvError> {
        let center = (MINIMAP_SIZE as f32) / 2.0;
        let rad_to_deg = 180.0 / std::f32::consts::PI;

        let mut raw = Vec::with_capacity(18_000);
        let mut bin_weight_sum = [0.0f32; THETA_LENGTH];
        let mut bin_inner_weight_sum = [0.0f32; THETA_LENGTH];

        for y in 1..(MINIMAP_SIZE - 1) {
            let dy = (y as f32) - center;
            for x in 1..(MINIMAP_SIZE - 1) {
                let dx = (x as f32) - center;
                let r = (dx * dx + dy * dy).sqrt();
                if !(TPL_INN_RAD..=TPL_OUT_RAD).contains(&r) {
                    continue;
                }

                let mut angle_deg = dy.atan2(dx) * rad_to_deg;
                if angle_deg < 0.0 {
                    angle_deg += 360.0;
                }
                let mut bin = angle_deg as usize;
                if bin >= THETA_LENGTH {
                    bin -= THETA_LENGTH;
                }

                let inv_r = 1.0 / r;
                let ux = dx * inv_r;
                let uy = dy * inv_r;
                let tx = -uy * TANGENT_STEP_PX;
                let ty = ux * TANGENT_STEP_PX;

                let max_idx = (MINIMAP_SIZE - 1) as f32;
                let xm = ((x as f32) - tx).round().clamp(0.0, max_idx) as u8;
                let ym = ((y as f32) - ty).round().clamp(0.0, max_idx) as u8;
                let xp = ((x as f32) + tx).round().clamp(0.0, max_idx) as u8;
                let yp = ((y as f32) + ty).round().clamp(0.0, max_idx) as u8;

                let oma = ((137.0 + 1.43 * r) / 255.0).clamp(0.0, 1.0);
                let alpha = 1.0 - oma;
                let wa = 255.0 * alpha;

                let w = alpha.powf(1.5) * inv_r;
                let w_in = if r <= GEN_INNER_RADIUS { inv_r } else { 0.0 };
                let a1_val = alpha1_lut_value(r);
                let a1_inv = 255.0 / a1_val;

                bin_weight_sum[bin] += w;
                bin_inner_weight_sum[bin] += w_in;

                raw.push((
                    y as u8, x as u8, ym, xm, yp, xp, bin as u16, ux, uy, oma, wa, w, w_in, a1_inv,
                ));
            }
        }

        let mut samples = Vec::with_capacity(raw.len());
        for (y, x, ym, xm, yp, xp, bin, ux, uy, oma, wa, w, w_in, a1_inv) in raw {
            let denom = bin_weight_sum[bin as usize].max(1e-6);
            let inner_denom = bin_inner_weight_sum[bin as usize].max(1e-6);
            samples.push(RingSample {
                y,
                x,
                ym,
                xm,
                yp,
                xp,
                theta_bin: bin,
                ux,
                uy,
                one_minus_alpha: oma,
                white_alpha: wa,
                weight_norm: w / denom,
                inner_weight_norm: w_in / inner_denom,
                alpha1_inv_scale: a1_inv,
                inv_one_minus_alpha_scaled: a1_inv / oma.max(0.1),
            });
        }

        let inv_two_sigma_sq = 1.0 / (2.0 * RESIDUAL_SIGMA * RESIDUAL_SIGMA);
        let mut exp_lut = [0.0f32; LUT_SIZE];
        for (i, slot) in exp_lut.iter_mut().enumerate() {
            let e = (i as f32) / LUT_SCALE;
            *slot = (-e * e * inv_two_sigma_sq).exp();
        }

        Ok(Self { samples, exp_lut })
    }

    pub(crate) fn predict_rotation(&self, src: &Mat, mask: &Mat) -> Result<(f32, f32), CvError> {
        let channels = src.channels() as usize;
        if src.empty()
            || src.rows() < MINIMAP_SIZE
            || src.cols() < MINIMAP_SIZE
            || src.depth() != core::CV_8U
            || channels < 3
        {
            return Ok((0.0, 0.0));
        }

        let has_mask = !mask.empty()
            && mask.rows() >= MINIMAP_SIZE
            && mask.cols() >= MINIMAP_SIZE
            && mask.typ() == CV_8UC1;

        let src_stride = src.mat_step()[0];
        let mask_stride = if has_mask { mask.mat_step()[0] } else { 0 };
        let src_rows = src.rows() as usize;
        let src_cols = src.cols() as usize;
        let src_min_row = src_cols * channels;
        let src_ptr = src.data();
        if src_ptr.is_null() || src_stride < src_min_row {
            return Ok((0.0, 0.0));
        }
        let src_valid_len = (src_rows - 1) * src_stride + src_min_row;
        let src_bytes: &[u8] = unsafe { std::slice::from_raw_parts(src_ptr, src_valid_len) };
        let mask_bytes: &[u8] = if has_mask {
            let mask_rows = mask.rows() as usize;
            let mask_cols = mask.cols() as usize;
            let mask_ptr = mask.data();
            if mask_ptr.is_null() || mask_stride < mask_cols {
                return Ok((0.0, 0.0));
            }
            let mask_valid_len = (mask_rows - 1) * mask_stride + mask_cols;
            unsafe { std::slice::from_raw_parts(mask_ptr, mask_valid_len) }
        } else {
            &[]
        };

        let mut score_l = [0.0f32; THETA_LENGTH];
        let mut score_r = [0.0f32; THETA_LENGTH];
        let mut valid_weights = [0.0f32; THETA_LENGTH];
        let mut viol = [0.0f32; THETA_LENGTH];
        let mut gen_ray = [0.0f32; THETA_LENGTH];
        let mut hist_out = [0.0f32; GRAY_BINS];
        let mut hist_in = [0.0f32; GRAY_BINS];

        let lut = &self.exp_lut;
        let lut_scale_div3 = LUT_SCALE / 3.0;

#[derive(Clone, Copy)]
struct InnerVote {
    theta_bin: u16,
    b_out: u8,
    b_in: u8,
    inner_weight: f32,
}

thread_local! {
    static INNER_VOTES_SCRATCH: std::cell::RefCell<Vec<InnerVote>> = const { std::cell::RefCell::new(Vec::new()) };
}

        #[inline(always)]
        #[allow(clippy::too_many_arguments)]
        fn accumulate_passes(
            samples: &[RingSample],
            lut: &[f32; LUT_SIZE],
            lut_scale_div3: f32,
            src_bytes: &[u8],
            src_stride: usize,
            channels: usize,
            mask_bytes: &[u8],
            mask_stride: usize,
            has_mask: bool,
            score_l: &mut [f32; THETA_LENGTH],
            score_r: &mut [f32; THETA_LENGTH],
            valid_weights: &mut [f32; THETA_LENGTH],
            viol: &mut [f32; THETA_LENGTH],
            gen_ray: &mut [f32; THETA_LENGTH],
            hist_out: &mut [f32; GRAY_BINS],
            hist_in: &mut [f32; GRAY_BINS],
            inner_votes: &mut Vec<InnerVote>,
        ) {
            inner_votes.clear();
            inner_votes.reserve(samples.len());
            // Pass 1: 物理下界违背度 + 1D 逆 Alpha 直方图 + 切向边缘梯度打分（同时缓存 Pass 2 所需的有效内圈投票）
            for s in samples {
                let bin = s.theta_bin as usize;
                let sy = s.y as usize;
                let sx = s.x as usize;
                let center_off = sy * src_stride + sx * channels;
                let cb = src_bytes[center_off] as f32;
                let cg = src_bytes[center_off + 1] as f32;
                let cr = src_bytes[center_off + 2] as f32;

                if s.inner_weight_norm > 0.0
                    && (!has_mask || mask_bytes[sy * mask_stride + sx] == 0)
                {
                    let gray_raw = 0.114 * cb + 0.587 * cg + 0.299 * cr;
                    let v_out = (gray_raw * s.alpha1_inv_scale).clamp(0.0, 255.0);
                    let v_in = (gray_raw - s.white_alpha) * s.inv_one_minus_alpha_scaled;

                    let min_c = cb.min(cg).min(cr);
                    let min_c_out = (min_c * s.alpha1_inv_scale).clamp(0.0, 255.0);
                    let min_expected = s.white_alpha * VIOLATION_ALPHA_SCALE;
                    if min_c_out < min_expected {
                        viol[bin] +=
                            ((min_expected - min_c_out) * (1.0 / 255.0)) * s.inner_weight_norm;
                    }

                    let b_out = ((v_out * (1.0 / 8.0)) as usize).min(GRAY_BINS - 1);
                    hist_out[b_out] += s.inner_weight_norm;
                    let cached_b_in = if v_in >= 0.0 {
                        let b_in = ((v_in * (1.0 / 8.0)) as usize).min(GRAY_BINS - 1);
                        hist_in[b_in] += s.inner_weight_norm;
                        b_in as u8
                    } else {
                        u8::MAX
                    };
                    let cached_b_out = if v_out > 250.0 {
                        u8::MAX
                    } else {
                        b_out as u8
                    };
                    inner_votes.push(InnerVote {
                        theta_bin: s.theta_bin,
                        b_out: cached_b_out,
                        b_in: cached_b_in,
                        inner_weight: s.inner_weight_norm,
                    });
                }

                let ym = s.ym as usize;
                let xm = s.xm as usize;
                let yp = s.yp as usize;
                let xp = s.xp as usize;
                if has_mask
                    && (mask_bytes[ym * mask_stride + xm] != 0
                        || mask_bytes[yp * mask_stride + xp] != 0)
                {
                    continue;
                }

                let w = s.weight_norm;
                valid_weights[bin] += w;

                let left_off = center_off - channels;
                let right_off = center_off + channels;
                let up_off = center_off - src_stride;
                let down_off = center_off + src_stride;

                let gx = ((src_bytes[right_off] as i32)
                    + ((src_bytes[right_off + 1] as i32) << 1)
                    + (src_bytes[right_off + 2] as i32)
                    - (src_bytes[left_off] as i32)
                    - ((src_bytes[left_off + 1] as i32) << 1)
                    - (src_bytes[left_off + 2] as i32)) as f32;
                let gy = ((src_bytes[down_off] as i32)
                    + ((src_bytes[down_off + 1] as i32) << 1)
                    + (src_bytes[down_off + 2] as i32)
                    - (src_bytes[up_off] as i32)
                    - ((src_bytes[up_off + 1] as i32) << 1)
                    - (src_bytes[up_off + 2] as i32)) as f32;

                let gt = -gx * s.uy + gy * s.ux;
                let gr = gx * s.ux + gy * s.uy;
                let gt2 = gt * gt;
                let denom = gt2 + gr * gr + 1e-4;
                if gt2 < MIN_PURITY * denom {
                    continue;
                }

                let off_m = ym * src_stride + xm * channels;
                let off_p = yp * src_stride + xp * channels;
                let bm = src_bytes[off_m] as f32;
                let gm = src_bytes[off_m + 1] as f32;
                let rm = src_bytes[off_m + 2] as f32;
                let bp = src_bytes[off_p] as f32;
                let gp = src_bytes[off_p + 1] as f32;
                let rp = src_bytes[off_p + 2] as f32;

                let e0 = ((bp - bm).abs() + (gp - gm).abs() + (rp - rm).abs()) * lut_scale_div3;
                let idx0 = e0 as usize;
                let p0 = if idx0 < LUT_SIZE { lut[idx0] } else { 0.0 };

                let oma = s.one_minus_alpha;
                let wa = s.white_alpha;
                if gt > 0.0 {
                    let e_l = ((bp - (oma * bm + wa)).abs()
                        + (gp - (oma * gm + wa)).abs()
                        + (rp - (oma * rm + wa)).abs())
                        * lut_scale_div3;
                    let idx_l = e_l as usize;
                    let p_l = if idx_l < LUT_SIZE { lut[idx_l] } else { 0.0 };
                    if p_l > p0 {
                        let purity = gt2 / denom;
                        score_l[bin] += (p_l - p0) * purity * w;
                    }
                } else {
                    let e_r = ((bm - (oma * bp + wa)).abs()
                        + (gm - (oma * gp + wa)).abs()
                        + (rm - (oma * rp + wa)).abs())
                        * lut_scale_div3;
                    let idx_r = e_r as usize;
                    let p_r = if idx_r < LUT_SIZE { lut[idx_r] } else { 0.0 };
                    if p_r > p0 {
                        let purity = gt2 / denom;
                        score_r[bin] += (p_r - p0) * purity * w;
                    }
                }
            }

            // Pass 2: 顺序消费 Pass 1 缓存的 1D 32-bin 逆 Alpha 投票（零图像/掩膜访存）
            for v in inner_votes.iter() {
                let vote = if v.b_in == u8::MAX {
                    -1.0
                } else if v.b_out == u8::MAX {
                    0.5
                } else {
                    let p_out = hist_out[v.b_out as usize];
                    let p_in = hist_in[v.b_in as usize];
                    (p_in - p_out) / (p_in + p_out + 1e-3)
                };
                gen_ray[v.theta_bin as usize] += vote * v.inner_weight;
            }
        }

        INNER_VOTES_SCRATCH.with(|cell| {
            let mut inner_votes = cell.borrow_mut();
            if channels == 3 {
                accumulate_passes(
                    &self.samples,
                    lut,
                    lut_scale_div3,
                    src_bytes,
                    src_stride,
                    3,
                    mask_bytes,
                    mask_stride,
                    has_mask,
                    &mut score_l,
                    &mut score_r,
                    &mut valid_weights,
                    &mut viol,
                    &mut gen_ray,
                    &mut hist_out,
                    &mut hist_in,
                    &mut inner_votes,
                );
            } else if channels == 4 {
                accumulate_passes(
                    &self.samples,
                    lut,
                    lut_scale_div3,
                    src_bytes,
                    src_stride,
                    4,
                    mask_bytes,
                    mask_stride,
                    has_mask,
                    &mut score_l,
                    &mut score_r,
                    &mut valid_weights,
                    &mut viol,
                    &mut gen_ray,
                    &mut hist_out,
                    &mut hist_in,
                    &mut inner_votes,
                );
            } else {
                accumulate_passes(
                    &self.samples,
                    lut,
                    lut_scale_div3,
                    src_bytes,
                    src_stride,
                    channels,
                    mask_bytes,
                    mask_stride,
                    has_mask,
                    &mut score_l,
                    &mut score_r,
                    &mut valid_weights,
                    &mut viol,
                    &mut gen_ray,
                    &mut hist_out,
                    &mut hist_in,
                    &mut inner_votes,
                );
            }
        });

        if has_mask {
            for t in 0..THETA_LENGTH {
                let inv_denom = 1.0 / valid_weights[t].max(MIN_VALID_WEIGHT);
                score_l[t] *= inv_denom;
                score_r[t] *= inv_denom;
            }
        }

        let mut viol_prefix = [0.0f32; THETA_LENGTH * 2 + 1];
        let mut gen_prefix = [0.0f32; THETA_LENGTH * 2 + 1];
        for i in 0..(THETA_LENGTH * 2) {
            let idx = if i >= THETA_LENGTH {
                i - THETA_LENGTH
            } else {
                i
            };
            viol_prefix[i + 1] = viol_prefix[i] + viol[idx];
            gen_prefix[i + 1] = gen_prefix[i] + gen_ray[idx];
        }

        let mut sector_gen = [0.0f32; THETA_LENGTH];
        let mut g_min = f32::INFINITY;
        let mut g_max = f32::NEG_INFINITY;
        for t in 0..THETA_LENGTH {
            let start = (t + THETA_LENGTH - 44) % THETA_LENGTH;
            let g_val = (gen_prefix[start + 89] - gen_prefix[start]) * (1.0 / 89.0);
            sector_gen[t] = g_val;
            if g_val < g_min {
                g_min = g_val;
            }
            if g_val > g_max {
                g_max = g_val;
            }
        }
        let inv_gen_span = 1.0 / (g_max - g_min).max(0.15);

        let mut edge_360 = [0.0f32; THETA_LENGTH];
        for t in 0..THETA_LENGTH {
            let idx_l = (t + THETA_LENGTH - 45) % THETA_LENGTH;
            let idx_r = (t + 45) % THETA_LENGTH;
            let start = (t + THETA_LENGTH - 44) % THETA_LENGTH;
            let sector_viol = (viol_prefix[start + 89] - viol_prefix[start]) * (1.0 / 89.0);
            let gen_norm = ((sector_gen[t] - g_min) * inv_gen_span).clamp(0.0, 1.0);
            let l = score_l[idx_l];
            let r = score_r[idx_r];
            edge_360[t] = ((l * r).sqrt()
                + SINGLE_SIDE_WEIGHT * (l + r)
                + GENERATIVE_CONSISTENCY_WEIGHT * gen_norm)
                * (-VIOLATION_PENALTY_SCALE * sector_viol).exp();
        }

        // Catmull-Rom 2 倍循环上采样到 0.5° 网格
        let mut edge_scaled = [0.0f32; SCALED_LENGTH];
        for i in 0..THETA_LENGTH {
            let im1 = if i == 0 { THETA_LENGTH - 1 } else { i - 1 };
            let ip1 = if i + 1 == THETA_LENGTH { 0 } else { i + 1 };
            let ip2 = (i + 2) % THETA_LENGTH;
            edge_scaled[i * 2] = edge_360[i];
            edge_scaled[i * 2 + 1] =
                (-edge_360[im1] + 9.0 * edge_360[i] + 9.0 * edge_360[ip1] - edge_360[ip2]) * 0.0625;
        }

        let mut smoothed = [0.0f32; SCALED_LENGTH];
        let mut max_idx = 0usize;
        let mut max_val = f32::NEG_INFINITY;
        for i in 0..SCALED_LENGTH {
            let mut s = 0.0f32;
            for (k, &kw) in SMOOTH_KERNEL.iter().enumerate() {
                let j = (i + SCALED_LENGTH + k - 2) % SCALED_LENGTH;
                s += edge_scaled[j] * kw;
            }
            smoothed[i] = s;
            if s > max_val {
                max_val = s;
                max_idx = i;
            }
        }

        let left_idx = if max_idx == 0 {
            SCALED_LENGTH - 1
        } else {
            max_idx - 1
        };
        let right_idx = if max_idx + 1 == SCALED_LENGTH {
            0
        } else {
            max_idx + 1
        };
        let ym = smoothed[left_idx];
        let y0 = max_val;
        let yp = smoothed[right_idx];
        let quad_denom = ym - 2.0 * y0 + yp;
        let delta = if quad_denom.abs() > 1e-6 {
            (0.5 * (ym - yp) / quad_denom).clamp(-0.5, 0.5)
        } else {
            0.0
        };

        let mut degree = ((max_idx as f32) + delta) / (ORIENT_SCALE as f32);
        if degree < 0.0 {
            degree += 360.0;
        } else if degree >= 360.0 {
            degree -= 360.0;
        }

        let mean_smoothed = smoothed.iter().sum::<f32>() / (SCALED_LENGTH as f32);
        let dominance = if max_val > 0.06 {
            (max_val / (max_val + mean_smoothed * 2.0 + 1e-4)) * 0.6
        } else {
            0.0
        };
        let confidence = max_val.max(dominance).clamp(0.0, 1.0);
        Ok((degree, confidence))
    }
}

/// Fallback orientation estimator mirroring `CameraOrientationFromGia.cs`.
pub(crate) fn compute_camera_gia_fallback(minimap_bgr: &Mat) -> Result<f32, CvError> {
    let mut gray = Mat::default();
    if minimap_bgr.channels() == 3 {
        imgproc::cvt_color(
            minimap_bgr,
            &mut gray,
            COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
    } else {
        gray = minimap_bgr.try_clone()?;
    }

    let mut blurred = Mat::default();
    imgproc::gaussian_blur(
        &gray,
        &mut blurred,
        Size::new(3, 3),
        0.0,
        0.0,
        BORDER_CONSTANT,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;

    let center = Point2f::new(blurred.cols() as f32 / 2.0, blurred.rows() as f32 / 2.0);
    let mut polar = Mat::default();
    imgproc::warp_polar(
        &blurred,
        &mut polar,
        Size::new(360, 360),
        center,
        360.0,
        INTER_LINEAR | WARP_POLAR_LINEAR,
    )?;

    let polar_roi = Mat::roi(&polar, Rect::new(10, 0, 70, polar.rows()))?;
    let mut rot = Mat::default();
    core::rotate(&polar_roi, &mut rot, core::ROTATE_90_COUNTERCLOCKWISE)?;

    let mut scharr = Mat::default();
    imgproc::scharr(&rot, &mut scharr, CV_32F, 1, 0, 1.0, 0.0, BORDER_CONSTANT)?;
    let arr = scharr.data_typed::<f32>()?;

    let mut left = [0i32; 360];
    let mut right = [0i32; 360];
    for idx in find_peaks(arr, false) {
        left[idx % 360] += 1;
    }
    for idx in find_peaks(arr, true) {
        right[idx % 360] += 1;
    }

    let mut left2 = [0i32; 360];
    let mut right2 = [0i32; 360];
    for i in 0..360 {
        left2[i] = (left[i] - right[i]).max(0);
        right2[i] = (right[i] - left[i]).max(0);
    }

    let mut sum = [0i32; 360];
    for shift in -2i32..=2 {
        let w = 3 - shift.abs();
        for i in 0..360 {
            let ri = ((i as i32 - (-90 + shift)).rem_euclid(360)) as usize;
            sum[i] += left2[i] * right2[ri] * w / 3;
        }
    }

    let mut result = [0i32; 360];
    for shift in -2i32..=2 {
        let w = 3 - shift.abs();
        for (i, result_i) in result.iter_mut().enumerate() {
            let si = ((i as i32 - shift).rem_euclid(360)) as usize;
            *result_i += sum[si] * w / 3;
        }
    }

    let max_index = result
        .iter()
        .enumerate()
        .max_by_key(|&(_, &v)| v)
        .map(|(i, _)| i)
        .unwrap_or(0);
    let mut angle = (max_index + 45) as f32;
    if angle > 360.0 {
        angle -= 360.0;
    }
    Ok(angle)
}

fn find_peaks(arr: &[f32], negate: bool) -> Vec<usize> {
    let mut peaks = Vec::new();
    for i in 1..arr.len().saturating_sub(1) {
        let prev = if negate { -arr[i - 1] } else { arr[i - 1] };
        let cur = if negate { -arr[i] } else { arr[i] };
        let next = if negate { -arr[i + 1] } else { arr[i + 1] };
        if cur > prev && cur > next && cur > 100.0 {
            peaks.push(i);
        }
    }
    peaks
}

/// 零拷贝视图入口：计算小地图角色三角箭头朝向（度）。
pub fn compute_character_orientation_view(
    minimap: crate::ImageView<'_>,
) -> Result<Option<i32>, CvError> {
    crate::with_mat_view(minimap, compute_character_orientation)
}

/// Computes player character triangle arrow direction in degrees (mirroring `CharacterOrientation.cs`).
pub(crate) fn compute_character_orientation(minimap_bgr: &Mat) -> Result<Option<i32>, CvError> {
    let mut ch = Vector::<Mat>::new();
    core::split(minimap_bgr, &mut ch)?;
    let b = ch.get(0)?;
    let r = ch.get(2)?;

    let mut mask_b = Mat::default();
    let mut mask_r = Mat::default();
    core::in_range(&b, &Scalar::all(250.0), &Scalar::all(255.0), &mut mask_b)?;
    core::in_range(&r, &Scalar::all(0.0), &Scalar::all(10.0), &mut mask_r)?;
    let mut and_mat = Mat::default();
    core::bitwise_and(&mask_b, &mask_r, &mut and_mat, &core::no_array())?;

    let mut contours = Vector::<Vector<Point>>::new();
    imgproc::find_contours(
        &and_mat,
        &mut contours,
        RETR_EXTERNAL,
        CHAIN_APPROX_SIMPLE,
        Point::default(),
    )?;
    if contours.is_empty() {
        return Ok(None);
    }

    let mut max_rect = Rect::default();
    let mut max_idx = 0usize;
    for i in 0..contours.len() {
        let box_r = opencv::geometry::bounding_rect(&contours.get(i)?)?;
        if box_r.width * box_r.height > max_rect.width * max_rect.height {
            max_rect = box_r;
            max_idx = i;
        }
    }
    if max_rect.width <= 0 || max_rect.height <= 0 {
        return Ok(None);
    }

    let max_contour = contours.get(max_idx)?;
    let perimeter = opencv::geometry::arc_length(&max_contour, true)?;
    let mut approx = Vector::<Point>::new();
    opencv::geometry::approx_poly_dp(&max_contour, &mut approx, 0.08 * perimeter, true)?;
    if approx.len() != 3 {
        return Ok(None);
    }

    let crop = Mat::roi(minimap_bgr, max_rect)?;
    let mut hsv = Mat::default();
    imgproc::cvt_color(
        &crop,
        &mut hsv,
        COLOR_BGR2HSV,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;
    let mut hsv_thresh = Mat::default();
    core::in_range(
        &hsv,
        &Scalar::new(93.0, 155.0, 170.0, 0.0),
        &Scalar::new(255.0, 255.0, 255.0, 0.0),
        &mut hsv_thresh,
    )?;

    let mut max_black = 0;
    let mut best_angle = None;
    for i in 0..3 {
        let p0 = approx.get(i)?;
        let p1 = approx.get((i + 1) % 3)?;
        let target = approx.get((i + 2) % 3)?;
        let mid = Point::new((p0.x + p1.x) / 2, (p0.y + p1.y) / 2);

        let local_mid = Point::new(mid.x - max_rect.x, mid.y - max_rect.y);
        let local_target = Point::new(target.x - max_rect.x, target.y - max_rect.y);
        let black_count = count_dark_pixels_on_line(&hsv_thresh, local_mid, local_target)?;
        if black_count > max_black {
            max_black = black_count;
            let rad = ((target.y - mid.y) as f64).atan2((target.x - mid.x) as f64);
            best_angle = Some((rad * 180.0 / std::f64::consts::PI) as i32);
        }
    }

    Ok(best_angle)
}

fn count_dark_pixels_on_line(thresh_u8: &Mat, p0: Point, p1: Point) -> Result<i32, CvError> {
    let steps = (p1.x - p0.x).abs().max((p1.y - p0.y).abs()).max(1);
    let mut count = 0;
    for s in 0..=steps {
        let t = s as f32 / steps as f32;
        let x = ((p0.x as f32) + (p1.x - p0.x) as f32 * t).round() as i32;
        let y = ((p0.y as f32) + (p1.y - p0.y) as f32 * t).round() as i32;
        if x < 0 || y < 0 || x >= thresh_u8.cols() || y >= thresh_u8.rows() {
            break;
        }
        if *thresh_u8.at_2d::<u8>(y, x)? == 255 {
            break;
        }
        count += 1;
    }
    Ok(count)
}

pub struct MiniMapPreprocessor {
    mask_calc: MaskCalculator,
    co_calc: CameraOrientationCalculator,
}

impl MiniMapPreprocessor {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            mask_calc: MaskCalculator::new()?,
            co_calc: CameraOrientationCalculator::new()?,
        })
    }

    pub(crate) fn predict_rotation_with_confidence(
        &mut self,
        minimap_bgr: &Mat,
    ) -> Result<(f32, f32), CvError> {
        self.mask_calc
            .process1_and_predict(minimap_bgr, &self.co_calc)
    }

    /// 零拷贝视图入口：计算小地图镜头朝向及置信度。
    pub fn compute_camera_orientation_view(
        &mut self,
        minimap: crate::ImageView<'_>,
    ) -> Result<(f32, f32), CvError> {
        crate::with_mat_view(minimap, |m| self.compute_camera_orientation(m))
    }

    pub(crate) fn compute_camera_orientation(&mut self, minimap_bgr: &Mat) -> Result<(f32, f32), CvError> {
        let (angle, conf) = self.predict_rotation_with_confidence(minimap_bgr)?;
        if conf < 0.2 {
            let fallback = compute_camera_gia_fallback(minimap_bgr)?;
            tracing::debug!(
                target: "bgi::vision",
                primary_angle = angle,
                primary_conf = conf,
                fallback_angle = fallback,
                "camera orientation low confidence; using GIA fallback"
            );
            Ok((fallback, conf))
        } else {
            Ok((angle, conf))
        }
    }

    pub(crate) fn get_minimap_and_mask(
        &mut self,
        minimap_bgr: &Mat,
    ) -> Result<(Mat, Mat, f32, f32), CvError> {
        let (out_mat, out_mask, raw_angle, conf, _) =
            self.get_minimap_and_mask_with_prior(minimap_bgr, None)?;
        Ok((out_mat, out_mask, raw_angle, conf))
    }

    /// 带可选视角先验的小地图预处理：返回 `(out_mat, out_mask, raw_angle, conf, used_prior)`。
    /// 严格分离 `raw_angle`（保留原始视觉观测创新量）与 `process2` 实际使用的反混合角，
    /// 防止调用方用先验角覆盖 `last_angle` 时间戳导致无限续命自激锁死。
    pub(crate) fn get_minimap_and_mask_with_prior(
        &mut self,
        minimap_bgr: &Mat,
        angle_prior: Option<f32>,
    ) -> Result<(Mat, Mat, f32, f32, bool), CvError> {
        let (src, mask) = self.mask_calc.process1(minimap_bgr)?;
        let (raw_angle, conf) = self.co_calc.predict_rotation(&src, &mask)?;
        let (effective_angle, used_prior) = if let Some(prior) = angle_prior
            && conf < 0.25
        {
            let err = ((raw_angle - prior + 540.0).rem_euclid(360.0) - 180.0).abs();
            if err > 35.0 {
                (prior.rem_euclid(360.0), true)
            } else {
                (raw_angle, false)
            }
        } else {
            (raw_angle, false)
        };
        let (out_mat, out_mask) = self.mask_calc.process2(effective_angle)?;
        Ok((out_mat, out_mask, raw_angle, conf, used_prior))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn predict_rotation_handles_bottom_edge_non_continuous_roi() {
        let calc = CameraOrientationCalculator::new().expect("calc init");
        let rows = MINIMAP_SIZE as usize;
        let cols = MINIMAP_SIZE as usize;
        let src_row_bytes = cols * 3;
        let src_stride = src_row_bytes + 64;
        // Exact tight allocation for a bottom-edge ROI: trailing padding after the last row does NOT exist.
        let src_buf = vec![110u8; (rows - 1) * src_stride + src_row_bytes];
        let mask_stride = cols + 32;
        let mask_buf = vec![0u8; (rows - 1) * mask_stride + cols];
        let src_roi = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                MINIMAP_SIZE,
                MINIMAP_SIZE,
                core::CV_8UC3,
                src_buf.as_ptr() as *mut std::ffi::c_void,
                src_stride,
            )
            .unwrap()
        };
        let mask_roi = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                MINIMAP_SIZE,
                MINIMAP_SIZE,
                CV_8UC1,
                mask_buf.as_ptr() as *mut std::ffi::c_void,
                mask_stride,
            )
            .unwrap()
        };
        assert!(!src_roi.is_continuous());
        assert!(!mask_roi.is_continuous());
        let (angle, conf) = calc.predict_rotation(&src_roi, &mask_roi).unwrap();
        assert!(angle.is_finite());
        assert!(conf.is_finite());
    }
}
