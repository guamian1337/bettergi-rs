use std::time::Instant;

use crate::{PixelFormat, PooledBuffer};

/// Axis-aligned rectangle in full client frame pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoiRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl RoiRect {
    /// Returns `true` if `other` is non-empty and lies entirely within `self`.
    pub fn contains(&self, other: RoiRect) -> bool {
        if self.width == 0 || self.height == 0 || other.width == 0 || other.height == 0 {
            return false;
        }
        let self_r = (self.x as u64) + (self.width as u64);
        let self_b = (self.y as u64) + (self.height as u64);
        let other_r = (other.x as u64) + (other.width as u64);
        let other_b = (other.y as u64) + (other.height as u64);
        other.x >= self.x && other.y >= self.y && other_r <= self_r && other_b <= self_b
    }

    /// Clamps `self` to `[0, full_w) x [0, full_h)`. Returns `None` if empty or completely outside.
    pub fn clamp_to(&self, full_w: u32, full_h: u32) -> Option<RoiRect> {
        if full_w == 0 || full_h == 0 || self.width == 0 || self.height == 0 {
            return None;
        }
        if self.x >= full_w || self.y >= full_h {
            return None;
        }
        let width = self.width.min(full_w - self.x);
        let height = self.height.min(full_h - self.y);
        if width == 0 || height == 0 {
            return None;
        }
        Some(RoiRect {
            x: self.x,
            y: self.y,
            width,
            height,
        })
    }

    pub fn pixel_count(&self) -> u64 {
        (self.width as u64) * (self.height as u64)
    }
}

/// Describes one contiguous patch inside a `FrameView`'s backing `PooledBuffer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoiPatch {
    pub rect: RoiRect,
    pub offset: usize,
    pub stride: usize,
}

/// Zero-copy logical canvas backed by either a single full frame or packed Multi-ROI patches.
pub struct FrameView {
    pub seq: u64,
    pub frame_ts: i64,
    pub captured_at: Instant,
    pub full_width: u32,
    pub full_height: u32,
    pub format: PixelFormat,
    patches: Vec<RoiPatch>,
    data: PooledBuffer,
}

impl FrameView {
    pub fn from_full_frame(
        seq: u64,
        frame_ts: i64,
        width: u32,
        height: u32,
        format: PixelFormat,
        data: PooledBuffer,
    ) -> Self {
        Self::from_full_frame_at(seq, frame_ts, Instant::now(), width, height, format, data)
    }

    pub fn from_full_frame_at(
        seq: u64,
        frame_ts: i64,
        captured_at: Instant,
        width: u32,
        height: u32,
        format: PixelFormat,
        data: PooledBuffer,
    ) -> Self {
        let bpp = bytes_per_pixel(format);
        let stride = (width as usize).saturating_mul(bpp);
        let patches = if width > 0 && height > 0 {
            vec![RoiPatch {
                rect: RoiRect {
                    x: 0,
                    y: 0,
                    width,
                    height,
                },
                offset: 0,
                stride,
            }]
        } else {
            Vec::new()
        };
        Self {
            seq,
            frame_ts,
            captured_at,
            full_width: width,
            full_height: height,
            format,
            patches,
            data,
        }
    }

