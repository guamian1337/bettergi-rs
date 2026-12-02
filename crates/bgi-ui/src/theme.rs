use egui::{Color32, CornerRadius, Margin, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2};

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
    /// 12 · 分组之间
    pub const L: f32 = 12.0;
    /// 16 · 区块之间
    pub const XL: f32 = 16.0;
    /// 24 · 页面级分隔
    pub const XXL: f32 = 24.0;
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
            bg_canvas: Color32::from_rgb(15, 19, 28),
            bg_sidebar: Color32::from_rgb(20, 25, 36),
            bg_topbar: Color32::from_rgb(20, 25, 36),
            bg_card: Color32::from_rgb(25, 32, 46),
            bg_card_alt: Color32::from_rgb(31, 40, 58),
            bg_input: Color32::from_rgb(17, 22, 32),
            bg_hover: Color32::from_rgb(39, 50, 72),
            border_subtle: Color32::from_rgb(44, 54, 76),
            border_strong: Color32::from_rgb(64, 79, 110),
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
            bg_canvas: Color32::from_rgb(235, 239, 245),
            bg_sidebar: Color32::from_rgb(248, 250, 252),
            bg_topbar: Color32::from_rgb(255, 255, 255),
            bg_card: Color32::from_rgb(255, 255, 255),
            bg_card_alt: Color32::from_rgb(241, 245, 249),
            bg_input: Color32::from_rgb(255, 255, 255),
            bg_hover: Color32::from_rgb(226, 232, 240),
            border_subtle: Color32::from_rgb(215, 223, 235),
            border_strong: Color32::from_rgb(196, 208, 224),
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

pub fn card_frame(ctx: &egui::Context) -> egui::Frame {
    let p = palette(ctx);
    let frame = egui::Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border_subtle))
        .corner_radius(CornerRadius::same(radius::CARD))
        .inner_margin(Margin::symmetric(PAD_CARD.0, PAD_CARD.1));
    // 浅色主题里 `#FFF` 卡片与 `#EBEFF5` 画布的明度差很小，只靠 1px 描边分不开层级，
    // 补一层极浅投影；深色主题本身对比够，不需要（投影在深色上反而发脏）。
    if p.dark {
        frame
    } else {
        frame.shadow(egui::epaint::Shadow {
            offset: [0, 1],
            blur: 3,
            spread: 0,
            color: Color32::from_black_alpha(12),
        })
    }
}

pub fn card_alt_frame(ctx: &egui::Context) -> egui::Frame {
    let p = palette(ctx);
    let frame = egui::Frame::new()
        .fill(p.bg_card_alt)
        .stroke(Stroke::new(1.0, p.border_subtle))
        .corner_radius(CornerRadius::same(radius::BLOCK))
        .inner_margin(Margin::symmetric(PAD_CARD_ALT.0, PAD_CARD_ALT.1));
    if p.dark {
        frame
    } else {
        frame.shadow(egui::epaint::Shadow {
            offset: [0, 1],
            blur: 2,
            spread: 0,
            color: Color32::from_black_alpha(10),
        })
    }
}

pub fn accent_card_frame(ctx: &egui::Context, accent: Color32) -> egui::Frame {
    let p = palette(ctx);
    egui::Frame::new()
        .fill(p.soft_tint(accent))
        .stroke(Stroke::new(1.0, p.border_tint(accent)))
        .corner_radius(CornerRadius::same(radius::CARD))
        .inner_margin(Margin::symmetric(PAD_CARD.0, PAD_CARD.1))
}

pub fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add_contents(ui);
    });
}

pub fn card_alt(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_alt_frame(ui.ctx()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add_contents(ui);
    });
}

pub fn accent_card(ui: &mut egui::Ui, accent: Color32, add_contents: impl FnOnce(&mut egui::Ui)) {
    accent_card_frame(ui.ctx(), accent).show(ui, |ui| {
        ui.set_width(ui.available_width());
        add_contents(ui);
    });
}

pub fn section_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    let p = palette(ui.ctx());
    card(ui, |ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).size(text::TITLE).strong().color(p.text_primary));
            if !subtitle.is_empty() {
                ui.label(RichText::new(subtitle).size(text::BODY).color(p.text_secondary));
            }
        });
        ui.add_space(space::M);
        hairline_divider(ui);
        ui.add_space(space::M);
        add_contents(ui);
    });
}

