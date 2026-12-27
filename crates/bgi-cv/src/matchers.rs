use opencv::core::{
    self, CV_8UC1, CV_32F, CV_64FC1, Mat, MatTraitConst, MatTraitConstManual,
    MatTraitManual, NORM_L2SQR, Point, Point2f, Rect, Scalar, Size, Vector,
};
use opencv::imgproc::{
    self, TM_CCOEFF, TM_CCOEFF_NORMED, TM_CCORR, TM_CCORR_NORMED, TM_SQDIFF, TM_SQDIFF_NORMED,
};
#[cfg(test)]
use opencv::prelude::MatExprTraitConst;

use crate::CvError;

/// Wraps tightly packed `BGR24` bytes directly into an OpenCV `CV_8UC3` `Mat` without color conversion.
#[cfg(test)]
pub(crate) fn bgr_to_mat(bgr: &[u8], width: u32, height: u32) -> Result<Mat, CvError> {
    let expected = (width as usize) * (height as usize) * 3;
    if width == 0 || height == 0 || bgr.len() < expected {
        return Err(CvError::InvalidImage(format!(
            "期望至少 {expected} 字节 BGR24 ({width}x{height})，实际 {}",
            bgr.len()
        )));
    }
    let view = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            height as i32,
            width as i32,
            core::CV_8UC3,
            bgr.as_ptr() as *mut std::ffi::c_void,
            (width as usize) * 3,
        )
    }?;
    Ok(view.try_clone()?)
}

#[cfg(test)]
pub(crate) fn frame_to_bgr_mat(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
) -> Result<Mat, CvError> {
    if is_bgr24 {
        bgr_to_mat(bytes, width, height)
    } else {
        bgra_to_bgr_mat(bytes, width, height)
    }
}

#[cfg(test)]
pub(crate) fn bgra_to_bgr_mat(bgra: &[u8], width: u32, height: u32) -> Result<Mat, CvError> {
    let expected = (width as usize) * (height as usize) * 4;
    if width == 0 || height == 0 || bgra.len() < expected {
        return Err(CvError::InvalidImage(format!(
            "期望至少 {expected} 字节 BGRA ({width}x{height})，实际 {}",
            bgra.len()
        )));
    }
    let src_view = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            height as i32,
            width as i32,
            core::CV_8UC4,
            bgra.as_ptr() as *mut std::ffi::c_void,
            (width as usize) * 4,
        )
    }?;
    let mut bgr = Mat::default();
    imgproc::cvt_color(
        &src_view,
        &mut bgr,
        imgproc::COLOR_BGRA2BGR,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )?;
    Ok(bgr)
}

/// [`crop_minimap_rect`] 的无 OpenCV [`crate::PixelRect`] 变体。
pub fn crop_minimap_pixel_rect(width: i32, height: i32) -> crate::PixelRect {
    let r = crop_minimap_rect(width, height);
    crate::PixelRect::new(r.x as u32, r.y as u32, r.width as u32, r.height as u32)
}

/// 零拷贝视图入口：裁剪小地图区域并按需缩放到 `212x212`。
pub fn extract_minimap_bgr_view(full: crate::ImageView<'_>) -> Result<crate::CvImage, CvError> {
    crate::with_mat_view(full, |m| {
        extract_minimap_bgr(m).map(crate::CvImage::from_mat)
    })
}

/// 零拷贝视图入口：带亚像素抛物线拟合的模板匹配。
pub fn match_template_subpix_view(
    big: crate::ImageView<'_>,
    small: crate::ImageView<'_>,
    mode: i32,
    mask: Option<crate::ImageView<'_>>,
) -> Result<crate::MatchPoint, CvError> {
    crate::with_mat_view(big, |big_mat| {
        crate::with_mat_view(small, |small_mat| {
            let (pt, score) = match mask {
                Some(mask_view) => crate::with_mat_view(mask_view, |mask_mat| {
                    match_template_subpix(big_mat, small_mat, mode, Some(mask_mat))
                })?,
                None => match_template_subpix(big_mat, small_mat, mode, None)?,
            };
            Ok(crate::MatchPoint {
                x: f64::from(pt.x),
                y: f64::from(pt.y),
                score,
            })
        })
    })
}

pub(crate) fn crop_minimap_rect(width: i32, height: i32) -> Rect {
    let scale = (width as f64 / 1920.0).min(height as f64 / 1080.0);
    let x = (62.0 * scale).round() as i32;
    let y = (19.0 * scale).round() as i32;
    let w = ((212.0 * scale).round() as i32).min(width - x).max(1);
    let h = ((212.0 * scale).round() as i32).min(height - y).max(1);
    Rect::new(x.max(0), y.max(0), w, h)
}

