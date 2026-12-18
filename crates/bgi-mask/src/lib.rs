//! `bgi-mask` —— 遮罩/overlay 的**纯数据模型 + 业务侧 sink + 渲染后端抽象**。
//!
//! 设计对齐 C# `BetterGenshinImpact.Core.Mask`：
//! - `MaskWindowDrawingModels` → [`MaskShape`] / [`Stroke`] / [`TextStyle`] / [`MaskKind`] /
//!   [`MaskGroup`] / [`MaskStyle`] / [`MaskEntry`] / [`MaskSnapshot`]
//! - `MaskWindowDrawingStyle` → [`MaskStyle`]（`OverrideRecognitionStroke`, `Recognition` vs `Feature`）
//! - `IMaskWindowDrawingBoard` + `MaskWindowDrawingBoard` + `NullMaskWindowDrawingBoard`
//!   → [`MaskSink`] + [`MaskDrawingBoard`] + [`NullMaskSink`]
//! - `MaskWindowDrawingBoardExtensions.Scope` → [`MaskScope`]
//! - `IMaskWindowSnapshotSource` → [`MaskDrawingBoard::snapshot`]
//! - `IMaskWindowHost` → [`MaskWindowHost`]（`GameWindowState`/`MaskWindowState`）
//! - `MaskWindowLayerMetrics` → [`MaskMetrics`]
//!
//! **坐标统一“游戏捕获区域物理像素”**（与截图 `Mat`/`bgi-cv` 像素一致；C# 注释）。
//! `thickness` 为 DIP（C# `MaskWindowDrawingStroke.Thickness`），`font_size_px` 为捕获像素。
//! 渲染时 `pixel_to_unit = 1 / (pixels_per_point * asset_scale)`，`pixels_per_point`（C# `PixelsPerDip`）单独给。
//!
//! **业务线程只写不等待 UI**（C#：线程安全，`Set` 拷贝一份，空=`Clear`，内容相同 no-op，
//! `version+1`，UI 合并重绘）。渲染后端见 `software` feature 的 `software` 模块。

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// `Rgba` 颜色（0..=255）。C# `System.Windows.Media.Color`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }
    pub const TRANSPARENT: Self = Self::new(0, 0, 0, 0);
    pub const RED: Self = Self::new(255, 0, 0, 255); // C# `MaskWindowDrawingStyle.DefaultStroke` Red
    pub const BLACK: Self = Self::new(0, 0, 0, 255); // C# `Default` text Black
    pub const WHITE: Self = Self::new(255, 255, 255, 255);
    pub const LIME_GREEN: Self = Self::new(50, 205, 50, 255); // C# AvatarRecognition `_targetPen` LimeGreen
    pub fn premultiplied(self) -> [u8; 4] {
        let a = self.a as u32;
        [
            ((self.r as u32 * a + 127) / 255) as u8,
            ((self.g as u32 * a + 127) / 255) as u8,
            ((self.b as u32 * a + 127) / 255) as u8,
            self.a,
        ]
    }
}

/// `Pt` 像素坐标。C# `System.Windows.Point`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct Pt {
    pub x: f32,
    pub y: f32,
}
impl Pt {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// `RectPx` 像素矩形。C# `System.Windows.Rect` / `OpenCvSharp.Rect`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct RectPx {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl RectPx {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn is_empty(&self) -> bool {
        self.w <= 0.0 || self.h <= 0.0
    }
}

/// `PxSize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PxSize {
    pub w: u32,
    pub h: u32,
}
impl PxSize {
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }
}

/// `Stroke`. C# `MaskWindowDrawingStroke`（Thickness 为 DIP）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stroke {
    pub color: Rgba,
    pub thickness_dip: f32,
}
impl Stroke {
    pub const fn new(color: Rgba, thickness_dip: f32) -> Self {
        Self {
            color,
            thickness_dip,
        }
    }
    pub const DEFAULT: Self = Self::new(Rgba::RED, 2.0); // C# `DefaultStroke`
}

