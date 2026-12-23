#[allow(unused_imports)]
use super::*;

impl CvOcrServices {
    pub(crate) fn set_last_minimap_pos(&mut self, pos: Option<(f32, f32)>) {
        self.last_minimap_pos = pos;
        if pos.is_none() {
            self.consecutive_minimap_template_misses = 0;
        }
    }

    pub(crate) fn set_minimap_match_method(&mut self, method: Option<String>) {
        self.minimap_match_method = method
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    pub(crate) fn active_map_kind(&self) -> SceneMapKind {
        self.active_map
    }

    pub(crate) fn set_active_map(&mut self, map_name: &str) {
        let next = SceneMapKind::from_name(map_name).unwrap_or_else(|| {
            self.log_pub.emit(
                LogLevel::Warn,
                "CV",
                format!("未知地图名「{map_name}」，回退使用 Teyvat"),
            );
            SceneMapKind::Teyvat
        });
        if self.active_map != next {
            self.active_map = next;
            self.last_minimap_pos = None;
            self.consecutive_minimap_template_misses = 0;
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

    pub(super) fn uses_sift_minimap(&self) -> bool {
        self.minimap_match_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("SIFT"))
    }

    /// Dumps one frame under `log/failed` without throttling and without logging, so the
    /// caller can attach the path to its own failure message instead of emitting a
    /// second, nearly identical line.

    pub(crate) fn detect_bigmap_layer_buttons_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<BigMapLayerButtons, String> {
        let mut err_msg = None;
        let btns_res = bgi_cv::matchers::with_frame_bgr_view(
            bytes,
            width,
            height,
            is_bgr24,
            |full_bgr| match self.ensure_ui_matcher() {
                Ok(matcher) => matcher.detect_bigmap_layer_buttons(full_bgr),
                Err(msg) => {
                    err_msg = Some(msg);
                    Err(bgi_cv::CvError::InvalidImage("ui_matcher".into()))
                }
            },
        );
        let btns = match btns_res {
            Ok(b) => b,
            Err(e) => return Err(err_msg.unwrap_or_else(|| e.to_string())),
        };
        Ok(BigMapLayerButtons {
            underground_switch: btns.underground_switch.map(|(x, y, _)| (x, y)),
            to_ground: btns.to_ground.map(|(x, y, _)| (x, y)),
        })
    }

    pub(crate) fn detect_motion_status_step(
        &mut self,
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
        self.ensure_ui_matcher()?;
        let matcher = self.ui_matcher.as_ref().unwrap();
        let status = with_strided_bgr_view(
            sub_slice,
            motion_rect.width,
            motion_rect.height,
            stride,
            is_bgr24,
            |motion_bgr| {
                matcher.detect_motion_status_roi(motion_bgr, width as i32, height as i32)
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(map_motion_status(status))
    }

    pub(crate) fn detect_motion_status_view(
        &mut self,
        view: &bgi_capture::FrameView,
    ) -> Result<MotionStatus, String> {
        let motion_rect = motion_status_roi_rect(view.full_width, view.full_height)
            .ok_or_else(|| "Invalid motion status ROI for frame size".to_string())?;
        let (sub_slice, stride) = view
            .subrect_view(motion_rect)
            .ok_or_else(|| "FrameView does not cover motion status ROI".to_string())?;
        self.ensure_ui_matcher()?;
        let matcher = self.ui_matcher.as_ref().unwrap();
        let status = with_strided_bgr_view(
            sub_slice,
            motion_rect.width,
            motion_rect.height,
            stride,
            view.format.is_bgr24(),
            |motion_bgr| {
                matcher.detect_motion_status_roi(
                    motion_bgr,
                    view.full_width as i32,
                    view.full_height as i32,
                )
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(map_motion_status(status))
    }


    pub(crate) fn locate_minimap_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prev_override: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        let Some(m) = with_minimap_bgr_view(bytes, width, height, is_bgr24, |minimap_bgr| {
            Ok::<_, bgi_cv::CvError>(self.locate_minimap_from_bgr(minimap_bgr, prev_override))
        })
        .map_err(|e: bgi_cv::CvError| e.to_string())??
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

    pub(crate) fn locate_minimap_step_no_motion(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prev_override: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        let Some(m) = with_minimap_bgr_view(bytes, width, height, is_bgr24, |minimap_bgr| {
            Ok::<_, bgi_cv::CvError>(self.locate_minimap_from_bgr(minimap_bgr, prev_override))
        })
        .map_err(|e: bgi_cv::CvError| e.to_string())??
        else {
            return Ok(None);
        };
        Ok(Some(MinimapObservation {
            game_x: m.game_x,
            game_y: m.game_y,
            confidence: m.confidence,
            camera_angle: m.camera_angle,
            camera_confidence: m.camera_confidence,
            motion: MotionStatus::Normal,
        }))
    }

    /// 仅计算小地图视角朝向 `(angle_deg, confidence)`，跳过 SIFT/模板位置匹配与运动状态检测。
    pub(crate) fn orient_minimap_step_view(
        &mut self,
        view: &bgi_capture::FrameView,
    ) -> Result<Option<(f32, f32)>, String> {
        let rect = minimap_roi_rect(view.full_width, view.full_height);
        if !view.covers(rect) {
            return Err("FrameView does not cover minimap ROI".to_string());
        }
        let (sub_slice, stride) = view
            .subrect_view(rect)
            .ok_or_else(|| "FrameView does not cover minimap ROI".to_string())?;
        if self.orient.is_none() {
            self.orient = Some(MiniMapPreprocessor::new().map_err(|e| e.to_string())?);
        }
        let orient = self.orient.as_mut().unwrap();
        with_strided_bgr_view(
            sub_slice,
            rect.width,
            rect.height,
            stride,
            view.format.is_bgr24(),
            |roi_bgr| {
                let resized;
                let minimap_bgr = if rect.width == 212 && rect.height == 212 {
                    roi_bgr
                } else {
                    use opencv::core::{Mat, Size};
                    use opencv::imgproc;
                    let mut tmp = Mat::default();
                    let interp = if rect.width > 212 {
                        imgproc::INTER_AREA
                    } else {
                        imgproc::INTER_CUBIC
                    };
                    imgproc::resize(roi_bgr, &mut tmp, Size::new(212, 212), 0.0, 0.0, interp)
                        .map_err(bgi_cv::CvError::from)?;
                    resized = tmp;
                    &resized
                };
                if !TeyvatMiniMapLocalizer::has_terrain_contrast(minimap_bgr) {
                    return Ok(None);
                }
                orient
                    .predict_rotation_with_confidence(minimap_bgr)
                    .map(Some)
            },
        )
        .map_err(|e: bgi_cv::CvError| e.to_string())
    }

    pub(crate) fn orient_minimap_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<(f32, f32)>, String> {
        if self.orient.is_none() {
            self.orient = Some(MiniMapPreprocessor::new().map_err(|e| e.to_string())?);
        }
        let orient = self.orient.as_mut().unwrap();
        with_minimap_bgr_view(bytes, width, height, is_bgr24, |minimap_bgr| {
            if !TeyvatMiniMapLocalizer::has_terrain_contrast(minimap_bgr) {
                return Ok(None);
            }
            orient
                .predict_rotation_with_confidence(minimap_bgr)
                .map(Some)
        })
        .map_err(|e: bgi_cv::CvError| e.to_string())
    }

    pub(crate) fn locate_minimap_step_view(
        &mut self,
        view: &bgi_capture::FrameView,
        prev_override: Option<(f32, f32)>,
        include_motion: bool,
    ) -> Result<Option<MinimapObservation>, String> {
        let rect = minimap_roi_rect(view.full_width, view.full_height);
        if !view.covers(rect) {
            return Err("FrameView does not cover minimap ROI".to_string());
        }
        let (sub_slice, stride) = view
            .subrect_view(rect)
            .ok_or_else(|| "FrameView does not cover minimap ROI".to_string())?;
        let Some(m) = with_strided_bgr_view(
            sub_slice,
            rect.width,
            rect.height,
            stride,
            view.format.is_bgr24(),
            |roi_bgr| {
                if rect.width == 212 && rect.height == 212 {
                    Ok::<_, bgi_cv::CvError>(self.locate_minimap_from_bgr(roi_bgr, prev_override))
                } else {
                    use opencv::core::{Mat, Size};
                    use opencv::imgproc;
                    let mut resized = Mat::default();
                    let interp = if rect.width > 212 {
                        imgproc::INTER_AREA
                    } else {
                        imgproc::INTER_CUBIC
                    };
                    imgproc::resize(roi_bgr, &mut resized, Size::new(212, 212), 0.0, 0.0, interp)
                        .map_err(bgi_cv::CvError::from)?;
                    Ok::<_, bgi_cv::CvError>(
                        self.locate_minimap_from_bgr(&resized, prev_override),
                    )
                }
            },
        )
        .map_err(|e: bgi_cv::CvError| e.to_string())??
        else {
            return Ok(None);
        };
        let motion = if include_motion {
            if let Some(motion_rect) = motion_status_roi_rect(view.full_width, view.full_height)
                && let Some((motion_slice, motion_stride)) = view.subrect_view(motion_rect)
            {
                self.ensure_ui_matcher()?;
                let matcher = self.ui_matcher.as_ref().unwrap();
                with_strided_bgr_view(
                    motion_slice,
                    motion_rect.width,
                    motion_rect.height,
                    motion_stride,
                    view.format.is_bgr24(),
                    |motion_bgr| {
                        matcher.detect_motion_status_roi(
                            motion_bgr,
                            view.full_width as i32,
                            view.full_height as i32,
                        )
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

    pub(crate) fn locate_minimap_step_ex(
        &mut self,
        full_bgr: &opencv::core::Mat,
        prev_override: Option<(f32, f32)>,
        include_motion: bool,
    ) -> Result<Option<MinimapObservation>, String> {
        let minimap_bgr = extract_minimap_bgr(full_bgr).map_err(|e| e.to_string())?;
        let Some(m) = self.locate_minimap_from_bgr(&minimap_bgr, prev_override)? else {
            return Ok(None);
        };
        let motion = if include_motion {
            self.ensure_ui_matcher()?
                .detect_motion_status(full_bgr)
                .map(map_motion_status)
                .unwrap_or(MotionStatus::Normal)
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

    fn locate_minimap_from_bgr(
        &mut self,
        minimap_bgr: &opencv::core::Mat,
        prev_override: Option<(f32, f32)>,
    ) -> Result<Option<bgi_cv::teyvat_minimap::MiniMapMatchOutput>, String> {
        if !TeyvatMiniMapLocalizer::has_terrain_contrast(minimap_bgr) {
            return Ok(None);
        }
        let hint = prev_override.or(self.last_minimap_pos);
        let mut located = if !self.active_map.is_teyvat() {
            let kind = self.active_map;
            let mut hit = self
                .ensure_submap(kind)?
                .locate_minimap(minimap_bgr, hint)
                .map_err(|e| e.to_string())?;
            if hit.is_none() && hint.is_some() {
                hit = self
                    .ensure_submap(kind)?
                    .locate_minimap(minimap_bgr, None)
                    .map_err(|e| e.to_string())?;
            }
            hit
        } else if self.uses_sift_minimap() {
            self.ensure_minimap_sift()?
                .locate(minimap_bgr, hint)
                .map_err(|e| e.to_string())?
        } else {
            self.ensure_minimap()?
                .locate(minimap_bgr, hint, 2)
                .map_err(|e| e.to_string())?
        };
        let mut used_global_fallback = false;
        let global_started = if self.active_map.is_teyvat() && located.is_none() && hint.is_some() {
            used_global_fallback = true;
            self.log_pub.emit(
                LogLevel::Debug,
                "CV",
                format!("[小地图] 局部提示 {hint:?} 未命中，回退全图匹配"),
            );
            let t0 = Instant::now();
            located = if self.uses_sift_minimap() {
                self.ensure_minimap_sift()?
                    .locate(minimap_bgr, None)
                    .map_err(|e| e.to_string())?
            } else {
                self.ensure_minimap()?
                    .locate(minimap_bgr, None, 2)
                    .map_err(|e| e.to_string())?
            };
            Some(t0)
        } else {
            None
        };
        if self.active_map.is_teyvat() && located.is_none() && !self.uses_sift_minimap() {
            self.consecutive_minimap_template_misses =
                self.consecutive_minimap_template_misses.saturating_add(1);
            if self.consecutive_minimap_template_misses >= 3
                && hint.is_some()
                && self
                    .teyvat_map_dir()
                    .join("Teyvat_0_2048_SIFT.kp.bin")
                    .is_file()
            {
                if let Ok(Some(sift_hit)) = self
                    .ensure_minimap_sift()
                    .and_then(|s| s.locate(minimap_bgr, hint).map_err(|e| e.to_string()))
                {
                    self.log_pub.emit(
                        LogLevel::Info,
                        "CV",
                        format!(
                            "[小地图] 模板匹配连续未命中 ({} 次)，已自动回退 2048 SIFT 定位 pos=({:.1}, {:.1}) conf={:.3}",
                            self.consecutive_minimap_template_misses,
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
                    use opencv::prelude::MatTraitConstManual as _;
                    let owned_contig;
                    let dump_mat = if minimap_bgr.is_continuous() {
                        minimap_bgr
                    } else if let Ok(c) = minimap_bgr.try_clone() {
                        owned_contig = c;
                        &owned_contig
                    } else {
                        minimap_bgr
                    };
                    let msg = format!(
                        "[小地图] 全图回退异常跳变 ({hx:.1},{hy:.1}) -> ({:.1},{:.1}) dist={jump:.1} floor={} conf={:.4} ({elapsed_ms:.0}ms)，已丢弃避免毒化提示",
                        m.game_x, m.game_y, m.floor, m.confidence
                    );
                    let saved = if dump_mat.is_continuous()
                        && let Ok(bytes) = dump_mat.data_bytes()
                    {
                        self.record_failed_capture(
                            "minimap_jump",
                            &msg,
                            bytes,
                            dump_mat.cols().max(0) as u32,
                            dump_mat.rows().max(0) as u32,
                            true,
                            true,
                        )
                    } else {
                        None
                    };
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
            self.consecutive_minimap_template_misses = 0;
            self.last_minimap_pos = Some((m.game_x, m.game_y));
            Ok(Some(m))
        } else {
            Ok(None)
        }
    }

    pub(crate) fn locate_bigmap_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<(bgi_pathing::BigMapProjection, usize)>, String> {
        self.locate_bigmap_step_with_save(bytes, width, height, is_bgr24, true)
    }

    pub(crate) fn locate_bigmap_step_with_save(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        save_on_fail: bool,
    ) -> Result<Option<(bgi_pathing::BigMapProjection, usize)>, String> {
        let started = Instant::now();
        let mut setup_err = None;
        let res = bgi_cv::matchers::with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            if !self.active_map.is_teyvat() {
                let kind = self.active_map;
                match self.ensure_submap(kind) {
                    Ok(m) => m.locate_big_map_rect(full_bgr),
                    Err(e) => {
                        setup_err = Some(e);
                        Err(bgi_cv::CvError::InvalidImage("submap".into()))
                    }
                }
            } else {
                match self.ensure_sift() {
                    Ok(m) => m.locate_big_map_rect(full_bgr),
                    Err(e) => {
                        setup_err = Some(e);
                        Err(bgi_cv::CvError::InvalidImage("sift".into()))
                    }
                }
            }
        });
        if let Some(msg) = setup_err {
            return Err(msg);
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

    pub fn count_bigmap_viewport_keypoints(
        &mut self,
        center_x: f32,
        center_y: f32,
        zoom: f32,
        map_scale_factor: f32,
    ) -> Option<usize> {
        if !self.active_map.is_teyvat() {
            let kind = self.active_map;
            let matcher = self.ensure_submap(kind).ok()?;
            Some(matcher.count_viewport_keypoints(center_x, center_y, zoom, map_scale_factor))
        } else {
            let matcher = self.ensure_sift().ok()?;
            Some(matcher.count_viewport_keypoints(center_x, center_y, zoom, map_scale_factor))
        }
    }

    pub(crate) fn probe_minimap(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        seq: u64,
    ) -> Result<CvDebugResult, String> {
        let started = Instant::now();
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let minimap_bgr = extract_minimap_bgr(&full_bgr).map_err(|e| e.to_string())?;

        if self.orient.is_none() {
            self.orient = Some(MiniMapPreprocessor::new().map_err(|e| e.to_string())?);
        }
        let (cam_angle, cam_conf) = self
            .orient
            .as_mut()
            .unwrap()
            .compute_camera_orientation(&minimap_bgr)
            .map_err(|e| e.to_string())?;
        let char_angle = compute_character_orientation(&minimap_bgr).map_err(|e| e.to_string())?;

        let located = match self.ensure_minimap()?.locate(&minimap_bgr, None, 2) {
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
                return Err(err.to_string());
            }
        };

        if let Some(m) = located {
            self.last_minimap_pos = Some((m.game_x, m.game_y));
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
            self.last_minimap_pos = None;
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
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        seq: u64,
    ) -> Result<CvDebugResult, String> {
        let started = Instant::now();
        let mut setup_err = None;
        let res = bgi_cv::matchers::with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            if !self.active_map.is_teyvat() {
                let kind = self.active_map;
                match self.ensure_submap(kind) {
                    Ok(m) => m.locate_big_map_rect(full_bgr),
                    Err(e) => {
                        setup_err = Some(e);
                        Err(bgi_cv::CvError::InvalidImage("submap".into()))
                    }
                }
            } else {
                match self.ensure_sift() {
                    Ok(m) => m.locate_big_map_rect(full_bgr),
                    Err(e) => {
                        setup_err = Some(e);
                        Err(bgi_cv::CvError::InvalidImage("sift".into()))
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

pub(crate) fn motion_status_roi_rect(width: u32, height: u32) -> Option<bgi_capture::RoiRect> {
    let r = bgi_cv::ui_templates::motion_status_roi(width as i32, height as i32)?;
    if r.x < 0 || r.y < 0 || r.width <= 0 || r.height <= 0 {
        return None;
    }
    Some(bgi_capture::RoiRect {
        x: r.x as u32,
        y: r.y as u32,
        width: r.width as u32,
        height: r.height as u32,
    })
}
