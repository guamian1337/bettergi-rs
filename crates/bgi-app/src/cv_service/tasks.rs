#[allow(unused_imports)]
use super::*;

impl CvOcrServices {
    /// 自动秘境单帧检测：返回 `(最高置信度石化古树框 (x, y, w, h, conf), 小地图相机朝向角度 0..360)`。
    pub(crate) fn detect_petrified_tree_and_camera_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(Option<(f32, f32, f32, f32, f32)>, Option<f32>), String> {
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok((|| -> Result<(Option<(f32, f32, f32, f32, f32)>, Option<f32>), String> {
                let camera_angle = extract_minimap_bgr(full_bgr).ok().and_then(|minimap_bgr| {
                    let mut map = self.map.lock().unwrap();
                    if map.orient.is_none() {
                        map.orient = MiniMapPreprocessor::new().ok();
                    }
                    map.orient
                        .as_mut()
                        .and_then(|o| o.compute_camera_orientation(&minimap_bgr).ok())
                        .map(|(angle, _conf)| angle)
                });
                let mut infer = self.infer.lock().unwrap();
                let tree_box = self
                    .ensure_tree_detector_locked(&mut infer)?
                    .detect_bgr(full_bgr)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .max_by(|a, b| a.confidence.total_cmp(&b.confidence))
                    .map(|d| (d.x, d.y, d.width, d.height, d.confidence));
                Ok((tree_box, camera_angle))
            })())
        })
        .map_err(|e| e.to_string())?
    }

    /// 仅计算当前小地图相机朝向角度（0..360，0°/360° 为正东，对齐 C# `CameraOrientation.Compute`）。
    pub(crate) fn detect_camera_orientation_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<f32>, String> {
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok((|| -> Result<Option<f32>, String> {
                let Ok(minimap_bgr) = extract_minimap_bgr(full_bgr) else {
                    return Ok(None);
                };
                let mut map = self.map.lock().unwrap();
                if map.orient.is_none() {
                    map.orient = Some(MiniMapPreprocessor::new().map_err(|e| e.to_string())?);
                }
                let (angle, _conf) = map
                    .orient
                    .as_mut()
                    .unwrap()
                    .compute_camera_orientation(&minimap_bgr)
                    .map_err(|e| e.to_string())?;
                Ok(Some(angle))
            })())
        })
        .map_err(|e| e.to_string())?
    }

    pub(crate) fn detect_weapon_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<WeaponDetails>, String> {
        let rois = weapon_rois(width, height)
            .ok_or_else(|| "武器详情识别仅支持严格 16:9 的抓图分辨率".to_string())?;
        let name_roi = weapon_roi_to_normalized(rois.name, width, height);
        let name_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            name_roi.x0,
            name_roi.y0,
            name_roi.x1,
            name_roi.y1,
        )?;
        let level_roi = weapon_roi_to_normalized(rois.level, width, height);
        let level_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            level_roi.x0,
            level_roi.y0,
            level_roi.x1,
            level_roi.y1,
        )?;
        let mut infer = self.infer.lock().unwrap();
        let catalog = self.ensure_weapon_name_catalog_locked(&mut infer)?;
        Ok(weapon_details_from_hits(&name_hits, &level_hits, catalog))
    }

    pub(crate) fn detect_talent_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<TalentDetails>, String> {
        let rois = talent_rois(width, height)
            .ok_or_else(|| "天赋详情识别仅支持严格 16:9 的抓图分辨率".to_string())?;
        let page_gate_roi = talent_roi_to_normalized(rois.page_gate, width, height);
        let page_gate_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            page_gate_roi.x0,
            page_gate_roi.y0,
            page_gate_roi.x1,
            page_gate_roi.y1,
        )?;
        if page_gate_hits.is_empty() || !is_talent_detail_text(&join_ocr_hits(&page_gate_hits)) {
            return Ok(None);
        }
        let type_roi = talent_roi_to_normalized(rois.talent_type, width, height);
        let type_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            type_roi.x0,
            type_roi.y0,
            type_roi.x1,
            type_roi.y1,
        )?;
        let level_roi = talent_roi_to_normalized(rois.level, width, height);
        let level_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            level_roi.x0,
            level_roi.y0,
            level_roi.x1,
            level_roi.y1,
        )?;
        let bonus_roi = talent_roi_to_normalized(rois.bonus, width, height);
        let bonus_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            bonus_roi.x0,
            bonus_roi.y0,
            bonus_roi.x1,
            bonus_roi.y1,
        )?;
        Ok(talent_details_from_hits(
            &page_gate_hits,
            &type_hits,
            &level_hits,
            &bonus_hits,
        ))
    }

    pub(crate) fn detect_character_attribute_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<CharacterAttributeDetails>, String> {
        let roi = character_attribute_roi(width, height)
            .ok_or_else(|| "角色属性识别仅支持严格 16:9 的抓图分辨率".to_string())?;
        let gate_image = with_frame_bgr_view(bytes, width, height, is_bgr24, attribute_tab_ocr_image)
            .map_err(|error| error.to_string())?;
        let gate_started = Instant::now();
        let gate_result = self.with_ocr(|ocr| {
            ocr.recognize_bgr_mat(&gate_image)
                .map_err(|error| error.to_string())
        })?;
        let gate_hits: Vec<OcrHit> = gate_result
            .regions
            .iter()
            .map(|region| OcrHit {
                text: region.text.clone(),
                center_x: (region.x + region.width * 0.5).round() as i32,
                center_y: (region.y + region.height * 0.5).round() as i32,
                confidence: region.score,
            })
            .collect();
        self.log_pub.emit(
            LogLevel::Info,
            "OCR",
            format!(
                "[角色属性页门控] 左侧 20% HSV 阈值 OCR 命中 {} 条 [{}] ({:.1}ms)",
                gate_hits.len(),
                ocr_hit_summary(&gate_hits),
                gate_started.elapsed().as_secs_f32() * 1000.0
            ),
        );
        if !attribute_page_from_hits(&gate_hits) {
            return Ok(None);
        }
        let level_roi = character_attribute_roi_to_normalized(roi, width, height);
        let level_hits = self.ocr_roi_step(
            bytes,
            width,
            height,
            is_bgr24,
            level_roi.x0,
            level_roi.y0,
            level_roi.x1,
            level_roi.y1,
        )?;
        let details = character_attribute_details_from_hits(&level_hits);
        self.log_pub.emit(
            LogLevel::Info,
            "OCR",
            format!(
                "[角色属性等级区] ROI {},{},{}x{} OCR 命中 {} 条 [{}] → {}",
                roi.x,
                roi.y,
                roi.width,
                roi.height,
                level_hits.len(),
                ocr_hit_summary(&level_hits),
                character_attribute_diagnosis(&level_hits)
            ),
        );
        Ok(details)
    }

    pub(crate) fn detect_reward_result_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<RewardPageObservation, String> {
        if width != 1920 || height != 1080 {
            return Err("奖励结果页识别仅支持 1920×1080 抓图分辨率".into());
        }
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok((|| -> Result<RewardPageObservation, String> {
                let (band_x, band_y, band_width, band_height) = REWARD_BAND_ROI_1080P;
                let band = opencv::core::Mat::roi(
                    full_bgr,
                    opencv::core::Rect::new(band_x, band_y, band_width, band_height),
                )
                .map_err(|error| error.to_string())?;
                let rects = detect_reward_card_rects(&band).map_err(|error| error.to_string())?;
                let mut cards = Vec::with_capacity(rects.len());
                for (index, rect) in rects.into_iter().enumerate() {
                    let card = opencv::core::Mat::roi(
                        &band,
                        opencv::core::Rect::new(rect.x, rect.y, rect.width, rect.height),
                    )
                    .map_err(|error| error.to_string())?;
                    let prepared = prepare_reward_card(&card).map_err(|error| error.to_string())?;
                    let icon_match = {
                        let mut infer = self.infer.lock().unwrap();
                        self.ensure_item_icon_recognizer_locked(&mut infer)?
                            .recognize_item_bgr_125(&prepared.icon)
                            .map_err(|error| {
                                format!("奖励卡片 {} 的 ItemV2 识别失败: {error}", index + 1)
                            })?
                    };
                    let identity = icon_match.map(|matched| RewardIdentity {
                        name: matched.name,
                        quality_level: (matched.quality_level > 0).then_some(matched.quality_level),
                    });
                    let count = if let Some(count_image) = &prepared.count {
                        let result = self.with_ocr(|ocr| {
                            ocr.recognize_cropped_bgr_mat(&count_image.normalized)
                                .map_err(|error| {
                                    format!("奖励卡片 {} 的数量 OCR 失败: {error}", index + 1)
                                })
                        })?;
                        reward_count_from_ocr(&result, count_image)
                    } else {
                        None
                    };
                    self.log_pub.emit(
                        LogLevel::Info,
                        "CV",
                        format!(
                            "[奖励卡片] #{} 名称={} 数量={}",
                            index + 1,
                            identity.as_ref().map_or("未知", |item| item.name.as_str()),
                            count.map_or_else(|| "未知".into(), |value| value.to_string())
                        ),
                    );
                    cards.push(RewardCardObservation {
                        rect: RewardCardRect {
                            x: rect.x + band_x,
                            y: rect.y + band_y,
                            width: rect.width,
                            height: rect.height,
                        },
                        identity,
                        count,
                    });
                }
                Ok(RewardPageObservation(cards))
            })())
        })
        .map_err(|error| error.to_string())?
    }

    pub(crate) fn detect_artifact_salvage_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<ArtifactSalvageStep, String> {
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok((|| -> Result<ArtifactSalvageStep, String> {
                let observation = {
                    let mut tpl = self.templates.lock().unwrap();
                    self.ensure_artifact_salvage_matcher_locked(&mut tpl)?
                        .detect(full_bgr)
                        .map_err(|e| e.to_string())?
                };
                let mut icon_matches = vec![None; MAX_SALVAGE_CELLS_PER_PAGE];
                if observation.salvage_page_visible()
                    && let Some(grid) = observation.grid
                    && grid.cells.iter().any(|cell| cell.present)
                {
                    let mut infer = self.infer.lock().unwrap();
                    let recognizer = self.ensure_item_icon_recognizer_locked(&mut infer)?;
                    for cell in grid.cells {
                        if !cell.present {
                            continue;
                        }
                        let icon =
                            resize_card_for_icon(full_bgr, cell.rect).map_err(|e| e.to_string())?;
                        icon_matches[cell.index as usize] =
                            recognizer.recognize_bgr_125(&icon).map_err(|error| {
                                format!("圣遗物格子 {} 的 ItemV2 识别失败: {error}", cell.index)
                            })?;
                    }
                }
                Ok(ArtifactSalvageStep {
                    observation,
                    icon_matches,
                })
            })())
        })
        .map_err(|e| e.to_string())?
    }

    pub(crate) fn detect_auto_wood_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(AutoWoodObservation, bool), String> {
        let started = Instant::now();
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            Ok((|| -> Result<(AutoWoodObservation, bool), String> {
                let mut tpl = self.templates.lock().unwrap();
                let wood = self
                    .ensure_auto_wood_matcher_locked(&mut tpl)?
                    .probe(full_bgr)
                    .map_err(|e| e.to_string())?;
                let screens = self
                    .ensure_ui_screens_locked(&mut tpl)?
                    .probe(full_bgr)
                    .map_err(|e| e.to_string())?;
                let gameplay = screens.is_gameplay();
                self.report_auto_wood_locked(
                    &mut tpl,
                    &wood,
                    &screens,
                    gameplay,
                    width,
                    height,
                    started.elapsed(),
                );
                Ok((wood.observation(width, height), gameplay))
            })())
        })
        .map_err(|e| e.to_string())?
    }

    /// Emits the full auto-wood detection result so a failed "必须处于游戏画面"
    /// check can be traced to a specific template and score.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn report_auto_wood_locked(
        &self,
        tpl: &mut TemplateState,
        wood: &AutoWoodProbes,
        screens: &UiScreenProbes,
        gameplay: bool,
        width: u32,
        height: u32,
        elapsed: Duration,
    ) {
        let blockers = [
            screens.talk.hit.is_some(),
            screens.in_domain.hit.is_some(),
            screens.inventory.hit.is_some(),
            screens.paimon_menu.hit.is_some(),
            screens.cooking_page.hit.is_some(),
        ];
        let key = format!("{gameplay}:{blockers:?}");
        let changed = tpl
            .auto_wood_report
            .as_ref()
            .is_some_and(|report| report.key != key);
        let due = tpl
            .auto_wood_report
            .as_ref()
            .is_none_or(|report| report.at.elapsed() >= AUTO_WOOD_REPORT_INTERVAL);
        if !changed && !due {
            return;
        }
        tpl.auto_wood_report = Some(AutoWoodReport {
            key,
            at: Instant::now(),
        });

        let scale = (f64::from(width) / 1920.0).min(f64::from(height) / 1080.0);
        let message = format!(
            "[砍树检测] {width}x{height} s={scale:.2} t={:.1}ms gameplay={gameplay} | 屏(talk={:.2} paimon={:.2} domain={:.2} inv={:.2} cook={:.2} 阈值 0.82) | 木(gadget={:.2} menu={:.2} confirm={:.2} enter={:.2} 阈值 0.80)",
            elapsed.as_secs_f64() * 1000.0,
            screens.talk.best,
            screens.paimon_menu.best,
            screens.in_domain.best,
            screens.inventory.best,
            screens.cooking_page.best,
            wood.gadget.best,
            wood.menu.best,
            wood.confirm.best,
            wood.enter_game.best,
        );
        // Hits carry their own score and click point; append them only when present.
        let hits: Vec<String> = [
            screen_text("talk", &screens.talk),
            screen_text("paimon", &screens.paimon_menu),
            screen_text("domain", &screens.in_domain),
            screen_text("inv", &screens.inventory),
            screen_text("cook", &screens.cooking_page),
            probe_text("gadget", wood.gadget.best, wood.gadget.hit),
            probe_text("menu", wood.menu.best, wood.menu.hit),
            probe_text("confirm", wood.confirm.best, wood.confirm.hit),
            probe_text("enter", wood.enter_game.best, wood.enter_game.hit),
        ]
        .into_iter()
        .filter(|item| item.contains('@'))
        .collect();
        let message = if hits.is_empty() {
            message
        } else {
            format!("{message} | 命中 {}", hits.join(" "))
        };
        let level = if changed {
            LogLevel::Info
        } else {
            LogLevel::Debug
        };
        self.log_pub.emit(level, "CV", message);
    }

    pub(crate) fn detect_fishing_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<FishingObservation, String> {
        let (_, _, ocr) = self.with_ocr(|ocr| {
            ocr.recognize_frame_roi(
                bytes,
                width,
                height,
                is_bgr24,
                fishing_bite_roi(width, height),
            )
            .map_err(|e| e.to_string())
        })?;
        let bite_text = (!ocr.text.trim().is_empty()).then_some(ocr.text.as_str());
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            Ok(self
                .ensure_fishing_matcher_locked(&mut tpl)
                .and_then(|m| m.detect(full_bgr, bite_text).map_err(|e| e.to_string())))
        })
        .map_err(|e| e.to_string())?
    }

    pub(crate) fn detect_expedition_observation(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<ExpeditionObservation, String> {
        with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut tpl = self.templates.lock().unwrap();
            Ok(self
                .ensure_expedition_matcher_locked(&mut tpl)
                .and_then(|m| m.observe(full_bgr).map_err(|e| e.to_string())))
        })
        .map_err(|e| e.to_string())?
    }

    pub(crate) fn detect_expedition_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<ExpeditionPageState>, String> {
        let observation = self.detect_expedition_observation(bytes, width, height, is_bgr24)?;
        let state = observation.state();
        self.log_pub.emit(
            LogLevel::Info,
            "CV",
            format!(
                "[派遣页面只读识别] {}",
                state.map_or_else(
                    || "未检测到唯一明确图标；不能推断为无奖励或零完成".to_string(),
                    |state| state.label().to_string(),
                )
            ),
        );
        Ok(state)
    }

    pub(crate) fn detect_mining_step(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<MiningObservation, String> {
        let started = Instant::now();
        let observation = self.detect_mining_observation(bytes, width, height, is_bgr24, false)?;
        self.log_pub.emit(
            LogLevel::Info,
            "CV",
            format!(
                "[自动采矿只读识别] 聚类={} 目标={} ({:.1}ms)",
                observation.cluster_count,
                observation.target.map_or_else(
                    || "无".into(),
                    |target| format!("({}, {})", target.center_x, target.center_y)
                ),
                started.elapsed().as_secs_f32() * 1000.0
            ),
        );
        Ok(observation)
    }

    /// 采矿识别但不写日志：瞄准闭环每 150ms 采样一次，逐帧日志会淹没有效信息。
    pub(crate) fn detect_mining_observation(
        &self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prefer_right: bool,
    ) -> Result<MiningObservation, String> {
        let detections = with_frame_bgr_view(bytes, width, height, is_bgr24, |full_bgr| {
            let mut infer = self.infer.lock().unwrap();
            Ok(self
                .ensure_mining_detector_locked(&mut infer)
                .and_then(|d| d.detect_bgr(full_bgr).map_err(|error| error.to_string())))
        })
        .map_err(|error| error.to_string())??;
        let detections = detections
            .into_iter()
            .map(|detection| MiningDetection {
                x: detection.x,
                y: detection.y,
                width: detection.width,
                height: detection.height,
                confidence: detection.confidence,
            })
            .collect::<Vec<_>>();
        let rects = filter_ore_detections(&detections);
        Ok(select_nearest_mining_target(
            &rects,
            width,
            height,
            prefer_right,
        ))
    }

}

