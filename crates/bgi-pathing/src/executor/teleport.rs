use std::time::{Duration, Instant};

use bgi_control::LogLevel;

use crate::planner::{
    CountryAnchor, compute_bigmap_drag_avoiding_icons, distance_2d, estimate_bigmap_zoom_level,
    evaluate_country_switch, is_bigmap_click_in_safe_zone, is_teyvat_map,
    normalize_region_ocr_text, predict_post_zoom_click, project_bigmap_click,
    should_switch_country, submap_switch_aliases,
};

use super::{
    BIGMAP_CLICK_MAX_ZOOM, BIGMAP_CLICK_TARGET_ZOOM, BIGMAP_MAX_WHEEL_BATCH,
    BIGMAP_ZOOM_OUT_TARGET_ZOOM, BIGMAP_ZOOM_PER_NOTCH, BigMapObservation, PathingHost, VK_ESCAPE,
    VK_M,
};

/// 1080p 实测左侧缩放滑块中心 X（菱形与 +/- 按钮均对齐 x=47.5，对齐截图实测）。
const SLIDER_X_1080: f32 = 47.5;
/// 1080p 左侧缩放轨道顶端 Y（zoom=1.0，对应茶包版 TpConfig.ZoomStartY = 468）。
const SLIDER_TOP_Y_1080: f32 = 468.0;
/// 1080p 左侧缩放轨道底端 Y（zoom=6.0，对应茶包版 TpConfig.ZoomEndY = 612）。
const SLIDER_BOTTOM_Y_1080: f32 = 612.0;

/// Maps a zoom level in `[1.0, 6.0]` to client coordinates on the left-edge,
/// vertically centered zoom slider (handles ultrawide/non-16:9 aspect ratios).
fn slider_client_pos(zoom: f32, width: u32, height: u32) -> (i32, i32) {
    let w = width.max(1) as f32;
    let h = height.max(1) as f32;
    let scale = (w / 1920.0).min(h / 1080.0);
    let t = ((zoom - 1.0) / 5.0).clamp(0.0, 1.0);
    let y1080 = SLIDER_TOP_Y_1080 + (SLIDER_BOTTOM_Y_1080 - SLIDER_TOP_Y_1080) * t;
    let x = (SLIDER_X_1080 * scale).round() as i32;
    let y = (h * 0.5 + (y1080 - 540.0) * scale).round() as i32;
    (x, y)
}

/// 计算左侧缩放滑块拖拽起止点：当当前缩放贴近顶部/底部端点（`<= 1.05` 或 `>= 5.95`）时，
/// 将拖拽起点向轨道内侧略微偏移（1080p 约 6px），避免贴边 `y=468`/`y=612` 脱手白拖。
fn slider_drag_endpoints(
    cur_zoom: f32,
    target_zoom: f32,
    width: u32,
    height: u32,
) -> ((i32, i32), (i32, i32)) {
    let start_zoom = if cur_zoom <= 1.05 {
        1.20
    } else if cur_zoom >= 5.95 {
        5.80
    } else {
        cur_zoom
    };
    (
        slider_client_pos(start_zoom, width, height),
        slider_client_pos(target_zoom, width, height),
    )
}

enum AreaSwitchOutcome {
    Switched,
    StillInWorld,
    NotFound,
}

pub struct TpTask;

impl TpTask {
    pub fn teleport<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        let total_started = Instant::now();
        host.on_log(
            LogLevel::Info,
            format!("TpTask: 开始传送至 ({tp_x:.1}, {tp_y:.1})"),
        );
        host.focus_game_window();

        let open_started = Instant::now();
        let bigmap = Self::ensure_bigmap_open(host, tp_x, tp_y)?;
        let open_ms = open_started.elapsed().as_millis();

        let nav_started = Instant::now();
        if let Err(err) = Self::select_and_confirm_teleport(host, bigmap, tp_x, tp_y) {
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(300);
            return Err(err);
        }
        let nav_ms = nav_started.elapsed().as_millis();

