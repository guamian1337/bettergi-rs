//! `MaskOverlay` —— 透明置顶点击穿透 Win32 窗口 + 纯 Rust 软件矢量渲染（`tiny-skia` + `ab_glyph`）。
//!
//! `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, `WS_POPUP`,
//! `WM_NCHITTEST=>HTTRANSPARENT`, `WM_MOUSEACTIVATE=>MA_NOACTIVATE`, `WM_ERASEBKGND=>1`, `WM_PAINT` 不走 GDI,
//! `DWMWA_WINDOW_CORNER_PREFERENCE`, `WM_DPICHANGED`, `Per-Monitor V2`,
//! `SetWindowPos(HWND_TOPMOST, game RECT, SWP_NOACTIVATE...)`, `IMaskWindowHost`-like.
//!
//! - 渲染后端：`bgi_mask::software::SoftwareMaskRenderer` → premultiplied BGRA8 →
//!   `CreateDIBSection` + `UpdateLayeredWindow(ULW_ALPHA, BLENDFUNCTION{AC_SRC_OVER, AC_SRC_ALPHA})`。
//! - 零 GPU / wgpu 依赖，无跨进程 D3D/DXGI 抢占与驱动 readback 开销。
//! - `version gating`: `MaskDrawingBoard.version`, `render_if_needed`, `waker→WM_MASK_REPAINT`。

#![allow(unsafe_op_in_unsafe_fn)]

use std::sync::Arc;

use bgi_mask::software::{ReusablePixmap, SoftwareMaskRenderer};
use bgi_mask::{GameWindowState, MaskDrawingBoard, MaskWindowState, PxSize, RectPxI32};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP,
    HDC, HGDIOBJ, ReleaseDC, SelectObject, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

pub const WM_MASK_REPAINT: u32 = WM_APP + 0x4D1; // 'M' + 1
const MASK_SYNC_TIMER_ID: usize = 1;

static CLASS_REGISTERED: std::sync::Once = std::sync::Once::new();

/// `MaskOverlayMode`. 纯软件 `UpdateLayeredWindow` 模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskOverlayMode {
    UpdateLayeredWindow,
}

struct CachedDib {
    w: u32,
    h: u32,
    hdc_mem: HDC,
    hbmp: HBITMAP,
    old_obj: HGDIOBJ,
    bits: *mut u8,
}

impl CachedDib {
    unsafe fn ensure(&mut self, hdc_screen: HDC, w: u32, h: u32) -> bool {
        if self.w == w && self.h == h && !self.hbmp.is_invalid() && !self.bits.is_null() {
            return true;
        }
        self.release();
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        if hdc_mem.is_invalid() {
            return false;
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: w * h * 4,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp: HBITMAP =
            CreateDIBSection(Some(hdc_mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .unwrap_or_default();
        if hbmp.is_invalid() || bits.is_null() {
            if !hbmp.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(hbmp.0));
            }
            let _ = DeleteDC(hdc_mem);
            return false;
        }
        let old_obj = SelectObject(hdc_mem, HGDIOBJ(hbmp.0));
        self.w = w;
        self.h = h;
        self.hdc_mem = hdc_mem;
        self.hbmp = hbmp;
        self.old_obj = old_obj;
        self.bits = bits as *mut u8;
        true
    }

    unsafe fn release(&mut self) {
        if !self.hdc_mem.is_invalid() && !self.hbmp.is_invalid() {
            let _ = SelectObject(self.hdc_mem, self.old_obj);
        }
        if !self.hbmp.is_invalid() {
            let _ = DeleteObject(HGDIOBJ(self.hbmp.0));
            self.hbmp = HBITMAP::default();
        }
        if !self.hdc_mem.is_invalid() {
            let _ = DeleteDC(self.hdc_mem);
            self.hdc_mem = HDC::default();
        }
        self.old_obj = HGDIOBJ::default();
        self.bits = std::ptr::null_mut();
        self.w = 0;
        self.h = 0;
    }
}

impl Default for CachedDib {
    fn default() -> Self {
        Self {
            w: 0,
            h: 0,
            hdc_mem: HDC::default(),
            hbmp: HBITMAP::default(),
            old_obj: HGDIOBJ::default(),
            bits: std::ptr::null_mut(),
        }
    }
}

impl Drop for CachedDib {
    fn drop(&mut self) {
        unsafe {
            self.release();
        }
    }
}

/// `MaskOverlay`. `IMaskWindowHost` + `SoftwareMaskRenderer`。
pub struct MaskOverlay {
    hwnd: HWND,
    renderer: SoftwareMaskRenderer,
    pixmap_cache: ReusablePixmap,
    dib_cache: CachedDib,
    board: Arc<MaskDrawingBoard>,
    last_version: Option<u64>,
    last_rendered_empty: bool,
    width_px: u32,
    height_px: u32,
    dpi_scale: f32,
    visible: bool,
    was_game_active: bool,
    game_bounds: Option<RectPxI32>,
    ppp_override: Option<f32>,
}

impl MaskOverlay {
    /// 创建透明遮罩窗口（软件 `UpdateLayeredWindow` 模式）。
    pub fn create_with_fallback(
        board: Arc<MaskDrawingBoard>,
        owner: Option<HWND>,
    ) -> Result<Self, String> {
        Self::create(board, MaskOverlayMode::UpdateLayeredWindow, owner)
    }

