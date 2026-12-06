mod widgets;
pub use widgets::*;

use egui::{Color32, CornerRadius, Margin, Stroke, Vec2};

/// 主按钮/选中态填充：白字在其上 4.7:1（#3B82F6 只有 3.7:1，12.5px 正文不达 AA）
pub const ACCENT_BLUE: Color32 = Color32::from_rgb(37, 99, 235);
/// 成功按钮填充：白字 5.0:1（#16A34A 只有 3.1:1）
pub const ACCENT_GREEN_BTN: Color32 = Color32::from_rgb(21, 128, 61);
pub const ACCENT_RED: Color32 = Color32::from_rgb(220, 56, 56);

/// 设计 token —— 全站排版尺度的唯一来源。
///
/// 页面里不要再写 `12.0` / `add_space(7.0)` 这类魔法数字：取值一旦分散，
/// 节奏就没有规律，用户看到的“这里紧那里松”本质是尺度不统一。
pub mod space {
    /// 4 · 行内元素之间
    pub const XS: f32 = 4.0;
    /// 6 · 紧凑控件之间
    pub const S: f32 = 6.0;
    /// 8 · 控件与说明之间、卡片之间
    pub const M: f32 = 8.0;
}

/// 字号尺度：5 档，够用且能形成层级。
pub mod text {
    /// 11 · 徽标、单位、辅助说明
    pub const CAPTION: f32 = 11.0;
    /// 12 · 正文、列表副标题
    pub const BODY: f32 = 12.0;
    /// 13 · 控件、按钮、列表主文本
    pub const UI: f32 = 13.0;
    /// 15 · 卡片/区块标题
    pub const TITLE: f32 = 15.0;
    /// 18 · 指标数字
    pub const DISPLAY: f32 = 18.0;
}

/// 圆角：只保留两档，外层卡片 8、内层块 6。
pub mod radius {
    pub const CARD: u8 = 8;
    pub const BLOCK: u8 = 6;
}

/// 常用尺寸。
pub mod size {
    /// 列表行高：两行文字（13 + 12）加 12 上下留白
    pub const LIST_ROW_H: f32 = 46.0;
    /// 设置页右侧控件保底宽度
    pub const CONTROL_MIN_W: f32 = 220.0;
    /// 列表行左右内缩
    pub const ROW_PAD_X: f32 = 12.0;
}

/// 卡片内边距（水平, 垂直）。
pub const PAD_CARD: (i8, i8) = (12, 10);
pub const PAD_CARD_ALT: (i8, i8) = (10, 8);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub dark: bool,
    pub bg_canvas: Color32,
    #[allow(dead_code)]
    pub bg_sidebar: Color32,
    pub bg_topbar: Color32,
    pub bg_card: Color32,
    pub bg_card_alt: Color32,
    pub bg_input: Color32,
    pub bg_hover: Color32,
    pub border_subtle: Color32,
    pub border_strong: Color32,
    pub text_primary: Color32,
    pub text_secondary: Color32,
    pub text_muted: Color32,
    pub accent_blue: Color32,
    pub accent_sky: Color32,
    pub accent_green: Color32,
    pub accent_amber: Color32,
    pub accent_red: Color32,
    pub accent_purple: Color32,
}

impl Palette {
    pub const fn dark() -> Self {
        Self {
            dark: true,
            bg_canvas: Color32::from_rgb(16, 20, 29),
            bg_sidebar: Color32::from_rgb(21, 26, 37),
            bg_topbar: Color32::from_rgb(21, 26, 37),
            bg_card: Color32::from_rgb(25, 31, 44),
            bg_card_alt: Color32::from_rgb(31, 39, 55),
            bg_input: Color32::from_rgb(17, 22, 32),
            bg_hover: Color32::from_rgb(39, 49, 70),
            border_subtle: Color32::from_rgb(41, 50, 69),
            border_strong: Color32::from_rgb(58, 71, 98),
            text_primary: Color32::from_rgb(238, 242, 248),
            text_secondary: Color32::from_rgb(148, 163, 184),
            text_muted: Color32::from_rgb(100, 116, 139),
            accent_blue: Color32::from_rgb(37, 99, 235),
            accent_sky: Color32::from_rgb(56, 189, 248),
            accent_green: Color32::from_rgb(34, 197, 94),
            accent_amber: Color32::from_rgb(245, 158, 11),
            accent_red: Color32::from_rgb(220, 56, 56),
            accent_purple: Color32::from_rgb(168, 85, 247),
        }
    }

    pub const fn light() -> Self {
        Self {
            dark: false,
            bg_canvas: Color32::from_rgb(245, 247, 250),
            bg_sidebar: Color32::from_rgb(255, 255, 255),
            bg_topbar: Color32::from_rgb(255, 255, 255),
            bg_card: Color32::from_rgb(255, 255, 255),
            bg_card_alt: Color32::from_rgb(248, 250, 252),
            bg_input: Color32::from_rgb(255, 255, 255),
            bg_hover: Color32::from_rgb(236, 241, 248),
            border_subtle: Color32::from_rgb(228, 233, 242),
            border_strong: Color32::from_rgb(203, 213, 225),
            text_primary: Color32::from_rgb(15, 23, 42),
            text_secondary: Color32::from_rgb(71, 85, 105),
            text_muted: Color32::from_rgb(100, 116, 139),
            accent_blue: Color32::from_rgb(37, 99, 235),
            accent_sky: Color32::from_rgb(14, 165, 233),
            accent_green: Color32::from_rgb(21, 128, 61),
            accent_amber: Color32::from_rgb(180, 83, 9),
            accent_red: Color32::from_rgb(220, 38, 38),
            accent_purple: Color32::from_rgb(147, 51, 234),
        }
    }

