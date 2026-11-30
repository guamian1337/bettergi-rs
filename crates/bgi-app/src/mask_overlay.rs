//! `MaskOverlay` —— 方案 A：**透明置顶点击穿透 Win32 窗口 + `egui-wgpu`**。
//!
//! `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST`, `WS_POPUP`,
//! `WM_NCHITTEST=>HTTRANSPARENT`, `WM_MOUSEACTIVATE=>MA_NOACTIVATE`, `WM_ERASEBKGND=>1`, `WM_PAINT` 不走 GDI,
//! `DwmExtendFrameIntoClientArea(-1)`, `DWMWA_WINDOW_CORNER_PREFERENCE`, `WM_DPICHANGED`, `Per-Monitor V2`,
//! `SetWindowPos(HWND_TOPMOST, game RECT, SWP_NOACTIVATE...)`, `IMaskWindowHost`-like.
//!
//! - **A1 `MaskOverlayMode::WgpuTransparent`**：`wgpu::Surface` + `CompositeAlphaMode::{PreMultiplied→PostMultiplied→Inherit→Auto}` +
//!   `wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)` + `StoreOp::Store`, `non-srgb`, `PresentMode::AutoVsync`, `desired_maximum_frame_latency=1`.
//! - **A2 `MaskOverlayMode::UpdateLayeredWindow`**：`wgpu` 离屏 `render_offscreen` → **premultiplied BGRA** →
//!   `CreateDIBSection` + `UpdateLayeredWindow(ULW_ALPHA, BLENDFUNCTION{AC_SRC_OVER,AC_SRC_ALPHA})`. fallback。
//! - **离屏**：`render_offscreen`（`bgi-mask`）+ `MaskRenderer::render_offscreen` + `PNG`。
//! - `version gating`: `MaskDrawingBoard.version`, `render_if_needed`, `waker→WM_APP_REPAINT`, `mimalloc` 由 `bgi-app`。

#![allow(unsafe_op_in_unsafe_fn)]

use std::num::NonZeroIsize;
use std::sync::Arc;

use bgi_mask::egui_wgpu::{EguiWgpuMaskRenderer, render_offscreen};
use bgi_mask::{GameWindowState, MaskDrawingBoard, MaskWindowState, PxSize, RectPxI32};

use egui_wgpu::wgpu;
use egui_wgpu::wgpu::rwh::{
    RawDisplayHandle, RawWindowHandle, Win32WindowHandle, WindowsDisplayHandle,
};

use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, ClientToScreen,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP,
    HGDIOBJ, ReleaseDC, SelectObject, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

pub const WM_MASK_REPAINT: u32 = WM_APP + 0x4D1; // 'M' + 1
const MASK_SYNC_TIMER_ID: usize = 1;
const COPY_ALIGN: u32 = 256;

static CLASS_REGISTERED: std::sync::Once = std::sync::Once::new();

/// `MaskOverlayMode`. **A1 优先，A2 fallback**。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskOverlayMode {
    WgpuTransparent,     // A1
    UpdateLayeredWindow, // A2
}

struct OffscreenTarget {
    width: u32,
    height: u32,
    padded_bytes_per_row: u32,
    _texture: wgpu::Texture,
    view: wgpu::TextureView,
    readback_buf: wgpu::Buffer,
    bgra_buf: Vec<u8>,
}

/// `MaskOverlay`. `IMaskWindowHost` + renderer。
pub struct MaskOverlay {
    hwnd: HWND,
    mode: MaskOverlayMode,
    _instance: wgpu::Instance,
    surface: Option<wgpu::Surface<'static>>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface_config: Option<wgpu::SurfaceConfiguration>,
    offscreen: Option<OffscreenTarget>,
    renderer: EguiWgpuMaskRenderer,
    board: Arc<MaskDrawingBoard>,
    last_version: u64,
    width_px: u32,
    height_px: u32,
    dpi_scale: f32,
    visible: bool,
    was_game_active: bool,
    click_through: bool,
    game_bounds: Option<RectPxI32>,
    ppp_override: Option<f32>,
}

impl MaskOverlay {
    /// 先尝试 A1 (`WgpuTransparent`)，失败时自动降级到 A2 (`UpdateLayeredWindow`)。
    pub fn create_with_fallback(
        board: Arc<MaskDrawingBoard>,
        owner: Option<HWND>,
    ) -> Result<Self, String> {
        match Self::create(board.clone(), MaskOverlayMode::WgpuTransparent, owner) {
            Ok(overlay) => Ok(overlay),
            Err(err) => {
                tracing::warn!("A1 透明遮罩初始化失败，降级至 UpdateLayeredWindow: {err}");
                Self::create(board, MaskOverlayMode::UpdateLayeredWindow, owner)
            }
        }
    }