    /// 创建透明遮罩窗口（不显示）。`board` 与业务共享。
    pub fn create(
        board: Arc<MaskDrawingBoard>,
        _mode: MaskOverlayMode,
        owner: Option<HWND>,
    ) -> Result<Self, String> {
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .map_err(|e| e.to_string())?
            .into();
        let class_name = w!("BetterGI_RS_MaskWindow");

        CLASS_REGISTERED.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(mask_wnd_proc),
                hInstance: hinstance,
                hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
                lpszClassName: class_name,
                ..Default::default()
            };
            unsafe {
                let _ = RegisterClassW(&wc);
            }
        });

        let ex = WS_EX_LAYERED
            | WS_EX_TRANSPARENT
            | WS_EX_NOACTIVATE
            | WS_EX_TOOLWINDOW
            | WS_EX_TOPMOST;
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class_name,
                w!("BetterGI-RS Mask"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                owner,
                None,
                Some(hinstance),
                None,
            )
        }
        .map_err(|e| format!("创建遮罩窗口失败: {e}"))?;

        unsafe {
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                size_of_val(&pref) as u32,
            );
        }

        let renderer = SoftwareMaskRenderer::new();
        tracing::info!("遮罩 Software(tiny-skia) + UpdateLayeredWindow 模式就绪");

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi_scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };

        let overlay = Self {
            hwnd,
            renderer,
            pixmap_cache: ReusablePixmap::new(),
            dib_cache: CachedDib::default(),
            board,
            last_version: None,
            last_rendered_empty: false,
            width_px: 1,
            height_px: 1,
            dpi_scale,
            visible: false,
            was_game_active: false,
            game_bounds: None,
            ppp_override: None,
        };

        // waker → `WM_MASK_REPAINT`
        let hwnd_raw = hwnd.0 as isize;
        overlay.board.set_waker(Some(Arc::new(move || unsafe {
            let _ = PostMessageW(
                Some(HWND(hwnd_raw as *mut _)),
                WM_MASK_REPAINT,
                WPARAM(0),
                LPARAM(0),
            );
        })));

        unsafe {
            let _ = SetTimer(Some(hwnd), MASK_SYNC_TIMER_ID, 100, None);
        }

        Ok(overlay)
    }

    pub fn board(&self) -> &Arc<MaskDrawingBoard> {
        &self.board
    }
    pub fn size_px(&self) -> (u32, u32) {
        (self.width_px, self.height_px)
    }

    fn ppp(&self) -> f32 {
        self.ppp_override.unwrap_or(self.dpi_scale).max(0.0001)
    }

    fn refresh_dpi(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi > 0 {
            self.dpi_scale = dpi as f32 / 96.0;
        }
    }

    /// 响应 `WM_DPICHANGED` / `WM_DISPLAYCHANGE`：若 DPI 变化则标记需要重新渲染。
    pub fn refresh_dpi_if_changed(&mut self) {
        let old_dpi = self.dpi_scale;
        self.refresh_dpi();
        if (old_dpi - self.dpi_scale).abs() > f32::EPSILON {
            self.last_version = None;
            self.last_rendered_empty = false;
        }
    }

    fn resolve_render_params(&self, snap: &bgi_mask::MaskSnapshot) -> (bgi_mask::MaskMetrics, PxSize) {
        let w = self.width_px.max(1);
        let h = self.height_px.max(1);
        let ppp = self.ppp();
        let mut metrics = snap.metrics;
        metrics.pixels_per_point = ppp;
        if snap.metrics == bgi_mask::MaskMetrics::default() {
            metrics.pixel_to_unit_x = 1.0 / ppp;
            metrics.pixel_to_unit_y = 1.0 / ppp;
        }
        (metrics, PxSize::new(w, h))
    }

    /// **version gating** + render。业务已 `set` → `waker` → `WM_MASK_REPAINT`。
    pub fn render_if_needed(&mut self) {
        if !self.visible {
            return;
        }
        let current_version = self.board.version();
        if self.last_version == Some(current_version) {
            return;
        }
        let snap = self.board.snapshot();
        if self.last_version == Some(snap.version) {
            return;
        }
        let has_visible = bgi_mask::software::has_visible_shapes(&snap);
        if !has_visible && self.last_rendered_empty && self.last_version.is_some() {
            self.last_version = Some(snap.version);
            return;
        }
        if self.render_update_layered_window(&snap) {
            self.last_version = Some(snap.version);
            self.last_rendered_empty = !has_visible;
        }
    }

    fn sync_size_and_pos(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.width_px = w;
        self.height_px = h;
    }

    fn render_update_layered_window(&mut self, snap: &bgi_mask::MaskSnapshot) -> bool {
        let (metrics, size) = self.resolve_render_params(snap);
        let w = size.w.max(1);
        let h = size.h.max(1);
        unsafe {
            let hdc_screen = GetDC(None);
            let ok = if self.dib_cache.ensure(hdc_screen, w, h) {
                let len = (w as usize) * (h as usize) * 4;
                let dst = std::slice::from_raw_parts_mut(self.dib_cache.bits, len);
                match self.renderer.render_premultiplied_bgra_with_metrics(
                    snap,
                    metrics,
                    size,
                    &mut self.pixmap_cache,
                    dst,
                ) {
                    Ok(()) => {
                        let win_size = windows::Win32::Foundation::SIZE {
                            cx: w as i32,
                            cy: h as i32,
                        };
                        let pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
                        let blend = BLENDFUNCTION {
                            BlendOp: AC_SRC_OVER as u8,
                            BlendFlags: 0,
                            SourceConstantAlpha: 255,
                            AlphaFormat: AC_SRC_ALPHA as u8,
                        };
                        let pos = self
                            .game_bounds
                            .map(|b| windows::Win32::Foundation::POINT { x: b.x, y: b.y })
                            .unwrap_or(pt);
                        let _ = UpdateLayeredWindow(
                            self.hwnd,
                            Some(hdc_screen),
                            Some(&pos),
                            Some(&win_size),
                            Some(self.dib_cache.hdc_mem),
                            Some(&pt),
                            COLORREF(0),
                            Some(&blend),
                            ULW_ALPHA,
                        );
                        true
                    }
                    Err(e) => {
                        tracing::warn!("遮罩软件渲染失败: {e}");
                        false
                    }
                }
            } else {
                false
            };
            let _ = ReleaseDC(None, hdc_screen);
            ok
        }
    }

    /// `IMaskWindowHost::attach`.
    pub fn attach(&mut self, game_hwnd: i64) {
        let _ = unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            )
        };
        let _ = game_hwnd;
    }
    pub fn detach(&mut self) {
        self.visible = false;
        self.was_game_active = false;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
    pub fn close(self) {
        self.board.set_waker(None);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), MASK_SYNC_TIMER_ID);
            let _ = DestroyWindow(self.hwnd);
        }
    }

    pub fn show(&mut self) {
        self.visible = true;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOWNA);
        }
        self.last_version = None;
        self.last_rendered_empty = false;
    }
    pub fn hide(&mut self) {
        self.visible = false;
        self.was_game_active = false;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    /// `IMaskWindowHost::report_game_window`. 每帧可调、去重、立即返回。
    pub fn report_game_window(&mut self, st: GameWindowState) {
        self.report_game_window_inner(st, true);
    }

    fn report_game_window_inner(&mut self, st: GameWindowState, render_on_show: bool) {
        if st.is_minimized || !st.is_capturing || !st.has_bounds {
            if self.visible && (st.is_minimized || !st.is_capturing) {
                self.hide();
            }
            if !st.has_bounds || st.is_minimized || !st.is_capturing {
                return;
            }
        }
        if st.has_bounds {
            let b = st.bounds;
            if self.game_bounds != Some(b) {
                let old_w = self.width_px;
                let old_h = self.height_px;
                let old_dpi = self.dpi_scale;
                self.game_bounds = Some(b);
                let (w, h) = (b.w.max(1) as u32, b.h.max(1) as u32);
                unsafe {
                    let _ = SetWindowPos(
                        self.hwnd,
                        Some(HWND_TOPMOST),
                        b.x,
                        b.y,
                        b.w.max(1),
                        b.h.max(1),
                        SWP_NOACTIVATE,
                    );
                }
                self.refresh_dpi();
                self.sync_size_and_pos(w, h);
                // 仅在尺寸或 DPI 发生变化时失效重绘；纯位置平移已由 SetWindowPos 更新分层窗口位置
                if old_w != w || old_h != h || (old_dpi - self.dpi_scale).abs() > f32::EPSILON {
                    self.last_version = None;
                    self.last_rendered_empty = false;
                }
            }
        }
        if !self.visible && !st.is_minimized && st.is_capturing {
            self.show();
            if render_on_show {
                self.render_if_needed();
            }
        } else if self.visible
            && !st.is_minimized
            && st.is_capturing
            && st.is_active
            && !self.was_game_active
        {
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        self.was_game_active = st.is_active;
    }

    /// 根据当前目标游戏窗口与捕获状态同步遮罩位置与显隐（调用方随后统一执行 `render_if_needed`）。
    pub fn sync_with_game_window(&mut self, game_hwnd: Option<isize>, is_capturing: bool) {
        let Some(raw_hwnd) = game_hwnd.filter(|_| is_capturing) else {
            self.report_game_window_inner(
                GameWindowState {
                    is_capturing: false,
                    ..Default::default()
                },
                false,
            );
            return;
        };

        let hwnd = HWND(raw_hwnd as *mut _);
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            self.report_game_window_inner(
                GameWindowState {
                    is_capturing: false,
                    ..Default::default()
                },
                false,
            );
            return;
        }

        if unsafe { IsIconic(hwnd).as_bool() } {
            self.report_game_window_inner(
                GameWindowState {
                    is_capturing: true,
                    is_minimized: true,
                    ..Default::default()
                },
                false,
            );
            return;
        }

        let mut rect = RECT::default();
        let client_ok = unsafe { GetClientRect(hwnd, &mut rect) }.is_ok();
        let mut top_left = POINT {
            x: rect.left,
            y: rect.top,
        };
        let screen_ok = client_ok && unsafe { ClientToScreen(hwnd, &mut top_left) }.as_bool();
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        let has_bounds = screen_ok && w > 0 && h > 0;
        let bounds = if has_bounds {
            RectPxI32 {
                x: top_left.x,
                y: top_left.y,
                w,
                h,
            }
        } else {
            RectPxI32::default()
        };

        let is_active = unsafe { GetForegroundWindow() } == hwnd;
        self.report_game_window_inner(
            GameWindowState {
                is_capturing: true,
                is_active,
                is_minimized: false,
                is_foreground_owned_by_bettergi_or_game: is_active,
                bounds,
                has_bounds,
            },
            false,
        );
    }

    pub fn state(&self) -> MaskWindowState {
        let mut rect = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rect);
        }
        let dpi = self.dpi_scale;
        MaskWindowState {
            is_visible: self.visible,
            bounds_dip: bgi_mask::RectPx::new(
                rect.left as f32 / dpi,
                rect.top as f32 / dpi,
                (rect.right - rect.left) as f32 / dpi,
                (rect.bottom - rect.top) as f32 / dpi,
            ),
        }
    }
}

