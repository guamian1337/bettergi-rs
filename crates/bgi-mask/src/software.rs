//! 纯 Rust 软件矢量渲染后端（`tiny-skia` + `ab_glyph`）。
//!
//! 负责将 [`MaskSnapshot`] 渲染到透明 `tiny_skia::Pixmap`（premultiplied RGBA8）：
//! - 窗口遮罩：`render_premultiplied_bgra_cached` → Win32 `UpdateLayeredWindow(ULW_ALPHA, AC_SRC_ALPHA)`；
//! - 离屏快照：`render_offscreen` → RGBA8 / BGRA8 + PNG (`image::RgbaImage`)，零 GPU/窗口依赖。
//! - `Recognition` 受 `show_recognition` + `override_recognition_stroke` 控制；`Feature` 恒显示自带样式。

use ab_glyph::{Font, FontArc, PxScale, ScaleFont, point};
use tiny_skia::{Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke as SkiaStroke, Transform};

use crate::{MaskError, MaskKind, MaskMetrics, MaskShape, MaskSnapshot, MaskStyle, OffscreenImage, PxFormat, PxSize, Rgba, Stroke, TextStyle};

const DEFAULT_FONT_BYTES: &[u8] = include_bytes!("../../../assets/MiSans-Regular.ttf");

/// 返回快照中是否存在至少一个会被渲染的可见图元。
pub fn has_visible_shapes(snap: &MaskSnapshot) -> bool {
    snap.entries.iter().any(|entry| {
        (entry.group.kind != MaskKind::Recognition || snap.show_recognition)
            && !entry.shapes.is_empty()
    })
}

/// `C# MaskWindowDrawingLayer.ResolveStroke(own ?? default, OverrideRecognitionStroke, Recognition/Feature)`.
pub fn resolve_stroke<'a>(
    own: Option<&'a Stroke>,
    unified: &'a Stroke,
    is_recognition: bool,
    style: &'a MaskStyle,
) -> &'a Stroke {
    if is_recognition && style.override_recognition_stroke {
        unified
    } else {
        own.unwrap_or(&Stroke::DEFAULT)
    }
}

fn skia_color(c: Rgba) -> Color {
    Color::from_rgba8(c.r, c.g, c.b, c.a)
}

fn build_rounded_rect_path(x: f32, y: f32, w: f32, h: f32, radius: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let r = radius.clamp(0.0, (w * 0.5).min(h * 0.5));
    let mut pb = PathBuilder::new();
    if r <= 0.01 {
        if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
            pb.push_rect(rect);
        } else {
            return None;
        }
    } else {
        // Cubic Bezier approximation of quarter-circle: k = 4*(sqrt(2)-1)/3 ≈ 0.55228475
        let k = 0.55228475 * r;
        let x0 = x;
        let y0 = y;
        let x1 = x + w;
        let y1 = y + h;
        pb.move_to(x0 + r, y0);
        pb.line_to(x1 - r, y0);
        pb.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
        pb.line_to(x1, y1 - r);
        pb.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
        pb.line_to(x0 + r, y1);
        pb.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
        pb.line_to(x0, y0 + r);
        pb.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        pb.close();
    }
    pb.finish()
}

/// 可复用的软件渲染像素缓冲（避免每帧重新分配 1080p `Pixmap`）。
#[derive(Default)]
pub struct ReusablePixmap {
    inner: Option<Pixmap>,
}

impl ReusablePixmap {
    pub fn new() -> Self {
        Self { inner: None }
    }
}

/// 软件矢量遮罩渲染器。
pub struct SoftwareMaskRenderer {
    font: FontArc,
}

impl Default for SoftwareMaskRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftwareMaskRenderer {
    /// 使用内置 `MiSans-Regular.ttf` 构造渲染器。
    pub fn new() -> Self {
        Self::with_font_bytes(DEFAULT_FONT_BYTES).expect("embedded MiSans-Regular.ttf must be valid")
    }

    /// 使用自定义 TTF/OTF 字体字节构造渲染器。
    pub fn with_font_bytes(bytes: &[u8]) -> Result<Self, MaskError> {
        let font = FontArc::try_from_vec(bytes.to_vec())
            .map_err(|e| MaskError::Fonts(format!("load font: {e}")))?;
        Ok(Self { font })
    }