    pub fn error_text(self) -> Color32 {
        if self.dark {
            Color32::from_rgb(248, 113, 113)
        } else {
            Color32::from_rgb(185, 28, 28)
        }
    }

    pub fn soft_tint(self, accent: Color32) -> Color32 {
        let alpha = if self.dark { 26 } else { 22 };
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha)
    }

    pub fn border_tint(self, accent: Color32) -> Color32 {
        let alpha = if self.dark { 115 } else { 95 };
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), alpha)
    }
}

pub fn palette(ctx: &egui::Context) -> Palette {
    if ctx.theme() == egui::Theme::Dark {
        Palette::dark()
    } else {
        Palette::light()
    }
}

pub fn apply_theme(ctx: &egui::Context) {
    apply_theme_mode(ctx, ThemeMode::Dark);
}

pub fn apply_theme_mode(ctx: &egui::Context, mode: ThemeMode) {
    let (egui_theme, pal, mut visuals) = match mode {
        ThemeMode::Dark => (egui::Theme::Dark, Palette::dark(), egui::Visuals::dark()),
        ThemeMode::Light => (egui::Theme::Light, Palette::light(), egui::Visuals::light()),
    };

    ctx.set_theme(egui_theme);
    ctx.style_mut_of(egui_theme, |style| {
        style.spacing.item_spacing = Vec2::new(6.0, 6.0);
        style.spacing.button_padding = Vec2::new(9.0, 4.0);
        style.spacing.window_margin = Margin::same(10);
        style.spacing.interact_size.y = 24.0;
        // 滚动条：floating 让轨道透明、只在悬停时出现；foreground_color=false 让手柄取
        // `widgets.*.bg_fill`——否则取 `fg_stroke.color`，在深色主题下会画出一根近白实心条。
        style.spacing.scroll.floating = true;
        style.spacing.scroll.foreground_color = false;
        style.spacing.scroll.bar_width = 8.0;
        style.spacing.scroll.bar_inner_margin = 2.0;

        visuals.override_text_color = Some(pal.text_primary);
        visuals.panel_fill = pal.bg_canvas;
        visuals.window_fill = pal.bg_card;
        visuals.extreme_bg_color = pal.bg_input;
        visuals.faint_bg_color = pal.bg_card_alt;
        visuals.code_bg_color = pal.bg_card_alt;
        visuals.warn_fg_color = pal.accent_amber;
        visuals.error_fg_color = pal.error_text();
        visuals.window_corner_radius = CornerRadius::same(10);
        visuals.menu_corner_radius = CornerRadius::same(8);
        visuals.window_stroke = Stroke::new(1.0, pal.border_subtle);
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(
            pal.accent_blue.r(),
            pal.accent_blue.g(),
            pal.accent_blue.b(),
            if pal.dark { 85 } else { 42 },
        );
        visuals.selection.stroke = Stroke::new(1.0, pal.accent_blue);
        visuals.slider_trailing_fill = true;

        visuals.widgets.noninteractive.bg_fill = pal.bg_card;
        visuals.widgets.noninteractive.weak_bg_fill = pal.bg_card;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, pal.border_subtle);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, pal.text_secondary);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

        if pal.dark {
            visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 48, 68);
            visuals.widgets.inactive.bg_fill = Color32::from_rgb(44, 55, 78);
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(58, 71, 98));
            visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_primary);

            visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(51, 65, 92);
            visuals.widgets.hovered.bg_fill = Color32::from_rgb(58, 74, 104);
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_sky);
            visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);

            visuals.widgets.active.weak_bg_fill = Color32::from_rgb(41, 82, 150);
            visuals.widgets.active.bg_fill = pal.accent_blue;
            visuals.widgets.active.bg_stroke = Stroke::new(1.0, pal.accent_sky);
            visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);

            visuals.widgets.open.weak_bg_fill = Color32::from_rgb(38, 48, 68);
            visuals.widgets.open.bg_fill = pal.bg_card_alt;
            visuals.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent_blue);
            visuals.widgets.open.fg_stroke = Stroke::new(1.0, pal.text_primary);
        } else {
            visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(241, 245, 249);
            visuals.widgets.inactive.bg_fill = Color32::from_rgb(226, 232, 240);
            visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, pal.border_strong);
            visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, pal.text_primary);

            visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(226, 232, 240);
            visuals.widgets.hovered.bg_fill = Color32::from_rgb(219, 234, 254);
            visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, pal.accent_blue);
            visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, pal.text_primary);

            visuals.widgets.active.weak_bg_fill = Color32::from_rgb(191, 219, 254);
            visuals.widgets.active.bg_fill = pal.accent_blue;
            visuals.widgets.active.bg_stroke = Stroke::new(1.0, pal.accent_blue);
            visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);

            visuals.widgets.open.weak_bg_fill = Color32::from_rgb(241, 245, 249);
            visuals.widgets.open.bg_fill = pal.bg_card_alt;
            visuals.widgets.open.bg_stroke = Stroke::new(1.0, pal.accent_blue);
            visuals.widgets.open.fg_stroke = Stroke::new(1.0, pal.text_primary);
        }

        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
        visuals.widgets.active.corner_radius = CornerRadius::same(6);
        visuals.widgets.open.corner_radius = CornerRadius::same(6);

        style.visuals = visuals;
    });
}
