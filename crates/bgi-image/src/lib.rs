//! Neutral, zero-dependency image primitives shared across capture, CV, and inference crates.
//!
//! All buffer validation uses checked arithmetic and supports non-contiguous ROI views whose
//! final row omits trailing stride padding (`data.len() >= (height - 1) * stride + width * bpp`).

use std::error::Error;
use std::fmt;

/// Pixel memory layout for packed interleaved images.
///
/// Mirrors `bgi-capture`'s `Bgr24` / `Bgra32` formats and adds single-channel `Gray8` for CV and
/// inference pipelines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    /// 8-bit single-channel grayscale (1 byte per pixel).
    Gray8,
    /// 24-bit interleaved BGR color (3 bytes per pixel).
    Bgr24,
    /// 32-bit interleaved BGRA color (4 bytes per pixel).
    Bgra32,
}

impl ImageFormat {
    /// Returns the number of channels per pixel.
    pub const fn channels(self) -> usize {
        match self {
            Self::Gray8 => 1,
            Self::Bgr24 => 3,
            Self::Bgra32 => 4,
        }
    }

    /// Returns the byte width of a single pixel.
    pub const fn bytes_per_pixel(self) -> usize {
        self.channels()
    }
}

/// Axis-aligned rectangle in unsigned image pixel coordinates.
///
/// Uses `u32` for all fields to match [`ImageView`] / [`OwnedImage`] dimensions and
/// `bgi-capture`'s `RoiRect`, preventing negative coordinates or sizes at the type level.
/// This is intentionally distinct from `bgi-cv::artifact_salvage::PixelRect`, which uses `i32`
/// to mirror OpenCV's `Rect`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl PixelRect {
    /// Creates a new pixel rectangle.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` if either dimension is zero.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the number of pixels covered by this rectangle.
    pub const fn area(self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }

    /// Returns `true` if `other` is non-empty and lies entirely inside `self`.
    pub const fn contains(self, other: PixelRect) -> bool {
        if self.is_empty() || other.is_empty() {
            return false;
        }
        let self_r = (self.x as u64) + (self.width as u64);
        let self_b = (self.y as u64) + (self.height as u64);
        let other_r = (other.x as u64) + (other.width as u64);
        let other_b = (other.y as u64) + (other.height as u64);
        other.x >= self.x && other.y >= self.y && other_r <= self_r && other_b <= self_b
    }

    /// Clamps `self` to `[0, full_width) x [0, full_height)`. Returns `None` if empty or outside.
    pub fn clamp_to(self, full_width: u32, full_height: u32) -> Option<PixelRect> {
        if self.is_empty() || self.x >= full_width || self.y >= full_height {
            return None;
        }
        let width = self.width.min(full_width - self.x);
        let height = self.height.min(full_height - self.y);
        if width == 0 || height == 0 {
            return None;
        }
        Some(PixelRect {
            x: self.x,
            y: self.y,
            width,
            height,
        })
    }

    /// Returns the integer center point `(x + width / 2, y + height / 2)` with saturation.
    pub const fn center(self) -> (u32, u32) {
        (
            self.x.saturating_add(self.width / 2),
            self.y.saturating_add(self.height / 2),
        )
    }
}

/// Validation failure returned when constructing or slicing image views and buffers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageError {
    /// `stride` is smaller than the minimum byte length of a row (`width * bytes_per_pixel`).
    StrideTooSmall {
        stride: usize,
        min_row_bytes: usize,
    },
    /// Backing buffer is shorter than the minimum byte length required for the image layout.
    BufferTooShort {
        actual: usize,
        required: usize,
    },
    /// Checked integer arithmetic overflowed while computing byte offsets or buffer sizes.
    SizeOverflow,
    /// Requested sub-rectangle lies outside the bounds of the source image.
    RectOutOfBounds {
        rect: PixelRect,
        width: u32,
        height: u32,
    },
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StrideTooSmall {
                stride,
                min_row_bytes,
            } => write!(
                f,
                "image stride ({stride}) is smaller than row byte width ({min_row_bytes})"
            ),
            Self::BufferTooShort { actual, required } => write!(
                f,
                "image buffer length ({actual}) is shorter than required ({required})"
            ),
            Self::SizeOverflow => write!(f, "image size calculation overflowed"),
            Self::RectOutOfBounds {
                rect,
                width,
                height,
            } => write!(
                f,
                "rectangle ({}, {}, {}x{}) is out of bounds for image ({width}x{height})",
                rect.x, rect.y, rect.width, rect.height
            ),
        }
    }
}