pub fn card_title(ui: &mut egui::Ui, title: &str) {
    let p = palette(ui.ctx());
    ui.label(RichText::new(title).size(text::TITLE).strong().color(p.text_primary));
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(8, 2))
        .show(ui, |ui| {
            // 必须截断而不是换行：窄窗口下 `ui.label` 会把每个字折成一行，
            // 徽标会变成一根竖着的字条（真机 800px 逻辑宽度下出现过）。
            ui.add(
                egui::Label::new(RichText::new(text).size(text::BODY).color(fg))
                    .truncate()
                    .selectable(false),
            )
            .on_hover_text(text);
        });
}

pub fn keycap_badge(ui: &mut egui::Ui, text: &str) {
    let p = palette(ui.ctx());
    egui::Frame::new()
        .fill(p.bg_card_alt)
        .stroke(Stroke::new(1.0, p.border_strong))
        .corner_radius(CornerRadius::same(5))
        .inner_margin(Margin::symmetric(8, 3))
        .show(ui, |ui| {
            ui.label(
                RichText::new(text)
                    .monospace()
                    .size(text::BODY)
                    .strong()
                    .color(p.accent_sky),
            );
        });
}

pub fn status_pill(ui: &mut egui::Ui, dot_color: Color32, text: &str) {
    status_pill_fit(ui, dot_color, text, f32::INFINITY);
}

/// 同 [`status_pill`]，但限制最大宽度并截断文本（画中画这类窄窗口用）。
pub fn status_pill_fit(ui: &mut egui::Ui, dot_color: Color32, text: &str, max_w: f32) {
    let p = palette(ui.ctx());
    egui::Frame::new()
        .fill(p.soft_tint(dot_color))
        .stroke(Stroke::new(1.0, p.border_tint(dot_color)))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.set_max_width(max_w.max(60.0));
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 3.6, dot_color);
                ui.add(
                    egui::Label::new(RichText::new(text).size(text::BODY).color(p.text_primary))
                        .truncate(),
                )
                .on_hover_text(text);
            });
        });
}

pub fn primary_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong()).fill(ACCENT_BLUE)
}

pub fn success_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong()).fill(ACCENT_GREEN_BTN)
}

pub fn danger_button(label: &str) -> egui::Button<'_> {
    egui::Button::new(RichText::new(label).color(Color32::WHITE).strong()).fill(ACCENT_RED)
}

pub fn subtle_button<'a>(ctx: &egui::Context, label: &'a str) -> egui::Button<'a> {
    let p = palette(ctx);
    egui::Button::new(RichText::new(label).color(p.text_primary))
        .fill(p.bg_card_alt)
        .stroke(Stroke::new(1.0, p.border_subtle))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavIcon {
    Home,
    OneDragon,
    Triggers,
    Tasks,
    ScriptGroup,
    Scripts,
    Pathing,
    Capture,
    Input,
    Logs,
    Settings,
    Repo,
}

