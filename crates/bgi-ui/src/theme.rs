use egui::{Color32, CornerRadius, Margin, RichText, Stroke, Vec2};

pub const BG_CANVAS: Color32 = Color32::from_rgb(15, 19, 28);
pub const BG_SIDEBAR: Color32 = Color32::from_rgb(20, 25, 36);
pub const BG_TOPBAR: Color32 = Color32::from_rgb(20, 25, 36);
pub const BG_CARD: Color32 = Color32::from_rgb(25, 32, 46);
pub const BG_CARD_ALT: Color32 = Color32::from_rgb(30, 38, 55);
pub const BG_INPUT: Color32 = Color32::from_rgb(17, 22, 32);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(44, 54, 76);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 242, 248);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(148, 163, 184);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(100, 116, 139);

pub const ACCENT_BLUE: Color32 = Color32::from_rgb(59, 130, 246);
pub const ACCENT_SKY: Color32 = Color32::from_rgb(56, 189, 248);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(34, 197, 94);
pub const ACCENT_GREEN_BTN: Color32 = Color32::from_rgb(22, 163, 74);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 158, 11);
pub const ACCENT_RED: Color32 = Color32::from_rgb(220, 56, 56);
pub const ACCENT_PURPLE: Color32 = Color32::from_rgb(168, 85, 247);

pub fn apply_theme(ctx: &egui::Context) {
    ctx.set_theme(egui::Theme::Dark);
    ctx.style_mut_of(egui::Theme::Dark, |style| {
        style.spacing.item_spacing = Vec2::new(8.0, 7.0);
        style.spacing.button_padding = Vec2::new(11.0, 5.5);
        style.spacing.window_margin = Margin::same(12);

        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(TEXT_PRIMARY);
        visuals.panel_fill = BG_CANVAS;
        visuals.window_fill = BG_CARD;
        visuals.extreme_bg_color = BG_INPUT;
        visuals.faint_bg_color = BG_CARD_ALT;
        visuals.code_bg_color = BG_CARD_ALT;
        visuals.warn_fg_color = ACCENT_AMBER;
        visuals.error_fg_color = Color32::from_rgb(248, 113, 113);
        visuals.window_corner_radius = CornerRadius::same(10);
        visuals.menu_corner_radius = CornerRadius::same(8);
        visuals.window_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(59, 130, 246, 85);
        visuals.selection.stroke = Stroke::new(1.0, ACCENT_SKY);
        visuals.slider_trailing_fill = true;

        visuals.widgets.noninteractive.bg_fill = BG_CARD;
        visuals.widgets.noninteractive.weak_bg_fill = BG_CARD;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_SECONDARY);
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

        visuals.widgets.inactive.weak_bg_fill = Color32::from_rgb(38, 48, 68);
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(44, 55, 78);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(58, 71, 98));
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

        visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(51, 65, 92);
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(58, 74, 104);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_SKY);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.5, Color32::WHITE);
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

        visuals.widgets.active.weak_bg_fill = Color32::from_rgb(41, 82, 150);
        visuals.widgets.active.bg_fill = ACCENT_BLUE;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT_SKY);
        visuals.widgets.active.fg_stroke = Stroke::new(1.5, Color32::WHITE);
        visuals.widgets.active.corner_radius = CornerRadius::same(6);

        visuals.widgets.open.weak_bg_fill = Color32::from_rgb(38, 48, 68);
        visuals.widgets.open.bg_fill = BG_CARD_ALT;
        visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_BLUE);
        visuals.widgets.open.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.open.corner_radius = CornerRadius::same(6);

        style.visuals = visuals;
    });
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::new()
        .fill(BG_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 9))
}

pub fn accent_card_frame(accent: Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            accent.r(),
            accent.g(),
            accent.b(),
            22,
        ))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 120),
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(14, 11))
}

pub fn card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    card_frame().show(ui, add_contents);
}

