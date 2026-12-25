use std::ptr::{copy_nonoverlapping, null_mut};

use windows::Win32::Foundation::{GetLastError, HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindow};

use crate::{CaptureError, FrameView, PixelFormat, RoiPatch, RoiRect};
use crate::pool::{FrameBufferPool, PooledBuffer};

pub struct BitBltCapturer {
    hwnd: HWND,
    width: i32,
    height: i32,
    hdc_src: HDC,
    hdc_dest: HDC,
    hbitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *const u8,
}

// Safety: Owned GDI handles are exclusively accessed through `&mut self`.
unsafe impl Send for BitBltCapturer {}

impl BitBltCapturer {
    pub fn new(hwnd: isize) -> Result<Self, CaptureError> {
        let hwnd = HWND(hwnd as *mut _);
        if unsafe { !IsWindow(Some(hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let (width, height) = client_size(hwnd)?;
        Self::create_session(hwnd, width, height)
    }

    fn create_session(hwnd: HWND, width: i32, height: i32) -> Result<Self, CaptureError> {
        let hdc_src = unsafe { GetDC(Some(hwnd)) };
        if hdc_src.is_invalid() {
            return Err(CaptureError::Api("GetDC 失败".to_string()));
        }

        let hdc_dest = unsafe { CreateCompatibleDC(Some(hdc_src)) };
        if hdc_dest.is_invalid() {
            unsafe {
                let _ = ReleaseDC(Some(hwnd), hdc_src);
            }
            return Err(CaptureError::Api("CreateCompatibleDC 失败".to_string()));
        }

        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                // Negative height guarantees top-down BGRA layout.
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: 0,
                biXPelsPerMeter: 0,
                biYPelsPerMeter: 0,
                biClrUsed: 0,
                biClrImportant: 0,
            },
            bmiColors: [Default::default()],
        };

        let mut bits: *mut std::ffi::c_void = null_mut();
        let hbitmap = match unsafe {
            CreateDIBSection(Some(hdc_dest), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        } {
            Ok(bmp) if !bmp.is_invalid() && !bits.is_null() => bmp,
            Ok(_) => {
                let err = unsafe { GetLastError() };
                unsafe {
                    let _ = DeleteDC(hdc_dest);
                    let _ = ReleaseDC(Some(hwnd), hdc_src);
                }
                return Err(CaptureError::Api(format!(
                    "CreateDIBSection 返回无效句柄或空指针 (last_error={err:?}, {width}x{height})"
                )));
            }
            Err(e) => {
                unsafe {
                    let _ = DeleteDC(hdc_dest);
                    let _ = ReleaseDC(Some(hwnd), hdc_src);
                }
                return Err(CaptureError::Api(format!(
                    "CreateDIBSection 失败 ({width}x{height}): {e}"
                )));
            }
        };

        let old_obj = unsafe { SelectObject(hdc_dest, hbitmap.into()) };

        Ok(Self {
            hwnd,
            width,
            height,
            hdc_src,
            hdc_dest,
            hbitmap,
            old_obj,
            bits_ptr: bits as *const u8,
        })
    }

    pub fn capture(
        &mut self,
        pool: &FrameBufferPool,
    ) -> Result<(u32, u32, PooledBuffer), CaptureError> {
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let (cur_w, cur_h) = client_size(self.hwnd)?;
        if cur_w != self.width || cur_h != self.height {
            let new_sess = Self::create_session(self.hwnd, cur_w, cur_h)?;
            *self = new_sess;
        }

        unsafe {
            // Omit CAPTUREBLT to avoid capturing layered overlays (e.g. BetterGI MaskOverlay).
            BitBlt(
                self.hdc_dest,
                0,
                0,
                self.width,
                self.height,
                Some(self.hdc_src),
                0,
                0,
                SRCCOPY,
            )
            .map_err(|e| CaptureError::Api(format!("BitBlt 失败: {e}")))?;
        }

        let byte_len = (self.width as usize) * (self.height as usize) * 4;
        // Skip zero-filling ~8MB before overwriting every pixel.
        let src = unsafe { std::slice::from_raw_parts(self.bits_ptr, byte_len) };
        let out = pool.checkout_copy(src);

        Ok((self.width as u32, self.height as u32, out))
    }

    /// Captures a client sub-rectangle directly via GDI `BitBlt` instead of copying the full screen.
    pub fn capture_roi(
        &mut self,
        pool: &FrameBufferPool,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32, PooledBuffer), CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Api("ROI 宽高不能为 0".into()));
        }
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let (cur_w, cur_h) = client_size(self.hwnd)?;
        if cur_w != self.width || cur_h != self.height {
            let new_sess = Self::create_session(self.hwnd, cur_w, cur_h)?;
            *self = new_sess;
        }

        let fw = self.width as u32;
        let fh = self.height as u32;
        let rx = x.min(fw.saturating_sub(1));
        let ry = y.min(fh.saturating_sub(1));
        let rw = width.min(fw - rx).max(1);
        let rh = height.min(fh - ry).max(1);