fn paint_nav_icon(painter: &egui::Painter, rect: Rect, icon: NavIcon, color: Color32) {
    let c = rect.center();
    let r = rect.width().min(rect.height()) * 0.42;
    let stroke = Stroke::new(1.5, color);
    match icon {
        NavIcon::Home => {
            let roof = [
                Pos2::new(c.x, c.y - r),
                Pos2::new(c.x + r, c.y - r * 0.1),
                Pos2::new(c.x - r, c.y - r * 0.1),
            ];
            painter.line_segment([roof[2], roof[0]], stroke);
            painter.line_segment([roof[0], roof[1]], stroke);
            let body = Rect::from_min_max(
                Pos2::new(c.x - r * 0.65, c.y - r * 0.1),
                Pos2::new(c.x + r * 0.65, c.y + r * 0.85),
            );
            painter.rect_stroke(body, CornerRadius::same(1), stroke, StrokeKind::Middle);
        }
        NavIcon::OneDragon => {
            for (dy, w) in [(-r * 0.55, r * 0.9), (0.0, r * 0.9), (r * 0.55, r * 0.55)] {
                painter.line_segment(
                    [Pos2::new(c.x - r * 0.85, c.y + dy), Pos2::new(c.x + w, c.y + dy)],
                    stroke,
                );
            }
            painter.circle_filled(Pos2::new(c.x + r * 0.78, c.y + r * 0.55), 2.0, color);
        }
        NavIcon::Triggers => {
            let pts = [
                Pos2::new(c.x + r * 0.15, c.y - r * 0.9),
                Pos2::new(c.x - r * 0.55, c.y + r * 0.08),
                Pos2::new(c.x + r * 0.05, c.y + r * 0.08),
                Pos2::new(c.x - r * 0.15, c.y + r * 0.9),
                Pos2::new(c.x + r * 0.58, c.y - r * 0.08),
                Pos2::new(c.x - r * 0.02, c.y - r * 0.08),
            ];
            for i in 0..pts.len() - 1 {
                painter.line_segment([pts[i], pts[i + 1]], stroke);
            }
        }
        NavIcon::Tasks => {
            let box_rect = Rect::from_center_size(c, Vec2::splat(r * 1.65));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.4, c.y), Pos2::new(c.x - r * 0.1, c.y + r * 0.35)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.1, c.y + r * 0.35), Pos2::new(c.x + r * 0.45, c.y - r * 0.3)],
                stroke,
            );
        }
        NavIcon::ScriptGroup => {
            let r1 = Rect::from_min_max(
                Pos2::new(c.x - r * 0.85, c.y - r * 0.75),
                Pos2::new(c.x + r * 0.4, c.y + r * 0.45),
            );
            let r2 = Rect::from_min_max(
                Pos2::new(c.x - r * 0.35, c.y - r * 0.3),
                Pos2::new(c.x + r * 0.85, c.y + r * 0.85),
            );
            painter.rect_stroke(r1, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.rect_stroke(r2, CornerRadius::same(2), stroke, StrokeKind::Middle);
        }
        NavIcon::Scripts => {
            painter.line_segment(
                [Pos2::new(c.x - r * 0.35, c.y - r * 0.45), Pos2::new(c.x - r * 0.8, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.8, c.y), Pos2::new(c.x - r * 0.35, c.y + r * 0.45)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.35, c.y - r * 0.45), Pos2::new(c.x + r * 0.8, c.y)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.8, c.y), Pos2::new(c.x + r * 0.35, c.y + r * 0.45)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.15, c.y - r * 0.6), Pos2::new(c.x - r * 0.15, c.y + r * 0.6)],
                stroke,
            );
        }
        NavIcon::Pathing => {
            painter.circle_stroke(Pos2::new(c.x - r * 0.45, c.y + r * 0.45), 2.3, stroke);
            painter.circle_stroke(Pos2::new(c.x + r * 0.45, c.y - r * 0.45), 2.3, stroke);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.25, c.y + r * 0.25), Pos2::new(c.x + r * 0.25, c.y - r * 0.25)],
                stroke,
            );
        }
        NavIcon::Capture => {
            let box_rect = Rect::from_center_size(c, Vec2::new(r * 1.8, r * 1.35));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.circle_stroke(c, r * 0.32, stroke);
        }
        NavIcon::Input => {
            let box_rect = Rect::from_center_size(c, Vec2::new(r * 1.85, r * 1.25));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.45, c.y + r * 0.25), Pos2::new(c.x + r * 0.45, c.y + r * 0.25)],
                stroke,
            );
        }
        NavIcon::Logs => {
            for dy in [-r * 0.5, 0.0, r * 0.5] {
                painter.line_segment(
                    [Pos2::new(c.x - r * 0.75, c.y + dy), Pos2::new(c.x + r * 0.75, c.y + dy)],
                    stroke,
                );
            }
        }
        NavIcon::Settings => {
            painter.circle_stroke(c, r * 0.72, stroke);
            painter.circle_filled(c, r * 0.22, color);
        }
        NavIcon::Repo => {
            let box_rect = Rect::from_center_size(c, Vec2::new(r * 1.75, r * 1.45));
            painter.rect_stroke(box_rect, CornerRadius::same(2), stroke, StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x - r * 0.85, c.y - r * 0.25), Pos2::new(c.x + r * 0.85, c.y - r * 0.25)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x, c.y - r * 0.05), Pos2::new(c.x, c.y + r * 0.45)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x - r * 0.25, c.y + r * 0.2), Pos2::new(c.x, c.y + r * 0.48)],
                stroke,
            );
            painter.line_segment(
                [Pos2::new(c.x + r * 0.25, c.y + r * 0.2), Pos2::new(c.x, c.y + r * 0.48)],
                stroke,
            );
        }
    }
}