pub fn accent_card(ui: &mut egui::Ui, accent: Color32, add_contents: impl FnOnce(&mut egui::Ui)) {
    accent_card_frame(accent).show(ui, add_contents);
}

pub fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.vertical(|ui| {
        ui.label(RichText::new(title).size(20.0).strong().color(TEXT_PRIMARY));
        if !subtitle.is_empty() {
            ui.label(RichText::new(subtitle).size(12.5).color(TEXT_SECONDARY));
        }
    });
    ui.add_space(6.0);
}

pub fn card_title(ui: &mut egui::Ui, title: &str) {
    ui.label(RichText::new(title).size(14.5).strong().color(TEXT_PRIMARY));
}

pub fn badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(11.5).color(fg));
        });
}

pub fn status_pill(ui: &mut egui::Ui, dot_color: Color32, text: &str) {
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            dot_color.r(),
            dot_color.g(),
            dot_color.b(),
            24,
        ))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(dot_color.r(), dot_color.g(), dot_color.b(), 95),
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(10, 3))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(8.0), egui::Sense::hover());
                ui.painter().circle_filled(rect.center(), 3.8, dot_color);
                ui.label(RichText::new(text).size(12.5).color(TEXT_PRIMARY));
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

pub fn nav_button(ui: &mut egui::Ui, selected: bool, label: &str) -> egui::Response {
    let desired = Vec2::new(ui.available_width(), 34.0);
    let (rect, resp) = ui.allocate_exact_size(desired, egui::Sense::click());
    if ui.is_rect_visible(rect) {
        let fill = if selected {
            Color32::from_rgba_unmultiplied(59, 130, 246, 46)
        } else if resp.hovered() {
            Color32::from_rgb(32, 40, 56)
        } else {
            Color32::TRANSPARENT
        };
        ui.painter().rect_filled(rect, CornerRadius::same(6), fill);
        if selected {
            let bar = egui::Rect::from_min_size(
                egui::pos2(rect.min.x + 2.0, rect.min.y + 7.0),
                Vec2::new(3.0, rect.height() - 14.0),
            );
            ui.painter()
                .rect_filled(bar, CornerRadius::same(2), ACCENT_SKY);
        }
        let text_color = if selected {
            TEXT_PRIMARY
        } else if resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        };
        ui.painter().text(
            egui::pos2(rect.min.x + 14.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            label,
            egui::FontId::proportional(14.0),
            text_color,
        );
    }
    resp
}

pub fn hero_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(Color32::from_rgb(20, 31, 52))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(96, 165, 250, 75),
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::symmetric(20, 16))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add_contents(ui);
        });
}

pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> egui::Response {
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
                Color32::from_rgb(35, 76, 128)
            } else {
                Color32::from_rgb(30, 36, 48)
            }
        } else if *on {
            if response.hovered() {
                ACCENT_SKY
            } else {
                ACCENT_BLUE
            }
        } else if response.hovered() {
            Color32::from_rgb(56, 68, 90)
        } else {
            Color32::from_rgb(40, 49, 66)
        };

        let border_color = if *on {
            Color32::from_rgba_unmultiplied(147, 197, 253, 120)
        } else {
            BORDER_SUBTLE
        };

        ui.painter()
            .rect(rect, CornerRadius::same(radius as u8), track_fill, Stroke::new(1.0, border_color), egui::StrokeKind::Middle);

        let circle_x = egui::lerp((rect.min.x + radius)..=(rect.max.x - radius), how_on);
        let center = egui::pos2(circle_x, rect.center().y);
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
    let available = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(available, 1.0), egui::Sense::hover());
    if ui.is_rect_visible(rect) {
        ui.painter()
            .rect_filled(rect, CornerRadius::ZERO, BORDER_SUBTLE);
    }
}

pub fn setting_row(ui: &mut egui::Ui, title: &str, desc: &str, right: impl FnOnce(&mut egui::Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(title).size(13.5).color(TEXT_PRIMARY));
            ui.label(RichText::new(desc).size(11.5).color(TEXT_MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), right);
    });
}

