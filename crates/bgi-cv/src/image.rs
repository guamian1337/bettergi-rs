//! OpenCV 图像边界封装：提供唯一收口的零拷贝只读视图 [`with_mat_view`] 与不透明 [`CvImage`]。
//!
//! 下游 crate（如 `bgi-app`）仅通过本模块导出的 [`ImageView`]、[`OwnedImage`]、[`CvImage`]、
//! [`PixelRect`] 等类型交互，不再直接依赖 `opencv::core::Mat`。

use std::ffi::c_void;
use std::path::Path;

use opencv::core::{
    self, BORDER_CONSTANT, Mat, MatTrait, MatTraitConst, Point, Rect, Scalar, Size, Vec3b,
    Vec4b, Vec4i, Vector,
};
use opencv::imgcodecs;
use opencv::imgproc;

pub use bgi_image::{ImageError, ImageFormat, ImageView, OwnedImage, PixelRect};

use crate::{CvError, MatchPoint};

/// 常用 `cv::cvtColor` 色彩空间转换码，避免调用方直接依赖 `opencv::imgproc`。
pub mod color_code {
    use opencv::imgproc;

    pub const BGR2GRAY: i32 = imgproc::COLOR_BGR2GRAY;
    pub const BGRA2GRAY: i32 = imgproc::COLOR_BGRA2GRAY;
    pub const BGR2HSV: i32 = imgproc::COLOR_BGR2HSV;
    pub const BGR2RGB: i32 = imgproc::COLOR_BGR2RGB;
    pub const GRAY2BGR: i32 = imgproc::COLOR_GRAY2BGR;
    pub const BGRA2BGR: i32 = imgproc::COLOR_BGRA2BGR;
}

/// [`CvImage::min_max_loc`] 的极值与坐标结果。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MinMaxLoc {
    /// 最小值。
    pub min_val: f64,
    /// 最大值。
    pub max_val: f64,
    /// 最小值位置 `[x, y]`。
    pub min_loc: [i32; 2],
    /// 最大值位置 `[x, y]`。
    pub max_loc: [i32; 2],
}

/// 将 [`ImageView`] 零拷贝包装为临时只读 `&Mat`，生命周期严格锁死在闭包 `f` 内。
///
/// 安全约束：
/// - 拒绝 `width == 0 || height == 0`（返回 [`CvError::InvalidImage`]），避免构造空指针/零尺寸 `Mat`；
/// - 使用 `checked_mul` / `checked_add` 校验 `i32` 维度、`stride >= width * bpp` 及
///   `data.len() >= (height - 1) * stride + width * bpp`（兼容末行无尾部 padding 的非连续 ROI）；
/// - 显式将 `view.stride` 作为 `step` 传入 OpenCV，严禁使用 `Mat_AUTO_STEP`；
/// - 仅向闭包暴露 `&Mat`，绝不暴露 `&mut Mat`，`Mat` 头部在函数返回前析构。
///   调用方不得在闭包内构造引用该底层内存的 ROI 子头并使其逃逸。
pub fn with_mat_view<R>(
    view: ImageView<'_>,
    f: impl FnOnce(&Mat) -> Result<R, CvError>,
) -> Result<R, CvError> {
    let (rows, cols, cv_type) = validate_view_for_mat(view)?;

    // SAFETY:
    // 1. `validate_view_for_mat` 已用 checked 算术验证 `width > 0`、`height > 0`、
    //    `rows`/`cols` 不溢出 `i32`、`stride >= width * bpp`，且
    //    `view.data.len() >= (height - 1) * stride + width * bpp`，因此在整个闭包 `f`
    //    执行期间 `view.data` 完整覆盖 `cv::Mat` 会访问的所有像素字节。
    // 2. 将 `*const u8` 转为 `*mut c_void` 仅用于满足 OpenCV C/Rust 构造函数签名；
    //    构造后的 `mat` 仅以不可变 `&Mat` 借给闭包 `f`，不会通过该头部写入任何字节。
    // 3. `mat` 在 `with_mat_view` 返回前被 drop，借用生命周期严格受限于本次调用。
    let mat = unsafe {
        Mat::new_rows_cols_with_data_unsafe(
            rows,
            cols,
            cv_type,
            view.data.as_ptr() as *mut c_void,
            view.stride,
        )
    }?;
    f(&mat)
}

/// 校验 [`ImageView`] 是否满足构造非空 `CV_8U` `cv::Mat` 的全部内存与维度约束。
fn validate_view_for_mat(view: ImageView<'_>) -> Result<(i32, i32, i32), CvError> {
    if view.width == 0 || view.height == 0 {
        return Err(CvError::InvalidImage(format!(
            "图像尺寸不能为空 ({}x{})",
            view.width, view.height
        )));
    }
    let rows = i32::try_from(view.height)
        .map_err(|_| CvError::InvalidImage(format!("图像高度超出 i32 范围: {}", view.height)))?;
    let cols = i32::try_from(view.width)
        .map_err(|_| CvError::InvalidImage(format!("图像宽度超出 i32 范围: {}", view.width)))?;
    let bpp = view.format.bytes_per_pixel();
    let row_bytes = usize::try_from(view.width)
        .ok()
        .and_then(|w| w.checked_mul(bpp))
        .ok_or_else(|| CvError::InvalidImage("图像行字节数计算溢出".into()))?;
    if view.stride < row_bytes {
        return Err(CvError::InvalidImage(format!(
            "图像 stride ({}) 小于最小行字节数 ({row_bytes})",
            view.stride
        )));
    }
    let last_row_offset = usize::try_from(view.height - 1)
        .ok()
        .and_then(|idx| idx.checked_mul(view.stride))
        .ok_or_else(|| CvError::InvalidImage("图像末行偏移计算溢出".into()))?;
    let required = last_row_offset
        .checked_add(row_bytes)
        .ok_or_else(|| CvError::InvalidImage("图像所需缓冲区长度计算溢出".into()))?;
    if view.data.len() < required {
        return Err(CvError::InvalidImage(format!(
            "图像缓冲区过短: 实际 {} 字节，需要至少 {required} 字节 ({}x{}, stride={}, {:?})",
            view.data.len(),
            view.width,
            view.height,
            view.stride,
            view.format
        )));
    }
    let cv_type = match view.format {
        ImageFormat::Gray8 => core::CV_8UC1,
        ImageFormat::Bgr24 => core::CV_8UC3,
        ImageFormat::Bgra32 => core::CV_8UC4,
    };
    Ok((rows, cols, cv_type))
}