pub fn nav_button(
    ui: &mut egui::Ui,
    selected: bool,
    icon: NavIcon,
    label: &str,
    badge_text: Option<&str>,
    active_dot: Option<Color32>,
) -> egui::Response {
    let p = palette(ui.ctx());
    let desired = Vec2::new(ui.available_width(), 34.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            Color32::from_rgba_unmultiplied(
                p.accent_blue.r(),
                p.accent_blue.g(),
                p.accent_blue.b(),
                if p.dark { 46 } else { 26 },
            )
        } else if resp.hovered() {
            p.bg_hover
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(7), fill);
        if selected {
            let bar = Rect::from_min_size(
                Pos2::new(rect.min.x + 2.0, rect.min.y + 7.0),
                Vec2::new(3.0, rect.height() - 14.0),
            );
            ui.painter().rect_filled(bar, CornerRadius::same(2), p.accent_blue);
        }
        let text_color = if selected {
            if p.dark { p.text_primary } else { p.accent_blue }
        } else if resp.hovered() {
            p.text_primary
        } else {
            p.text_secondary
        };

        let icon_rect = Rect::from_center_size(
            Pos2::new(rect.min.x + 19.0, rect.center().y),
            Vec2::splat(14.0),
        );
        paint_nav_icon(ui.painter(), icon_rect, icon, text_color);

        ui.painter().text(
            Pos2::new(rect.min.x + 33.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(13.5),
            text_color,
        );

        let mut right_x = rect.max.x - 10.0;
        if let Some(dot) = active_dot {
            ui.painter()
                .circle_filled(Pos2::new(right_x - 3.0, rect.center().y), 3.2, dot);
            right_x -= 12.0;
        }
        if let Some(btext) = badge_text {
            // 按字符数估宽：`str::len()` 是字节数，CJK 徽标（如「启用」）会被算宽一倍
            let chars = btext.chars().count() as f32;
            let bw = (chars * 6.5 + 10.0).max(24.0);
            let badge_rect = Rect::from_center_size(
                Pos2::new(right_x - bw * 0.5, rect.center().y),
                Vec2::new(bw, 17.0),
            );
            ui.painter()
                .rect_filled(badge_rect, CornerRadius::same(8), p.bg_card_alt);
            ui.painter().text(
                badge_rect.center(),
                egui::Align2::CENTER_CENTER,
                btext,
                egui::FontId::proportional(10.5),
                p.text_secondary,
            );
        }
    }
    // 自绘控件默认没有 AccessKit 节点：屏幕阅读器读不到，kittest 的 `get_by_label` 也点不到
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, ui.is_enabled(), selected, label)
    });
    resp
}

pub fn segmented_tabs<T: Copy + PartialEq>(
    ui: &mut egui::Ui,
    current: &mut T,
    items: &[(T, &str)],
) -> bool {
    let p = palette(ui.ctx());
    let mut changed = false;
    egui::Frame::new()
        .fill(p.bg_card_alt)
        .stroke(Stroke::new(1.0, p.border_subtle))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::same(4))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                for &(val, label) in items {
                    let selected = *current == val;
                    let btn = if selected {
                        egui::Button::new(RichText::new(label).size(text::UI).strong().color(Color32::WHITE))
                            .fill(p.accent_blue)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6))
                    } else {
                        egui::Button::new(RichText::new(label).size(text::UI).color(p.text_secondary))
                            .fill(Color32::TRANSPARENT)
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(6))
                    };
                    if ui.add(btn).clicked() && !selected {
                        *current = val;
                        changed = true;
                    }
                }
            });
        });
    changed
}