impl Error for ImageError {}

/// Borrowed, read-only view of an interleaved image buffer with explicit row stride.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageView<'a> {
    pub data: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub format: ImageFormat,
}

impl<'a> ImageView<'a> {
    /// Constructs a validated view over `data`.
    ///
    /// Requires `stride >= width * bpp` and, when both dimensions are non-zero,
    /// `data.len() >= (height - 1) * stride + width * bpp`. Trailing padding after the last row
    /// is intentionally not required so non-contiguous ROI buffers are accepted directly.
    /// When `width == 0` or `height == 0`, zero bytes are required.
    pub fn try_new(
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
        format: ImageFormat,
    ) -> Result<Self, ImageError> {
        let view = Self {
            data,
            width,
            height,
            stride,
            format,
        };
        view.validate()?;
        Ok(view)
    }

    /// Constructs a validated tightly packed view (`stride == width * bpp`).
    pub fn from_tight(
        data: &'a [u8],
        width: u32,
        height: u32,
        format: ImageFormat,
    ) -> Result<Self, ImageError> {
        let stride = row_bytes_checked(width, format)?;
        Self::try_new(data, width, height, stride, format)
    }

    /// Re-validates the dimensions, stride, and backing buffer length using checked arithmetic.
    pub fn validate(&self) -> Result<(), ImageError> {
        validate_layout(
            self.data.len(),
            self.width,
            self.height,
            self.stride,
            self.format,
        )
    }