        unsafe {
            BitBlt(
                self.hdc_dest,
                0,
                0,
                rw as i32,
                rh as i32,
                Some(self.hdc_src),
                rx as i32,
                ry as i32,
                SRCCOPY,
            )
            .map_err(|e| CaptureError::Api(format!("BitBlt(ROI) 失败: {e}")))?;
        }

        let row_bytes = (rw as usize) * 4;
        let src_stride = (self.width as usize) * 4;
        let total = row_bytes * (rh as usize);
        let mut out = pool.checkout_empty(total);
        let dst = out.as_mut_vec();
        dst.clear();
        dst.reserve(total);
        unsafe {
            let dst_ptr = dst.spare_capacity_mut().as_mut_ptr() as *mut u8;
            for row in 0..(rh as usize) {
                copy_nonoverlapping(
                    self.bits_ptr.add(row * src_stride),
                    dst_ptr.add(row * row_bytes),
                    row_bytes,
                );
            }
            dst.set_len(total);
        }
        Ok((rw, rh, out))
    }

    /// Captures multiple client sub-rectangles via GDI `BitBlt` and packs them into one `FrameView`.
    pub fn capture_rois(
        &mut self,
        pool: &FrameBufferPool,
        rois: &[RoiRect],
    ) -> Result<FrameView, CaptureError> {
        if rois.is_empty() {
            let (w, h, data) = self.capture(pool)?;
            return Ok(FrameView::from_full_frame(
                0,
                0,
                w,
                h,
                PixelFormat::Bgra32,
                data,
            ));
        }
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let (cur_w, cur_h) = client_size(self.hwnd)?;
        if cur_w != self.width || cur_h != self.height {
            let new_sess = Self::create_session(self.hwnd, cur_w, cur_h)?;
            *self = new_sess;
        }

        let fw = self.width as u32;
        let fh = self.height as u32;
        let normalized =
            crate::frame_view::normalize_rois(rois, fw, fh, crate::gpu_bgr::MAX_MULTI_ROI);
        if normalized.is_empty() {
            return Err(CaptureError::Api("所有 ROI 均超出窗口范围或为空".into()));
        }
        if crate::frame_view::rois_exceed_full_frame_threshold(&normalized, fw, fh) {
            let (w, h, data) = self.capture(pool)?;
            return Ok(FrameView::from_full_frame(
                0,
                0,
                w,
                h,
                PixelFormat::Bgra32,
                data,
            ));
        }
        let mut patches = Vec::with_capacity(normalized.len());
        let mut total_bytes = 0usize;
        for clamped in normalized {
            let stride = (clamped.width as usize) * 4;
            patches.push(RoiPatch {
                rect: clamped,
                offset: total_bytes,
                stride,
            });
            total_bytes = total_bytes
                .checked_add(stride.saturating_mul(clamped.height as usize))
                .ok_or_else(|| CaptureError::Api("Multi-ROI 缓冲区大小溢出".into()))?;
        }

        let src_stride = (self.width as usize) * 4;
        let mut out = pool.checkout_empty(total_bytes);
        let dst = out.as_mut_vec();
        dst.clear();
        dst.reserve(total_bytes);
        let dst_base = dst.spare_capacity_mut().as_mut_ptr() as *mut u8;

        for patch in &patches {
            let r = patch.rect;
            unsafe {
                BitBlt(
                    self.hdc_dest,
                    0,
                    0,
                    r.width as i32,
                    r.height as i32,
                    Some(self.hdc_src),
                    r.x as i32,
                    r.y as i32,
                    SRCCOPY,
                )
                .map_err(|e| CaptureError::Api(format!("BitBlt(Multi-ROI) 失败: {e}")))?;
                let patch_dst = dst_base.add(patch.offset);
                for row in 0..(r.height as usize) {
                    copy_nonoverlapping(
                        self.bits_ptr.add(row * src_stride),
                        patch_dst.add(row * patch.stride),
                        patch.stride,
                    );
                }
            }
        }
        unsafe {
            dst.set_len(total_bytes);
        }

        Ok(FrameView::from_patches(
            0,
            0,
            fw,
            fh,
            PixelFormat::Bgra32,
            patches,
            out,
        ))
    }
}

impl Drop for BitBltCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() {
                let _ = SelectObject(self.hdc_dest, self.old_obj);
            }
            if !self.hbitmap.is_invalid() {
                let _ = DeleteObject(self.hbitmap.into());
            }
            if !self.hdc_dest.is_invalid() {
                let _ = DeleteDC(self.hdc_dest);
            }
            if !self.hdc_src.is_invalid() {
                let _ = ReleaseDC(Some(self.hwnd), self.hdc_src);
            }
        }
    }
}

fn client_size(hwnd: HWND) -> Result<(i32, i32), CaptureError> {
    let mut rect = RECT::default();
    unsafe { GetClientRect(hwnd, &mut rect) }
        .map_err(|e| CaptureError::Api(format!("GetClientRect 失败: {e}")))?;
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w <= 0 || h <= 0 {
        return Err(CaptureError::WindowMinimized);
    }
    Ok((w, h))
}