    /// 创建透明遮罩窗口（不显示）。`board` 与业务共享。`mode` A1/A2。
    pub fn create(
        board: Arc<MaskDrawingBoard>,
        mode: MaskOverlayMode,
        owner: Option<HWND>,
    ) -> Result<Self, String> {
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
            .map_err(|e| e.to_string())?
            .into();
        let class_name = w!("BetterGI_RS_MaskWindow");

        CLASS_REGISTERED.call_once(|| {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW | CS_OWNDC,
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

        let ex = match mode {
            MaskOverlayMode::WgpuTransparent => {
                WS_EX_NOREDIRECTIONBITMAP
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
            }
            MaskOverlayMode::UpdateLayeredWindow => {
                WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE
                    | WS_EX_TOOLWINDOW
                    | WS_EX_TOPMOST
            }
        };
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

        let destroy_on_err = |msg: String| -> String {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            msg
        };

        // DWM：DirectComposition + WS_EX_NOREDIRECTIONBITMAP 不调用 DwmExtendFrameIntoClientArea(-1)；禁用圆角裁剪
        unsafe {
            let pref = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &pref as *const _ as *const _,
                size_of_val(&pref) as u32,
            );
        }

        let raw_window = Win32WindowHandle::new(
            NonZeroIsize::new(hwnd.0 as isize).ok_or_else(|| destroy_on_err("HWND 为空".into()))?,
        );
        let make_target = || wgpu::SurfaceTargetUnsafe::RawHandle {
            raw_display_handle: Some(RawDisplayHandle::Windows(WindowsDisplayHandle::new())),
            raw_window_handle: RawWindowHandle::Win32(raw_window),
        };

        let instance_flags = if std::env::var("BGI_WGPU_VALIDATION").is_ok_and(|v| v != "0") {
            wgpu::InstanceFlags::debugging()
        } else if cfg!(debug_assertions) {
            wgpu::InstanceFlags::empty()
        } else {
            wgpu::InstanceFlags::default()
        };

        let (instance, surface, device, queue, surface_config, renderer) = match mode {
            MaskOverlayMode::WgpuTransparent => {
                let mut backend_options = wgpu::BackendOptions::default();
                backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::DX12,
                    flags: instance_flags,
                    backend_options,
                    ..wgpu::InstanceDescriptor::new_without_display_handle()
                });
                let surface = unsafe { instance.create_surface_unsafe(make_target()) }
                    .map_err(|e| destroy_on_err(format!("创建遮罩 Surface 失败: {e}")))?;
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .map_err(|e| destroy_on_err(e.to_string()))?;
                let adapter = rt
                    .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::LowPower,
                        compatible_surface: Some(&surface),
                        force_fallback_adapter: false,
                        ..Default::default()
                    }))
                    .map_err(|e| destroy_on_err(format!("遮罩找不到适配器: {e}")))?;
                let (device, queue) = rt
                    .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                    .map_err(|e| destroy_on_err(format!("遮罩创建 Device 失败: {e}")))?;
                let caps = surface.get_capabilities(&adapter);
                let surface_format = caps
                    .formats
                    .iter()
                    .copied()
                    .find(|f| !f.is_srgb())
                    .ok_or_else(|| destroy_on_err("遮罩 Surface 无可用格式".into()))?;
                // 只接受真正支持透明合成的 alpha_mode，严禁降级成 Opaque（会导致整屏黑底）
                let alpha_mode = caps
                    .alpha_modes
                    .iter()
                    .copied()
                    .find(|m| *m == wgpu::CompositeAlphaMode::PreMultiplied)
                    .or_else(|| {
                        caps.alpha_modes
                            .iter()
                            .copied()
                            .find(|m| *m == wgpu::CompositeAlphaMode::PostMultiplied)
                    })
                    .ok_or_else(|| {
                        destroy_on_err(format!(
                            "遮罩 Surface 不支持透明合成 (alpha_modes={:?})",
                            caps.alpha_modes
                        ))
                    })?;
                tracing::info!(
                    "遮罩 egui-wgpu backend={:?} alpha={:?} format={:?} alpha_modes={:?}",
                    adapter.get_info().backend,
                    alpha_mode,
                    surface_format,
                    caps.alpha_modes
                );
                let config = wgpu::SurfaceConfiguration {
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    format: surface_format,
                    color_space: wgpu::SurfaceColorSpace::Auto,
                    width: 1,
                    height: 1,
                    present_mode: wgpu::PresentMode::AutoVsync,
                    alpha_mode,
                    view_formats: vec![],
                    desired_maximum_frame_latency: 1,
                };
                surface.configure(&device, &config);
                let renderer = EguiWgpuMaskRenderer::new(&device, surface_format);
                (instance, Some(surface), device, queue, Some(config), renderer)
            }
            MaskOverlayMode::UpdateLayeredWindow => {
                // A2：不创建 wgpu surface；复用 device/queue/renderer 离屏渲染 + UpdateLayeredWindow。
                let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                    backends: wgpu::Backends::PRIMARY,
                    flags: instance_flags,
                    ..wgpu::InstanceDescriptor::new_without_display_handle()
                });
                let rt = tokio::runtime::Builder::new_current_thread()
                    .build()
                    .map_err(|e| destroy_on_err(e.to_string()))?;
                let adapter = rt
                    .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                        power_preference: wgpu::PowerPreference::LowPower,
                        compatible_surface: None,
                        force_fallback_adapter: true,
                        ..Default::default()
                    }))
                    .map_err(|e| destroy_on_err(format!("遮罩找不到适配器: {e}")))?;
                let (device, queue) = rt
                    .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
                    .map_err(|e| destroy_on_err(format!("遮罩创建 Device 失败: {e}")))?;
                let renderer = EguiWgpuMaskRenderer::new(&device, wgpu::TextureFormat::Rgba8Unorm);
                tracing::info!(
                    "遮罩 UpdateLayeredWindow 降级模式就绪 backend={:?}",
                    adapter.get_info().backend
                );
                (instance, None, device, queue, None, renderer)
            }
        };

        bgi_ui::BgiAppUi::configure_context(&renderer.ctx);

        let dpi = unsafe { GetDpiForWindow(hwnd) };
        let dpi_scale = if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 };

        let overlay = Self {
            hwnd,
            mode,
            _instance: instance,
            surface,
            device,
            queue,
            surface_config,
            offscreen: None,
            renderer,
            board,
            last_version: u64::MAX,
            width_px: 1,
            height_px: 1,
            dpi_scale,
            visible: false,
            was_game_active: false,
            click_through: true,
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

    pub fn hwnd(&self) -> HWND {
        self.hwnd
    }
    pub fn mode(&self) -> MaskOverlayMode {
        self.mode
    }
    pub fn board(&self) -> &Arc<MaskDrawingBoard> {
        &self.board
    }
    pub fn size_px(&self) -> (u32, u32) {
        (self.width_px, self.height_px)
    }

    /// `set_click_through`. C# `WindowClickThroughBehavior`.
    pub fn set_click_through(&mut self, click_through: bool) {
        self.click_through = click_through;
        unsafe {
            let cur = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE) as u32;
            let new = if click_through {
                cur | WS_EX_TRANSPARENT.0
            } else {
                cur & !WS_EX_TRANSPARENT.0
            };
            let _ = SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, new as isize);
        }
    }

    pub fn set_ppp_override(&mut self, ppp: Option<f32>) {
        self.ppp_override = ppp;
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

    fn prepare_snapshot(&self, snap: &bgi_mask::MaskSnapshot) -> (bgi_mask::MaskSnapshot, [u32; 2], f32) {
        let size = [self.width_px.max(1), self.height_px.max(1)];
        let ppp = self.ppp();
        let mut snap2 = snap.clone();
        snap2.metrics.pixels_per_point = ppp;
        if snap.metrics == bgi_mask::MaskMetrics::default() {
            snap2.metrics.pixel_to_unit_x = 1.0 / ppp;
            snap2.metrics.pixel_to_unit_y = 1.0 / ppp;
        }
        snap2.target = PxSize::new(size[0], size[1]);
        (snap2, size, ppp)
    }

    /// **version gating** + render。业务已 `set` → `waker` → `WM_MASK_REPAINT`。
    pub fn render_if_needed(&mut self) {
        if !self.visible {
            return;
        }
        let snap = self.board.snapshot();
        if snap.version == self.last_version && snap.version != u64::MAX {
            return;
        }
        let presented = match self.mode {
            MaskOverlayMode::WgpuTransparent => self.render_wgpu_transparent(&snap),
            MaskOverlayMode::UpdateLayeredWindow => self.render_update_layered_window(&snap),
        };
        if presented {
            self.last_version = snap.version;
        }
    }

    fn sync_size_and_pos(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.width_px = w;
        self.height_px = h;
        if let (Some(surface), Some(config)) = (self.surface.as_ref(), self.surface_config.as_mut())
        {
            if config.width != w || config.height != h {
                config.width = w;
                config.height = h;
                surface.configure(&self.device, config);
            }
        }
    }

    /// A1。返回是否成功提交渲染帧。
    fn render_wgpu_transparent(&mut self, snap: &bgi_mask::MaskSnapshot) -> bool {
        let (snap2, size, ppp) = self.prepare_snapshot(snap);
        let Some(surface) = self.surface.as_ref() else {
            return false;
        };
        let frame = match surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(f)
            | wgpu::CurrentSurfaceTexture::Suboptimal(f) => f,
            wgpu::CurrentSurfaceTexture::Lost | wgpu::CurrentSurfaceTexture::Outdated => {
                if let Some(cfg) = self.surface_config.as_ref() {
                    surface.configure(&self.device, cfg);
                }
                return false;
            }
            _ => return false,
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        self.renderer.render_to_view(
            &self.device,
            &self.queue,
            &snap2,
            &view,
            size,
            ppp,
            wgpu::Color::TRANSPARENT,
        );
        self.queue.present(frame);
        true
    }

    fn ensure_offscreen_target(&mut self, w: u32, h: u32) -> &mut OffscreenTarget {
        let needs_alloc = self
            .offscreen
            .as_ref()
            .is_none_or(|t| t.width != w || t.height != h);
        if needs_alloc {
            let tex_format = wgpu::TextureFormat::Rgba8Unorm;
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("bgi_mask_a2_offscreen"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: tex_format,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let padded_bytes_per_row = (w * 4).div_ceil(COPY_ALIGN) * COPY_ALIGN;
            let readback_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("bgi_mask_a2_readback"),
                size: (padded_bytes_per_row * h) as u64,
                usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            let bgra_buf = vec![0u8; (w * h * 4) as usize];
            self.offscreen = Some(OffscreenTarget {
                width: w,
                height: h,
                padded_bytes_per_row,
                _texture: texture,
                view,
                readback_buf,
                bgra_buf,
            });
        }
        self.offscreen.as_mut().expect("offscreen allocated")
    }

    /// A2。复用本实例 wgpu 设备离屏渲染 → premultiplied BGRA → `UpdateLayeredWindow`。
    fn render_update_layered_window(&mut self, snap: &bgi_mask::MaskSnapshot) -> bool {
        let (snap2, size, ppp) = self.prepare_snapshot(snap);
        let [w, h] = size;

        // 先确保 offscreen target 存在，并取出渲染所需的 view 与纹理引用
        let _ = self.ensure_offscreen_target(w, h);
        let target = self.offscreen.as_ref().expect("offscreen allocated");

        self.renderer.render_to_view(
            &self.device,
            &self.queue,
            &snap2,
            &target.view,
            size,
            ppp,
            wgpu::Color::TRANSPARENT,
        );

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("bgi_mask_a2_copy"),
            });
        encoder.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target._texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &target.readback_buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(target.padded_bytes_per_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        self.queue.submit(std::iter::once(encoder.finish()));

        let slice = target.readback_buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        if let Err(e) = self.device.poll(wgpu::PollType::wait_indefinitely()) {
            tracing::warn!("A2 device.poll 失败: {e}");
            return false;
        }
        match rx.recv() {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                tracing::warn!("A2 map_async 失败: {e}");
                return false;
            }
            Err(e) => {
                tracing::warn!("A2 map recv 失败: {e}");
                return false;
            }
        }

        let padded = target.padded_bytes_per_row as usize;
        let unpadded = (w * 4) as usize;
        let mapped = match slice.get_mapped_range() {
            Ok(data) => {
                let target_mut = self.offscreen.as_mut().expect("offscreen allocated");
                // egui-wgpu 输出已是 premultiplied RGBA8，只需 swizzle 为 BGRA8 并 clamp rgb<=a（避免二次预乘发暗）
                for y in 0..(h as usize) {
                    let src_row = &data[y * padded..y * padded + unpadded];
                    let dst_row = &mut target_mut.bgra_buf[y * unpadded..(y + 1) * unpadded];
                    for (src, dst) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                        let a = src[3];
                        dst[0] = src[2].min(a); // B
                        dst[1] = src[1].min(a); // G
                        dst[2] = src[0].min(a); // R
                        dst[3] = a; // A
                    }
                }
                true
            }
            Err(e) => {
                tracing::warn!("A2 get_mapped_range 失败: {e}");
                false
            }
        };
        self.offscreen
            .as_ref()
            .expect("offscreen allocated")
            .readback_buf
            .unmap();
        if !mapped {
            return false;
        }

        let bgra = &self.offscreen.as_ref().expect("offscreen allocated").bgra_buf;
        unsafe {
            self.update_layered_window_bgra(w, h, bgra);
        }
        true
    }

    /// `CreateDIBSection` + `UpdateLayeredWindow(ULW_ALPHA)`. `AC_SRC_OVER`, `AC_SRC_ALPHA`.
    unsafe fn update_layered_window_bgra(&self, w: u32, h: u32, premultiplied_bgra: &[u8]) {
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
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
        if !hbmp.is_invalid() && !bits.is_null() {
            std::ptr::copy_nonoverlapping(
                premultiplied_bgra.as_ptr(),
                bits as *mut u8,
                premultiplied_bgra.len(),
            );
            let old = SelectObject(hdc_mem, HGDIOBJ(hbmp.0));
            let size = windows::Win32::Foundation::SIZE {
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
                Some(&size),
                Some(hdc_mem),
                Some(&pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = SelectObject(hdc_mem, old);
            let _ = DeleteObject(HGDIOBJ(hbmp.0));
        }
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(None, hdc_screen);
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
        self.last_version = u64::MAX;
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
        // C#: `GameWindowState.Bounds` null 表示本次不更新位置；IsMinimized/!IsCapturing→隐藏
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
                self.last_version = u64::MAX;
            }
        }
        if !self.visible && !st.is_minimized && st.is_capturing {
            self.show();
            self.render_if_needed();
        } else if self.visible && !st.is_minimized && st.is_capturing && st.is_active && !self.was_game_active {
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

    /// 根据当前目标游戏窗口与捕获状态同步遮罩位置与显隐。
    pub fn sync_with_game_window(&mut self, game_hwnd: Option<isize>, is_capturing: bool) {
        let Some(raw_hwnd) = game_hwnd.filter(|_| is_capturing) else {
            self.report_game_window(GameWindowState {
                is_capturing: false,
                ..Default::default()
            });
            return;
        };

        let hwnd = HWND(raw_hwnd as *mut _);
        if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
            self.report_game_window(GameWindowState {
                is_capturing: false,
                ..Default::default()
            });
            return;
        }

        if unsafe { IsIconic(hwnd).as_bool() } {
            self.report_game_window(GameWindowState {
                is_capturing: true,
                is_minimized: true,
                ..Default::default()
            });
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
        self.report_game_window(GameWindowState {
            is_capturing: true,
            is_active,
            is_minimized: false,
            is_foreground_owned_by_bettergi_or_game: is_active,
            bounds,
            has_bounds,
        });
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

    /// 离屏：`MaskSnapshot` → PNG/RGBA。`render_offscreen`.
    pub async fn render_offscreen_png(
        &mut self,
        snap: &bgi_mask::MaskSnapshot,
        size: PxSize,
        force_fallback_adapter: bool,
    ) -> Result<bgi_mask::OffscreenImage, bgi_mask::MaskError> {
        render_offscreen(
            snap,
            size,
            bgi_mask::PxFormat::Rgba8,
            force_fallback_adapter,
        )
        .await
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

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_mask::{MaskGroup, MaskShape, MaskSink, Pt, RectPx, Rgba, Stroke, TextStyle};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmFlush, DwmGetWindowAttribute};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateSolidBrush, EndPaint, FillRect, GetPixel, InvalidateRect,
        PAINTSTRUCT, SRCCOPY, SetBkMode, SetTextColor, TRANSPARENT, TextOutW, UpdateWindow,
    };
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    use windows::core::BOOL;

    unsafe extern "system" fn bg_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                // RGB(0, 128, 255) -> COLORREF 0x00BBGGRR = 0x00FF8000
                let brush = CreateSolidBrush(COLORREF(0x00FF_8000));
                let _ = FillRect(hdc, &rc, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn pump_messages() {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    #[test]
    #[ignore = "requires interactive Windows desktop"]
    fn live_wgpu_transparent_overlay_is_transparent_visible_and_click_through() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }

        let (ready_tx, ready_rx) = mpsc::channel::<(isize, u32)>();
        let bg_thread = std::thread::spawn(move || unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class_name = w!("BetterGI_RS_MaskTestBg");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(bg_wnd_proc),
                hInstance: hinstance,
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class_name,
                w!("MaskTestBg"),
                WS_POPUP,
                40,
                40,
                240,
                240,
                None,
                None,
                Some(hinstance),
                None,
            )
            .expect("create bg window");
            let _ = ShowWindow(hwnd, SW_SHOWNA);
            let _ = UpdateWindow(hwnd);
            let tid = GetCurrentThreadId();
            let _ = ready_tx.send((hwnd.0 as isize, tid));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_APP + 99 {
                    let _ = DestroyWindow(hwnd);
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });

        let (bg_hwnd_raw, bg_tid) = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("bg window ready");
        let bg_hwnd = HWND(bg_hwnd_raw as *mut _);

        let board = Arc::new(MaskDrawingBoard::new());
        let mut overlay =
            MaskOverlay::create(board.clone(), MaskOverlayMode::WgpuTransparent, None)
                .expect("create WgpuTransparent MaskOverlay");

        assert_eq!(overlay.mode(), MaskOverlayMode::WgpuTransparent);
        assert_eq!(
            overlay.surface_config.as_ref().unwrap().alpha_mode,
            wgpu::CompositeAlphaMode::PreMultiplied
        );

        board.set(
            MaskGroup::recognition("test.rect"),
            vec![MaskShape::Rect {
                bounds: RectPx::new(20.0, 20.0, 160.0, 160.0),
                stroke: Some(Stroke::new(Rgba::RED, 8.0)),
            }],
        );
        overlay.report_game_window(GameWindowState {
            is_capturing: true,
            is_active: false,
            is_minimized: false,
            is_foreground_owned_by_bettergi_or_game: false,
            bounds: RectPxI32 {
                x: 40,
                y: 40,
                w: 240,
                h: 240,
            },
            has_bounds: true,
        });
        overlay.render_if_needed();

        for _ in 0..5 {
            pump_messages();
            std::thread::sleep(Duration::from_millis(30));
            unsafe {
                let _ = DwmFlush();
            }
        }

        // 1. 跨线程点击穿透验证
        let hit_hwnd = unsafe { WindowFromPoint(POINT { x: 160, y: 160 }) };
        assert_ne!(
            hit_hwnd,
            overlay.hwnd(),
            "overlay 必须点击穿透，不应命中遮罩窗口"
        );
        assert_eq!(
            hit_hwnd, bg_hwnd,
            "点击穿透应命中背景蓝色窗口 (got {:?}, expected {:?})",
            hit_hwnd, bg_hwnd
        );

        // 2. 透明区域（内部 (160, 160)）应透出背景蓝色，不能是纯黑
        let hdc = unsafe { GetDC(None) };
        let interior_px = unsafe { GetPixel(hdc, 160, 160) }.0;
        let ir = interior_px & 0xFF;
        let ig = (interior_px >> 8) & 0xFF;
        let ib = (interior_px >> 16) & 0xFF;

        // 3. 绘制的红色矩形顶边 (x=140, y=50..=70) 应可见
        let mut max_red_diff: i32 = i32::MIN;
        let mut best_stroke = (0u32, 0u32, 0u32);
        for y in 50..=70 {
            let px = unsafe { GetPixel(hdc, 140, y) }.0;
            let r = px & 0xFF;
            let g = (px >> 8) & 0xFF;
            let b = (px >> 16) & 0xFF;
            let diff = r as i32 - b as i32;
            if diff > max_red_diff {
                max_red_diff = diff;
                best_stroke = (r, g, b);
            }
        }
        unsafe {
            let _ = ReleaseDC(None, hdc);
        }

        overlay.close();
        unsafe {
            let _ = PostThreadMessageW(bg_tid, WM_APP + 99, WPARAM(0), LPARAM(0));
        }
        let _ = bg_thread.join();

        assert!(
            ib > 200 && ig > 100 && ir < 40,
            "遮罩内部应透出背景蓝色 (0,128,255)，实际 RGB=({ir},{ig},{ib})"
        );
        assert!(
            best_stroke.0 > 200 && best_stroke.1 < 50 && best_stroke.2 < 50,
            "遮罩红色边框应可见，实际最佳采样 RGB={:?}",
            best_stroke
        );
    }

    struct DesktopWinInfo {
        hwnd: HWND,
        title: String,
        w: i32,
        h: i32,
    }

    unsafe extern "system" fn enum_desktop_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return BOOL(1);
        }
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(hwnd, &mut buf);
        if len <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == "Program Manager" || title == "Default IME" || title == "MSCTFIME UI" {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_err() {
            return BOOL(1);
        }
        let w = rc.right - rc.left;
        let h = rc.bottom - rc.top;
        if w < 400 || h < 300 {
            return BOOL(1);
        }
        let list = &mut *(lparam.0 as *mut Vec<DesktopWinInfo>);
        list.push(DesktopWinInfo { hwnd, title, w, h });
        BOOL(1)
    }

    struct DemoTargetState {
        clicks: AtomicU32,
        closed: AtomicBool,
    }

    static DEMO_TARGET_STATE: DemoTargetState = DemoTargetState {
        clicks: AtomicU32::new(0),
        closed: AtomicBool::new(false),
    };

    unsafe extern "system" fn demo_target_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                // 浅色棋盘格背景（#E8EEF5 与 #D2DFEE），方便直观验证透明遮罩与非黑底
                let brush_light = CreateSolidBrush(COLORREF(0x00F5_EEE8));
                let brush_alt = CreateSolidBrush(COLORREF(0x00EE_DFD2));
                let tile = 40;
                let mut y = 0;
                while y < rc.bottom {
                    let mut x = 0;
                    while x < rc.right {
                        let cell = RECT {
                            left: x,
                            top: y,
                            right: (x + tile).min(rc.right),
                            bottom: (y + tile).min(rc.bottom),
                        };
                        let is_alt = ((x / tile) + (y / tile)) % 2 == 1;
                        let _ = FillRect(hdc, &cell, if is_alt { brush_alt } else { brush_light });
                        x += tile;
                    }
                    y += tile;
                }
                let _ = DeleteObject(HGDIOBJ(brush_light.0));
                let _ = DeleteObject(HGDIOBJ(brush_alt.0));

                let clicks = DEMO_TARGET_STATE.clicks.load(Ordering::Relaxed);
                let label = format!("Target Window - Click anywhere (clicks: {clicks})");
                let wide: Vec<u16> = label.encode_utf16().collect();
                let _ = SetBkMode(hdc, TRANSPARENT);
                let _ = SetTextColor(hdc, COLORREF(0x0040_2818));
                let _ = TextOutW(hdc, 24, 90, &wide);
                let _ = EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                DEMO_TARGET_STATE.clicks.fetch_add(1, Ordering::Relaxed);
                let _ = InvalidateRect(Some(hwnd), None, false);
                LRESULT(0)
            }
            WM_CLOSE => {
                DEMO_TARGET_STATE.closed.store(true, Ordering::Relaxed);
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                DEMO_TARGET_STATE.closed.store(true, Ordering::Relaxed);
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn spawn_demo_target_window() -> (HWND, u32, std::thread::JoinHandle<()>) {
        DEMO_TARGET_STATE.clicks.store(0, Ordering::Relaxed);
        DEMO_TARGET_STATE.closed.store(false, Ordering::Relaxed);
        let (ready_tx, ready_rx) = mpsc::channel::<(isize, u32)>();
        let handle = std::thread::spawn(move || unsafe {
            let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
            let class_name = w!("BetterGI_RS_MaskDemoTarget");
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(demo_target_wnd_proc),
                hInstance: hinstance,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                Default::default(),
                class_name,
                w!("BetterGI-RS Mask Demo Target"),
                WS_OVERLAPPEDWINDOW,
                40,
                40,
                800,
                500,
                None,
                None,
                Some(hinstance),
                None,
            )
            .expect("create demo target window");
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = UpdateWindow(hwnd);
            let tid = GetCurrentThreadId();
            let _ = ready_tx.send((hwnd.0 as isize, tid));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_APP + 100 {
                    let _ = DestroyWindow(hwnd);
                } else {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let (raw, tid) = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("demo target window ready");
        (HWND(raw as *mut _), tid, handle)
    }

    unsafe fn capture_screen_region_png(
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        out_path: &str,
    ) -> Result<(), String> {
        let hdc_screen = GetDC(None);
        let hdc_mem = CreateCompatibleDC(Some(hdc_screen));
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: w * h * 4,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let hbmp = CreateDIBSection(Some(hdc_mem), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
            .map_err(|e| format!("CreateDIBSection: {e}"))?;
        if hbmp.is_invalid() || bits.is_null() {
            let _ = DeleteDC(hdc_mem);
            let _ = ReleaseDC(None, hdc_screen);
            return Err("CreateDIBSection returned null".into());
        }
        let old = SelectObject(hdc_mem, HGDIOBJ(hbmp.0));
        let bitblt_res = BitBlt(hdc_mem, 0, 0, w as i32, h as i32, Some(hdc_screen), x, y, SRCCOPY);
        let byte_len = (w * h * 4) as usize;
        let mut rgba = vec![0u8; byte_len];
        if bitblt_res.is_ok() {
            let src = std::slice::from_raw_parts(bits as *const u8, byte_len);
            for (s, d) in src.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
                d[0] = s[2]; // R
                d[1] = s[1]; // G
                d[2] = s[0]; // B
                d[3] = 255;
            }
        }
        let _ = SelectObject(hdc_mem, old);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        let _ = DeleteDC(hdc_mem);
        let _ = ReleaseDC(None, hdc_screen);
        bitblt_res.map_err(|e| format!("BitBlt: {e}"))?;

        if let Some(parent) = std::path::Path::new(out_path).parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let img = image::RgbaImage::from_raw(w, h, rgba)
            .ok_or_else(|| "RgbaImage::from_raw failed".to_string())?;
        img.save(out_path).map_err(|e| format!("save png: {e}"))?;
        Ok(())
    }

    #[test]
    #[ignore = "interactive visual demo"]
    fn demo_mask_overlay_on_desktop_window() {
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        }

        let mut windows_list: Vec<DesktopWinInfo> = Vec::new();
        unsafe {
            let _ = EnumWindows(
                Some(enum_desktop_windows_cb),
                LPARAM(&mut windows_list as *mut _ as isize),
            );
        }

        let fg = unsafe { GetForegroundWindow() };
        let external_target = windows_list
            .iter()
            .find(|w| w.title.contains("原神") || w.title.contains("Genshin"))
            .or_else(|| windows_list.iter().find(|w| w.hwnd == fg))
            .or_else(|| windows_list.first())
            .map(|w| (w.hwnd, w.title.clone(), w.w, w.h));

        let mut spawned_target: Option<(HWND, u32, std::thread::JoinHandle<()>)> = None;
        let (target_hwnd, target_title) = match external_target {
            Some((hwnd, title, _w, _h)) => (hwnd, title),
            None => {
                let (hwnd, tid, handle) = spawn_demo_target_window();
                spawned_target = Some((hwnd, tid, handle));
                (hwnd, "BetterGI-RS Mask Demo Target (builtin)".to_string())
            }
        };

        let mut rc = RECT::default();
        let mut pt = POINT::default();
        unsafe {
            let _ = GetClientRect(target_hwnd, &mut rc);
            let _ = ClientToScreen(target_hwnd, &mut pt);
        }
        let init_w = rc.right - rc.left;
        let init_h = rc.bottom - rc.top;
        println!(
            "选定目标窗口: hwnd=0x{:X} title={:?} client={}x{}@({},{})",
            target_hwnd.0 as usize, target_title, init_w, init_h, pt.x, pt.y
        );

        let board = Arc::new(MaskDrawingBoard::new());
        let mut overlay =
            MaskOverlay::create_with_fallback(board.clone(), None).expect("创建遮罩窗口失败");
        let alpha_mode = overlay
            .surface_config
            .as_ref()
            .map(|c| format!("{:?}", c.alpha_mode))
            .unwrap_or_else(|| "UpdateLayeredWindow".to_string());
        println!(
            "遮罩已创建: mode={:?}, alpha_mode={}",
            overlay.mode(),
            alpha_mode
        );

        overlay.attach(target_hwnd.0 as isize as i64);

        let secs: u64 = std::env::var("BGI_MASK_DEMO_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(20);
        let shot_path = std::env::var("BGI_MASK_DEMO_SHOT").ok().filter(|s| !s.is_empty());
        let mut shot_taken = false;

        let duration = Duration::from_secs(secs.max(1));
        let start = Instant::now();
        let mut last_sec = u64::MAX;

        while start.elapsed() < duration {
            if DEMO_TARGET_STATE.closed.load(Ordering::Relaxed)
                || !unsafe { IsWindow(Some(target_hwnd)).as_bool() }
            {
                println!("目标窗口已关闭，提前结束演示");
                break;
            }
            overlay.sync_with_game_window(Some(target_hwnd.0 as isize), true);

            let remaining = duration.saturating_sub(start.elapsed()).as_secs() + 1;
            if remaining != last_sec {
                last_sec = remaining;
                let (w, h) = (overlay.width_px.max(400), overlay.height_px.max(300));
                let snap = bgi_control::UiSnapshot {
                    task_state: bgi_control::TaskState::Pathing {
                        task_id: 1,
                        task_name: "202璃月-渌华池3".to_string(),
                        current_index: 2,
                        total_points: 6,
                    },
                    script_group_progress: Some(bgi_control::ScriptGroupProgress {
                        group_name: "日常采集".to_string(),
                        project_name: "202璃月-渌华池3.json".to_string(),
                        project_index: 0,
                        project_total: 3,
                        run_num: 1,
                    }),
                    ..bgi_control::UiSnapshot::default()
                };
                let logs = vec![
                    bgi_control::LogEntry {
                        seq: 1,
                        elapsed_ms: 10,
                        timestamp: "10:42:00".to_string(),
                        level: bgi_control::LogLevel::Info,
                        target: "Pathing".to_string(),
                        message: "TpTask: 开始传送至 (489.4, 222.3)".to_string(),
                    },
                    bgi_control::LogEntry {
                        seq: 2,
                        elapsed_ms: 20,
                        timestamp: "10:42:02".to_string(),
                        level: bgi_control::LogLevel::Info,
                        target: "CV".to_string(),
                        message: "大地图 SIFT 定位成功 (inliers=174)".to_string(),
                    },
                    bgi_control::LogEntry {
                        seq: 3,
                        elapsed_ms: 30,
                        timestamp: "10:42:05".to_string(),
                        level: bgi_control::LogLevel::Warn,
                        target: "Pathing".to_string(),
                        message: format!("演示倒计时 {remaining}s · 遮罩点击穿透正常"),
                    },
                ];
                let hud_shapes = crate::build_mask_hud_shapes(&snap, &logs, w, h);
                board.set(MaskGroup::feature("hud.overlay"), hud_shapes);

                let (wf, hf) = (w as f32, h as f32);
                let red = Stroke::new(Rgba::RED, 2.0);
                board.set(
                    MaskGroup::recognition("demo.recognition"),
                    vec![
                        MaskShape::Rect {
                            bounds: RectPx::new(wf * 0.62, hf * 0.22, 160.0, 90.0),
                            stroke: Some(red),
                        },
                        MaskShape::Text {
                            text: "识别框示例".to_string(),
                            origin: Pt::new(wf * 0.62, hf * 0.22 - 22.0),
                            style: Some(TextStyle {
                                fg: Some(Rgba::WHITE),
                                font_size_px: Some(14.0),
                                bg: Some(Rgba::new(220, 38, 38, 210)),
                                numeric: false,
                            }),
                        },
                    ],
                );
            }

            overlay.render_if_needed();
            pump_messages();

            if !shot_taken && start.elapsed() >= Duration::from_millis(500) {
                if let Some(ref path) = shot_path {
                    unsafe {
                        let _ = DwmFlush();
                    }
                    if let Some(b) = overlay.game_bounds {
                        match unsafe {
                            capture_screen_region_png(
                                b.x,
                                b.y,
                                b.w.max(1) as u32,
                                b.h.max(1) as u32,
                                path,
                            )
                        } {
                            Ok(()) => println!("已保存 DWM 合成截图: {path}"),
                            Err(e) => println!("保存截图失败: {e}"),
                        }
                    }
                }
                shot_taken = true;
            }

            std::thread::sleep(Duration::from_millis(100));
        }

        overlay.close();
        if let Some((_hwnd, tid, handle)) = spawned_target {
            unsafe {
                let _ = PostThreadMessageW(tid, WM_APP + 100, WPARAM(0), LPARAM(0));
            }
            let _ = handle.join();
        }
        println!("遮罩演示结束并已关闭");
    }
}
