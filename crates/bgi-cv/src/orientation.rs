use opencv::core::{
    self, BORDER_CONSTANT, CMP_EQ, CMP_LT, CV_8UC1, CV_8UC3, CV_32F, Mat, MatTraitConst,
    MatTraitConstManual, Point, Point2f, Rect, Scalar, Size, Vector,
};
use opencv::imgproc::{
    self, CHAIN_APPROX_SIMPLE, COLOR_BGR2GRAY, COLOR_BGR2HSV, COLOR_GRAY2BGR,
    INTER_LINEAR, MORPH_CLOSE, MORPH_ELLIPSE, MORPH_OPEN,
    RETR_EXTERNAL, THRESH_BINARY, WARP_FILL_OUTLIERS, WARP_POLAR_LINEAR,
};
use opencv::prelude::{MatExprTraitConst, MatTrait, MatTraitManual};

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

const MINIMAP_WORDS_PER_ROW: usize = (MINIMAP_SIZE as usize).div_ceil(64);
const MINIMAP_LAST_WORD_MASK: u64 = (1u64 << ((MINIMAP_SIZE as usize) % 64)) - 1;

/// `create_icon_mask` 二值阈值精确查找表（下标为 `cmax = max(b, g, r)`，值为满足 `ratio > 200` 的最小 `cmin`）。
///
/// 与原 13 步 OpenCV 逐像素算术流（`split -> max/min -> compare/in_range -> subtract/divide2/add -> set_to -> divide2 -> threshold(200)`）
/// 在全部 16,777,216 种 `(b, g, r)` 组合上严格位等价：
/// - `cmax <= 49` 或 `128..=200`：永不为真（返回 255 > cmax >= cmin）；
/// - `50..=127`：仅当 `cmin == cmax`（`eq_mask & range_mask` 将 `cmax` 置为 255）；
/// - `201..=220`：仅当 `cmin == cmax`（`denom == 10`）；
/// - `221..=240`：仅当 `cmax - cmin <= 1`（`denom <= 11`）；
/// - `241..=255`：恒为真（`inv_div <= 2 => denom <= 12 => cmax*10/12 > 200.8`）。
const ICON_THRESH_MIN_CMIN_LUT: [u8; 256] = {
    let mut lut = [255u8; 256];
    let mut cmax = 50usize;
    while cmax <= 127 {
        lut[cmax] = cmax as u8;
        cmax += 1;
    }
    cmax = 201;
    while cmax <= 220 {
        lut[cmax] = cmax as u8;
        cmax += 1;
    }
    cmax = 221;
    while cmax <= 240 {
        lut[cmax] = (cmax - 1) as u8;
        cmax += 1;
    }
    cmax = 241;
    while cmax <= 255 {
        lut[cmax] = 0;
        cmax += 1;
    }
    lut
};