/// `TextStyle`. C# `MaskWindowDrawingTextStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Default)]
pub struct TextStyle {
    pub fg: Option<Rgba>,
    pub font_size_px: Option<f32>,
    pub bg: Option<Rgba>, // 不为空时在文字下方绘制圆角底色（C# Background）
    pub numeric: bool,    // C# Numeric（Fgi）
}

/// `MaskShape`. C# `MaskWindowDrawingShape`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum MaskShape {
    Rect {
        bounds: RectPx,
        stroke: Option<Stroke>,
    }, // C# MaskWindowDrawingRect
    FilledRect {
        bounds: RectPx,
        fill: Option<Rgba>,
        stroke: Option<Stroke>,
        corner_radius_dip: f32,
    },
    Circle {
        center: Pt,
        radius_px: f32,
        fill: Option<Rgba>,
        stroke: Option<Stroke>,
    },
    Line {
        from: Pt,
        to: Pt,
        stroke: Option<Stroke>,
    }, // C# MaskWindowDrawingLine
    Text {
        text: String,
        origin: Pt,
        style: Option<TextStyle>,
    }, // C# MaskWindowDrawingText
}

/// `MaskKind`. C# `MaskWindowDrawingKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum MaskKind {
    #[default]
    Recognition, // 识别结果：受 show_recognition + OverrideRecognitionStroke 控制
    Feature, // 功能提示：遮罩可见就显示，使用图形自带样式
}

/// `MaskGroup`. C# `MaskWindowDrawingGroup`（name 整体替换；隐式转 string）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MaskGroup {
    pub name: String,
    pub kind: MaskKind,
    #[serde(default)]
    pub z_index: i32,
}
impl MaskGroup {
    pub fn recognition(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: MaskKind::Recognition,
            z_index: 0,
        }
    }
    pub fn feature(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            kind: MaskKind::Feature,
            z_index: 0,
        }
    }
    pub fn with_z_index(mut self, z_index: i32) -> Self {
        self.z_index = z_index;
        self
    }
}
impl From<&str> for MaskGroup {
    fn from(name: &str) -> Self {
        Self::recognition(name)
    }
}
impl From<String> for MaskGroup {
    fn from(name: String) -> Self {
        Self::recognition(name)
    }
}

/// `MaskStyle`. C# `MaskWindowDrawingStyle`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MaskStyle {
    pub override_recognition_stroke: bool,
    pub rect_stroke: Stroke,
    pub line_stroke: Stroke,
    pub text_color: Rgba,
    pub text_font_size_px: f32, // C# TextFontSize（捕获像素）
}
impl Default for MaskStyle {
    fn default() -> Self {
        Self {
            override_recognition_stroke: false,
            rect_stroke: Stroke::DEFAULT,
            line_stroke: Stroke::DEFAULT,
            text_color: Rgba::BLACK,
            text_font_size_px: 36.0, // C# `MaskWindowDrawingStyle.Default`
        }
    }
}

/// `MaskEntry`. C# `MaskWindowDrawingEntry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaskEntry {
    pub group: MaskGroup,
    pub shapes: Vec<MaskShape>,
}

/// `MaskMetrics`. C# `MaskWindowLayerMetrics`（PixelToUnitX/Y + PixelsPerDip）。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct MaskMetrics {
    pub pixel_to_unit_x: f32,
    pub pixel_to_unit_y: f32,
    pub pixels_per_point: f32, // C# PixelsPerDip
    pub asset_scale: f32,      // bgi `asset_scale`
}
impl Default for MaskMetrics {
    fn default() -> Self {
        Self {
            pixel_to_unit_x: 1.0,
            pixel_to_unit_y: 1.0,
            pixels_per_point: 1.0,
            asset_scale: 1.0,
        }
    }
}