    /// Returns `true` if either dimension is zero.
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` if `stride` equals the exact unpadded row byte length.
    pub fn is_tight(&self) -> bool {
        row_bytes_checked(self.width, self.format) == Ok(self.stride)
    }

    /// Returns row `y` with exact length `width * bytes_per_pixel`, or `None` if out of range
    /// or if the view layout is invalid.
    pub fn row(&self, y: u32) -> Option<&'a [u8]> {
        if y >= self.height {
            return None;
        }
        if self.width == 0 {
            return Some(&self.data[..0]);
        }
        let row_bytes = row_bytes_checked(self.width, self.format).ok()?;
        if self.stride < row_bytes {
            return None;
        }
        let start = usize::try_from(y).ok()?.checked_mul(self.stride)?;
        let end = start.checked_add(row_bytes)?;
        self.data.get(start..end)
    }

    /// Returns a zero-copy strided sub-view for `rect`.
    ///
    /// The returned slice ends immediately after the last pixel of the final row
    /// (`width * bytes_per_pixel`), without requiring trailing row padding.
    pub fn subview(&self, rect: PixelRect) -> Result<ImageView<'a>, ImageError> {
        self.validate()?;
        if rect.x > self.width
            || rect.y > self.height
            || rect.width > self.width - rect.x
            || rect.height > self.height - rect.y
        {
            return Err(ImageError::RectOutOfBounds {
                rect,
                width: self.width,
                height: self.height,
            });
        }

        let bpp = self.format.bytes_per_pixel();
        let sub_row_bytes = row_bytes_checked(rect.width, self.format)?;
        if rect.is_empty() {
            return Ok(ImageView {
                data: &self.data[..0],
                width: rect.width,
                height: rect.height,
                stride: sub_row_bytes,
                format: self.format,
            });
        }

        let start_row = usize::try_from(rect.y).map_err(|_| ImageError::SizeOverflow)?;
        let start_col = usize::try_from(rect.x).map_err(|_| ImageError::SizeOverflow)?;
        let start = start_row
            .checked_mul(self.stride)
            .and_then(|row_off| {
                start_col
                    .checked_mul(bpp)
                    .and_then(|col_off| row_off.checked_add(col_off))
            })
            .ok_or(ImageError::SizeOverflow)?;

        let last_row_off = usize::try_from(rect.height - 1)
            .map_err(|_| ImageError::SizeOverflow)?
            .checked_mul(self.stride)
            .ok_or(ImageError::SizeOverflow)?;
        let sub_len = last_row_off
            .checked_add(sub_row_bytes)
            .ok_or(ImageError::SizeOverflow)?;
        let end = start.checked_add(sub_len).ok_or(ImageError::SizeOverflow)?;
        if end > self.data.len() {
            return Err(ImageError::BufferTooShort {
                actual: self.data.len(),
                required: end,
            });
        }

        Ok(ImageView {
            data: &self.data[start..end],
            width: rect.width,
            height: rect.height,
            stride: self.stride,
            format: self.format,
        })
    }

    /// Copies the logical image rows into a tightly packed [`OwnedImage`].
    ///
    /// # Panics
    /// Panics if this view has invalid dimensions, stride, or buffer length.
    pub fn to_owned_image(&self) -> OwnedImage {
        self.validate()
            .expect("ImageView::to_owned_image called on an invalid ImageView");
        let row_bytes = row_bytes_checked(self.width, self.format).expect("row byte size overflow");
        if self.is_empty() {
            return OwnedImage {
                data: Vec::new(),
                width: self.width,
                height: self.height,
                stride: row_bytes,
                format: self.format,
            };
        }

        let total_len = row_bytes
            .checked_mul(usize::try_from(self.height).expect("height exceeds usize"))
            .expect("OwnedImage byte size overflow");
        if self.stride == row_bytes {
            return OwnedImage {
                data: self.data[..total_len].to_vec(),
                width: self.width,
                height: self.height,
                stride: row_bytes,
                format: self.format,
            };
        }

        let mut out = Vec::with_capacity(total_len);
        for y in 0..self.height {
            let start = (y as usize) * self.stride;
            out.extend_from_slice(&self.data[start..start + row_bytes]);
        }
        OwnedImage {
            data: out,
            width: self.width,
            height: self.height,
            stride: row_bytes,
            format: self.format,
        }
    }
}

/// Owned interleaved image buffer with validated dimensions and row stride.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnedImage {
    data: Vec<u8>,
    width: u32,
    height: u32,
    stride: usize,
    format: ImageFormat,
}

impl OwnedImage {
    /// Wraps an owned buffer after validating its stride and required length.
    pub fn try_new(
        data: Vec<u8>,
        width: u32,
        height: u32,
        stride: usize,
        format: ImageFormat,
    ) -> Result<Self, ImageError> {
        validate_layout(data.len(), width, height, stride, format)?;
        Ok(Self {
            data,
            width,
            height,
            stride,
            format,
        })
    }

    /// Wraps a tightly packed owned buffer (`stride == width * bpp`).
    pub fn from_tight(
        data: Vec<u8>,
        width: u32,
        height: u32,
        format: ImageFormat,
    ) -> Result<Self, ImageError> {
        let stride = row_bytes_checked(width, format)?;
        Self::try_new(data, width, height, stride, format)
    }

    /// Allocates a tightly packed zero-initialized image buffer.
    pub fn new_zeroed(width: u32, height: u32, format: ImageFormat) -> Result<Self, ImageError> {
        let row_bytes = row_bytes_checked(width, format)?;
        let total_len = if width == 0 || height == 0 {
            0
        } else {
            usize::try_from(height)
                .map_err(|_| ImageError::SizeOverflow)?
                .checked_mul(row_bytes)
                .ok_or(ImageError::SizeOverflow)?
        };
        Ok(Self {
            data: vec![0u8; total_len],
            width,
            height,
            stride: row_bytes,
            format,
        })
    }

    /// Borrows this image as a validated [`ImageView`].
    pub fn as_view(&self) -> ImageView<'_> {
        ImageView {
            data: &self.data,
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
        }
    }

    /// Consumes this image and returns the backing byte vector.
    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    /// Returns a read-only slice of the backing bytes.
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Returns a mutable slice of the backing bytes.
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Returns the image width in pixels.
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Returns the image height in pixels.
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Returns the row stride in bytes.
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Returns the pixel format.
    pub const fn format(&self) -> ImageFormat {
        self.format
    }

    /// Returns the unpadded row byte length (`width * bytes_per_pixel`).
    pub const fn row_bytes(&self) -> usize {
        (self.width as usize) * self.format.bytes_per_pixel()
    }

    /// Returns `true` if either dimension is zero.
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns `true` if `stride` equals the unpadded row byte length.
    pub const fn is_tight(&self) -> bool {
        self.stride == self.row_bytes()
    }
}

/// Computes `width * format.bytes_per_pixel()` with overflow checking.
fn row_bytes_checked(width: u32, format: ImageFormat) -> Result<usize, ImageError> {
    usize::try_from(width)
        .map_err(|_| ImageError::SizeOverflow)?
        .checked_mul(format.bytes_per_pixel())
        .ok_or(ImageError::SizeOverflow)
}

/// Validates stride and minimum backing buffer length for the given image layout.
fn validate_layout(
    data_len: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: ImageFormat,
) -> Result<(), ImageError> {
    let row_bytes = row_bytes_checked(width, format)?;
    if stride < row_bytes {
        return Err(ImageError::StrideTooSmall {
            stride,
            min_row_bytes: row_bytes,
        });
    }
    let required = if width == 0 || height == 0 {
        0
    } else {
        let last_row_index = usize::try_from(height - 1).map_err(|_| ImageError::SizeOverflow)?;
        let last_row_offset = last_row_index
            .checked_mul(stride)
            .ok_or(ImageError::SizeOverflow)?;
        last_row_offset
            .checked_add(row_bytes)
            .ok_or(ImageError::SizeOverflow)?
    };
    if data_len < required {
        return Err(ImageError::BufferTooShort {
            actual: data_len,
            required,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_format_channels_and_bpp() {
        assert_eq!(ImageFormat::Gray8.channels(), 1);
        assert_eq!(ImageFormat::Gray8.bytes_per_pixel(), 1);
        assert_eq!(ImageFormat::Bgr24.channels(), 3);
        assert_eq!(ImageFormat::Bgr24.bytes_per_pixel(), 3);
        assert_eq!(ImageFormat::Bgra32.channels(), 4);
        assert_eq!(ImageFormat::Bgra32.bytes_per_pixel(), 4);
    }

    #[test]
    fn tight_view_rows_and_owned_round_trip() {
        // 3x2 BGR24 image where each pixel is [x, y, 255].
        let raw = vec![
            0, 0, 255, 1, 0, 255, 2, 0, 255, // y = 0
            0, 1, 255, 1, 1, 255, 2, 1, 255, // y = 1
        ];
        let view = ImageView::from_tight(&raw, 3, 2, ImageFormat::Bgr24).unwrap();
        assert!(view.is_tight());
        assert!(!view.is_empty());
        assert_eq!(view.stride, 9);
        assert_eq!(view.row(0), Some(&raw[0..9]));
        assert_eq!(view.row(1), Some(&raw[9..18]));
        assert_eq!(view.row(2), None);

        let owned = view.to_owned_image();
        assert!(owned.is_tight());
        assert_eq!(owned.width(), 3);
        assert_eq!(owned.height(), 2);
        assert_eq!(owned.stride(), 9);
        assert_eq!(owned.format(), ImageFormat::Bgr24);
        assert_eq!(owned.row_bytes(), 9);
        assert_eq!(owned.data(), raw.as_slice());
        assert_eq!(owned.as_view(), view);
        assert_eq!(owned.into_raw(), raw);
    }

    #[test]
    fn padded_stride_view_strips_padding_in_to_owned_image() {
        // 2x3 Gray8 image with stride 5 (3 bytes of padding per row).
        let raw = vec![
            10, 11, 0xAA, 0xAA, 0xAA, // row 0
            20, 21, 0xBB, 0xBB, 0xBB, // row 1
            30, 31, 0xCC, 0xCC, 0xCC, // row 2
        ];
        let view = ImageView::try_new(&raw, 2, 3, 5, ImageFormat::Gray8).unwrap();
        assert!(!view.is_tight());
        assert_eq!(view.row(0), Some(&[10, 11][..]));
        assert_eq!(view.row(1), Some(&[20, 21][..]));
        assert_eq!(view.row(2), Some(&[30, 31][..]));

        let owned = view.to_owned_image();
        assert!(owned.is_tight());
        assert_eq!(owned.stride(), 2);
        assert_eq!(owned.data(), &[10, 11, 20, 21, 30, 31]);
    }

    #[test]
    fn non_contiguous_roi_without_last_row_padding_is_valid() {
        // 2x3 BGRA32 (row_bytes = 8), stride = 12, last row has NO trailing 4-byte padding.
        // Required len = (3 - 1) * 12 + 8 = 32 bytes.
        let mut raw = vec![0xEE; 32];
        let r0 = [1, 2, 3, 255, 4, 5, 6, 255];
        let r1 = [7, 8, 9, 255, 10, 11, 12, 255];
        let r2 = [13, 14, 15, 255, 16, 17, 18, 255];
        raw[0..8].copy_from_slice(&r0);
        raw[12..20].copy_from_slice(&r1);
        raw[24..32].copy_from_slice(&r2);

        let view = ImageView::try_new(&raw, 2, 3, 12, ImageFormat::Bgra32).unwrap();
        assert_eq!(view.row(0), Some(&r0[..]));
        assert_eq!(view.row(1), Some(&r1[..]));
        assert_eq!(view.row(2), Some(&r2[..]));
        assert_eq!(view.row(3), None);

        let owned = view.to_owned_image();
        assert_eq!(owned.stride(), 8);
        assert_eq!(owned.data().len(), 24);
        assert_eq!(&owned.data()[0..8], &r0);
        assert_eq!(&owned.data()[8..16], &r1);
        assert_eq!(&owned.data()[16..24], &r2);

        // One byte shorter must fail.
        let err = ImageView::try_new(&raw[..31], 2, 3, 12, ImageFormat::Bgra32).unwrap_err();
        assert_eq!(
            err,
            ImageError::BufferTooShort {
                actual: 31,
                required: 32,
            }
        );
    }

    #[test]
    fn rejects_short_buffer_small_stride_and_overflow() {
        let data = vec![0u8; 16];

        assert_eq!(
            ImageView::try_new(&data, 4, 2, 11, ImageFormat::Bgr24).unwrap_err(),
            ImageError::StrideTooSmall {
                stride: 11,
                min_row_bytes: 12,
            }
        );

        assert_eq!(
            ImageView::from_tight(&data, 4, 2, ImageFormat::Bgr24).unwrap_err(),
            ImageError::BufferTooShort {
                actual: 16,
                required: 24,
            }
        );

        // Overflow in (height - 1) * stride
        assert_eq!(
            ImageView::try_new(&data, 1, 3, usize::MAX, ImageFormat::Gray8).unwrap_err(),
            ImageError::SizeOverflow
        );

        // Overflow in last_row_offset + row_bytes
        assert_eq!(
            ImageView::try_new(&data, 2, 2, usize::MAX - 1, ImageFormat::Gray8).unwrap_err(),
            ImageError::SizeOverflow
        );

        // OwnedImage::new_zeroed rejects overflow as well.
        assert_eq!(
            OwnedImage::new_zeroed(u32::MAX, u32::MAX, ImageFormat::Bgra32).unwrap_err(),
            ImageError::SizeOverflow
        );
    }

    #[test]
    fn subview_is_zero_copy_exact_slice_and_rejects_out_of_bounds() {
        // 4x3 Gray8 tightly packed: value = y * 10 + x.
        let raw = vec![
            0, 1, 2, 3, // y = 0
            10, 11, 12, 13, // y = 1
            20, 21, 22, 23, // y = 2
        ];
        let view = ImageView::from_tight(&raw, 4, 3, ImageFormat::Gray8).unwrap();

        let rect = PixelRect::new(1, 1, 2, 2);
        let sub = view.subview(rect).unwrap();
        assert_eq!(sub.width, 2);
        assert_eq!(sub.height, 2);
        assert_eq!(sub.stride, 4);
        assert_eq!(sub.format, ImageFormat::Gray8);
        // Exact slice from (1,1) [index 5] through end of row 2's pixel (2,2) [index 11 exclusive].
        assert_eq!(sub.data.len(), 6);
        assert_eq!(sub.data.as_ptr(), unsafe { raw.as_ptr().add(5) });
        assert_eq!(sub.row(0), Some(&[11, 12][..]));
        assert_eq!(sub.row(1), Some(&[21, 22][..]));
        assert_eq!(sub.row(2), None);
        assert_eq!(sub.to_owned_image().data(), &[11, 12, 21, 22]);

        // Nested subview at bottom-right corner with no trailing padding.
        let corner = sub.subview(PixelRect::new(1, 1, 1, 1)).unwrap();
        assert_eq!(corner.data, &[22]);
        assert_eq!(corner.data.as_ptr(), unsafe { raw.as_ptr().add(10) });

        // Out-of-bounds rects are rejected, including u32 overflow in x + width.
        let oob = PixelRect::new(3, 1, 2, 1);
        assert_eq!(
            view.subview(oob).unwrap_err(),
            ImageError::RectOutOfBounds {
                rect: oob,
                width: 4,
                height: 3,
            }
        );
        let overflow_rect = PixelRect::new(u32::MAX, 0, 2, 1);
        assert_eq!(
            view.subview(overflow_rect).unwrap_err(),
            ImageError::RectOutOfBounds {
                rect: overflow_rect,
                width: 4,
                height: 3,
            }
        );
    }

    #[test]
    fn zero_width_and_zero_height_boundaries() {
        let empty: &[u8] = &[];

        let v00 = ImageView::from_tight(empty, 0, 0, ImageFormat::Bgra32).unwrap();
        assert!(v00.is_empty());
        assert!(v00.is_tight());
        assert_eq!(v00.row(0), None);
        assert_eq!(v00.to_owned_image().data(), empty);

        let v0h = ImageView::try_new(empty, 0, 5, 16, ImageFormat::Bgr24).unwrap();
        assert!(v0h.is_empty());
        assert!(!v0h.is_tight());
        assert_eq!(v0h.row(0), Some(empty));
        assert_eq!(v0h.row(4), Some(empty));
        assert_eq!(v0h.row(5), None);
        let owned_0h = v0h.to_owned_image();
        assert!(owned_0h.is_empty());
        assert_eq!(owned_0h.stride(), 0);
        assert_eq!(owned_0h.data(), empty);

        let vw0 = ImageView::from_tight(empty, 4, 0, ImageFormat::Bgr24).unwrap();
        assert!(vw0.is_empty());
        assert!(vw0.is_tight());
        assert_eq!(vw0.stride, 12);
        assert_eq!(vw0.row(0), None);
        let owned_w0 = vw0.to_owned_image();
        assert!(owned_w0.is_empty());
        assert_eq!(owned_w0.stride(), 12);
        assert_eq!(owned_w0.data(), empty);

        // Empty subview on boundary succeeds.
        let sub_empty = vw0.subview(PixelRect::new(4, 0, 0, 0)).unwrap();
        assert!(sub_empty.is_empty());
        assert_eq!(sub_empty.data, empty);

        // Zero-width/height OwnedImage::new_zeroed allocates nothing.
        let z = OwnedImage::new_zeroed(4, 0, ImageFormat::Gray8).unwrap();
        assert!(z.is_empty());
        assert_eq!(z.stride(), 4);
        assert!(z.data().is_empty());
    }

    #[test]
    fn owned_image_constructors_and_zeroed() {
        let mut z = OwnedImage::new_zeroed(3, 2, ImageFormat::Bgr24).unwrap();
        assert_eq!(z.data().len(), 18);
        assert!(z.data().iter().all(|&b| b == 0));
        z.data_mut()[0] = 7;
        assert_eq!(z.as_view().row(0).unwrap()[0], 7);

        let padded = OwnedImage::try_new(vec![1u8; 10], 2, 2, 6, ImageFormat::Gray8).unwrap();
        assert!(!padded.is_tight());
        assert_eq!(padded.stride(), 6);
        assert_eq!(padded.row_bytes(), 2);
        assert_eq!(padded.as_view().to_owned_image().data(), &[1, 1, 1, 1]);

        let tight = OwnedImage::from_tight(vec![2u8; 6], 2, 3, ImageFormat::Gray8).unwrap();
        assert!(tight.is_tight());
        assert_eq!(tight.into_raw(), vec![2u8; 6]);
    }

    #[test]
    fn pixel_rect_helpers_and_error_display() {
        let outer = PixelRect::new(10, 20, 100, 80);
        assert!(!outer.is_empty());
        assert_eq!(outer.area(), 8000);
        assert_eq!(outer.center(), (60, 60));
        assert!(outer.contains(PixelRect::new(10, 20, 100, 80)));
        assert!(!outer.contains(PixelRect::new(10, 20, 0, 10)));
        assert_eq!(
            PixelRect::new(90, 70, 50, 50).clamp_to(100, 100),
            Some(PixelRect::new(90, 70, 10, 30))
        );
        assert_eq!(PixelRect::new(100, 0, 10, 10).clamp_to(100, 100), None);

        let err = ImageError::StrideTooSmall {
            stride: 4,
            min_row_bytes: 8,
        };
        assert!(!err.to_string().is_empty());
        let _: &dyn Error = &err;
    }
}