type MiniMapBitRows = [[u64; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];

/// 对 156px 宽位压缩行执行 5 像素水平 OR 膨胀（越界像素为 0）。
#[inline(always)]
fn h5_or_156(row: [u64; MINIMAP_WORDS_PER_ROW]) -> [u64; MINIMAP_WORDS_PER_ROW] {
    let w0 = row[0];
    let w1 = row[1];
    let w2 = row[2];
    let o0 = (w0 << 2) | (w0 << 1) | w0 | ((w0 >> 1) | (w1 << 63)) | ((w0 >> 2) | (w1 << 62));
    let o1 = ((w1 << 2) | (w0 >> 62))
        | ((w1 << 1) | (w0 >> 63))
        | w1
        | ((w1 >> 1) | (w2 << 63))
        | ((w1 >> 2) | (w2 << 62));
    let o2 = (((w2 << 2) | (w1 >> 62)) | ((w2 << 1) | (w1 >> 63)) | w2 | (w2 >> 1) | (w2 >> 2))
        & MINIMAP_LAST_WORD_MASK;
    [o0, o1, o2]
}

/// 对 156px 宽位压缩行执行 5 像素水平 AND 腐蚀（越界像素为 0，匹配 `BORDER_CONSTANT, Scalar::default()`）。
#[inline(always)]
fn h5_and_156(row: [u64; MINIMAP_WORDS_PER_ROW]) -> [u64; MINIMAP_WORDS_PER_ROW] {
    let w0 = row[0];
    let w1 = row[1];
    let w2 = row[2];
    let a0 = (w0 << 2) & (w0 << 1) & w0 & ((w0 >> 1) | (w1 << 63)) & ((w0 >> 2) | (w1 << 62));
    let a1 = ((w1 << 2) | (w0 >> 62))
        & ((w1 << 1) | (w0 >> 63))
        & w1
        & ((w1 >> 1) | (w2 << 63))
        & ((w1 >> 2) | (w2 << 62));
    let a2 = ((w2 << 2) | (w1 >> 62)) & ((w2 << 1) | (w1 >> 63)) & w2 & (w2 >> 1) & (w2 >> 2);
    [a0, a1, a2]
}

/// 156×156 位压缩 5×5 `MORPH_ELLIPSE` 膨胀（等价于 `cv::dilate(..., kernel5, (-1,-1), 1, BORDER_CONSTANT, 0)`）。
/// 5×5 `MORPH_ELLIPSE` 掩膜为：`[0,0,1,0,0] / [1,1,1,1,1] × 3 / [0,0,1,0,0]`。
fn dilate_ellipse5_156(src: &MiniMapBitRows, h5: &mut MiniMapBitRows, dst: &mut MiniMapBitRows) {
    let n = MINIMAP_SIZE as usize;
    for y in 0..n {
        h5[y] = h5_or_156(src[y]);
    }
    for y in 0..n {
        let mut out = h5[y];
        if y >= 1 {
            let r = h5[y - 1];
            out[0] |= r[0];
            out[1] |= r[1];
            out[2] |= r[2];
        }
        if y + 1 < n {
            let r = h5[y + 1];
            out[0] |= r[0];
            out[1] |= r[1];
            out[2] |= r[2];
        }
        if y >= 2 {
            let r = src[y - 2];
            out[0] |= r[0];
            out[1] |= r[1];
            out[2] |= r[2];
        }
        if y + 2 < n {
            let r = src[y + 2];
            out[0] |= r[0];
            out[1] |= r[1];
            out[2] |= r[2];
        }
        dst[y] = out;
    }
}

/// 156×156 位压缩 5×5 `MORPH_ELLIPSE` 腐蚀（等价于 `cv::erode(..., kernel5, (-1,-1), 1, BORDER_CONSTANT, 0)`）。
fn erode_ellipse5_156(src: &MiniMapBitRows, h5: &mut MiniMapBitRows, dst: &mut MiniMapBitRows) {
    let n = MINIMAP_SIZE as usize;
    for y in 0..n {
        h5[y] = h5_and_156(src[y]);
    }
    dst[0] = [0; MINIMAP_WORDS_PER_ROW];
    dst[1] = [0; MINIMAP_WORDS_PER_ROW];
    for y in 2..(n - 2) {
        let m2 = src[y - 2];
        let m1 = h5[y - 1];
        let c0 = h5[y];
        let p1 = h5[y + 1];
        let p2 = src[y + 2];
        dst[y] = [
            m2[0] & m1[0] & c0[0] & p1[0] & p2[0],
            m2[1] & m1[1] & c0[1] & p1[1] & p2[1],
            m2[2] & m1[2] & c0[2] & p1[2] & p2[2],
        ];
    }
    dst[n - 2] = [0; MINIMAP_WORDS_PER_ROW];
    dst[n - 1] = [0; MINIMAP_WORDS_PER_ROW];
}

/// 156×156 位压缩 2×2 全 1 核 `MORPH_OPEN`（锚点 `(-1,-1)` 归一为 `(1,1)`，`BORDER_CONSTANT, Scalar::default() = 0`）。
///
/// 对应 OpenCV `morphologyEx(MORPH_OPEN, ones(2,2), anchor=(-1,-1), BORDER_CONSTANT, 0)`：
/// OpenCV 对偶数尺寸核 `erode` 与 `dilate` 均直接采用归一化锚点 `(1, 1)`（采样 `{-1, 0} × {-1, 0}`）：
/// 1. `erode`: `E[y, x] = src[y-1, x-1] & src[y-1, x] & src[y, x-1] & src[y, x]`；
/// 2. `dilate`: `D[y, x] = E[y-1, x-1] | E[y-1, x] | E[y, x-1] | E[y, x]`。
fn morph_open_rect2_156(src: &MiniMapBitRows, tmp: &mut MiniMapBitRows, dst: &mut MiniMapBitRows) -> bool {
    let n = MINIMAP_SIZE as usize;
    // Pass 1: 2x2 erode with anchor (1, 1), out-of-bounds = 0
    tmp[0] = [0; MINIMAP_WORDS_PER_ROW];
    let mut prev_h2 = [0u64; MINIMAP_WORDS_PER_ROW];
    let mut any_eroded = false;
    for y in 0..n {
        let w0 = src[y][0];
        let w1 = src[y][1];
        let w2 = src[y][2];
        let h2 = [
            w0 & (w0 << 1),
            w1 & ((w1 << 1) | (w0 >> 63)),
            w2 & ((w2 << 1) | (w1 >> 63)),
        ];
        if y >= 1 {
            let e = [
                prev_h2[0] & h2[0],
                prev_h2[1] & h2[1],
                prev_h2[2] & h2[2],
            ];
            tmp[y] = e;
            any_eroded |= (e[0] | e[1] | e[2]) != 0;
        }
        prev_h2 = h2;
    }
    if !any_eroded {
        return false;
    }
    // Pass 2: 2x2 dilate with anchor (1, 1), out-of-bounds = 0
    for y in 0..n {
        let c = tmp[y];
        let v = if y >= 1 {
            let prev = tmp[y - 1];
            [c[0] | prev[0], c[1] | prev[1], c[2] | prev[2]]
        } else {
            c
        };
        let d0 = v[0] | (v[0] << 1);
        let d1 = v[1] | ((v[1] << 1) | (v[0] >> 63));
        let d2 = (v[2] | ((v[2] << 1) | (v[1] >> 63))) & MINIMAP_LAST_WORD_MASK;
        dst[y] = [d0, d1, d2];
    }
    true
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
    sector_mask_buf: Mat,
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
        let sector_mask_buf = alpha_mask2.try_clone()?;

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
            sector_mask_buf,
            mask_sub_buf: Mat::default(),
            mask_div_buf: Mat::default(),
        })
    }

    /// 零拷贝视角识别快速路径：仅计算图标掩膜，不克隆 `src` / `out_mask`、不做 `CV_32FC3` 转换。
    fn process1_and_predict(
        &mut self,
        bgr: &Mat,
        co_calc: &CameraOrientationCalculator,
        co_scratch: &mut CameraOrientationScratch,
    ) -> Result<(f32, f32), CvError> {
        let off = (bgr.cols() - MINIMAP_SIZE).max(0) / 2;
        let roi = Mat::roi(bgr, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE))?;
        self.create_icon_mask(&roi)?;
        co_calc.predict_rotation_with_scratch(&roi, &self.out_mask, co_scratch)
    }

    /// 零克隆反混合前置路径：直接从 ROI 写入 `out_mat_f` 并计算图标掩膜及视角角，
    /// 省去 `process1` 的 73 KB `src` 与 24 KB `out_mask` 堆克隆（供 `get_minimap_and_mask_with_prior` 调用）。
    fn process1_for_process2_and_predict(
        &mut self,
        bgr: &Mat,
        co_calc: &CameraOrientationCalculator,
        co_scratch: &mut CameraOrientationScratch,
    ) -> Result<(f32, f32), CvError> {
        let off = (bgr.cols() - MINIMAP_SIZE).max(0) / 2;
        let roi = Mat::roi(bgr, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE))?;
        roi.convert_to(&mut self.out_mat_f, core::CV_32FC3, 1.0, 0.0)?;
        self.create_icon_mask(&roi)?;
        co_calc.predict_rotation_with_scratch(&roi, &self.out_mask, co_scratch)
    }

    #[allow(dead_code)]
    pub(crate) fn process1(&mut self, bgr: &Mat) -> Result<(Mat, Mat), CvError> {
        let off = (bgr.cols() - MINIMAP_SIZE).max(0) / 2;
        let roi = Mat::roi(bgr, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE))?;
        let src = roi.try_clone()?;
        src.convert_to(&mut self.out_mat_f, core::CV_32FC3, 1.0, 0.0)?;
        self.create_icon_mask(&src)?;
        Ok((src, self.out_mask.try_clone()?))
    }

    pub(crate) fn process2(&mut self, angle: f32) -> Result<(Mat, Mat), CvError> {
        self.alpha_mask2.copy_to(&mut self.sector_mask_buf)?;
        // 保留浮点精度，避免 angle.round() 平白吃掉 ±0.5°（约 1/3 接缝预算）。
        let a = angle as f64;
        imgproc::ellipse(
            &mut self.sector_mask_buf,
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
            &self.sector_mask_buf,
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

        if self.out_mask.rows() == MINIMAP_SIZE
            && self.out_mask.cols() == MINIMAP_SIZE
            && self.out_mask.typ() == CV_8UC1
            && self.out_mask.is_continuous()
        {
            for byte in self.out_mask.data_bytes_mut()? {
                *byte = !*byte;
            }
        } else {
            let mut inv_mask = Mat::default();
            core::bitwise_not(&self.out_mask, &mut inv_mask, &core::no_array())?;
            self.out_mask = inv_mask;
        }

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
        Ok((out_mat, final_mask))
    }

    fn create_icon_mask(&mut self, bgr: &(impl MatTraitConst + core::ToInputArray)) -> Result<(), CvError> {
        let channels = bgr.channels();
        if bgr.rows() == MINIMAP_SIZE
            && bgr.cols() == MINIMAP_SIZE
            && bgr.depth() == core::CV_8U
            && (channels == 3 || channels == 4)
        {
            return self.create_icon_mask_fast_156(bgr, channels as usize);
        }
        self.create_icon_mask_opencv(bgr)
    }

    /// 156×156 纯 Rust 零分配位压缩实现：与 `create_icon_mask_opencv` 严格逐像素位等价，
    /// 消除每帧 15 次 OpenCV FFI、临时 `Mat` 堆分配与 3 次 `cv::createMorphologyFilter` 构造。
    fn create_icon_mask_fast_156(
        &mut self,
        bgr: &(impl MatTraitConst + core::ToInputArray),
        channels: usize,
    ) -> Result<(), CvError> {
        let n = MINIMAP_SIZE as usize;
        let stride = bgr.mat_step()[0];
        let min_row_bytes = n * channels;
        let ptr = bgr.data();
        if ptr.is_null() || stride < min_row_bytes {
            return self.create_icon_mask_opencv(bgr);
        }
        let valid_len = (n - 1) * stride + min_row_bytes;
        let src_bytes = unsafe { std::slice::from_raw_parts(ptr, valid_len) };

        let mut bits: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        let mut any_set = false;

        if channels == 3 {
            for y in 0..n {
                let row = &src_bytes[y * stride..y * stride + min_row_bytes];
                let mut w0 = 0u64;
                let mut w1 = 0u64;
                let mut w2 = 0u64;
                for x in 0..64 {
                    let off = x * 3;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w0 |= 1u64 << x;
                    }
                }
                for x in 0..64 {
                    let off = (64 + x) * 3;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w1 |= 1u64 << x;
                    }
                }
                for x in 0..(n - 128) {
                    let off = (128 + x) * 3;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w2 |= 1u64 << x;
                    }
                }
                bits[y] = [w0, w1, w2];
                any_set |= (w0 | w1 | w2) != 0;
            }
        } else {
            for y in 0..n {
                let row = &src_bytes[y * stride..y * stride + min_row_bytes];
                let mut w0 = 0u64;
                let mut w1 = 0u64;
                let mut w2 = 0u64;
                for x in 0..64 {
                    let off = x * 4;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w0 |= 1u64 << x;
                    }
                }
                for x in 0..64 {
                    let off = (64 + x) * 4;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w1 |= 1u64 << x;
                    }
                }
                for x in 0..(n - 128) {
                    let off = (128 + x) * 4;
                    let b = row[off];
                    let g = row[off + 1];
                    let r = row[off + 2];
                    let cmax = b.max(g).max(r);
                    let cmin = b.min(g).min(r);
                    if cmin >= ICON_THRESH_MIN_CMIN_LUT[cmax as usize] {
                        w2 |= 1u64 << x;
                    }
                }
                bits[y] = [w0, w1, w2];
                any_set |= (w0 | w1 | w2) != 0;
            }
        }

        if self.out_mask.rows() != MINIMAP_SIZE
            || self.out_mask.cols() != MINIMAP_SIZE
            || self.out_mask.typ() != CV_8UC1
            || !self.out_mask.is_continuous()
        {
            self.out_mask = Mat::zeros(MINIMAP_SIZE, MINIMAP_SIZE, CV_8UC1)?.to_mat()?;
        }
        let out_bytes = self.out_mask.data_bytes_mut()?;
        if !any_set {
            out_bytes.fill(0);
            return Ok(());
        }

        let mut h5: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        let mut buf_a: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        // 等价于：dilate(thresh, K5) -> MORPH_CLOSE(K5) = dilate(K5) -> erode(K5)
        dilate_ellipse5_156(&bits, &mut h5, &mut buf_a);
        dilate_ellipse5_156(&buf_a, &mut h5, &mut bits);
        erode_ellipse5_156(&bits, &mut h5, &mut buf_a);

        for y in 0..n {
            let dst_row = &mut out_bytes[y * n..(y + 1) * n];
            let [w0, w1, w2] = buf_a[y];
            if (w0 | w1 | w2) == 0 {
                dst_row.fill(0);
                continue;
            }
            for (x, slot) in dst_row[..64].iter_mut().enumerate() {
                *slot = if (w0 >> x) & 1 != 0 { 255 } else { 0 };
            }
            for (x, slot) in dst_row[64..128].iter_mut().enumerate() {
                *slot = if (w1 >> x) & 1 != 0 { 255 } else { 0 };
            }
            for (x, slot) in dst_row[128..n].iter_mut().enumerate() {
                *slot = if (w2 >> x) & 1 != 0 { 255 } else { 0 };
            }
        }
        Ok(())
    }

    fn create_icon_mask_opencv(&mut self, bgr: &impl core::ToInputArray) -> Result<(), CvError> {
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
        if bgr.rows() == MINIMAP_SIZE
            && bgr.cols() == MINIMAP_SIZE
            && bgr.typ() == CV_8UC3
            && bgr.is_continuous()
            && self.out_mask.rows() == MINIMAP_SIZE
            && self.out_mask.cols() == MINIMAP_SIZE
            && self.out_mask.typ() == CV_8UC1
            && self.out_mask.is_continuous()
        {
            return self.create_bg_mask_fast_156(bgr);
        }
        self.create_bg_mask_opencv(bgr)
    }

    /// 156×156 纯 Rust 零分配背景未探索区掩膜计算：与 `create_bg_mask_opencv` 严格逐像素位等价，
    /// 在无未探索像素的常规帧上单遍无分支扫描即可提前返回；命中时全程无分支位运算更新掩膜，
    /// 消除 `in_range` + `MORPH_OPEN` + `compare` 开销及高噪声像素上的分支预测失误。
    fn create_bg_mask_fast_156(&mut self, bgr: &Mat) -> Result<(), CvError> {
        let n = MINIMAP_SIZE as usize;
        let total = n * n;
        let bgr_bytes = bgr.data_bytes()?;
        let bgr_pixels = bgr_bytes[..total * 3].as_chunks::<3>().0;
        let mut bits: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        let mut any_hit = 0u64;

        for (y, bit_row) in bits.iter_mut().enumerate() {
            let row = &bgr_bytes[y * n * 3..(y + 1) * n * 3];
            let mut w0 = 0u64;
            for x in 0..64 {
                let off = x * 3;
                let b = row[off];
                if (165..=180).contains(&b) {
                    let g = row[off + 1];
                    let r = row[off + 2];
                    if (165..=180).contains(&g) && (55..=75).contains(&r) {
                        w0 |= 1u64 << x;
                    }
                }
            }
            let mut w1 = 0u64;
            for x in 0..64 {
                let off = (64 + x) * 3;
                let b = row[off];
                if (165..=180).contains(&b) {
                    let g = row[off + 1];
                    let r = row[off + 2];
                    if (165..=180).contains(&g) && (55..=75).contains(&r) {
                        w1 |= 1u64 << x;
                    }
                }
            }
            let mut w2 = 0u64;
            for x in 0..(n - 128) {
                let off = (128 + x) * 3;
                let b = row[off];
                if (165..=180).contains(&b) {
                    let g = row[off + 1];
                    let r = row[off + 2];
                    if (165..=180).contains(&g) && (55..=75).contains(&r) {
                        w2 |= 1u64 << x;
                    }
                }
            }
            *bit_row = [w0, w1, w2];
            any_hit |= w0 | w1 | w2;
        }
        if any_hit == 0 {
            return Ok(());
        }

        let mut tmp: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        let mut opened: MiniMapBitRows = [[0; MINIMAP_WORDS_PER_ROW]; MINIMAP_SIZE as usize];
        if !morph_open_rect2_156(&bits, &mut tmp, &mut opened) {
            return Ok(());
        }

        let mut min_dist = [255u8; 256];
        let angle_bytes = &self.angle_u8.data_bytes()?[..total];
        let radius_bytes = &self.radius_u8.data_bytes()?[..total];
        for (y, words) in opened.iter().enumerate() {
            let row_base = y * n;
            for (word_idx, &word_val) in words.iter().enumerate() {
                let mut w = word_val;
                while w != 0 {
                    let bit = w.trailing_zeros() as usize;
                    w &= w - 1;
                    let idx = row_base + word_idx * 64 + bit;
                    let a = angle_bytes[idx] as usize;
                    min_dist[a] = min_dist[a].min(radius_bytes[idx]);
                }
            }
        }

        // 全程无分支更新掩膜：out != 0 时写 (min(b,g,r) >= 100 || r < min_dist[a]) ? 255 : 0，否则保持 0
        let out_bytes = &mut self.out_mask.data_bytes_mut()?[..total];
        for i in 0..total {
            let [b, g, r] = bgr_pixels[i];
            let in_100 = b.min(g).min(r) >= 100;
            let r_lt = radius_bytes[i] < min_dist[angle_bytes[i] as usize];
            let keep = (out_bytes[i] != 0) & (in_100 | r_lt);
            out_bytes[i] = 0u8.wrapping_sub(keep as u8);
        }
        Ok(())
    }

    fn create_bg_mask_opencv(&mut self, bgr: &Mat) -> Result<(), CvError> {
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

#[derive(Clone, Copy)]
struct InnerVote {
    theta_bin: u16,
    b_out: u8,
    b_in: u8,
    inner_weight: f32,
}

/// 可复用的视角直方图投票工作区（消除 `thread_local! RefCell` 借用检查与全局锁开销）。
#[derive(Default)]
pub(crate) struct CameraOrientationScratch {
    inner_votes: Vec<InnerVote>,
}

/// 小地图视角物理边界识别器（移植自 PR #4024 `PredictRotationCartesian`）。
/// 纯 Rust 栈上/复用缓冲计算：零 OpenCV 调用、零每帧堆分配，修复雪地/亮白区域视角识别失败。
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

    #[cfg(test)]
    pub(crate) fn predict_rotation(&self, src: &Mat, mask: &Mat) -> Result<(f32, f32), CvError> {
        let mut scratch = CameraOrientationScratch::default();
        self.predict_rotation_with_scratch(src, mask, &mut scratch)
    }

    pub(crate) fn predict_rotation_with_scratch(
        &self,
        src: &impl MatTraitConst,
        mask: &impl MatTraitConst,
        scratch: &mut CameraOrientationScratch,
    ) -> Result<(f32, f32), CvError> {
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

        let inner_votes = &mut scratch.inner_votes;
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
                inner_votes,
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
                inner_votes,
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
                inner_votes,
            );
        }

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
        let mut lr_360 = [0.0f32; THETA_LENGTH];
        let mut viol_360 = [0.0f32; THETA_LENGTH];
        for t in 0..THETA_LENGTH {
            let idx_l = (t + THETA_LENGTH - 45) % THETA_LENGTH;
            let idx_r = (t + 45) % THETA_LENGTH;
            let start = (t + THETA_LENGTH - 44) % THETA_LENGTH;
            let sector_viol = (viol_prefix[start + 89] - viol_prefix[start]) * (1.0 / 89.0);
            let gen_norm = ((sector_gen[t] - g_min) * inv_gen_span).clamp(0.0, 1.0);
            let l = score_l[idx_l];
            let r = score_r[idx_r];
            let lr = (l * r).sqrt() + SINGLE_SIDE_WEIGHT * (l + r);
            lr_360[t] = lr;
            viol_360[t] = sector_viol;
            edge_360[t] = (lr + GENERATIVE_CONSISTENCY_WEIGHT * gen_norm)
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

        // 双峰仲裁：在纯白雪地平台等场景中，无边缘的雪面会凭 `gen_norm≈1` 获得 +0.25 虚高分，
        // 与真实视角锥（高 `lr`、零 `viol`）形成接近的竞争峰，导致 180° 反复翻转。
        // 仅当存在 >=45° 分离的竞争峰（总分 >=0.35*主峰）、主峰边缘证据极弱（lr < 0.10）
        // 且物理违背度严格高于竞争峰（viol_alt < viol_best），而竞争峰具备真实边缘证据
        // （lr >= 0.08 且 >= 2.0*lr_best）时，才切回真实边缘峰；正常高置信帧与暗水/合成帧完全不变。
        let best_t = (max_idx / ORIENT_SCALE) % THETA_LENGTH;
        let best_lr = lr_360[best_t];
        let best_viol = viol_360[best_t];
        if max_val > 0.06 && best_lr < 0.10 && best_viol > 0.0 {
            let mut alt: Option<(usize, f32)> = None;
            for t in 0..THETA_LENGTH {
                let d = (t as i32 - best_t as i32)
                    .abs()
                    .min(THETA_LENGTH as i32 - (t as i32 - best_t as i32).abs());
                if d < 45 {
                    continue;
                }
                let s_t = smoothed[t * ORIENT_SCALE];
                let lr_t = lr_360[t];
                if s_t >= 0.35 * max_val
                    && lr_t >= 0.08
                    && lr_t >= best_lr * 2.0
                    && viol_360[t] < best_viol
                    && alt.is_none_or(|(_, prev_lr)| lr_t > prev_lr)
                {
                    alt = Some((t, lr_t));
                }
            }
            if let Some((alt_t, _)) = alt {
                let mut best_local_i = alt_t * ORIENT_SCALE;
                let mut best_local_s = smoothed[best_local_i];
                for off in -2i32..=2 {
                    let cand = (best_local_i as i32 + off).rem_euclid(SCALED_LENGTH as i32) as usize;
                    if smoothed[cand] > best_local_s {
                        best_local_s = smoothed[cand];
                        best_local_i = cand;
                    }
                }
                max_idx = best_local_i;
                max_val = best_local_s;
            }
        }

        // 5 点二次多项式亚像素峰值拟合（结合 3 点兜底），输出严格落于 [0.0, 360.0)
        let idx_m2 = (max_idx + SCALED_LENGTH - 2) % SCALED_LENGTH;
        let idx_m1 = if max_idx == 0 {
            SCALED_LENGTH - 1
        } else {
            max_idx - 1
        };
        let idx_p1 = if max_idx + 1 == SCALED_LENGTH {
            0
        } else {
            max_idx + 1
        };
        let idx_p2 = (max_idx + 2) % SCALED_LENGTH;
        let ym2 = smoothed[idx_m2];
        let ym1 = smoothed[idx_m1];
        let y0 = max_val;
        let yp1 = smoothed[idx_p1];
        let yp2 = smoothed[idx_p2];
        let b_coef = (-2.0 * ym2 - ym1 + yp1 + 2.0 * yp2) * 0.1;
        let a_coef = (2.0 * ym2 - ym1 - 2.0 * y0 - yp1 + 2.0 * yp2) / 14.0;
        let delta = if a_coef < -1e-6 {
            (-b_coef / (2.0 * a_coef)).clamp(-0.5, 0.5)
        } else {
            let quad_denom = ym1 - 2.0 * y0 + yp1;
            if quad_denom.abs() > 1e-6 {
                (0.5 * (ym1 - yp1) / quad_denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        };

        let degree = crate::math_loc::wrap_angle_deg_360(
            ((max_idx as f32) + delta) / (ORIENT_SCALE as f32),
        );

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
        // 必须带 WARP_FILL_OUTLIERS，否则越界极坐标像素走 BORDER_TRANSPARENT，会保留未初始化堆内存。
        INTER_LINEAR | WARP_POLAR_LINEAR | WARP_FILL_OUTLIERS,
    )?;

    let polar_roi = Mat::roi(&polar, Rect::new(10, 0, 70, polar.rows()))?;
    let mut rot = Mat::default();
    core::rotate(&polar_roi, &mut rot, core::ROTATE_90_COUNTERCLOCKWISE)?;

    let mut scharr = Mat::default();
    imgproc::scharr(&rot, &mut scharr, CV_32F, 1, 0, 1.0, 0.0, BORDER_CONSTANT)?;
    let arr = scharr.data_typed::<f32>()?;

    let mut result = [0i32; 360];
    let run_peak_match = |thresh: f32, out: &mut [i32; 360]| {
        out.fill(0);
        let mut left = [0i32; 360];
        let mut right = [0i32; 360];
        for idx in find_peaks(arr, false, thresh) {
            left[idx % 360] += 1;
        }
        for idx in find_peaks(arr, true, thresh) {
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

        for shift in -2i32..=2 {
            let w = 3 - shift.abs();
            for (i, result_i) in out.iter_mut().enumerate() {
                let si = ((i as i32 - shift).rem_euclid(360)) as usize;
                *result_i += sum[si] * w / 3;
            }
        }
    };

    run_peak_match(100.0, &mut result);
    let mut max_index = result
        .iter()
        .enumerate()
        .max_by_key(|&(_, &v)| v)
        .map(|(i, _)| i)
        .unwrap_or(0);
    if result[max_index] < 24 {
        run_peak_match(35.0, &mut result);
        max_index = result
            .iter()
            .enumerate()
            .max_by_key(|&(_, &v)| v)
            .map(|(i, _)| i)
            .unwrap_or(0);
    }

    let ym1 = result[(max_index + 359) % 360] as f32;
    let y0 = result[max_index] as f32;
    let yp1 = result[(max_index + 1) % 360] as f32;
    let denom = ym1 - 2.0 * y0 + yp1;
    let delta = if denom.abs() > 1e-3 && y0 > 0.0 {
        (0.5 * (ym1 - yp1) / denom).clamp(-0.5, 0.5)
    } else {
        0.0
    };
    let angle = crate::math_loc::wrap_angle_deg_360((max_index as f32) + delta + 45.0);
    Ok(angle)
}

fn find_peaks(arr: &[f32], negate: bool, min_thresh: f32) -> Vec<usize> {
    let mut peaks = Vec::new();
    for i in 1..arr.len().saturating_sub(1) {
        let prev = if negate { -arr[i - 1] } else { arr[i - 1] };
        let cur = if negate { -arr[i] } else { arr[i] };
        let next = if negate { -arr[i + 1] } else { arr[i + 1] };
        if cur > prev && cur > next && cur > min_thresh {
            peaks.push(i);
        }
    }
    peaks
}

/// 零拷贝视图入口：计算小地图角色三角箭头朝向（整数度，与 `compute_character_orientation_f32_view` 同一纯 Rust 算法）。
pub fn compute_character_orientation_view(
    minimap: crate::ImageView<'_>,
) -> Result<Option<i32>, CvError> {
    Ok(compute_character_orientation_f32_view(minimap)?.map(|deg| {
        let rounded = deg.round() as i32;
        if rounded <= -180 { 180 } else { rounded }
    }))
}

/// 零拷贝视图入口：计算小地图角色三角箭头亚度朝向（`(-180.0, 180.0]`）。
///
/// 采用纯 Rust `48×48` 中心 ROI 蓝箭头顶点求解器（无需 OpenCV `split` / `find_contours` / `approx_poly_dp` / `cvt_color`）：
/// 1. 扫描中心 `48×48` 区域收集蓝色前景像素（`B >= 240 && R <= 18 && G >= 140`），要求有效像素数在 `8..=900`；
/// 2. 计算质心与径向顶四分位像素（`r >= 0.72 * r_max`），结合 72-bin 径向局部峰值与等腰/暗边凹口检验，
///    确保钝角/宽底三角形与原神内凹箭头在任意旋转角下均不会发生 `±90°` 或 `180°` 翻转；
/// 3. 对选定顶点扇区内的顶四分位像素做径向加权矢量平均，输出高精度 `atan2(dy, dx)`。
pub fn compute_character_orientation_f32_view(
    minimap: crate::ImageView<'_>,
) -> Result<Option<f32>, CvError> {
    minimap
        .validate()
        .map_err(|e| CvError::InvalidImage(e.to_string()))?;
    let bpp = match minimap.format {
        crate::ImageFormat::Bgr24 => 3usize,
        crate::ImageFormat::Bgra32 => 4usize,
        crate::ImageFormat::Gray8 => {
            return Err(CvError::InvalidImage(
                "角色朝向识别需要 Bgr24 或 Bgra32 图像".into(),
            ));
        }
    };
    if minimap.width < 16 || minimap.height < 16 {
        return Ok(None);
    }

    let w = minimap.width as i32;
    let h = minimap.height as i32;
    let cx_roi = w / 2;
    let cy_roi = h / 2;
    let x0 = (cx_roi - 24).max(0) as usize;
    let y0 = (cy_roi - 24).max(0) as usize;
    let x1 = (cx_roi + 24).min(w) as usize;
    let y1 = (cy_roi + 24).min(h) as usize;
    let stride = minimap.stride;
    let data = minimap.data;

    let mut fg_pts: Vec<(f32, f32)> = Vec::with_capacity(256);
    let mut sum_x = 0.0f32;
    let mut sum_y = 0.0f32;
    for y in y0..y1 {
        let row = &data[y * stride..];
        for x in x0..x1 {
            let off = x * bpp;
            let b = row[off];
            let g = row[off + 1];
            let r = row[off + 2];
            if b >= 240 && r <= 18 && g >= 140 {
                let fx = x as f32;
                let fy = y as f32;
                fg_pts.push((fx, fy));
                sum_x += fx;
                sum_y += fy;
            }
        }
    }

    if fg_pts.len() < 8 || fg_pts.len() > 900 {
        return Ok(None);
    }

    let n_f = fg_pts.len() as f32;
    let cx = sum_x / n_f;
    let cy = sum_y / n_f;

    let mut radial_pts: Vec<(f32, f32, f32, f32)> = Vec::with_capacity(fg_pts.len());
    let mut r_max = 0.0f32;
    let mut bin_max_r = [0.0f32; 72];
    let mut bin_sum_x = [0.0f32; 72];
    let mut bin_sum_y = [0.0f32; 72];
    let mut bin_cnt = [0u32; 72];

    for &(px, py) in &fg_pts {
        let dx = px - cx;
        let dy = py - cy;
        let r = dx.hypot(dy);
        if r > r_max {
            r_max = r;
        }
        let ang = dy.atan2(dx);
        let bin = ((ang.rem_euclid(std::f32::consts::TAU) * (72.0 / std::f32::consts::TAU))
            as usize)
            % 72;
        if r > bin_max_r[bin] {
            bin_max_r[bin] = r;
        }
        bin_sum_x[bin] += dx * r;
        bin_sum_y[bin] += dy * r;
        bin_cnt[bin] += 1;
        radial_pts.push((dx, dy, r, ang));
    }

    if !r_max.is_finite() || r_max < 2.0 {
        return Ok(None);
    }

    // 1. 提取径向顶四分位像素（r >= 0.72 * r_max）并按环状角度聚类
    let r_thresh = 0.72 * r_max;
    let mut top_pts: Vec<(f32, f32, f32, f32)> = radial_pts
        .iter()
        .copied()
        .filter(|&(_, _, r, _)| r >= r_thresh)
        .collect();
    top_pts.sort_by(|a, b| a.3.total_cmp(&b.3));

    const CLUSTER_GAP_RAD: f32 = 0.488_692_2; // 28°
    let mut clusters: Vec<Vec<(f32, f32, f32, f32)>> = Vec::new();
    for pt in &top_pts {
        if let Some(last_cluster) = clusters.last_mut()
            && let Some(prev) = last_cluster.last()
            && (pt.3 - prev.3) <= CLUSTER_GAP_RAD
        {
            last_cluster.push(*pt);
        } else {
            clusters.push(vec![*pt]);
        }
    }
    if clusters.len() >= 2 {
        let first_ang = clusters[0][0].3;
        let last_ang = clusters.last().unwrap().last().unwrap().3;
        if (first_ang + std::f32::consts::TAU) - last_ang <= CLUSTER_GAP_RAD {
            let tail = clusters.pop().unwrap();
            clusters[0].extend(tail);
        }
    }

    // 2. 提取 72-bin 径向峰值（±25° 非极大抑制）以检测宽底/钝角或对称双底翼
    let mut bin_peaks: Vec<(usize, f32)> = Vec::new();
    for b in 0..72 {
        let r = bin_max_r[b];
        if r < 0.25 * r_max {
            continue;
        }
        let mut is_local_max = true;
        for d in -4isize..=4isize {
            if d == 0 {
                continue;
            }
            let nb = (b as isize + d).rem_euclid(72) as usize;
            if bin_max_r[nb] > r || (bin_max_r[nb] == r && nb < b) {
                is_local_max = false;
                break;
            }
        }
        if is_local_max {
            bin_peaks.push((b, r));
        }
    }
    bin_peaks.sort_by(|a, b| b.1.total_cmp(&a.1));

    // 检查是否存在单簇快路径：顶四分位仅 1 个紧凑角簇，且不存在其它 >= 0.72 * r_max 的远角峰
    let single_sharp_cluster = if clusters.len() == 1 && !clusters[0].is_empty() {
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        for &(dx, dy, r, _) in &clusters[0] {
            sx += dx * r;
            sy += dy * r;
        }
        let norm = sx.hypot(sy);
        if norm > 1e-4 {
            let ux = sx / norm;
            let uy = sy / norm;
            // 验证簇内角展紧凑（所有像素与簇中心夹角 <= 40°），且没有未进入顶四分位的另一高半径底角（> 0.68 * r_max 且 > 65° 偏离）
            let compact = clusters[0].iter().all(|&(dx, dy, r, _)| {
                r > 1e-3 && (dx * ux + dy * uy) / r >= 0.766 // cos(40°)
            });
            let has_rival_base_corner = radial_pts.iter().any(|&(dx, dy, r, _)| {
                r >= 0.68 * r_max && (dx * ux + dy * uy) / r < 0.422 // > 65°
            });
            if compact && !has_rival_base_corner {
                Some((ux, uy))
            } else {
                None
            }
        } else {
            None
        }
    } else {
        None
    };

    let apex_dir = if let Some(dir) = single_sharp_cluster {
        dir
    } else {
        // 多簇或宽底/钝角情形：收集最多 3 个主径向峰值顶点（补充对称反转方向以防钝角顶点过短未成bin峰）
        let mut peaks: Vec<(f32, f32, f32)> = Vec::with_capacity(4);
        for &(b, r) in &bin_peaks {
            let mut sx = 0.0f32;
            let mut sy = 0.0f32;
            for d in -2isize..=2isize {
                let nb = (b as isize + d).rem_euclid(72) as usize;
                sx += bin_sum_x[nb];
                sy += bin_sum_y[nb];
            }
            let len = sx.hypot(sy);
            let (ux, uy) = if len > 1e-4 {
                (sx / len, sy / len)
            } else {
                let ang = (b as f32 + 0.5) * (std::f32::consts::TAU / 72.0);
                (ang.cos(), ang.sin())
            };
            // 确保与已有峰值间隔 > 40°
            if peaks
                .iter()
                .all(|&(px, py, _)| px * ux + py * uy < 0.766)
            {
                peaks.push((ux, uy, r));
                if peaks.len() >= 3 {
                    break;
                }
            }
        }

        // 若仅检测到 2 个高半径峰值（典型钝角宽底三角的两底角），显式补入其中点的反向候选方向
        if peaks.len() == 2 {
            let mx = -(peaks[0].0 + peaks[1].0);
            let my = -(peaks[0].1 + peaks[1].1);
            let mlen = mx.hypot(my);
            if mlen > 1e-4 {
                let ux = mx / mlen;
                let uy = my / mlen;
                let r_est = radial_pts
                    .iter()
                    .filter(|&&(dx, dy, r, _)| r > 1e-3 && (dx * ux + dy * uy) / r >= 0.766)
                    .map(|&(_, _, r, _)| r)
                    .fold(0.0f32, f32::max);
                if r_est > 1.0 {
                    peaks.push((ux, uy, r_est));
                }
            }
        }

        if peaks.len() < 2 {
            if let Some(&(ux, uy, _)) = peaks.first() {
                (ux, uy)
            } else {
                return Ok(None);
            }
        } else if peaks.len() == 2 {
            let (ux0, uy0, r0) = peaks[0];
            let (ux1, uy1, r1) = peaks[1];
            if r0 >= r1 { (ux0, uy0) } else { (ux1, uy1) }
        } else {
            // 3 顶点假设打分：对每个候选顶点 k，其余两顶点 {a, b} 作为底边两端
            let is_blue_fg = |ix: i32, iy: i32| -> bool {
                if ix < x0 as i32 || ix >= x1 as i32 || iy < y0 as i32 || iy >= y1 as i32 {
                    return false;
                }
                let off = (iy as usize) * stride + (ix as usize) * bpp;
                let b = data[off];
                let g = data[off + 1];
                let r = data[off + 2];
                b >= 240 && r <= 18 && g >= 140
            };
            let is_dark_border = |ix: i32, iy: i32| -> bool {
                if ix < x0 as i32 || ix >= x1 as i32 || iy < y0 as i32 || iy >= y1 as i32 {
                    return false;
                }
                let off = (iy as usize) * stride + (ix as usize) * bpp;
                data[off].max(data[off + 1]).max(data[off + 2]) < 120
            };

            let mut best_score = f32::NEG_INFINITY;
            let mut best_dir = (peaks[0].0, peaks[0].1);

            for k in 0..3 {
                let (ux, uy, rk) = peaks[k];
                let (ax, ay, ra) = peaks[(k + 1) % 3];
                let (bx, by, rb) = peaks[(k + 2) % 3];

                // 1) 底边双翼对称性与反向一致性（钝角/锐角等腰三角核心判据）
                let rad_sim = 1.0 - (ra - rb).abs() / (ra + rb + 1e-3);
                let mx = -(ax + bx);
                let my = -(ay + by);
                let mlen = mx.hypot(my);
                let opp_align = if mlen > 1e-4 {
                    ((mx * ux + my * uy) / mlen).max(0.0)
                } else {
                    0.0
                };
                let sym_score = rad_sim * opp_align;

                // 2) 前向收缩度与质心 2:1 延展比（顶点端窄且远于底边垂距）
                let mut fwd_max = 0.0f32;
                let mut back_max = 0.0f32;
                let mut fwd_perp_sum = 0.0f32;
                let mut fwd_cnt = 0.0f32;
                let mut back_perp_sum = 0.0f32;
                let mut back_cnt = 0.0f32;
                for &(dx, dy, _, _) in &radial_pts {
                    let proj = dx * ux + dy * uy;
                    let perp = (-dx * uy + dy * ux).abs();
                    if proj >= 0.0 {
                        if proj > fwd_max {
                            fwd_max = proj;
                        }
                        fwd_perp_sum += perp;
                        fwd_cnt += 1.0;
                    } else {
                        if -proj > back_max {
                            back_max = -proj;
                        }
                        back_perp_sum += perp;
                        back_cnt += 1.0;
                    }
                }
                let mean_fwd_perp = fwd_perp_sum / fwd_cnt.max(1.0);
                let mean_back_perp = back_perp_sum / back_cnt.max(1.0);
                let taper_ratio = (mean_back_perp / mean_fwd_perp.max(0.5)).clamp(0.0, 3.0);
                let extent_ratio = (fwd_max / back_max.max(0.5)).clamp(0.0, 3.0);

                // 3) 暗边/凹口检验（原神箭头底边中点位于内凹暗边处，朝向顶点连线先经暗像素再入蓝区）
                let mid_x = cx + 0.5 * (ax * ra + bx * rb);
                let mid_y = cy + 0.5 * (ay * ra + by * rb);
                let tip_x = cx + ux * rk;
                let tip_y = cy + uy * rk;
                let steps = ((tip_x - mid_x).abs().max((tip_y - mid_y).abs()).ceil() as i32).max(1);
                let mut notch_dark = 0i32;
                for s in 0..=steps {
                    let t = s as f32 / steps as f32;
                    let ix = (mid_x + (tip_x - mid_x) * t).round() as i32;
                    let iy = (mid_y + (tip_y - mid_y) * t).round() as i32;
                    if is_blue_fg(ix, iy) {
                        break;
                    }
                    notch_dark += if is_dark_border(ix, iy) { 2 } else { 1 };
                }

                // 4) 锐角尖峰微偏置（当 sym_score 相近时优先尖锐长顶点）
                let r_bonus = (rk / r_max).clamp(0.0, 1.0);

                let score = 3.0 * sym_score
                    + 0.75 * taper_ratio
                    + 0.65 * extent_ratio
                    + 0.35 * (notch_dark as f32).min(8.0)
                    + 0.45 * r_bonus;
                if score > best_score {
                    best_score = score;
                    // 若为宽底钝角三角（两底角显著长于顶点），底边弦的法向比钝角顶弧更精准
                    if rk < 0.85 * ra.min(rb) && rad_sim > 0.72 {
                        let ex = bx * rb - ax * ra;
                        let ey = by * rb - ay * ra;
                        let (mut nx, mut ny) = (-ey, ex);
                        if nx * ux + ny * uy < 0.0 {
                            nx = -nx;
                            ny = -ny;
                        }
                        let nlen = nx.hypot(ny);
                        if nlen > 1e-4 {
                            best_dir = (nx / nlen, ny / nlen);
                        } else {
                            best_dir = (ux, uy);
                        }
                    } else {
                        best_dir = (ux, uy);
                    }
                }
            }
            best_dir
        }
    };

    // 3. 若来自单簇尖锐顶点，在 ±24° 锥形扇区内取顶四分位像素做径向加权矢量平均；
    //    若来自钝角底边法向（单簇之外分支且无窄尖峰），直接使用高精度法向向量。
    let (vx, vy) = if single_sharp_cluster.is_some() {
        let mut sector_r_max = 0.0f32;
        for &(dx, dy, r, _) in &radial_pts {
            if r > 1e-3 && (dx * apex_dir.0 + dy * apex_dir.1) / r >= 0.9135 {
                if r > sector_r_max {
                    sector_r_max = r;
                }
            }
        }
        let sector_r_min = (0.72 * sector_r_max).max(0.5);
        let mut sx = 0.0f32;
        let mut sy = 0.0f32;
        for &(dx, dy, r, _) in &radial_pts {
            if r >= sector_r_min && (dx * apex_dir.0 + dy * apex_dir.1) / r >= 0.9135 {
                sx += dx * r;
                sy += dy * r;
            }
        }
        if sx.hypot(sy) < 1e-4 {
            apex_dir
        } else {
            (sx, sy)
        }
    } else {
        apex_dir
    };
    let deg = crate::math_loc::wrap_angle_deg_signed(vy.atan2(vx).to_degrees());
    Ok(Some(deg))
}

/// 基线版零拷贝视图入口（保留原始 OpenCV `split + find_contours + approx_poly_dp + BGR2HSV` 实现用于基准对比）。
pub fn compute_character_orientation_baseline_view(
    minimap: crate::ImageView<'_>,
) -> Result<Option<i32>, CvError> {
    crate::with_mat_view(minimap, compute_character_orientation_baseline)
}

#[allow(dead_code)]
pub(crate) fn compute_character_orientation(minimap_bgr: &Mat) -> Result<Option<i32>, CvError> {
    if minimap_bgr.empty() || minimap_bgr.depth() != core::CV_8U {
        return Err(CvError::InvalidImage("角色朝向输入图像无效".into()));
    }
    let ch = minimap_bgr.channels();
    let format = match ch {
        3 => crate::ImageFormat::Bgr24,
        4 => crate::ImageFormat::Bgra32,
        _ => {
            return Err(CvError::InvalidImage(format!(
                "角色朝向识别需要 3/4 通道图像，实际 {ch}"
            )));
        }
    };
    let rows = minimap_bgr.rows() as usize;
    let cols = minimap_bgr.cols() as usize;
    let stride = minimap_bgr.mat_step()[0];
    let row_bytes = cols * (ch as usize);
    if rows == 0 || cols == 0 || stride < row_bytes {
        return Ok(None);
    }
    let ptr = minimap_bgr.data();
    if ptr.is_null() {
        return Ok(None);
    }
    let data = unsafe { std::slice::from_raw_parts(ptr, (rows - 1) * stride + row_bytes) };
    let view = crate::ImageView::try_new(data, cols as u32, rows as u32, stride, format)
        .map_err(|e| CvError::InvalidImage(e.to_string()))?;
    compute_character_orientation_view(view)
}

/// Computes player character triangle arrow direction in degrees (mirroring `CharacterOrientation.cs`).
pub(crate) fn compute_character_orientation_baseline(
    minimap_bgr: &Mat,
) -> Result<Option<i32>, CvError> {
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
    co_scratch: CameraOrientationScratch,
}

impl MiniMapPreprocessor {
    pub fn new() -> Result<Self, CvError> {
        Ok(Self {
            mask_calc: MaskCalculator::new()?,
            co_calc: CameraOrientationCalculator::new()?,
            co_scratch: CameraOrientationScratch::default(),
        })
    }

    pub(crate) fn predict_rotation_with_confidence(
        &mut self,
        minimap_bgr: &Mat,
    ) -> Result<(f32, f32), CvError> {
        self.mask_calc
            .process1_and_predict(minimap_bgr, &self.co_calc, &mut self.co_scratch)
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
        let (raw_angle, conf) = self.mask_calc.process1_for_process2_and_predict(
            minimap_bgr,
            &self.co_calc,
            &mut self.co_scratch,
        )?;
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

    fn draw_synthetic_arrow_bgr(
        size: usize,
        angle_deg: f32,
        base_half: f32,
        tip_len: f32,
        base_back: f32,
        notch_depth: f32,
        dark_border: bool,
    ) -> Vec<u8> {
        let mut buf = vec![90u8; size * size * 3];
        let cx = size as f32 * 0.5;
        let cy = size as f32 * 0.5;
        let rad = angle_deg.to_radians();
        let (sin_a, cos_a) = rad.sin_cos();

        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                // 转换到箭头局部坐标系：u 沿朝向，v 垂直朝向
                let u = cos_a * dx + sin_a * dy;
                let v = (-sin_a * dx + cos_a * dy).abs();

                let in_outer = if u >= -base_back && u <= tip_len {
                    let frac = (tip_len - u) / (tip_len + base_back);
                    let half_w = base_half * frac;
                    let notch_u = -base_back + notch_depth * (1.0 - (v / base_half.max(1.0)).min(1.0));
                    v <= half_w && u >= notch_u
                } else {
                    false
                };

                let off = (y * size + x) * 3;
                if in_outer {
                    buf[off] = 255;
                    buf[off + 1] = 225;
                    buf[off + 2] = 4;
                } else if dark_border {
                    // 轮廓外 1.5px 暗边
                    let near = if u >= -base_back - 1.5 && u <= tip_len + 1.5 {
                        let frac = ((tip_len + 1.5) - u) / (tip_len + base_back + 3.0);
                        let half_w = (base_half + 1.5) * frac;
                        let notch_u =
                            -base_back - 1.5 + notch_depth * (1.0 - (v / (base_half + 1.5)).min(1.0));
                        v <= half_w && u >= notch_u
                    } else {
                        false
                    };
                    if near {
                        buf[off] = 15;
                        buf[off + 1] = 18;
                        buf[off + 2] = 20;
                    }
                }
            }
        }
        buf
    }

    #[test]
    fn character_orientation_f32_handles_acute_obtuse_and_chevron_arrows() {
        let test_angles = [-165.0f32, -90.0, -37.5, 0.0, 28.4, 90.0, 142.3, 180.0];
        for &gt_deg in &test_angles {
            // 1. 锐角原神带暗边内凹箭头
            let chevron = draw_synthetic_arrow_bgr(156, gt_deg, 8.0, 14.0, 6.0, 4.0, true);
            let view1 = crate::ImageView::try_new(
                &chevron,
                156,
                156,
                156 * 3,
                crate::ImageFormat::Bgr24,
            )
            .unwrap();
            let est1 = compute_character_orientation_f32_view(view1)
                .unwrap()
                .expect("expected chevron orientation");
            let err1 = crate::math_loc::shortest_angle_diff_deg(est1, gt_deg).abs();
            assert!(
                err1 < 3.5,
                "chevron gt={gt_deg} est={est1} err={err1}"
            );

            // 2. 宽底钝角三角形（base=32, height=11, 顶角 > 110°，无凹口）绝不翻转 ±90°/180°
            let obtuse = draw_synthetic_arrow_bgr(156, gt_deg, 16.0, 7.5, 3.5, 0.0, true);
            let view2 = crate::ImageView::try_new(
                &obtuse,
                156,
                156,
                156 * 3,
                crate::ImageFormat::Bgr24,
            )
            .unwrap();
            let est2 = compute_character_orientation_f32_view(view2)
                .unwrap()
                .expect("expected obtuse orientation");
            let err2 = crate::math_loc::shortest_angle_diff_deg(est2, gt_deg).abs();
            assert!(
                err2 < 4.5,
                "obtuse gt={gt_deg} est={est2} err={err2}"
            );
        }

        // 退化空图与全蓝图（> 900 px）返回 Ok(None)
        let solid_blue = vec![255u8; 64 * 64 * 3];
        let mut solid_bgr = solid_blue.clone();
        for px in solid_bgr.chunks_exact_mut(3) {
            px[0] = 255;
            px[1] = 200;
            px[2] = 0;
        }
        let view_big =
            crate::ImageView::try_new(&solid_bgr, 64, 64, 64 * 3, crate::ImageFormat::Bgr24)
                .unwrap();
        assert!(compute_character_orientation_f32_view(view_big).unwrap().is_none());

        let blank = vec![100u8; 64 * 64 * 3];
        let view_blank =
            crate::ImageView::try_new(&blank, 64, 64, 64 * 3, crate::ImageFormat::Bgr24)
                .unwrap();
        assert!(compute_character_orientation_f32_view(view_blank).unwrap().is_none());
    }

    #[test]
    fn camera_orientation_handles_bright_snow_and_high_contrast_texture() {
        let mut preproc = MiniMapPreprocessor::new().unwrap();
        let mut errs = Vec::with_capacity(48);
        for i in 0..48usize {
            let gt_cam = ((i as f32) * 7.5 + 5.0).rem_euclid(360.0);
            let bg_luma = if i % 4 == 0 { 205u8 } else { 88u8 };
            let mut buf = vec![0u8; 156 * 156 * 3];
            for y in 0..156usize {
                for x in 0..156usize {
                    let tex = (((x * 13 + y * 29 + i * 7) % 37) as i32 - 18) as f32;
                    let base = (bg_luma as f32 + tex).clamp(20.0, 230.0);
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let r = dx.hypot(dy);
                    let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                    let diff = ((ang - gt_cam + 540.0).rem_euclid(360.0) - 180.0).abs();
                    let a2 = if diff <= 45.5 {
                        ((137.0 + 1.43 * r).min(255.0)) / 255.0
                    } else {
                        1.0
                    };
                    let v = (base * a2 + 255.0 * (1.0 - a2)).clamp(0.0, 255.0) as u8;
                    let p = (y * 156 + x) * 3;
                    buf[p] = v;
                    buf[p + 1] = v;
                    buf[p + 2] = v;
                }
            }
            let obtuse = i % 3 == 2;
            let gt_char = ((i as f32) * 7.5 - 175.0).clamp(-178.0, 178.0);
            let crad = gt_char.to_radians();
            let (sin_a, cos_a) = crad.sin_cos();
            let (base_half, tip_len, base_back, notch_depth) = if obtuse {
                (15.5f32, 7.5f32, 3.5f32, 0.0f32)
            } else {
                (8.0f32, 14.0f32, 6.0f32, 4.0f32)
            };
            for y in 56..101usize {
                for x in 56..101usize {
                    let dx = x as f32 - 78.0;
                    let dy = y as f32 - 78.0;
                    let u = cos_a * dx + sin_a * dy;
                    let v = (-sin_a * dx + cos_a * dy).abs();
                    let in_arrow = if u >= -base_back && u <= tip_len {
                        let frac = (tip_len - u) / (tip_len + base_back);
                        let hw = base_half * frac;
                        let notch_u = -base_back + notch_depth * (1.0 - (v / base_half.max(1.0)).min(1.0));
                        v <= hw && u >= notch_u
                    } else {
                        false
                    };
                    let off = (y * 156 + x) * 3;
                    if in_arrow {
                        buf[off] = 255;
                        buf[off + 1] = 225;
                        buf[off + 2] = 4;
                    } else {
                        let near = if u >= -base_back - 1.5 && u <= tip_len + 1.5 {
                            let frac = ((tip_len + 1.5) - u) / (tip_len + base_back + 3.0);
                            let hw = (base_half + 1.5) * frac;
                            let notch_u = -base_back - 1.5 + notch_depth * (1.0 - (v / (base_half + 1.5)).min(1.0));
                            v <= hw && u >= notch_u
                        } else {
                            false
                        };
                        if near {
                            buf[off] = 16;
                            buf[off + 1] = 18;
                            buf[off + 2] = 22;
                        }
                    }
                }
            }
            let view = crate::ImageView::try_new(&buf, 156, 156, 156 * 3, crate::ImageFormat::Bgr24)
                .unwrap();
            let (est, _) = preproc.compute_camera_orientation_view(view).unwrap();
            let err = crate::math_loc::shortest_angle_diff_deg(est, gt_cam).abs();
            errs.push(err as f64);
        }
        let mae = errs.iter().sum::<f64>() / (errs.len() as f64);
        assert!(mae < 1.5, "camera_orientation snow/texture MAE={mae:.3}");
    }

    #[test]
    fn camera_orientation_gia_fallback_is_deterministic() {
        // 复用 48 帧雪地/高对比纹理输入（全部 conf < 0.2，会触发 compute_camera_gia_fallback）
        // 在两次调用之间交替分配并释放不同填充值的 360×360 缓冲区，验证不会读取未初始化堆内存。
        let frames: Vec<(Vec<u8>, f32)> = [0usize, 6, 20, 44]
            .into_iter()
            .map(|i| {
                let gt_cam = ((i as f32) * 7.5 + 5.0).rem_euclid(360.0);
                let bg_luma = if i % 4 == 0 { 205u8 } else { 88u8 };
                let mut buf = vec![0u8; 156 * 156 * 3];
                for y in 0..156usize {
                    for x in 0..156usize {
                        let tex = (((x * 13 + y * 29 + i * 7) % 37) as i32 - 18) as f32;
                        let base = (bg_luma as f32 + tex).clamp(20.0, 230.0);
                        let dx = x as f32 - 78.0;
                        let dy = y as f32 - 78.0;
                        let r = dx.hypot(dy);
                        let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                        let diff = ((ang - gt_cam + 540.0).rem_euclid(360.0) - 180.0).abs();
                        let a2 = if diff <= 45.5 {
                            ((137.0 + 1.43 * r).min(255.0)) / 255.0
                        } else {
                            1.0
                        };
                        let v = (base * a2 + 255.0 * (1.0 - a2)).clamp(0.0, 255.0) as u8;
                        let p = (y * 156 + x) * 3;
                        buf[p] = v;
                        buf[p + 1] = v;
                        buf[p + 2] = v;
                    }
                }
                (buf, gt_cam)
            })
            .collect();

        let mut preproc = MiniMapPreprocessor::new().unwrap();
        let baseline: Vec<(u32, u32)> = frames
            .iter()
            .map(|(buf, _)| {
                let view =
                    crate::ImageView::try_new(buf, 156, 156, 156 * 3, crate::ImageFormat::Bgr24)
                        .unwrap();
                let (ang, conf) = preproc.compute_camera_orientation_view(view).unwrap();
                assert!(conf < 0.2, "test frame expected to exercise GIA fallback");
                (ang.to_bits(), conf.to_bits())
            })
            .collect();

        for fill in [0.0f64, 255.0, 123.0, 37.0, 211.0] {
            for iter in 0..10 {
                // 刻意污染分配器可能复用的 360×360 CV_8UC1 内存页
                let poison = Mat::new_rows_cols_with_default(
                    360,
                    360,
                    CV_8UC1,
                    Scalar::all(fill),
                )
                .unwrap();
                drop(poison);

                let mut fresh = MiniMapPreprocessor::new().unwrap();
                for (k, (buf, gt)) in frames.iter().enumerate() {
                    let view = crate::ImageView::try_new(
                        buf,
                        156,
                        156,
                        156 * 3,
                        crate::ImageFormat::Bgr24,
                    )
                    .unwrap();
                    let (ang, conf) = if iter % 2 == 0 {
                        preproc.compute_camera_orientation_view(view).unwrap()
                    } else {
                        fresh.compute_camera_orientation_view(view).unwrap()
                    };
                    assert_eq!(
                        (ang.to_bits(), conf.to_bits()),
                        baseline[k],
                        "non-deterministic orientation at fill={fill} iter={iter} frame={k} gt={gt}"
                    );
                }
            }
        }
    }

    #[test]
    fn icon_thresh_lut_matches_opencv_exhaustively_over_all_cmax_cmin_pairs() {
        // 构造 256x256 BGR 图像，像素 (y, x) = (cmin, cmin, cmax) 覆盖全部 cmin <= cmax 组合。
        let mut buf = vec![0u8; 256 * 256 * 3];
        for cmax in 0..256usize {
            for cmin in 0..=cmax {
                let off = (cmax * 256 + cmin) * 3;
                buf[off] = cmin as u8;
                buf[off + 1] = ((cmin + cmax) / 2) as u8;
                buf[off + 2] = cmax as u8;
            }
        }
        let mat = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                256,
                256,
                CV_8UC3,
                buf.as_ptr() as *mut std::ffi::c_void,
                256 * 3,
            )
            .unwrap()
        };

        // 按原始 create_icon_mask_opencv 逐像素公式计算 OpenCV 参考阈值图
        let mut ch = Vector::<Mat>::new();
        core::split(&mat, &mut ch).unwrap();
        let (b, g, r) = (ch.get(0).unwrap(), ch.get(1).unwrap(), ch.get(2).unwrap());
        let mut rg_max = Mat::default();
        let mut cmax_m = Mat::default();
        core::max(&r, &g, &mut rg_max).unwrap();
        core::max(&rg_max, &b, &mut cmax_m).unwrap();
        let mut rg_min = Mat::default();
        let mut cmin_m = Mat::default();
        core::min(&r, &g, &mut rg_min).unwrap();
        core::min(&rg_min, &b, &mut cmin_m).unwrap();
        let mut eq_mask = Mat::default();
        core::compare(&cmax_m, &cmin_m, &mut eq_mask, CMP_EQ).unwrap();
        let mut range_mask = Mat::default();
        core::in_range(&cmax_m, &Scalar::all(50.0), &Scalar::all(127.0), &mut range_mask).unwrap();
        let mut out_mask = Mat::default();
        core::bitwise_and(&range_mask, &eq_mask, &mut out_mask, &core::no_array()).unwrap();
        let mut diff = Mat::default();
        core::subtract(&cmax_m, &cmin_m, &mut diff, &core::no_array(), -1).unwrap();
        let mut inv_cmax = Mat::default();
        core::subtract(&Scalar::all(255.0), &cmax_m, &mut inv_cmax, &core::no_array(), -1).unwrap();
        let mut inv_div = Mat::default();
        core::divide2(&inv_cmax, &Scalar::all(6.0), &mut inv_div, 1.0, -1).unwrap();
        let mut min_diff = Mat::default();
        core::min(&inv_div, &diff, &mut min_diff).unwrap();
        let mut denom = Mat::default();
        core::add(&min_diff, &Scalar::all(10.0), &mut denom, &core::no_array(), -1).unwrap();
        cmax_m.set_to(&Scalar::all(255.0), &out_mask).unwrap();
        let mut ratio = Mat::default();
        core::divide2(&cmax_m, &denom, &mut ratio, 10.0, -1).unwrap();
        let mut thresh = Mat::default();
        imgproc::threshold(&ratio, &mut thresh, 200.0, 255.0, THRESH_BINARY).unwrap();

        let ref_bytes = thresh.data_bytes().unwrap();
        for cmax in 0..256usize {
            for cmin in 0..=cmax {
                let expected = ref_bytes[cmax * 256 + cmin];
                let actual = if (cmin as u8) >= ICON_THRESH_MIN_CMIN_LUT[cmax] {
                    255u8
                } else {
                    0u8
                };
                assert_eq!(
                    actual, expected,
                    "LUT mismatch at cmax={cmax}, cmin={cmin}"
                );
            }
        }
    }

    #[test]
    fn create_icon_mask_fast_is_bit_exact_with_opencv() {
        let mut calc_fast = MaskCalculator::new().unwrap();
        let mut calc_ref = MaskCalculator::new().unwrap();

        // 1. 验证 OpenCV 5x5 MORPH_ELLIPSE 核形状与位压缩实现假设完全一致
        let k5 = calc_ref.kernel5.data_bytes().unwrap();
        assert_eq!(
            k5,
            &[
                0, 0, 1, 0, 0,
                1, 1, 1, 1, 1,
                1, 1, 1, 1, 1,
                1, 1, 1, 1, 1,
                0, 0, 1, 0, 0,
            ]
        );

        // 2. 构造多种边界/稀疏/稠密/全零/全白/BGRA/非连续 212x212 ROI 样本逐像素断言
        let mut seed = 0x1234_5678_9abc_def0u64;
        let mut next_u8 = || -> u8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 56) as u8
        };

        let patterns: Vec<Vec<u8>> = vec![
            // 全黑（无命中快路径）
            vec![0u8; 156 * 156 * 3],
            // 全灰 80（全部命中 + 四周边框腐蚀验证）
            vec![80u8; 156 * 156 * 3],
            // 全白 255
            vec![255u8; 156 * 156 * 3],
            // 随机噪声 + 边角与 64-bit 跨字边界（x = 0,1,62,63,64,65,126,127,128,129,154,155）单像素点
            {
                let mut buf = vec![40u8; 156 * 156 * 3];
                for y in [0usize, 1, 2, 3, 77, 152, 153, 154, 155] {
                    for x in [0usize, 1, 2, 62, 63, 64, 65, 126, 127, 128, 129, 153, 154, 155] {
                        let off = (y * 156 + x) * 3;
                        buf[off] = 250;
                        buf[off + 1] = 250;
                        buf[off + 2] = 250;
                    }
                }
                buf
            },
            // 高密度伪随机 BGR
            (0..156 * 156 * 3).map(|_| next_u8()).collect(),
            // 仅高亮度临界色（200..255）密集随机，重点压测 cmax/cmin 边界与 MORPH_CLOSE 桥接
            {
                let mut buf = vec![0u8; 156 * 156 * 3];
                for px in buf.as_chunks_mut::<3>().0 {
                    let base = 200 + (next_u8() % 56);
                    let d1 = next_u8() % 5;
                    let d2 = next_u8() % 5;
                    px[0] = base.saturating_sub(d1);
                    px[1] = base.saturating_sub(d2);
                    px[2] = base;
                }
                buf
            },
        ];

        for (case_idx, buf) in patterns.iter().enumerate() {
            let mat = unsafe {
                Mat::new_rows_cols_with_data_unsafe(
                    156,
                    156,
                    CV_8UC3,
                    buf.as_ptr() as *mut std::ffi::c_void,
                    156 * 3,
                )
                .unwrap()
            };
            calc_fast.create_icon_mask(&mat).unwrap();
            calc_ref.create_icon_mask_opencv(&mat).unwrap();
            assert_eq!(
                calc_fast.out_mask.data_bytes().unwrap(),
                calc_ref.out_mask.data_bytes().unwrap(),
                "create_icon_mask BGR mismatch on case {case_idx}"
            );
        }

        // 3. 验证非连续 212x212 ROI（BGRA 4 通道 + 非紧缩行步长）
        let mut bgra_212 = vec![0u8; 212 * 212 * 4];
        for px in bgra_212.as_chunks_mut::<4>().0 {
            let v = next_u8();
            if v > 220 {
                px[0] = v;
                px[1] = v;
                px[2] = v;
            } else {
                px[0] = next_u8();
                px[1] = next_u8();
                px[2] = next_u8();
            }
            px[3] = 255;
        }
        let mat_212 = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                212,
                212,
                core::CV_8UC4,
                bgra_212.as_ptr() as *mut std::ffi::c_void,
                212 * 4,
            )
            .unwrap()
        };
        let off = (212 - MINIMAP_SIZE) / 2;
        let roi = Mat::roi(&mat_212, Rect::new(off, off, MINIMAP_SIZE, MINIMAP_SIZE)).unwrap();
        assert!(!roi.is_continuous());
        calc_fast.create_icon_mask(&roi).unwrap();
        calc_ref.create_icon_mask_opencv(&roi).unwrap();
        assert_eq!(
            calc_fast.out_mask.data_bytes().unwrap(),
            calc_ref.out_mask.data_bytes().unwrap(),
            "create_icon_mask non-continuous BGRA ROI mismatch"
        );
    }

    #[test]
    fn create_bg_mask_fast_is_bit_exact_with_opencv() {
        let mut calc_fast = MaskCalculator::new().unwrap();
        let mut calc_ref = MaskCalculator::new().unwrap();

        let mut seed = 0xfeed_face_cafe_babeu64;
        let mut next_u8 = || -> u8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 56) as u8
        };

        let mut cases: Vec<Vec<u8>> = Vec::new();
        // Case 0: 无未探索像素（早退路径）
        cases.push(vec![80u8; 156 * 156 * 3]);
        // Case 1: 仅孤立 1x1 未探索像素（MORPH_OPEN 2x2 后全消退）
        {
            let mut buf = vec![80u8; 156 * 156 * 3];
            for y in (0..156).step_by(3) {
                for x in (0..156).step_by(3) {
                    let off = (y * 156 + x) * 3;
                    buf[off] = 172;
                    buf[off + 1] = 172;
                    buf[off + 2] = 65;
                }
            }
            cases.push(buf);
        }
        // Case 2: 含 2x2 / 3x3 未探索块（覆盖边角、64-bit 跨字边界 x=63/64, 127/128, 154/155）+ 混合亮暗背景
        {
            let mut buf = vec![0u8; 156 * 156 * 3];
            for px in buf.as_chunks_mut::<3>().0 {
                let v = next_u8();
                px[0] = v;
                px[1] = v.wrapping_add(15);
                px[2] = v.wrapping_add(30);
            }
            for &(by, bx) in &[
                (0usize, 0usize),
                (0, 63),
                (0, 127),
                (0, 154),
                (10, 10),
                (50, 63),
                (90, 127),
                (154, 0),
                (154, 154),
            ] {
                for dy in 0..2 {
                    for dx in 0..2 {
                        let off = ((by + dy) * 156 + (bx + dx)) * 3;
                        buf[off] = 170;
                        buf[off + 1] = 175;
                        buf[off + 2] = 60;
                    }
                }
            }
            cases.push(buf);
        }

        for (case_idx, buf) in cases.iter().enumerate() {
            // 伪随机初始 out_mask（仅 0 / 255，模拟 process2 中取反后的图标掩膜）
            let mut init_mask = vec![0u8; 156 * 156];
            for m in &mut init_mask {
                *m = if next_u8() & 1 == 0 { 255 } else { 0 };
            }
            calc_fast
                .out_mask
                .data_bytes_mut()
                .unwrap()
                .copy_from_slice(&init_mask);
            calc_ref
                .out_mask
                .data_bytes_mut()
                .unwrap()
                .copy_from_slice(&init_mask);

            let mat = unsafe {
                Mat::new_rows_cols_with_data_unsafe(
                    156,
                    156,
                    CV_8UC3,
                    buf.as_ptr() as *mut std::ffi::c_void,
                    156 * 3,
                )
                .unwrap()
            };
            calc_fast.create_bg_mask(&mat).unwrap();
            calc_ref.create_bg_mask_opencv(&mat).unwrap();
            assert_eq!(
                calc_fast.out_mask.data_bytes().unwrap(),
                calc_ref.out_mask.data_bytes().unwrap(),
                "create_bg_mask mismatch on case {case_idx}"
            );
        }
    }

    #[test]
    fn minimap_preprocessor_zero_clone_pipeline_matches_process1_reference() {
        let mut preproc_fast = MiniMapPreprocessor::new().unwrap();
        let mut preproc_ref = MiniMapPreprocessor::new().unwrap();

        let mut seed = 0xabcd_ef01_2345_6789u64;
        let mut next_u8 = || -> u8 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 56) as u8
        };

        // 连续多帧（含 212x212 与 156x156、含图标高光与未探索色块）验证零克隆路径与复用缓冲无跨帧污染
        for frame_idx in 0..4usize {
            let side = if frame_idx % 2 == 0 { 212usize } else { 156usize };
            let mut buf = vec![0u8; side * side * 3];
            for y in 0..side {
                for x in 0..side {
                    let off = (y * side + x) * 3;
                    if frame_idx == 2 && (20..30).contains(&y) && (20..30).contains(&x) {
                        // 未探索区域颜色（触发 create_bg_mask 分支）
                        buf[off] = 172;
                        buf[off + 1] = 172;
                        buf[off + 2] = 65;
                    } else if (40..48).contains(&y) && (60..68).contains(&x) {
                        // 白色图标像素（触发 create_icon_mask 分支）
                        buf[off] = 250;
                        buf[off + 1] = 250;
                        buf[off + 2] = 250;
                    } else {
                        buf[off] = next_u8();
                        buf[off + 1] = next_u8();
                        buf[off + 2] = next_u8();
                    }
                }
            }
            let mat = unsafe {
                Mat::new_rows_cols_with_data_unsafe(
                    side as i32,
                    side as i32,
                    CV_8UC3,
                    buf.as_ptr() as *mut std::ffi::c_void,
                    side * 3,
                )
                .unwrap()
            };

            let (fast_mat, fast_mask, fast_ang, fast_conf) =
                preproc_fast.get_minimap_and_mask(&mat).unwrap();

            // 参考路径：使用原始 process1（克隆 src/mask）+ predict_rotation_with_scratch + process2
            let (ref_src, ref_icon_mask) = preproc_ref.mask_calc.process1(&mat).unwrap();
            let (ref_ang, ref_conf) = preproc_ref
                .co_calc
                .predict_rotation_with_scratch(&ref_src, &ref_icon_mask, &mut preproc_ref.co_scratch)
                .unwrap();
            let (ref_mat, ref_mask) = preproc_ref.mask_calc.process2(ref_ang).unwrap();

            assert_eq!(fast_ang.to_bits(), ref_ang.to_bits(), "frame {frame_idx} angle");
            assert_eq!(fast_conf.to_bits(), ref_conf.to_bits(), "frame {frame_idx} conf");
            assert_eq!(
                fast_mat.data_bytes().unwrap(),
                ref_mat.data_bytes().unwrap(),
                "frame {frame_idx} out_mat"
            );
            assert_eq!(
                fast_mask.data_bytes().unwrap(),
                ref_mask.data_bytes().unwrap(),
                "frame {frame_idx} out_mask"
            );
        }
    }

    #[test]
    fn bright_snow_opposite_sector_does_not_flip_camera_angle() {
        // 构造合成雪地场景：右侧（0° 附近）存在大块高亮纯白平台，左侧（180°）存在真实半透明视角锥。
        // 旧版加性 `0.25 * gen_norm` 会把无边缘白雪地抬高导致 180° 翻转；乘性门控后必须稳定命中真实视角锥。
        let size = MINIMAP_SIZE as usize;
        let cx = size as f32 * 0.5;
        let cy = size as f32 * 0.5;
        let mut buf = vec![0u8; size * size * 3];
        let alpha = 0.20_f32;
        let gt_deg = 180.0_f32;
        for y in 0..size {
            for x in 0..size {
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                // 左半侧为偏暗蓝灰岩地（100,115,130），右半侧为纯白雪地平台（242,246,250）
                let (mut b, mut g, mut r) = if dx > 6.0 {
                    (250.0_f32, 246.0_f32, 242.0_f32)
                } else {
                    // 加一点细微纹理模拟真实岩石底图，使边缘梯度真实存在
                    let tex = (((x * 13 + y * 7) % 17) as f32 - 8.0) * 1.2;
                    (130.0 + tex, 115.0 + tex, 100.0 + tex)
                };
                // 在 gt_deg ± 45° 扇形内叠加半透明白色视角锥
                let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                let diff = ((ang - gt_deg + 540.0).rem_euclid(360.0) - 180.0).abs();
                let dist = dx.hypot(dy);
                if diff <= 45.0 && (TPL_INN_RAD..=TPL_OUT_RAD).contains(&dist) {
                    b = (1.0 - alpha) * b + alpha * 255.0;
                    g = (1.0 - alpha) * g + alpha * 255.0;
                    r = (1.0 - alpha) * r + alpha * 255.0;
                }
                let off = (y * size + x) * 3;
                buf[off] = b.clamp(0.0, 255.0) as u8;
                buf[off + 1] = g.clamp(0.0, 255.0) as u8;
                buf[off + 2] = r.clamp(0.0, 255.0) as u8;
            }
        }
        let mat = unsafe {
            Mat::new_rows_cols_with_data_unsafe(
                MINIMAP_SIZE,
                MINIMAP_SIZE,
                CV_8UC3,
                buf.as_ptr() as *mut std::ffi::c_void,
                size * 3,
            )
            .unwrap()
        };
        let mask = Mat::zeros(MINIMAP_SIZE, MINIMAP_SIZE, CV_8UC1).unwrap().to_mat().unwrap();
        let calc = CameraOrientationCalculator::new().unwrap();
        let (est, conf) = calc.predict_rotation(&mat, &mask).unwrap();
        let err = ((est - gt_deg + 540.0).rem_euclid(360.0) - 180.0).abs();
        assert!(
            err < 10.0,
            "expected camera angle near {gt_deg}°, got {est:.2}° (err={err:.2}°, conf={conf:.3})"
        );
    }
}
