//! GeminiTeleport v1.2.0 orchestrator for `bgi-pathing`.

pub mod confirm;
pub mod delay_profile;
pub mod drag;
pub mod planner;
pub mod runway;
pub mod safe_zone;
pub mod zoom;

pub use delay_profile::GeminiDelayProfile;
pub use drag::{DragOutcome, MapDragExecutor};
pub use planner::{TeleportPathPlanner, TeleportPlan, TeleportStrategy};
pub use runway::{DragRunwayPlanner, DragSegment1080};
pub use safe_zone::{CALIBRATED_MAP_SCALE_FACTOR, TeleportClickSafeZone};
pub use zoom::MapZoomExecutor;

use bgi_control::LogLevel;

use crate::executor::{BigMapObservation, PathingHost, VK_ESCAPE, VK_M};
use crate::planner::{CountryAnchor, is_teyvat_map, normalize_region_ocr_text, submap_switch_aliases};

use self::confirm::TeleportConfirmExecutor;

pub struct GeminiTpTask;

impl GeminiTpTask {
    pub fn teleport<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        let (op_scale, recog_scale) = host.gemini_teleport_delay_scales();
        let profile = GeminiDelayProfile::new(op_scale, recog_scale);
        let map_name = host.active_map_name().to_string();
        let is_teyvat = is_teyvat_map(&map_name);

        host.on_log(
            LogLevel::Info,
            format!(
                "GeminiTpTask: 开始传送至 ({tp_x:.1}, {tp_y:.1}) map={map_name} scale=({op_scale:.2}, {recog_scale:.2})"
            ),
        );
        host.focus_game_window();

        // L1 pre-open minimap prior (for logging & future cross-region hints).
        let _prior = host.capture_minimap(None).ok().flatten();

        let mut bigmap = Self::ensure_bigmap_open(host, &profile, tp_x, tp_y)?;
        let mut drag_exec = MapDragExecutor::new_for_map(&map_name);
        let mut zoom_exec = MapZoomExecutor::new();
        let mut area_switch_used = false;

        let result = Self::execute_route_loop(
            host,
            &profile,
            &mut bigmap,
            &mut drag_exec,
            &mut zoom_exec,
            tp_x,
            tp_y,
            is_teyvat,
            &mut area_switch_used,
        );
        if let Err(err) = result {
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(profile.op_ms(160.0, 260.0, 380.0, 520.0));
            return Err(err);
        }

