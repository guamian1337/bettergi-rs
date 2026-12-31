use opencv::core::{
    self, CV_8UC1, CV_32F, CV_64FC1, Mat, MatTraitConst, MatTraitConstManual,
    MatTraitManual, NORM_L2SQR, Point, Point2f, Rect, Scalar, Size, Vector,
};
use opencv::imgproc::{
    self, TM_CCOEFF_NORMED, TM_CCORR, TM_CCORR_NORMED, TM_SQDIFF, TM_SQDIFF_NORMED,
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

/// Fast weighted-mask SqDiff matcher mirroring `BetterGenshinImpact`'s `FastSqDiffMatcher.cs`.
pub struct FastSqDiffMatcher {
    pub(crate) source: Vec<Mat>,
    /// 通道平方和 `Σ_c I_c²`（单通道 CV_32F）。
    ///
    /// 原实现按通道各存一张 32F 平方图（C# 版 `_sourceSq` 同样如此），每层 12 字节/像素，
    /// 占 `FastSqDiffMatcher` 常驻内存的 4/5。因为遮罩对每个通道都相同，
    /// `Σ_c Σ_x I_c²·M = Σ_x M·Σ_c I_c²`，所以可以先把通道折叠掉：
    /// 内存降到 4 字节/像素，匹配时平方项也从 3 次 `matchTemplate` 合成 1 次。
    pub(crate) source_sq_sum: Mat,
}

impl FastSqDiffMatcher {
    #[cfg(test)]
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

    #[cfg(test)]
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

/// 预处理后的逐通道零均值归一化模板（用于 [`FastZnccMatcher`]）。
///
/// 对任意逐通道正仿射光照/染色混合变换 $T_c(x) = a_c I_c(x) + b_c\;(a_c > 0)$：
/// - 逐通道去均值消除加性染色偏置 $b_c$，逐通道单位化消除模板侧正缩放因子 $a_c$，
///   因此单个通道内的 ZNCC 分数具备正仿射不变性（源图侧叠加方差正则底噪 `var_floor_ch` 以抑制平坦区假高分）；
/// - 若某通道因极端过曝/红雾截断导致有效标准差过低（$\sigma_{T,c} < 2.0$），自动剔除该失效通道；
/// - 其余有效通道按截顶信号能量 $\min(\sigma_{T,c}, 25.0)^2$ 加权并限制单通道最大权重 $\le 0.55$
///   （有效通道数 $\ge 2$ 时）后重新归一化，使多通道综合分对逐通道加性偏置 $b_c$ 及全局等比例正缩放保持不变，
///   在非等比例通道缩放下各通道权重平滑有界调整，既抑制低方差弱噪声通道，也防止高方差彩色污染通道垄断得分。
pub struct PreparedZnccTemplate {
    /// 原始模板通道数（`3` 表示 BGR 彩色，`1` 表示单通道灰度）。
    pub(crate) source_channels: usize,
    /// 有效通道的 `(channel_idx, energy_weight, unit_zero_mean_masked_f32_template)`，权重和为 `1.0`。
    pub(crate) active_channels: Vec<(usize, f32, Mat)>,
    /// 二值掩膜（`CV_32F`，取值为 `0.0` 或 `1.0`）。
    pub(crate) mask_f: Mat,
    /// `1.0 / count_non_zero(mask)`。
    pub(crate) inv_n: f64,
    /// 单通道方差正则化底噪 `N * sigma_0^2`，防止纯海面/纯色平地除零产生假高分。
    pub(crate) var_floor_ch: f64,
}

impl PreparedZnccTemplate {
    /// 平坦区域每像素方差正则化标准差（灰度级）。
    const FLAT_SIGMA_FLOOR: f64 = 6.0;
    /// 认定通道未被饱和截断的最低有效标准差（灰度级）。
    const MIN_CHANNEL_STDDEV: f64 = 2.0;
    /// 能量加权时单通道标准差软截顶上限（灰度级），防止高方差彩色污染反向放大坏通道权重。
    const WEIGHT_STDDEV_CAP: f64 = 25.0;
    /// 多通道（`>= 2` 个有效通道）时单通道最大权重上限，防止单一高方差通道垄断综合得分。
    const MAX_CHANNEL_WEIGHT: f64 = 0.55;

    /// 计算防污染限幅后的通道能量权重（权重和归一化为 `1.0`）。
    ///
    /// 先以 `sd.min(WEIGHT_STDDEV_CAP)^2` 计算各通道截顶能量，再在有效通道数 `>= 2` 时
    /// 通过迭代封顶重分配（water-filling）将单通道权重限制在 `MAX_CHANNEL_WEIGHT` 内。
    fn compute_capped_energy_weights(stddevs: &[f64]) -> Vec<f32> {
        let k = stddevs.len();
        if k == 0 {
            return Vec::new();
        }
        if k == 1 {
            return vec![1.0f32];
        }

        let energies: Vec<f64> = stddevs
            .iter()
            .map(|&sd| {
                if sd.is_finite() && sd > 0.0 {
                    let capped = sd.min(Self::WEIGHT_STDDEV_CAP);
                    capped * capped
                } else {
                    0.0
                }
            })
            .collect();
        let energy_sum: f64 = energies.iter().sum();
        if !energy_sum.is_finite() || energy_sum <= 1e-9 {
            return vec![1.0f32 / (k as f32); k];
        }

        let max_w = Self::MAX_CHANNEL_WEIGHT.max(1.0 / (k as f64));
        let mut weights = vec![0.0f64; k];
        let mut capped = vec![false; k];
        let mut remaining_budget = 1.0f64;

        loop {
            let free_energy: f64 = energies
                .iter()
                .enumerate()
                .filter(|&(i, _)| !capped[i])
                .map(|(_, &e)| e)
                .sum();
            let free_count = capped.iter().filter(|&&c| !c).count();
            if free_count == 0 {
                break;
            }
            let budget_before = remaining_budget;
            let mut newly_capped = false;
            for i in 0..k {
                if capped[i] {
                    continue;
                }
                let w = if free_energy.is_finite() && free_energy > 1e-12 {
                    budget_before * (energies[i] / free_energy)
                } else {
                    budget_before / (free_count as f64)
                };
                if w > max_w {
                    weights[i] = max_w;
                    capped[i] = true;
                    remaining_budget = (remaining_budget - max_w).max(0.0);
                    newly_capped = true;
                } else {
                    weights[i] = w;
                }
            }
            if !newly_capped {
                break;
            }
        }

        let total: f64 = weights.iter().sum();
        if total.is_finite() && total > 1e-12 {
            weights.into_iter().map(|w| (w / total) as f32).collect()
        } else {
            vec![1.0f32 / (k as f32); k]
        }
    }

    pub(crate) fn from_bgr(template: &Mat, mask: &Mat) -> Result<Option<Self>, CvError> {
        if mask.typ() != CV_8UC1 {
            return Err(CvError::InvalidImage("遮罩必须为 CV_8UC1".into()));
        }
        if template.size()? != mask.size()? {
            return Err(CvError::InvalidImage("模板图与遮罩尺寸不匹配".into()));
        }
        let n_valid = core::count_non_zero(mask)? as f64;
        if n_valid < 16.0 {
            return Ok(None);
        }
        let inv_n = 1.0 / n_valid;

        let mut mask_f = Mat::default();
        mask.convert_to(&mut mask_f, CV_32F, 1.0 / 255.0, 0.0)?;

        let mut split = Vector::<Mat>::new();
        core::split(template, &mut split)?;
        let n_ch = split.len();

        let mut candidates: Vec<(usize, f64, Mat)> = Vec::with_capacity(n_ch);
        for c in 0..n_ch {
            let ch = split.get(c)?;
            let mean = core::mean(&ch, mask)?[0];
            if !mean.is_finite() {
                continue;
            }
            let mut ch_f = Mat::default();
            ch.convert_to(&mut ch_f, CV_32F, 1.0, -mean)?;
            let mut masked = Mat::default();
            core::multiply(&ch_f, &mask_f, &mut masked, 1.0, CV_32F)?;
            let norm_sq = core::norm(&masked, NORM_L2SQR, &core::no_array())?;
            if !norm_sq.is_finite() || norm_sq <= 1e-6 {
                continue;
            }
            let stddev = (norm_sq * inv_n).sqrt();
            if !stddev.is_finite() {
                continue;
            }
            let mut unit = Mat::default();
            masked.convert_to(&mut unit, CV_32F, 1.0 / norm_sq.sqrt(), 0.0)?;
            candidates.push((c, stddev, unit));
        }
        if candidates.is_empty() {
            return Ok(None);
        }

        let mut kept: Vec<(usize, f64, Mat)> = candidates
            .iter()
            .filter(|(_, sd, _)| *sd >= Self::MIN_CHANNEL_STDDEV)
            .map(|(c, sd, m)| (*c, *sd, m.clone()))
            .collect();
        if kept.is_empty() {
            // 极端低对比度兜底：至少保留对比度最高的单通道
            candidates.sort_by(|a, b| b.1.total_cmp(&a.1));
            kept.push(candidates.into_iter().next().unwrap());
        }
        let stddevs: Vec<f64> = kept.iter().map(|(_, sd, _)| *sd).collect();
        let weights = Self::compute_capped_energy_weights(&stddevs);
        let active_channels: Vec<(usize, f32, Mat)> = kept
            .into_iter()
            .zip(weights)
            .map(|((c, _, m), w)| (c, w, m))
            .collect();

        Ok(Some(Self {
            source_channels: n_ch,
            active_channels,
            mask_f,
            inv_n,
            var_floor_ch: n_valid * Self::FLAT_SIGMA_FLOOR * Self::FLAT_SIGMA_FLOOR,
        }))
    }
}

/// 逐通道独立掩膜 ZNCC 快速粗匹配器（替代对光照敏感的 `FastSqDiffMatcher`）。
///
/// 相比 `FastSqDiffMatcher`：
/// 1. 单个通道内的 ZNCC 消除加性染色偏置 $b_c$ 与模板侧正缩放 $a_c > 0$，配合截顶限幅能量加权、
///    饱和通道自动剔除与源图侧方差底噪正则（`var_floor_ch`），对红雾/紫雾/暗夜/活动染色及
///    局域高方差彩色污染具备高鲁棒性，且纯色平坦区不会产生假高分。
/// 2. 无需常驻 `source_sq_sum`（仅存 `CV_8UC1` 逐通道原图），粗匹配常驻内存从 7 B/px 降至 3 B/px。
pub struct FastZnccMatcher {
    pub(crate) source: Vec<Mat>,
}

impl FastZnccMatcher {
    pub(crate) fn new(source: &Mat, template_size: Size) -> Result<Self, CvError> {
        if source.empty() {
            return Err(CvError::InvalidImage("源图像为空".into()));
        }
        if template_size.width > source.cols() || template_size.height > source.rows() {
            return Err(CvError::InvalidImage("模板图尺寸超过源图像尺寸".into()));
        }
        let mut split_src = Vector::<Mat>::new();
        core::split(source, &mut split_src)?;
        Ok(Self {
            source: split_src.into_iter().collect(),
        })
    }

    pub fn width(&self) -> i32 {
        self.source.first().map_or(0, |m| m.cols())
    }

    pub fn height(&self) -> i32 {
        self.source.first().map_or(0, |m| m.rows())
    }

    pub fn match_global(&self, tpl: &PreparedZnccTemplate) -> Result<(Point, f64), CvError> {
        let src_refs: Vec<&Mat> = self.source.iter().collect();
        self.match_slices(&src_refs, tpl)
    }

    pub fn match_roi(
        &self,
        tpl: &PreparedZnccTemplate,
        rect: Rect,
    ) -> Result<(Point, f64), CvError> {
        let mut rois = Vec::with_capacity(self.source.len());
        for ch in &self.source {
            rois.push(Mat::roi(ch, rect)?.clone_pointee());
        }
        let src_refs: Vec<&Mat> = rois.iter().collect();
        self.match_slices(&src_refs, tpl)
    }

    /// 单遍融合精匹配通道的纯切片内核（无越界检查、无分支 `max`、利于 LLVM 向量化）。
    #[inline(always)]
    fn accumulate_zncc_slices(
        acc: &mut [f32],
        num: &[f32],
        sq: &[f32],
        mean: &[f32],
        inv_n: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) {
        let n = acc.len().min(num.len()).min(sq.len()).min(mean.len());
        let acc = &mut acc[..n];
        let num = &num[..n];
        let sq = &sq[..n];
        let mean = &mean[..n];
        if is_first {
            for i in 0..n {
                let m = mean[i];
                let d = sq[i] - inv_n * m * m;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[i] = weight * num[i] / (pos + var_floor).sqrt();
            }
        } else {
            for i in 0..n {
                let m = mean[i];
                let d = sq[i] - inv_n * m * m;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[i] += weight * num[i] / (pos + var_floor).sqrt();
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2", enable = "fma")]
    unsafe fn accumulate_zncc_slices_avx2(
        acc: &mut [f32],
        num: &[f32],
        sq: &[f32],
        mean: &[f32],
        inv_n: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) {
        Self::accumulate_zncc_slices(acc, num, sq, mean, inv_n, var_floor, weight, is_first);
    }

    /// 粗匹配单行融合内核（`i32` 和积分图 + `f64` 平方积分图）。
    ///
    /// 编译器优化要点：
    /// 1. 在行外切出等长 `out_cols` 切片，彻底消除内层 10 处二维索引越界检查；
    /// 2. 用 `if d > 0.0 { d } else { 0.0 }` 替代 `.max(0.0)`，避免 IEEE NaN 语义阻断硬件 `vmaxps`；
    /// 3. 将 `is_first` 分支外提并移除内层 `is_finite()` 分支（`var_floor >= 576.0` 保证分母恒正），
    ///    使 LLVM 稳定生成连续 SIMD 向量指令。
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn box_zncc_row_i32(
        acc: &mut [f32],
        num: &[f32],
        st_l: &[i32],
        st_r: &[i32],
        sb_l: &[i32],
        sb_r: &[i32],
        qt_l: &[f64],
        qt_r: &[f64],
        qb_l: &[f64],
        qb_r: &[f64],
        inv_box: f32,
        scale_var: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) {
        let n = acc
            .len()
            .min(num.len())
            .min(st_l.len())
            .min(st_r.len())
            .min(sb_l.len())
            .min(sb_r.len())
            .min(qt_l.len())
            .min(qt_r.len())
            .min(qb_l.len())
            .min(qb_r.len());
        let acc = &mut acc[..n];
        let num = &num[..n];
        let st_l = &st_l[..n];
        let st_r = &st_r[..n];
        let sb_l = &sb_l[..n];
        let sb_r = &sb_r[..n];
        let qt_l = &qt_l[..n];
        let qt_r = &qt_r[..n];
        let qb_l = &qb_l[..n];
        let qb_r = &qb_r[..n];

        if is_first {
            for x in 0..n {
                let s = (sb_r[x] - st_r[x] - sb_l[x] + st_l[x]) as f32;
                let q = (qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x]) as f32;
                let d = q - s * s * inv_box;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[x] = weight * num[x] / (scale_var * pos + var_floor).sqrt();
            }
        } else {
            for x in 0..n {
                let s = (sb_r[x] - st_r[x] - sb_l[x] + st_l[x]) as f32;
                let q = (qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x]) as f32;
                let d = q - s * s * inv_box;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[x] += weight * num[x] / (scale_var * pos + var_floor).sqrt();
            }
        }
    }

    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[target_feature(enable = "avx2", enable = "fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn box_zncc_plane_i32_avx2(
        acc_s: &mut [f32],
        num_s: &[f32],
        sum_s: &[i32],
        sq_s: &[f64],
        out_rows: usize,
        out_cols: usize,
        istride: usize,
        w_box: usize,
        h_box: usize,
        inv_box: f32,
        scale_var: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) {
        for y in 0..out_rows {
            let r0 = y * istride;
            let r1 = (y + h_box) * istride;
            let row_off = y * out_cols;
            Self::box_zncc_row_i32(
                &mut acc_s[row_off..row_off + out_cols],
                &num_s[row_off..row_off + out_cols],
                &sum_s[r0..r0 + out_cols],
                &sum_s[r0 + w_box..r0 + w_box + out_cols],
                &sum_s[r1..r1 + out_cols],
                &sum_s[r1 + w_box..r1 + w_box + out_cols],
                &sq_s[r0..r0 + out_cols],
                &sq_s[r0 + w_box..r0 + w_box + out_cols],
                &sq_s[r1..r1 + out_cols],
                &sq_s[r1 + w_box..r1 + w_box + out_cols],
                inv_box,
                scale_var,
                var_floor,
                weight,
                is_first,
            );
        }
    }

    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn box_zncc_row_f64(
        acc: &mut [f32],
        num: &[f32],
        st_l: &[f64],
        st_r: &[f64],
        sb_l: &[f64],
        sb_r: &[f64],
        qt_l: &[f64],
        qt_r: &[f64],
        qb_l: &[f64],
        qb_r: &[f64],
        inv_box: f32,
        scale_var: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) {
        let n = acc
            .len()
            .min(num.len())
            .min(st_l.len())
            .min(st_r.len())
            .min(sb_l.len())
            .min(sb_r.len())
            .min(qt_l.len())
            .min(qt_r.len())
            .min(qb_l.len())
            .min(qb_r.len());
        let acc = &mut acc[..n];
        let num = &num[..n];
        let st_l = &st_l[..n];
        let st_r = &st_r[..n];
        let sb_l = &sb_l[..n];
        let sb_r = &sb_r[..n];
        let qt_l = &qt_l[..n];
        let qt_r = &qt_r[..n];
        let qb_l = &qb_l[..n];
        let qb_r = &qb_r[..n];

        if is_first {
            for x in 0..n {
                let s = (sb_r[x] - st_r[x] - sb_l[x] + st_l[x]) as f32;
                let q = (qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x]) as f32;
                let d = q - s * s * inv_box;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[x] = weight * num[x] / (scale_var * pos + var_floor).sqrt();
            }
        } else {
            for x in 0..n {
                let s = (sb_r[x] - st_r[x] - sb_l[x] + st_l[x]) as f32;
                let q = (qb_r[x] - qt_r[x] - qb_l[x] + qt_l[x]) as f32;
                let d = q - s * s * inv_box;
                let pos = if d > 0.0 { d } else { 0.0 };
                acc[x] += weight * num[x] / (scale_var * pos + var_floor).sqrt();
            }
        }
    }

    /// 将单通道的协方差图 `num`、窗口平方和 `sq_sum` 与窗口和 `mean_sum`
    /// 在单遍连续内存遍历中融合累加到 `acc`：
    /// `acc[i] += weight * num[i] / sqrt(max(sq_sum[i] - inv_n * mean_sum[i]^2, 0) + var_floor)`。
    fn accumulate_zncc_channel(
        acc: &mut Mat,
        num: &Mat,
        sq_sum: &Mat,
        mean_sum: &Mat,
        inv_n: f32,
        var_floor: f32,
        weight: f32,
        is_first: bool,
    ) -> Result<(), CvError> {
        let rows = num.rows();
        let cols = num.cols();
        if is_first || acc.empty() || acc.rows() != rows || acc.cols() != cols {
            *acc = Mat::new_rows_cols_with_default(rows, cols, CV_32F, Scalar::all(0.0))?;
        }
        let acc_s = acc.data_typed_mut::<f32>()?;
        let num_s = num.data_typed::<f32>()?;
        let sq_s = sq_sum.data_typed::<f32>()?;
        let mean_s = mean_sum.data_typed::<f32>()?;

        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
            unsafe {
                Self::accumulate_zncc_slices_avx2(
                    acc_s, num_s, sq_s, mean_s, inv_n, var_floor, weight, is_first,
                );
            }
            return Ok(());
        }
        Self::accumulate_zncc_slices(
            acc_s, num_s, sq_s, mean_s, inv_n, var_floor, weight, is_first,
        );
        Ok(())
    }

    /// 在预计算好的多通道 `CV_32F` ROI（例如全色锐化后的 `0.5x` 彩色精图）上执行逐通道独立掩膜 ZNCC，
    /// 并做 3×3 二次曲面亚像素拟合。
    ///
    /// 与 [`FastZnccMatcher::match_slices`] 共用同一方差正则底噪（`var_floor_ch`）与自动饱和通道屏蔽逻辑，
    /// 避免纯海面/纯雪地等平坦区在 OpenCV 原生 `TM_CCOEFF_NORMED` 下因缺少方差下界产生假高分。
    pub(crate) fn match_f32_channels_subpix(
        source_f32: &[Mat],
        tpl: &PreparedZnccTemplate,
    ) -> Result<(Point2f, f64), CvError> {
        if source_f32.is_empty() || tpl.active_channels.is_empty() {
            return Err(CvError::InvalidImage("ZNCC 源图像或模板通道为空".into()));
        }
        let inv_n = tpl.inv_n as f32;
        let var_floor = tpl.var_floor_ch as f32;

        let mut acc = Mat::default();
        let mut ch_sq = Mat::default();
        let mut num = Mat::default();
        let mut sq_sum = Mat::default();
        let mut mean_sum = Mat::default();

        for (step, (ch_idx, weight, unit_tpl)) in tpl.active_channels.iter().enumerate() {
            let Some(src_ch) = source_f32.get(*ch_idx) else {
                return Err(CvError::InvalidImage(format!(
                    "ZNCC 通道索引越界: ch_idx={ch_idx}, source_channels={}",
                    source_f32.len()
                )));
            };
            imgproc::match_template(src_ch, unit_tpl, &mut num, TM_CCORR, &core::no_array())?;
            imgproc::match_template(
                src_ch,
                &tpl.mask_f,
                &mut mean_sum,
                TM_CCORR,
                &core::no_array(),
            )?;
            core::multiply(src_ch, src_ch, &mut ch_sq, 1.0, CV_32F)?;
            imgproc::match_template(
                &ch_sq,
                &tpl.mask_f,
                &mut sq_sum,
                TM_CCORR,
                &core::no_array(),
            )?;
            Self::accumulate_zncc_channel(
                &mut acc,
                &num,
                &sq_sum,
                &mean_sum,
                inv_n,
                var_floor,
                *weight,
                step == 0,
            )?;
        }

        let mut max_val = 0.0;
        let mut max_loc = Point::default();
        core::min_max_loc(
            &acc,
            None,
            Some(&mut max_val),
            None,
            Some(&mut max_loc),
            &core::no_array(),
        )?;
        let sub_loc = if acc.cols() >= 3 && acc.rows() >= 3 {
            subpix_fit(&acc, max_loc)?
        } else {
            Point2f::new(max_loc.x as f32, max_loc.y as f32)
        };
        Ok((sub_loc, max_val))
    }

    fn match_slices(
        &self,
        source: &[&Mat],
        tpl: &PreparedZnccTemplate,
    ) -> Result<(Point, f64), CvError> {
        if source.is_empty() || tpl.active_channels.is_empty() {
            return Err(CvError::InvalidImage("ZNCC 源图像或模板通道为空".into()));
        }
        let n_valid = 1.0f64 / tpl.inv_n;
        let var_floor = tpl.var_floor_ch;

        let mut acc = Mat::default();
        let mut ch_f = Mat::default();
        let mut num = Mat::default();
        let mut isum = Mat::default();
        let mut isq = Mat::default();

        for (step, (ch_idx, weight_ref, unit_tpl)) in tpl.active_channels.iter().enumerate() {
            let weight = *weight_ref;
            let Some(&src_ch) = source.get(*ch_idx) else {
                return Err(CvError::InvalidImage(format!(
                    "ZNCC 通道索引越界: ch_idx={ch_idx}, source_channels={}",
                    source.len()
                )));
            };
            let w_box = unit_tpl.cols() as usize;
            let h_box = unit_tpl.rows() as usize;
            let inv_box = 1.0f64 / ((w_box * h_box).max(1) as f64);

            // 分子使用带精确图标/扇形遮罩的零均值单位模板做 1 次 CCORR，
            // 分母使用 O(W*H) 积分图（integral2）替代原 2 次 mask 2D FFT：
            // 三通道总 FFT 次数由 9 次降至 3 次（全图扫描提速 ~2x），且粗定位区分度稳中有升。
            src_ch.convert_to(&mut ch_f, CV_32F, 1.0, 0.0)?;
            imgproc::match_template(&ch_f, unit_tpl, &mut num, TM_CCORR, &core::no_array())?;

            let pixel_count = (src_ch.rows() as usize).saturating_mul(src_ch.cols() as usize);
            let use_i32_sum = pixel_count <= 4_000_000;
            let sdepth = if use_i32_sum { core::CV_32S } else { core::CV_64F };
            imgproc::integral2(src_ch, &mut isum, &mut isq, sdepth, core::CV_64F)?;

            let out_rows = num.rows() as usize;
            let out_cols = num.cols() as usize;
            let istride = isum.cols() as usize;
            if step == 0 {
                acc = Mat::new_rows_cols_with_default(
                    num.rows(),
                    num.cols(),
                    CV_32F,
                    Scalar::all(0.0),
                )?;
            }
            let acc_s = acc.data_typed_mut::<f32>()?;
            let num_s = num.data_typed::<f32>()?;
            let sq_s = isq.data_typed::<f64>()?;
            let inv_box_f = inv_box as f32;
            let scale_var = (n_valid * inv_box) as f32;
            let vf = var_floor as f32;
            let is_first = step == 0;

            if use_i32_sum {
                let sum_s = isum.data_typed::<i32>()?;
                #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
                let dispatched = if std::is_x86_feature_detected!("avx2")
                    && std::is_x86_feature_detected!("fma")
                {
                    unsafe {
                        Self::box_zncc_plane_i32_avx2(
                            acc_s, num_s, sum_s, sq_s, out_rows, out_cols, istride, w_box, h_box,
                            inv_box_f, scale_var, vf, weight, is_first,
                        );
                    }
                    true
                } else {
                    false
                };
                #[cfg(not(any(target_arch = "x86", target_arch = "x86_64")))]
                let dispatched = false;

                if !dispatched {
                    for y in 0..out_rows {
                        let r0 = y * istride;
                        let r1 = (y + h_box) * istride;
                        let row_off = y * out_cols;
                        Self::box_zncc_row_i32(
                            &mut acc_s[row_off..row_off + out_cols],
                            &num_s[row_off..row_off + out_cols],
                            &sum_s[r0..r0 + out_cols],
                            &sum_s[r0 + w_box..r0 + w_box + out_cols],
                            &sum_s[r1..r1 + out_cols],
                            &sum_s[r1 + w_box..r1 + w_box + out_cols],
                            &sq_s[r0..r0 + out_cols],
                            &sq_s[r0 + w_box..r0 + w_box + out_cols],
                            &sq_s[r1..r1 + out_cols],
                            &sq_s[r1 + w_box..r1 + w_box + out_cols],
                            inv_box_f,
                            scale_var,
                            vf,
                            weight,
                            is_first,
                        );
                    }
                }
            } else {
                let sum_s = isum.data_typed::<f64>()?;
                for y in 0..out_rows {
                    let r0 = y * istride;
                    let r1 = (y + h_box) * istride;
                    let row_off = y * out_cols;
                    Self::box_zncc_row_f64(
                        &mut acc_s[row_off..row_off + out_cols],
                        &num_s[row_off..row_off + out_cols],
                        &sum_s[r0..r0 + out_cols],
                        &sum_s[r0 + w_box..r0 + w_box + out_cols],
                        &sum_s[r1..r1 + out_cols],
                        &sum_s[r1 + w_box..r1 + w_box + out_cols],
                        &sq_s[r0..r0 + out_cols],
                        &sq_s[r0 + w_box..r0 + w_box + out_cols],
                        &sq_s[r1..r1 + out_cols],
                        &sq_s[r1 + w_box..r1 + w_box + out_cols],
                        inv_box_f,
                        scale_var,
                        vf,
                        weight,
                        is_first,
                    );
                }
            }
        }

        let mut max_val = 0.0;
        let mut max_loc = Point::default();
        core::min_max_loc(
            &acc,
            None,
            Some(&mut max_val),
            None,
            Some(&mut max_loc),
            &core::no_array(),
        )?;
        Ok((max_loc, max_val))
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
    if mode == TM_CCOEFF_NORMED || mode == TM_CCORR_NORMED || mode == TM_SQDIFF_NORMED {
        core::patch_na_ns(&mut result, 0.0)?;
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
    fn fast_zncc_is_invariant_to_red_fog_alpha_blend_and_channel_saturation() {
        // 构造含多尺度纹理的 140x140 彩色地图，并植入一块与红雾均值相同的纯平干扰区。
        let mut big = Mat::new_rows_cols_with_default(
            140,
            140,
            core::CV_8UC3,
            Scalar::new(60.0, 120.0, 210.0, 0.0),
        )
        .unwrap();
        {
            let data = big.data_bytes_mut().unwrap();
            for y in 0..140usize {
                for x in 0..140usize {
                    // 右半边留出平滑干扰区（颜色接近橙红），左半边放结构化地形
                    let idx = (y * 140 + x) * 3;
                    if x < 90 {
                        let ridge = (((x as f32 * 0.17).sin() + (y as f32 * 0.13).cos()) * 42.0)
                            + ((((x * 7 + y * 11) % 23) as f32) - 11.0) * 3.0;
                        let b = (150.0 + ridge * 0.9).clamp(20.0, 235.0) as u8;
                        let g = (145.0 - ridge * 0.7).clamp(20.0, 235.0) as u8;
                        let r = (95.0 + ridge * 0.6).clamp(20.0, 235.0) as u8;
                        data[idx] = b;
                        data[idx + 1] = g;
                        data[idx + 2] = r;
                    }
                }
            }
        }

        let (tx, ty) = (21, 33);
        let patch = Mat::roi(&big, Rect::new(tx, ty, 52, 52))
            .unwrap()
            .try_clone()
            .unwrap();
        let mask = Mat::new_rows_cols_with_default(52, 52, CV_8UC1, Scalar::all(255.0)).unwrap();
        let matcher = FastZnccMatcher::new(&big, Size::new(52, 52)).unwrap();

        // 1. 强橙红 Alpha 混合（alpha=0.55, C=(40, 100, 240)），加非等比例通道缩放
        let mut tinted = patch.try_clone().unwrap();
        {
            let src = patch.data_bytes().unwrap();
            let dst = tinted.data_bytes_mut().unwrap();
            for i in 0..(52 * 52) {
                let p = i * 3;
                dst[p] = (0.45 * src[p] as f32 + 0.55 * 40.0).clamp(0.0, 255.0) as u8;
                dst[p + 1] = (0.50 * src[p + 1] as f32 + 0.50 * 100.0).clamp(0.0, 255.0) as u8;
                dst[p + 2] = (0.35 * src[p + 2] as f32 + 0.65 * 240.0).clamp(0.0, 255.0) as u8;
            }
        }
        let prep_tinted = PreparedZnccTemplate::from_bgr(&tinted, &mask)
            .unwrap()
            .unwrap();
        let (loc_tinted, score_tinted) = matcher.match_global(&prep_tinted).unwrap();
        assert_eq!(loc_tinted, Point::new(tx, ty));
        assert!(
            score_tinted > 0.90,
            "red-fog alpha-blended patch must score > 0.90, got {score_tinted:.4}"
        );

        // 2. 极端单通道过曝截断：R 通道全部饱和为 255，自动屏蔽 R 通道并依靠 B/G 精确命中
        let mut saturated = tinted.try_clone().unwrap();
        {
            let dst = saturated.data_bytes_mut().unwrap();
            for i in 0..(52 * 52) {
                dst[i * 3 + 2] = 255;
            }
        }
        let prep_sat = PreparedZnccTemplate::from_bgr(&saturated, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep_sat.active_channels.len(), 2);
        let (loc_sat, score_sat) = matcher.match_global(&prep_sat).unwrap();
        assert_eq!(loc_sat, Point::new(tx, ty));
        assert!(
            score_sat > 0.90,
            "R-saturated patch must still score > 0.90, got {score_sat:.4}"
        );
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

    #[test]
    fn prepared_zncc_weights_sum_to_one_and_rejects_flat_or_non_finite() {
        let mask =
            Mat::new_rows_cols_with_default(52, 52, CV_8UC1, Scalar::all(255.0)).unwrap();

        // 1. 全平坦三通道图 -> 应返回 Ok(None)
        let flat = Mat::new_rows_cols_with_default(
            52,
            52,
            core::CV_8UC3,
            Scalar::new(90.0, 140.0, 180.0, 0.0),
        )
        .unwrap();
        assert!(PreparedZnccTemplate::from_bgr(&flat, &mask).unwrap().is_none());

        // 2. 有效掩膜像素不足 16 -> 应返回 Ok(None)
        let mut tiny_mask =
            Mat::new_rows_cols_with_default(52, 52, CV_8UC1, Scalar::all(0.0)).unwrap();
        imgproc::rectangle(
            &mut tiny_mask,
            Rect::new(10, 10, 3, 4),
            Scalar::all(255.0),
            -1,
            imgproc::LINE_8,
            0,
        )
        .unwrap();
        let mut textured =
            Mat::new_rows_cols_with_default(52, 52, core::CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = textured.data_bytes_mut().unwrap();
            for y in 0..52usize {
                for x in 0..52usize {
                    let p = (y * 52 + x) * 3;
                    let v = (x as f32 * 0.25).sin() * 35.0 + (y as f32 * 0.19).cos() * 25.0;
                    data[p] = (110.0 + v * 0.5).clamp(0.0, 255.0) as u8;
                    data[p + 1] = (125.0 + v * 0.9).clamp(0.0, 255.0) as u8;
                    data[p + 2] = (130.0 - v * 0.7).clamp(0.0, 255.0) as u8;
                }
            }
        }
        assert!(
            PreparedZnccTemplate::from_bgr(&textured, &tiny_mask)
                .unwrap()
                .is_none()
        );

        // 3. 3 通道 / 2 有效通道 / 1 通道灰度：所有权重有限、为正且总和 ≈ 1.0
        let prep3 = PreparedZnccTemplate::from_bgr(&textured, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep3.active_channels.len(), 3);
        let sum3: f32 = prep3.active_channels.iter().map(|(_, w, _)| *w).sum();
        assert!((sum3 - 1.0).abs() < 1e-5, "3ch weight sum={sum3}");
        assert!(prep3.active_channels.iter().all(|(_, w, _)| w.is_finite() && *w > 0.0));

        let mut two_ch = textured.try_clone().unwrap();
        for p in two_ch.data_bytes_mut().unwrap().chunks_exact_mut(3) {
            p[0] = 255;
        }
        let prep2 = PreparedZnccTemplate::from_bgr(&two_ch, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep2.active_channels.len(), 2);
        let sum2: f32 = prep2.active_channels.iter().map(|(_, w, _)| *w).sum();
        assert!((sum2 - 1.0).abs() < 1e-5, "2ch weight sum={sum2}");

        let mut gray = Mat::default();
        imgproc::cvt_color(
            &textured,
            &mut gray,
            imgproc::COLOR_BGR2GRAY,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let prep1 = PreparedZnccTemplate::from_bgr(&gray, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep1.active_channels.len(), 1);
        assert!((prep1.active_channels[0].1 - 1.0).abs() < 1e-6);

        // 4. 非有限输入（NaN/Inf）：单通道含 NaN 时安全剔除坏通道，不污染其余通道
        let mut f32_nan = Mat::default();
        textured.convert_to(&mut f32_nan, core::CV_32FC3, 1.0, 0.0).unwrap();
        f32_nan.data_typed_mut::<core::Vec3f>().unwrap()[10 * 52 + 10][0] = f32::NAN;
        let prep_nan = PreparedZnccTemplate::from_bgr(&f32_nan, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep_nan.active_channels.len(), 2);
        assert!(prep_nan.active_channels.iter().all(|(c, _, _)| *c != 0));
        let sum_nan: f32 = prep_nan.active_channels.iter().map(|(_, w, _)| *w).sum();
        assert!((sum_nan - 1.0).abs() < 1e-5, "nan-filtered sum={sum_nan}");

        // 5. 权重函数边界条件：空、单通道、非有限标准差
        assert!(PreparedZnccTemplate::compute_capped_energy_weights(&[]).is_empty());
        assert_eq!(
            PreparedZnccTemplate::compute_capped_energy_weights(&[12.0]),
            vec![1.0f32]
        );
        let fallback_eq =
            PreparedZnccTemplate::compute_capped_energy_weights(&[f64::NAN, f64::INFINITY, 0.0]);
        assert_eq!(fallback_eq.len(), 3);
        let sum_fb: f32 = fallback_eq.iter().sum();
        assert!((sum_fb - 1.0).abs() < 1e-5);
    }

    #[test]
    fn prepared_zncc_suppresses_low_variance_channel_and_caps_polluted_channel() {
        let mask =
            Mat::new_rows_cols_with_default(52, 52, CV_8UC1, Scalar::all(255.0)).unwrap();

        // A. 低方差弱通道受抑制：B 标准差约 3.5，G/R 标准差约 22
        let mut weak_b =
            Mat::new_rows_cols_with_default(52, 52, core::CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = weak_b.data_bytes_mut().unwrap();
            for y in 0..52usize {
                for x in 0..52usize {
                    let p = (y * 52 + x) * 3;
                    let s = (x as f32 * 0.22).sin() + (y as f32 * 0.18).cos();
                    data[p] = (80.0 + s * 3.5).clamp(0.0, 255.0) as u8;
                    data[p + 1] = (130.0 + s * 22.0).clamp(0.0, 255.0) as u8;
                    data[p + 2] = (120.0 - s * 22.0).clamp(0.0, 255.0) as u8;
                }
            }
        }
        let prep_weak = PreparedZnccTemplate::from_bgr(&weak_b, &mask)
            .unwrap()
            .unwrap();
        let w_b = prep_weak
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 0)
            .unwrap()
            .1;
        let w_g = prep_weak
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 1)
            .unwrap()
            .1;
        let w_r = prep_weak
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 2)
            .unwrap()
            .1;
        assert!(w_b < 0.05, "weak B channel should be suppressed, got {w_b:.4}");
        assert!(w_g > 0.45 && w_r > 0.45, "G/R should dominate: g={w_g:.4} r={w_r:.4}");
        assert!((w_b + w_g + w_r - 1.0).abs() < 1e-5);

        // B. 高方差污染通道权重被封顶（<= 0.55）且不垄断：
        //    B/G 保持中等地形对比度（stddev ~11~13），R 叠加极强高饱和红光污染（stddev > 75）。
        let mut polluted_r =
            Mat::new_rows_cols_with_default(52, 52, core::CV_8UC3, Scalar::all(0.0)).unwrap();
        {
            let data = polluted_r.data_bytes_mut().unwrap();
            for y in 0..52usize {
                for x in 0..52usize {
                    let p = (y * 52 + x) * 3;
                    let s = (x as f32 * 0.21).sin() + (y as f32 * 0.17).cos();
                    data[p] = (110.0 + s * 11.0).clamp(0.0, 255.0) as u8;
                    data[p + 1] = (125.0 + s * 13.0).clamp(0.0, 255.0) as u8;
                    // R 通道极端二分污染（0 与 255 交替，stddev ≈ 120）
                    data[p + 2] = if (10..34).contains(&y) { 255 } else { 5 };
                }
            }
        }
        let prep_poll = PreparedZnccTemplate::from_bgr(&polluted_r, &mask)
            .unwrap()
            .unwrap();
        let pw_b = prep_poll
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 0)
            .unwrap()
            .1;
        let pw_g = prep_poll
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 1)
            .unwrap()
            .1;
        let pw_r = prep_poll
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 2)
            .unwrap()
            .1;
        assert!(
            pw_r <= 0.55 + 1e-5,
            "polluted R weight must be capped <= 0.55, got {pw_r:.4}"
        );
        assert!(
            pw_b + pw_g >= 0.45 - 1e-5,
            "clean B+G channels must retain >= 0.45 weight, got {:.4}",
            pw_b + pw_g
        );
        assert!((pw_b + pw_g + pw_r - 1.0).abs() < 1e-5);

        // C. 双有效通道场景（B 饱和被剔除，G 中等方差，R 高方差污染）：R 仍封顶 <= 0.55，G >= 0.45
        let mut two_ch_poll = polluted_r.try_clone().unwrap();
        for p in two_ch_poll.data_bytes_mut().unwrap().chunks_exact_mut(3) {
            p[0] = 255;
        }
        let prep_poll2 = PreparedZnccTemplate::from_bgr(&two_ch_poll, &mask)
            .unwrap()
            .unwrap();
        assert_eq!(prep_poll2.active_channels.len(), 2);
        let p2_g = prep_poll2
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 1)
            .unwrap()
            .1;
        let p2_r = prep_poll2
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 2)
            .unwrap()
            .1;
        assert!(p2_r <= 0.55 + 1e-5, "2ch polluted R weight={p2_r:.4}");
        assert!(p2_g >= 0.45 - 1e-5, "2ch clean G weight={p2_g:.4}");
        assert!((p2_g + p2_r - 1.0).abs() < 1e-5);

        // D. 端到端防污染定位验证：地图另有一处仅匹配错误 R 亮带的诱饵区，
        //    但截顶权重（w_r <= 0.55）阻止坏 R 通道垄断，正确地形坐标 (22, 31) 仍胜出。
        let mut big = Mat::new_rows_cols_with_default(
            140,
            140,
            core::CV_8UC3,
            Scalar::new(110.0, 125.0, 100.0, 0.0),
        )
        .unwrap();
        {
            let data = big.data_bytes_mut().unwrap();
            for y in 0..140usize {
                for x in 0..140usize {
                    let p = (y * 140 + x) * 3;
                    // 非周期性多频地形纹理（干净 B/G 标准差 ~22），避免平移周期重合
                    let fx = x as f32;
                    let fy = y as f32;
                    let t1 = (fx * 0.073 + fy * 0.031).sin() * 26.0
                        + (fy * 0.089 - fx * 0.047).cos() * 26.0;
                    let t2 = (((x * 17 + y * 31 + (x ^ y) * 5) % 29) as f32 - 14.0) * 1.4;
                    data[p] = (115.0 + t1 + t2).clamp(15.0, 240.0) as u8;
                    data[p + 1] = (130.0 - t1 * 0.9 + t2 * 1.1).clamp(15.0, 240.0) as u8;
                    data[p + 2] = (105.0 + t1 * 0.8 - t2).clamp(15.0, 240.0) as u8;
                }
            }
            // 在诱饵位置 (80, 75) 仅在 R 通道植入与污染亮带匹配的模式，而 B/G 为无关反相纹理
            for dy in 0..52usize {
                for dx in 0..52usize {
                    let y = 75 + dy;
                    let x = 80 + dx;
                    let p = (y * 140 + x) * 3;
                    let decoy = ((dx as f32 * 0.31).cos() - (dy as f32 * 0.27).sin()) * 16.0;
                    data[p] = (115.0 + decoy).clamp(15.0, 240.0) as u8;
                    data[p + 1] = (130.0 - decoy).clamp(15.0, 240.0) as u8;
                    data[p + 2] = if (20..30).contains(&dy) {
                        250
                    } else {
                        (90.0 + decoy * 0.3).clamp(15.0, 240.0) as u8
                    };
                }
            }
        }
        let (tx, ty) = (22, 31);
        let mut query = Mat::roi(&big, Rect::new(tx, ty, 52, 52))
            .unwrap()
            .try_clone()
            .unwrap();
        // 在查询图 R 通道施加局部高方差橙红污染亮带（占 10/52 行），
        // R 方差远大于 B/G，但限幅后权重 <= 0.55，不会让诱饵区反超真实坐标。
        {
            let q = query.data_bytes_mut().unwrap();
            for y in 0..52usize {
                for x in 0..52usize {
                    let p = (y * 52 + x) * 3;
                    if (20..30).contains(&y) {
                        q[p + 2] = 250;
                    }
                }
            }
        }
        let prep_q = PreparedZnccTemplate::from_bgr(&query, &mask)
            .unwrap()
            .unwrap();
        let qr_w = prep_q
            .active_channels
            .iter()
            .find(|(c, _, _)| *c == 2)
            .unwrap()
            .1;
        assert!(qr_w <= 0.55 + 1e-5);
        let matcher = FastZnccMatcher::new(&big, Size::new(52, 52)).unwrap();
        let (loc, score) = matcher.match_global(&prep_q).unwrap();
        assert_eq!(
            loc,
            Point::new(tx, ty),
            "polluted R channel decoy must not hijack match, got {loc:?} score={score:.4}"
        );
        let (_, decoy_score) = matcher
            .match_roi(&prep_q, Rect::new(80, 75, 52, 52))
            .unwrap();
        assert!(
            score > 0.55 && score > decoy_score + 0.15,
            "expected clear margin at true pos over polluted-R decoy: true={score:.4} decoy={decoy_score:.4}"
        );
    }

    #[test]
    fn fast_zncc_avx2_matches_scalar_kernels() {
        // 1. 精匹配融合内核：accumulate_zncc_slices vs accumulate_zncc_slices_avx2
        let n = 137usize; // 非 8 的倍数，覆盖 SIMD 主循环 + 标量尾部
        let mut num = vec![0.0f32; n];
        let mut sq = vec![0.0f32; n];
        let mut mean = vec![0.0f32; n];
        for i in 0..n {
            let fi = i as f32;
            num[i] = (fi * 0.37).sin() * 120.0;
            mean[i] = 400.0 + (fi * 0.13).cos() * 150.0;
            // 故意让部分样本出现 sq - inv_n * mean^2 < 0，覆盖无分支零截断路径
            let base_sq = (mean[i] * mean[i]) / 100.0;
            sq[i] = if i % 7 == 0 {
                base_sq - 12.5
            } else {
                base_sq + (fi * 17.0)
            };
        }
        let inv_n = 1.0f32 / 100.0;
        let var_floor = 3600.0f32;
        let weight = 0.43f32;

        for is_first in [true, false] {
            let init_val = if is_first { 999.0f32 } else { 0.25f32 };
            let mut acc_scalar = vec![init_val; n];
            FastZnccMatcher::accumulate_zncc_slices(
                &mut acc_scalar,
                &num,
                &sq,
                &mean,
                inv_n,
                var_floor,
                weight,
                is_first,
            );

            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut acc_avx2 = vec![init_val; n];
                unsafe {
                    FastZnccMatcher::accumulate_zncc_slices_avx2(
                        &mut acc_avx2,
                        &num,
                        &sq,
                        &mean,
                        inv_n,
                        var_floor,
                        weight,
                        is_first,
                    );
                }
                for i in 0..n {
                    let diff = (acc_scalar[i] - acc_avx2[i]).abs();
                    assert!(
                        diff < 1e-5,
                        "accumulate_zncc mismatch at i={i} is_first={is_first}: scalar={} avx2={} diff={diff}",
                        acc_scalar[i],
                        acc_avx2[i]
                    );
                }
            }
        }

        // 2. 粗匹配积分图内核：box_zncc_row_i32（标量）vs box_zncc_plane_i32_avx2 vs box_zncc_row_f64
        let out_rows = 19usize;
        let out_cols = 37usize;
        let w_box = 12usize;
        let h_box = 10usize;
        let src_h = out_rows + h_box - 1;
        let src_w = out_cols + w_box - 1;
        let mut src =
            Mat::new_rows_cols_with_default(src_h as i32, src_w as i32, CV_8UC1, Scalar::all(0.0))
                .unwrap();
        {
            let d = src.data_typed_mut::<u8>().unwrap();
            for y in 0..src_h {
                for x in 0..src_w {
                    d[y * src_w + x] = ((x * 13 + y * 29 + (x ^ y) * 7) % 251) as u8;
                }
            }
        }
        let mut isum_i32 = Mat::default();
        let mut isq_i32 = Mat::default();
        imgproc::integral2(&src, &mut isum_i32, &mut isq_i32, core::CV_32S, core::CV_64F).unwrap();
        let mut isum_f64 = Mat::default();
        let mut isq_f64 = Mat::default();
        imgproc::integral2(&src, &mut isum_f64, &mut isq_f64, core::CV_64F, core::CV_64F).unwrap();

        let istride = isum_i32.cols() as usize;
        let sum_i32 = isum_i32.data_typed::<i32>().unwrap();
        let sq_s = isq_i32.data_typed::<f64>().unwrap();
        let sum_f64 = isum_f64.data_typed::<f64>().unwrap();
        let sq_f64 = isq_f64.data_typed::<f64>().unwrap();

        let num_plane: Vec<f32> = (0..(out_rows * out_cols))
            .map(|i| ((i as f32) * 0.29).sin() * 80.0)
            .collect();
        let inv_box = 1.0f32 / ((w_box * h_box) as f32);
        let scale_var = 0.78f32;
        let vf = 1800.0f32;
        let w = 0.51f32;

        for is_first in [true, false] {
            let init_val = if is_first { -7.0f32 } else { 0.17f32 };
            let mut acc_scalar = vec![init_val; out_rows * out_cols];
            let mut acc_f64 = vec![init_val; out_rows * out_cols];
            for y in 0..out_rows {
                let r0 = y * istride;
                let r1 = (y + h_box) * istride;
                let row_off = y * out_cols;
                FastZnccMatcher::box_zncc_row_i32(
                    &mut acc_scalar[row_off..row_off + out_cols],
                    &num_plane[row_off..row_off + out_cols],
                    &sum_i32[r0..r0 + out_cols],
                    &sum_i32[r0 + w_box..r0 + w_box + out_cols],
                    &sum_i32[r1..r1 + out_cols],
                    &sum_i32[r1 + w_box..r1 + w_box + out_cols],
                    &sq_s[r0..r0 + out_cols],
                    &sq_s[r0 + w_box..r0 + w_box + out_cols],
                    &sq_s[r1..r1 + out_cols],
                    &sq_s[r1 + w_box..r1 + w_box + out_cols],
                    inv_box,
                    scale_var,
                    vf,
                    w,
                    is_first,
                );
                FastZnccMatcher::box_zncc_row_f64(
                    &mut acc_f64[row_off..row_off + out_cols],
                    &num_plane[row_off..row_off + out_cols],
                    &sum_f64[r0..r0 + out_cols],
                    &sum_f64[r0 + w_box..r0 + w_box + out_cols],
                    &sum_f64[r1..r1 + out_cols],
                    &sum_f64[r1 + w_box..r1 + w_box + out_cols],
                    &sq_f64[r0..r0 + out_cols],
                    &sq_f64[r0 + w_box..r0 + w_box + out_cols],
                    &sq_f64[r1..r1 + out_cols],
                    &sq_f64[r1 + w_box..r1 + w_box + out_cols],
                    inv_box,
                    scale_var,
                    vf,
                    w,
                    is_first,
                );
            }
            for i in 0..acc_scalar.len() {
                assert!(
                    (acc_scalar[i] - acc_f64[i]).abs() < 1e-5,
                    "i32 vs f64 mismatch at i={i}: i32={} f64={}",
                    acc_scalar[i],
                    acc_f64[i]
                );
            }

            #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
            if std::is_x86_feature_detected!("avx2") && std::is_x86_feature_detected!("fma") {
                let mut acc_avx2 = vec![init_val; out_rows * out_cols];
                unsafe {
                    FastZnccMatcher::box_zncc_plane_i32_avx2(
                        &mut acc_avx2,
                        &num_plane,
                        sum_i32,
                        sq_s,
                        out_rows,
                        out_cols,
                        istride,
                        w_box,
                        h_box,
                        inv_box,
                        scale_var,
                        vf,
                        w,
                        is_first,
                    );
                }
                for i in 0..acc_scalar.len() {
                    let diff = (acc_scalar[i] - acc_avx2[i]).abs();
                    assert!(
                        diff < 1e-5,
                        "box_zncc_plane_i32 mismatch at i={i} is_first={is_first}: scalar={} avx2={} diff={diff}",
                        acc_scalar[i],
                        acc_avx2[i]
                    );
                }
            }
        }
    }
}
