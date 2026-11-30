//! 方案 A 后端：**`egui` + `egui-wgpu`，渲染到任意 `wgpu::TextureView`，离屏一等公民**。
//!
//! 复用 `bgi-app::UiHost` 的 `egui_wgpu::Renderer` + `wgpu`（`wgpu 30`）。不写 shader。
//! - [`render_mask_ui`]：`MaskSnapshot` → `egui::Painter`（`rect_stroke`/`line_segment`/`text`，
//!   `CornerRadius`, `Stroke`, `Color32`, `FontId`, `LayoutJob`, `TextFormat`, `C# MaskWindowDrawingLayer`）。
//! - [`EguiWgpuMaskRenderer::render_to_view`]：`run_ui` + `tessellate` + `update_*` + `Clear(TRANSPARENT)` + `render`。
//! - [`render_offscreen`]：**无窗口 `wgpu::Instance` + `force_fallback_adapter`(WARP) + `wgpu::Texture`
//!   `RENDER_ATTACHMENT|COPY_SRC` + `copy_texture_to_buffer` + `map_async` + `PollType::wait_indefinitely`
//!   → tight RGBA8 + PNG (`image::RgbaImage`)**。同一 `MaskSnapshot` 与窗口共用。
//! - `Recognition` 受 `show_recognition` + `OverrideRecognitionStroke`；`Feature` 恒显示自带样式。

use crate::{MaskError, MaskKind, MaskSnapshot, OffscreenImage, PxSize, Rgba, Stroke, TextStyle};

use egui_wgpu::wgpu;
use egui_wgpu::{Renderer, RendererOptions, ScreenDescriptor};

/// `egui::Color32`.
pub fn color32(c: Rgba) -> egui::Color32 {
    egui::Color32::from_rgba_unmultiplied(c.r, c.g, c.b, c.a)
}

/// `egui::Stroke`。`thickness` DIP → screen px `*ppp`.
pub fn egui_stroke(s: &Stroke, ppp: f32) -> egui::Stroke {
    egui::Stroke::new(s.thickness_dip * ppp.max(0.0001), color32(s.color))
}

/// `C# MaskWindowDrawingLayer.ResolveStroke(own ?? default, OverrideRecognitionStroke, Recognition/Feature)`.
pub fn resolve_stroke<'a>(
    own: Option<&'a Stroke>,
    unified: &'a Stroke,
    is_recognition: bool,
    style: &'a crate::MaskStyle,
) -> &'a Stroke {
    if is_recognition && style.override_recognition_stroke {
        unified
    } else {
        own.unwrap_or(&Stroke::DEFAULT)
    }
}

/// `MaskShape` → `egui::Painter`. C# `MaskWindowDrawingLayer.OnRender`.
pub fn render_mask_ui(ui: &mut egui::Ui, snap: &MaskSnapshot) {
    let p = ui.painter().clone();
    let m = snap.metrics;
    let ppp = m.pixels_per_point.max(0.0001);
    let style = &snap.style;
    let px = |x: f32| x * m.pixel_to_unit_x;
    let py = |y: f32| y * m.pixel_to_unit_y;
    let _ = ppp;

    for entry in &snap.entries {
        let is_recognition = entry.group.kind == MaskKind::Recognition;
        if is_recognition && !snap.show_recognition {
            continue; // C# ShowRecognition 只影响 Recognition
        }
        for shape in &entry.shapes {
            match shape {
                crate::MaskShape::Rect { bounds, stroke } => {
                    if bounds.is_empty() {
                        continue;
                    }
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(px(bounds.x), py(bounds.y)),
                        egui::vec2(px(bounds.w), py(bounds.h)),
                    );
                    let unified = if is_recognition {
                        &style.rect_stroke
                    } else {
                        &Stroke::DEFAULT
                    };
                    let st = resolve_stroke(stroke.as_ref(), unified, is_recognition, style);
                    p.rect_stroke(
                        rect,
                        egui::CornerRadius::same(0),
                        egui_stroke(st, ppp),
                        egui::StrokeKind::Middle,
                    );
                }
                crate::MaskShape::FilledRect {
                    bounds,
                    fill,
                    stroke,
                    corner_radius_dip,
                } => {
                    if bounds.is_empty() {
                        continue;
                    }
                    let rect = egui::Rect::from_min_size(
                        egui::pos2(px(bounds.x), py(bounds.y)),
                        egui::vec2(px(bounds.w), py(bounds.h)),
                    );
                    let radius = corner_radius_dip.round().clamp(0.0, 255.0) as u8;
                    let fill_c = fill.map(color32).unwrap_or(egui::Color32::TRANSPARENT);
                    let st = stroke
                        .as_ref()
                        .map(|s| egui::Stroke::new(s.thickness_dip, color32(s.color)))
                        .unwrap_or(egui::Stroke::NONE);
                    p.rect(
                        rect,
                        egui::CornerRadius::same(radius),
                        fill_c,
                        st,
                        egui::StrokeKind::Inside,
                    );
                }
                crate::MaskShape::Circle {
                    center,
                    radius_px,
                    fill,
                    stroke,
                } => {
                    if *radius_px <= 0.0 {
                        continue;
                    }
                    let r = radius_px * m.pixel_to_unit_x;
                    let fill_c = fill.map(color32).unwrap_or(egui::Color32::TRANSPARENT);
                    let st = stroke
                        .as_ref()
                        .map(|s| egui_stroke(s, ppp))
                        .unwrap_or(egui::Stroke::NONE);
                    p.circle(egui::pos2(px(center.x), py(center.y)), r, fill_c, st);
                }
                crate::MaskShape::Line { from, to, stroke } => {
                    let unified = if is_recognition {
                        &style.line_stroke
                    } else {
                        &Stroke::DEFAULT
                    };
                    let st = resolve_stroke(stroke.as_ref(), unified, is_recognition, style);
                    p.line_segment(
                        [
                            egui::pos2(px(from.x), py(from.y)),
                            egui::pos2(px(to.x), py(to.y)),
                        ],
                        egui_stroke(st, ppp),
                    );
                }
                crate::MaskShape::Text {
                    text,
                    origin,
                    style: ts,
                } => {
                    if text.is_empty() {
                        continue;
                    }
                    draw_text(
                        &p,
                        text,
                        egui::pos2(px(origin.x), py(origin.y)),
                        ts.as_ref(),
                        style,
                        is_recognition,
                        ppp,
                        m.pixel_to_unit_x,
                    );
                }
            }
        }
    }
}