impl bgi_mask::MaskWindowHost for MaskOverlay {
    fn attach(&mut self, game_hwnd: i64) {
        MaskOverlay::attach(self, game_hwnd)
    }
    fn detach(&mut self) {
        MaskOverlay::detach(self)
    }
    fn close(&mut self) {
        self.board.set_waker(None);
        unsafe {
            let _ = KillTimer(Some(self.hwnd), MASK_SYNC_TIMER_ID);
            let _ = DestroyWindow(self.hwnd);
        }
    }
    fn report_game_window(&mut self, state: GameWindowState) {
        MaskOverlay::report_game_window(self, state)
    }
    fn state(&self) -> MaskWindowState {
        MaskOverlay::state(self)
    }
}

/// `WndProc`. `HTTRANSPARENT`, `MA_NOACTIVATE`, `WM_ERASEBKGND=1`, `WM_PAINT` no GDI, `WM_DPICHANGED`, `WM_MASK_REPAINT`.
unsafe extern "system" fn mask_wnd_proc(
    hwnd: HWND,
    msg: u32,
    _wparam: WPARAM,
    _lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let _ = ValidateRect(Some(hwnd), None);
            LRESULT(0)
        }
        WM_DPICHANGED => LRESULT(0),
        WM_DESTROY => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, _wparam, _lparam),
    }
}