pub fn expander_card(
    ui: &mut egui::Ui,
    title: &str,
    subtitle: &str,
    enabled: bool,
    toggle_val: Option<&mut bool>,
    expanded: &mut bool,
    details: impl FnOnce(&mut egui::Ui),
) -> bool {
    let p = palette(ui.ctx());
    let mut toggled = false;
    card(ui, |ui| {
        // 右侧控件必须先预留宽度：水平布局里的副标题默认按内在宽度延伸、不换行，
        // 一旦它吃掉整行，`right_to_left` 只能拿到 0 宽，按钮会从行右缘起画盖住文字，
        // 开关也会被挤出卡片（长副标题的卡片尤其明显）。
        let row_w = ui.available_width();
        let gap = 8.0;
        let btn_w = 84.0;
        let toggle_w = if toggle_val.is_some() { 44.0 } else { 0.0 };
        let right_w = btn_w + if toggle_val.is_some() { gap + toggle_w } else { 0.0 };
        let text_w = (row_w - 20.0 - 8.0 - right_w - 10.0).max(140.0);

        ui.horizontal(|ui| {
            let (chev_rect, chev_resp) =
                ui.allocate_exact_size(Vec2::splat(20.0), egui::Sense::click());
            if ui.is_rect_visible(chev_rect) {
                let c = chev_rect.center();
                let s = Stroke::new(1.6, p.text_secondary);
                if *expanded {
                    ui.painter().line_segment(
                        [Pos2::new(c.x - 4.0, c.y - 2.0), Pos2::new(c.x, c.y + 3.0)],
                        s,
                    );
                    ui.painter().line_segment(
                        [Pos2::new(c.x, c.y + 3.0), Pos2::new(c.x + 4.0, c.y - 2.0)],
                        s,
                    );
                } else {
                    ui.painter().line_segment(
                        [Pos2::new(c.x - 2.0, c.y - 4.0), Pos2::new(c.x + 3.0, c.y)],
                        s,
                    );
                    ui.painter().line_segment(
                        [Pos2::new(c.x + 3.0, c.y), Pos2::new(c.x - 2.0, c.y + 4.0)],
                        s,
                    );
                }
            }
            if chev_resp.clicked() {
                *expanded = !*expanded;
            }

            ui.vertical(|ui| {
                ui.set_max_width(text_w);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.add(
                    egui::Label::new(
                        RichText::new(title).size(text::TITLE).strong().color(p.text_primary),
                    )
                    .truncate(),
                )
                .on_hover_text(title);
                if !subtitle.is_empty() {
                    // 允许多行：副标题是这条触发器的能力说明，截断后用户就不知道它做什么了。
                    ui.add(
                        egui::Label::new(
                            RichText::new(subtitle).size(text::BODY).color(p.text_secondary),
                        )
                        .wrap(),
                    );
                }
            });

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if let Some(val) = toggle_val {
                    let resp = ui
                        .add_enabled_ui(enabled, |ui| toggle_switch(ui, val))
                        .inner;
                    if resp.changed() {
                        toggled = true;
                    }
                    ui.add_space(6.0);
                }
                let exp_text = if *expanded { "收起设置" } else { "展开设置" };
                if ui.add(subtle_button(ui.ctx(), exp_text)).clicked() {
                    *expanded = !*expanded;
                }
            });
        });

        if *expanded {
            ui.add_space(8.0);
            hairline_divider(ui);
            ui.add_space(8.0);
            details(ui);
        }
    });
    toggled
}

pub fn metric_tile(
    ui: &mut egui::Ui,
    label: &str,
    value: &str,
    sub: &str,
    accent: Color32,
) {
    let p = palette(ui.ctx());
    egui::Frame::new()
        .fill(p.bg_card)
        .stroke(Stroke::new(1.0, p.border_subtle))
        .corner_radius(CornerRadius::same(radius::CARD))
        .inner_margin(Margin::symmetric(PAD_CARD.0, PAD_CARD.1))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (bar_rect, _) =
                    ui.allocate_exact_size(Vec2::new(3.5, 40.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(bar_rect, CornerRadius::same(2), accent);
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.label(RichText::new(label).size(text::BODY).color(p.text_muted));
                    ui.label(RichText::new(value).size(text::DISPLAY).strong().color(p.text_primary));
                    if !sub.is_empty() {
                        ui.label(RichText::new(sub).size(text::BODY).color(p.text_secondary));
                    }
                });
            });
        });
}