/// Crops the minimap region and resizes it to the canonical 1080p minimap size (`212x212`) when needed.
pub(crate) fn extract_minimap_bgr(full_bgr: &Mat) -> Result<Mat, CvError> {
    let rect = crop_minimap_rect(full_bgr.cols(), full_bgr.rows());
    let roi = Mat::roi(full_bgr, rect)?;
    if roi.cols() == 212 && roi.rows() == 212 {
        Ok(roi.try_clone()?)
    } else {
        let mut out = Mat::default();
        let interp = if roi.cols() > 212 {
            imgproc::INTER_AREA
        } else {
            imgproc::INTER_CUBIC
        };
        imgproc::resize(&roi, &mut out, Size::new(212, 212), 0.0, 0.0, interp)?;
        Ok(out)
    }
}

/// Extracts a `CV_8UC3` BGR ROI directly from tightly packed `BGR24` or `BGRA32` frame bytes
/// using a full-frame row stride view so only the target `rect` is copied or color-converted.
pub fn extract_roi_bgr_from_bytes(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
    rect: Rect,
) -> Result<Mat, CvError> {
    let bpp = if is_bgr24 { 3usize } else { 4usize };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(bpp))
        .ok_or_else(|| CvError::InvalidImage("图像字节大小溢出".into()))?;
    if width == 0 || height == 0 || bytes.len() < expected {
        return Err(CvError::InvalidImage(format!(
            "期望至少 {expected} 字节 {} ({width}x{height})，实际 {}",
            if is_bgr24 { "BGR24" } else { "BGRA" },
            bytes.len()
        )));
    }
    let w_i32 = width as i32;
    let h_i32 = height as i32;
    if rect.x < 0
        || rect.y < 0
        || rect.width <= 0
        || rect.height <= 0
        || rect.x.checked_add(rect.width).is_none_or(|r| r > w_i32)
        || rect.y.checked_add(rect.height).is_none_or(|b| b > h_i32)
    {
        return Err(CvError::InvalidImage(format!(
            "ROI ({},{},{}x{}) 超出图像范围 ({width}x{height})",
            rect.x, rect.y, rect.width, rect.height
        )));
    }

    let row_stride = (width as usize) * bpp;
    let offset = (rect.y as usize) * row_stride + (rect.x as usize) * bpp;
    let cv_type = if is_bgr24 {
        core::CV_8UC3
    } else {
        core::CV_8UC4
    };
    let roi_view = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            rect.height,
            rect.width,
            cv_type,
            bytes.as_ptr().add(offset) as *mut std::ffi::c_void,
            row_stride,
        )
    }?;
    if is_bgr24 {
        Ok(roi_view.try_clone()?)
    } else {
        let mut bgr = Mat::default();
        imgproc::cvt_color(
            &roi_view,
            &mut bgr,
            imgproc::COLOR_BGRA2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        Ok(bgr)
    }
}

/// Extracts the minimap region directly from raw `BGR24` or `BGRA32` frame bytes without
/// cloning or converting the full frame, resizing to `212x212` when needed.
#[cfg(test)]
pub(crate) fn extract_minimap_bgr_from_bytes(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
) -> Result<Mat, CvError> {
    let rect = crop_minimap_rect(width as i32, height as i32);
    let roi = extract_roi_bgr_from_bytes(bytes, width, height, is_bgr24, rect)?;
    if roi.cols() == 212 && roi.rows() == 212 {
        Ok(roi)
    } else {
        let mut out = Mat::default();
        let interp = if roi.cols() > 212 {
            imgproc::INTER_AREA
        } else {
            imgproc::INTER_CUBIC
        };
        imgproc::resize(&roi, &mut out, Size::new(212, 212), 0.0, 0.0, interp)?;
        Ok(out)
    }
}

/// Safely wraps a strided `BGR24` or `BGRA32` byte slice in a scoped OpenCV `Mat` view and
/// invokes `f` with a `CV_8UC3` `Mat` before the view is dropped.
///
/// For `is_bgr24 == true`, zero bytes are copied: `f` receives a direct strided view over `slice`.
/// For `is_bgr24 == false` (`BGRA32`), only the viewed region is color-converted into a local `Mat`.
#[cfg(test)]
pub(crate) fn with_strided_bgr_view<R, E, F>(
    slice: &[u8],
    width: u32,
    height: u32,
    row_stride: usize,
    is_bgr24: bool,
    f: F,
) -> Result<R, E>
where
    E: From<CvError>,
    F: FnOnce(&Mat) -> Result<R, E>,
{
    let bpp = if is_bgr24 { 3usize } else { 4usize };
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CvError::InvalidImage("图像行字节数溢出".into()))?;
    if width == 0 || height == 0 || row_stride < row_bytes {
        return Err(CvError::InvalidImage(format!(
            "无效的图像尺寸或行跨度 ({width}x{height}, stride={row_stride}, min={row_bytes})"
        ))
        .into());
    }
    let required = (height as usize - 1)
        .checked_mul(row_stride)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(|| CvError::InvalidImage("图像字节大小溢出".into()))?;
    if slice.len() < required {
        return Err(CvError::InvalidImage(format!(
            "期望至少 {required} 字节 {} ({width}x{height}, stride={row_stride})，实际 {}",
            if is_bgr24 { "BGR24" } else { "BGRA" },
            slice.len()
        ))
        .into());
    }
    let rows = i32::try_from(height)
        .map_err(|_| CvError::InvalidImage("图像高度超出 i32 范围".into()))?;
    let cols =
        i32::try_from(width).map_err(|_| CvError::InvalidImage("图像宽度超出 i32 范围".into()))?;
    let cv_type = if is_bgr24 {
        core::CV_8UC3
    } else {
        core::CV_8UC4
    };
    let roi_view = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            rows,
            cols,
            cv_type,
            slice.as_ptr() as *mut std::ffi::c_void,
            row_stride,
        )
    }
    .map_err(CvError::from)?;
    if is_bgr24 {
        f(&roi_view)
    } else {
        let mut bgr = Mat::default();
        imgproc::cvt_color(
            &roi_view,
            &mut bgr,
            imgproc::COLOR_BGRA2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .map_err(CvError::from)?;
        f(&bgr)
    }
}