        // Wait briefly for the teleport transition/loading screen to begin so we do not
        // mistake the pre-teleport world or early fade frame for arrival.
        host.sleep_ms(900);
        host.reset_minimap_prev_pos();

        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(25) {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            if let Ok(Some(obs)) = host.capture_minimap(Some((tp_x as f32, tp_y as f32))) {
                let arrived_dist = distance_2d(obs.game_x as f64, obs.game_y as f64, tp_x, tp_y);
                if obs.confidence >= 0.72 && arrived_dist <= 160.0 {
                    host.set_minimap_prev_pos(obs.game_x, obs.game_y);
                    host.sleep_ms(600);
                    let load_ms = started.elapsed().as_millis();
                    let total_ms = total_started.elapsed().as_millis();
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 传送完成 pos=({:.1}, {:.1}) -> target=({tp_x:.1}, {tp_y:.1}) 耗时={total_ms}ms (开图={open_ms}ms 寻点确认={nav_ms}ms 加载={load_ms}ms)",
                            obs.game_x, obs.game_y
                        ),
                    );
                    return Ok(());
                }
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 忽略加载期远距离匹配 pos=({:.1}, {:.1}) dist={arrived_dist:.1} conf={:.3}",
                        obs.game_x, obs.game_y, obs.confidence
                    ),
                );
                host.reset_minimap_prev_pos();
            }
            host.sleep_ms(350);
        }

        Err("TpTask: 等待传送加载回到大世界超时 (25s)".to_string())
    }

    fn zoom_bigmap_centered<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        notches: i32,
    ) {
        let cx = (frame_width.max(320) / 2) as i32;
        let cy = (frame_height.max(240) / 2) as i32;
        host.mouse_move_client(cx, cy);
        host.sleep_ms(20);
        host.mouse_wheel_zoom(notches);
    }

    fn closest_country_anchor(tp_x: f64, tp_y: f64) -> Option<&'static CountryAnchor> {
        crate::planner::TEYVAT_COUNTRY_ANCHORS
            .iter()
            .min_by(|a, b| {
                distance_2d(a.x, a.y, tp_x, tp_y)
                    .total_cmp(&distance_2d(b.x, b.y, tp_x, tp_y))
            })
    }

    fn capture_bigmap_after_zoom<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        notches: i32,
        delay_ms: u64,
    ) -> Result<Option<BigMapObservation>, String> {
        Self::zoom_bigmap_centered(host, frame_width, frame_height, notches);
        host.sleep_ms(delay_ms);
        host.capture_bigmap()
    }

    /// 大跨度缩放时优先拖拽左侧缩放条，若未检测到有效变化则自动回退滚轮缩放。
    fn capture_bigmap_after_zoom_to<H: PathingHost + ?Sized>(
        host: &mut H,
        frame_width: u32,
        frame_height: u32,
        cur_zoom: f32,
        target_zoom: f32,
        fallback_notches: i32,
        delay_ms: u64,
    ) -> Result<Option<BigMapObservation>, String> {
        if (target_zoom - cur_zoom).abs() >= 0.8 {
            let ((x1, y1), (x2, y2)) =
                slider_drag_endpoints(cur_zoom, target_zoom, frame_width, frame_height);
            host.on_log(
                LogLevel::Info,
                format!(
                    "TpTask: 滑块缩放 {cur_zoom:.2} -> {target_zoom:.2} ({x1},{y1})->({x2},{y2})"
                ),
            );
            host.mouse_drag_client_raw(x1, y1, x2, y2, 6, 6, 30);
            host.sleep_ms(delay_ms);
            let after_opt = host.capture_bigmap()?;
            if let Some(after) = &after_opt
                && after.inliers >= 12
                && (estimate_bigmap_zoom_level(&after.projection) - cur_zoom).abs() >= 0.15
            {
                return Ok(after_opt);
            }
            host.on_log(
                LogLevel::Warn,
                format!(
                    "TpTask: 滑块缩放未生效，回退滚轮缩放 ({fallback_notches:+})"
                ),
            );
        }
        Self::capture_bigmap_after_zoom(host, frame_width, frame_height, fallback_notches, delay_ms)
    }

    fn select_and_confirm_teleport<H: PathingHost + ?Sized>(
        host: &mut H,
        mut bigmap: BigMapObservation,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<(), String> {
        let cur_x = ((bigmap.projection.game_tl_x + bigmap.projection.game_br_x) * 0.5) as f64;
        let cur_y = ((bigmap.projection.game_tl_y + bigmap.projection.game_br_y) * 0.5) as f64;
        let cur_zoom = estimate_bigmap_zoom_level(&bigmap.projection);
        let is_teyvat = is_teyvat_map(host.active_map_name());
        let already_visible = project_bigmap_click(&bigmap.projection, tp_x, tp_y)
            .is_some_and(|(cx, cy)| {
                is_bigmap_click_in_safe_zone(
                    cx,
                    cy,
                    bigmap.projection.frame_width,
                    bigmap.projection.frame_height,
                )
            });
        if already_visible {
            host.on_log(
                LogLevel::Debug,
                format!(
                    "TpTask: 目标点 ({tp_x:.0}, {tp_y:.0}) 已在当前大地图安全区内，跳过切换地区"
                ),
            );
        } else if is_teyvat
            && let Some(est) = evaluate_country_switch(cur_x, cur_y, cur_zoom, tp_x, tp_y)
        {
            if est.should_switch {
                let anchor = est.anchor;
                let w = bigmap.projection.frame_width;
                let h = bigmap.projection.frame_height;
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 切地区更优 -> {} (直拖估算={:.0}ms, 切区含后续拖拽={:.0}ms, cur_zoom≈{cur_zoom:.2})",
                        anchor.name, est.stay_cost_ms, est.switch_cost_ms
                    ),
                );
                if Self::switch_country_map(host, anchor, w, h)? {
                    bigmap = match host.capture_bigmap()? {
                        Some(bm) if bm.inliers >= 12 => bm,
                        _ => match Self::capture_bigmap_after_zoom(host, w, h, -5, 220)? {
                            Some(bm) if bm.inliers >= 12 => bm,
                            _ => match Self::capture_bigmap_after_zoom(host, w, h, 3, 220)? {
                                Some(bm) if bm.inliers >= 12 => bm,
                                _ => match Self::capture_bigmap_after_zoom(host, w, h, -12, 260)? {
                                    Some(bm) if bm.inliers >= 12 => bm,
                                    _ => {
                                        return Err(format!(
                                            "切换地区 [{}] 后大地图 SIFT 定位失败，请检查 Teyvat 地图资源版本",
                                            anchor.name
                                        ));
                                    }
                                },
                            },
                        },
                    };
                }
            } else {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 原地拖拽更优，跳过切地区 [{}] (直拖估算={:.0}ms, 切区含后续拖拽={:.0}ms, cur_zoom≈{cur_zoom:.2})",
                        est.anchor.name, est.stay_cost_ms, est.switch_cost_ms
                    ),
                );
            }
        }

        let mut selected_click: Option<(f32, f32)> = None;
        let mut zoom_outs = 0usize;
        let mut zoom_ins = 0usize;
        let mut stall_count = 0usize;
        let mut last_center: Option<(f64, f64)> = None;
        let mut last_drag_start: Option<(f32, f32)> = None;
        let mut failed_drag_starts: Vec<(f32, f32)> = Vec::new();
        let mut recovery_reanchored = false;

        for step in 0..22 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            // 拖图/点击大地图前确认焦点：暂停期间不得拖动地图。
            host.ensure_focus()?;
            let Some((cx, cy)) = project_bigmap_click(&bigmap.projection, tp_x, tp_y) else {
                return Err("大地图投影无效".to_string());
            };
            let w = bigmap.projection.frame_width;
            let h = bigmap.projection.frame_height;
            let est_zoom = estimate_bigmap_zoom_level(&bigmap.projection);

            let in_safe_zone = is_bigmap_click_in_safe_zone(cx, cy, w, h);
            if in_safe_zone {
                if est_zoom > BIGMAP_CLICK_MAX_ZOOM && zoom_ins < 4 {
                    let (pred_x, pred_y) =
                        predict_post_zoom_click(cx, cy, w, h, est_zoom, BIGMAP_CLICK_TARGET_ZOOM);
                    if is_bigmap_click_in_safe_zone(pred_x, pred_y, w, h) {
                        let notches = ((est_zoom - BIGMAP_CLICK_TARGET_ZOOM)
                            / BIGMAP_ZOOM_PER_NOTCH)
                            .round()
                            .clamp(2.0, BIGMAP_MAX_WHEEL_BATCH) as i32;
                        host.on_log(
                            LogLevel::Info,
                            format!(
                                "TpTask: 当前大地图过小 (zoom≈{est_zoom:.2} > {BIGMAP_CLICK_MAX_ZOOM:.1})，滚轮放大 (+{notches}) 后再点击"
                            ),
                        );
                        zoom_ins += 1;
                        last_center = None;
                        bigmap = match Self::capture_bigmap_after_zoom_to(
                            host,
                            w,
                            h,
                            est_zoom,
                            BIGMAP_CLICK_TARGET_ZOOM,
                            notches,
                            240,
                        )? {
                            Some(bm) if bm.inliers >= 12 => bm,
                            _ => {
                                zoom_ins = 4;
                                match Self::capture_bigmap_after_zoom(host, w, h, -3, 240)? {
                                    Some(bm) if bm.inliers >= 12 => bm,
                                    _ => {
                                        return Err("滚轮放大后大地图 SIFT 定位失效".to_string());
                                    }
                                }
                            }
                        };
                        continue;
                    }
                    host.on_log(
                        LogLevel::Debug,
                        format!(
                            "TpTask: 目标 ({cx:.0}, {cy:.0}) 放大后可能出界 ({pred_x:.0}, {pred_y:.0})，先向中心拖动"
                        ),
                    );
                } else {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 目标点位于屏幕 ({cx:.0}, {cy:.0}, zoom≈{est_zoom:.2})，点击选中 (第 {} 步)",
                            step + 1
                        ),
                    );
                    host.mouse_left_click_client(cx.round() as i32, cy.round() as i32);
                    host.sleep_ms(450);
                    selected_click = Some((cx, cy));
                    break;
                }
            }

            let off_dist = ((cx - w as f32 * 0.5).powi(2) + (cy - h as f32 * 0.5).powi(2)).sqrt();
            let max_dim = w.max(h) as f32;
            let should_zoom_out_for_pan = !in_safe_zone
                && zoom_outs < 4
                && est_zoom < BIGMAP_ZOOM_OUT_TARGET_ZOOM - 0.15
                && (off_dist > max_dim * 1.15 || (est_zoom < 3.6 && off_dist > max_dim * 0.65));
            if should_zoom_out_for_pan {
                let notches = -(((BIGMAP_ZOOM_OUT_TARGET_ZOOM - est_zoom) / BIGMAP_ZOOM_PER_NOTCH)
                    .ceil()
                    .clamp(5.0, BIGMAP_MAX_WHEEL_BATCH) as i32);
                zoom_outs += 1;
                last_center = None;
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 目标偏离屏外较远 ({off_dist:.0}px, zoom≈{est_zoom:.2})，缩小大地图 -> {BIGMAP_ZOOM_OUT_TARGET_ZOOM:.1} ({notches}, {zoom_outs}/4)"
                    ),
                );
                if let Some(bm) = Self::capture_bigmap_after_zoom_to(
                    host,
                    w,
                    h,
                    est_zoom,
                    BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                    notches,
                    240,
                )?
                    && bm.inliers >= 12
                {
                    bigmap = bm;
                    continue;
                }
            }

            let cur_x = ((bigmap.projection.game_tl_x + bigmap.projection.game_br_x) * 0.5) as f64;
            let cur_y = ((bigmap.projection.game_tl_y + bigmap.projection.game_br_y) * 0.5) as f64;
            if let Some((px, py)) = last_center {
                let moved = distance_2d(px, py, cur_x, cur_y);
                if moved < 25.0 {
                    stall_count += 1;
                    if let Some(prev_start) = last_drag_start.take() {
                        failed_drag_starts.push(prev_start);
                    }
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 上次拖拽位移过小 ({moved:.1})，第 {stall_count} 次自动偏移拖拽区域（已避开 {} 个卡住起点）",
                            failed_drag_starts.len()
                        ),
                    );
                } else {
                    stall_count = 0;
                    failed_drag_starts.clear();
                }
            }
            last_center = Some((cur_x, cur_y));

            let stall_offset = if stall_count > 0 {
                let offsets: &[(f32, f32)] = &[
                    (180.0, 0.0),
                    (-180.0, 0.0),
                    (0.0, 140.0),
                    (0.0, -140.0),
                    (220.0, 120.0),
                    (-220.0, -120.0),
                ];
                offsets[(stall_count - 1) % offsets.len()]
            } else {
                (0.0, 0.0)
            };
            let drag = compute_bigmap_drag_avoiding_icons(
                cx,
                cy,
                &bigmap.projection,
                is_teyvat,
                stall_offset,
                &failed_drag_starts,
            );
            let (x1, y1, x2, y2) = (drag.x1, drag.y1, drag.x2, drag.y2);
            last_drag_start = Some((x1 as f32, y1 as f32));
            if drag.avoided_icon {
                host.on_log(
                    LogLevel::Debug,
                    format!(
                        "TpTask: 拖动起点已避开地图图标 -> ({x1},{y1}) (距最近传送图标 {:.0}px)",
                        drag.min_icon_clearance_px
                    ),
                );
            }

            host.on_log(
                LogLevel::Info,
                format!(
                    "TpTask: 拖拽大地图 step={} zoom≈{est_zoom:.2} cur=({cur_x:.0},{cur_y:.0}) tp=({tp_x:.0},{tp_y:.0}) click=({cx:.0},{cy:.0}) drag=({x1},{y1})->({x2},{y2}) inliers={}",
                    step + 1,
                    bigmap.inliers
                ),
            );
            host.mouse_drag_client(x1, y1, x2, y2);
            host.sleep_ms(320);

            bigmap = match host.capture_bigmap()? {
                Some(bm) if bm.inliers >= 12 => bm,
                _ => {
                    last_center = None;
                    host.sleep_ms(250);
                    if let Some(bm) = host.capture_bigmap()?
                        && bm.inliers >= 12
                    {
                        bm
                    } else if let Some(bm) = Self::capture_bigmap_after_zoom(host, w, h, -12, 260)?
                        && bm.inliers >= 12
                    {
                        bm
                    } else if let Some(bm) = Self::capture_bigmap_after_zoom(host, w, h, -12, 260)?
                        && bm.inliers >= 12
                    {
                        bm
                    } else if is_teyvat && !recovery_reanchored {
                        recovery_reanchored = true;
                        let target_anchor = Self::closest_country_anchor(tp_x, tp_y)
                            .or_else(|| should_switch_country(None, tp_x, tp_y));
                        if let Some(anchor) = target_anchor
                            && Self::switch_country_map(host, anchor, w, h)?
                        {
                            // 重切地区后允许重新缩小视野，避免在低缩放下再次拖入空白海域。
                            zoom_outs = 0;
                            failed_drag_starts.clear();
                            last_drag_start = None;
                            host.sleep_ms(300);
                            if let Some(bm) = host.capture_bigmap()?
                                && bm.inliers >= 12
                            {
                                // 重切地区后若仍处于较近缩放，先拉远视野避免再次拖入空白海域。
                                let rz = estimate_bigmap_zoom_level(&bm.projection);
                                if rz < 3.8
                                    && let Some(zoomed) = Self::capture_bigmap_after_zoom_to(
                                        host,
                                        w,
                                        h,
                                        rz,
                                        BIGMAP_ZOOM_OUT_TARGET_ZOOM,
                                        -12,
                                        260,
                                    )?
                                    && zoomed.inliers >= 12
                                {
                                    zoomed
                                } else {
                                    bm
                                }
                            } else if let Some(bm) =
                                Self::capture_bigmap_after_zoom(host, w, h, -12, 260)?
                                && bm.inliers >= 12
                            {
                                bm
                            } else {
                                return Err("拖拽大地图后 SIFT 定位失效（重切地区后仍失败）".to_string());
                            }
                        } else {
                            return Err("拖拽大地图后 SIFT 定位失效".to_string());
                        }
                    } else {
                        return Err("拖拽大地图后 SIFT 定位失效".to_string());
                    }
                }
            };
        }

        let Some((click_x, click_y)) = selected_click else {
            return Err(format!("拖拽超过上限仍未接近传送点 ({tp_x:.1}, {tp_y:.1})"));
        };

        let first_outcome = Self::confirm_teleport_panel(host)?;
        if first_outcome == ConfirmPanelOutcome::Confirmed {
            return Ok(());
        }

        // First click missed the teleport button — close accidental pin popup if present,
        // then retry click once and fallback to slight zoom-in + re-locate + click.
        let w = bigmap.projection.frame_width;
        let h = bigmap.projection.frame_height;
        let mut retry_x = click_x;
        let mut retry_y = click_y - 6.0;
        if first_outcome == ConfirmPanelOutcome::AddPinPopup {
            host.on_log(
                LogLevel::Warn,
                format!(
                    "TpTask: 首次点击 ({:.0}, {:.0}) 误触空地弹出标记面板，关闭面板后重新定位点击",
                    click_x, click_y
                ),
            );
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(260);
            let recovered_bm = match host.capture_bigmap()? {
                Some(bm) if bm.inliers >= 12 => Some(bm),
                _ => match Self::ensure_bigmap_open(host, tp_x, tp_y) {
                    Ok(bm) => Some(bm),
                    Err(err) => {
                        host.on_log(
                            LogLevel::Warn,
                            format!("TpTask: 误触标记面板后重新打开大地图失败: {err}"),
                        );
                        None
                    }
                },
            };
            if let Some(bm) = recovered_bm
                && let Some((rx, ry)) = project_bigmap_click(&bm.projection, tp_x, tp_y)
            {
                retry_x = rx;
                retry_y = ry;
            }
        } else {
            host.on_log(
                LogLevel::Warn,
                format!(
                    "TpTask: 首次点击 ({:.0}, {:.0}) 未识别到传送确认按钮，重试点击一次",
                    click_x, click_y
                ),
            );
        }
        host.mouse_left_click_client(retry_x.round() as i32, retry_y.round() as i32);
        host.sleep_ms(450);
        let second_outcome = Self::confirm_teleport_panel(host)?;
        if second_outcome == ConfirmPanelOutcome::Confirmed {
            return Ok(());
        }
        if second_outcome == ConfirmPanelOutcome::AddPinPopup {
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(260);
            if !matches!(host.capture_bigmap()?, Some(bm) if bm.inliers >= 12)
                && let Err(err) = Self::ensure_bigmap_open(host, tp_x, tp_y)
            {
                host.on_log(
                    LogLevel::Warn,
                    format!("TpTask: 二次误触标记面板后重新打开大地图失败: {err}"),
                );
            }
        }

        host.on_log(
            LogLevel::Warn,
            "TpTask: 重试点击仍未命中传送面板，尝试轻微放大 (+3) 后重新定位点击".to_string(),
        );
        if let Some(bm) = Self::capture_bigmap_after_zoom(host, w, h, 3, 240)?
            && bm.inliers >= 12
            && let Some((rx, ry)) = project_bigmap_click(&bm.projection, tp_x, tp_y)
        {
            host.mouse_left_click_client(rx.round() as i32, ry.round() as i32);
            host.sleep_ms(450);
            if Self::confirm_teleport_panel(host)? == ConfirmPanelOutcome::Confirmed {
                return Ok(());
            }
        }

        host.key_tap(VK_ESCAPE, 40);
        Err("TpTask: 点击地图点位后未识别到「传送」确认按钮".to_string())
    }

    fn switch_to_ground_map_layer_if_needed<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<bool, String> {
        let mut clicked_switch = false;
        let mut clicked_ground = false;

        for attempt in 0..10 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let buttons = host.detect_bigmap_layer_buttons()?;
            if let Some((gx, gy)) = buttons.to_ground {
                if !clicked_ground {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 检测到分层地图界面，点击切回地表图层 ({gx}, {gy})"),
                    );
                    host.mouse_left_click_client(gx, gy);
                    host.sleep_ms(260);
                    clicked_ground = true;
                    continue;
                }
                if buttons.underground_switch.is_none() && attempt >= 1 {
                    return Ok(true);
                }
            } else if let Some((sx, sy)) = buttons.underground_switch {
                if !clicked_switch {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 检测到分层地图开关 ({sx}, {sy})，点击展开图层列表"),
                    );
                    host.mouse_left_click_client(sx, sy);
                    host.sleep_ms(260);
                    clicked_switch = true;
                    continue;
                }
            } else {
                return Ok(clicked_ground || clicked_switch);
            }

            host.sleep_ms(140);
        }

        Ok(clicked_ground || clicked_switch)
    }

    fn ensure_bigmap_open<H: PathingHost + ?Sized>(
        host: &mut H,
        tp_x: f64,
        tp_y: f64,
    ) -> Result<BigMapObservation, String> {
        let mut waited_post_open_fade = false;
        let mut tried_area_switch = false;
        let mut retried_open_m = false;
        for attempt in 0..6 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            host.ensure_focus()?;
            let bm_res = if attempt == 0 {
                host.probe_bigmap()
            } else {
                host.capture_bigmap()
            };
            match bm_res {
                Ok(Some(bm)) if bm.inliers >= 12 => {
                    let cx = (bm.projection.game_tl_x + bm.projection.game_br_x) * 0.5;
                    let cy = (bm.projection.game_tl_y + bm.projection.game_br_y) * 0.5;
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 大地图 SIFT 定位成功 (map={}, attempt={}, inliers={}, center=({cx:.1}, {cy:.1}))",
                            host.active_map_name(),
                            attempt + 1,
                            bm.inliers,
                        ),
                    );
                    return Ok(bm);
                }
                Ok(Some(bm)) => {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 第 {} 次大地图定位内点不足 (inliers={} < 12)，检查分层图层或调整视图",
                            attempt + 1,
                            bm.inliers
                        ),
                    );
                }
                Ok(None) => {
                    host.on_log(
                        LogLevel::Debug,
                        format!(
                            "TpTask: 第 {} 次检测大地图未匹配 (map={})，尝试打开、切图或缩放地图",
                            attempt + 1,
                            host.active_map_name()
                        ),
                    );
                }
                Err(err) => return Err(format!("TpTask: 大地图识别出错: {err}")),
            }

            if Self::switch_to_ground_map_layer_if_needed(host)? {
                host.sleep_ms(320);
                continue;
            }

            if attempt == 0 {
                host.key_tap(VK_M, 50);
                host.sleep_ms(1050);
                continue;
            }

            // 按 M 后首次复检未命中时，先补等 350ms 避开大地图开图淡入尾声，
            // 避免急着点击右下角地区抽屉把已在目标附近的地图拉到默认国家中心。
            if !waited_post_open_fade {
                waited_post_open_fade = true;
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 开图后首检未命中 (map={})，补等 350ms 等待大地图淡入后再重试",
                        host.active_map_name()
                    ),
                );
                host.sleep_ms(350);
                continue;
            }

            // 打开大地图后仍未命中当前目标地图（常见于提瓦特 <-> 渊下宫/层岩/旧日之海/远古圣山/空之神殿/霜月跨图传送）：
            // 通过右下角地区列表切换到目标地图或最近国家。
            if !tried_area_switch {
                tried_area_switch = true;
                let map_name = host.active_map_name().to_string();
                let (w, h) = host.viewport_size();
                let mut still_in_world = false;
                if let Some((display_name, aliases)) = submap_switch_aliases(&map_name) {
                    host.on_log(
                        LogLevel::Info,
                        format!("TpTask: 当前不在子地图 [{display_name}]，尝试通过地区抽屉切换"),
                    );
                    match Self::switch_area_by_aliases_ex(host, display_name, aliases, w, h)? {
                        AreaSwitchOutcome::Switched => {
                            host.sleep_ms(500);
                            continue;
                        }
                        AreaSwitchOutcome::StillInWorld => still_in_world = true,
                        AreaSwitchOutcome::NotFound => {}
                    }
                } else if is_teyvat_map(&map_name)
                    && let Some(anchor) = should_switch_country(None, tp_x, tp_y)
                {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "TpTask: 大地图未匹配提瓦特，尝试通过地区抽屉切回 [{}]",
                            anchor.name
                        ),
                    );
                    match Self::switch_area_by_aliases_ex(
                        host,
                        anchor.name,
                        anchor.aliases,
                        w,
                        h,
                    )? {
                        AreaSwitchOutcome::Switched => {
                            host.sleep_ms(500);
                            continue;
                        }
                        AreaSwitchOutcome::StillInWorld => still_in_world = true,
                        AreaSwitchOutcome::NotFound => {}
                    }
                }
                if still_in_world && !retried_open_m {
                    retried_open_m = true;
                    tried_area_switch = false;
                    host.on_log(
                        LogLevel::Warn,
                        "TpTask: OCR 确认仍在大世界 HUD（可能首下 M 被吞），补按 M 打开大地图"
                            .to_string(),
                    );
                    host.key_tap(VK_M, 50);
                    host.sleep_ms(850);
                    continue;
                }
            }

            host.mouse_wheel_zoom(-10);
            host.sleep_ms(850);
        }
        Err(format!(
            "TpTask: 打开大地图后仍无法通过 SIFT 定位当前视图 (map={})",
            host.active_map_name()
        ))
    }

    fn switch_country_map<H: PathingHost + ?Sized>(
        host: &mut H,
        anchor: &CountryAnchor,
        frame_width: u32,
        frame_height: u32,
    ) -> Result<bool, String> {
        Self::switch_area_by_aliases(host, anchor.name, anchor.aliases, frame_width, frame_height)
    }

    fn switch_area_by_aliases_ex<H: PathingHost + ?Sized>(
        host: &mut H,
        display_name: &str,
        raw_aliases: &[&str],
        frame_width: u32,
        frame_height: u32,
    ) -> Result<AreaSwitchOutcome, String> {
        let w = frame_width.max(640) as f32;
        let h = frame_height.max(360) as f32;
        let scale = (w / 1920.0).min(h / 1080.0);

        // Mirrors C# TpTask.TrySwitchArea: click bottom-right region switcher button.
        let btn_x = (w - 160.0 * scale).round() as i32;
        let btn_y = (h - 60.0 * scale).round() as i32;
        host.on_log(
            LogLevel::Info,
            format!(
                "TpTask: 点击右下角地区按钮 ({btn_x},{btn_y}) (视口 {frame_width}x{frame_height}, scale={scale:.2}) 寻找 [{display_name}]"
            ),
        );
        host.mouse_left_click_client(btn_x, btn_y);
        host.sleep_ms(120);

        let aliases: Vec<String> = raw_aliases
            .iter()
            .map(|a| normalize_region_ocr_text(a))
            .collect();
        let mut last_candidates = Vec::new();
        let mut world_hud_streak = 0usize;

        for _attempt in 0..16 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let hits = host.capture_ocr_roi(0.66, 0.0, 1.0, 1.0)?;
            last_candidates = hits.iter().map(|h| h.text.clone()).collect();

            let matched = hits
                .iter()
                .filter(|hit| {
                    let norm = normalize_region_ocr_text(&hit.text);
                    !norm.is_empty() && aliases.iter().any(|alias| norm.contains(alias))
                })
                .max_by_key(|hit| hit.center_y);

            if let Some(hit) = matched {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: OCR 命中地区 [{display_name}] -> '{}' ({}, {})，点击切换",
                        hit.text, hit.center_x, hit.center_y
                    ),
                );
                host.mouse_left_click_client(hit.center_x, hit.center_y);
                host.sleep_ms(480);
                return Ok(AreaSwitchOutcome::Switched);
            }

            let has_map_label = hits.iter().any(|h| h.text.contains("地图"));
            let skill_keys = ["E", "Q", "R"]
                .iter()
                .filter(|k| hits.iter().any(|h| h.text.trim() == **k))
                .count();
            if !has_map_label && skill_keys >= 2 {
                world_hud_streak += 1;
                if world_hud_streak >= 2 {
                    host.on_log(
                        LogLevel::Warn,
                        format!(
                            "TpTask: 切换地区 [{display_name}] 连续检测到世界 HUD（E/Q/R），提前退出并判定地图未打开"
                        ),
                    );
                    return Ok(AreaSwitchOutcome::StillInWorld);
                }
            } else {
                world_hud_streak = 0;
            }
            host.sleep_ms(80);
        }

        host.on_log(
            LogLevel::Warn,
            format!(
                "TpTask: 切换地区 [{display_name}] 未在右侧菜单识别到匹配项，OCR候选: {:?}，将回退直接拖拽地图",
                last_candidates
            ),
        );
        // Close region drawer if still open before falling back to dragging.
        host.mouse_left_click_client((w * 0.45).round() as i32, (h * 0.50).round() as i32);
        host.sleep_ms(150);
        Ok(AreaSwitchOutcome::NotFound)
    }

    fn switch_area_by_aliases<H: PathingHost + ?Sized>(
        host: &mut H,
        display_name: &str,
        raw_aliases: &[&str],
        frame_width: u32,
        frame_height: u32,
    ) -> Result<bool, String> {
        Ok(matches!(
            Self::switch_area_by_aliases_ex(
                host,
                display_name,
                raw_aliases,
                frame_width,
                frame_height
            )?,
            AreaSwitchOutcome::Switched
        ))
    }

    fn normalize_teleport_ocr(text: &str) -> String {
        text.trim()
            .chars()
            .filter(|c| !c.is_whitespace() && !c.is_ascii_punctuation())
            .filter(|c| !matches!(c, '·' | '，' | '。' | '、' | '！' | '？' | '：' | '；' | '（' | '）' | '「' | '」' | '【' | '】'))
            .map(|c| match c {
                '傳' => '传',
                '錨' => '锚',
                '點' => '点',
                    '祕' => '秘',
                _ => c,
            })
            .collect::<String>()
            .to_ascii_lowercase()
    }

    fn confirm_teleport_panel<H: PathingHost + ?Sized>(
        host: &mut H,
    ) -> Result<ConfirmPanelOutcome, String> {
        // First pass scans only the bottom-right "传送" button box (~3% of screen vs ~32% full panel).
        // On miss, immediately widen to the full right panel to catch overlapping lists or AddPinPopup.
        const NARROW_ROI: (f32, f32, f32, f32) = (0.76, 0.85, 0.99, 0.98);
        const FULL_ROI: (f32, f32, f32, f32) = (0.55, 0.25, 0.99, 0.98);

        let mut clicked_candidates: Vec<(String, i32, i32)> = Vec::new();
        let mut last_hits: Vec<String> = Vec::new();
        let mut ocr_ms: u128 = 0;

        for attempt in 0..5 {
            if host.is_cancelled() {
                return Err("已取消".to_string());
            }
            let roi = if attempt == 0 { NARROW_ROI } else { FULL_ROI };
            let roi_label = if attempt == 0 { "btn" } else { "full" };
            let ocr_started = Instant::now();
            let hits = host.capture_ocr_roi(roi.0, roi.1, roi.2, roi.3)?;
            ocr_ms += ocr_started.elapsed().as_millis();
            last_hits = hits.iter().map(|h| format!("'{}'@({},{})", h.text, h.center_x, h.center_y)).collect();

            // Prioritize exact "传送" / "teleport", picking the bottom-most hit.
            let exact = hits
                .iter()
                .filter(|h| {
                    let norm = Self::normalize_teleport_ocr(&h.text);
                    norm == "传送" || norm == "teleport"
                })
                .max_by_key(|h| h.center_y);

            let fallback = if exact.is_none() {
                hits.iter()
                    .filter(|h| {
                        let norm = Self::normalize_teleport_ocr(&h.text);
                        (norm.contains("传送") && !norm.contains("锚点")) || norm == "teleport"
                    })
                    .max_by_key(|h| h.center_y)
            } else {
                None
            };

            if let Some(tp_btn) = exact.or(fallback) {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 确认传送按钮 '{}' @ ({},{}) (第 {} 次, roi={roi_label}, ocr={ocr_ms}ms)",
                        tp_btn.text,
                        tp_btn.center_x,
                        tp_btn.center_y,
                        attempt + 1
                    ),
                );
                host.mouse_left_click_client(tp_btn.center_x, tp_btn.center_y);
                host.sleep_ms(200);
                return Ok(ConfirmPanelOutcome::Confirmed);
            }

            // On narrow-ROI miss, immediately retry with full right panel without sleeping.
            if attempt == 0 {
                continue;
            }

            let is_add_pin_popup = hits.iter().any(|h| {
                let norm = Self::normalize_teleport_ocr(&h.text);
                norm.contains("总标记")
                    || norm.contains("添加标记")
                    || norm.contains("自定义标记")
                    || norm.contains("totalpins")
            });
            if is_add_pin_popup {
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "TpTask: 检测到自定义标记面板（非传送按钮），跳过剩余重试 OCR (ocr={ocr_ms}ms): {last_hits:?}"
                    ),
                );
                return Ok(ConfirmPanelOutcome::AddPinPopup);
            }

            if attempt < 4
                && let Some(cand) = hits.iter().find(|h| {
                    let norm = Self::normalize_teleport_ocr(&h.text);
                    let is_pin = norm.contains("传送锚点")
                        || norm.contains("七天神像")
                        || norm.contains("秘境")
                        || norm.contains("anchor")
                        || norm.contains("statue")
                        || norm.contains("domain");
                    if !is_pin {
                        return false;
                    }
                    !clicked_candidates.iter().any(|(prev_norm, px, py)| {
                        prev_norm == &norm
                            && (h.center_x - px).abs() <= 20
                            && (h.center_y - py).abs() <= 20
                    })
                })
            {
                let norm = Self::normalize_teleport_ocr(&cand.text);
                clicked_candidates.push((norm, cand.center_x, cand.center_y));
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "TpTask: 命中重叠候选「{}」@ ({},{}), 尝试展开",
                        cand.text, cand.center_x, cand.center_y
                    ),
                );
                host.mouse_left_click_client(cand.center_x, cand.center_y);
                host.sleep_ms(400);
                continue;
            }
            host.sleep_ms(250);
        }

        host.on_log(
            LogLevel::Warn,
            format!("TpTask: 未识别到「传送」确认按钮 (ocr={ocr_ms}ms)，末次 OCR 命中: {last_hits:?}"),
        );
        Ok(ConfirmPanelOutcome::NotFound)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmPanelOutcome {
    Confirmed,
    AddPinPopup,
    NotFound,
}

