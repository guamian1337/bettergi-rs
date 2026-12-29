#[allow(unused_imports)]
use super::*;

impl CvOcrServices {
    pub(crate) fn set_last_minimap_pos(&self, pos: Option<(f32, f32)>) {
        let mut map = self.map.lock().unwrap();
        map.last_minimap_pos = pos;
        if let Some(localizer) = map.minimap.as_mut() {
            if pos.is_some() {
                localizer.commit_last_layer();
            } else {
                localizer.reset_last_layer();
            }
        }
        if pos.is_none() {
            map.consecutive_minimap_template_misses = 0;
        }
    }

    pub(crate) fn set_minimap_match_method(&self, method: Option<String>) {
        let mut map = self.map.lock().unwrap();
        map.minimap_match_method = method
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub(crate) fn active_map_kind(&self) -> SceneMapKind {
        self.map.lock().unwrap().active_map
    }

    pub(crate) fn set_active_map(&self, map_name: &str) {
        let next = SceneMapKind::from_name(map_name).unwrap_or_else(|| {
            self.log_pub.emit(
                LogLevel::Warn,
                "CV",
                format!("未知地图名「{map_name}」，回退使用 Teyvat"),
            );
            SceneMapKind::Teyvat
        });
        let mut map = self.map.lock().unwrap();
        if map.active_map != next {
            map.active_map = next;
            map.last_minimap_pos = None;
            map.consecutive_minimap_template_misses = 0;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "切换活动场景地图 -> {} ({})",
                    next.display_name(),
                    next.as_str()
                ),
            );
        }
    }

    pub(crate) fn detect_bigmap_layer_buttons_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<BigMapLayerButtons, String> {
        let btns = with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            let matcher = self.ensure_ui_matcher_locked(&mut tpl)?;
            matcher
                .detect_bigmap_layer_buttons_view(full_bgr)
                .map_err(|e| e.to_string())
        })?;
        Ok(BigMapLayerButtons {
            underground_switch: btns.underground_switch.map(|(x, y, _)| (x, y)),
            to_ground: btns.to_ground.map(|(x, y, _)| (x, y)),
        })
    }

    pub(crate) fn detect_paimon_menu_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<bool, String> {
        let Some(paimon_rect) = paimon_menu_roi_rect(width, height) else {
            return Ok(false);
        };
        let bpp = if is_bgr24 { 3usize } else { 4usize };
        let stride = (width as usize)
            .checked_mul(bpp)
            .ok_or_else(|| "Frame stride overflow".to_string())?;
        let start = (paimon_rect.y as usize)
            .checked_mul(stride)
            .and_then(|row| {
                (paimon_rect.x as usize)
                    .checked_mul(bpp)
                    .and_then(|col| row.checked_add(col))
            })
            .ok_or_else(|| "Paimon ROI offset overflow".to_string())?;
        let sub_slice = bytes
            .get(start..)
            .ok_or_else(|| "Frame buffer too small for Paimon ROI".to_string())?;
        let mut tpl = self.templates.lock().unwrap();
        let matcher = self.ensure_ui_screens_locked(&mut tpl)?;
        with_strided_image_view(
            sub_slice,
            paimon_rect.width,
            paimon_rect.height,
            stride,
            is_bgr24,
            |roi_bgr| {
                matcher
                    .detect_paimon_menu_in_roi_view(roi_bgr, width as i32, height as i32)
                    .map_err(|e| e.to_string())
            },
        )
    }

    pub(crate) fn detect_paimon_menu_view(
        &self,
        view: &bgi_capture::FrameView,
    ) -> Result<bool, String> {
        let Some(paimon_rect) = paimon_menu_roi_rect(view.full_width, view.full_height) else {
            return Ok(false);
        };
        let (sub_slice, stride) = view
            .subrect_view(paimon_rect)
            .ok_or_else(|| "FrameView does not cover Paimon ROI".to_string())?;
        let mut tpl = self.templates.lock().unwrap();
        let matcher = self.ensure_ui_screens_locked(&mut tpl)?;
        with_strided_image_view(
            sub_slice,
            paimon_rect.width,
            paimon_rect.height,
            stride,
            view.format.is_bgr24(),
            |roi_bgr| {
                matcher
                    .detect_paimon_menu_in_roi_view(
                        roi_bgr,
                        view.full_width as i32,
                        view.full_height as i32,
                    )
                    .map_err(|e| e.to_string())
            },
        )
    }

    pub(crate) fn detect_motion_status_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<MotionStatus, String> {
        let motion_rect = motion_status_roi_rect(width, height)
            .ok_or_else(|| "Invalid motion status ROI for frame size".to_string())?;
        let bpp = if is_bgr24 { 3usize } else { 4usize };
        let stride = (width as usize)
            .checked_mul(bpp)
            .ok_or_else(|| "Frame stride overflow".to_string())?;
        let start = (motion_rect.y as usize)
            .checked_mul(stride)
            .and_then(|row| {
                (motion_rect.x as usize)
                    .checked_mul(bpp)
                    .and_then(|col| row.checked_add(col))
            })
            .ok_or_else(|| "Motion status ROI offset overflow".to_string())?;
        let sub_slice = bytes
            .get(start..)
            .ok_or_else(|| "Frame buffer too small for motion status ROI".to_string())?;
        let mut tpl = self.templates.lock().unwrap();
        let matcher = self.ensure_ui_matcher_locked(&mut tpl)?;
        let status = with_strided_image_view(
            sub_slice,
            motion_rect.width,
            motion_rect.height,
            stride,
            is_bgr24,
            |motion_bgr| {
                matcher
                    .detect_motion_status_roi_view(motion_bgr, width as i32, height as i32)
                    .map_err(|e| e.to_string())
            },
        )?;
        Ok(map_motion_status(status))
    }

    pub(crate) fn detect_motion_status_view(
        &self,
        view: &bgi_capture::FrameView,
    ) -> Result<MotionStatus, String> {
        let motion_rect = motion_status_roi_rect(view.full_width, view.full_height)
            .ok_or_else(|| "Invalid motion status ROI for frame size".to_string())?;
        let (sub_slice, stride) = view
            .subrect_view(motion_rect)
            .ok_or_else(|| "FrameView does not cover motion status ROI".to_string())?;
        let mut tpl = self.templates.lock().unwrap();
        let matcher = self.ensure_ui_matcher_locked(&mut tpl)?;
        let status = with_strided_image_view(
            sub_slice,
            motion_rect.width,
            motion_rect.height,
            stride,
            view.format.is_bgr24(),
            |motion_bgr| {
                matcher
                    .detect_motion_status_roi_view(
                        motion_bgr,
                        view.full_width as i32,
                        view.full_height as i32,
                    )
                    .map_err(|e| e.to_string())
            },
        )?;
        Ok(map_motion_status(status))
    }

    pub(crate) fn locate_minimap_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prev_override: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        self.locate_minimap_step_ex(bytes, width, height, is_bgr24, prev_override, true, None)
    }

    pub(crate) fn locate_minimap_step_ex(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prev_override: Option<(f32, f32)>,
        allow_global_fallback: bool,
        angle_prior: Option<f32>,
    ) -> Result<Option<MinimapObservation>, String> {
        let rect = minimap_roi_rect(width, height);
        let bpp = if is_bgr24 { 3usize } else { 4usize };
        let stride = (width as usize)
            .checked_mul(bpp)
            .ok_or_else(|| "Frame stride overflow".to_string())?;
        let start = (rect.y as usize)
            .checked_mul(stride)
            .and_then(|row| {
                (rect.x as usize)
                    .checked_mul(bpp)
                    .and_then(|col| row.checked_add(col))
            })
            .ok_or_else(|| "Minimap ROI offset overflow".to_string())?;
        let sub_slice = bytes
            .get(start..)
            .ok_or_else(|| "Frame buffer too small for minimap ROI".to_string())?;
        let Some(m) = with_strided_image_view(
            sub_slice,
            rect.width,
            rect.height,
            stride,
            is_bgr24,
            |roi_bgr| {
                if rect.width == 212 && rect.height == 212 {
                    self.locate_minimap_from_bgr_ex(
                        roi_bgr,
                        prev_override,
                        allow_global_fallback,
                        angle_prior,
                    )
                } else {
                    let owned = bgi_cv::CvImage::from_view(roi_bgr).map_err(|e| e.to_string())?;
                    let resized = if rect.width > 212 {
                        owned.resize_area(212, 212)
                    } else {
                        owned.resize_cubic(212, 212)
                    }
                    .map_err(|e| e.to_string())?;
                    let resized_view = resized.as_image_view().map_err(|e| e.to_string())?;
                    self.locate_minimap_from_bgr_ex(
                        resized_view,
                        prev_override,
                        allow_global_fallback,
                        angle_prior,
                    )
                }
            },
        )?
        else {
            return Ok(None);
        };
        let motion = self
            .detect_motion_status_step(bytes, width, height, is_bgr24)
            .unwrap_or(MotionStatus::Normal);
        Ok(Some(MinimapObservation {
            game_x: m.game_x,
            game_y: m.game_y,
            confidence: m.confidence,
            camera_angle: m.camera_angle,
            camera_confidence: m.camera_confidence,
            motion,
        }))
    }

    pub(crate) fn locate_minimap_step_view_ex(
        &self,
        view: &bgi_capture::FrameView,
        prev_override: Option<(f32, f32)>,
        include_motion: bool,
        allow_global_fallback: bool,
        angle_prior: Option<f32>,
    ) -> Result<Option<MinimapObservation>, String> {
        let rect = minimap_roi_rect(view.full_width, view.full_height);
        if !view.covers(rect) {
            return Err("FrameView does not cover minimap ROI".to_string());
        }
        let (sub_slice, stride) = view
            .subrect_view(rect)
            .ok_or_else(|| "FrameView does not cover minimap ROI".to_string())?;
        let Some(m) = with_strided_image_view(
            sub_slice,
            rect.width,
            rect.height,
            stride,
            view.format.is_bgr24(),
            |roi_bgr| {
                if rect.width == 212 && rect.height == 212 {
                    self.locate_minimap_from_bgr_ex(
                        roi_bgr,
                        prev_override,
                        allow_global_fallback,
                        angle_prior,
                    )
                } else {
                    let owned = bgi_cv::CvImage::from_view(roi_bgr).map_err(|e| e.to_string())?;
                    let resized = if rect.width > 212 {
                        owned.resize_area(212, 212)
                    } else {
                        owned.resize_cubic(212, 212)
                    }
                    .map_err(|e| e.to_string())?;
                    let resized_view = resized.as_image_view().map_err(|e| e.to_string())?;
                    self.locate_minimap_from_bgr_ex(
                        resized_view,
                        prev_override,
                        allow_global_fallback,
                        angle_prior,
                    )
                }
            },
        )?
        else {
            return Ok(None);
        };
        let motion = if include_motion {
            if let Some(motion_rect) = motion_status_roi_rect(view.full_width, view.full_height)
                && let Some((motion_slice, motion_stride)) = view.subrect_view(motion_rect)
            {
                let mut tpl = self.templates.lock().unwrap();
                let matcher = self.ensure_ui_matcher_locked(&mut tpl)?;
                with_strided_image_view(
                    motion_slice,
                    motion_rect.width,
                    motion_rect.height,
                    motion_stride,
                    view.format.is_bgr24(),
                    |motion_bgr| {
                        matcher
                            .detect_motion_status_roi_view(
                                motion_bgr,
                                view.full_width as i32,
                                view.full_height as i32,
                            )
                            .map_err(|e| e.to_string())
                    },
                )
                .map(map_motion_status)
                .unwrap_or(MotionStatus::Normal)
            } else {
                MotionStatus::Normal
            }
        } else {
            MotionStatus::Normal
        };
        Ok(Some(MinimapObservation {
            game_x: m.game_x,
            game_y: m.game_y,
            confidence: m.confidence,
            camera_angle: m.camera_angle,
            camera_confidence: m.camera_confidence,
            motion,
        }))
    }

    fn locate_minimap_from_bgr_ex(
        &self,
        minimap_bgr: bgi_cv::ImageView<'_>,
        prev_override: Option<(f32, f32)>,
        allow_global_fallback: bool,
        angle_prior: Option<f32>,
    ) -> Result<Option<bgi_cv::teyvat_minimap::MiniMapMatchOutput>, String> {
        if !TeyvatMiniMapLocalizer::has_terrain_contrast_view(minimap_bgr).unwrap_or(false) {
            return Ok(None);
        }
        let mut map = self.map.lock().unwrap();
        let hint = prev_override.or(map.last_minimap_pos);
        let active_map = map.active_map;
        let use_sift = map.uses_sift_minimap();
        let mut located = if !active_map.is_teyvat() {
            let mut hit = self
                .ensure_submap_locked(&mut map, active_map)?
                .locate_minimap_view(minimap_bgr, hint)
                .map_err(|e| e.to_string())?;
            if hit.is_none() && hint.is_some() {
                // 子地图仅 1~2 层，全局回退开销很低，避免局部特征稀疏时彻底失配
                hit = self
                    .ensure_submap_locked(&mut map, active_map)?
                    .locate_minimap_view(minimap_bgr, None)
                    .map_err(|e| e.to_string())?;
            }
            hit
        } else if use_sift {
            self.ensure_minimap_sift_locked(&mut map)?
                .locate_view(minimap_bgr, hint)
                .map_err(|e| e.to_string())?
        } else {
            self.ensure_minimap_locked(&mut map)?
                .locate_view_with_angle_prior(minimap_bgr, hint, 2, angle_prior)
                .map_err(|e| e.to_string())?
        };
        let mut used_global_fallback = false;
        let global_started = if allow_global_fallback
            && active_map.is_teyvat()
            && located.is_none()
            && hint.is_some()
        {
            used_global_fallback = true;
            self.log_pub.emit(
                LogLevel::Debug,
                "CV",
                format!("[小地图] 局部提示 {hint:?} 未命中，回退全图匹配"),
            );
            let t0 = Instant::now();
            located = if use_sift {
                self.ensure_minimap_sift_locked(&mut map)?
                    .locate_view(minimap_bgr, None)
                    .map_err(|e| e.to_string())?
            } else {
                self.ensure_minimap_locked(&mut map)?
                    .locate_view_with_angle_prior(minimap_bgr, None, 2, angle_prior)
                    .map_err(|e| e.to_string())?
            };
            Some(t0)
        } else {
            None
        };
        if active_map.is_teyvat() && located.is_none() && !use_sift {
            map.consecutive_minimap_template_misses =
                map.consecutive_minimap_template_misses.saturating_add(1);
            if map.consecutive_minimap_template_misses >= 3
                && hint.is_some()
                && self
                    .teyvat_map_dir()
                    .join("Teyvat_0_2048_SIFT.kp.bin")
                    .is_file()
            {
                if let Ok(Some(sift_hit)) = self
                    .ensure_minimap_sift_locked(&mut map)
                    .and_then(|s| s.locate_view(minimap_bgr, hint).map_err(|e| e.to_string()))
                {
                    self.log_pub.emit(
                        LogLevel::Info,
                        "CV",
                        format!(
                            "[小地图] 模板匹配连续未命中 ({} 次)，已自动回退 2048 SIFT 定位 pos=({:.1}, {:.1}) conf={:.3}",
                            map.consecutive_minimap_template_misses,
                            sift_hit.game_x,
                            sift_hit.game_y,
                            sift_hit.confidence,
                        ),
                    );
                    located = Some(sift_hit);
                }
            }
        }
        if let Some(m) = located {
            if used_global_fallback
                && let Some((hx, hy)) = hint
            {
                let jump = (m.game_x - hx).hypot(m.game_y - hy);
                let elapsed_ms = global_started
                    .map(|t| t.elapsed().as_secs_f32() * 1000.0)
                    .unwrap_or(0.0);
                if jump > 250.0 {
                    drop(map);
                    let msg = format!(
                        "[小地图] 全图回退异常跳变 ({hx:.1},{hy:.1}) -> ({:.1},{:.1}) dist={jump:.1} floor={} conf={:.4} ({elapsed_ms:.0}ms)，已丢弃避免毒化提示",
                        m.game_x, m.game_y, m.floor, m.confidence
                    );
                    let expected = (minimap_bgr.width as usize)
                        .checked_mul(minimap_bgr.height as usize)
                        .and_then(|px| px.checked_mul(3));
                    let owned_contig;
                    let bytes = if minimap_bgr.is_tight()
                        && let Some(len) = expected
                        && let Some(slice) = minimap_bgr.data.get(..len)
                    {
                        Some(slice)
                    } else if minimap_bgr.validate().is_ok() {
                        owned_contig = minimap_bgr.to_owned_image();
                        Some(owned_contig.data())
                    } else {
                        None
                    };
                    let saved = bytes.and_then(|b| {
                        self.record_failed_capture(
                            "minimap_jump",
                            &msg,
                            b,
                            minimap_bgr.width,
                            minimap_bgr.height,
                            true,
                            true,
                        )
                    });
                    if saved.is_none() {
                        self.log_pub.emit(LogLevel::Warn, "CV", msg);
                    }
                    return Ok(None);
                }
                self.log_pub.emit(
                    LogLevel::Debug,
                    "CV",
                    format!(
                        "[小地图] 全图回退命中 ({hx:.1},{hy:.1}) -> ({:.1},{:.1}) dist={jump:.1} floor={} conf={:.4} ({elapsed_ms:.0}ms)",
                        m.game_x, m.game_y, m.floor, m.confidence
                    ),
                );
            }
            map.consecutive_minimap_template_misses = 0;
            // 纯视觉层不介入运动学判定；调用方过滤后通过 set_last_minimap_pos 显式提交。
            Ok(Some(m))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn locate_bigmap_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<(bgi_pathing::BigMapProjection, usize)>, String> {
        self.locate_bigmap_step_with_save(bytes, width, height, is_bgr24, true)
    }

    pub(crate) fn locate_bigmap_step_with_save(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        save_on_fail: bool,
    ) -> Result<Option<(bgi_pathing::BigMapProjection, usize)>, String> {
        let started = Instant::now();
        let mut setup_err = None;
        let mut skipped_ui_check = None;
        let res = with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let ui_check = bgi_cv::sift_map::BigMapSiftMatcher::inspect_bigmap_ui_visible_view(full_bgr)
                .map_err(|e| e.to_string())?;
            if !ui_check.visible {
                skipped_ui_check = Some(ui_check);
                return Err("not_bigmap_ui".to_string());
            }
            let mut map = self.map.lock().unwrap();
            let kind = map.active_map;
            if !kind.is_teyvat() {
                match self.ensure_submap_locked(&mut map, kind) {
                    Ok(m) => m.locate_big_map_rect_view(full_bgr).map_err(|e| e.to_string()),
                    Err(e) => {
                        setup_err = Some(e.clone());
                        Err(e)
                    }
                }
            } else {
                match self.ensure_sift_locked(&mut map) {
                    Ok(m) => m.locate_big_map_rect_view(full_bgr).map_err(|e| e.to_string()),
                    Err(e) => {
                        setup_err = Some(e.clone());
                        Err(e)
                    }
                }
            }
        });
        if let Some(msg) = setup_err {
            return Err(msg);
        }
        if let Some(ui_check) = skipped_ui_check {
            let msg = format!(
                "[大地图 SIFT] 预检未检测到完整大地图 UI（bl_gear={:.2}, tr_close={:.2}, br_switch={:.2}, src={width}x{height}），已跳过 ({:.2}ms)",
                ui_check.bl_gear,
                ui_check.tr_close,
                ui_check.br_switch,
                started.elapsed().as_secs_f32() * 1000.0
            );
            if save_on_fail {
                self.record_failed_capture(
                    "bigmap_ui_skip",
                    &msg,
                    bytes,
                    width,
                    height,
                    is_bgr24,
                    true,
                );
            } else {
                self.log_pub.emit(LogLevel::Debug, "CV", msg);
            }
            return Ok(None);
        }
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
        match res {
            Ok(m) => {
                let span_x = m.game_tl_x - m.game_br_x;
                let span_y = m.game_tl_y - m.game_br_y;
                if m.inliers < 12 {
                    let msg = format!(
                        "[大地图 SIFT] 内点数偏低 center=({:.1},{:.1}) tl=({:.1},{:.1}) br=({:.1},{:.1}) span=({span_x:.0},{span_y:.0}) kps={} good={} inliers={} src={width}x{height} ({elapsed_ms:.1}ms)",
                        m.game_center_x,
                        m.game_center_y,
                        m.game_tl_x,
                        m.game_tl_y,
                        m.game_br_x,
                        m.game_br_y,
                        m.query_kps,
                        m.good_matches,
                        m.inliers,
                    );
                    if save_on_fail {
                        self.record_failed_capture(
                            "bigmap_low_inliers",
                            &msg,
                            bytes,
                            width,
                            height,
                            is_bgr24,
                            true,
                        );
                    } else {
                        self.log_pub.emit(LogLevel::Debug, "CV", msg);
                    }
                } else {
                    self.log_pub.emit(
                        LogLevel::Info,
                        "CV",
                        format!(
                            "[大地图 SIFT] 命中 center=({:.1},{:.1}) tl=({:.1},{:.1}) br=({:.1},{:.1}) span=({span_x:.0},{span_y:.0}) kps={} good={} inliers={} src={width}x{height} ({elapsed_ms:.1}ms)",
                            m.game_center_x,
                            m.game_center_y,
                            m.game_tl_x,
                            m.game_tl_y,
                            m.game_br_x,
                            m.game_br_y,
                            m.query_kps,
                            m.good_matches,
                            m.inliers,
                        ),
                    );
                }
                Ok(Some(to_projection(m)))
            }
            Err(err) => {
                if save_on_fail {
                    self.record_failed_capture(
                        "bigmap_sift_fail",
                        &format!("[大地图 SIFT 匹配失败] ({elapsed_ms:.1}ms) {err}"),
                        bytes,
                        width,
                        height,
                        is_bgr24,
                        true,
                    );
                } else {
                    self.log_pub.emit(
                        LogLevel::Debug,
                        "CV",
                        format!("[大地图 SIFT 探测未命中] ({elapsed_ms:.1}ms) {err}"),
                    );
                }
                Ok(None)
            }
        }
    }

    pub(crate) fn probe_minimap(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        seq: u64,
    ) -> Result<CvDebugResult, String> {
        let started = Instant::now();
        let (located, cam_angle, cam_conf, char_angle) =
            with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
                let minimap_bgr =
                    extract_minimap_bgr_view(full_bgr).map_err(|e| e.to_string())?;
                let minimap_view = minimap_bgr.as_image_view().map_err(|e| e.to_string())?;
                let mut map = self.map.lock().unwrap();
                if map.orient.is_none() {
                    map.orient = Some(MiniMapPreprocessor::new().map_err(|e| e.to_string())?);
                }
                let (cam_angle, cam_conf) = map
                    .orient
                    .as_mut()
                    .unwrap()
                    .compute_camera_orientation_view(minimap_view)
                    .map_err(|e| e.to_string())?;
                let char_angle =
                    compute_character_orientation_view(minimap_view).map_err(|e| e.to_string())?;
                let located = self
                    .ensure_minimap_locked(&mut map)?
                    .locate_view(minimap_view, None, 2)
                    .map_err(|e| e.to_string());
                Ok((located, cam_angle, cam_conf, char_angle))
            })?;

        let located = match located {
            Ok(opt) => opt,
            Err(err) => {
                self.record_failed_capture(
                    "minimap_probe_err",
                    &format!("[小地图测试异常] {err}"),
                    bytes,
                    width,
                    height,
                    is_bgr24,
                    false,
                );
                return Err(err);
            }
        };

        if let Some(m) = located {
            self.map.lock().unwrap().last_minimap_pos = Some((m.game_x, m.game_y));
            Ok(CvDebugResult {
                updated_seq: seq,
                source_label: "小地图模板匹配 + 朝向".to_string(),
                game_x: Some(m.game_x),
                game_y: Some(m.game_y),
                match_confidence: Some(m.confidence),
                floor: Some(m.floor),
                camera_angle: Some(m.camera_angle),
                camera_confidence: Some(m.camera_confidence),
                character_angle: char_angle,
                ocr_text: None,
                elapsed_ms: Some(started.elapsed().as_secs_f32() * 1000.0),
            })
        } else {
            self.map.lock().unwrap().last_minimap_pos = None;
            self.record_failed_capture(
                "minimap_probe_miss",
                &format!(
                    "[小地图测试未命中] cam={cam_angle:.1} (conf={cam_conf:.2}), src={width}x{height}"
                ),
                bytes,
                width,
                height,
                is_bgr24,
                false,
            );
            Ok(CvDebugResult {
                updated_seq: seq,
                source_label: "小地图模板匹配 (未命中)".to_string(),
                game_x: None,
                game_y: None,
                match_confidence: None,
                floor: None,
                camera_angle: Some(cam_angle),
                camera_confidence: Some(cam_conf),
                character_angle: char_angle,
                ocr_text: None,
                elapsed_ms: Some(started.elapsed().as_secs_f32() * 1000.0),
            })
        }
    }

    pub(crate) fn probe_bigmap_sift(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        seq: u64,
    ) -> Result<CvDebugResult, String> {
        let started = Instant::now();
        let mut setup_err = None;
        let res = with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut map = self.map.lock().unwrap();
            let kind = map.active_map;
            if !kind.is_teyvat() {
                match self.ensure_submap_locked(&mut map, kind) {
                    Ok(m) => m.locate_big_map_rect_view(full_bgr).map_err(|e| e.to_string()),
                    Err(e) => {
                        setup_err = Some(e.clone());
                        Err(e)
                    }
                }
            } else {
                match self.ensure_sift_locked(&mut map) {
                    Ok(m) => m.locate_big_map_rect_view(full_bgr).map_err(|e| e.to_string()),
                    Err(e) => {
                        setup_err = Some(e.clone());
                        Err(e)
                    }
                }
            }
        });
        if let Some(msg) = setup_err {
            return Err(msg);
        }
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
        let m = match res {
            Ok(v) => v,
            Err(err) => {
                let err_str = err.to_string();
                let saved = self.record_failed_capture(
                    "bigmap_sift_probe_fail",
                    &format!("[大地图 SIFT 测试失败] ({elapsed_ms:.1}ms) {err_str}"),
                    bytes,
                    width,
                    height,
                    is_bgr24,
                    false,
                );
                let suffix = saved
                    .map(|p| format!(" (已保存截图: {})", p.display()))
                    .unwrap_or_default();
                return Err(format!("{err_str}{suffix}"));
            }
        };

        let span_x = m.game_tl_x - m.game_br_x;
        let span_y = m.game_tl_y - m.game_br_y;
        if m.inliers < 12 {
            self.record_failed_capture(
                "bigmap_sift_low_inliers",
                &format!(
                    "[大地图 SIFT 测试] 内点数偏低 center=({:.1},{:.1}) tl=({:.1},{:.1}) br=({:.1},{:.1}) span=({span_x:.0},{span_y:.0}) kps={} good={} inliers={} src={width}x{height} ({elapsed_ms:.1}ms)",
                    m.game_center_x,
                    m.game_center_y,
                    m.game_tl_x,
                    m.game_tl_y,
                    m.game_br_x,
                    m.game_br_y,
                    m.query_kps,
                    m.good_matches,
                    m.inliers,
                ),
                bytes,
                width,
                height,
                is_bgr24,
                false,
            );
        }

        Ok(CvDebugResult {
            updated_seq: seq,
            source_label: format!(
                "大地图 SIFT (kps={}, good={}, inliers={}, span={span_x:.0}x{span_y:.0})",
                m.query_kps, m.good_matches, m.inliers
            ),
            game_x: Some(m.game_center_x),
            game_y: Some(m.game_center_y),
            match_confidence: None,
            floor: Some(0),
            camera_angle: None,
            camera_confidence: None,
            character_angle: None,
            ocr_text: None,
            elapsed_ms: Some(elapsed_ms),
        })
    }
}