/// Safely invokes `f` with a `212x212` `CV_8UC3` BGR view of the minimap region extracted
/// directly from raw tightly packed `BGR24` or `BGRA32` frame bytes.
///
/// On `1920x1080` `BGR24` frames where the minimap crop is already `212x212`, zero bytes are copied.
#[cfg(test)]
pub(crate) fn with_minimap_bgr_view<R, E, F>(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
    f: F,
) -> Result<R, E>
where
    E: From<CvError>,
    F: FnOnce(&Mat) -> Result<R, E>,
{
    let bpp = if is_bgr24 { 3usize } else { 4usize };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(bpp))
        .ok_or_else(|| CvError::InvalidImage("图像字节大小溢出".into()))?;
    if width == 0 || height == 0 || bytes.len() < expected {
        return Err(CvError::InvalidImage(format!(
            "期望至少 {expected} 字节 {} ({width}x{height})，实际 {}",
            if is_bgr24 { "BGR24" } else { "BGRA" },
            bytes.len()
        ))
        .into());
    }
    let rect = crop_minimap_rect(width as i32, height as i32);
    let w_i32 = width as i32;
    let h_i32 = height as i32;
    if rect.x < 0
        || rect.y < 0
        || rect.width <= 0
        || rect.height <= 0
        || rect.x.checked_add(rect.width).is_none_or(|r| r > w_i32)
        || rect.y.checked_add(rect.height).is_none_or(|b| b > h_i32)
    {
        return Err(CvError::InvalidImage(format!(
            "ROI ({},{},{}x{}) 超出图像范围 ({width}x{height})",
            rect.x, rect.y, rect.width, rect.height
        ))
        .into());
    }
    let row_stride = (width as usize) * bpp;
    let offset = (rect.y as usize) * row_stride + (rect.x as usize) * bpp;
    with_strided_bgr_view(
        &bytes[offset..],
        rect.width as u32,
        rect.height as u32,
        row_stride,
        is_bgr24,
        |roi| {
            if roi.cols() == 212 && roi.rows() == 212 {
                f(roi)
            } else {
                let mut out = Mat::default();
                let interp = if roi.cols() > 212 {
                    imgproc::INTER_AREA
                } else {
                    imgproc::INTER_CUBIC
                };
                imgproc::resize(roi, &mut out, Size::new(212, 212), 0.0, 0.0, interp)
                    .map_err(CvError::from)?;
                f(&out)
            }
        },
    )
}

#[derive(Debug, Clone)]
pub struct TemplateMatchNormalizer {
    pub mode: i32,
    pub value: f64,
    pub sign: f64,
    best: f64,
    worst: f64,
}

impl TemplateMatchNormalizer {
    pub(crate) fn from_template(template: &Mat, mask: Option<&Mat>, mode: i32) -> Result<Self, CvError> {
        let (best, worst) = match mode {
            TM_SQDIFF => sq_diff_match_value(template, mask)?,
            TM_SQDIFF_NORMED => (0.0, 1.0),
            TM_CCORR => ccorr_match_value(template, mask)?,
            TM_CCORR_NORMED => (1.0, 0.0),
            TM_CCOEFF => ccoeff_match_value(template, mask)?,
            TM_CCOEFF_NORMED => (1.0, -1.0),
            _ => return Err(CvError::OpenCv(format!("不支持的模板匹配模式: {mode}"))),
        };
        Ok(Self::new(best, worst, mode))
    }