/// `C# MaskWindowDrawingLayer.DrawText` + 圆角底色 badge（26; 6/2/5；`numeric`）。
fn draw_text(
    p: &egui::Painter,
    text: &str,
    origin: egui::Pos2,
    ts: Option<&TextStyle>,
    style: &crate::MaskStyle,
    _is_recognition: bool,
    ppp: f32,
    unit: f32,
) {
    let font_size_px = ts
        .and_then(|t| t.font_size_px)
        .unwrap_or(style.text_font_size_px)
        .max(1.0);
    let font_size_pt = font_size_px * unit; // screen px / ppp == points in egui
    let family = if ts.map(|t| t.numeric).unwrap_or(false) {
        egui::FontFamily::Monospace
    } else {
        egui::FontFamily::Proportional
    };
    let font = egui::FontId::new(font_size_pt, family);
    let fg = ts.and_then(|t| t.fg).unwrap_or(style.text_color);
    let color = color32(fg);

    // `LayoutJob` + `TextFormat`
    let mut job = egui::text::LayoutJob::single_section(
        text.to_owned(),
        egui::text::TextFormat {
            font_id: font.clone(),
            color,
            ..Default::default()
        },
    );
    job.wrap.max_width = f32::INFINITY;
    let galley = p.layout_job(job);
    let text_size = galley.size();

    if let Some(bg) = ts.and_then(|t| t.bg) {
        // C# badge ratios 6/26 2/26 5/26
        let pad_x = font_size_pt * crate::csharp::BADGE_PADDING_X_RATIO;
        let pad_y = font_size_pt * crate::csharp::BADGE_PADDING_Y_RATIO;
        let radius = font_size_pt * crate::csharp::BADGE_RADIUS_RATIO;
        let bg_rect = egui::Rect::from_min_size(
            origin - egui::vec2(pad_x, pad_y),
            text_size + egui::vec2(2.0 * pad_x, 2.0 * pad_y),
        );
        p.rect_filled(
            bg_rect,
            egui::CornerRadius::same(radius.round().max(0.0) as u8),
            color32(bg),
        );
    }
    p.galley(origin, galley, color);
    let _ = ppp;
}

/// `egui-wgpu` 渲染器。
pub struct EguiWgpuMaskRenderer {
    pub ctx: egui::Context,
    pub renderer: Renderer,
}

impl EguiWgpuMaskRenderer {
    pub fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        Self {
            ctx: egui::Context::default(),
            renderer: Renderer::new(device, format, RendererOptions::default()),
        }
    }

    /// **渲染到任意 `wgpu::TextureView`**（窗口 `SurfaceTexture` 或离屏 `Texture`）。`Clear(TRANSPARENT)`.
    pub fn render_to_view(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        snap: &MaskSnapshot,
        target_view: &wgpu::TextureView,
        size_px: [u32; 2],
        pixels_per_point: f32,
        clear: wgpu::Color,
    ) {
        let ppp = pixels_per_point.max(0.0001);
        let w_pt = size_px[0] as f32 / ppp;
        let h_pt = size_px[1] as f32 / ppp;
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w_pt, h_pt),
            )),
            viewport_id: egui::ViewportId::ROOT,
            ..Default::default()
        };
        let mut viewports = egui::ViewportIdMap::default();
        viewports.insert(
            egui::ViewportId::ROOT,
            egui::ViewportInfo {
                native_pixels_per_point: Some(ppp),
                focused: Some(true),
                ..Default::default()
            },
        );

        // snapshot metrics: pixel_to_unit = ppp / target... 简化用传入 metrics；保证 pixels_per_point=ppp
        let mut snap2 = snap.clone();
        snap2.metrics.pixels_per_point = ppp;

        let mut raw = raw;
        raw.viewports = viewports;
        let ctx = self.ctx.clone();
        let mut out = ctx.run_ui(raw, |ui| render_mask_ui(ui, &snap2));
        let clipped = ctx.tessellate(out.shapes, ppp);
        let screen = ScreenDescriptor {
            size_in_pixels: size_px,
            pixels_per_point: ppp,
        };

        // textures
        for (id, deltas) in &out.textures_delta.set {
            for delta in deltas {
                self.renderer.update_texture(device, queue, *id, delta);
            }
        }
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("bgi_mask_encoder"),
        });
        let user_cmds =
            self.renderer
                .update_buffers(device, queue, &mut encoder, &clipped, &screen);
        {
            let pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("bgi_mask_pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: target_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            let mut pass = pass.forget_lifetime();
            self.renderer.render(&mut pass, &clipped, &screen);
        }
        for id in &out.textures_delta.free {
            self.renderer.free_texture(id);
        }
        out.textures_delta.clear();
        queue.submit(
            user_cmds
                .into_iter()
                .chain(std::iter::once(encoder.finish())),
        );
    }
}