        TeleportConfirmExecutor::wait_for_landing(host, &profile, tp_x, tp_y)
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_route_loop<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        bigmap: &mut BigMapObservation,
        drag_exec: &mut MapDragExecutor,
        zoom_exec: &mut MapZoomExecutor,
        tp_x: f64,
        tp_y: f64,
        is_teyvat: bool,
        area_switch_used: &mut bool,
    ) -> Result<(), String> {
        let tx = tp_x as f32;
        let ty = tp_y as f32;

        for step in 0..20 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            host.ensure_focus()?;

            let cur_cx = (bigmap.projection.game_tl_x + bigmap.projection.game_br_x) * 0.5;
            let cur_cy = (bigmap.projection.game_tl_y + bigmap.projection.game_br_y) * 0.5;
            let cur_zoom = TeleportClickSafeZone::get_effective_zoom(&bigmap.projection);

            let plan = TeleportPathPlanner::plan_best_route(
                (cur_cx, cur_cy),
                cur_zoom,
                tx,
                ty,
                is_teyvat,
                !*area_switch_used,
                |cx, cy, z| host.count_bigmap_viewport_keypoints(cx, cy, z, CALIBRATED_MAP_SCALE_FACTOR),
            );

            host.on_log(
                LogLevel::Info,
                format!(
                    "GeminiTpTask: step={} strategy={:?} cost={:.0}ms segs={} cur=({cur_cx:.0},{cur_cy:.0}) z={cur_zoom:.2} country={:?}",
                    step + 1,
                    plan.strategy,
                    plan.estimated_cost_ms,
                    plan.drag_segments,
                    plan.target_country
                ),
            );

            match plan.strategy {
                TeleportStrategy::DirectClick => {
                    let (sx1080, sy1080) =
                        TeleportClickSafeZone::predict_screen_point_1080(cur_cx, cur_cy, tx, ty, cur_zoom);
                    let w = bigmap.projection.frame_width;
                    let h = bigmap.projection.frame_height;
                    let (cx, cy) = TeleportClickSafeZone::scale_1080_to_client(sx1080, sy1080, w, h);
                    host.mouse_left_click_client(cx, cy);
                    host.sleep_ms(profile.after_pin_click_ms());
                    if TeleportConfirmExecutor::confirm_panel(host, profile)? {
                        return Ok(());
                    }

                    // Edge-click miss retry: slightly above pin (`y - 10` in 1080p).
                    let (_, ry) = TeleportClickSafeZone::scale_1080_to_client(sx1080, sy1080 - 10.0, w, h);
                    host.mouse_left_click_client(cx, ry);
                    host.sleep_ms(profile.after_pin_click_ms());
                    if TeleportConfirmExecutor::confirm_panel(host, profile)? {
                        return Ok(());
                    }

                    // Dismiss any stray pin/domain popup before recenter drag retry.
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(profile.after_pin_click_ms());
                    let (dx, dy) = TeleportClickSafeZone::compute_drag_target_offset(
                        cur_cx, cur_cy, tx, ty, cur_zoom, 0.0, 0.0,
                    );
                    if let (_, Some(next)) =
                        drag_exec.execute_drag_step(host, profile, bigmap, dx, dy)?
                    {
                        *bigmap = next;
                        continue;
                    }
                    return Err("GeminiTpTask: 点击传送点后未识别到确认按钮".to_string());
                }
                TeleportStrategy::ZoomOnly { target_zoom } => {
                    if let Some(next) = zoom_exec.zoom_to(host, profile, bigmap, target_zoom)?
                        && next.inliers >= 12
                    {
                        *bigmap = next;
                    } else {
                        *bigmap = Self::recover_bigmap(host, profile, bigmap, is_teyvat, tp_x, tp_y, area_switch_used)?;
                    }
                }
                TeleportStrategy::DirectDrag {
                    landing_off_x,
                    landing_off_y,
                } => {
                    let (dx, dy) = TeleportClickSafeZone::compute_drag_target_offset(
                        cur_cx,
                        cur_cy,
                        tx,
                        ty,
                        cur_zoom,
                        landing_off_x,
                        landing_off_y,
                    );
                    match drag_exec.execute_drag_step(host, profile, bigmap, dx, dy)? {
                        (DragOutcome::Moved | DragOutcome::NoMotion, Some(next)) => {
                            *bigmap = next;
                        }
                        _ => {
                            *bigmap = Self::recover_bigmap(
                                host,
                                profile,
                                bigmap,
                                is_teyvat,
                                tp_x,
                                tp_y,
                                area_switch_used,
                            )?;
                        }
                    }
                }
                TeleportStrategy::ZoomAndDrag {
                    drag_zoom,
                    click_zoom: _,
                    landing_off_x,
                    landing_off_y,
                } => {
                    if (drag_zoom - cur_zoom).abs() > 0.35 {
                        if let Some(next) = zoom_exec.zoom_to(host, profile, bigmap, drag_zoom)?
                            && next.inliers >= 12
                        {
                            *bigmap = next;
                            continue;
                        }
                        *bigmap = Self::recover_bigmap(
                            host,
                            profile,
                            bigmap,
                            is_teyvat,
                            tp_x,
                            tp_y,
                            area_switch_used,
                        )?;
                        continue;
                    }
                    let (dx, dy) = TeleportClickSafeZone::compute_drag_target_offset(
                        cur_cx,
                        cur_cy,
                        tx,
                        ty,
                        cur_zoom,
                        landing_off_x,
                        landing_off_y,
                    );
                    match drag_exec.execute_drag_step(host, profile, bigmap, dx, dy)? {
                        (DragOutcome::Moved | DragOutcome::NoMotion, Some(next)) => {
                            *bigmap = next;
                        }
                        _ => {
                            *bigmap = Self::recover_bigmap(
                                host,
                                profile,
                                bigmap,
                                is_teyvat,
                                tp_x,
                                tp_y,
                                area_switch_used,
                            )?;
                        }
                    }
                }
                TeleportStrategy::SwitchAreaThenPlan { anchor } => {
                    *area_switch_used = true;
                    let w = bigmap.projection.frame_width;
                    let h = bigmap.projection.frame_height;
                    if Self::switch_country_map(host, profile, anchor, w, h)? {
                        host.sleep_ms(profile.locate_retry_ms());
                        if let Some(bm) = host.capture_bigmap()?
                            && bm.inliers >= 12
                        {
                            *bigmap = bm;
                            continue;
                        }
                        *bigmap = Self::recover_bigmap(
                            host,
                            profile,
                            bigmap,
                            is_teyvat,
                            tp_x,
                            tp_y,
                            area_switch_used,
                        )?;
                    } else {
                        host.on_log(
                            LogLevel::Warn,
                            format!(
                                "GeminiTpTask: 切换地区 [{}] 未命中，回退为继续拖拽规划",
                                anchor.name
                            ),
                        );
                    }
                }
            }
        }

        Err(format!("GeminiTpTask: 超过最大步数仍未到达传送点 ({tp_x:.1}, {tp_y:.1})"))
    }

    fn recover_bigmap<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        last_known: &BigMapObservation,
        is_teyvat: bool,
        tp_x: f64,
        tp_y: f64,
        area_switch_used: &mut bool,
    ) -> Result<BigMapObservation, String> {
        let w = last_known.projection.frame_width;
        let h = last_known.projection.frame_height;
        host.sleep_ms(profile.locate_retry_ms());
        if let Some(bm) = host.capture_bigmap()?
            && bm.inliers >= 12
        {
            return Ok(bm);
        }

        let cx = (w.max(320) / 2) as i32;
        let cy = (h.max(240) / 2) as i32;
        for notches in [-5, 3] {
            host.mouse_move_client(cx, cy);
            host.sleep_ms(20);
            host.mouse_wheel_zoom(notches);
            host.sleep_ms(profile.after_zoom_settle_ms());
            if let Ok(layers) = host.detect_bigmap_layer_buttons()
                && let Some((gx, gy)) = layers.to_ground
            {
                host.on_log(
                    LogLevel::Info,
                    format!("GeminiTpTask: 检测到地下层级，点击切回地上按钮 ({gx},{gy})"),
                );
                host.mouse_left_click_client(gx, gy);
                host.sleep_ms(profile.after_area_click_ms());
            }
            if let Some(bm) = host.capture_bigmap()?
                && bm.inliers >= 12
            {
                return Ok(bm);
            }
        }

        if is_teyvat
            && !*area_switch_used
            && let Some((name, _)) = crate::tp_db::infer_teyvat_country(tp_x as f32, tp_y as f32)
            && let Some(anchor) = crate::planner::TEYVAT_COUNTRY_ANCHORS
                .iter()
                .find(|a| a.name == name)
        {
            *area_switch_used = true;
            if Self::switch_country_map(host, profile, anchor, w, h)? {
                host.sleep_ms(profile.locate_retry_ms());
                if let Some(bm) = host.capture_bigmap()?
                    && bm.inliers >= 12
                {
                    return Ok(bm);
                }
            }
        }

        Err("GeminiTpTask: 大地图 SIFT 定位恢复失败".to_string())
    }

    fn ensure_bigmap_open<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<BigMapObservation, String> {
        let mut tried_area_switch = false;
        for attempt in 0..5 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            host.ensure_focus()?;
            let bm_opt = if attempt == 0 {
                host.probe_bigmap()?
            } else {
                host.capture_bigmap()?
            };
            if let Some(bm) = bm_opt
                && bm.inliers >= 12
            {
                return Ok(bm);
            }
            if attempt == 0 {
                host.key_tap(VK_M, 50);
                host.sleep_ms(profile.open_map_wait_ms());
                continue;
            }
            if !tried_area_switch {
                tried_area_switch = true;
                let map_name = host.active_map_name().to_string();
                let (w, h) = host.viewport_size();
                if let Some((display_name, aliases)) = submap_switch_aliases(&map_name)
                    && Self::switch_area_by_aliases(host, profile, display_name, aliases, w, h)?
                {
                    host.sleep_ms(profile.after_area_click_ms());
                    continue;
                }
                if is_teyvat_map(&map_name)
                    && let Some((name, _)) =
                        crate::tp_db::infer_teyvat_country(tp_x as f32, tp_y as f32)
                    && let Some(anchor) = crate::planner::TEYVAT_COUNTRY_ANCHORS
                        .iter()
                        .find(|a| a.name == name)
                    && Self::switch_country_map(host, profile, anchor, w, h)?
                {
                    host.sleep_ms(profile.after_area_click_ms());
                    continue;
                }
            }
            host.mouse_wheel_zoom(-10);
            host.sleep_ms(profile.after_zoom_settle_ms());
        }
        Err(format!(
            "GeminiTpTask: 打开大地图后仍无法通过 SIFT 定位 (map={})",
            host.active_map_name()
        ))
    }

    fn switch_country_map<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        anchor: &CountryAnchor,
        frame_width: u32,
        frame_height: u32,
    ) -> Result<bool, String> {
        Self::switch_area_by_aliases(
            host,
            profile,
            anchor.name,
            anchor.aliases,
            frame_width,
            frame_height,
        )
    }

    fn switch_area_by_aliases<H: PathingHost + ?Sized>(
        host: &mut H,
        profile: &GeminiDelayProfile,
        display_name: &str,
        raw_aliases: &[&str],
        frame_width: u32,
        frame_height: u32,
    ) -> Result<bool, String> {
        let w = frame_width.max(640) as f32;
        let h = frame_height.max(360) as f32;
        let scale = (w / 1920.0).min(h / 1080.0);
        let btn_x = (w - 160.0 * scale).round() as i32;
        let btn_y = (h - 60.0 * scale).round() as i32;
        host.mouse_left_click_client(btn_x, btn_y);
        host.sleep_ms(profile.after_drawer_open_ms());

        let aliases: Vec<String> = raw_aliases
            .iter()
            .map(|a| normalize_region_ocr_text(a))
            .collect();
        for _ in 0..16 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let hits = host.capture_ocr_roi(0.66, 0.0, 1.0, 1.0)?;
            if let Some(hit) = hits
                .iter()
                .filter(|hit| {
                    let norm = normalize_region_ocr_text(&hit.text);
                    !norm.is_empty() && aliases.iter().any(|alias| norm.contains(alias))
                })
                .max_by_key(|hit| hit.center_y)
            {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "GeminiTpTask: OCR 命中地区 [{display_name}] -> '{}' ({},{})",
                        hit.text, hit.center_x, hit.center_y
                    ),
                );
                host.mouse_left_click_client(hit.center_x, hit.center_y);
                host.sleep_ms(profile.after_area_click_ms());
                return Ok(true);
            }
            host.sleep_ms(profile.ocr_poll_ms());
        }
        // Close drawer if not matched.
        host.mouse_left_click_client((w * 0.45).round() as i32, (h * 0.50).round() as i32);
        host.sleep_ms(profile.after_drawer_open_ms());
        Ok(false)
    }
}