    pub(crate) fn from_templates(
        templates: &[Mat],
        mask: Option<&Mat>,
        mode: i32,
        channels: Option<&[usize]>,
    ) -> Result<Self, CvError> {
        let mut best_sum = 0.0;
        let mut worst_sum = 0.0;
        let selected: Vec<&Mat> = match channels {
            Some(chs) => chs.iter().filter_map(|&idx| templates.get(idx)).collect(),
            None => templates.iter().collect(),
        };
        match mode {
            TM_SQDIFF => {
                for t in selected {
                    let (b, w) = sq_diff_match_value(t, mask)?;
                    best_sum += b;
                    worst_sum += w;
                }
            }
            TM_SQDIFF_NORMED => (best_sum, worst_sum) = (0.0, 1.0),
            TM_CCORR => {
                for t in selected {
                    let (b, w) = ccorr_match_value(t, mask)?;
                    best_sum += b;
                    worst_sum += w;
                }
            }
            TM_CCORR_NORMED => (best_sum, worst_sum) = (1.0, 0.0),
            TM_CCOEFF => {
                for t in selected {
                    let (b, w) = ccoeff_match_value(t, mask)?;
                    best_sum += b;
                    worst_sum += w;
                }
            }
            TM_CCOEFF_NORMED => (best_sum, worst_sum) = (1.0, -1.0),
            _ => return Err(CvError::OpenCv(format!("不支持的模板匹配模式: {mode}"))),
        }
        Ok(Self::new(best_sum, worst_sum, mode))
    }

    pub fn new(best: f64, worst: f64, mode: i32) -> Self {
        let sign = if mode == TM_SQDIFF || mode == TM_SQDIFF_NORMED {
            -1.0
        } else {
            1.0
        };
        let value = if sign > 0.0 {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        Self {
            mode,
            value,
            sign,
            best,
            worst,
        }
    }

    pub fn update(&mut self, val: f64) -> bool {
        if !val.is_finite() {
            return false;
        }
        if val > self.best.max(self.worst) || val < self.best.min(self.worst) {
            return false;
        }
        if self.sign * (self.value - val) >= 0.0 {
            return false;
        }
        self.value = val;
        true
    }

    pub fn confidence(&self) -> f64 {
        if (self.best - self.worst).abs() < 1e-12 {
            0.0
        } else {
            (self.value - self.worst) / (self.best - self.worst)
        }
    }
}

fn sq_diff_match_value(template: &Mat, mask: Option<&Mat>) -> Result<(f64, f64), CvError> {
    let mut inverted = Mat::default();
    core::subtract(
        &Scalar::all(255.0),
        template,
        &mut inverted,
        &core::no_array(),
        -1,
    )?;
    let mut worst_mat = Mat::default();
    core::max(template, &inverted, &mut worst_mat)?;
    let worst = match mask {
        Some(m) => core::norm(&worst_mat, NORM_L2SQR, m)?,
        None => core::norm(&worst_mat, NORM_L2SQR, &core::no_array())?,
    };
    Ok((0.0, worst))
}

fn ccorr_match_value(template: &Mat, mask: Option<&Mat>) -> Result<(f64, f64), CvError> {
    let best = match mask {
        Some(m) => core::norm(template, NORM_L2SQR, m)?,
        None => core::norm(template, NORM_L2SQR, &core::no_array())?,
    };
    Ok((best, 0.0))
}

fn ccoeff_match_value(template: &Mat, mask: Option<&Mat>) -> Result<(f64, f64), CvError> {
    let mut res = Mat::default();
    match mask {
        Some(m) => imgproc::match_template(template, template, &mut res, TM_CCOEFF, m)?,
        None => {
            imgproc::match_template(template, template, &mut res, TM_CCOEFF, &core::no_array())?
        }
    }
    let best = *res.at_2d::<f32>(0, 0)? as f64;
    Ok((best, -best))
}

/// Fast weighted-mask SqDiff matcher mirroring `BetterGenshinImpact`'s `FastSqDiffMatcher.cs`.
pub struct FastSqDiffMatcher {
    pub(crate) source: Vec<Mat>,
    /// 通道平方和 `Σ_c I_c²`（单通道 CV_32F）。
    ///
    /// 原实现按通道各存一张 32F 平方图（C# 版 `_sourceSq` 同样如此），每层 12 字节/像素，
    /// 占 `FastSqDiffMatcher` 常驻内存的 4/5。因为遮罩对每个通道都相同，
    /// `Σ_c Σ_x I_c²·M = Σ_x M·Σ_c I_c²`，所以可以先把通道折叠掉：
    /// 内存降到 4 字节/像素，匹配时平方项也从 3 次 `matchTemplate` 合成 1 次。
    source_sq_sum: Mat,
}

impl FastSqDiffMatcher {
    pub(crate) fn new(source: &Mat, template_size: Size) -> Result<Self, CvError> {
        if source.empty() {
            return Err(CvError::InvalidImage("源图像为空".into()));
        }
        if template_size.width > source.cols() || template_size.height > source.rows() {
            return Err(CvError::InvalidImage("模板图尺寸超过源图像尺寸".into()));
        }

        let mut split_src = Vector::<Mat>::new();
        core::split(source, &mut split_src)?;
        let source: Vec<Mat> = split_src.into_iter().collect();
        let src_refs: Vec<&Mat> = source.iter().collect();
        let source_sq_sum = Self::sq_sum_from(&src_refs)?;

        Ok(Self {
            source,
            source_sq_sum,
        })
    }