/// 将通道数 (1/3/4) 映射为 `CV_8U*` 类型码。
fn cv_u8_type_for_channels(channels: i32) -> Result<i32, CvError> {
    match channels {
        1 => Ok(core::CV_8UC1),
        3 => Ok(core::CV_8UC3),
        4 => Ok(core::CV_8UC4),
        _ => Err(CvError::InvalidImage(format!(
            "不支持的图像通道数: {channels}（仅支持 1/3/4）"
        ))),
    }
}

/// 将 [`PixelRect`] 安全转换为 OpenCV [`Rect`]。
fn pixel_rect_to_cv_rect(rect: PixelRect) -> Result<Rect, CvError> {
    let x = i32::try_from(rect.x)
        .map_err(|_| CvError::InvalidImage(format!("矩形 x 超出 i32 范围: {}", rect.x)))?;
    let y = i32::try_from(rect.y)
        .map_err(|_| CvError::InvalidImage(format!("矩形 y 超出 i32 范围: {}", rect.y)))?;
    let w = i32::try_from(rect.width)
        .map_err(|_| CvError::InvalidImage(format!("矩形宽超出 i32 范围: {}", rect.width)))?;
    let h = i32::try_from(rect.height)
        .map_err(|_| CvError::InvalidImage(format!("矩形高超出 i32 范围: {}", rect.height)))?;
    Ok(Rect::new(x, y, w, h))
}

/// 校验 ROI 是否非空且完全位于 `(cols, rows)` 图像范围内。
fn checked_roi(cols: i32, rows: i32, rect: PixelRect) -> Result<Rect, CvError> {
    let cv_rect = pixel_rect_to_cv_rect(rect)?;
    if cv_rect.width <= 0 || cv_rect.height <= 0 {
        return Err(CvError::InvalidImage(format!(
            "ROI 宽高必须大于 0: {}x{}",
            rect.width, rect.height
        )));
    }
    let right = i64::from(cv_rect.x) + i64::from(cv_rect.width);
    let bottom = i64::from(cv_rect.y) + i64::from(cv_rect.height);
    if right > i64::from(cols) || bottom > i64::from(rows) {
        return Err(CvError::InvalidImage(format!(
            "ROI ({}, {}, {}x{}) 超出图像范围 ({cols}x{rows})",
            rect.x, rect.y, rect.width, rect.height
        )));
    }
    Ok(cv_rect)
}

/// 校验像素坐标 `(row, col)` 是否在图像内。
fn check_pixel_bounds(mat: &Mat, row: i32, col: i32) -> Result<(), CvError> {
    if row < 0 || col < 0 || row >= mat.rows() || col >= mat.cols() {
        return Err(CvError::InvalidImage(format!(
            "像素坐标越界: row={row}, col={col}, size={}x{}",
            mat.cols(),
            mat.rows()
        )));
    }
    Ok(())
}

/// 将 OpenCV [`Rect`] 安全转换为 [`PixelRect`]；若存在负坐标或非正宽高则返回 `None`。
pub(crate) fn cv_rect_to_pixel_rect(rect: Rect) -> Option<PixelRect> {
    if rect.x < 0 || rect.y < 0 || rect.width <= 0 || rect.height <= 0 {
        return None;
    }
    Some(PixelRect::new(
        rect.x as u32,
        rect.y as u32,
        rect.width as u32,
        rect.height as u32,
    ))
}

/// 零拷贝裁剪指定 ROI 并转为紧凑 `Bgr24` [`OwnedImage`]。
///
/// `Bgr24` 输入直接走 `ImageView::subview` + `to_owned_image`（零 OpenCV 拷贝）；
/// `Bgra32` 输入在 ROI 子视图上执行 `BGRA2BGR` 转换。
pub fn crop_roi_to_bgr_owned(view: ImageView<'_>, roi: PixelRect) -> Result<OwnedImage, CvError> {
    let sub = view
        .subview(roi)
        .map_err(|e| CvError::InvalidImage(e.to_string()))?;
    if sub.is_empty() {
        return Err(CvError::InvalidImage("ROI 裁剪尺寸不能为空".into()));
    }
    match sub.format {
        ImageFormat::Bgr24 => Ok(sub.to_owned_image()),
        ImageFormat::Bgra32 => with_mat_view(sub, |m| {
            let mut bgr = Mat::default();
            imgproc::cvt_color(
                m,
                &mut bgr,
                imgproc::COLOR_BGRA2BGR,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )?;
            CvImage(bgr).to_owned_image()
        }),
        ImageFormat::Gray8 => Err(CvError::InvalidImage(
            "crop_roi_to_bgr_owned 仅支持 Bgr24 / Bgra32 图像".into(),
        )),
    }
}