/// `MaskSnapshot`. C# `MaskWindowDrawingSnapshot`（不可变，version，空=Empty）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MaskSnapshot {
    pub version: u64,
    pub entries: Vec<MaskEntry>,
    pub style: MaskStyle,
    pub show_recognition: bool,
    pub metrics: MaskMetrics,
    pub target: PxSize,
}
impl Default for MaskSnapshot {
    fn default() -> Self {
        Self::empty()
    }
}
impl MaskSnapshot {
    pub fn empty() -> Self {
        Self {
            version: 0,
            entries: Vec::new(),
            style: MaskStyle::default(),
            show_recognition: true,
            metrics: MaskMetrics::default(),
            target: PxSize::new(1, 1),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// `MaskSink`. C# `IMaskWindowDrawingBoard`（线程安全，只写不等待，何时重绘由遮罩决定）。
pub trait MaskSink: Send + Sync {
    /// 整组替换。`shapes` 空等价 `clear`；内容相同不做任何事。（C# `Set`）
    fn set(&self, group: MaskGroup, shapes: Vec<MaskShape>);
    /// C# `Clear`.
    fn clear(&self, group: &MaskGroup);
    /// C# `ClearAll`.
    fn clear_all(&self);
    /// `set` 单 shape。C# `Set(group, shape)` 扩展。
    fn set_one(&self, group: MaskGroup, shape: MaskShape) {
        self.set(group, vec![shape]);
    }
    /// C# `Scope(group)`.
    fn scope(&self, group: MaskGroup) -> MaskScope<'_>
    where
        Self: Sized,
    {
        MaskScope {
            sink: self,
            group,
            disposed: false,
        }
    }
}

/// `NullMaskSink`. C# `NullMaskWindowDrawingBoard`.
#[derive(Debug, Default, Clone, Copy)]
pub struct NullMaskSink;
impl MaskSink for NullMaskSink {
    fn set(&self, _g: MaskGroup, _s: Vec<MaskShape>) {}
    fn clear(&self, _g: &MaskGroup) {}
    fn clear_all(&self) {}
}

/// `MaskScope`. C# `MaskWindowDrawingScope`（Dispose 清除该分组）。
pub struct MaskScope<'a> {
    sink: &'a dyn MaskSink,
    group: MaskGroup,
    disposed: bool,
}
impl MaskScope<'_> {
    pub fn clear(mut self) {
        if !self.disposed {
            self.disposed = true;
            self.sink.clear(&self.group);
        }
    }
}
impl Drop for MaskScope<'_> {
    fn drop(&mut self) {
        if !self.disposed {
            self.sink.clear(&self.group);
        }
    }
}

type Waker = Arc<dyn Fn() + Send + Sync>;