pub fn empty_state(ui: &mut egui::Ui, title: &str, desc: &str) {
    let p = palette(ui.ctx());
    card(ui, |ui| {
        ui.vertical_centered(|ui| {
            ui.add_space(16.0);
            ui.label(RichText::new(title).size(text::TITLE).strong().color(p.text_secondary));
            if !desc.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(desc).size(text::BODY).color(p.text_muted));
            }
            ui.add_space(16.0);
        });
    });
}

pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
    let p = palette(ui.ctx());
    let desired_size = Vec2::new(42.0, 22.0);
    let (rect, mut response) = ui.allocate_exact_size(desired_size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, "")
    });

    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let enabled = ui.is_enabled();
        let radius = rect.height() * 0.5;
        let track_fill = if !enabled {
            if *on {
                p.soft_tint(p.accent_blue)
            } else {
                p.bg_card_alt
            }
        } else if *on {
            if response.hovered() {
                p.accent_sky
            } else {
                p.accent_blue
            }
        } else if response.hovered() {
            p.bg_hover
        } else if p.dark {
            Color32::from_rgb(40, 49, 66)
        } else {
            Color32::from_rgb(203, 213, 225)
        };

        let border_color = if *on {
            p.border_tint(p.accent_blue)
        } else {
            p.border_subtle
        };

        ui.painter().rect(
            rect,
            CornerRadius::same(radius as u8),
            track_fill,
            Stroke::new(1.0, border_color),
            StrokeKind::Middle,
        );

        let circle_x = egui::lerp((rect.min.x + radius)..=(rect.max.x - radius), how_on);
        let center = Pos2::new(circle_x, rect.center().y);
        let thumb_color = if enabled {
            Color32::WHITE
        } else {
            Color32::from_rgb(180, 190, 205)
        };
        ui.painter()
            .circle_filled(center, radius - 3.5, thumb_color);
    }

    response
}

pub fn hairline_divider(ui: &mut egui::Ui) {
    let p = palette(ui.ctx());
    let available = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available, 1.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, p.border_subtle);
    }
}

/// 列表容器：一个卡片包住多行，行与行靠 1px 分隔线区隔。
///
/// 替代「每行一张 `card_alt`」的写法：后者每行一圈边框 + 每行一个间距，
/// 行高随内容浮动，看上去像一堆便签而不是一个列表。
pub fn list_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_frame(ui.ctx()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.spacing_mut().item_spacing.y = 0.0;
        add_contents(ui);
    });
}

/// 列表行：等高、整行 hover 高亮、底部分隔线；左侧自适应、右侧动作列固定宽。
///
/// `last = true` 时不画分隔线（最后一行贴着卡片圆角）。
pub fn list_row(
    ui: &mut egui::Ui,
    right_w: f32,
    last: bool,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) -> egui::Response {
    let p = palette(ui.ctx());
    let full_w = ui.available_width();
    let row_h = size::LIST_ROW_H;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(full_w, row_h), egui::Sense::hover());

    if resp.hovered() && ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(radius::BLOCK), p.bg_hover);
    }

    let inner = rect.shrink2(Vec2::new(size::ROW_PAD_X, 6.0));
    // 两个子区域用显式 rect，不用 `allocate_ui_with_layout`：后者按内容实际宽度
    // 推进光标，左侧文字短时右侧动作列会跟着左移，永远贴不到行尾。
    let left_w = (inner.width() - right_w - space::M).max(80.0);
    let left_rect =
        egui::Rect::from_min_size(inner.min, Vec2::new(left_w, inner.height()));
    let mut left_ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(left_rect)
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    left_ui.spacing_mut().item_spacing.x = space::S;
    left(&mut left_ui);

    if right_w > 0.0 {
        let right_rect = egui::Rect::from_min_size(
            Pos2::new(inner.right() - right_w, inner.min.y),
            Vec2::new(right_w, inner.height()),
        );
        let mut right_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(right_rect)
                .layout(egui::Layout::right_to_left(egui::Align::Center)),
        );
        right_ui.spacing_mut().item_spacing.x = space::S;
        right(&mut right_ui);
    }

    if !last && ui.is_rect_visible(rect) {
        let y = rect.bottom();
        ui.painter().line_segment(
            [
                Pos2::new(rect.left() + size::ROW_PAD_X, y),
                Pos2::new(rect.right() - size::ROW_PAD_X, y),
            ],
            Stroke::new(1.0, p.border_subtle),
        );
    }
    resp
}

