#[allow(unused_imports)]
use super::*;

impl CvOcrServices {
    pub(crate) fn classify_ui_step_view(&self, view: &bgi_capture::FrameView) -> UiCategory {
        let is_bgr24 = view.format.is_bgr24();
        let full_w = view.full_width as i32;
        let full_h = view.full_height as i32;
        if let Some(tl_px) =
            bgi_cv::ui_templates::ui_classify_top_left_pixel_rect(view.full_width, view.full_height)
            && !tl_px.is_empty()
            && let Some((tl_slice, tl_stride)) = view.subrect_view(bgi_capture::RoiRect {
                x: tl_px.x,
                y: tl_px.y,
                width: tl_px.width,
                height: tl_px.height,
            })
        {
            let inv_view = bgi_cv::ui_templates::ui_classify_inventory_pixel_rect(
                view.full_width,
                view.full_height,
            )
            .filter(|r| !r.is_empty())
            .and_then(|inv_px| {
                let inv_rect = bgi_capture::RoiRect {
                    x: inv_px.x,
                    y: inv_px.y,
                    width: inv_px.width,
                    height: inv_px.height,
                };
                view.subrect_view(inv_rect)
                    .map(|(slice, stride)| (inv_rect, slice, stride))
            });
            let mut tpl = self.templates.lock().unwrap();
            if let Ok(matcher) = self.ensure_ui_screens_locked(&mut tpl) {
                let detected: Result<bgi_cv::ui_templates::UiScreens, String> =
                    with_strided_image_view(
                        tl_slice,
                        tl_px.width,
                        tl_px.height,
                        tl_stride,
                        is_bgr24,
                        |tl_bgr| {
                            if let Some((inv_rect, inv_slice, inv_stride)) = inv_view {
                                with_strided_image_view(
                                    inv_slice,
                                    inv_rect.width,
                                    inv_rect.height,
                                    inv_stride,
                                    is_bgr24,
                                    |inv_bgr| {
                                        matcher
                                            .detect_from_rois_view(
                                                tl_bgr,
                                                Some(inv_bgr),
                                                full_w,
                                                full_h,
                                            )
                                            .map_err(|e| e.to_string())
                                    },
                                )
                            } else {
                                matcher
                                    .detect_from_rois_view(tl_bgr, None, full_w, full_h)
                                    .map_err(|e| e.to_string())
                            }
                        },
                    );
                if let Ok(screens) = detected {
                    let category = classify_screens(&screens);
                    if category != UiCategory::Unknown {
                        return category;
                    }
                }
            }
        }
        UiCategory::Unknown
    }

    pub(crate) fn classify_ui_from_bgr(&self, full_bgr: bgi_cv::ImageView<'_>) -> UiCategory {
        let mut tpl = self.templates.lock().unwrap();
        if let Ok(screens) = self
            .ensure_ui_screens_locked(&mut tpl)
            .and_then(|matcher| matcher.detect_view(full_bgr).map_err(|e| e.to_string()))
        {
            let category = classify_screens(&screens);
            if category != UiCategory::Unknown {
                return category;
            }
        }
        UiCategory::Unknown
    }