/// `MaskDrawingBoard`. C# `MaskWindowDrawingBoard`（`IMaskWindowSnapshotSource`）。
impl std::fmt::Debug for MaskDrawingBoard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MaskDrawingBoard")
            .field("version", &self.version())
            .field("entries", &self.snapshot().entries.len())
            .finish()
    }
}
///
/// 业务线程写不可变 `Arc<MaskSnapshot>`；`version+1`；`Set` 拷贝一份；空=clear；内容相同 no-op；
/// 变化后 `wake()` 合并重绘（C# `Changed` + waker / `WM_APP_REPAINT`）。`snapshot()` `Volatile.Read`。
pub struct MaskDrawingBoard {
    inner: std::sync::Mutex<Arc<MaskSnapshot>>,
    waker: std::sync::Mutex<Option<Waker>>,
}
impl Default for MaskDrawingBoard {
    fn default() -> Self {
        Self::new()
    }
}
impl MaskDrawingBoard {
    pub fn new() -> Self {
        Self {
            inner: std::sync::Mutex::new(Arc::new(MaskSnapshot::empty())),
            waker: std::sync::Mutex::new(None),
        }
    }
    /// `IMaskWindowSnapshotSource.Current`. C# `MaskWindowDrawingSnapshot`.
    pub fn snapshot(&self) -> Arc<MaskSnapshot> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
    pub fn version(&self) -> u64 {
        self.snapshot().version
    }
    /// 设置 `waker`（UI 线程 `PostMessageW(WM_APP_REPAINT)` / `egui::request_repaint`）。
    pub fn set_waker(&self, waker: Option<Waker>) {
        *self.waker.lock().unwrap_or_else(|e| e.into_inner()) = waker;
    }
    fn wake(&self) {
        if let Some(w) = self.waker.lock().unwrap_or_else(|e| e.into_inner()).clone() {
            w();
        }
    }
    /// `f` 返回 `true` 表示实际变化；`version+1`；`waker`。返回是否 published。
    fn publish(&self, f: impl FnOnce(&mut MaskSnapshot) -> bool) -> bool {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let cur = guard.clone();
        let mut next = (*cur).clone();
        let changed = f(&mut next);
        if !changed {
            return false;
        }
        next.version = cur.version.wrapping_add(1);
        *guard = Arc::new(next);
        drop(guard);
        self.wake();
        true
    }
    /// 设置样式/开关后重绘。
    pub fn set_style(&self, style: MaskStyle) -> bool {
        self.publish(|s| {
            if s.style == style {
                return false;
            }
            s.style = style;
            true
        })
    }
    pub fn set_show_recognition(&self, show: bool) -> bool {
        self.publish(|s| {
            if s.show_recognition == show {
                return false;
            }
            s.show_recognition = show;
            true
        })
    }
    pub fn set_metrics(&self, metrics: MaskMetrics, target: PxSize) -> bool {
        self.publish(|s| {
            if s.metrics == metrics && s.target == target {
                return false;
            }
            s.metrics = metrics;
            s.target = target;
            true
        })
    }
    /// 按 `(kind, prefix)` 原子清理同前缀的遮罩组（如 `combat.`、`script.`、`JsMask_`）。
    pub fn clear_prefix(&self, kind: MaskKind, prefix: &str) -> bool {
        self.publish(|s| {
            let before = s.entries.len();
            s.entries
                .retain(|e| !(e.group.kind == kind && e.group.name.starts_with(prefix)));
            s.entries.len() != before
        })
    }
}

impl MaskSink for MaskDrawingBoard {
    fn set(&self, group: MaskGroup, shapes: Vec<MaskShape>) {
        if shapes.is_empty() {
            self.clear(&group);
            return;
        }
        // C# 拷贝一份，调用方之后再修改原列表也不会影响已存的内容
        let copy = shapes.clone();
        self.publish(|s| {
            if let Some(existing) = s
                .entries
                .iter()
                .find(|e| e.group.kind == group.kind && e.group.name == group.name)
            {
                if existing.group == group && existing.shapes == copy {
                    return false; // no-op：内容相同，C# SequenceEqual
                }
            }
            s.entries
                .retain(|e| !(e.group.kind == group.kind && e.group.name == group.name));
            s.entries.push(MaskEntry {
                group: group.clone(),
                shapes: copy.clone(),
            });
            s.entries.sort_by(|a, b| {
                (a.group.z_index, a.group.kind as u8, a.group.name.as_str()).cmp(&(
                    b.group.z_index,
                    b.group.kind as u8,
                    b.group.name.as_str(),
                ))
            });
            true
        });
    }
    fn clear(&self, group: &MaskGroup) {
        let kind = group.kind;
        let name = group.name.clone();
        self.publish(|s| {
            let before = s.entries.len();
            s.entries
                .retain(|e| !(e.group.kind == kind && e.group.name == name));
            s.entries.len() != before
        });
    }
    fn clear_all(&self) {
        self.publish(|s| {
            if s.entries.is_empty() {
                return false;
            }
            s.entries.clear();
            true
        });
    }
}