/// 列表行的两行文本（主标题 + 次要说明），主标题截断、说明截断并保留 hover 全文。
pub fn list_row_text(ui: &mut egui::Ui, title: &str, desc: &str, desc_color: Color32) {
    let p = palette(ui.ctx());
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.add(
        egui::Label::new(RichText::new(title).size(text::UI).color(p.text_primary)).truncate(),
    )
    .on_hover_text(title);
    if !desc.is_empty() {
        ui.add(
            egui::Label::new(RichText::new(desc).size(text::BODY).color(desc_color)).truncate(),
        )
        .on_hover_text(desc);
    }
}

/// 工具栏：左侧筛选区、右侧主操作区。
///
/// 与「一行平铺所有按钮」的区别：主操作与次要操作有固定位置，窗口变窄时
/// 左侧筛选先换行，右侧操作不会被挤成碎片。
pub fn toolbar(
    ui: &mut egui::Ui,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    let narrow = ui.available_width() < 760.0;
    if narrow {
        ui.horizontal_wrapped(|ui| left(ui));
        ui.add_space(space::S);
        ui.horizontal_wrapped(|ui| right(ui));
    } else {
        ui.horizontal(|ui| {
            left(ui);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
        });
    }
}

/// 工具栏里的竖分隔线（左右两组操作之间的视觉停顿）。
pub fn toolbar_sep(ui: &mut egui::Ui) {
    let p = palette(ui.ctx());
    let h = 18.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(9.0, h), egui::Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment(
        [
            Pos2::new(x, rect.center().y - h / 2.0 + 2.0),
            Pos2::new(x, rect.center().y + h / 2.0 - 2.0),
        ],
        Stroke::new(1.0, p.border_subtle),
    );
}

pub fn setting_row(ui: &mut egui::Ui, title: &str, desc: &str, right: impl FnOnce(&mut egui::Ui)) {
    let p = palette(ui.ctx());
    // 窄窗口下「左标题 / 右控件」会互相挤压：标题被压成多行、开关被压成一条缝。
    // 宽度不足时改成上下排布（标题在上、控件左对齐在下），控件永远拿得到可用宽度。
    if ui.available_width() < 460.0 {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            ui.label(RichText::new(title).size(text::UI).color(p.text_primary));
            if !desc.is_empty() {
                ui.label(RichText::new(desc).size(text::BODY).color(p.text_muted));
            }
            ui.add_space(2.0);
            ui.horizontal(|ui| right(ui));
        });
        return;
    }
    ui.horizontal(|ui| {
        // 给右侧控件保底 220px，避免长描述把控件挤没
        let left_max = (ui.available_width() - size::CONTROL_MIN_W).max(160.0);
        ui.allocate_ui_with_layout(
            Vec2::new(left_max, 0.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                ui.set_max_width(left_max);
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(RichText::new(title).size(text::UI).color(p.text_primary));
                if !desc.is_empty() {
                    ui.label(RichText::new(desc).size(text::BODY).color(p.text_muted));
                }
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

pub fn responsive_columns_with<C>(
    ui: &mut egui::Ui,
    breakpoint: f32,
    state: &mut C,
    left: impl FnOnce(&mut egui::Ui, &mut C),
    right: impl FnOnce(&mut egui::Ui, &mut C),
) {
    if ui.available_width() >= breakpoint {
        let mut left_fn = Some(left);
        let mut right_fn = Some(right);
        ui.columns(2, |cols| {
            let (c0, c1) = cols.split_at_mut(1);
            if let Some(f) = left_fn.take() {
                f(&mut c0[0], state);
            }
            if let Some(f) = right_fn.take() {
                f(&mut c1[0], state);
            }
        });
    } else {
        left(ui, state);
        ui.add_space(8.0);
        right(ui, state);
    }
}

pub fn split_row(
    ui: &mut egui::Ui,
    right_reserve_w: f32,
    left: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    let total_w = ui.available_width();
    let left_w = (total_w - right_reserve_w - 8.0).max(80.0);
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(
            Vec2::new(left_w, 0.0),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.set_max_width(left_w);
                left(ui);
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}