    /// 由若干 8U 单通道图构造 `Σ_c I_c²`（单通道 CV_32F）。
    fn sq_sum_from(channels: &[&Mat]) -> Result<Mat, CvError> {
        const SQ_LUT: [f32; 256] = {
            let mut lut = [0.0f32; 256];
            let mut i = 0;
            while i < 256 {
                lut[i] = (i * i) as f32;
                i += 1;
            }
            lut
        };

        let first = channels
            .first()
            .ok_or_else(|| CvError::InvalidImage("源图像没有可用通道".into()))?;
        let rows = first.rows();
        let cols = first.cols();
        if rows <= 0 || cols <= 0 {
            return Err(CvError::InvalidImage("源图像尺寸无效".into()));
        }
        for ch in channels {
            if ch.rows() != rows || ch.cols() != cols || ch.typ() != CV_8UC1 {
                return Err(CvError::InvalidImage(
                    "通道尺寸或类型不匹配（期望 CV_8UC1）".into(),
                ));
            }
        }

        let mut out = Mat::new_rows_cols_with_default(rows, cols, CV_32F, Scalar::all(0.0))?;
        let dst = out.data_typed_mut::<f32>()?;
        if channels.iter().all(|c| c.is_continuous()) {
            let src_slices: Vec<&[u8]> = channels
                .iter()
                .map(|c| c.data_typed::<u8>())
                .collect::<Result<_, _>>()?;
            let (first_src, rest_src) = src_slices.split_first().unwrap();
            for (d, &v) in dst.iter_mut().zip(first_src.iter()) {
                *d = SQ_LUT[v as usize];
            }
            for src in rest_src {
                for (d, &v) in dst.iter_mut().zip(src.iter()) {
                    *d += SQ_LUT[v as usize];
                }
            }
        } else {
            let cols_usize = cols as usize;
            let (first_ch, rest_chs) = channels.split_first().unwrap();
            for r in 0..rows {
                let dst_row = &mut dst[r as usize * cols_usize..(r as usize + 1) * cols_usize];
                let src_row = first_ch.at_row::<u8>(r)?;
                for (d, &v) in dst_row.iter_mut().zip(src_row.iter()) {
                    *d = SQ_LUT[v as usize];
                }
                for ch in rest_chs {
                    let src_row = ch.at_row::<u8>(r)?;
                    for (d, &v) in dst_row.iter_mut().zip(src_row.iter()) {
                        *d += SQ_LUT[v as usize];
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn width(&self) -> i32 {
        self.source.first().map_or(0, |m| m.cols())
    }

    pub fn height(&self) -> i32 {
        self.source.first().map_or(0, |m| m.rows())
    }

    pub(crate) fn pre_process(template: &Mat, mask: &Mat) -> Result<(Vec<Mat>, Mat), CvError> {
        if mask.typ() != CV_8UC1 {
            return Err(CvError::InvalidImage("遮罩必须为 CV_8UC1".into()));
        }
        if template.size()? != mask.size()? {
            return Err(CvError::InvalidImage("模板图与遮罩尺寸不匹配".into()));
        }

        let mut mask_norm = Mat::default();
        mask.convert_to(&mut mask_norm, CV_32F, 1.0 / 255.0, 0.0)?;

        let mut masked_tpl =
            Mat::new_size_with_default(template.size()?, template.typ(), Scalar::all(0.0))?;
        template.copy_to_masked(&mut masked_tpl, mask)?;

        let mut split = Vector::<Mat>::new();
        core::split(&masked_tpl, &mut split)?;
        Ok((split.into_iter().collect(), mask_norm))
    }

    pub fn get_tpl_sum_sq(
        masked_templates: &[Mat],
        channels: Option<&[usize]>,
    ) -> Result<f64, CvError> {
        let mut sum = 0.0;
        match channels {
            Some(chs) => {
                for &idx in chs {
                    if let Some(m) = masked_templates.get(idx) {
                        sum += core::norm(m, NORM_L2SQR, &core::no_array())?;
                    }
                }
            }
            None => {
                for m in masked_templates {
                    sum += core::norm(m, NORM_L2SQR, &core::no_array())?;
                }
            }
        }
        Ok(sum)
    }

    pub fn match_global(
        &self,
        masked_templates: &[Mat],
        mask_f: &Mat,
    ) -> Result<(Point, f64), CvError> {
        let src_refs: Vec<&Mat> = self.source.iter().collect();
        let tpl_refs: Vec<&Mat> = masked_templates.iter().collect();
        self.match_slices(&src_refs, &self.source_sq_sum, &tpl_refs, mask_f)
    }

    pub fn match_roi(
        &self,
        masked_templates: &[Mat],
        mask_f: &Mat,
        rect: Rect,
        channels: Option<&[usize]>,
    ) -> Result<(Point, f64), CvError> {
        match channels {
            None => {
                let mut src_rois = Vec::with_capacity(self.source.len());
                let mut tpl_refs = Vec::with_capacity(masked_templates.len());
                for i in 0..self.source.len() {
                    src_rois.push(Mat::roi(&self.source[i], rect)?.clone_pointee());
                    tpl_refs.push(&masked_templates[i]);
                }
                let src_refs: Vec<&Mat> = src_rois.iter().collect();
                let sq_roi = Mat::roi(&self.source_sq_sum, rect)?.clone_pointee();
                self.match_slices(&src_refs, &sq_roi, &tpl_refs, mask_f)
            }
            Some(chs) => {
                let mut src_rois = Vec::with_capacity(chs.len());
                let mut tpl_refs = Vec::with_capacity(chs.len());
                for &idx in chs {
                    if idx < self.source.len() {
                        src_rois.push(Mat::roi(&self.source[idx], rect)?.clone_pointee());
                        tpl_refs.push(&masked_templates[idx]);
                    }
                }
                let src_refs: Vec<&Mat> = src_rois.iter().collect();
                if src_refs.len() == self.source.len() {
                    let sq_roi = Mat::roi(&self.source_sq_sum, rect)?.clone_pointee();
                    self.match_slices(&src_refs, &sq_roi, &tpl_refs, mask_f)
                } else {
                    let sq_sum = Self::sq_sum_from(&src_refs)?;
                    self.match_slices(&src_refs, &sq_sum, &tpl_refs, mask_f)
                }
            }
        }
    }

    fn match_slices(
        &self,
        source: &[&Mat],
        source_sq_sum: &Mat,
        masked_templates: &[&Mat],
        mask_f: &Mat,
    ) -> Result<(Point, f64), CvError> {
        let n = source.len();
        if masked_templates.len() != n || n == 0 {
            return Err(CvError::InvalidImage(format!(
                "通道数不匹配: source={n}, tpl={}",
                masked_templates.len()
            )));
        }

        let mut cross_corr = Mat::default();
        let mut temp = Mat::default();
        let mut sum = Mat::default();
        imgproc::match_template(
            source[0],
            masked_templates[0],
            &mut cross_corr,
            TM_CCORR,
            &core::no_array(),
        )?;
        for i in 1..n {
            imgproc::match_template(
                source[i],
                masked_templates[i],
                &mut temp,
                TM_CCORR,
                &core::no_array(),
            )?;
            core::add(&cross_corr, &temp, &mut sum, &core::no_array(), -1)?;
            std::mem::swap(&mut cross_corr, &mut sum);
        }

        cross_corr.convert_to(&mut sum, -1, -2.0, 0.0)?;
        std::mem::swap(&mut cross_corr, &mut sum);

        // 平方项：单通道 Σ_c I_c² 与遮罩做一次 CCORR 即可（原来按通道做 3 次再相加）。
        imgproc::match_template(
            source_sq_sum,
            mask_f,
            &mut temp,
            TM_CCORR,
            &core::no_array(),
        )?;
        core::add(&cross_corr, &temp, &mut sum, &core::no_array(), -1)?;
        std::mem::swap(&mut cross_corr, &mut sum);

        let mut min_val = 0.0;
        let mut min_loc = Point::default();
        core::min_max_loc(
            &cross_corr,
            Some(&mut min_val),
            None,
            Some(&mut min_loc),
            None,
            &core::no_array(),
        )?;

        Ok((min_loc, min_val))
    }
}

/// 3x3 quadratic subpixel peak/valley fitting mirroring `SubPixMatch.cs`.
pub(crate) fn subpix_fit(src: &Mat, loc: Point) -> Result<Point2f, CvError> {
    if src.empty() || src.cols() < 3 || src.rows() < 3 {
        return Err(CvError::InvalidImage(
            "SubPixMatch 输入矩阵为空或过小".into(),
        ));
    }
    if loc.x < 0 || loc.y < 0 || loc.x >= src.cols() || loc.y >= src.rows() {
        return Err(CvError::InvalidImage("SubPixMatch 输入坐标越界".into()));
    }

    let clamped_x = loc.x.clamp(1, src.cols() - 2);
    let clamped_y = loc.y.clamp(1, src.rows() - 2);
    let v: [f64; 9] = if src.typ() == CV_32F {
        [
            *src.at_2d::<f32>(clamped_y - 1, clamped_x - 1)? as f64,
            *src.at_2d::<f32>(clamped_y - 1, clamped_x)? as f64,
            *src.at_2d::<f32>(clamped_y - 1, clamped_x + 1)? as f64,
            *src.at_2d::<f32>(clamped_y, clamped_x - 1)? as f64,
            *src.at_2d::<f32>(clamped_y, clamped_x)? as f64,
            *src.at_2d::<f32>(clamped_y, clamped_x + 1)? as f64,
            *src.at_2d::<f32>(clamped_y + 1, clamped_x - 1)? as f64,
            *src.at_2d::<f32>(clamped_y + 1, clamped_x)? as f64,
            *src.at_2d::<f32>(clamped_y + 1, clamped_x + 1)? as f64,
        ]
    } else {
        let roi = Mat::roi(src, Rect::new(clamped_x - 1, clamped_y - 1, 3, 3))?;
        let mut neigh_f64 = Mat::default();
        roi.convert_to(&mut neigh_f64, CV_64FC1, 1.0, 0.0)?;
        let mut buf = [0.0f64; 9];
        for r in 0..3 {
            for c in 0..3 {
                buf[r * 3 + c] = *neigh_f64.at_2d::<f64>(r as i32, c as i32)?;
            }
        }
        buf
    };

    // Direct scalar dot products matching `SubPixMatch.cs` 3x3 quadratic fit coefficients (c0..=c4).
    let c0 = ((v[0] + v[2] + v[3] + v[5] + v[6] + v[8]) - 2.0 * (v[1] + v[4] + v[7])) / 6.0;
    let c1 = ((v[0] + v[1] + v[2] + v[6] + v[7] + v[8]) - 2.0 * (v[3] + v[4] + v[5])) / 6.0;
    let c2 = (v[0] - v[2] - v[6] + v[8]) / 4.0;
    let c3 = ((v[2] + v[5] + v[8]) - (v[0] + v[3] + v[6])) / 6.0;
    let c4 = ((v[6] + v[7] + v[8]) - (v[0] + v[1] + v[2])) / 6.0;

    let discriminant = c2 * c2 - 4.0 * c0 * c1;
    if discriminant.abs() < 1e-20 {
        return Ok(Point2f::new(loc.x as f32, loc.y as f32));
    }

    let offset_x: f64 = ((2.0 * c1 * c3 - c2 * c4) / discriminant).clamp(-1.0, 1.0);
    let offset_y: f64 = ((2.0 * c0 * c4 - c2 * c3) / discriminant).clamp(-1.0, 1.0);
    let fitted_x = offset_x + clamped_x as f64;
    let fitted_y = offset_y + clamped_y as f64;
    // 平台区没有可靠的二次峰面，拟合可能把最佳点拉走数十像素。
    // 亚像素修正只能落在整数最佳点邻域内，否则回退到原最佳点。
    if !fitted_x.is_finite()
        || !fitted_y.is_finite()
        || (fitted_x - loc.x as f64).abs() > 1.0
        || (fitted_y - loc.y as f64).abs() > 1.0
    {
        return Ok(Point2f::new(loc.x as f32, loc.y as f32));
    }
    Ok(Point2f::new(fitted_x as f32, fitted_y as f32))
}

pub(crate) fn match_template_subpix(
    big_mat: &(impl core::MatTraitConst + core::ToInputArray),
    small_mat: &(impl core::MatTraitConst + core::ToInputArray),
    mode: i32,
    mask: Option<&Mat>,
) -> Result<(Point2f, f64), CvError> {
    let mut result = Mat::default();
    match mask {
        Some(m) => imgproc::match_template(big_mat, small_mat, &mut result, mode, m)?,
        None => imgproc::match_template(big_mat, small_mat, &mut result, mode, &core::no_array())?,
    }

    let mut min_val = 0.0;
    let mut max_val = 0.0;
    let mut min_loc = Point::default();
    let mut max_loc = Point::default();
    core::min_max_loc(
        &result,
        Some(&mut min_val),
        Some(&mut max_val),
        Some(&mut min_loc),
        Some(&mut max_loc),
        &core::no_array(),
    )?;

    let (best_loc, best_val) = if mode == TM_SQDIFF || mode == TM_SQDIFF_NORMED {
        (min_loc, min_val)
    } else {
        (max_loc, max_val)
    };

    let sub_loc = if result.cols() >= 3 && result.rows() >= 3 {
        subpix_fit(&result, best_loc)?
    } else {
        Point2f::new(best_loc.x as f32, best_loc.y as f32)
    };
    tracing::trace!(
        target: "bgi::vision",
        event = "template_match",
        kind = "template",
        mode = mode,
        confidence = best_val,
        x = sub_loc.x as f64,
        y = sub_loc.y as f64
    );
    Ok((sub_loc, best_val))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_sq_diff_locates_embedded_patch() {
        let mut big = Mat::zeros(120, 120, core::CV_8UC3)
            .unwrap()
            .to_mat()
            .unwrap();
        let mut tpl = Mat::zeros(52, 52, core::CV_8UC3).unwrap().to_mat().unwrap();
        imgproc::rectangle(
            &mut tpl,
            Rect::new(10, 10, 20, 20),
            Scalar::new(200.0, 120.0, 60.0, 0.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();

        let mut dst_roi = Mat::roi_mut(&mut big, Rect::new(34, 41, 52, 52)).unwrap();
        tpl.copy_to(&mut dst_roi).unwrap();

        let mask = Mat::new_rows_cols_with_default(52, 52, CV_8UC1, Scalar::all(255.0)).unwrap();
        let (masked, mask_f) = FastSqDiffMatcher::pre_process(&tpl, &mask).unwrap();
        let matcher = FastSqDiffMatcher::new(&big, Size::new(52, 52)).unwrap();
        let (loc, val) = matcher.match_global(&masked, &mask_f).unwrap();
        let sum_sq = FastSqDiffMatcher::get_tpl_sum_sq(&masked, None).unwrap();

        assert_eq!(loc, Point::new(34, 41));
        assert!((val + sum_sq).abs() / sum_sq.max(1.0) < 1e-5);
    }

    #[test]
    fn bgr24_mat_matches_bgra_conversion() {
        let bgra = vec![
            11, 22, 33, 255, 44, 55, 66, 128, 77, 88, 99, 0, 10, 20, 30, 200,
        ];
        let bgr = vec![11, 22, 33, 44, 55, 66, 77, 88, 99, 10, 20, 30];
        let m_from_bgra = frame_to_bgr_mat(&bgra, 2, 2, false).unwrap();
        let m_from_bgr = frame_to_bgr_mat(&bgr, 2, 2, true).unwrap();
        assert_eq!(
            m_from_bgra.data_bytes().unwrap(),
            m_from_bgr.data_bytes().unwrap()
        );
    }

    #[test]
    fn extract_minimap_from_bytes_matches_full_frame_for_bgr24_and_bgra32() {
        let (w, h) = (1920u32, 1080u32);
        let pixels = (w * h) as usize;
        let mut bgr = vec![0u8; pixels * 3];
        let mut bgra = vec![0u8; pixels * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * w as usize + x;
                let b = ((x * 3 + y) & 0xff) as u8;
                let g = ((x + y * 5) & 0xff) as u8;
                let r = ((x * 7 ^ y * 11) & 0xff) as u8;
                bgr[i * 3] = b;
                bgr[i * 3 + 1] = g;
                bgr[i * 3 + 2] = r;
                bgra[i * 4] = b;
                bgra[i * 4 + 1] = g;
                bgra[i * 4 + 2] = r;
                bgra[i * 4 + 3] = 255;
            }
        }

        let full_bgr = frame_to_bgr_mat(&bgr, w, h, true).unwrap();
        let expected_bgr = extract_minimap_bgr(&full_bgr).unwrap();
        let actual_bgr = extract_minimap_bgr_from_bytes(&bgr, w, h, true).unwrap();
        assert_eq!(
            actual_bgr.data_bytes().unwrap(),
            expected_bgr.data_bytes().unwrap()
        );

        let full_bgra = frame_to_bgr_mat(&bgra, w, h, false).unwrap();
        let expected_bgra = extract_minimap_bgr(&full_bgra).unwrap();
        let actual_bgra = extract_minimap_bgr_from_bytes(&bgra, w, h, false).unwrap();
        assert_eq!(
            actual_bgra.data_bytes().unwrap(),
            expected_bgra.data_bytes().unwrap()
        );
    }

    #[test]
    fn with_minimap_bgr_view_matches_extract_minimap_from_bytes() {
        let (w, h) = (1920u32, 1080u32);
        let pixels = (w * h) as usize;
        let mut bgr = vec![0u8; pixels * 3];
        let mut bgra = vec![0u8; pixels * 4];
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * w as usize + x;
                let b = ((x * 3 + y) & 0xff) as u8;
                let g = ((x + y * 5) & 0xff) as u8;
                let r = ((x * 7 ^ y * 11) & 0xff) as u8;
                bgr[i * 3] = b;
                bgr[i * 3 + 1] = g;
                bgr[i * 3 + 2] = r;
                bgra[i * 4] = b;
                bgra[i * 4 + 1] = g;
                bgra[i * 4 + 2] = r;
                bgra[i * 4 + 3] = 255;
            }
        }

        let expected_bgr = extract_minimap_bgr_from_bytes(&bgr, w, h, true).unwrap();
        let bgr_bytes: Vec<u8> = with_minimap_bgr_view::<_, CvError, _>(&bgr, w, h, true, |view| {
            assert!(!view.is_continuous());
            let cloned = view.try_clone()?;
            Ok(cloned.data_bytes()?.to_vec())
        })
        .unwrap();
        assert_eq!(bgr_bytes.as_slice(), expected_bgr.data_bytes().unwrap());

        let expected_bgra = extract_minimap_bgr_from_bytes(&bgra, w, h, false).unwrap();
        let bgra_bytes: Vec<u8> =
            with_minimap_bgr_view::<_, CvError, _>(&bgra, w, h, false, |view| {
                assert!(view.is_continuous());
                Ok(view.data_bytes()?.to_vec())
            })
            .unwrap();
        assert_eq!(bgra_bytes.as_slice(), expected_bgra.data_bytes().unwrap());
    }
}