/// `GameWindowState`. C# `IMaskWindowHost.GameWindowState`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GameWindowState {
    pub is_capturing: bool,
    pub is_active: bool,
    pub is_minimized: bool,
    pub is_foreground_owned_by_bettergi_or_game: bool,
    pub bounds: RectPxI32, // screen physical px; None 表示本次不更新位置
    pub has_bounds: bool,
}
/// `RECT` physical px.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct RectPxI32 {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// `MaskWindowState`. C# `IMaskWindowHost.MaskWindowState`.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct MaskWindowState {
    pub is_visible: bool,
    pub bounds_dip: RectPx, // C# `System.Windows.Rect` DIP
}

/// `MaskWindowHost`. C# `IMaskWindowHost`。
pub trait MaskWindowHost {
    fn attach(&mut self, game_hwnd: i64); // nint gameHandle
    fn detach(&mut self);
    fn close(&mut self);
    fn report_game_window(&mut self, state: GameWindowState); // 每帧可调、去重、立即返回
    fn state(&self) -> MaskWindowState;
}

// ===================== tiny-skia + ab_glyph 软件渲染后端 =====================

#[cfg(feature = "software")]
pub mod software;

/// `MaskError`.
#[derive(Debug, thiserror::Error)]
pub enum MaskError {
    #[error("wgpu: {0}")]
    Wgpu(String),
    #[error("offscreen readback: {0}")]
    Readback(String),
    #[error("fonts: {0}")]
    Fonts(String),
    #[error("window: {0}")]
    Window(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("serde: {0}")]
    Serde(#[from] serde_json::Error),
    #[error("image: {0}")]
    Image(String),
    #[error("render: {0}")]
    Render(String),
}

/// `OffscreenImage`. `image::RgbaImage` + PNG。
#[derive(Debug, Clone)]
pub struct OffscreenImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>, // tight RGBA8, premultiplied? false
    pub png: Vec<u8>,
}
impl OffscreenImage {
    /// `image::RgbaImage`.
    #[cfg(feature = "software")]
    pub fn to_rgba_image(&self) -> image::RgbaImage {
        image::RgbaImage::from_raw(self.width, self.height, self.rgba.clone()).unwrap_or_default()
    }
    pub fn save_png(&self, path: impl AsRef<std::path::Path>) -> Result<(), MaskError> {
        std::fs::write(path, &self.png)?;
        Ok(())
    }
}

/// `MaskRenderer`. **离屏强制**。
pub trait MaskRenderer {
    fn render_offscreen(
        &mut self,
        snap: &MaskSnapshot,
        size: PxSize,
        target_format: PxFormat,
    ) -> Result<OffscreenImage, MaskError>;
}

/// `PxFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PxFormat {
    Rgba8,
    Bgra8,
}

/// `RenderTarget`. 窗口 vs 离屏。
pub enum RenderTarget {
    /// `wgpu::Surface` 窗口（方案 A1）。renderer 内部处理 `get_current_texture`。
    Window,
    /// `wgpu::TextureView` 离屏（`COPY_SRC` + readback 由调用方/`render_offscreen` 负责）。
    Offscreen,
}

