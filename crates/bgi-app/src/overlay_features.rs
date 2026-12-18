//! 遮罩叠加扩展（Milestone 6）：
//! - `MapMask`: 解析 `tp.json` 传送点/秘境及自定义点位 JSON，根据大地图 SIFT 视口投影渲染到 `MaskDrawingBoard` (`MaskGroup::feature("MapMask")`)。
//! - `CustomHtmlMask`: 解析文本 / 简化 HTML 卡片渲染到 `MaskDrawingBoard` (`MaskGroup::feature("CustomHtmlMask")`)，并向 JS 暴露多图层标注与清除接口。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bgi_control::{HtmlMaskConfig, MapMaskConfig};
use bgi_mask::{MaskGroup, MaskKind, MaskShape, MaskSink, Pt, RectPx, Rgba, Stroke, TextStyle};

/// 遮罩图层显式渲染层级（值越大越靠上）。
pub(crate) const Z_MAP_MASK: i32 = -10;
pub(crate) const Z_COMBAT: i32 = 0;
pub(crate) const Z_CUSTOM_HTML: i32 = 10;
pub(crate) const Z_JS_MASK: i32 = 20;
pub(crate) const Z_SKILL_CD: i32 = 30;
pub(crate) const Z_HUD_OVERLAY: i32 = 40;
use bgi_pathing::BigMapProjection;
use serde::Deserialize;