pub(super) fn map_motion_status(s: CvMotionStatus) -> MotionStatus {
    match s {
        CvMotionStatus::Normal => MotionStatus::Normal,
        CvMotionStatus::Fly => MotionStatus::Fly,
        CvMotionStatus::Climb => MotionStatus::Climb,
    }
}

pub(crate) fn minimap_roi_rect(width: u32, height: u32) -> bgi_capture::RoiRect {
    let w_i = width as i32;
    let h_i = height as i32;
    let scale = (w_i as f64 / 1920.0).min(h_i as f64 / 1080.0);
    let x = ((62.0 * scale).round() as i32).clamp(0, (w_i - 1).max(0));
    let y = ((19.0 * scale).round() as i32).clamp(0, (h_i - 1).max(0));
    let rw = ((212.0 * scale).round() as i32).min(w_i - x).max(1);
    let rh = ((212.0 * scale).round() as i32).min(h_i - y).max(1);
    bgi_capture::RoiRect {
        x: x as u32,
        y: y as u32,
        width: rw as u32,
        height: rh as u32,
    }
}

pub(crate) fn paimon_menu_roi_rect(width: u32, height: u32) -> Option<bgi_capture::RoiRect> {
    let r = bgi_cv::ui_templates::paimon_menu_pixel_rect(width as i32, height as i32)?;
    if r.is_empty() {
        return None;
    }
    Some(bgi_capture::RoiRect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    })
}

pub(crate) fn motion_status_roi_rect(width: u32, height: u32) -> Option<bgi_capture::RoiRect> {
    let r = bgi_cv::ui_templates::motion_status_pixel_rect(width as i32, height as i32)?;
    if r.is_empty() {
        return None;
    }
    Some(bgi_capture::RoiRect {
        x: r.x,
        y: r.y,
        width: r.width,
        height: r.height,
    })
}
