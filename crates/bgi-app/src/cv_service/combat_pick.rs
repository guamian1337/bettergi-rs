#[allow(unused_imports)]
use super::*;

impl CvOcrServices {
    pub(crate) fn prepare_combat_vision(&self, load_e: bool) -> Result<(), String> {
        {
            let mut infer = self.infer.lock().unwrap();
            self.ensure_combat_classifier_locked(&mut infer, load_e)?;
        }
        // OCR is the required fallback for every uncertain avatar slot.
        let mut ocr = self.ocr.lock().unwrap();
        self.ensure_ocr_locked(&mut ocr)?;
        Ok(())
    }

    fn ensure_combat_classifier_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
        load_e: bool,
    ) -> Result<&'a mut CombatClassifier, String> {
        let reload_for_e = infer.combat_load_e.is_some_and(|loaded| loaded != load_e);
        if infer.combat_classifier.is_none() || reload_for_e {
            let model_dir = self.assets_root().join("Model").join("Common");
            let started = Instant::now();
            let classifier = CombatClassifier::load(&model_dir, load_e).map_err(|error| {
                let message = format!(
                    "[战斗视觉] 模型加载失败 model_dir={} load_e={load_e} error={error}",
                    model_dir.display()
                );
                self.log_pub.emit(LogLevel::Error, "CV", message.clone());
                message
            })?;
            for kind in [
                CombatModelKind::Avatar,
                CombatModelKind::Q,
                CombatModelKind::E,
            ] {
                let Some(info) = classifier.model_info(kind) else {
                    continue;
                };
                self.log_pub.emit(
                    LogLevel::Info,
                    "CV",
                    format!(
                        "[战斗视觉] 模型就绪 kind={:?} path={} sha256={} classes={} labels={} load_ms={:.0}",
                        kind,
                        info.model_path.display(),
                        info.sha256,
                        info.class_count,
                        classifier.labels(kind).map_or(0, <[String]>::len),
                        started.elapsed().as_secs_f64() * 1000.0
                    ),
                );
            }
            infer.combat_classifier = Some(classifier);
            infer.combat_load_e = Some(load_e);
        }
        Ok(infer.combat_classifier.as_mut().expect("just loaded"))
    }

    fn ensure_combat_matcher_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
    ) -> Result<&'a CombatTemplateMatcher, String> {
        if infer.combat_matcher.is_none() {
            let matcher = CombatTemplateMatcher::new().map_err(|e| e.to_string())?;
            infer.combat_matcher = Some(matcher);
        }
        Ok(infer.combat_matcher.as_ref().expect("just initialized"))
    }

    pub(crate) fn with_combat_classifier<R>(
        &self,
        load_e: bool,
        f: impl FnOnce(&mut CombatClassifier) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut infer = self.infer.lock().unwrap();
        let classifier = self.ensure_combat_classifier_locked(&mut infer, load_e)?;
        f(classifier)
    }

    /// 静默识别当前出战队伍角色名（1~4 号位）及当前场上槽位，供后台技能 CD 兜底与初始激活槽同步。
    pub(crate) fn detect_skill_cd_team_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<SkillCdTeamSnapshot, String> {
        let format = if is_bgr24 {
            bgi_cv::ImageFormat::Bgr24
        } else {
            bgi_cv::ImageFormat::Bgra32
        };
        let raw_view = bgi_cv::ImageView::from_tight(bytes, width, height, format)
            .map_err(|e| e.to_string())?;
        let owned_bgr = if is_bgr24 {
            None
        } else {
            Some(
                bgi_cv::crop_roi_to_bgr_owned(raw_view, bgi_cv::PixelRect::new(0, 0, width, height))
                    .map_err(|e| e.to_string())?,
            )
        };
        let bgr = match owned_bgr.as_ref() {
            Some(owned) => owned.as_view(),
            None => raw_view,
        };

        let (matcher, layout, scale, mut names, ocr_fallbacks) = {
            let mut infer = self.infer.lock().unwrap();
            let matcher = self.ensure_combat_matcher_locked(&mut infer)?.clone();
            let scale = asset_scale(bgr.width as i32, bgr.height as i32);
            let multiplayer = matcher
                .detect_multiplayer_view(bgr)
                .map_err(|e| e.to_string())?;
            let layout = matcher
                .discover_layout_or_fixed_view(bgr, multiplayer.status, scale)
                .map_err(|e| e.to_string())?;

            let avatar_rois = layout.avatar_pixel_rois();
            let ocr_rois = layout.ocr_pixel_rois();
            let slot_count = avatar_rois.len().min(4);
            let mut names: [String; 4] = Default::default();
            let mut ocr_fallbacks: Vec<(usize, bgi_cv::PixelRect)> = Vec::new();
            if slot_count > 0 {
                let load_e = infer.combat_load_e.unwrap_or(false);
                let _ = self.ensure_combat_classifier_locked(&mut infer, load_e)?;
                for (idx, (avatar_roi, ocr_roi)) in avatar_rois
                    .into_iter()
                    .zip(ocr_rois)
                    .take(4)
                    .enumerate()
                {
                    let mut resolved: Option<String> = None;
                    if let Some(avatar_roi) = avatar_roi
                        && let Ok(crop_view) = bgr.subview(avatar_roi)
                        && let Some(classifier) = infer.combat_classifier.as_mut()
                        && let Ok(classification) = classifier.classify_avatar_view(crop_view)
                        && let Ok((name, _)) =
                            crate::combat_vision::avatar_identity_from_label(&classification)
                    {
                        resolved = Some(name);
                    }
                    if let Some(name) = resolved {
                        names[idx] = name;
                    } else if let Some(ocr_roi) = ocr_roi {
                        ocr_fallbacks.push((idx, ocr_roi));
                    }
                }
            }
            (matcher, layout, scale, names, ocr_fallbacks)
        };

        // OCR fallback runs strictly after releasing `infer` lock.
        if !ocr_fallbacks.is_empty() {
            let table = bgi_task::fight::avatar::CombatAvatarTable::global();
            for (idx, ocr_roi) in ocr_fallbacks {
                if let Ok(ocr) = self.ocr_script_view(bgr, Some(ocr_roi)) {
                    let chinese = crate::fight_host::extract_chinese(&ocr.text);
                    if let Some(name) = table
                        .standardize_name(&chinese)
                        .filter(|n| table.is_known_avatar_name(n) && *n != "未知角色")
                    {
                        names[idx] = name.to_string();
                    }
                }
            }
        }

        let slot_count = layout.avatar_rois.len().min(4);
        let active_slot = bgi_cv::CvImage::from_view(bgr)
            .and_then(|img| img.to_gray())
            .ok()
            .and_then(|gray| {
                let gray_view = gray.as_image_view().ok()?;
                let mut active_ctx = AvatarActiveCheckContext::default();
                matcher
                    .detect_active_avatar_view(gray_view, &layout.index_rects, scale, &mut active_ctx)
                    .ok()
                    .and_then(|res| res.detection.index)
                    .and_then(|idx| usize::from(idx).checked_sub(1))
                    .filter(|slot| *slot < 4)
            });
        let complete = slot_count > 0 && names[..slot_count].iter().all(|s| !s.is_empty());
        Ok(SkillCdTeamSnapshot {
            names,
            active_slot,
            complete,
        })
    }

    pub(crate) fn auto_pick_matcher_cache(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<AutoPickPromptMatcher>>> {
        self.auto_pick_shared.clone()
    }

    pub(crate) fn clone_auto_pick_matcher(&self) -> Result<AutoPickPromptMatcher, String> {
        let mut tpl = self.templates.lock().unwrap();
        Ok(self.ensure_auto_pick_matcher_locked(&mut tpl)?.clone())
    }

    pub(crate) fn has_raw_interact_f_key(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<bool, String> {
        let mut tpl = self.templates.lock().unwrap();
        self.ensure_auto_pick_matcher_locked(&mut tpl)?
            .has_raw_f_key(bytes, width, height, is_bgr24)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn detect_auto_pick_prompt(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<AutoPickObservation, String> {
        let mut tpl = self.templates.lock().unwrap();
        self.ensure_auto_pick_matcher_locked(&mut tpl)?
            .observe_frame(bytes, width, height, is_bgr24)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn detect_auto_pick_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(AutoPickObservation, Vec<OcrHit>), String> {
        let observation = self.detect_auto_pick_prompt(bytes, width, height, is_bgr24)?;
        let hits = if let Some(prompt) = observation.prompt {
            let roi = prompt.text_roi;
            self.ocr_roi_step(
                bytes, width, height, is_bgr24, roi.x0, roi.y0, roi.x1, roi.y1,
            )?
        } else {
            Vec::new()
        };
        Ok((observation, hits))
    }

    /// C# `TextRectExtractor + OcrWithoutDetector` 口径：仅运行 rec 模型识别裁剪后的拾取文字条。
    pub(crate) fn ocr_rec_only_auto_pick_step(
        &self,
        bgr_crop: bgi_cv::ImageView<'_>,
        center_x: i32,
        center_y: i32,
    ) -> Result<Vec<OcrHit>, String> {
        let started = Instant::now();
        let res = self.ocr_rec_only_view(bgr_crop)?;
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
        let hits: Vec<OcrHit> = res
            .regions
            .into_iter()
            .map(|r| OcrHit {
                text: r.text,
                center_x,
                center_y,
                confidence: r.score,
            })
            .collect();
        if let Some(first) = hits.first() {
            self.log_pub.emit(
                LogLevel::Debug,
                "OCR",
                format!(
                    "[AutoPick rec-only] '{}' ({:.2}) ({elapsed_ms:.1}ms)",
                    first.text, first.confidence
                ),
            );
        }
        Ok(hits)
    }

    /// rec-only OCR（小面积白字裁剪，如 E 技能 CD 数字）。
    pub(crate) fn ocr_rec_only_view(&self, view: bgi_cv::ImageView<'_>) -> Result<OcrResult, String> {
        self.with_ocr(|ocr| {
            ocr.recognize_cropped_bgr_view(view)
                .map_err(|e| e.to_string())
        })
    }

    /// 派蒙图标可见（`Bv.IsInMainUi` 主判定：派蒙菜单可见且不在复苏确认弹窗或全队死亡复苏界面）。
    pub(crate) fn detect_paimon_visible_step(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Result<bool, String> {
        let paimon_menu = {
            let mut tpl = self.templates.lock().unwrap();
            self.ensure_ui_screens_locked(&mut tpl)?
                .detect_view(frame)
                .map_err(|e| e.to_string())?
                .paimon_menu
        };
        if !paimon_menu {
            return Ok(false);
        }
        if self.detect_revive_prompt_step(frame).unwrap_or(false) {
            return Ok(false);
        }
        if self.detect_revive_modal_step(frame).unwrap_or(false) {
            return Ok(false);
        }
        Ok(true)
    }

    /// 复苏确认弹窗检测（严格对齐 C# `BvStatus.IsInRevivePrompt`）：
    /// 1. 在右下四分之一 ROI 匹配 `AutoFight/confirm.png`（不复用 AutoEat 营养袋图标）；
    /// 2. 命中后 OCR 上半屏确认包含「复苏」/「復甦」/「Revive」。
    pub(crate) fn detect_revive_prompt_step(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Result<bool, String> {
        let has_confirm = {
            let mut infer = self.infer.lock().unwrap();
            self.ensure_combat_matcher_locked(&mut infer)?
                .has_revive_confirm_view(frame)
                .map_err(|e| e.to_string())?
        };
        if !has_confirm {
            return Ok(false);
        }
        let top_half = bgi_cv::PixelRect::new(0, 0, frame.width, (frame.height / 2).max(1));
        let ocr = self.ocr_script_view(frame, Some(top_half))?;
        let text = ocr.text.as_str();
        Ok(text.contains("复苏")
            || text.contains("復甦")
            || text.to_ascii_lowercase().contains("revive"))
    }

    /// 全队死亡底部「复苏」按钮界面检测（严格对齐 C# `BvStatus.IsInReviveModal` + `IsReviveButtonText`）：
    /// 仅匹配底部按钮 ROI `(0.25w, 0.88h, 0.50w, 0.10h)` 内的按钮短文本，排除说明文案。
    pub(crate) fn detect_revive_modal_step(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Result<bool, String> {
        let cw = frame.width;
        let ch = frame.height;
        if cw < 320 || ch < 240 {
            return Ok(false);
        }
        let roi = bgi_cv::PixelRect::new(
            (f64::from(cw) * 0.25) as u32,
            (f64::from(ch) * 0.88) as u32,
            ((f64::from(cw) * 0.50) as u32).max(1),
            ((f64::from(ch) * 0.10) as u32).max(1),
        );
        let ocr = self.ocr_script_view(frame, Some(roi))?;
        let is_revive_button = |raw: &str| -> bool {
            let normalized: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
            for label in ["复苏", "復甦", "Revive"] {
                let norm_cmp = if label.is_ascii() {
                    normalized.to_ascii_lowercase()
                } else {
                    normalized.clone()
                };
                let label_cmp = if label.is_ascii() {
                    label.to_ascii_lowercase()
                } else {
                    label.to_string()
                };
                let n_len = norm_cmp.chars().count();
                let l_len = label_cmp.chars().count();
                if norm_cmp == label_cmp || (norm_cmp.contains(&label_cmp) && n_len <= l_len + 1) {
                    return true;
                }
            }
            false
        };
        Ok(ocr.regions.iter().any(|r| is_revive_button(&r.text))
            || (ocr.regions.is_empty() && is_revive_button(&ocr.text)))
    }

    /// 大世界通用 YOLO 目标检测（`BgiOnnxModel.BgiWorld`：`Assets/Model/World/bgi_world.onnx`）。
    /// 供 `ScanPickTask` 检测 `"drops"` / `"ore"` 与战斗目标检测使用。
    pub(crate) fn detect_world_items_step(
        &self,
        frame: bgi_cv::ImageView<'_>,
    ) -> Result<Vec<WorldDetection>, String> {
        let mut infer = self.infer.lock().unwrap();
        if infer.world_detector.is_none() {
            let model_path = self.assets_root().join("Model").join("World").join("bgi_world.onnx");
            let detector = WorldDetector::load(&model_path, None).map_err(|e| e.to_string())?;
            infer.world_detector = Some(detector);
        }
        infer
            .world_detector
            .as_mut()
            .expect("world_detector initialized")
            .detect_bgr_view(frame)
            .map_err(|e| e.to_string())
    }

    /// 通用模板探测：灰度 matchTemplate，命中返回中心点与分数。
    /// `template_id` 来自 assets/index.json 的 `ui.*` 键。
    pub(crate) fn find_template_step(
        &self,
        frame: &bgi_cv::CvImage,
        template_id: &str,
        threshold: f64,
    ) -> Result<Option<(i32, i32, f64)>, String> {
        let path = self.load_asset_template(template_id)?;
        let template = bgi_cv::CvImage::imread_gray(&path)
            .map_err(|e| format!("读取模板 {template_id} 失败: {e}"))?;
        if template.is_empty() {
            return Err(format!("模板 {template_id} 为空"));
        }
        let grey = frame
            .cvt_color(bgi_cv::color_code::BGR2GRAY)
            .map_err(|e| e.to_string())?;
        let result = grey
            .match_template_ccoeff_normed(&template)
            .map_err(|e| e.to_string())?;
        let loc = result.min_max_loc().map_err(|e| e.to_string())?;
        if loc.max_val < threshold {
            return Ok(None);
        }
        let x = loc.max_loc[0] + template.cols() / 2;
        let y = loc.max_loc[1] + template.rows() / 2;
        Ok(Some((x, y, loc.max_val)))
    }

    /// 归一化 ROI 内的分辨率自适应模板匹配（1920x1080 基准模板按当前画面比例缩放）。
    /// 命中返回完整客户区坐标 `(center_x, center_y, width, height, score)`。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn find_template_scaled_in_roi(
        &self,
        frame_bytes: &[u8],
        frame_w: u32,
        frame_h: u32,
        is_bgr24: bool,
        template_id: &str,
        roi: [f32; 4],
        threshold: f64,
    ) -> Result<Option<(i32, i32, u32, u32, f64)>, String> {
        if frame_w == 0 || frame_h == 0 {
            return Ok(None);
        }
        let x1 = (roi[0].clamp(0.0, 1.0) * frame_w as f32).floor() as u32;
        let y1 = (roi[1].clamp(0.0, 1.0) * frame_h as f32).floor() as u32;
        let x2 = (roi[2].clamp(0.0, 1.0) * frame_w as f32).ceil() as u32;
        let y2 = (roi[3].clamp(0.0, 1.0) * frame_h as f32).ceil() as u32;
        if x2 <= x1 || y2 <= y1 {
            return Ok(None);
        }
        let roi_rect = bgi_cv::PixelRect::new(x1, y1, x2 - x1, y2 - y1);
        let path = self.load_asset_template(template_id)?;
        let raw_tpl = bgi_cv::CvImage::imread_gray(&path)
            .map_err(|e| format!("读取模板 {template_id} 失败: {e}"))?;
        if raw_tpl.is_empty() {
            return Err(format!("模板 {template_id} 为空"));
        }
        let scale = (frame_w as f64 / 1920.0).min(frame_h as f64 / 1080.0);
        let template = if (scale - 1.0).abs() > 0.01 {
            let tw = (raw_tpl.cols() as f64 * scale).round().max(1.0) as u32;
            let th = (raw_tpl.rows() as f64 * scale).round().max(1.0) as u32;
            if scale < 1.0 {
                raw_tpl.resize_area(tw, th).map_err(|e| e.to_string())?
            } else {
                raw_tpl.resize_cubic(tw, th).map_err(|e| e.to_string())?
            }
        } else {
            raw_tpl
        };
        if roi_rect.width < template.cols().max(0) as u32
            || roi_rect.height < template.rows().max(0) as u32
        {
            return Ok(None);
        }
        let matched = crate::cv_service::with_frame_image_view(
            frame_bytes,
            frame_w,
            frame_h,
            is_bgr24,
            |full_bgr| {
                let crop_bgr = bgi_cv::crop_roi_to_bgr_owned(full_bgr, roi_rect)
                    .map_err(|e| e.to_string())?;
                let grey = bgi_cv::CvImage::from_owned(&crop_bgr)
                    .and_then(|img| img.cvt_color(bgi_cv::color_code::BGR2GRAY))
                    .map_err(|e| e.to_string())?;
                let scores = grey
                    .match_template_ccoeff_normed(&template)
                    .map_err(|e| e.to_string())?;
                let loc = scores.min_max_loc().map_err(|e| e.to_string())?;
                if loc.max_val < threshold {
                    return Ok(None);
                }
                let tw = template.cols().max(0) as u32;
                let th = template.rows().max(0) as u32;
                let cx = x1 as i32 + loc.max_loc[0] + (tw / 2) as i32;
                let cy = y1 as i32 + loc.max_loc[1] + (th / 2) as i32;
                Ok(Some((cx, cy, tw, th, loc.max_val)))
            },
        )?;
        Ok(matched)
    }

    pub(crate) fn detect_chest_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(ChestObservation, bool), String> {
        let format = if is_bgr24 {
            bgi_cv::ImageFormat::Bgr24
        } else {
            bgi_cv::ImageFormat::Bgra32
        };
        let raw_view = bgi_cv::ImageView::from_tight(bytes, width, height, format)
            .map_err(|e| e.to_string())?;
        let owned_bgr = if is_bgr24 {
            None
        } else {
            Some(
                bgi_cv::crop_roi_to_bgr_owned(raw_view, bgi_cv::PixelRect::new(0, 0, width, height))
                    .map_err(|e| e.to_string())?,
            )
        };
        let full_bgr = match owned_bgr.as_ref() {
            Some(owned) => owned.as_view(),
            None => raw_view,
        };
        let mut tpl = self.templates.lock().unwrap();
        let chest = self
            .ensure_chest_matcher_locked(&mut tpl)?
            .detect_view(full_bgr)
            .map_err(|e| e.to_string())?;
        let gameplay = self
            .ensure_ui_screens_locked(&mut tpl)?
            .detect_view(full_bgr)
            .map_err(|e| e.to_string())?
            .is_gameplay();
        Ok((chest, gameplay))
    }

    pub(crate) fn detect_rewards_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(Vec<bgi_task::RewardCandidate>, bool), String> {
        let format = if is_bgr24 {
            bgi_cv::ImageFormat::Bgr24
        } else {
            bgi_cv::ImageFormat::Bgra32
        };
        let raw_view = bgi_cv::ImageView::from_tight(bytes, width, height, format)
            .map_err(|e| e.to_string())?;
        let owned_bgr = if is_bgr24 {
            None
        } else {
            Some(
                bgi_cv::crop_roi_to_bgr_owned(raw_view, bgi_cv::PixelRect::new(0, 0, width, height))
                    .map_err(|e| e.to_string())?,
            )
        };
        let full_bgr = match owned_bgr.as_ref() {
            Some(owned) => owned.as_view(),
            None => raw_view,
        };
        let mut tpl = self.templates.lock().unwrap();
        self.ensure_reward_matcher_locked(&mut tpl)
            .and_then(|m| m.detect_view(full_bgr).map_err(|e| e.to_string()))
    }
}