#[cfg(test)]
mod tests {
    use super::{ConfirmPanelOutcome, TpTask, slider_client_pos, slider_drag_endpoints};
    use crate::executor::{BigMapObservation, MinimapObservation, OcrHit, PathingHost};
    use bgi_control::LogLevel;
    use std::time::Instant;

    #[test]
    fn closest_country_anchor_prefers_nod_krai_for_resort() {
        let anchor = TpTask::closest_country_anchor(13616.8, 380.3).expect("anchor");
        assert_eq!(anchor.name, "挪德卡莱");
    }

    #[test]
    fn slider_client_pos_matches_1080p_and_ultrawide_calibration() {
        assert_eq!(slider_client_pos(1.0, 1920, 1080), (48, 468));
        assert_eq!(slider_client_pos(6.0, 1920, 1080), (48, 612));
        // 实测 screenshot: z=3.37 -> y≈534.6, z=5.13 -> y≈584.7
        let (_, y337) = slider_client_pos(3.37, 1920, 1080);
        let (_, y513) = slider_client_pos(5.13, 1920, 1080);
        assert!((y337 - 535).abs() <= 2, "got {y337}");
        assert!((y513 - 585).abs() <= 2, "got {y513}");
        // 超宽屏 2560x1080：按左边缘垂直居中 anchors，scale=1.0
        assert_eq!(slider_client_pos(1.0, 2560, 1080), (48, 468));
        // 2K 2560x1440：scale = 4/3
        let (x2k, y2k) = slider_client_pos(1.0, 2560, 1440);
        assert_eq!(x2k, 63);
        assert_eq!(y2k, 624);
    }