    pub fn from_patches(
        seq: u64,
        frame_ts: i64,
        full_width: u32,
        full_height: u32,
        format: PixelFormat,
        patches: Vec<RoiPatch>,
        data: PooledBuffer,
    ) -> Self {
        Self::from_patches_at(
            seq,
            frame_ts,
            Instant::now(),
            full_width,
            full_height,
            format,
            patches,
            data,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn from_patches_at(
        seq: u64,
        frame_ts: i64,
        captured_at: Instant,
        full_width: u32,
        full_height: u32,
        format: PixelFormat,
        patches: Vec<RoiPatch>,
        data: PooledBuffer,
    ) -> Self {
        Self {
            seq,
            frame_ts,
            captured_at,
            full_width,
            full_height,
            format,
            patches,
            data,
        }
    }

    pub fn patches(&self) -> &[RoiPatch] {
        &self.patches
    }

    pub fn is_full_frame(&self) -> bool {
        if self.patches.len() != 1 {
            return false;
        }
        let p = &self.patches[0];
        p.offset == 0
            && p.rect
                == RoiRect {
                    x: 0,
                    y: 0,
                    width: self.full_width,
                    height: self.full_height,
                }
    }

    pub fn covers(&self, rect: RoiRect) -> bool {
        self.patches.iter().any(|p| p.rect.contains(rect))
    }

    /// Returns the patch containing `rect` and the backing slice starting at `patch.offset`.
    pub fn patch_for(&self, rect: RoiRect) -> Option<(&RoiPatch, &[u8])> {
        let buf = self.data.as_slice();
        let bpp = bytes_per_pixel(self.format);
        for patch in &self.patches {
            if !patch.rect.contains(rect) {
                continue;
            }
            let Some(min_row_bytes) = (patch.rect.width as usize).checked_mul(bpp) else {
                continue;
            };
            if patch.stride < min_row_bytes {
                continue;
            }
            let Some(last_row_idx) = (patch.rect.height as usize).checked_sub(1) else {
                continue;
            };
            let Some(last_row_off) = last_row_idx.checked_mul(patch.stride) else {
                continue;
            };
            let Some(required) = last_row_off.checked_add(min_row_bytes) else {
                continue;
            };
            let Some(end) = patch.offset.checked_add(required) else {
                continue;
            };
            if end > buf.len() {
                continue;
            }
            return Some((patch, &buf[patch.offset..]));
        }
        None
    }

    /// Returns `(slice_at_rect_top_left, row_stride_bytes)` for a sub-rectangle covered by a patch.
    pub fn subrect_view(&self, rect: RoiRect) -> Option<(&[u8], usize)> {
        let (patch, patch_slice) = self.patch_for(rect)?;
        let bpp = bytes_per_pixel(self.format);
        let dx = (rect.x - patch.rect.x) as usize;
        let dy = (rect.y - patch.rect.y) as usize;
        let start = dy
            .checked_mul(patch.stride)?
            .checked_add(dx.checked_mul(bpp)?)?;
        let rect_row_bytes = (rect.width as usize).checked_mul(bpp)?;
        let last_row_off = (rect.height as usize)
            .checked_sub(1)?
            .checked_mul(patch.stride)?;
        let required = last_row_off.checked_add(rect_row_bytes)?;
        let end = start.checked_add(required)?;
        if end > patch_slice.len() {
            return None;
        }
        Some((&patch_slice[start..], patch.stride))
    }

    pub fn as_full_slice(&self) -> Option<&[u8]> {
        if !self.is_full_frame() {
            return None;
        }
        let bpp = bytes_per_pixel(self.format);
        let expected_stride = (self.full_width as usize).checked_mul(bpp)?;
        if self.patches[0].stride != expected_stride {
            return None;
        }
        let expected_len = expected_stride.checked_mul(self.full_height as usize)?;
        let buf = self.data.as_slice();
        if buf.len() < expected_len {
            return None;
        }
        Some(&buf[..expected_len])
    }

    pub fn data_len(&self) -> usize {
        self.data.len()
    }
}

fn bytes_per_pixel(format: PixelFormat) -> usize {
    match format {
        PixelFormat::Bgra32 => 4,
        PixelFormat::Bgr24 => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FrameBufferPool;

    #[test]
    fn roi_rect_contains_clamp_and_pixels() {
        let outer = RoiRect {
            x: 10,
            y: 20,
            width: 100,
            height: 80,
        };
        assert_eq!(outer.pixel_count(), 8000);
        assert!(outer.contains(RoiRect {
            x: 10,
            y: 20,
            width: 100,
            height: 80,
        }));
        assert!(outer.contains(RoiRect {
            x: 20,
            y: 30,
            width: 50,
            height: 40,
        }));
        assert!(!outer.contains(RoiRect {
            x: 9,
            y: 20,
            width: 10,
            height: 10,
        }));
        assert!(!outer.contains(RoiRect {
            x: 20,
            y: 30,
            width: 100,
            height: 10,
        }));
        assert!(!outer.contains(RoiRect {
            x: 20,
            y: 30,
            width: 0,
            height: 10,
        }));

        assert_eq!(
            RoiRect {
                x: 90,
                y: 70,
                width: 50,
                height: 50,
            }
            .clamp_to(100, 100),
            Some(RoiRect {
                x: 90,
                y: 70,
                width: 10,
                height: 30,
            })
        );
        assert_eq!(
            RoiRect {
                x: 100,
                y: 0,
                width: 10,
                height: 10,
            }
            .clamp_to(100, 100),
            None
        );
        assert_eq!(
            RoiRect {
                x: 0,
                y: 0,
                width: 0,
                height: 10,
            }
            .clamp_to(100, 100),
            None
        );
        // Overflow safety
        let huge = RoiRect {
            x: u32::MAX - 2,
            y: 0,
            width: 10,
            height: 10,
        };
        assert!(!huge.contains(RoiRect {
            x: u32::MAX - 1,
            y: 0,
            width: 10,
            height: 10,
        }));
    }

    #[test]
    fn full_frame_view_supports_full_slice_and_subrect() {
        let pool = FrameBufferPool::new(1);
        // 4x3 BGR24 image where each pixel is [x, y, 255]
        let mut raw = Vec::with_capacity(4 * 3 * 3);
        for y in 0u8..3 {
            for x in 0u8..4 {
                raw.extend_from_slice(&[x, y, 255]);
            }
        }
        let buf = pool.checkout_copy(&raw);
        let view = FrameView::from_full_frame(9, 1234, 4, 3, PixelFormat::Bgr24, buf);

        assert!(view.is_full_frame());
        assert_eq!(view.seq, 9);
        assert_eq!(view.frame_ts, 1234);
        assert_eq!(view.data_len(), raw.len());
        assert_eq!(view.as_full_slice(), Some(raw.as_slice()));
        assert!(view.covers(RoiRect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        }));
        assert!(!view.covers(RoiRect {
            x: 3,
            y: 1,
            width: 2,
            height: 2,
        }));

        let (sub, stride) = view
            .subrect_view(RoiRect {
                x: 2,
                y: 1,
                width: 2,
                height: 2,
            })
            .expect("subrect present");
        assert_eq!(stride, 12);
        // Row 0 of subrect is pixel (2,1), row 1 is pixel (2,2).
        assert_eq!(&sub[0..3], &[2, 1, 255]);
        assert_eq!(&sub[3..6], &[3, 1, 255]);
        assert_eq!(&sub[stride..stride + 3], &[2, 2, 255]);
        assert_eq!(&sub[stride + 3..stride + 6], &[3, 2, 255]);
    }

    #[test]
    fn multi_roi_patches_resolve_and_reject_uncovered_rects() {
        let pool = FrameBufferPool::new(1);
        // Patch 0: (10, 10, 2, 2) BGR24 (12 bytes)
        // Patch 1: (50, 40, 2, 1) BGRA-like? Using BGR24 (6 bytes), padded to offset 24
        let mut backing = vec![0u8; 36];
        // Patch 0 pixels
        backing[0..12].copy_from_slice(&[
            1, 0, 0, 2, 0, 0, // y=10
            3, 0, 0, 4, 0, 0, // y=11
        ]);
        // Patch 1 pixels at offset 24
        backing[24..30].copy_from_slice(&[
            9, 8, 7, 6, 5, 4, // y=40
        ]);

        let patches = vec![
            RoiPatch {
                rect: RoiRect {
                    x: 10,
                    y: 10,
                    width: 2,
                    height: 2,
                },
                offset: 0,
                stride: 6,
            },
            RoiPatch {
                rect: RoiRect {
                    x: 50,
                    y: 40,
                    width: 2,
                    height: 1,
                },
                offset: 24,
                stride: 6,
            },
        ];
        let view = FrameView::from_patches(
            5,
            999,
            100,
            100,
            PixelFormat::Bgr24,
            patches,
            pool.checkout_copy(&backing),
        );

        assert!(!view.is_full_frame());
        assert!(view.as_full_slice().is_none());
        assert_eq!(view.patches().len(), 2);

        let (p0, s0) = view
            .patch_for(RoiRect {
                x: 11,
                y: 11,
                width: 1,
                height: 1,
            })
            .expect("patch 0 found");
        assert_eq!(p0.offset, 0);
        assert_eq!(&s0[9..12], &[4, 0, 0]);

        let (sub0, stride0) = view
            .subrect_view(RoiRect {
                x: 11,
                y: 10,
                width: 1,
                height: 2,
            })
            .expect("subrect in patch 0");
        assert_eq!(stride0, 6);
        assert_eq!(&sub0[0..3], &[2, 0, 0]);
        assert_eq!(&sub0[stride0..stride0 + 3], &[4, 0, 0]);

        let (sub1, stride1) = view
            .subrect_view(RoiRect {
                x: 51,
                y: 40,
                width: 1,
                height: 1,
            })
            .expect("subrect in patch 1");
        assert_eq!(stride1, 6);
        assert_eq!(&sub1[0..3], &[6, 5, 4]);

        // Uncovered region
        assert!(!view.covers(RoiRect {
            x: 0,
            y: 0,
            width: 5,
            height: 5,
        }));
        assert!(view
            .patch_for(RoiRect {
                x: 0,
                y: 0,
                width: 5,
                height: 5,
            })
            .is_none());
    }

    #[test]
    fn patch_for_rejects_truncated_backing_buffer() {
        let pool = FrameBufferPool::new(1);
        let patches = vec![RoiPatch {
            rect: RoiRect {
                x: 0,
                y: 0,
                width: 4,
                height: 2,
            },
            offset: 0,
            stride: 16,
        }];
        let view = FrameView::from_patches(
            1,
            0,
            4,
            2,
            PixelFormat::Bgra32,
            patches,
            pool.checkout(16), // needs 32 bytes
        );
        assert!(view
            .patch_for(RoiRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            })
            .is_none());
    }

    #[test]
    fn patch_for_continues_past_invalid_overlapping_patch() {
        let pool = FrameBufferPool::new(1);
        let target = RoiRect {
            x: 0,
            y: 0,
            width: 2,
            height: 2,
        };
        let mut backing = vec![0u8; 16];
        backing[0] = 42;
        let patches = vec![
            // Invalid stride (< 2 * 4 = 8)
            RoiPatch {
                rect: target,
                offset: 0,
                stride: 4,
            },
            // Truncated end (offset + required > 16)
            RoiPatch {
                rect: target,
                offset: 12,
                stride: 8,
            },
            // Valid patch
            RoiPatch {
                rect: target,
                offset: 0,
                stride: 8,
            },
        ];
        let view = FrameView::from_patches(
            2,
            0,
            2,
            2,
            PixelFormat::Bgra32,
            patches,
            pool.checkout_copy(&backing),
        );
        let (patch, slice) = view
            .patch_for(RoiRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            })
            .expect("should skip invalid patches and return valid patch");
        assert_eq!(patch.stride, 8);
        assert_eq!(patch.offset, 0);
        assert_eq!(slice[0], 42);
    }
}