use crate::combat_vision::global_mask_board;
use crate::domain_leyline::resolve_game_task_dir;

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum MapMarkerKind {
    Waypoint,
    Domain,
    Custom,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MapMarker {
    pub name: String,
    pub x: f32,
    pub y: f32,
    pub kind: MapMarkerKind,
}

#[derive(Debug, Deserialize)]
struct TpRoot {
    data: Vec<TpScene>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpScene {
    map_name: String,
    #[serde(default)]
    points: Vec<TpPoint>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TpPoint {
    #[serde(default)]
    name: String,
    #[serde(default, rename = "type")]
    point_type: String,
    #[serde(default)]
    position: Vec<f32>,
}

#[derive(Debug, Deserialize)]
struct CustomMarkerDto {
    #[serde(default)]
    name: String,
    x: f32,
    y: f32,
}

/// 加载当前 `MapMaskConfig` 需要显示的所有地图点位。
pub(crate) fn load_map_markers(assets_dir: &Path, cfg: &MapMaskConfig) -> Vec<MapMarker> {
    let mut out = Vec::new();
    if cfg.show_waypoints || cfg.show_domains {
        let tp_path = resolve_game_task_dir(assets_dir).join("AutoTrackPath/Assets/tp.json");
        if let Ok(raw) = std::fs::read_to_string(tp_path)
            && let Ok(parsed) = serde_json::from_str::<TpRoot>(&raw)
        {
            for scene in parsed.data {
                if !scene.map_name.eq_ignore_ascii_case("Teyvat") {
                    continue;
                }
                for pt in scene.points {
                    if pt.position.len() < 3 {
                        continue;
                    }
                    let is_domain = matches!(
                        pt.point_type.as_str(),
                        "BlessDomain" | "ForgeryDomain" | "MasteryDomain"
                    );
                    if (is_domain && cfg.show_domains) || (!is_domain && cfg.show_waypoints) {
                        out.push(MapMarker {
                            name: if pt.name.trim().is_empty() {
                                pt.point_type.clone()
                            } else {
                                pt.name.trim().to_string()
                            },
                            x: pt.position[2],
                            y: pt.position[0],
                            kind: if is_domain {
                                MapMarkerKind::Domain
                            } else {
                                MapMarkerKind::Waypoint
                            },
                        });
                    }
                }
            }
        }
    }

    if !cfg.custom_markers_json.trim().is_empty()
        && let Ok(custom) = serde_json::from_str::<Vec<CustomMarkerDto>>(&cfg.custom_markers_json)
    {
        for c in custom {
            out.push(MapMarker {
                name: if c.name.trim().is_empty() {
                    "标记".to_string()
                } else {
                    c.name.trim().to_string()
                },
                x: c.x,
                y: c.y,
                kind: MapMarkerKind::Custom,
            });
        }
    }

    out
}

/// 将提瓦特游戏坐标 `(gx, gy)` 投影到当前抓图物理像素坐标。
pub(crate) fn project_game_to_screen(
    proj: &BigMapProjection,
    gx: f32,
    gy: f32,
) -> Option<(f32, f32)> {
    let span_x = proj.game_tl_x - proj.game_br_x;
    let span_y = proj.game_tl_y - proj.game_br_y;
    if span_x.abs() < 1e-3 || span_y.abs() < 1e-3 {
        return None;
    }
    let u = (proj.game_tl_x - gx) / span_x;
    let v = (proj.game_tl_y - gy) / span_y;
    if !(-0.02..=1.02).contains(&u) || !(-0.02..=1.02).contains(&v) {
        return None;
    }
    Some((u * proj.frame_width as f32, v * proj.frame_height as f32))
}

/// 根据大地图当前视口更新 `MapMask` 图层。
pub(crate) fn update_map_mask(proj: &BigMapProjection, markers: &[MapMarker]) {
    let mut shapes = Vec::new();
    let scale = (proj.frame_height.max(1) as f32 / 1080.0).clamp(0.6, 2.5);
    let mut rendered = 0usize;

    for m in markers {
        let Some((sx, sy)) = project_game_to_screen(proj, m.x, m.y) else {
            continue;
        };
        let (fill, stroke_col, radius) = match m.kind {
            MapMarkerKind::Custom => (
                Rgba::new(245, 158, 11, 180),
                Rgba::new(255, 255, 255, 230),
                8.0 * scale,
            ),
            MapMarkerKind::Domain => (
                Rgba::new(56, 189, 248, 160),
                Rgba::new(224, 242, 254, 220),
                6.5 * scale,
            ),
            MapMarkerKind::Waypoint => (
                Rgba::new(74, 222, 128, 130),
                Rgba::new(220, 252, 231, 200),
                5.0 * scale,
            ),
        };
        shapes.push(MaskShape::Circle {
            center: Pt::new(sx, sy),
            radius_px: radius,
            fill: Some(fill),
            stroke: Some(Stroke::new(stroke_col, 1.5)),
        });
        if matches!(m.kind, MapMarkerKind::Custom | MapMarkerKind::Domain) || rendered < 24 {
            shapes.push(MaskShape::Text {
                text: m.name.clone(),
                origin: Pt::new(sx + radius + 4.0, sy - 8.0 * scale),
                style: Some(TextStyle {
                    fg: Some(Rgba::WHITE),
                    bg: Some(Rgba::new(15, 23, 42, 175)),
                    font_size_px: Some(13.0 * scale),
                    numeric: false,
                }),
            });
        }
        rendered += 1;
        if rendered >= 160 {
            break;
        }
    }

    global_mask_board().set(
        MaskGroup::feature("MapMask").with_z_index(Z_MAP_MASK),
        shapes,
    );
}

pub(crate) fn clear_map_mask() {
    global_mask_board().clear(&MaskGroup::feature("MapMask"));
}

/// 剥离 `<style>/<script>` 块及其他 HTML 标签，保留每行有意义文本（用于 `HtmlMask` 透明遮罩层展示）。
pub(crate) fn strip_html_lines(raw: &str) -> Vec<String> {
    let mut cleaned = String::with_capacity(raw.len());
    let lower = raw.to_ascii_lowercase();
    let bytes = raw.as_bytes();
    let lower_bytes = lower.as_bytes();
    let mut i = 0usize;
    let mut in_tag = false;

    while i < bytes.len() {
        if !in_tag && lower_bytes[i..].starts_with(b"<style") {
            if let Some(end) = lower[i..].find("</style>") {
                i += end + "</style>".len();
                continue;
            }
        }
        if !in_tag && lower_bytes[i..].starts_with(b"<script") {
            if let Some(end) = lower[i..].find("</script>") {
                i += end + "</script>".len();
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        let clen = ch.len_utf8();
        if ch == '<' {
            if lower_bytes[i..].starts_with(b"<br")
                || lower_bytes[i..].starts_with(b"</div")
                || lower_bytes[i..].starts_with(b"</p")
                || lower_bytes[i..].starts_with(b"</li")
            {
                cleaned.push('\n');
            }
            in_tag = true;
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag {
            cleaned.push(ch);
        }
        i += clen;
    }

    cleaned
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect()
}

pub(crate) fn sync_custom_html_mask(cfg: &HtmlMaskConfig, frame_size: (u32, u32)) {
    let group = MaskGroup::feature("CustomHtmlMask").with_z_index(Z_CUSTOM_HTML);
    if !cfg.enabled {
        global_mask_board().clear(&group);
        return;
    }
    let lines = strip_html_lines(&cfg.template_text);
    if lines.is_empty() {
        global_mask_board().clear(&group);
        return;
    }
    let scale = (frame_size.1.max(720) as f32 / 1080.0).clamp(0.7, 2.2);
    // 避开左上角 combat.team（y≈8..120）及左下角 hud.overlay
    render_lines_card(group, &lines, 24.0 * scale, 148.0 * scale, scale);
}

fn render_lines_card(
    group: MaskGroup,
    lines: &[String],
    x: f32,
    y: f32,
    scale: f32,
) {
    let max_chars = lines.iter().map(|s| s.chars().count()).max().unwrap_or(8);
    let box_w = (max_chars as f32 * 14.0 + 28.0) * scale;
    let line_h = 22.0 * scale;
    let box_h = lines.len() as f32 * line_h + 18.0 * scale;
    let mut shapes = Vec::with_capacity(lines.len() + 1);
    shapes.push(MaskShape::FilledRect {
        bounds: RectPx::new(x, y, box_w.max(180.0 * scale), box_h),
        fill: Some(Rgba::new(15, 23, 42, 185)),
        stroke: Some(Stroke::new(Rgba::new(56, 189, 248, 210), 1.5)),
        corner_radius_dip: 8.0,
    });
    for (idx, line) in lines.iter().enumerate() {
        shapes.push(MaskShape::Text {
            text: line.clone(),
            origin: Pt::new(x + 12.0 * scale, y + 10.0 * scale + idx as f32 * line_h),
            style: Some(TextStyle {
                fg: Some(Rgba::new(241, 245, 249, 255)),
                bg: None,
                font_size_px: Some(15.0 * scale),
                numeric: false,
            }),
        });
    }
    global_mask_board().set(group, shapes);
}

static JS_MASK_LAYERS: Mutex<Option<HashMap<String, Vec<MaskShape>>>> = Mutex::new(None);
/// 单调递增代数：任何新的 JS 遮罩写入或全清都会递增，自动取消未到期的延迟清理。
static JS_MASK_GENERATION: AtomicU64 = AtomicU64::new(0);

fn group_name_for_js(group: &str) -> String {
    let g = group.trim();
    if g.is_empty() {
        "JsMask_default".to_string()
    } else {
        format!("JsMask_{g}")
    }
}

fn html_group_name_for_js(group: &str) -> String {
    let g = group.trim();
    if g.is_empty() {
        "JsMaskHtml_default".to_string()
    } else {
        format!("JsMaskHtml_{g}")
    }
}

pub(crate) fn js_mask_add_shape(group: &str, shape: MaskShape) {
    JS_MASK_GENERATION.fetch_add(1, Ordering::AcqRel);
    let key = group_name_for_js(group);
    let mut guard = JS_MASK_LAYERS.lock().unwrap();
    let map = guard.get_or_insert_with(HashMap::new);
    let list = map.entry(key.clone()).or_default();
    list.push(shape);
    global_mask_board().set(
        MaskGroup::feature(key).with_z_index(Z_JS_MASK),
        list.clone(),
    );
}

pub(crate) fn js_mask_set_html(group: &str, html: &str) {
    JS_MASK_GENERATION.fetch_add(1, Ordering::AcqRel);
    let html_key = html_group_name_for_js(group);
    let lines = strip_html_lines(html);
    if lines.is_empty() {
        global_mask_board().clear(&MaskGroup::feature(html_key));
        return;
    }
    // 独立于 JsMask_{group} 图形组，且默认错开左上角 CustomHtmlMask / combat.team
    render_lines_card(
        MaskGroup::feature(html_key).with_z_index(Z_JS_MASK),
        &lines,
        360.0,
        24.0,
        1.0,
    );
}

pub(crate) fn js_mask_clear(group: &str) {
    JS_MASK_GENERATION.fetch_add(1, Ordering::AcqRel);
    let key = group_name_for_js(group);
    let html_key = html_group_name_for_js(group);
    let mut guard = JS_MASK_LAYERS.lock().unwrap();
    if let Some(map) = guard.as_mut() {
        map.remove(&key);
    }
    let board = global_mask_board();
    board.clear(&MaskGroup::feature(key));
    board.clear(&MaskGroup::feature(html_key));
}

/// 立即清理所有 JS 脚本绘制的图形组与 HTML 文本卡片组。
pub(crate) fn js_mask_clear_all() {
    JS_MASK_GENERATION.fetch_add(1, Ordering::AcqRel);
    let mut guard = JS_MASK_LAYERS.lock().unwrap();
    if let Some(map) = guard.as_mut() {
        map.clear();
    }
    let board = global_mask_board();
    board.clear_prefix(MaskKind::Feature, "JsMask_");
    board.clear_prefix(MaskKind::Feature, "JsMaskHtml_");
}

/// 单脚本正常结束后的短时 TTL 自动清理；若期间有新的 JS 遮罩写入则自动取消。
pub(crate) fn js_mask_schedule_auto_clear(delay: Duration) {
    let generation = JS_MASK_GENERATION.load(Ordering::Acquire);
    let _ = std::thread::Builder::new()
        .name("bgi-js-mask-ttl".into())
        .spawn(move || {
            std::thread::sleep(delay);
            if JS_MASK_GENERATION.load(Ordering::Acquire) == generation {
                js_mask_clear_all();
            }
        });
}

/// 清理 JS `region.drawSelf` 写入的 `script.*` 识别框。
pub(crate) fn clear_script_recognition_masks() {
    global_mask_board().clear_prefix(MaskKind::Recognition, "script.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_to_screen_projection_maps_center_accurately() {
        let proj = BigMapProjection {
            game_tl_x: 1000.0,
            game_tl_y: 1000.0,
            game_br_x: -1000.0,
            game_br_y: -1000.0,
            frame_width: 1920,
            frame_height: 1080,
        };
        let (sx, sy) = project_game_to_screen(&proj, 0.0, 0.0).unwrap();
        assert!((sx - 960.0).abs() < 0.01);
        assert!((sy - 540.0).abs() < 0.01);
        assert!(project_game_to_screen(&proj, 5000.0, 0.0).is_none());
    }

    #[test]
    fn strip_html_lines_removes_style_and_tags() {
        let html = "<style>.a{color:red;}</style><div class=\"panel\"><b>BetterGI</b><br>行二</div>";
        assert_eq!(strip_html_lines(html), vec!["BetterGI", "行二"]);
    }
}