    #[test]
    fn slider_drag_endpoints_nudges_extreme_start_inward() {
        let (top_start, top_end) = slider_drag_endpoints(1.01, 5.40, 1920, 1080);
        assert_eq!(top_start, slider_client_pos(1.20, 1920, 1080));
        assert!(top_start.1 > 468, "expected inward offset from y=468, got {}", top_start.1);
        assert_eq!(top_end, slider_client_pos(5.40, 1920, 1080));

        let (bot_start, bot_end) = slider_drag_endpoints(6.0, 2.40, 1920, 1080);
        assert_eq!(bot_start, slider_client_pos(5.80, 1920, 1080));
        assert!(bot_start.1 < 612, "expected inward offset from y=612, got {}", bot_start.1);
        assert_eq!(bot_end, slider_client_pos(2.40, 1920, 1080));

        let (mid_start, mid_end) = slider_drag_endpoints(3.0, 5.0, 1920, 1080);
        assert_eq!(mid_start, slider_client_pos(3.0, 1920, 1080));
        assert_eq!(mid_end, slider_client_pos(5.0, 1920, 1080));
    }

    #[test]
    fn confirm_teleport_panel_scans_narrow_roi_first_then_widens() {
        struct RoiRecorderHost {
            rois: Vec<(f32, f32, f32, f32)>,
            sleeps: Vec<u64>,
        }
        impl PathingHost for RoiRecorderHost {
            fn is_cancelled(&self) -> bool { false }
            fn dpi_scale(&self) -> f32 { 1.0 }
            fn focus_game_window(&mut self) {}
            fn capture_minimap(&mut self, _: Option<(f32, f32)>) -> Result<Option<MinimapObservation>, String> { Ok(None) }
            fn capture_bigmap(&mut self) -> Result<Option<BigMapObservation>, String> { Ok(None) }
            fn capture_ocr_roi(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) -> Result<Vec<OcrHit>, String> {
                self.rois.push((x0, y0, x1, y1));
                if x0 < 0.70 {
                    Ok(vec![OcrHit { text: "总标记".into(), center_x: 1500, center_y: 400, confidence: 1.0 }])
                } else {
                    Ok(Vec::new())
                }
            }
            fn key_tap_checked(&mut self, _: u16, _: u64, _: (u32, u32), _: Instant) -> Result<(), String> { Ok(()) }
            fn set_minimap_prev_pos(&mut self, _: f32, _: f32) {}
            fn reset_minimap_prev_pos(&mut self) {}
            fn sleep_ms(&mut self, ms: u64) { self.sleeps.push(ms); }
            fn key_down(&mut self, _: u16) {}
            fn key_up(&mut self, _: u16) {}
            fn key_tap(&mut self, _: u16, _: u64) {}
            fn mouse_move_rel(&mut self, _: i32, _: i32) {}
            fn mouse_left_click(&mut self) {}
            fn mouse_left_click_client(&mut self, _: i32, _: i32) {}
            fn mouse_drag_client(&mut self, _: i32, _: i32, _: i32, _: i32) {}
            fn mouse_wheel(&mut self, _: i32) {}
            fn release_all_keys(&mut self) {}
            fn on_progress(&mut self, _: usize, _: usize) {}
            fn on_log(&mut self, _: LogLevel, _: String) {}
        }
        let mut host = RoiRecorderHost { rois: Vec::new(), sleeps: Vec::new() };
        let outcome = TpTask::confirm_teleport_panel(&mut host).unwrap();
        assert_eq!(outcome, ConfirmPanelOutcome::AddPinPopup);
        assert_eq!(host.rois.len(), 2);
        assert_eq!(host.rois[0], (0.76, 0.85, 0.99, 0.98));
        assert_eq!(host.rois[1], (0.55, 0.25, 0.99, 0.98));
        assert!(host.sleeps.is_empty(), "must widen immediately without sleeping");
    }
}