    /// 渲染到新建透明 `Pixmap`（premultiplied RGBA8）。
    pub fn render_to_pixmap(&self, snap: &MaskSnapshot, size: PxSize) -> Result<Pixmap, MaskError> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let mut pixmap = Pixmap::new(w, h)
            .ok_or_else(|| MaskError::Render(format!("allocate pixmap {w}x{h} failed")))?;
        self.render_into_pixmap(snap, &mut pixmap);
        Ok(pixmap)
    }

    /// 渲染并清空已有 `Pixmap`（premultiplied RGBA8）。
    pub fn render_into_pixmap(&self, snap: &MaskSnapshot, pixmap: &mut Pixmap) {
        self.render_into_pixmap_with_metrics(snap, snap.metrics, pixmap);
    }

    /// 使用指定 `metrics` 渲染并清空已有 `Pixmap`（避免调用方为覆盖 DPI/缩放而克隆整个 `MaskSnapshot`）。
    pub fn render_into_pixmap_with_metrics(
        &self,
        snap: &MaskSnapshot,
        metrics: MaskMetrics,
        pixmap: &mut Pixmap,
    ) {
        pixmap.fill(Color::TRANSPARENT);
        if !has_visible_shapes(snap) {
            return;
        }
        let m = metrics;
        let ppp = m.pixels_per_point.max(0.0001);
        let sx = m.pixel_to_unit_x * ppp;
        let sy = m.pixel_to_unit_y * ppp;
        let style = &snap.style;
        let px = |x: f32| x * sx;
        let py = |y: f32| y * sy;

        for entry in &snap.entries {
            let is_recognition = entry.group.kind == MaskKind::Recognition;
            if is_recognition && !snap.show_recognition {
                continue;
            }
            for shape in &entry.shapes {
                match shape {
                    MaskShape::Rect { bounds, stroke } => {
                        if bounds.is_empty() {
                            continue;
                        }
                        let unified = if is_recognition {
                            &style.rect_stroke
                        } else {
                            &Stroke::DEFAULT
                        };
                        let st = resolve_stroke(stroke.as_ref(), unified, is_recognition, style);
                        if let Some(path) = build_rounded_rect_path(
                            px(bounds.x),
                            py(bounds.y),
                            px(bounds.w),
                            py(bounds.h),
                            0.0,
                        ) {
                            let base_w = (st.thickness_dip * ppp).max(0.5);
                            // Dark contrast halo underneath recognition/feature box strokes for bright-scene legibility
                            if st.color.a >= 160 {
                                let mut halo_paint = Paint::default();
                                halo_paint.set_color(Color::from_rgba8(8, 12, 20, 155));
                                halo_paint.anti_alias = true;
                                let halo_stroke = SkiaStroke {
                                    width: base_w + (2.0 * ppp).max(1.5),
                                    line_cap: LineCap::Square,
                                    line_join: LineJoin::Miter,
                                    ..Default::default()
                                };
                                pixmap.stroke_path(
                                    &path,
                                    &halo_paint,
                                    &halo_stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                            let mut paint = Paint::default();
                            paint.set_color(skia_color(st.color));
                            paint.anti_alias = true;
                            let sk_stroke = SkiaStroke {
                                width: base_w,
                                line_cap: LineCap::Square,
                                line_join: LineJoin::Miter,
                                ..Default::default()
                            };
                            pixmap.stroke_path(
                                &path,
                                &paint,
                                &sk_stroke,
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                    MaskShape::FilledRect {
                        bounds,
                        fill,
                        stroke,
                        corner_radius_dip,
                    } => {
                        if bounds.is_empty() {
                            continue;
                        }
                        let r = corner_radius_dip.max(0.0) * ppp;
                        if let Some(path) = build_rounded_rect_path(
                            px(bounds.x),
                            py(bounds.y),
                            px(bounds.w),
                            py(bounds.h),
                            r,
                        ) {
                            if let Some(fc) = fill {
                                let mut paint = Paint::default();
                                paint.set_color(skia_color(*fc));
                                paint.anti_alias = true;
                                pixmap.fill_path(
                                    &path,
                                    &paint,
                                    FillRule::Winding,
                                    Transform::identity(),
                                    None,
                                );
                            }
                            if let Some(st) = stroke {
                                let mut paint = Paint::default();
                                paint.set_color(skia_color(st.color));
                                paint.anti_alias = true;
                                let sk_stroke = SkiaStroke {
                                    width: (st.thickness_dip * ppp).max(0.5),
                                    ..Default::default()
                                };
                                pixmap.stroke_path(
                                    &path,
                                    &paint,
                                    &sk_stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                    }
                    MaskShape::Circle {
                        center,
                        radius_px,
                        fill,
                        stroke,
                    } => {
                        if *radius_px <= 0.0 {
                            continue;
                        }
                        let r = radius_px * sx;
                        if let Some(path) = PathBuilder::from_circle(px(center.x), py(center.y), r)
                        {
                            if let Some(fc) = fill {
                                let mut paint = Paint::default();
                                paint.set_color(skia_color(*fc));
                                paint.anti_alias = true;
                                pixmap.fill_path(
                                    &path,
                                    &paint,
                                    FillRule::Winding,
                                    Transform::identity(),
                                    None,
                                );
                            }
                            if let Some(st) = stroke {
                                let mut paint = Paint::default();
                                paint.set_color(skia_color(st.color));
                                paint.anti_alias = true;
                                let sk_stroke = SkiaStroke {
                                    width: (st.thickness_dip * ppp).max(0.5),
                                    ..Default::default()
                                };
                                pixmap.stroke_path(
                                    &path,
                                    &paint,
                                    &sk_stroke,
                                    Transform::identity(),
                                    None,
                                );
                            }
                        }
                    }
                    MaskShape::Line { from, to, stroke } => {
                        let unified = if is_recognition {
                            &style.line_stroke
                        } else {
                            &Stroke::DEFAULT
                        };
                        let st = resolve_stroke(stroke.as_ref(), unified, is_recognition, style);
                        let mut pb = PathBuilder::new();
                        pb.move_to(px(from.x), py(from.y));
                        pb.line_to(px(to.x), py(to.y));
                        if let Some(path) = pb.finish() {
                            let mut paint = Paint::default();
                            paint.set_color(skia_color(st.color));
                            paint.anti_alias = true;
                            let sk_stroke = SkiaStroke {
                                width: (st.thickness_dip * ppp).max(0.5),
                                line_cap: LineCap::Round,
                                ..Default::default()
                            };
                            pixmap.stroke_path(
                                &path,
                                &paint,
                                &sk_stroke,
                                Transform::identity(),
                                None,
                            );
                        }
                    }
                    MaskShape::Text {
                        text,
                        origin,
                        style: ts,
                    } => {
                        if text.is_empty() {
                            continue;
                        }
                        self.draw_text(
                            pixmap,
                            text,
                            px(origin.x),
                            py(origin.y),
                            ts.as_ref(),
                            style,
                            sx,
                        );
                    }
                }
            }
        }
    }

    /// 渲染为 Win32 `UpdateLayeredWindow` 所需的 premultiplied BGRA8 缓冲，
    /// 复用 `cache` 内的 `Pixmap`（仅尺寸变化时重新分配）。
    pub fn render_premultiplied_bgra_cached(
        &self,
        snap: &MaskSnapshot,
        size: PxSize,
        cache: &mut ReusablePixmap,
        dst: &mut [u8],
    ) -> Result<(), MaskError> {
        self.render_premultiplied_bgra_with_metrics(snap, snap.metrics, size, cache, dst)
    }

    /// 使用指定 `metrics` 渲染为 premultiplied BGRA8 缓冲；无可见图元时直接清零目标缓冲，
    /// 跳过整画布 `Pixmap::fill` 与 RGBA→BGRA 拷贝。
    pub fn render_premultiplied_bgra_with_metrics(
        &self,
        snap: &MaskSnapshot,
        metrics: MaskMetrics,
        size: PxSize,
        cache: &mut ReusablePixmap,
        dst: &mut [u8],
    ) -> Result<(), MaskError> {
        let w = size.w.max(1);
        let h = size.h.max(1);
        let expected_len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| MaskError::Render(format!("buffer size overflow for {w}x{h}")))?;
        if dst.len() < expected_len {
            return Err(MaskError::Render(format!(
                "dst buffer too small: {} < {}",
                dst.len(),
                expected_len
            )));
        }
        if !has_visible_shapes(snap) {
            dst[..expected_len].fill(0);
            return Ok(());
        }
        let need_new = cache
            .inner
            .as_ref()
            .is_none_or(|p| p.width() != w || p.height() != h);
        if need_new {
            let p = Pixmap::new(w, h)
                .ok_or_else(|| MaskError::Render(format!("allocate pixmap {w}x{h} failed")))?;
            cache.inner = Some(p);
        }
        let pixmap = cache.inner.as_mut().expect("just initialized");
        self.render_into_pixmap_with_metrics(snap, metrics, pixmap);
        let src = pixmap.data();
        for (s, d) in src.chunks_exact(4).zip(dst[..src.len()].chunks_exact_mut(4)) {
            let a = s[3];
            d[0] = s[2].min(a); // B
            d[1] = s[1].min(a); // G
            d[2] = s[0].min(a); // R
            d[3] = a; // A
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        pixmap: &mut Pixmap,
        text: &str,
        origin_x: f32,
        origin_y: f32,
        ts: Option<&TextStyle>,
        style: &MaskStyle,
        scale_factor: f32,
    ) {
        let font_size_px = ts
            .and_then(|t| t.font_size_px)
            .unwrap_or(style.text_font_size_px)
            .max(1.0)
            * scale_factor;
        let px_scale = PxScale::from(font_size_px);
        let scaled = self.font.as_scaled(px_scale);
        let ascent = scaled.ascent();
        let line_h = (scaled.ascent() - scaled.descent()).max(font_size_px);
        let fg = ts.and_then(|t| t.fg).unwrap_or(style.text_color);

        // Layout glyphs across lines (supporting '\n')
        let mut glyphs = Vec::with_capacity(text.len());
        let mut max_w = 0.0f32;
        let mut cur_y = origin_y + ascent;
        let mut line_count = 0usize;
        for line in text.split('\n') {
            let mut cur_x = origin_x;
            let mut prev_id = None;
            for ch in line.chars() {
                let id = scaled.glyph_id(ch);
                if let Some(prev) = prev_id {
                    cur_x += scaled.kern(prev, id);
                }
                glyphs.push(id.with_scale_and_position(px_scale, point(cur_x, cur_y)));
                cur_x += scaled.h_advance(id);
                prev_id = Some(id);
            }
            max_w = max_w.max(cur_x - origin_x);
            cur_y += line_h + scaled.line_gap().max(2.0);
            line_count += 1;
        }
        let total_h = if line_count == 0 {
            line_h
        } else {
            line_count as f32 * line_h
                + (line_count.saturating_sub(1) as f32) * scaled.line_gap().max(2.0)
        };

        // Optional rounded badge background (C# 6/26, 2/26, 5/26 ratios + subtle crisp hairline)
        let has_bg = ts.and_then(|t| t.bg).is_some();
        if let Some(bg) = ts.and_then(|t| t.bg) {
            let pad_x = (font_size_px * crate::csharp::BADGE_PADDING_X_RATIO).max(5.0);
            let pad_y = (font_size_px * crate::csharp::BADGE_PADDING_Y_RATIO).max(2.5);
            let radius = (font_size_px * crate::csharp::BADGE_RADIUS_RATIO).max(4.0);
            if let Some(path) = build_rounded_rect_path(
                origin_x - pad_x,
                origin_y - pad_y,
                max_w + 2.0 * pad_x,
                total_h + 2.0 * pad_y,
                radius,
            ) {
                let mut paint = Paint::default();
                paint.set_color(skia_color(bg));
                paint.anti_alias = true;
                pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);

                let mut border_paint = Paint::default();
                border_paint.set_color(Color::from_rgba8(255, 255, 255, 42));
                border_paint.anti_alias = true;
                let border_stroke = SkiaStroke {
                    width: 1.0,
                    ..Default::default()
                };
                pixmap.stroke_path(&path, &border_paint, &border_stroke, Transform::identity(), None);
            }
        }

        // Rasterize and alpha-blend glyphs onto premultiplied RGBA8 pixmap.
        // When no badge background is present, add a crisp 1px dark drop shadow so text stays legible on bright snow/sky.
        let pw = pixmap.width() as i32;
        let ph = pixmap.height() as i32;
        let data = pixmap.data_mut();
        let fg_a = fg.a as f32 / 255.0;
        let fg_r = fg.r as f32;
        let fg_g = fg.g as f32;
        let fg_b = fg.b as f32;
        let draw_shadow = !has_bg && (fg.r as u16 + fg.g as u16 + fg.b as u16) > 180;
        let shadow_a = 0.72 * fg_a;

        let blend_px = |data: &mut [u8], px_x: i32, px_y: i32, sr_base: f32, sg_base: f32, sb_base: f32, sa: f32| {
            if sa <= 0.001 || px_x < 0 || px_y < 0 || px_x >= pw || px_y >= ph {
                return;
            }
            let idx = ((px_y * pw + px_x) * 4) as usize;
            let inv_sa = 1.0 - sa;
            let sr = sr_base * sa;
            let sg = sg_base * sa;
            let sb = sb_base * sa;
            let out_r = (sr + data[idx] as f32 * inv_sa).clamp(0.0, 255.0);
            let out_g = (sg + data[idx + 1] as f32 * inv_sa).clamp(0.0, 255.0);
            let out_b = (sb + data[idx + 2] as f32 * inv_sa).clamp(0.0, 255.0);
            let out_a = (sa * 255.0 + data[idx + 3] as f32 * inv_sa).clamp(0.0, 255.0);
            data[idx] = out_r.min(out_a) as u8;
            data[idx + 1] = out_g.min(out_a) as u8;
            data[idx + 2] = out_b.min(out_a) as u8;
            data[idx + 3] = out_a as u8;
        };

        for g in glyphs {
            let Some(outlined) = self.font.outline_glyph(g) else {
                continue;
            };
            let bb = outlined.px_bounds();
            let min_x = bb.min.x.floor() as i32;
            let min_y = bb.min.y.floor() as i32;
            if draw_shadow {
                outlined.draw(|gx, gy, cov| {
                    let sa = (cov.clamp(0.0, 1.0) * shadow_a).clamp(0.0, 1.0);
                    blend_px(data, min_x + gx as i32 + 1, min_y + gy as i32 + 1, 6.0, 10.0, 18.0, sa);
                });
            }
            outlined.draw(|gx, gy, cov| {
                let sa = (cov.clamp(0.0, 1.0) * fg_a).clamp(0.0, 1.0);
                blend_px(data, min_x + gx as i32, min_y + gy as i32, fg_r, fg_g, fg_b, sa);
            });
        }
    }
}

/// 离屏渲染 → [`OffscreenImage`]（RGBA8/BGRA8 + PNG）。
pub fn render_offscreen(
    snap: &MaskSnapshot,
    size: PxSize,
    format: PxFormat,
) -> Result<OffscreenImage, MaskError> {
    let renderer = SoftwareMaskRenderer::new();
    let mut snap2 = snap.clone();
    snap2.target = size;
    let w = size.w.max(1);
    let h = size.h.max(1);
    let pixmap = renderer.render_to_pixmap(&snap2, PxSize::new(w, h))?;

    // Un-premultiply for straight RGBA8 (and PNG)
    let src = pixmap.data();
    let mut straight_rgba = vec![0u8; src.len()];
    for (s, d) in src.chunks_exact(4).zip(straight_rgba.chunks_exact_mut(4)) {
        let a = s[3];
        if a == 0 {
            d.copy_from_slice(&[0, 0, 0, 0]);
        } else if a == 255 {
            d.copy_from_slice(s);
        } else {
            let af = a as f32 / 255.0;
            d[0] = (s[0] as f32 / af).min(255.0) as u8;
            d[1] = (s[1] as f32 / af).min(255.0) as u8;
            d[2] = (s[2] as f32 / af).min(255.0) as u8;
            d[3] = a;
        }
    }

    let img = image::RgbaImage::from_raw(w, h, straight_rgba.clone())
        .ok_or_else(|| MaskError::Image("RgbaImage::from_raw".into()))?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| MaskError::Image(format!("png: {e}")))?;

    let mut out_bytes = straight_rgba;
    if format == PxFormat::Bgra8 {
        for px in out_bytes.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
    }

    Ok(OffscreenImage {
        width: w,
        height: h,
        rgba: out_bytes,
        png,
    })
}

impl crate::MaskRenderer for SoftwareMaskRenderer {
    fn render_offscreen(
        &mut self,
        snap: &MaskSnapshot,
        size: PxSize,
        target_format: PxFormat,
    ) -> Result<OffscreenImage, MaskError> {
        render_offscreen(snap, size, target_format)
    }
}