/// `COPY_BYTES_PER_ROW_ALIGNMENT`.
const COPY_ALIGN: u32 = 256;

/// **离屏渲染 → `OffscreenImage`(RGBA8 + PNG)**。`force_fallback_adapter`(WARP)。
pub async fn render_offscreen(
    snap: &MaskSnapshot,
    size: PxSize,
    format: crate::PxFormat,
    force_fallback_adapter: bool,
) -> Result<OffscreenImage, MaskError> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::PRIMARY,
        flags: wgpu::InstanceFlags::default(),
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let adapter = instance
        .request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter,
            ..Default::default()
        })
        .await
        .map_err(|e| MaskError::Wgpu(format!("request_adapter: {e}")))?;
    let (device, queue) = adapter
        .request_device(&wgpu::DeviceDescriptor::default())
        .await
        .map_err(|e| MaskError::Wgpu(format!("request_device: {e}")))?;

    let w = size.w.max(1);
    let h = size.h.max(1);
    let tex_format = wgpu::TextureFormat::Rgba8Unorm;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("bgi_mask_offscreen"),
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

    let mut renderer = EguiWgpuMaskRenderer::new(&device, tex_format);
    let mut snap2 = snap.clone();
    snap2.target = size;
    renderer.render_to_view(
        &device,
        &queue,
        &snap2,
        &view,
        [w, h],
        snap.metrics.pixels_per_point.max(0.0001),
        wgpu::Color::TRANSPARENT,
    );

    // readback
    let bytes_per_pixel = 4u32;
    let unpadded = w * bytes_per_pixel;
    let padded = unpadded.div_ceil(COPY_ALIGN) * COPY_ALIGN;
    let buffer_size = (padded * h) as u64;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("bgi_mask_readback"),
        size: buffer_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("bgi_mask_copy"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(padded),
                rows_per_image: Some(h),
            },
        },
        wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        },
    );
    queue.submit(std::iter::once(encoder.finish()));

    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    device
        .poll(wgpu::PollType::wait_indefinitely())
        .map_err(|e| MaskError::Readback(format!("poll: {e}")))?;
    rx.recv()
        .map_err(|e| MaskError::Readback(format!("map recv: {e}")))?
        .map_err(|e| MaskError::Readback(format!("map: {e}")))?;

    let data = slice
        .get_mapped_range()
        .map_err(|e| MaskError::Readback(format!("get_mapped_range: {e}")))?;
    let mut rgba = vec![0u8; (w * h * bytes_per_pixel) as usize];
    for y in 0..h {
        let src = (y * padded) as usize;
        let dst = (y * unpadded) as usize;
        rgba[dst..dst + unpadded as usize].copy_from_slice(&data[src..src + unpadded as usize]);
    }
    drop(data);
    buffer.unmap();

    // `PxFormat`：wgpu 输出 Rgba8Unorm；Bgra8 视需要 swizzle
    if format == crate::PxFormat::Bgra8 {
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }

    // PNG (`image::RgbaImage`)
    let img = image::RgbaImage::from_raw(w, h, rgba.clone())
        .ok_or_else(|| MaskError::Image("RgbaImage::from_raw".into()))?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| MaskError::Image(format!("png: {e}")))?;

    Ok(OffscreenImage {
        width: w,
        height: h,
        rgba,
        png,
    })
}

/// 单帧离屏 render（同 `render_offscreen`）。
impl crate::MaskRenderer for EguiWgpuMaskRenderer {
    fn render_offscreen(
        &mut self,
        snap: &MaskSnapshot,
        size: PxSize,
        target_format: crate::PxFormat,
    ) -> Result<OffscreenImage, MaskError> {
        // 需要 async `wgpu` device；用 `tokio` current-thread `block_on`（与 `UiHost` 一致，不 `enable_all`）。
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .map_err(|e| MaskError::Wgpu(format!("tokio runtime: {e}")))?;
        rt.block_on(render_offscreen(snap, size, target_format, true))
    }
}