    pub(crate) fn classify_ui_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> UiCategory {
        with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok(self.classify_ui_from_bgr(full_bgr))
        })
        .unwrap_or(UiCategory::Unknown)
    }

    pub(crate) fn detect_auto_eat_from_bgr(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> bgi_task::AutoEatObservation {
        let mut tpl = self.templates.lock().unwrap();
        let detected = self
            .ensure_ui_screens_locked(&mut tpl)
            .ok()
            .and_then(|matcher| matcher.detect_auto_eat_view(frame).ok());
        match detected {
            Some((low_hp, recovery_icon, resurrection_icon)) => bgi_task::AutoEatObservation {
                low_hp,
                recovery_icon,
                resurrection_icon,
            },
            None => bgi_task::AutoEatObservation::default(),
        }
    }

    pub(crate) fn detect_auto_skip_option_target_from_bgr(
        &self,
        frame: bgi_cv::ImageView<'_>,
        option_mode: bgi_control::AutoSkipOptionMode,
        custom_keywords: &[String],
    ) -> Option<(i32, i32, String, Vec<String>)> {
        let (excl, rows) = {
            let mut tpl = self.templates.lock().unwrap();
            let matcher = self.ensure_auto_skip_matcher_locked(&mut tpl).ok()?;
            let excl = matcher.detect_exclamation_view(frame).ok().flatten();
            let rows = if excl.is_none() {
                matcher.detect_option_rows_view(frame).ok()?
            } else {
                Vec::new()
            };
            (excl, rows)
        };
        if let Some((x, y)) = excl {
            return Some((x, y, "感叹号选项".to_string(), Vec::new()));
        }
        if rows.is_empty() {
            return None;
        }
        // 未配置自定义关键词时，直接按 First/Last 点击，无需对所有选项行空跑 OCR。
        if custom_keywords.is_empty() {
            return match option_mode {
                bgi_control::AutoSkipOptionMode::Disabled => None,
                bgi_control::AutoSkipOptionMode::First => rows
                    .first()
                    .map(|r| (r.click_x, r.click_y, "第一项".to_string(), Vec::new())),
                bgi_control::AutoSkipOptionMode::Last => rows
                    .last()
                    .map(|r| (r.click_x, r.click_y, "最后一项".to_string(), Vec::new())),
            };
        }

        let mut row_texts: Vec<String> = Vec::with_capacity(rows.len().min(5));
        for row in rows.iter().take(5) {
            let text = if row.ocr_x >= 0 && row.ocr_y >= 0 && row.ocr_w > 0 && row.ocr_h > 0 {
                let roi = bgi_cv::PixelRect::new(
                    row.ocr_x as u32,
                    row.ocr_y as u32,
                    row.ocr_w as u32,
                    row.ocr_h as u32,
                );
                frame
                    .subview(roi)
                    .ok()
                    .and_then(|sub| self.ocr_rec_only_view(sub).ok())
                    .map(|ocr_res| ocr_res.text.trim().to_string())
                    .unwrap_or_default()
            } else {
                String::new()
            };
            if let Some(matched) = custom_keywords
                .iter()
                .find(|kw| text.contains(kw.as_str()))
            {
                let mut non_empty_texts: Vec<String> = row_texts
                    .into_iter()
                    .filter(|t| !t.is_empty())
                    .collect();
                if !text.is_empty() {
                    non_empty_texts.push(text);
                }
                return Some((
                    row.click_x,
                    row.click_y,
                    format!("自定义「{matched}」"),
                    non_empty_texts,
                ));
            }
            row_texts.push(text);
        }
        let non_empty_texts: Vec<String> = row_texts
            .iter()
            .filter(|t| !t.is_empty())
            .cloned()
            .collect();

        match option_mode {
            bgi_control::AutoSkipOptionMode::Disabled => None,
            bgi_control::AutoSkipOptionMode::First => rows.first().map(|r| {
                let first_text = row_texts
                    .first()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("第一项: {s}"))
                    .unwrap_or_else(|| "第一项".to_string());
                (r.click_x, r.click_y, first_text, non_empty_texts)
            }),
            bgi_control::AutoSkipOptionMode::Last => rows.last().map(|r| {
                let last_text = row_texts
                    .get(rows.len().saturating_sub(1))
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("最后一项: {s}"))
                    .unwrap_or_else(|| "最后一项".to_string());
                (r.click_x, r.click_y, last_text, non_empty_texts)
            }),
        }
    }

    pub(crate) fn detect_auto_skip_black_screen_from_bgr(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Option<(i32, i32)> {
        let mut tpl = self.templates.lock().unwrap();
        self.ensure_auto_skip_matcher_locked(&mut tpl)
            .ok()?
            .black_screen_click_target_view(frame)
            .ok()?
    }

    pub(crate) fn detect_quick_teleport_from_bgr(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Result<QuickTeleportProbe, String> {
        let mut probe = {
            let mut tpl = self.templates.lock().unwrap();
            self.ensure_quick_teleport_matcher_locked(&mut tpl)?
                .detect_view(frame)
                .map_err(|e| e.to_string())?
        };
        // 仅当右侧已展开详情面板（遮住了右上角关闭按钮）、非地区列表且模板未命中候选/按钮时才兜底 OCR，
        // 避免正常浏览/拖动大地图时每帧空跑完整 Det+Rec OCR。
        if probe.in_big_map
            && probe.teleport_button.is_none()
            && !probe.has_map_close
            && !probe.has_map_choose
            && probe.top_candidate.is_none()
        {
            let cw = frame.width as i32;
            let ch = frame.height as i32;
            let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
            let roi_x = (1440.0 * scale).round().max(0.0) as i32;
            let roi_y = (ch as f64 - 120.0 * scale).round().max(0.0) as i32;
            let roi_w = (cw - roi_x - (20.0 * scale).round() as i32).max(1);
            let roi_h = (ch - roi_y - (10.0 * scale).round() as i32).max(1);
            let roi = bgi_cv::PixelRect::new(
                roi_x.max(0) as u32,
                roi_y.max(0) as u32,
                roi_w as u32,
                roi_h as u32,
            );
            if let Ok(ocr) = self.ocr_script_view(frame, Some(roi))
                && let Some(hit) = ocr.regions.iter().find(|r| {
                    let t = r.text.trim();
                    (t.contains("传送") && !t.contains("锚点") && !t.contains("传送点"))
                        || t.eq_ignore_ascii_case("Teleport")
                })
            {
                let cx = (hit.x + hit.width * 0.5).round() as i32;
                let cy = (hit.y + hit.height * 0.5).round() as i32;
                probe.teleport_button = Some((cx.clamp(0, cw - 1), cy.clamp(0, ch - 1)));
                probe.has_map_close = false;
            }
        }
        Ok(probe)
    }

    /// 轻量模板检测右下角「传送」确认按钮图标（`GoTeleport.png`，无文字跨多语言）。
    pub(crate) fn detect_teleport_confirm_button_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<(i32, i32)>, String> {
        with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            self.ensure_quick_teleport_matcher_locked(&mut tpl)?
                .detect_teleport_confirm_button_view(full_bgr)
                .map_err(|e| e.to_string())
        })
    }

    /// 点击前在投影点 `(cx, cy)` 附近做局部图标模板吸附与拥挤检测（<0.5ms）。
    pub(crate) fn snap_bigmap_teleport_icon_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        cx: f32,
        cy: f32,
    ) -> Result<bgi_pathing::BigMapIconSnap, String> {
        with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            let res = self
                .ensure_quick_teleport_matcher_locked(&mut tpl)?
                .snap_bigmap_teleport_icon_view(full_bgr, cx, cy)
                .map_err(|e| e.to_string())?;
            Ok(bgi_pathing::BigMapIconSnap {
                snapped_center: res.snapped_center,
                nearby_icon_count: res.nearby_icon_count,
                min_icon_dist_1080: res.min_icon_dist_1080,
            })
        })
    }

    pub(crate) fn snap_bigmap_teleport_icon_wide_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        cx: f32,
        cy: f32,
    ) -> Result<bgi_pathing::BigMapIconSnap, String> {
        with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            let res = self
                .ensure_quick_teleport_matcher_locked(&mut tpl)?
                .snap_bigmap_teleport_icon_wide_view(full_bgr, cx, cy)
                .map_err(|e| e.to_string())?;
            Ok(bgi_pathing::BigMapIconSnap {
                snapped_center: res.snapped_center,
                nearby_icon_count: res.nearby_icon_count,
                min_icon_dist_1080: res.min_icon_dist_1080,
            })
        })
    }

    pub(crate) fn reset_cooking_ui_cache(&self) {
        if let Ok(mut tpl) = self.templates.try_lock() {
            tpl.cooking_ui_checked = None;
            tpl.cooking_page = false;
            tpl.cooking_confirm = None;
            tpl.cooking_recover = None;
        }
    }

    pub(crate) fn detect_cooking_ui_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<CookingUiState, String> {
        {
            let tpl = self.templates.lock().unwrap();
            if tpl
                .cooking_ui_checked
                .is_some_and(|checked| checked.elapsed() < Duration::from_millis(400))
            {
                return Ok(CookingUiState {
                    page_visible: tpl.cooking_page,
                    white_confirm: tpl.cooking_confirm,
                    recover_visible: tpl.cooking_recover.is_some(),
                });
            }
        }
        with_frame_image_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            let matcher = self.ensure_ui_screens_locked(&mut tpl)?;
            let screens = matcher.detect_view(full_bgr).map_err(|e| e.to_string())?;
            let (confirm, recover) = if screens.cooking_page {
                (
                    matcher
                        .find_white_confirm_view(full_bgr)
                        .map_err(|e| e.to_string())?,
                    matcher
                        .find_white_recover_view(full_bgr)
                        .map_err(|e| e.to_string())?,
                )
            } else {
                (None, None)
            };
            tpl.cooking_page = screens.cooking_page;
            tpl.cooking_confirm = confirm;
            tpl.cooking_recover = recover;
            tpl.cooking_ui_checked = Some(Instant::now());
            Ok(CookingUiState {
                page_visible: tpl.cooking_page,
                white_confirm: tpl.cooking_confirm,
                recover_visible: tpl.cooking_recover.is_some(),
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    /// JS `ImageRegion.find/findMulti` 的通用 OCR 入口（[`bgi_cv::CvImage`] 包装）。
    /// 返回坐标统一平移到输入图像坐标系，避免把 ROI 内坐标误当屏幕坐标。
    pub(crate) fn ocr_script_mat(
        &self,
        source: &bgi_cv::CvImage,
        roi: Option<bgi_cv::PixelRect>,
    ) -> Result<OcrResult, String> {
        let view = source.as_image_view().map_err(|e| e.to_string())?;
        self.ocr_script_view(view, roi)
    }

    /// 零拷贝视图版通用 OCR 入口：直接使用带 stride 的 `ImageView::subview` 传入 `recognize_bgr_view`。
    pub(crate) fn ocr_script_view(
        &self,
        source: bgi_cv::ImageView<'_>,
        roi: Option<bgi_cv::PixelRect>,
    ) -> Result<OcrResult, String> {
        let width = source.width;
        let height = source.height;
        if width == 0 || height == 0 {
            return Err("OCR 输入图像为空".into());
        }
        let full = bgi_cv::PixelRect::new(0, 0, width, height);
        let requested = roi.unwrap_or(full);
        if requested.is_empty() {
            return Err(format!("OCR 区域无效: {requested:?}"));
        }
        let x0 = requested.x.min(width - 1);
        let y0 = requested.y.min(height - 1);
        let x1 = requested.x.saturating_add(requested.width).clamp(x0 + 1, width);
        let y1 = requested.y.saturating_add(requested.height).clamp(y0 + 1, height);
        let rect = bgi_cv::PixelRect::new(x0, y0, x1 - x0, y1 - y0);
        let sub = source.subview(rect).map_err(|e| e.to_string())?;
        let mut result = self.with_ocr(|ocr| ocr.recognize_bgr_view(sub).map_err(|e| e.to_string()))?;
        for region in &mut result.regions {
            region.x += x0 as f32;
            region.y += y0 as f32;
        }
        Ok(result)
    }

    pub(crate) fn ocr_roi_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
    ) -> Result<Vec<OcrHit>, String> {
        self.ocr_roi_step_with_level(
            bytes,
            width,
            height,
            is_bgr24,
            norm_x0,
            norm_y0,
            norm_x1,
            norm_y1,
            LogLevel::Info,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ocr_roi_step_with_level(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
        log_level: LogLevel,
    ) -> Result<Vec<OcrHit>, String> {
        let started = Instant::now();
        let (ox, oy, res) = self.with_ocr(|ocr| {
            ocr.recognize_frame_roi(
                bytes,
                width,
                height,
                is_bgr24,
                NormalizedRoi {
                    x0: norm_x0,
                    y0: norm_y0,
                    x1: norm_x1,
                    y1: norm_y1,
                },
            )
            .map_err(|e| e.to_string())
        })?;
        Ok(self.format_ocr_roi_hits(
            ox,
            oy,
            res,
            norm_x0,
            norm_y0,
            norm_x1,
            norm_y1,
            width,
            height,
            log_level,
            started.elapsed().as_secs_f32() * 1000.0,
        ))
    }

    /// Non-blocking variant for capture ticks: returns `None` if OCR lock is currently busy.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_ocr_roi_step_with_level(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
        log_level: LogLevel,
    ) -> Option<Result<Vec<OcrHit>, String>> {
        let started = Instant::now();
        let res = self.try_with_ocr(|ocr| {
            ocr.recognize_frame_roi(
                bytes,
                width,
                height,
                is_bgr24,
                NormalizedRoi {
                    x0: norm_x0,
                    y0: norm_y0,
                    x1: norm_x1,
                    y1: norm_y1,
                },
            )
            .map_err(|e| e.to_string())
        })?;
        Some(res.map(|(ox, oy, out)| {
            self.format_ocr_roi_hits(
                ox,
                oy,
                out,
                norm_x0,
                norm_y0,
                norm_x1,
                norm_y1,
                width,
                height,
                log_level,
                started.elapsed().as_secs_f32() * 1000.0,
            )
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn format_ocr_roi_hits(
        &self,
        ox: i32,
        oy: i32,
        res: OcrResult,
        norm_x0: f32,
        norm_y0: f32,
        norm_x1: f32,
        norm_y1: f32,
        width: u32,
        height: u32,
        log_level: LogLevel,
        elapsed_ms: f32,
    ) -> Vec<OcrHit> {
        let hits: Vec<OcrHit> = res
            .regions
            .into_iter()
            .map(|r| OcrHit {
                text: r.text,
                center_x: ox + (r.x + r.width * 0.5).round() as i32,
                center_y: oy + (r.y + r.height * 0.5).round() as i32,
                confidence: r.score,
            })
            .collect();
        let summary: Vec<String> = hits
            .iter()
            .map(|h| format!("'{}'@({},{})", h.text, h.center_x, h.center_y))
            .collect();
        self.log_pub.emit(
            log_level,
            "OCR",
            format!(
                "[OCR ROI] rect=({norm_x0:.2},{norm_y0:.2})->({norm_x1:.2},{norm_y1:.2}) src={width}x{height} 命中 {} 条: [{}] ({elapsed_ms:.1}ms)",
                hits.len(),
                summary.join(", "),
            ),
        );
        hits
    }
}

pub(super) fn classify_screens(screens: &bgi_cv::ui_templates::UiScreens) -> UiCategory {
    if screens.talk {
        UiCategory::Talk
    } else if screens.in_domain {
        UiCategory::Domain
    } else if screens.paimon_menu {
        // The Paimon corner button is a HUD element, so its presence means the in-game
        // view (C# `Bv.IsInMainUi`) rather than the menu. Inventory stays after it as a
        // fallback because that button is also part of the normal HUD.
        UiCategory::Gameplay
    } else if screens.inventory {
        UiCategory::Inventory
    } else {
        UiCategory::Unknown
    }
}