const WEAPON_MIN_OCR_CONFIDENCE: f32 = 0.9;
const TALENT_MIN_OCR_CONFIDENCE: f32 = 0.9;
/// Floor for rejecting OCR noise only. C# `CharacterDevelopmentTask.OcrText` performs no
/// score filtering at all and relies on "three identical samples" for correctness; keeping
/// the floor above 0.9 rejected perfectly usable `90/90` reads whose single-glyph score
/// dipped to ~0.88, which made the 10-sample window fail.
const CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE: f32 = 0.5;
const REWARD_COUNT_MIN_OCR_CONFIDENCE: f32 = 0.9;

pub(super) fn weapon_roi_to_normalized(roi: WeaponPixelRoi, width: u32, height: u32) -> NormalizedRoi {
    let x0 = roi.x as f32 / width as f32;
    let y0 = roi.y as f32 / height as f32;
    let x1 = (roi.x + roi.width) as f32 / width as f32;
    let y1 = (roi.y + roi.height) as f32 / height as f32;
    NormalizedRoi {
        x0: x0.next_up(),
        y0: y0.next_up(),
        x1: x1.next_down(),
        y1: y1.next_down(),
    }
}

pub(super) fn weapon_details_from_hits(
    name_hits: &[OcrHit],
    level_hits: &[OcrHit],
    catalog: &WeaponNameCatalog,
) -> Option<WeaponDetails> {
    if name_hits.is_empty()
        || level_hits.is_empty()
        || name_hits
            .iter()
            .chain(level_hits)
            .any(|hit| !hit.confidence.is_finite() || hit.confidence < WEAPON_MIN_OCR_CONFIDENCE)
    {
        return None;
    }
    let name_text = name_hits
        .iter()
        .map(|hit| hit.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let level_text = level_hits
        .iter()
        .map(|hit| hit.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let matched = catalog.match_name(&name_text).ok()?;
    if !matched.reliable {
        return None;
    }
    let levels = parse_weapon_level_pair(&level_text)?;
    WeaponDetails::try_new(matched.name, levels.level, levels.limit).ok()
}

pub(super) fn talent_roi_to_normalized(roi: TalentPixelRoi, width: u32, height: u32) -> NormalizedRoi {
    let x0 = roi.x as f32 / width as f32;
    let y0 = roi.y as f32 / height as f32;
    let x1 = (roi.x + roi.width) as f32 / width as f32;
    let y1 = (roi.y + roi.height) as f32 / height as f32;
    NormalizedRoi {
        x0: x0.next_up(),
        y0: y0.next_up(),
        x1: x1.next_down(),
        y1: y1.next_down(),
    }
}

pub(super) fn join_ocr_hits(hits: &[OcrHit]) -> String {
    hits.iter()
        .map(|hit| hit.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn talent_details_from_hits(
    page_gate_hits: &[OcrHit],
    type_hits: &[OcrHit],
    level_hits: &[OcrHit],
    bonus_hits: &[OcrHit],
) -> Option<TalentDetails> {
    if page_gate_hits.is_empty()
        || type_hits.is_empty()
        || level_hits.is_empty()
        || page_gate_hits
            .iter()
            .chain(type_hits)
            .chain(level_hits)
            .chain(bonus_hits)
            .any(|hit| !hit.confidence.is_finite() || hit.confidence < TALENT_MIN_OCR_CONFIDENCE)
    {
        return None;
    }
    if !is_talent_detail_text(&join_ocr_hits(page_gate_hits)) {
        return None;
    }
    let talent_type = parse_talent_type(&join_ocr_hits(type_hits))?;
    let level = parse_talent_level(&join_ocr_hits(level_hits))?;
    let has_bonus = parse_talent_bonus(&join_ocr_hits(bonus_hits))?;
    TalentDetails::try_new(talent_type, level, has_bonus).ok()
}

pub(super) fn character_attribute_roi_to_normalized(
    roi: CharacterAttributePixelRoi,
    width: u32,
    height: u32,
) -> NormalizedRoi {
    let x0 = roi.x as f32 / width as f32;
    let y0 = roi.y as f32 / height as f32;
    let x1 = (roi.x + roi.width) as f32 / width as f32;
    let y1 = (roi.y + roi.height) as f32 / height as f32;
    NormalizedRoi {
        x0: x0.next_up(),
        y0: y0.next_up(),
        x1: x1.next_down(),
        y1: y1.next_down(),
    }
}

/// Renders OCR hits as `"文本"@0.97` items so a failing gate can be read directly from
/// the log instead of guessing which region went wrong.
pub(super) fn ocr_hit_summary(hits: &[OcrHit]) -> String {
    if hits.is_empty() {
        return "-".to_string();
    }
    hits.iter()
        .map(|hit| format!("{:?}@{:.2}", hit.text, hit.confidence))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Explains why the level region did or did not produce a level pair.
pub(super) fn character_attribute_diagnosis(hits: &[OcrHit]) -> String {
    if hits.is_empty() {
        return "等级区未识别到任何文本（ROI 可能偏移或画面未停在属性页）".to_string();
    }
    if let Some(low) = hits.iter().find(|hit| {
        !hit.confidence.is_finite() || hit.confidence < CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
    }) {
        return format!(
            "置信度不足: {:?}@{:.2} < {:.2}",
            low.text, low.confidence, CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
        );
    }
    let joined = join_ocr_hits(hits);
    match parse_character_level_pair(&joined) {
        Some(details) => format!("Lv {}/{}", details.level, details.level_limit),
        None => format!("无法解析出「当前等级/等级上限」: {joined:?}"),
    }
}

pub(super) fn attribute_page_from_hits(hits: &[OcrHit]) -> bool {
    hits.iter().any(|hit| {
        hit.text.contains("属性")
            && hit.confidence.is_finite()
            && hit.confidence >= CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
    })
}

pub(super) fn character_attribute_details_from_hits(hits: &[OcrHit]) -> Option<CharacterAttributeDetails> {
    if hits.is_empty()
        || hits.iter().any(|hit| {
            !hit.confidence.is_finite() || hit.confidence < CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
        })
    {
        return None;
    }
    parse_character_level_pair(&join_ocr_hits(hits))
}

pub(super) fn reward_count_from_ocr(result: &OcrResult, prepared: &RewardCountPreparation) -> Option<u32> {
    if result.regions.len() != 1
        || result.regions.iter().any(|region| {
            !region.score.is_finite() || region.score < REWARD_COUNT_MIN_OCR_CONFIDENCE
        })
    {
        return None;
    }
    let bounds = prepared.foreground_bounds?;
    let aspect = f64::from(bounds.width) / f64::from(bounds.height.max(1));
    let parsed = parse_reward_count(&result.text);
    if prepared.component_count == 1 && aspect <= 0.45 && parsed != Some(1) {
        return Some(1);
    }
    if prepared.component_count == 1 && parsed == Some(1) && aspect >= 0.65 {
        return Some(7);
    }
    parsed
}

pub(super) fn fishing_bite_roi(width: u32, height: u32) -> NormalizedRoi {
    let width = width.max(1);
    let height = height.max(1);
    let x = width / 3;
    let roi_width = width / 3;
    // PaddleOCR floors the start and ceils the end. Bias normalized endpoints
    // inward so f32 rounding cannot expand or shift the requested pixel ROI.
    let x0 = (x as f32 / width as f32).next_up();
    let x1 = ((x + roi_width) as f32 / width as f32).next_down();
    NormalizedRoi {
        x0,
        y0: 0.0,
        x1,
        y1: ((height / 2) as f32 / height as f32).next_down(),
    }
}