/// HSV 白字掩膜（沿用原 `fight_host` 阈值 `H=0..0, S=0..25, V=235..255`，仅支持 `Bgr24`）。
pub fn hsv_white_mask_view(view: ImageView<'_>, roi: PixelRect) -> Result<CvImage, CvError> {
    if view.format != ImageFormat::Bgr24 {
        return Err(CvError::InvalidImage(format!(
            "hsv_white_mask_view 仅支持 Bgr24 图像，当前 {:?}",
            view.format
        )));
    }
    let sub = view
        .subview(roi)
        .map_err(|e| CvError::InvalidImage(e.to_string()))?;
    with_mat_view(sub, |m| {
        let mut hsv = Mat::default();
        imgproc::cvt_color(
            m,
            &mut hsv,
            imgproc::COLOR_BGR2HSV,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let mut mask = Mat::default();
        core::in_range(
            &hsv,
            &Scalar::new(0.0, 0.0, 235.0, 0.0),
            &Scalar::new(0.0, 25.0, 255.0, 0.0),
            &mut mask,
        )?;
        Ok(CvImage(mask))
    })
}

/// BGR 子区域转 RGB 后按 `[lo, hi]` 取二值掩膜（对齐 `OpenCvCommonHelper.Threshold`，仅支持 `Bgr24`）。
pub fn rgb_in_range_mask_view(
    view: ImageView<'_>,
    roi: PixelRect,
    lo: [f64; 3],
    hi: [f64; 3],
) -> Result<CvImage, CvError> {
    if view.format != ImageFormat::Bgr24 {
        return Err(CvError::InvalidImage(format!(
            "rgb_in_range_mask_view 仅支持 Bgr24 图像，当前 {:?}",
            view.format
        )));
    }
    let sub = view
        .subview(roi)
        .map_err(|e| CvError::InvalidImage(e.to_string()))?;
    with_mat_view(sub, |m| {
        let mut rgb = Mat::default();
        imgproc::cvt_color(
            m,
            &mut rgb,
            imgproc::COLOR_BGR2RGB,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        let mut mask = Mat::default();
        core::in_range(
            &rgb,
            &Scalar::new(lo[0], lo[1], lo[2], 0.0),
            &Scalar::new(hi[0], hi[1], hi[2], 0.0),
            &mut mask,
        )?;
        Ok(CvImage(mask))
    })
}

/// 一步完成 ROI 裁剪、BGR->RGB 阈值掩膜与 4 连通域外接矩形统计（返回标签 `1..count` 的 `[x, y, w, h]`，仅支持 `Bgr24`）。
pub fn rgb_in_range_connected_rects_4_view(
    view: ImageView<'_>,
    roi: PixelRect,
    lo: [f64; 3],
    hi: [f64; 3],
) -> Result<Vec<[i32; 4]>, CvError> {
    if view.format != ImageFormat::Bgr24 {
        return Err(CvError::InvalidImage(format!(
            "rgb_in_range_connected_rects_4_view 仅支持 Bgr24 图像，当前 {:?}",
            view.format
        )));
    }
    rgb_in_range_mask_view(view, roi, lo, hi)?.connected_components_rects_4()
}

/// 以零拷贝方式将只读 `&Mat` 借出为 [`ImageView`]。
///
/// 仅支持非空、`CV_8U` 位深、通道数为 1/3/4 的图像；精确覆盖
/// `(rows - 1) * step + cols * bpp` 字节，不要求末行存在尾部 stride 填充。
pub(crate) fn mat_as_image_view(mat: &Mat) -> Result<ImageView<'_>, CvError> {
    if mat.empty() {
        return Err(CvError::InvalidImage("无法从空图像创建 ImageView".into()));
    }
    let depth = mat.depth();
    if depth != core::CV_8U {
        return Err(CvError::InvalidImage(format!(
            "ImageView 仅支持 CV_8U 位深，当前 depth={depth}"
        )));
    }
    let elem_size1 = mat.elem_size1();
    if elem_size1 != 1 {
        return Err(CvError::InvalidImage(format!(
            "CV_8U 元素字节数异常: {elem_size1}"
        )));
    }
    let format = match mat.channels() {
        1 => ImageFormat::Gray8,
        3 => ImageFormat::Bgr24,
        4 => ImageFormat::Bgra32,
        c => {
            return Err(CvError::InvalidImage(format!(
                "ImageView 仅支持 1/3/4 通道，当前 channels={c}"
            )));
        }
    };
    let rows = mat.rows();
    let cols = mat.cols();
    if rows <= 0 || cols <= 0 {
        return Err(CvError::InvalidImage(format!(
            "图像尺寸无效: {cols}x{rows}"
        )));
    }
    let bpp = format.bytes_per_pixel();
    let step = mat
        .step1(0)?
        .checked_mul(elem_size1)
        .ok_or_else(|| CvError::InvalidImage("图像 step 字节数计算溢出".into()))?;
    let row_bytes = usize::try_from(cols)
        .ok()
        .and_then(|c| c.checked_mul(bpp))
        .ok_or_else(|| CvError::InvalidImage("图像行字节数计算溢出".into()))?;
    if step < row_bytes {
        return Err(CvError::InvalidImage(format!(
            "图像 step ({step}) 小于最小行字节数 ({row_bytes})"
        )));
    }
    let last_row_offset = usize::try_from(rows - 1)
        .ok()
        .and_then(|r| r.checked_mul(step))
        .ok_or_else(|| CvError::InvalidImage("图像末行偏移计算溢出".into()))?;
    let byte_len = last_row_offset
        .checked_add(row_bytes)
        .ok_or_else(|| CvError::InvalidImage("图像字节长度计算溢出".into()))?;
    let data_ptr = mat.data();
    if data_ptr.is_null() {
        return Err(CvError::InvalidImage("图像底层数据指针为空".into()));
    }

    // SAFETY:
    // 1. 已验证 `mat` 非空、`depth == CV_8U` (`elem_size1 == 1`)、通道数为 1/3/4、
    //    `rows > 0` 且 `cols > 0`，并且 `data_ptr` 非空。
    // 2. 依据 OpenCV `cv::Mat` 不变式，其像素缓冲至少包含 `(rows - 1) * step + cols * bpp`
    //    字节；上述计算均使用 checked 算术并已验证 `step >= row_bytes`。
    // 3. 返回的切片与 `ImageView<'_>` 绑定到 `mat` 的不可变借用生命周期，
    //    在视图存活期间底层 `Mat` 不会被修改或释放。
    let bytes = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
    ImageView::try_new(bytes, cols as u32, rows as u32, step, format)
        .map_err(|e| CvError::InvalidImage(e.to_string()))
}

/// 将 `bgi-cv` 错误映射后构造不透明 OpenCV 图像封装。
///
/// 内部 `Mat` 字段保持私有，防止外部 crate 直接依赖 OpenCV 类型。
pub struct CvImage(Mat);

impl CvImage {
    /// 供 `bgi-cv` 内部模块借用只读 `&Mat`。
    pub(crate) fn as_mat(&self) -> &Mat {
        &self.0
    }

    /// 供 `bgi-cv` 内部模块从自有 `Mat` 构造封装。
    pub(crate) fn from_mat(mat: Mat) -> Self {
        Self(mat)
    }

    /// 构造空图像。
    pub fn empty() -> Self {
        Self(Mat::default())
    }

    /// 从 [`OwnedImage`] 深拷贝构造独立 `CvImage`（空图返回 [`Self::empty`]）。
    pub fn from_owned(image: &OwnedImage) -> Result<Self, CvError> {
        Self::from_view(image.as_view())
    }

    /// 从 [`ImageView`] 深拷贝构造独立 `CvImage`（空图校验后返回 [`Self::empty`]）。
    pub fn from_view(view: ImageView<'_>) -> Result<Self, CvError> {
        if view.is_empty() {
            view.validate()
                .map_err(|e| CvError::InvalidImage(e.to_string()))?;
            return Ok(Self::empty());
        }
        with_mat_view(view, |mat| Ok(Self(mat.try_clone()?)))
    }

    /// 创建指定尺寸和通道数 (1/3/4) 的全零 `CV_8U` 图像。
    pub fn zeros(rows: i32, cols: i32, channels: i32) -> Result<Self, CvError> {
        Self::new_with_scalar(rows, cols, channels, [0.0; 4])
    }

    /// 创建指定尺寸、通道数 (1/3/4) 和初始像素值的 `CV_8U` 图像。
    pub fn new_with_scalar(
        rows: i32,
        cols: i32,
        channels: i32,
        scalar: [f64; 4],
    ) -> Result<Self, CvError> {
        if rows <= 0 || cols <= 0 {
            return Err(CvError::InvalidImage(format!(
                "图像尺寸必须大于 0: rows={rows}, cols={cols}"
            )));
        }
        let cv_type = cv_u8_type_for_channels(channels)?;
        let mat = Mat::new_rows_cols_with_default(
            rows,
            cols,
            cv_type,
            Scalar::new(scalar[0], scalar[1], scalar[2], scalar[3]),
        )?;
        Ok(Self(mat))
    }

    /// 图像宽度（列数）。
    pub fn width(&self) -> i32 {
        self.0.cols()
    }

    /// 图像高度（行数）。
    pub fn height(&self) -> i32 {
        self.0.rows()
    }

    /// 图像列数。
    pub fn cols(&self) -> i32 {
        self.0.cols()
    }

    /// 图像行数。
    pub fn rows(&self) -> i32 {
        self.0.rows()
    }

    /// 图像通道数。
    pub fn channels(&self) -> i32 {
        self.0.channels()
    }

    /// 是否为空图像。
    pub fn is_empty(&self) -> bool {
        self.0.empty()
    }

    /// 深拷贝一份完全独立的 `CvImage`。
    pub fn clone_deep(&self) -> Result<Self, CvError> {
        Ok(Self(self.0.try_clone()?))
    }

    /// 将当前 `CV_8U` 图像拷贝为紧凑排列的 [`OwnedImage`]。
    pub fn to_owned_image(&self) -> Result<OwnedImage, CvError> {
        Ok(self.as_image_view()?.to_owned_image())
    }

    /// 以零拷贝方式借出只读 [`ImageView`]。
    ///
    /// 仅支持非空、`CV_8U` 位深、通道数为 1/3/4 的图像；精确覆盖
    /// `(rows - 1) * step + cols * bpp` 字节，不要求末行存在尾部 stride 填充。
    pub fn as_image_view(&self) -> Result<ImageView<'_>, CvError> {
        mat_as_image_view(&self.0)
    }

    /// 裁剪指定 ROI 并深拷贝为独立的 `CvImage`。
    pub fn crop_clone(&self, rect: PixelRect) -> Result<Self, CvError> {
        let cv_rect = checked_roi(self.0.cols(), self.0.rows(), rect)?;
        let view = Mat::roi(&self.0, cv_rect)?;
        Ok(Self(view.try_clone()?))
    }

    /// 将指定 ROI 区域填充为 `scalar`。
    pub fn fill_roi(&mut self, rect: PixelRect, scalar: [f64; 4]) -> Result<(), CvError> {
        let cv_rect = checked_roi(self.0.cols(), self.0.rows(), rect)?;
        let mut sub = Mat::roi_mut(&mut self.0, cv_rect)?;
        sub.set_to(
            &Scalar::new(scalar[0], scalar[1], scalar[2], scalar[3]),
            &core::no_array(),
        )?;
        Ok(())
    }

    /// 将整幅图像填充为 `scalar`。
    pub fn set_to(&mut self, scalar: [f64; 4]) -> Result<(), CvError> {
        self.0.set_to(
            &Scalar::new(scalar[0], scalar[1], scalar[2], scalar[3]),
            &core::no_array(),
        )?;
        Ok(())
    }

    /// 读取单通道 `CV_8UC1` 像素值。
    pub fn at_u8(&self, row: i32, col: i32) -> Result<u8, CvError> {
        check_pixel_bounds(&self.0, row, col)?;
        if self.0.depth() != core::CV_8U || self.0.channels() != 1 {
            return Err(CvError::InvalidImage(format!(
                "at_u8 需要 CV_8UC1 图像，当前 depth={}, channels={}",
                self.0.depth(),
                self.0.channels()
            )));
        }
        Ok(*self.0.at_2d::<u8>(row, col)?)
    }

    /// 读取三通道 `CV_8UC3` BGR 像素值。
    pub fn at_bgr(&self, row: i32, col: i32) -> Result<[u8; 3], CvError> {
        check_pixel_bounds(&self.0, row, col)?;
        if self.0.depth() != core::CV_8U || self.0.channels() != 3 {
            return Err(CvError::InvalidImage(format!(
                "at_bgr 需要 CV_8UC3 图像，当前 depth={}, channels={}",
                self.0.depth(),
                self.0.channels()
            )));
        }
        let px = *self.0.at_2d::<Vec3b>(row, col)?;
        Ok([px[0], px[1], px[2]])
    }

    /// 读取四通道 `CV_8UC4` BGRA 像素值。
    pub fn at_bgra(&self, row: i32, col: i32) -> Result<[u8; 4], CvError> {
        check_pixel_bounds(&self.0, row, col)?;
        if self.0.depth() != core::CV_8U || self.0.channels() != 4 {
            return Err(CvError::InvalidImage(format!(
                "at_bgra 需要 CV_8UC4 图像，当前 depth={}, channels={}",
                self.0.depth(),
                self.0.channels()
            )));
        }
        let px = *self.0.at_2d::<Vec4b>(row, col)?;
        Ok([px[0], px[1], px[2], px[3]])
    }

    /// 按 OpenCV `ColorConversionCodes` 执行色彩空间转换。
    pub fn cvt_color(&self, code: i32) -> Result<Self, CvError> {
        let mut dst = Mat::default();
        imgproc::cvt_color(
            &self.0,
            &mut dst,
            code,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )?;
        Ok(Self(dst))
    }

    /// 转为单通道灰度图；空图或已为单通道时返回深拷贝。
    pub fn to_gray(&self) -> Result<Self, CvError> {
        if self.0.empty() || self.0.channels() == 1 {
            return self.clone_deep();
        }
        let code = if self.0.channels() == 4 {
            imgproc::COLOR_BGRA2GRAY
        } else {
            imgproc::COLOR_BGR2GRAY
        };
        self.cvt_color(code)
    }

    /// 按闭区间 `[lower, upper]` 生成二值掩膜（对应 `cv::inRange`）。
    pub fn in_range(&self, lower: [f64; 4], upper: [f64; 4]) -> Result<Self, CvError> {
        let mut dst = Mat::default();
        core::in_range(
            &self.0,
            &Scalar::new(lower[0], lower[1], lower[2], lower[3]),
            &Scalar::new(upper[0], upper[1], upper[2], upper[3]),
            &mut dst,
        )?;
        Ok(Self(dst))
    }

    /// 创建形态学结构元（对应 `cv::getStructuringElement`）。
    pub fn get_structuring_element(shape: i32, width: i32, height: i32) -> Result<Self, CvError> {
        let kernel = imgproc::get_structuring_element(
            shape,
            Size::new(width.max(1), height.max(1)),
            Point::new(-1, -1),
        )?;
        Ok(Self(kernel))
    }

    /// 以指定形状和尺寸的结构元执行单次形态学操作（对应 `cv::morphologyEx`）。
    pub fn morphology_ex(
        &self,
        op: i32,
        kernel_shape: i32,
        kernel_w: i32,
        kernel_h: i32,
    ) -> Result<Self, CvError> {
        let kernel = Self::get_structuring_element(kernel_shape, kernel_w, kernel_h)?;
        self.morphology_ex_with_kernel(op, &kernel)
    }

    /// 以已有结构元执行单次形态学操作（对应 `cv::morphologyEx`）。
    pub fn morphology_ex_with_kernel(&self, op: i32, kernel: &CvImage) -> Result<Self, CvError> {
        let mut dst = Mat::default();
        imgproc::morphology_ex(
            &self.0,
            &mut dst,
            op,
            &kernel.0,
            Point::new(-1, -1),
            1,
            BORDER_CONSTANT,
            imgproc::morphology_default_border_value()?,
        )?;
        Ok(Self(dst))
    }

    /// 查找轮廓及层级信息（对应 `cv::findContours` 带 hierarchy 版本）。
    pub fn find_contours_with_hierarchy(
        &self,
        mode: i32,
        method: i32,
    ) -> Result<(Vec<Vec<[i32; 2]>>, Vec<[i32; 4]>), CvError> {
        let mut contours = Vector::<Vector<Point>>::new();
        let mut hierarchy = Vector::<Vec4i>::new();
        imgproc::find_contours_with_hierarchy(
            &self.0,
            &mut contours,
            &mut hierarchy,
            mode,
            method,
            Point::new(0, 0),
        )?;
        let contours_out = contours
            .iter()
            .map(|c| c.iter().map(|p| [p.x, p.y]).collect())
            .collect();
        let hierarchy_out = hierarchy.iter().map(|h| [h[0], h[1], h[2], h[3]]).collect();
        Ok((contours_out, hierarchy_out))
    }

    /// 使用 `INTER_AREA` 缩放到目标像素尺寸。
    pub fn resize_area(&self, width: u32, height: u32) -> Result<Self, CvError> {
        self.resize_with_interpolation(width, height, imgproc::INTER_AREA)
    }

    /// 使用 `INTER_CUBIC` 缩放到目标像素尺寸。
    pub fn resize_cubic(&self, width: u32, height: u32) -> Result<Self, CvError> {
        self.resize_with_interpolation(width, height, imgproc::INTER_CUBIC)
    }

    fn resize_with_interpolation(
        &self,
        width: u32,
        height: u32,
        interpolation: i32,
    ) -> Result<Self, CvError> {
        if width == 0 || height == 0 {
            return Err(CvError::InvalidImage(format!(
                "缩放目标尺寸必须大于 0: {width}x{height}"
            )));
        }
        let w = i32::try_from(width)
            .map_err(|_| CvError::InvalidImage(format!("缩放宽度超出 i32 范围: {width}")))?;
        let h = i32::try_from(height)
            .map_err(|_| CvError::InvalidImage(format!("缩放高度超出 i32 范围: {height}")))?;
        let mut resized = Mat::default();
        imgproc::resize(
            &self.0,
            &mut resized,
            Size::new(w, h),
            0.0,
            0.0,
            interpolation,
        )?;
        Ok(Self(resized))
    }

    /// 通过 `std::fs::read` + `imdecode(IMREAD_GRAYSCALE)` 读取灰度图像，完整支持 Windows Unicode 路径。
    pub fn imread_gray(path: &Path) -> Result<Self, CvError> {
        let bytes = std::fs::read(path)?;
        let mat =
            imgcodecs::imdecode(&Vector::<u8>::from_slice(&bytes), imgcodecs::IMREAD_GRAYSCALE)?;
        if mat.empty() {
            return Err(CvError::InvalidImage(format!(
                "无法解码灰度图片 {}",
                path.display()
            )));
        }
        Ok(Self(mat))
    }

    /// 对单通道二值图执行 4 连通域分析，返回标签 `1..count` 的外接矩形 `[x, y, w, h]`。
    pub fn connected_components_rects_4(&self) -> Result<Vec<[i32; 4]>, CvError> {
        if self.0.empty() {
            return Ok(Vec::new());
        }
        let mut labels = Mat::default();
        let mut stats = Mat::default();
        let mut centroids = Mat::default();
        let count = imgproc::connected_components_with_stats(
            &self.0,
            &mut labels,
            &mut stats,
            &mut centroids,
            4,
            core::CV_32S,
        )?;
        let mut rects = Vec::with_capacity(count.saturating_sub(1) as usize);
        for label in 1..count {
            let x = *stats.at_2d::<i32>(label, 0)?;
            let y = *stats.at_2d::<i32>(label, 1)?;
            let w = *stats.at_2d::<i32>(label, 2)?;
            let h = *stats.at_2d::<i32>(label, 3)?;
            rects.push([x, y, w, h]);
        }
        Ok(rects)
    }

    /// 使用 `FONT_HERSHEY_SIMPLEX` + `LINE_AA` 在图像上绘制文本（主要用于单测合成样本）。
    pub fn draw_text_simplex(
        &mut self,
        text: &str,
        origin: [i32; 2],
        font_scale: f64,
        bgr: [f64; 3],
        thickness: i32,
    ) -> Result<(), CvError> {
        imgproc::put_text(
            &mut self.0,
            text,
            Point::new(origin[0], origin[1]),
            imgproc::FONT_HERSHEY_SIMPLEX,
            font_scale,
            Scalar::new(bgr[0], bgr[1], bgr[2], 0.0),
            thickness,
            imgproc::LINE_AA,
            false,
        )?;
        Ok(())
    }

    /// 从内存图像字节解码为 3 通道 BGR 图像（绕过 Windows ANSI 路径问题）。
    pub fn imdecode_color(bytes: &[u8]) -> Result<Self, CvError> {
        let mat = imgcodecs::imdecode(&Vector::<u8>::from_slice(bytes), imgcodecs::IMREAD_COLOR)?;
        if mat.empty() {
            return Err(CvError::InvalidImage("无法从字节流解码彩色图像".into()));
        }
        Ok(Self(mat))
    }

    /// 通过 `std::fs::read` + [`Self::imdecode_color`] 读取彩色图像，完整支持 Windows Unicode 路径。
    pub fn imread_color(path: &Path) -> Result<Self, CvError> {
        let bytes = std::fs::read(path)?;
        Self::imdecode_color(&bytes).map_err(|err| {
            CvError::InvalidImage(format!("无法解码图片 {}: {err}", path.display()))
        })
    }

    /// 将图像按扩展名（如 `".png"` / `".jpg"`）编码到内存字节数组。
    pub fn imencode(&self, ext: &str) -> Result<Vec<u8>, CvError> {
        let mut buf = Vector::<u8>::new();
        let ok = imgcodecs::imencode_def(ext, &self.0, &mut buf)?;
        if !ok {
            return Err(CvError::InvalidImage(format!("图像编码失败: {ext}")));
        }
        Ok(buf.as_slice().to_vec())
    }

    /// 按指定 OpenCV 编码参数（如 `IMWRITE_WEBP_QUALITY`）编码图像到内存字节数组。
    pub fn imencode_with_params(&self, ext: &str, params: &[i32]) -> Result<Vec<u8>, CvError> {
        let mut buf = Vector::<u8>::new();
        let cv_params = Vector::<i32>::from_slice(params);
        let ok = imgcodecs::imencode(ext, &self.0, &mut buf, &cv_params)?;
        if !ok {
            return Err(CvError::InvalidImage(format!("图像编码失败: {ext}")));
        }
        Ok(buf.as_slice().to_vec())
    }

    /// 将图像编码为 WebP（`quality` 1..=100 为有损，>100 为无损）。
    pub fn encode_webp(&self, quality: i32) -> Result<Vec<u8>, CvError> {
        self.imencode_with_params(".webp", &[imgcodecs::IMWRITE_WEBP_QUALITY, quality])
    }

    /// 将图像编码为 JPEG（`quality` 1..=100）。
    pub fn encode_jpeg(&self, quality: i32) -> Result<Vec<u8>, CvError> {
        self.imencode_with_params(".jpg", &[imgcodecs::IMWRITE_JPEG_QUALITY, quality])
    }

    /// 执行 `TM_CCOEFF_NORMED` 模板匹配并返回响应矩阵（`CV_32FC1`）。
    pub fn match_template_ccoeff_normed(&self, template: &CvImage) -> Result<Self, CvError> {
        let mut scores = Mat::default();
        imgproc::match_template(
            &self.0,
            &template.0,
            &mut scores,
            imgproc::TM_CCOEFF_NORMED,
            &core::no_array(),
        )?;
        Ok(Self(scores))
    }

    /// 执行带亚像素抛物线拟合的模板匹配（复用 `matchers::match_template_subpix`）。
    pub fn match_template_subpix(
        &self,
        template: &CvImage,
        method: i32,
        mask: Option<&CvImage>,
    ) -> Result<MatchPoint, CvError> {
        let mask_mat = mask.map(Self::as_mat);
        let (pt, score) =
            crate::matchers::match_template_subpix(&self.0, &template.0, method, mask_mat)?;
        Ok(MatchPoint {
            x: f64::from(pt.x),
            y: f64::from(pt.y),
            score,
        })
    }

    /// 执行 `TM_CCOEFF_NORMED` 亚像素模板匹配。
    pub fn match_template_subpix_ccoeff_normed(
        &self,
        template: &CvImage,
    ) -> Result<MatchPoint, CvError> {
        self.match_template_subpix(template, imgproc::TM_CCOEFF_NORMED, None)
    }

    /// 计算单通道矩阵的最小值、最大值及其坐标（对应 `cv::minMaxLoc`）。
    pub fn min_max_loc(&self) -> Result<MinMaxLoc, CvError> {
        let mut min_val = 0.0;
        let mut max_val = 0.0;
        let mut min_loc = Point::default();
        let mut max_loc = Point::default();
        core::min_max_loc(
            &self.0,
            Some(&mut min_val),
            Some(&mut max_val),
            Some(&mut min_loc),
            Some(&mut max_loc),
            &core::no_array(),
        )?;
        Ok(MinMaxLoc {
            min_val,
            max_val,
            min_loc: [min_loc.x, min_loc.y],
            max_loc: [max_loc.x, max_loc.y],
        })
    }

    /// 在图像上绘制矩形（`thickness = -1` 为实心填充，对应 `cv::rectangle` + `LINE_8`）。
    pub fn draw_rectangle(
        &mut self,
        rect: PixelRect,
        bgr: [f64; 3],
        thickness: i32,
    ) -> Result<(), CvError> {
        let cv_rect = pixel_rect_to_cv_rect(rect)?;
        imgproc::rectangle(
            &mut self.0,
            cv_rect,
            Scalar::new(bgr[0], bgr[1], bgr[2], 0.0),
            thickness,
            imgproc::LINE_8,
            0,
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn with_mat_view_tight_gray_bgr_bgra_pixels_match() {
        // Gray8: 3x2
        let gray_raw = vec![10u8, 20, 30, 40, 50, 60];
        let gray_view = ImageView::from_tight(&gray_raw, 3, 2, ImageFormat::Gray8).unwrap();
        with_mat_view(gray_view, |m| {
            assert_eq!((m.rows(), m.cols(), m.channels()), (2, 3, 1));
            for y in 0..2 {
                for x in 0..3 {
                    assert_eq!(*m.at_2d::<u8>(y, x)?, gray_raw[(y * 3 + x) as usize]);
                }
            }
            Ok(())
        })
        .unwrap();

        // Bgr24: 2x2
        let bgr_raw = vec![
            1, 2, 3, 4, 5, 6, // row 0
            7, 8, 9, 10, 11, 12, // row 1
        ];
        let bgr_view = ImageView::from_tight(&bgr_raw, 2, 2, ImageFormat::Bgr24).unwrap();
        with_mat_view(bgr_view, |m| {
            assert_eq!((m.rows(), m.cols(), m.channels()), (2, 2, 3));
            for y in 0..2 {
                for x in 0..2 {
                    let off = ((y * 2 + x) * 3) as usize;
                    let px = *m.at_2d::<Vec3b>(y, x)?;
                    assert_eq!([px[0], px[1], px[2]], [bgr_raw[off], bgr_raw[off + 1], bgr_raw[off + 2]]);
                }
            }
            Ok(())
        })
        .unwrap();

        // Bgra32: 2x2
        let bgra_raw = vec![
            10, 20, 30, 255, 40, 50, 60, 200, // row 0
            70, 80, 90, 150, 100, 110, 120, 100, // row 1
        ];
        let bgra_view = ImageView::from_tight(&bgra_raw, 2, 2, ImageFormat::Bgra32).unwrap();
        with_mat_view(bgra_view, |m| {
            assert_eq!((m.rows(), m.cols(), m.channels()), (2, 2, 4));
            for y in 0..2 {
                for x in 0..2 {
                    let off = ((y * 2 + x) * 4) as usize;
                    let px = *m.at_2d::<Vec4b>(y, x)?;
                    assert_eq!(
                        [px[0], px[1], px[2], px[3]],
                        [
                            bgra_raw[off],
                            bgra_raw[off + 1],
                            bgra_raw[off + 2],
                            bgra_raw[off + 3]
                        ]
                    );
                }
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn with_mat_view_padded_stride_respects_step() {
        // 2x3 BGR24 (row_bytes = 6), stride = 10 (4 bytes padding per row).
        let raw = vec![
            1, 2, 3, 4, 5, 6, 0xAA, 0xAA, 0xAA, 0xAA, // row 0
            11, 12, 13, 14, 15, 16, 0xBB, 0xBB, 0xBB, 0xBB, // row 1
            21, 22, 23, 24, 25, 26, 0xCC, 0xCC, 0xCC, 0xCC, // row 2
        ];
        let view = ImageView::try_new(&raw, 2, 3, 10, ImageFormat::Bgr24).unwrap();
        with_mat_view(view, |m| {
            assert_eq!((m.rows(), m.cols(), m.channels()), (3, 2, 3));
            assert_eq!(m.step1(0)?, 10);
            for y in 0..3 {
                for x in 0..2 {
                    let off = (y as usize) * 10 + (x as usize) * 3;
                    let px = *m.at_2d::<Vec3b>(y, x)?;
                    assert_eq!([px[0], px[1], px[2]], [raw[off], raw[off + 1], raw[off + 2]]);
                }
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn with_mat_view_non_contiguous_roi_without_last_row_padding() {
        // 2x3 BGRA32 (row_bytes = 8), stride = 12, last row omits trailing 4-byte padding.
        // Exact required length = (3 - 1) * 12 + 8 = 32 bytes.
        let mut raw = vec![0xEEu8; 32];
        let rows: [[u8; 8]; 3] = [
            [1, 2, 3, 255, 4, 5, 6, 254],
            [7, 8, 9, 253, 10, 11, 12, 252],
            [13, 14, 15, 251, 16, 17, 18, 250],
        ];
        raw[0..8].copy_from_slice(&rows[0]);
        raw[12..20].copy_from_slice(&rows[1]);
        raw[24..32].copy_from_slice(&rows[2]);

        let view = ImageView::try_new(&raw, 2, 3, 12, ImageFormat::Bgra32).unwrap();
        with_mat_view(view, |m| {
            assert_eq!((m.rows(), m.cols(), m.channels()), (3, 2, 4));
            assert_eq!(m.step1(0)?, 12);
            for (y, expected_row) in rows.iter().enumerate() {
                for x in 0..2 {
                    let px = *m.at_2d::<Vec4b>(y as i32, x as i32)?;
                    let off = x * 4;
                    assert_eq!(
                        [px[0], px[1], px[2], px[3]],
                        [
                            expected_row[off],
                            expected_row[off + 1],
                            expected_row[off + 2],
                            expected_row[off + 3],
                        ]
                    );
                }
            }
            Ok(())
        })
        .unwrap();

        // Construct directly bypassing try_new to verify with_mat_view enforces length itself.
        let too_short = ImageView {
            data: &raw[..31],
            width: 2,
            height: 3,
            stride: 12,
            format: ImageFormat::Bgra32,
        };
        assert!(matches!(
            with_mat_view(too_short, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));
    }

    #[test]
    fn with_mat_view_rejects_empty_small_stride_short_buf_and_overflow() {
        let data = vec![0u8; 32];

        // Zero width / zero height
        for (w, h) in [(0, 0), (0, 2), (2, 0)] {
            let v = ImageView {
                data: &data,
                width: w,
                height: h,
                stride: 8,
                format: ImageFormat::Gray8,
            };
            assert!(matches!(
                with_mat_view(v, |_| Ok(())),
                Err(CvError::InvalidImage(_))
            ));
        }

        // stride < width * bpp
        let small_stride = ImageView {
            data: &data,
            width: 4,
            height: 2,
            stride: 11,
            format: ImageFormat::Bgr24,
        };
        assert!(matches!(
            with_mat_view(small_stride, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));

        // data shorter than required
        let short_buf = ImageView {
            data: &data[..10],
            width: 4,
            height: 2,
            stride: 12,
            format: ImageFormat::Bgr24,
        };
        assert!(matches!(
            with_mat_view(short_buf, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));

        // overflow in (height - 1) * stride
        let mul_overflow = ImageView {
            data: &data,
            width: 2,
            height: 3,
            stride: usize::MAX,
            format: ImageFormat::Gray8,
        };
        assert!(matches!(
            with_mat_view(mul_overflow, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));

        // overflow in last_row_offset + row_bytes
        let add_overflow = ImageView {
            data: &data,
            width: 2,
            height: 2,
            stride: usize::MAX - 1,
            format: ImageFormat::Gray8,
        };
        assert!(matches!(
            with_mat_view(add_overflow, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));

        // i32 dimension overflow
        let dim_overflow = ImageView {
            data: &data,
            width: (i32::MAX as u32) + 1,
            height: 1,
            stride: usize::MAX,
            format: ImageFormat::Gray8,
        };
        assert!(matches!(
            with_mat_view(dim_overflow, |_| Ok(())),
            Err(CvError::InvalidImage(_))
        ));
    }

    #[test]
    fn cv_image_core_ops_round_trip() {
        let mut img = CvImage::new_with_scalar(20, 30, 3, [10.0, 20.0, 30.0, 0.0]).unwrap();
        assert!(!img.is_empty());
        assert_eq!((img.rows(), img.cols(), img.channels()), (20, 30, 3));
        assert_eq!((img.width(), img.height()), (30, 20));
        assert_eq!(img.at_bgr(5, 5).unwrap(), [10, 20, 30]);

        // fill_roi + crop_clone
        let rect = PixelRect::new(4, 5, 8, 6);
        img.fill_roi(rect, [255.0, 255.0, 255.0, 0.0]).unwrap();
        assert_eq!(img.at_bgr(5, 4).unwrap(), [255, 255, 255]);
        let crop = img.crop_clone(rect).unwrap();
        assert_eq!((crop.width(), crop.height()), (8, 6));
        assert_eq!(crop.at_bgr(0, 0).unwrap(), [255, 255, 255]);

        // as_image_view + to_owned_image + from_owned round-trip
        let view = img.as_image_view().unwrap();
        assert_eq!((view.width, view.height, view.format), (30, 20, ImageFormat::Bgr24));
        let owned = img.to_owned_image().unwrap();
        let rebuilt = CvImage::from_owned(&owned).unwrap();
        assert_eq!(rebuilt.at_bgr(5, 4).unwrap(), [255, 255, 255]);
        assert_eq!(rebuilt.at_bgr(0, 0).unwrap(), [10, 20, 30]);

        // to_gray + in_range + morphology_ex + find_contours_with_hierarchy
        let gray = img.to_gray().unwrap();
        assert_eq!(gray.channels(), 1);
        assert_eq!(gray.at_u8(5, 4).unwrap(), 255);
        let mask = gray
            .in_range([200.0, 0.0, 0.0, 0.0], [255.0, 0.0, 0.0, 0.0])
            .unwrap();
        let morphed = mask.morphology_ex(imgproc::MORPH_CLOSE, imgproc::MORPH_RECT, 3, 3).unwrap();
        let (contours, hierarchy) = morphed
            .find_contours_with_hierarchy(imgproc::RETR_EXTERNAL, imgproc::CHAIN_APPROX_SIMPLE)
            .unwrap();
        assert_eq!(contours.len(), 1);
        assert_eq!(hierarchy.len(), 1);

        // resize_area + imencode/imdecode_color
        let small = img.resize_area(15, 10).unwrap();
        assert_eq!((small.width(), small.height()), (15, 10));
        let png = img.imencode(".png").unwrap();
        let decoded = CvImage::imdecode_color(&png).unwrap();
        assert_eq!(decoded.at_bgr(5, 4).unwrap(), [255, 255, 255]);
        let webp = img.encode_webp(90).unwrap();
        assert!(!webp.is_empty());
        let webp_ll = img.encode_webp(101).unwrap();
        assert!(!webp_ll.is_empty());
        let jpg = img.encode_jpeg(90).unwrap();
        assert!(!jpg.is_empty());

        // match_template_ccoeff_normed + min_max_loc (float32 rejects as_image_view)
        // 纯色矩形方差为 0 会使 TM_CCOEFF_NORMED 退化，在目标 ROI 内写入非对称纹理以产生唯一峰值。
        img.fill_roi(PixelRect::new(5, 6, 3, 2), [0.0, 0.0, 255.0, 0.0])
            .unwrap();
        img.fill_roi(PixelRect::new(9, 8, 2, 2), [255.0, 0.0, 0.0, 0.0])
            .unwrap();
        let textured_crop = img.crop_clone(rect).unwrap();
        let scores = img.match_template_ccoeff_normed(&textured_crop).unwrap();
        assert!(matches!(scores.as_image_view(), Err(CvError::InvalidImage(_))));
        let mm = scores.min_max_loc().unwrap();
        assert!(mm.max_val > 0.99);
        assert_eq!(mm.max_loc, [4, 5]);

        // draw_rectangle
        let mut canvas = CvImage::zeros(10, 10, 3).unwrap();
        canvas.draw_rectangle(PixelRect::new(2, 2, 4, 4), [0.0, 0.0, 255.0], -1).unwrap();
        assert_eq!(canvas.at_bgr(3, 3).unwrap(), [0, 0, 255]);
        assert_eq!(canvas.at_bgr(0, 0).unwrap(), [0, 0, 0]);

        // empty image rejects as_image_view
        assert!(matches!(
            CvImage::empty().as_image_view(),
            Err(CvError::InvalidImage(_))
        ));

        // BGRA pixel accessor
        let bgra = CvImage::new_with_scalar(2, 2, 4, [1.0, 2.0, 3.0, 255.0]).unwrap();
        assert_eq!(bgra.at_bgra(1, 1).unwrap(), [1, 2, 3, 255]);
    }

    #[test]
    fn phase2_helpers_cubic_cc_text_and_view_masks() {
        // resize_cubic
        let src = CvImage::new_with_scalar(10, 10, 3, [20.0, 40.0, 60.0, 0.0]).unwrap();
        let up = src.resize_cubic(20, 20).unwrap();
        assert_eq!((up.width(), up.height(), up.channels()), (20, 20, 3));

        // draw_text_simplex
        let mut text_img = CvImage::new_with_scalar(18, 41, 3, [0.0, 0.0, 0.0, 0.0]).unwrap();
        text_img
            .draw_text_simplex("12", [2, 14], 0.48, [255.0, 255.0, 255.0], 1)
            .unwrap();
        let white_mask = hsv_white_mask_view(
            text_img.as_image_view().unwrap(),
            PixelRect::new(0, 0, 41, 18),
        )
        .unwrap();
        assert!(!white_mask.connected_components_rects_4().unwrap().is_empty());

        // rgb_in_range_connected_rects_4_view (two separated pure-red rectangles)
        let mut scene = CvImage::zeros(20, 40, 3).unwrap();
        // BGR for pure RGB (255, 0, 0) is [0, 0, 255].
        scene
            .fill_roi(PixelRect::new(2, 3, 5, 4), [0.0, 0.0, 255.0, 0.0])
            .unwrap();
        scene
            .fill_roi(PixelRect::new(20, 10, 6, 3), [0.0, 0.0, 255.0, 0.0])
            .unwrap();
        let rects = rgb_in_range_connected_rects_4_view(
            scene.as_image_view().unwrap(),
            PixelRect::new(0, 0, 40, 20),
            [255.0, 0.0, 0.0],
            [255.0, 0.0, 0.0],
        )
        .unwrap();
        assert_eq!(rects.len(), 2);
        assert!(rects.contains(&[2, 3, 5, 4]));
        assert!(rects.contains(&[20, 10, 6, 3]));

        // crop_roi_to_bgr_owned for both BGR24 and BGRA32
        let bgr_owned = crop_roi_to_bgr_owned(
            scene.as_image_view().unwrap(),
            PixelRect::new(2, 3, 5, 4),
        )
        .unwrap();
        assert_eq!(bgr_owned.format(), ImageFormat::Bgr24);
        assert_eq!(bgr_owned.as_view().row(0).unwrap()[0..3], [0, 0, 255]);

        let bgra_scene = CvImage::new_with_scalar(10, 10, 4, [11.0, 22.0, 33.0, 255.0]).unwrap();
        let bgra_to_bgr = crop_roi_to_bgr_owned(
            bgra_scene.as_image_view().unwrap(),
            PixelRect::new(1, 1, 3, 2),
        )
        .unwrap();
        assert_eq!(bgra_to_bgr.format(), ImageFormat::Bgr24);
        assert_eq!((bgra_to_bgr.width(), bgra_to_bgr.height()), (3, 2));
        assert_eq!(bgra_to_bgr.as_view().row(0).unwrap()[0..3], [11, 22, 33]);
    }
}