/// C# `MaskWindowLayerMetrics` / `MaskWindowDrawingLayer` 常量。
pub mod csharp {
    /// C# `MaskWindowDrawingStyle.DefaultStroke` = `(Red, 2)`.
    pub const DEFAULT_STROKE_THICKNESS_DIP: f32 = 2.0;
    /// C# `MaskWindowDrawingStyle.Default` text = `(Black, 36)`.
    pub const DEFAULT_TEXT_FONT_SIZE_PX: f32 = 36.0;
    /// C# `MaskWindowConfig.DefaultOverlayWindowBackgroundColor` `#01000000`.
    pub const OVERLAY_WINDOW_BACKGROUND: Rgba = Rgba::new(0, 0, 0, 1);
    /// C# `MaskWindowConfig.DefaultTransparentColor` `#00000000`.
    pub const TRANSPARENT_COLOR: Rgba = Rgba::TRANSPARENT;
    /// C# `MaskWindowConfig.DefaultPanelBorderColor` `#33000000`.
    pub const PANEL_BORDER_COLOR: Rgba = Rgba::new(0, 0, 0, 51);
    /// C# `MaskWindowConfig.DefaultRecognitionStrokeColor` Red.
    pub const RECOGNITION_STROKE_COLOR: Rgba = Rgba::RED;
    /// C# `MaskWindowConfig.DefaultRecognitionTextColor` Black.
    pub const RECOGNITION_TEXT_COLOR: Rgba = Rgba::BLACK;
    /// C# `MaskWindowDrawingLayer` text badge ratios (26 base; 6/2/5).
    pub const BADGE_BASE: f32 = 26.0;
    pub const BADGE_PADDING_X_RATIO: f32 = 6.0 / 26.0;
    pub const BADGE_PADDING_Y_RATIO: f32 = 2.0 / 26.0;
    pub const BADGE_RADIUS_RATIO: f32 = 5.0 / 26.0;
    /// C# `MaskWindowConfig.MinCrosshairLineWidth` .. `MaxCrosshair*`.
    pub const MIN_CROSSHAIR_LINE_WIDTH: i32 = 1;
    pub const MAX_CROSSHAIR_LINE_WIDTH: i32 = 100;
    pub const MIN_CROSSHAIR_SIZE: i32 = 1;
    pub const MAX_CROSSHAIR_SIZE: i32 = 1000;
    pub const MIN_CROSSHAIR_GAP: i32 = 0;
    pub const MAX_CROSSHAIR_GAP: i32 = 1000;
    /// `MaskWindowConfig.DefaultOverlayMonoFontFamily`.
    pub const DEFAULT_OVERLAY_MONO_FONT_FAMILY: &str =
        "Cascadia Mono, Consolas, Courier New, monospace, MiSans";
    /// C# `MaskWindowDrawingLayer.MaxCacheSize` = 256.
    pub const PEN_BRUSH_CACHE_MAX: usize = 256;
    /// bgi `BASE_WIDTH/HEIGHT`, `INDEX_MATCH_THRESHOLD`, `P_MATCH_THRESHOLD`, `ARROW_BINARY_THRESHOLD`,
    /// `INDEX_VERTICAL_DISTANCE`, `GRASS_DEW_OFFSET`, `CLASSIFY_CONFIDENCE`, `QIN_OR_COSTUME_CONFIDENCE`.
    pub const BASE_WIDTH: i32 = 1920;
    pub const BASE_HEIGHT: i32 = 1080;
    pub const INDEX_MATCH_THRESHOLD: f64 = 0.8;
    pub const P_MATCH_THRESHOLD: f64 = 0.785;
    pub const ARROW_BINARY_THRESHOLD: u8 = 200;
    pub const INDEX_VERTICAL_DISTANCE: f64 = 96.0;
    pub const GRASS_DEW_OFFSET: i32 = 14;
    pub const CLASSIFY_CONFIDENCE: f32 = 0.7;
    pub const QIN_OR_COSTUME_CONFIDENCE: f32 = 0.51;
    /// C# `AvatarRecognition` `_targetPen` LimeGreen, 2.
    pub const TARGET_PEN_COLOR: Rgba = Rgba::LIME_GREEN;
    pub const TARGET_PEN_THICKNESS_DIP: f32 = 2.0;

    use super::Rgba;
}

/// `asset_scale`. C# `SystemInfo.AssetScale` / bgi `asset_scale`: `min(w/1920, h/1080, 1.0)`.
pub fn asset_scale(width: i32, height: i32) -> f32 {
    if width <= 0 || height <= 0 {
        return 0.0;
    }
    (width as f32 / 1920.0).min(height as f32 / 1080.0).min(1.0)
}

/// `csharp_trunc`. C# `(int)value`.
pub fn csharp_trunc(v: f32) -> i32 {
    v.trunc() as i32
}

/// `csharp_scale`. `(int)(value * scale)`.
pub fn csharp_scale(v: f32, scale: f32) -> i32 {
    csharp_trunc(v * scale)
}

#[cfg(test)]
mod tests;
