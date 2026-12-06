#[allow(unused_imports)]
use crate::*;

impl BgiAppUi {
    pub(crate) fn render_path_preview_panel(
        &mut self,
        ui: &mut egui::Ui,
        file_path: &str,
        current_wp: Option<usize>,
    ) {
        let needs_load = self
            .pathing_preview_cache
            .as_ref()
            .is_none_or(|c| c.file_path != file_path);
        if needs_load {
            self.pathing_preview_cache = Some(PathPreviewCache::load(file_path));
        }
        let Some(cache) = self.pathing_preview_cache.as_ref() else {
            return;
        };
        let p = theme::palette(ui.ctx());

        ui.horizontal_wrapped(|ui| {
            theme::badge(
                ui,
                &format!("地图：{}", cache.map_name),
                p.accent_blue,
                p.soft_tint(p.accent_blue),
            );
            ui.label(
                RichText::new(format!(
                    "点位 {} · 传送 {} · 动作 {}",
                    cache.points.len(),
                    cache.teleport_count,
                    cache.action_count
                ))
                .size(theme::text::BODY)
                .color(p.text_secondary),
            );
            if let Some(err) = &cache.error {
                ui.label(
                    RichText::new(err)
                        .size(theme::text::BODY)
                        .color(p.accent_red),
                );
            }
        });

        if cache.points.is_empty() {
            return;
        }

        ui.add_space(4.0);
        let canvas_h = 180.0;
        let canvas_w = ui.available_width().max(260.0);
        let (rect, response) =
            ui.allocate_exact_size(Vec2::new(canvas_w, canvas_h), egui::Sense::hover());
        let painter = ui.painter_at(rect);

        painter.rect_filled(rect, egui::CornerRadius::same(6), p.bg_card_alt);
        painter.rect_stroke(
            rect,
            egui::CornerRadius::same(6),
            Stroke::new(1.0, p.border_subtle),
            egui::StrokeKind::Inside,
        );

        let pad = 16.0;
        let inner = rect.shrink(pad);
        // Genshin world coords: +x = West, +y = North, so screen_x increases as game_x decreases,
        // screen_y increases as game_y decreases.
        let mut min_x = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for pt in &cache.points {
            min_x = min_x.min(pt.x);
            max_x = max_x.max(pt.x);
            min_y = min_y.min(pt.y);
            max_y = max_y.max(pt.y);
        }
        let span_x = (max_x - min_x).max(1.0);
        let span_y = (max_y - min_y).max(1.0);
        let scale = (inner.width() as f64 / span_x).min(inner.height() as f64 / span_y);
        let cx = inner.center().x as f64;
        let cy = inner.center().y as f64;
        let mid_x = (min_x + max_x) * 0.5;
        let mid_y = (min_y + max_y) * 0.5;

        let to_screen = |gx: f64, gy: f64| -> egui::Pos2 {
            let sx = cx - (gx - mid_x) * scale;
            let sy = cy - (gy - mid_y) * scale;
            egui::pos2(sx as f32, sy as f32)
        };

        // Draw connecting segments
        for pair in cache.points.windows(2) {
            let a = to_screen(pair[0].x, pair[0].y);
            let b = to_screen(pair[1].x, pair[1].y);
            let (color, width) = if pair[1].wp_type == "teleport" {
                (p.text_muted.gamma_multiply(0.45), 1.0)
            } else if pair[1].move_mode == "fly" {
                (p.accent_amber, 1.5)
            } else {
                (p.accent_blue, 1.8)
            };
            painter.line_segment([a, b], Stroke::new(width, color));
        }

        // Draw waypoint nodes and detect hover
        let hover_pos = response.hover_pos();
        let mut hovered: Option<(usize, &PreviewWaypoint)> = None;
        let mut best_dist = 12.0f32;
        for (idx, pt) in cache.points.iter().enumerate() {
            let pos = to_screen(pt.x, pt.y);
            let is_cur = current_wp == Some(idx);
            let (radius, color) = if pt.wp_type == "teleport" {
                (4.5, p.accent_blue)
            } else if pt.action.is_some() {
                (4.0, p.accent_green)
            } else if pt.wp_type == "orientation" {
                (3.5, p.accent_amber)
            } else {
                (2.6, p.text_secondary)
            };
            painter.circle_filled(pos, radius, color);
            if is_cur {
                painter.circle_stroke(pos, 7.5, Stroke::new(2.0, p.accent_red));
            }
            if let Some(hp) = hover_pos {
                let d = hp.distance(pos);
                if d < best_dist {
                    best_dist = d;
                    hovered = Some((idx, pt));
                }
            }
        }

        if let Some((idx, pt)) = hovered {
            let act = pt
                .action
                .as_deref()
                .map(|a| format!(" · 动作: {a}"))
                .unwrap_or_default();
            egui::Tooltip::always_open(
                ui.ctx().clone(),
                ui.layer_id(),
                ui.make_persistent_id("path_preview_tip"),
                egui::PopupAnchor::Pointer,
            )
            .show(|ui| {
                ui.label(format!(
                    "#{} [{} / {}] ({:.1}, {:.1}){}",
                    idx + 1,
                    pt.wp_type,
                    pt.move_mode,
                    pt.x,
                    pt.y,
                    act
                ));
            });
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct PreviewWaypoint {
    pub x: f64,
    pub y: f64,
    pub wp_type: String,
    pub move_mode: String,
    pub action: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct PathPreviewCache {
    pub file_path: String,
    pub map_name: String,
    pub points: Vec<PreviewWaypoint>,
    pub teleport_count: usize,
    pub action_count: usize,
    pub error: Option<String>,
}

impl PathPreviewCache {
    fn load(file_path: &str) -> Self {
        let raw = match std::fs::read_to_string(file_path) {
            Ok(s) => s,
            Err(err) => {
                return Self {
                    file_path: file_path.to_string(),
                    map_name: "Teyvat".to_string(),
                    points: Vec::new(),
                    teleport_count: 0,
                    action_count: 0,
                    error: Some(format!("读取路线失败: {err}")),
                };
            }
        };
        let parsed: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(v) => v,
            Err(err) => {
                return Self {
                    file_path: file_path.to_string(),
                    map_name: "Teyvat".to_string(),
                    points: Vec::new(),
                    teleport_count: 0,
                    action_count: 0,
                    error: Some(format!("解析路线 JSON 失败: {err}")),
                };
            }
        };
        let map_name = parsed
            .get("info")
            .and_then(|i| i.get("map_name"))
            .and_then(|m| m.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Teyvat")
            .to_string();
        let mut points = Vec::new();
        let mut teleport_count = 0usize;
        let mut action_count = 0usize;
        if let Some(arr) = parsed.get("positions").and_then(|v| v.as_array()) {
            for item in arr {
                let x = item.get("x").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let y = item.get("y").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let wp_type = item
                    .get("type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("path")
                    .to_string();
                let move_mode = item
                    .get("move_mode")
                    .and_then(|v| v.as_str())
                    .unwrap_or("walk")
                    .to_string();
                let action = item
                    .get("action")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if wp_type == "teleport" {
                    teleport_count += 1;
                }
                if action.is_some() {
                    action_count += 1;
                }
                points.push(PreviewWaypoint {
                    x,
                    y,
                    wp_type,
                    move_mode,
                    action,
                });
            }
        }
        Self {
            file_path: file_path.to_string(),
            map_name,
            points,
            teleport_count,
            action_count,
            error: None,
        }
    }
}
