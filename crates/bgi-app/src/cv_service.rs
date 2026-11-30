use opencv::prelude::MatTraitConst;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bgi_control::{CvDebugResult, LogLevel, LogPublisher};
use bgi_cv::artifact_salvage::{
    ArtifactSalvageMatcher, ArtifactSalvageObservation, resize_card_for_icon,
};
use bgi_cv::assets::{AssetCatalog, nuget_teyvat_map_dir, teyvat_map_dir_override};
use bgi_cv::attribute_page::attribute_tab_ocr_image;
use bgi_cv::auto_pick_templates::{AutoPickObservation, AutoPickPromptMatcher};
use bgi_cv::auto_wood_templates::{AutoWoodMatcher, AutoWoodObservation, AutoWoodProbes};
use bgi_cv::chest_templates::{ChestMatcher, ChestObservation};
use bgi_cv::combat_templates::{
    AvatarActiveCheckContext, CombatTemplateMatcher, asset_scale, to_gray,
};
use bgi_cv::expedition::{ExpeditionMatcher, ExpeditionObservation};
use bgi_cv::fishing_templates::FishingMatcher;
use bgi_cv::matchers::{extract_minimap_bgr, frame_to_bgr_mat};
use bgi_cv::orientation::{MiniMapPreprocessor, compute_character_orientation};
use bgi_cv::quick_triggers::{AutoSkipTemplateMatcher, QuickTeleportMatcher, QuickTeleportProbe};
use bgi_cv::reward_cards::{
    REWARD_BAND_ROI_1080P, RewardCountPreparation, detect_reward_card_rects, prepare_reward_card,
};
use bgi_cv::reward_templates::RewardTemplateMatcher;
use bgi_cv::sift_map::{BigMapSiftMatcher, MiniMapSiftLocalizer};
use bgi_cv::teyvat_minimap::{FineGrayMode, LayerLoadScope, TeyvatMiniMapLocalizer};
use bgi_cv::ui_templates::{
    MotionStatus as CvMotionStatus, ScreenProbe, UiScreenMatcher, UiScreenProbes, UiTemplateMatcher,
};
use bgi_infer::combat_classifier::{CombatClassifier, CombatModelKind};
use bgi_infer::paddle_ocr::{NormalizedRoi, PaddleOcrEngine, PaddleOcrPaths};
use bgi_infer::{
    IdleUnloadPolicy, ItemIconMatch, ItemIconRecognizer, MiningDetector, OcrResult, OcrService,
    WeaponNameCatalog,
};
use bgi_pathing::{BigMapLayerButtons, MinimapObservation, MotionStatus, OcrHit};
use bgi_task::{
    CharacterAttributeDetails, CharacterAttributePixelRoi, ExpeditionPageState, FishingObservation,
    MAX_SALVAGE_CELLS_PER_PAGE, MiningDetection, MiningObservation, RewardCardObservation,
    RewardCardRect, RewardIdentity, RewardPageObservation, TalentDetails, TalentPixelRoi,
    UiCategory, WeaponDetails, WeaponPixelRoi, character_attribute_roi, filter_ore_detections,
    is_talent_detail_text, parse_character_level_pair, parse_reward_count, parse_talent_bonus,
    parse_talent_level, parse_talent_type, parse_weapon_level_pair, select_nearest_mining_target,
    talent_rois, weapon_rois,
};

use crate::pathing_host::to_projection;

pub(crate) struct CookingUiState {
    pub(crate) page_visible: bool,
    pub(crate) white_confirm: Option<(i32, i32)>,
    pub(crate) recover_visible: bool,
}

pub(crate) struct ArtifactSalvageStep {
    pub(crate) observation: ArtifactSalvageObservation,
    pub(crate) icon_matches: Vec<Option<ItemIconMatch>>,
}

/// Throttles the per-tick auto-wood detection dump: state changes log at `Info`,
/// steady-state repetitions at `Debug` no faster than this interval.
const AUTO_WOOD_REPORT_INTERVAL: Duration = Duration::from_millis(1000);

struct AutoWoodReport {
    key: String,
    at: Instant,
}

/// Renders one template result as `name=score` or `name=score@(x,y)` on a hit.
fn probe_text(label: &str, best: f64, hit: Option<(i32, i32, f64)>) -> String {
    match hit {
        Some((x, y, score)) => format!("{label}={score:.2}@({x},{y})"),
        None => format!("{label}={best:.2}"),
    }
}

fn screen_text(label: &str, probe: &ScreenProbe) -> String {
    probe_text(label, probe.best, probe.hit)
}

pub(crate) struct SkillCdTeamSnapshot {
    pub names: [String; 4],
    pub active_slot: Option<usize>,
    pub complete: bool,
}

/// Manages lazy-loaded CV/OCR engines, pathing localization steps, debug probes, and failure dumps.
pub(crate) struct CvOcrServices {
    assets: AssetCatalog,
    sift: Option<BigMapSiftMatcher>,
    minimap: Option<TeyvatMiniMapLocalizer>,
    minimap_sift: Option<MiniMapSiftLocalizer>,
    minimap_match_method: Option<String>,
    orient: Option<MiniMapPreprocessor>,
    ui_matcher: Option<UiTemplateMatcher>,
    ui_screens: Option<UiScreenMatcher>,
    reward_matcher: Option<RewardTemplateMatcher>,
    chest_matcher: Option<ChestMatcher>,
    auto_pick_matcher: Option<AutoPickPromptMatcher>,
    auto_pick_shared: std::sync::Arc<std::sync::Mutex<Option<AutoPickPromptMatcher>>>,
    fishing_matcher: Option<FishingMatcher>,
    expedition_matcher: Option<ExpeditionMatcher>,
    auto_wood_matcher: Option<AutoWoodMatcher>,
    artifact_salvage_matcher: Option<ArtifactSalvageMatcher>,
    auto_skip_matcher: Option<AutoSkipTemplateMatcher>,
    quick_teleport_matcher: Option<QuickTeleportMatcher>,
    item_icon_recognizer: Option<ItemIconRecognizer>,
    mining_detector: Option<MiningDetector>,
    weapon_name_catalog: Option<WeaponNameCatalog>,
    combat_classifier: Option<CombatClassifier>,
    combat_load_e: Option<bool>,
    combat_classifier_last_used: Option<Instant>,
    combat_matcher: Option<CombatTemplateMatcher>,
    ocr: Option<PaddleOcrEngine>,
    map_gray_mode: FineGrayMode,
    last_minimap_pos: Option<(f32, f32)>,
    cooking_ui_checked: Option<Instant>,
    cooking_page: bool,
    cooking_confirm: Option<(i32, i32)>,
    cooking_recover: Option<(i32, i32)>,
    log_pub: LogPublisher,
    last_failed_save: Option<Instant>,
    auto_wood_report: Option<AutoWoodReport>,
}

impl CvOcrServices {
    pub(crate) fn new(
        assets_dir: PathBuf,
        log_pub: LogPublisher,
        map_gray_mode: FineGrayMode,
    ) -> Self {
        let assets = AssetCatalog::load(&assets_dir, "zh-CN")
            .or_else(|_| AssetCatalog::embedded_fallback(&assets_dir))
            .unwrap_or_else(|_| {
                AssetCatalog::embedded_fallback(".").expect("working directory exists")
            });
        Self {
            assets,
            sift: None,
            minimap: None,
            minimap_sift: None,
            minimap_match_method: None,
            orient: None,
            ui_matcher: None,
            ui_screens: None,
            reward_matcher: None,
            chest_matcher: None,
            auto_pick_matcher: None,
            auto_pick_shared: std::sync::Arc::new(std::sync::Mutex::new(None)),
            fishing_matcher: None,
            expedition_matcher: None,
            auto_wood_matcher: None,
            artifact_salvage_matcher: None,
            auto_skip_matcher: None,
            quick_teleport_matcher: None,
            item_icon_recognizer: None,
            mining_detector: None,
            weapon_name_catalog: None,
            combat_classifier: None,
            combat_load_e: None,
            combat_classifier_last_used: None,
            combat_matcher: None,
            ocr: None,
            last_minimap_pos: None,
            cooking_ui_checked: None,
            cooking_page: false,
            cooking_confirm: None,
            cooking_recover: None,
            map_gray_mode,
            log_pub,
            last_failed_save: None,
            auto_wood_report: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_failed_capture(
        &mut self,
        tag: &str,
        reason: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        throttle: bool,
    ) -> Option<PathBuf> {
        let should_save = !throttle
            || self
                .last_failed_save
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(1));

        let saved_path = if should_save {
            self.last_failed_save = Some(Instant::now());
            match crate::logging::save_failed_image(tag, width, height, is_bgr24, bytes) {
                Ok(p) => Some(p),
                Err(err) => {
                    self.log_pub.emit(
                        LogLevel::Warn,
                        "CV",
                        format!("{reason} (保存失败截图出错: {err})"),
                    );
                    return None;
                }
            }
        } else {
            None
        };

        let msg = if let Some(ref p) = saved_path {
            format!("{reason}，已保存截图: {}", p.display())
        } else {
            reason.to_string()
        };
        self.log_pub.emit(LogLevel::Warn, "CV", msg);
        saved_path
    }

    pub(crate) fn set_last_minimap_pos(&mut self, pos: Option<(f32, f32)>) {
        self.last_minimap_pos = pos;
    }

    pub(crate) fn set_minimap_match_method(&mut self, method: Option<String>) {
        self.minimap_match_method = method
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }

    fn uses_sift_minimap(&self) -> bool {
        self.minimap_match_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("SIFT"))
    }

    /// Dumps one frame under `log/failed` without throttling and without logging, so the
    /// caller can attach the path to its own failure message instead of emitting a
    /// second, nearly identical line.
    pub(crate) fn save_failure_frame(
        &mut self,
        tag: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<PathBuf>, String> {
        if bytes.is_empty() || width == 0 || height == 0 {
            return Ok(None);
        }
        crate::logging::save_failed_image(tag, width, height, is_bgr24, bytes).map(Some)
    }

    fn ensure_minimap(&mut self) -> Result<&mut TeyvatMiniMapLocalizer, String> {
        if self.minimap.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let started = Instant::now();
            // 环境变量 BGI_MAP_GRAY_MODE 优先于 core_config.json 的 map_gray_mode。
            let mode = match std::env::var("BGI_MAP_GRAY_MODE") {
                Ok(v) if !v.is_empty() => FineGrayMode::parse(&v),
                _ => self.map_gray_mode,
            };
            let mut localizer = TeyvatMiniMapLocalizer::new_with_mode(
                &teyvat_dir,
                LayerLoadScope::AllLayers,
                Duration::from_secs(180),
                mode,
            )
            .map_err(|e| e.to_string())?;
            localizer.ensure_loaded().map_err(|e| e.to_string())?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[小地图] 已加载全量地表与分层模板 ({} 层, {:.0}ms, 精匹配模式: {})",
                    localizer.loaded_layer_count(),
                    started.elapsed().as_secs_f32() * 1000.0,
                    mode.as_str(),
                ),
            );
            self.minimap = Some(localizer);
        }
        Ok(self.minimap.as_mut().unwrap())
    }

    fn ensure_minimap_sift(&mut self) -> Result<&mut MiniMapSiftLocalizer, String> {
        if self.minimap_sift.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let started = Instant::now();
            let mut localizer =
                MiniMapSiftLocalizer::new(&teyvat_dir, Duration::from_secs(180))
                    .map_err(|e| e.to_string())?;
            localizer.ensure_loaded().map_err(|e| e.to_string())?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[小地图 SIFT] 已加载 2048 特征库 ({} 层, {:.0}ms, dir={})",
                    localizer.loaded_layer_count(),
                    started.elapsed().as_secs_f32() * 1000.0,
                    teyvat_dir.display(),
                ),
            );
            self.minimap_sift = Some(localizer);
        }
        Ok(self.minimap_sift.as_mut().unwrap())
    }

    fn ensure_sift(&mut self) -> Result<&mut BigMapSiftMatcher, String> {
        if self.sift.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let sift =
                BigMapSiftMatcher::load_teyvat_256(&teyvat_dir).map_err(|e| e.to_string())?;
            let ct = sift.coord_transform();
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[大地图 SIFT] 已加载特征库 ({} kps, origin=({:.0}, {:.0}), dir={})",
                    sift.keypoint_count(),
                    ct.origin_x,
                    ct.origin_y,
                    teyvat_dir.display()
                ),
            );
            self.sift = Some(sift);
        }
        Ok(self.sift.as_mut().unwrap())
    }

    fn ensure_ocr(&mut self) -> Result<&mut PaddleOcrEngine, String> {
        if self.ocr.is_none() {
            let paddle_dir = self.assets.root().join("Model").join("PaddleOCR");
            let paths = match self.assets.ocr_paths() {
                Ok((det, rec, dict)) => Some(PaddleOcrPaths {
                    ort_dll_path: None,
                    det_model_path: det,
                    rec_model_path: rec,
                    rec_yml_path: dict,
                }),
                Err(_) => PaddleOcrPaths::from_model_root(&paddle_dir, None),
            }
            .ok_or_else(|| {
                format!(
                    "在 {paddle_dir:?} 下未找到 PP-OCRv6/V5/V4 Det/Rec 模型与 inference.yml"
                )
            })?;
            self.log_pub.emit(
                LogLevel::Info,
                "OCR",
                format!(
                    "已配置 PaddleOCR 模型: det={}, rec={}",
                    paths.det_model_path.display(),
                    paths.rec_model_path.display()
                ),
            );
            self.ocr = Some(PaddleOcrEngine::new(
                paths,
                IdleUnloadPolicy {
                    idle_timeout: Duration::from_secs(60),
                },
            ));
        }
        Ok(self.ocr.as_mut().unwrap())
    }

    /// Loads all combat models before the first capture. E is optional and is never
    /// loaded while the feature is disabled. A changed E setting is applied only at
    /// a preparation boundary, not while a combat recognition loop is running.
    pub(crate) fn prepare_combat_vision(&mut self, load_e: bool) -> Result<(), String> {
        self.ensure_combat_classifier(load_e)?;
        // OCR is the required fallback for every uncertain avatar slot.
        self.ensure_ocr()?;
        Ok(())
    }

    pub(crate) fn ensure_combat_classifier(
        &mut self,
        load_e: bool,
    ) -> Result<&mut CombatClassifier, String> {
        let reload_for_e = self.combat_load_e.is_some_and(|loaded| loaded != load_e);
        if self.combat_classifier.is_none() || reload_for_e {
            let model_dir = self.assets.root().join("Model").join("Common");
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
            self.combat_classifier = Some(classifier);
            self.combat_load_e = Some(load_e);
        }
        self.combat_classifier_last_used = Some(Instant::now());
        Ok(self.combat_classifier.as_mut().expect("just loaded"))
    }

    fn ensure_combat_matcher(&mut self) -> Result<&CombatTemplateMatcher, String> {
        if self.combat_matcher.is_none() {
            let matcher = CombatTemplateMatcher::new().map_err(|e| e.to_string())?;
            self.combat_matcher = Some(matcher);
        }
        Ok(self.combat_matcher.as_ref().expect("just initialized"))
    }

    /// 静默识别当前出战队伍角色名（1~4 号位）及当前场上槽位，供后台技能 CD 兜底与初始激活槽同步。
    pub(crate) fn detect_skill_cd_team_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<SkillCdTeamSnapshot, String> {
        let bgr = frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let matcher = self.ensure_combat_matcher()?.clone();
        let scale = asset_scale(bgr.cols(), bgr.rows());
        let multiplayer = matcher.detect_multiplayer(&bgr).map_err(|e| e.to_string())?;
        let layout = matcher
            .discover_layout_or_fixed(&bgr, multiplayer.status, scale)
            .map_err(|e| e.to_string())?;

        let slot_count = layout.avatar_rois.len().min(4);
        let mut names: [String; 4] = Default::default();
        if slot_count > 0 {
            let load_e = self.combat_load_e.unwrap_or(false);
            let _ = self.ensure_combat_classifier(load_e)?;
            let table = bgi_task::fight::avatar::CombatAvatarTable::global();

            for (idx, (&avatar_roi, &ocr_roi)) in layout
                .avatar_rois
                .iter()
                .zip(&layout.ocr_rois)
                .take(4)
                .enumerate()
            {
                let mut resolved: Option<String> = None;
                if let Ok(view) = opencv::core::Mat::roi(&bgr, avatar_roi)
                    && let Ok(crop) = view.try_clone()
                    && let Some(classifier) = self.combat_classifier.as_mut()
                    && let Ok(classification) = classifier.classify_avatar(&crop)
                    && let Ok((name, _)) =
                        crate::combat_vision::avatar_identity_from_label(&classification)
                {
                    resolved = Some(name);
                }
                if resolved.is_none()
                    && let Ok(ocr) = self.ocr_script_mat(&bgr, Some(ocr_roi))
                {
                    let chinese = crate::fight_host::extract_chinese(&ocr.text);
                    if let Some(name) = table
                        .standardize_name(&chinese)
                        .filter(|n| table.is_known_avatar_name(n) && *n != "未知角色")
                    {
                        resolved = Some(name.to_string());
                    }
                }
                if let Some(name) = resolved {
                    names[idx] = name;
                }
            }
        }

        let active_slot = to_gray(&bgr).ok().and_then(|gray| {
            let mut active_ctx = AvatarActiveCheckContext::default();
            matcher
                .detect_active_avatar(&gray, &layout.index_rects, scale, &mut active_ctx)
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

    fn ensure_ui_matcher(&mut self) -> Result<&UiTemplateMatcher, String> {
        if self.ui_matcher.is_none() {
            let external = (|| {
                UiTemplateMatcher::from_assets(
                    self.assets
                        .template("ui.map_underground_switch")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.map_underground_to_ground")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.key_space")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.key_x")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.ui_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => UiTemplateMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.ui_matcher.as_ref().unwrap())
    }

    fn ensure_ui_screens(&mut self) -> Result<&UiScreenMatcher, String> {
        if self.ui_screens.is_none() {
            let external = (|| {
                UiScreenMatcher::from_assets(
                    self.assets
                        .template("ui.paimon_menu")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.inventory")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.in_domain")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.cook_icon")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.white_confirm")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.white_recover")
                        .map_err(|e| e.to_string())?,
                    self.assets.template("ui.talk").map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.recovery")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.resurrection")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.ui_screens = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => UiScreenMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.ui_screens.as_ref().unwrap())
    }

    fn ensure_reward_matcher(&mut self) -> Result<&RewardTemplateMatcher, String> {
        if self.reward_matcher.is_none() {
            let external = (|| {
                RewardTemplateMatcher::from_assets(
                    self.assets
                        .template("ui.claim_text")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.claim_gift")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.click_blank_continue")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.reward_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => RewardTemplateMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.reward_matcher.as_ref().unwrap())
    }

    fn ensure_chest_matcher(&mut self) -> Result<&ChestMatcher, String> {
        if self.chest_matcher.is_none() {
            let external = (|| {
                ChestMatcher::from_assets(
                    self.assets
                        .template("ui.chest")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.chest_f_icon")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.chest_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => ChestMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.chest_matcher.as_ref().unwrap())
    }

    fn ensure_auto_pick_matcher(&mut self) -> Result<&AutoPickPromptMatcher, String> {
        if self.auto_pick_matcher.is_none() {
            let external = (|| {
                AutoPickPromptMatcher::from_assets(
                    self.assets
                        .template("ui.auto_pick.pick")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_pick.l")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_pick.settings")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_pick.chat")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.auto_pick_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => AutoPickPromptMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.auto_pick_matcher.as_ref().unwrap())
    }

    fn ensure_fishing_matcher(&mut self) -> Result<&FishingMatcher, String> {
        if self.fishing_matcher.is_none() {
            let external = (|| {
                FishingMatcher::from_assets(
                    self.assets
                        .template("ui.fishing.exit_fishing")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.fishing.wait_bite")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.fishing.lift_rod")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.fishing_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => FishingMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.fishing_matcher.as_ref().unwrap())
    }

    fn ensure_expedition_matcher(&mut self) -> Result<&ExpeditionMatcher, String> {
        if self.expedition_matcher.is_none() {
            self.expedition_matcher = Some(ExpeditionMatcher::new().map_err(|e| e.to_string())?);
        }
        Ok(self.expedition_matcher.as_ref().unwrap())
    }

    fn ensure_auto_wood_matcher(&mut self) -> Result<&mut AutoWoodMatcher, String> {
        if self.auto_wood_matcher.is_none() {
            let external = (|| {
                AutoWoodMatcher::from_assets(
                    self.assets
                        .template("ui.auto_wood.gadget")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_wood.menu")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_wood.confirm")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.auto_wood.enter_game")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.auto_wood_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => AutoWoodMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.auto_wood_matcher.as_mut().unwrap())
    }

    fn ensure_artifact_salvage_matcher(&mut self) -> Result<&mut ArtifactSalvageMatcher, String> {
        if self.artifact_salvage_matcher.is_none() {
            let external = (|| {
                ArtifactSalvageMatcher::from_assets(
                    self.assets
                        .template("ui.artifact_salvage.inventory")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.artifact_salvage.confirm")
                        .map_err(|e| e.to_string())?,
                    self.assets
                        .template("ui.artifact_salvage.black_confirm")
                        .map_err(|e| e.to_string())?,
                )
                .map_err(|e| e.to_string())
            })();
            self.artifact_salvage_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => ArtifactSalvageMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(self.artifact_salvage_matcher.as_mut().unwrap())
    }

    fn ensure_item_icon_recognizer(&mut self) -> Result<&mut ItemIconRecognizer, String> {
        if self.item_icon_recognizer.is_none() {
            let model_dir = self.assets_root().join("Model").join("ItemV2");
            let started = Instant::now();
            let recognizer = ItemIconRecognizer::from_paths(
                model_dir.join("item.onnx"),
                model_dir.join("item.csv"),
                None,
            )
            .map_err(|error| format!("加载 ItemV2 圣遗物图标模型失败: {error}"))?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[圣遗物图标] ItemV2 已加载 (model={}, {:.0}ms)",
                    recognizer.paths().model_path.display(),
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
            self.item_icon_recognizer = Some(recognizer);
        }
        Ok(self.item_icon_recognizer.as_mut().unwrap())
    }

    fn ensure_mining_detector(&mut self) -> Result<&mut MiningDetector, String> {
        if self.mining_detector.is_none() {
            let model_path = self
                .assets
                .model("mine")
                .map_err(|error| format!("采矿模型资源不可用: {error}"))?;
            let started = Instant::now();
            let detector = MiningDetector::from_paths(&model_path, None)
                .map_err(|error| format!("加载采矿模型失败: {error}"))?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[自动采矿] bgi_mine 已加载 (model={}, {:.0}ms)",
                    detector.model_path().display(),
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
            self.mining_detector = Some(detector);
        }
        Ok(self.mining_detector.as_mut().unwrap())
    }

    fn ensure_weapon_name_catalog(&mut self) -> Result<&mut WeaponNameCatalog, String> {
        if self.weapon_name_catalog.is_none() {
            let path = self
                .assets_root()
                .join("Model")
                .join("ItemV2")
                .join("item.csv");
            let catalog = WeaponNameCatalog::from_path(&path)
                .map_err(|error| format!("加载武器名称表 {} 失败: {error}", path.display()))?;
            self.weapon_name_catalog = Some(catalog);
        }
        Ok(self.weapon_name_catalog.as_mut().unwrap())
    }

    pub(crate) fn detect_weapon_step(
        &mut self,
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
        let catalog = self.ensure_weapon_name_catalog()?;
        Ok(weapon_details_from_hits(&name_hits, &level_hits, catalog))
    }

    pub(crate) fn detect_talent_step(
        &mut self,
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
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<Option<CharacterAttributeDetails>, String> {
        let roi = character_attribute_roi(width, height)
            .ok_or_else(|| "角色属性识别仅支持严格 16:9 的抓图分辨率".to_string())?;
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|error| error.to_string())?;
        let gate_image = attribute_tab_ocr_image(&full_bgr).map_err(|error| error.to_string())?;
        let gate_started = Instant::now();
        let gate_result = self
            .ensure_ocr()?
            .recognize_bgr_mat(&gate_image)
            .map_err(|error| error.to_string())?;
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
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<RewardPageObservation, String> {
        if width != 1920 || height != 1080 {
            return Err("奖励结果页识别仅支持 1920×1080 抓图分辨率".into());
        }
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|error| error.to_string())?;
        let (band_x, band_y, band_width, band_height) = REWARD_BAND_ROI_1080P;
        let band = opencv::core::Mat::roi(
            &full_bgr,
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
            let icon_match = self
                .ensure_item_icon_recognizer()?
                .recognize_item_bgr_125(&prepared.icon)
                .map_err(|error| format!("奖励卡片 {} 的 ItemV2 识别失败: {error}", index + 1))?;
            let identity = icon_match.map(|matched| RewardIdentity {
                name: matched.name,
                quality_level: (matched.quality_level > 0).then_some(matched.quality_level),
            });
            let count = if let Some(count_image) = &prepared.count {
                let result = self
                    .ensure_ocr()?
                    .recognize_cropped_bgr_mat(&count_image.normalized)
                    .map_err(|error| format!("奖励卡片 {} 的数量 OCR 失败: {error}", index + 1))?;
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
    }

    pub(crate) fn detect_artifact_salvage_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<ArtifactSalvageStep, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let observation = self
            .ensure_artifact_salvage_matcher()?
            .detect(&full_bgr)
            .map_err(|e| e.to_string())?;
        let mut icon_matches = vec![None; MAX_SALVAGE_CELLS_PER_PAGE];
        if observation.salvage_page_visible()
            && let Some(grid) = observation.grid
            && grid.cells.iter().any(|cell| cell.present)
        {
            let recognizer = self.ensure_item_icon_recognizer()?;
            for cell in grid.cells {
                if !cell.present {
                    continue;
                }
                let icon = resize_card_for_icon(&full_bgr, cell.rect).map_err(|e| e.to_string())?;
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
    }

    pub(crate) fn detect_auto_wood_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(AutoWoodObservation, bool), String> {
        let started = Instant::now();
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let wood = self
            .ensure_auto_wood_matcher()?
            .probe(&full_bgr)
            .map_err(|e| e.to_string())?;
        let screens = self
            .ensure_ui_screens()?
            .probe(&full_bgr)
            .map_err(|e| e.to_string())?;
        let gameplay = screens.is_gameplay();
        self.report_auto_wood(&wood, &screens, gameplay, width, height, started.elapsed());
        Ok((wood.observation(width, height), gameplay))
    }

    /// Emits the full auto-wood detection result so a failed "必须处于游戏画面"
    /// check can be traced to a specific template and score.
    fn report_auto_wood(
        &mut self,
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
        let changed = self
            .auto_wood_report
            .as_ref()
            .is_some_and(|report| report.key != key);
        let due = self
            .auto_wood_report
            .as_ref()
            .is_none_or(|report| report.at.elapsed() >= AUTO_WOOD_REPORT_INTERVAL);
        if !changed && !due {
            return;
        }
        self.auto_wood_report = Some(AutoWoodReport {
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
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<FishingObservation, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let (_, _, ocr) = self
            .ensure_ocr()?
            .recognize_frame_roi(
                bytes,
                width,
                height,
                is_bgr24,
                fishing_bite_roi(width, height),
            )
            .map_err(|e| e.to_string())?;
        let bite_text = (!ocr.text.trim().is_empty()).then_some(ocr.text.as_str());
        self.ensure_fishing_matcher()?
            .detect(&full_bgr, bite_text)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn detect_expedition_observation(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<ExpeditionObservation, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        self.ensure_expedition_matcher()?
            .observe(&full_bgr)
            .map_err(|e| e.to_string())
    }

    pub(crate) fn detect_expedition_step(
        &mut self,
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
        &mut self,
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
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prefer_right: bool,
    ) -> Result<MiningObservation, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|error| error.to_string())?;
        let detections = self
            .ensure_mining_detector()?
            .detect_bgr(&full_bgr)
            .map_err(|error| error.to_string())?;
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

    pub(crate) fn auto_pick_matcher_cache(
        &self,
    ) -> std::sync::Arc<std::sync::Mutex<Option<AutoPickPromptMatcher>>> {
        self.auto_pick_shared.clone()
    }

    pub(crate) fn clone_auto_pick_matcher(&mut self) -> Result<AutoPickPromptMatcher, String> {
        Ok(self.ensure_auto_pick_matcher()?.clone())
    }

    pub(crate) fn detect_auto_pick_prompt(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<AutoPickObservation, String> {
        self.ensure_auto_pick_matcher()?
            .observe_frame(bytes, width, height, is_bgr24)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn detect_auto_pick_step(
        &mut self,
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
        &mut self,
        bgr_crop: &opencv::core::Mat,
        center_x: i32,
        center_y: i32,
    ) -> Result<Vec<OcrHit>, String> {
        let started = Instant::now();
        let res = self.ocr_rec_only_mat(bgr_crop)?;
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
    pub(crate) fn ocr_rec_only_mat(
        &mut self,
        mat: &opencv::core::Mat,
    ) -> Result<OcrResult, String> {
        self.ensure_ocr()?
            .recognize_cropped_bgr_mat(mat)
            .map_err(|e| e.to_string())
    }

    /// 派蒙图标可见（`Bv.IsInMainUi` 主判定）。
    pub(crate) fn detect_paimon_visible_step(
        &mut self,
        frame: &opencv::core::Mat,
    ) -> Result<bool, String> {
        let screens = self
            .ensure_ui_screens()?
            .detect(frame)
            .map_err(|e| e.to_string())?;
        Ok(screens.paimon_menu)
    }

    /// 复苏界面图标可见（`Bv.IsInRevivePrompt`）。
    pub(crate) fn detect_resurrection_visible_step(
        &mut self,
        frame: &opencv::core::Mat,
    ) -> Result<bool, String> {
        let (_, _, resurrection) = self
            .ensure_ui_screens()?
            .detect_auto_eat(frame)
            .map_err(|e| e.to_string())?;
        Ok(resurrection)
    }

    /// 通用模板探测：灰度 matchTemplate，命中返回中心点与分数。
    /// `template_id` 来自 assets/index.json 的 `ui.*` 键。
    pub(crate) fn find_template_step(
        &mut self,
        frame: &opencv::core::Mat,
        template_id: &str,
        threshold: f64,
    ) -> Result<Option<(i32, i32, f64)>, String> {
        let path = self
            .assets
            .template(template_id)
            .map_err(|e| e.to_string())?;
        let template = opencv::imgcodecs::imread(
            &*path.to_string_lossy(),
            opencv::imgcodecs::IMREAD_GRAYSCALE,
        )
        .map_err(|e| format!("读取模板 {template_id} 失败: {e}"))?;
        if template.empty() {
            return Err(format!("模板 {template_id} 为空"));
        }
        let mut grey = opencv::core::Mat::default();
        opencv::imgproc::cvt_color(
            frame,
            &mut grey,
            opencv::imgproc::COLOR_BGR2GRAY,
            0,
            opencv::core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .map_err(|e| e.to_string())?;
        let mut result = opencv::core::Mat::default();
        opencv::imgproc::match_template(
            &grey,
            &template,
            &mut result,
            opencv::imgproc::TM_CCOEFF_NORMED,
            &opencv::core::no_array(),
        )
        .map_err(|e| e.to_string())?;
        let mut min_val = 0.0;
        let mut max_val = 0.0;
        let mut min_loc = opencv::core::Point::default();
        let mut max_loc = opencv::core::Point::default();
        opencv::core::min_max_loc(
            &result,
            Some(&mut min_val),
            Some(&mut max_val),
            Some(&mut min_loc),
            Some(&mut max_loc),
            &opencv::core::no_array(),
        )
        .map_err(|e| e.to_string())?;
        if max_val < threshold {
            return Ok(None);
        }
        let x = max_loc.x + template.cols() / 2;
        let y = max_loc.y + template.rows() / 2;
        Ok(Some((x, y, max_val)))
    }

    pub(crate) fn detect_chest_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(ChestObservation, bool), String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let chest = self
            .ensure_chest_matcher()?
            .detect(&full_bgr)
            .map_err(|e| e.to_string())?;
        let gameplay = self
            .ensure_ui_screens()?
            .detect(&full_bgr)
            .map_err(|e| e.to_string())?
            .is_gameplay();
        Ok((chest, gameplay))
    }

    pub(crate) fn detect_rewards_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<(Vec<bgi_task::RewardCandidate>, bool), String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        self.ensure_reward_matcher()?
            .detect(&full_bgr)
            .map_err(|e| e.to_string())
    }

    fn assets_root(&self) -> &std::path::Path {
        self.assets.root()
    }

    /// Teyvat map directory. Prefer explicit override, then NuGet `BetterGI.Assets.Map 1.0.28`,
    /// then `AssetCatalog`, then `assets_root/Map/Teyvat`.
    fn teyvat_map_dir(&self) -> PathBuf {
        teyvat_map_dir_override()
            .or_else(nuget_teyvat_map_dir)
            .or_else(|| self.assets.map("Teyvat").ok())
            .unwrap_or_else(|| self.assets_root().join("Map").join("Teyvat"))
    }

    pub(crate) fn detect_bigmap_layer_buttons_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<BigMapLayerButtons, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let btns = self
            .ensure_ui_matcher()?
            .detect_bigmap_layer_buttons(&full_bgr)
            .map_err(|e| e.to_string())?;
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
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let status = self
            .ensure_ui_matcher()?
            .detect_motion_status(&full_bgr)
            .map_err(|e| e.to_string())?;
        Ok(map_motion_status(status))
    }

    pub(crate) fn classify_ui_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> UiCategory {
        let full_bgr = match frame_to_bgr_mat(bytes, width, height, is_bgr24) {
            Ok(frame) => frame,
            Err(_) => return UiCategory::Unknown,
        };
        if let Ok(screens) = self
            .ensure_ui_screens()
            .and_then(|matcher| matcher.detect(&full_bgr).map_err(|e| e.to_string()))
        {
            let category = classify_screens(&screens);
            if category != UiCategory::Unknown {
                return category;
            }
        }
        // 未加载小地图引擎时（独立截图器 / 纯实时触发）不再因 UI 分类去加载 288 层地图模板，
        // 避免空闲态每 250ms 触发重匹配卡顿并常驻 ~500MB 地图缓存。
        if self.minimap.is_none() && (!self.uses_sift_minimap() || self.minimap_sift.is_none()) {
            return UiCategory::Unknown;
        }
        let previous = self.last_minimap_pos;
        let result = self.locate_minimap_step(bytes, width, height, is_bgr24, None);
        self.last_minimap_pos = previous;
        match result {
            Ok(Some(_)) => UiCategory::Gameplay,
            Ok(None) => UiCategory::Loading,
            Err(_) => UiCategory::Unknown,
        }
    }

    pub(crate) fn detect_auto_eat_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> bgi_task::AutoEatObservation {
        let detected = frame_to_bgr_mat(bytes, width, height, is_bgr24)
            .ok()
            .and_then(|frame| self.ensure_ui_screens().ok()?.detect_auto_eat(&frame).ok());
        match detected {
            Some((low_hp, recovery_icon, resurrection_icon)) => bgi_task::AutoEatObservation {
                low_hp,
                recovery_icon,
                resurrection_icon,
            },
            None => bgi_task::AutoEatObservation::default(),
        }
    }

    fn ensure_auto_skip_matcher(&mut self) -> Result<&AutoSkipTemplateMatcher, String> {
        if self.auto_skip_matcher.is_none() {
            self.auto_skip_matcher = Some(
                AutoSkipTemplateMatcher::new().map_err(|e| format!("加载自动剧情模板失败: {e}"))?,
            );
        }
        Ok(self.auto_skip_matcher.as_ref().unwrap())
    }

    fn ensure_quick_teleport_matcher(&mut self) -> Result<&QuickTeleportMatcher, String> {
        if self.quick_teleport_matcher.is_none() {
            self.quick_teleport_matcher = Some(
                QuickTeleportMatcher::new().map_err(|e| format!("加载快速传送模板失败: {e}"))?,
            );
        }
        Ok(self.quick_teleport_matcher.as_ref().unwrap())
    }

    /// 识别自动剧情对话选项点击坐标：同时返回 OCR 识别到的选项文本，供日志和界面调试展示。
    pub(crate) fn detect_auto_skip_option_target(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        option_mode: bgi_control::AutoSkipOptionMode,
        custom_keywords: &[String],
    ) -> Option<(i32, i32, String, Vec<String>)> {
        let frame = frame_to_bgr_mat(bytes, width, height, is_bgr24).ok()?;
        let (excl, rows) = {
            let matcher = self.ensure_auto_skip_matcher().ok()?;
            let excl = matcher.detect_exclamation(&frame).ok().flatten();
            let rows = if excl.is_none() {
                matcher.detect_option_rows(&frame).ok()?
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
        let mut row_texts: Vec<String> = Vec::with_capacity(rows.len());
        for row in rows.iter().take(5) {
            let roi = opencv::core::Rect::new(row.ocr_x, row.ocr_y, row.ocr_w, row.ocr_h);
            let text = opencv::core::Mat::roi(&frame, roi)
                .ok()
                .and_then(|sub| sub.try_clone().ok())
                .and_then(|sub_owned| self.ocr_rec_only_mat(&sub_owned).ok())
                .map(|ocr_res| ocr_res.text.trim().to_string())
                .unwrap_or_default();
            row_texts.push(text);
        }
        let non_empty_texts: Vec<String> = row_texts
            .iter()
            .filter(|t| !t.is_empty())
            .cloned()
            .collect();

        if !custom_keywords.is_empty() {
            for (idx, row) in rows.iter().enumerate() {
                if let Some(text) = row_texts.get(idx)
                    && let Some(matched) = custom_keywords
                        .iter()
                        .find(|kw| text.contains(kw.as_str()))
                {
                    return Some((
                        row.click_x,
                        row.click_y,
                        format!("自定义「{matched}」"),
                        non_empty_texts,
                    ));
                }
            }
        }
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

    pub(crate) fn detect_auto_skip_black_screen(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Option<(i32, i32)> {
        let frame = frame_to_bgr_mat(bytes, width, height, is_bgr24).ok()?;
        self.ensure_auto_skip_matcher()
            .ok()?
            .black_screen_click_target(&frame)
            .ok()?
    }

    pub(crate) fn detect_quick_teleport_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<QuickTeleportProbe, String> {
        let frame = frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let mut probe = self
            .ensure_quick_teleport_matcher()?
            .detect(&frame)
            .map_err(|e| e.to_string())?;
        if probe.in_big_map && probe.teleport_button.is_none() && probe.has_map_close {
            let cw = frame.cols();
            let ch = frame.rows();
            let scale = (cw as f64 / 1920.0).min(ch as f64 / 1080.0);
            let roi_x = (1440.0 * scale).round().max(0.0) as i32;
            let roi_y = (ch as f64 - 120.0 * scale).round().max(0.0) as i32;
            let roi_w = (cw - roi_x - (20.0 * scale).round() as i32).max(1);
            let roi_h = (ch - roi_y - (10.0 * scale).round() as i32).max(1);
            let roi = opencv::core::Rect::new(roi_x, roi_y, roi_w, roi_h);
            if let Ok(ocr) = self.ocr_script_mat(&frame, Some(roi))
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

    pub(crate) fn reset_cooking_ui_cache(&mut self) {
        self.cooking_ui_checked = None;
        self.cooking_page = false;
        self.cooking_confirm = None;
        self.cooking_recover = None;
    }

    pub(crate) fn detect_cooking_ui_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
    ) -> Result<CookingUiState, String> {
        if self
            .cooking_ui_checked
            .is_some_and(|checked| checked.elapsed() < Duration::from_millis(400))
        {
            return Ok(CookingUiState {
                page_visible: self.cooking_page,
                white_confirm: self.cooking_confirm,
                recover_visible: self.cooking_recover.is_some(),
            });
        }
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let matcher = self.ensure_ui_screens()?;
        let screens = matcher.detect(&full_bgr).map_err(|e| e.to_string())?;
        let (confirm, recover) = if screens.cooking_page {
            (
                matcher
                    .find_white_confirm(&full_bgr)
                    .map_err(|e| e.to_string())?,
                matcher
                    .find_white_recover(&full_bgr)
                    .map_err(|e| e.to_string())?,
            )
        } else {
            (None, None)
        };
        self.cooking_page = screens.cooking_page;
        self.cooking_confirm = confirm;
        self.cooking_recover = recover;
        self.cooking_ui_checked = Some(Instant::now());
        Ok(CookingUiState {
            page_visible: self.cooking_page,
            white_confirm: self.cooking_confirm,
            recover_visible: self.cooking_recover.is_some(),
        })
    }

    pub(crate) fn locate_minimap_step(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        prev_override: Option<(f32, f32)>,
    ) -> Result<Option<MinimapObservation>, String> {
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let minimap_bgr = extract_minimap_bgr(&full_bgr).map_err(|e| e.to_string())?;
        let hint = prev_override.or(self.last_minimap_pos);
        let mut located = if self.uses_sift_minimap() {
            self.ensure_minimap_sift()?
                .locate(&minimap_bgr, hint)
                .map_err(|e| e.to_string())?
        } else {
            self.ensure_minimap()?
                .locate(&minimap_bgr, hint, 2)
                .map_err(|e| e.to_string())?
        };
        if located.is_none() && hint.is_some() && prev_override.is_some() {
            self.log_pub.emit(
                LogLevel::Debug,
                "CV",
                format!("[小地图] 局部提示 {hint:?} 未命中，回退全图匹配"),
            );
            located = if self.uses_sift_minimap() {
                self.ensure_minimap_sift()?
                    .locate(&minimap_bgr, None)
                    .map_err(|e| e.to_string())?
            } else {
                self.ensure_minimap()?
                    .locate(&minimap_bgr, None, 2)
                    .map_err(|e| e.to_string())?
            };
        }
        if let Some(m) = located {
            let motion = self
                .ensure_ui_matcher()?
                .detect_motion_status(&full_bgr)
                .map(map_motion_status)
                .unwrap_or(MotionStatus::Normal);
            self.last_minimap_pos = Some((m.game_x, m.game_y));
            Ok(Some(MinimapObservation {
                game_x: m.game_x,
                game_y: m.game_y,
                confidence: m.confidence,
                camera_angle: m.camera_angle,
                camera_confidence: m.camera_confidence,
                motion,
            }))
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
        let started = Instant::now();
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let res = self.ensure_sift()?.locate_big_map_rect(&full_bgr);
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
        match res {
            Ok(m) => {
                let span_x = m.game_tl_x - m.game_br_x;
                let span_y = m.game_tl_y - m.game_br_y;
                if m.inliers < 12 {
                    self.record_failed_capture(
                        "bigmap_low_inliers",
                        &format!(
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
                        ),
                        bytes,
                        width,
                        height,
                        is_bgr24,
                        true,
                    );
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
                self.record_failed_capture(
                    "bigmap_sift_fail",
                    &format!("[大地图 SIFT 匹配失败] ({elapsed_ms:.1}ms) {err}"),
                    bytes,
                    width,
                    height,
                    is_bgr24,
                    true,
                );
                Ok(None)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    /// JS `ImageRegion.find/findMulti` 的通用 OCR 入口。
    /// 返回坐标统一平移到输入 Mat 坐标系，避免把 ROI 内坐标误当屏幕坐标。
    pub(crate) fn ocr_script_mat(
        &mut self,
        source: &opencv::core::Mat,
        roi: Option<opencv::core::Rect>,
    ) -> Result<OcrResult, String> {
        let width = source.cols();
        let height = source.rows();
        if width <= 0 || height <= 0 {
            return Err("OCR 输入图像为空".into());
        }
        let full = opencv::core::Rect::new(0, 0, width, height);
        let requested = roi.unwrap_or(full);
        let x0 = requested.x.clamp(0, width - 1);
        let y0 = requested.y.clamp(0, height - 1);
        let x1 = (requested.x + requested.width).clamp(x0 + 1, width);
        let y1 = (requested.y + requested.height).clamp(y0 + 1, height);
        if requested.width <= 0 || requested.height <= 0 {
            return Err(format!("OCR 区域无效: {requested:?}"));
        }
        let rect = opencv::core::Rect::new(x0, y0, x1 - x0, y1 - y0);
        let view = opencv::core::Mat::roi(source, rect).map_err(|e| e.to_string())?;
        let contiguous = view.try_clone().map_err(|e| e.to_string())?;
        let mut result = self
            .ensure_ocr()?
            .recognize_bgr_mat(&contiguous)
            .map_err(|e| e.to_string())?;
        for region in &mut result.regions {
            region.x += x0 as f32;
            region.y += y0 as f32;
        }
        Ok(result)
    }

    pub(crate) fn ocr_roi_step(
        &mut self,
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
        &mut self,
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
        let (ox, oy, res) = self
            .ensure_ocr()?
            .recognize_frame_roi(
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
            .map_err(|e| e.to_string())?;
        let elapsed_ms = started.elapsed().as_secs_f32() * 1000.0;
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
        Ok(hits)
    }

    pub(crate) fn set_assets_dir(&mut self, dir: PathBuf) {
        self.assets = AssetCatalog::load(&dir, "zh-CN")
            .or_else(|_| AssetCatalog::embedded_fallback(&dir))
            .unwrap_or_else(|_| {
                AssetCatalog::embedded_fallback(".").expect("working directory exists")
            });
        self.sift = None;
        self.minimap = None;
        self.minimap_sift = None;
        self.ui_matcher = None;
        self.chest_matcher = None;
        self.auto_pick_matcher = None;
        *self.auto_pick_shared.lock().unwrap() = None;
        self.fishing_matcher = None;
        self.expedition_matcher = None;
        self.auto_wood_matcher = None;
        self.artifact_salvage_matcher = None;
        self.item_icon_recognizer = None;
        self.mining_detector = None;
        self.weapon_name_catalog = None;
        self.combat_classifier = None;
        self.combat_load_e = None;
        self.combat_classifier_last_used = None;
        self.ocr = None;
        self.last_minimap_pos = None;
    }

    pub(crate) fn unload_idle(&mut self) -> Vec<&'static str> {
        let mut unloaded = Vec::new();
        if let Some(mm) = self.minimap.as_mut()
            && mm.unload_if_idle()
        {
            unloaded.push("TeyvatMiniMap");
        }
        if let Some(mm_sift) = self.minimap_sift.as_mut()
            && mm_sift.unload_if_idle()
        {
            unloaded.push("TeyvatMiniMapSift");
        }
        if let Some(ocr) = self.ocr.as_mut() {
            let was_loaded = ocr.is_loaded();
            ocr.unload_if_idle();
            if was_loaded && !ocr.is_loaded() {
                unloaded.push("PaddleOCR");
            }
        }
        if self.combat_classifier.is_some()
            && self
                .combat_classifier_last_used
                .is_none_or(|used| used.elapsed() >= Duration::from_secs(60))
        {
            self.combat_classifier = None;
            self.combat_load_e = None;
            self.combat_classifier_last_used = None;
            unloaded.push("CombatClassifier");
        }
        unloaded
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
        let full_bgr =
            frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let res = self.ensure_sift()?.locate_big_map_rect(&full_bgr);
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

    pub(crate) fn probe_ocr(
        &mut self,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        seq: u64,
    ) -> Result<CvDebugResult, String> {
        let started = Instant::now();
        let bgr = frame_to_bgr_mat(bytes, width, height, is_bgr24).map_err(|e| e.to_string())?;
        let res = self
            .ensure_ocr()?
            .recognize_bgr_mat(&bgr)
            .map_err(|e| e.to_string())?;

        Ok(CvDebugResult {
            updated_seq: seq,
            source_label: format!("PaddleOCR ({} 区域)", res.regions.len()),
            game_x: None,
            game_y: None,
            match_confidence: None,
            floor: None,
            camera_angle: None,
            camera_confidence: None,
            character_angle: None,
            ocr_text: Some(res.text),
            elapsed_ms: Some(started.elapsed().as_secs_f32() * 1000.0),
        })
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

fn weapon_roi_to_normalized(roi: WeaponPixelRoi, width: u32, height: u32) -> NormalizedRoi {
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

fn weapon_details_from_hits(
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

fn talent_roi_to_normalized(roi: TalentPixelRoi, width: u32, height: u32) -> NormalizedRoi {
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

fn join_ocr_hits(hits: &[OcrHit]) -> String {
    hits.iter()
        .map(|hit| hit.text.as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn talent_details_from_hits(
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

fn character_attribute_roi_to_normalized(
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
fn ocr_hit_summary(hits: &[OcrHit]) -> String {
    if hits.is_empty() {
        return "-".to_string();
    }
    hits.iter()
        .map(|hit| format!("{:?}@{:.2}", hit.text, hit.confidence))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Explains why the level region did or did not produce a level pair.
fn character_attribute_diagnosis(hits: &[OcrHit]) -> String {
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

fn attribute_page_from_hits(hits: &[OcrHit]) -> bool {
    hits.iter().any(|hit| {
        hit.text.contains("属性")
            && hit.confidence.is_finite()
            && hit.confidence >= CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
    })
}

fn character_attribute_details_from_hits(hits: &[OcrHit]) -> Option<CharacterAttributeDetails> {
    if hits.is_empty()
        || hits.iter().any(|hit| {
            !hit.confidence.is_finite() || hit.confidence < CHARACTER_ATTRIBUTE_MIN_OCR_CONFIDENCE
        })
    {
        return None;
    }
    parse_character_level_pair(&join_ocr_hits(hits))
}

fn reward_count_from_ocr(result: &OcrResult, prepared: &RewardCountPreparation) -> Option<u32> {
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

fn fishing_bite_roi(width: u32, height: u32) -> NormalizedRoi {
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

fn classify_screens(screens: &bgi_cv::ui_templates::UiScreens) -> UiCategory {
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

fn map_motion_status(s: CvMotionStatus) -> MotionStatus {
    match s {
        CvMotionStatus::Normal => MotionStatus::Normal,
        CvMotionStatus::Fly => MotionStatus::Fly,
        CvMotionStatus::Climb => MotionStatus::Climb,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::{UiSnapshot, create_control_bus};
    use bgi_cv::ui_templates::UiScreens;

    #[test]
    fn reward_count_ocr_rejects_low_confidence_and_preserves_structural_corrections() {
        let preparation = |width: i32, components: usize| RewardCountPreparation {
            normalized: opencv::core::Mat::default(),
            component_count: components,
            foreground_bounds: Some(bgi_task::RewardCardRect {
                x: 0,
                y: 0,
                width,
                height: 20,
            }),
        };
        let ocr = |text: &str, confidence: f32| OcrResult {
            text: text.into(),
            regions: vec![bgi_infer::OcrRegion {
                text: text.into(),
                score: confidence,
                x: 0.0,
                y: 0.0,
                width: 20.0,
                height: 20.0,
            }],
        };
        assert_eq!(
            reward_count_from_ocr(&ocr("１２", 0.9), &preparation(20, 2)),
            Some(12)
        );
        assert_eq!(
            reward_count_from_ocr(&ocr("12", 0.89), &preparation(20, 2)),
            None
        );
        assert_eq!(
            reward_count_from_ocr(&ocr("x1", 0.99), &preparation(8, 1)),
            Some(1)
        );
        assert_eq!(
            reward_count_from_ocr(&ocr("1", 0.99), &preparation(14, 1)),
            Some(7)
        );
        assert_eq!(
            reward_count_from_ocr(&ocr("1个", 0.99), &preparation(20, 2)),
            None
        );
        assert_eq!(
            reward_count_from_ocr(&ocr("", 0.99), &preparation(20, 2)),
            None
        );
    }

    #[test]
    fn weapon_name_catalog_resets_with_assets() {
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        let mut services = CvOcrServices::new(
            PathBuf::from("."),
            core.log_publisher(),
            bgi_cv::teyvat_minimap::FineGrayMode::Resident,
        );
        services.weapon_name_catalog = Some(
            WeaponNameCatalog::from_csv("item_name,item_class_id\n西风剑,weapon:sword\n").unwrap(),
        );
        services.set_assets_dir(PathBuf::from("."));
        assert!(services.weapon_name_catalog.is_none());
    }

    #[test]
    fn fishing_matcher_is_lazy_builtin_and_resets_with_assets() {
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        let mut services = CvOcrServices::new(
            PathBuf::from("."),
            core.log_publisher(),
            bgi_cv::teyvat_minimap::FineGrayMode::Resident,
        );
        assert!(services.fishing_matcher.is_none());

        services.ensure_fishing_matcher().unwrap();
        assert!(services.fishing_matcher.is_some());

        services.set_assets_dir(PathBuf::from("."));
        assert!(services.fishing_matcher.is_none());
    }

    #[test]
    fn expedition_matcher_is_lazy_builtin_and_never_invents_completion() {
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        let mut services = CvOcrServices::new(
            PathBuf::from("."),
            core.log_publisher(),
            bgi_cv::teyvat_minimap::FineGrayMode::Resident,
        );
        assert!(services.expedition_matcher.is_none());

        let blank = vec![0_u8; 1920 * 1080 * 3].into_boxed_slice();
        assert!(
            services
                .detect_expedition_step(&blank, 1920, 1080, true)
                .unwrap()
                .is_none()
        );
        services.set_assets_dir(PathBuf::from("."));
        assert!(services.expedition_matcher.is_none());
    }

    #[test]
    fn weapon_ocr_requires_complete_confident_and_unambiguous_fields() {
        let catalog =
            WeaponNameCatalog::from_csv("item_name,item_class_id\n西风剑,weapon:sword\n").unwrap();
        let hit = |text: &str, confidence: f32| OcrHit {
            text: text.into(),
            center_x: 0,
            center_y: 0,
            confidence,
        };
        let name = [hit("西风剑", 0.9)];
        let level = [hit("Lv.20", 0.95), hit("90", 0.99)];
        let details = weapon_details_from_hits(&name, &level, &catalog).unwrap();
        assert_eq!(details.name, "西风剑");
        assert_eq!((details.level, details.level_limit), (20, 90));
        assert_eq!(
            weapon_details_from_hits(&[hit("西风创", 0.99)], &level, &catalog)
                .unwrap()
                .name,
            "西风剑"
        );

        for invalid_name in [
            vec![],
            vec![hit("西风剑", 0.89)],
            vec![hit("西风剑", f32::NAN)],
            vec![hit("赤凰剑", 0.99)],
            vec![hit("完全不相关的名字", 0.99)],
        ] {
            assert!(weapon_details_from_hits(&invalid_name, &level, &catalog).is_none());
        }
        let ambiguous = WeaponNameCatalog::from_csv(
            "item_name,item_class_id\n西风剑,weapon:sword\n西风创,weapon:sword\n",
        )
        .unwrap();
        assert!(weapon_details_from_hits(&[hit("西风锻", 0.99)], &level, &ambiguous).is_none());
        for invalid_level in [
            vec![],
            vec![hit("20", 0.99)],
            vec![hit("90/20", 0.99)],
            vec![hit("20", 0.99), hit("90", 0.89)],
        ] {
            assert!(weapon_details_from_hits(&name, &invalid_level, &catalog).is_none());
        }
    }

    #[test]
    fn weapon_normalized_rois_preserve_scaled_pixel_bounds() {
        for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
            let rois = weapon_rois(width, height).unwrap();
            for pixel in [rois.name, rois.level] {
                let normalized = weapon_roi_to_normalized(pixel, width, height);
                assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
                assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
                assert_eq!(
                    (normalized.x1 * width as f32).ceil() as u32,
                    pixel.x + pixel.width
                );
                assert_eq!(
                    (normalized.y1 * height as f32).ceil() as u32,
                    pixel.y + pixel.height
                );
            }
        }
    }

    #[test]
    fn talent_ocr_requires_page_gate_and_complete_confident_fields() {
        let hit = |text: &str, confidence: f32| OcrHit {
            text: text.into(),
            center_x: 0,
            center_y: 0,
            confidence,
        };
        let page = [hit("天赋介绍", 0.95)];
        let talent_type = [hit("元素战技", 0.99)];
        let level = [hit("Lv.10", 0.99)];
        let details = talent_details_from_hits(&page, &talent_type, &level, &[]).unwrap();
        assert_eq!(details.talent_type, bgi_task::TalentType::Skill);
        assert_eq!(details.level, 10);
        assert!(!details.has_bonus);
        let bonus =
            talent_details_from_hits(&page, &talent_type, &level, &[hit("天赋等级+3", 0.9)])
                .unwrap();
        assert!(bonus.has_bonus);

        for invalid_page in [
            vec![],
            vec![hit("普通攻击", 0.99)],
            vec![hit("天赋介绍", 0.89)],
            vec![hit("天赋介绍", f32::INFINITY)],
        ] {
            assert!(talent_details_from_hits(&invalid_page, &talent_type, &level, &[]).is_none());
        }
        for invalid_type in [
            vec![],
            vec![hit("普通攻击 元素战技", 0.99)],
            vec![hit("元素战技", 0.89)],
        ] {
            assert!(talent_details_from_hits(&page, &invalid_type, &level, &[]).is_none());
        }
        for invalid_level in [
            vec![],
            vec![hit("Lv.", 0.99)],
            vec![hit("0", 0.99)],
            vec![hit("10", 0.89)],
        ] {
            assert!(talent_details_from_hits(&page, &talent_type, &invalid_level, &[]).is_none());
        }
        for invalid_bonus in [
            vec![hit("命之座", 0.99)],
            vec![hit("天赋等级+2", 0.99)],
            vec![hit("天赋等级+3", 0.89)],
            vec![hit("天赋等级+3", f32::NAN)],
        ] {
            assert!(
                talent_details_from_hits(&page, &talent_type, &level, &invalid_bonus).is_none()
            );
        }
    }

    #[test]
    fn talent_normalized_rois_preserve_scaled_pixel_bounds() {
        for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
            let rois = talent_rois(width, height).unwrap();
            for pixel in [rois.page_gate, rois.talent_type, rois.level, rois.bonus] {
                let normalized = talent_roi_to_normalized(pixel, width, height);
                assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
                assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
                assert_eq!(
                    (normalized.x1 * width as f32).ceil() as u32,
                    pixel.x + pixel.width
                );
                assert_eq!(
                    (normalized.y1 * height as f32).ceil() as u32,
                    pixel.y + pixel.height
                );
            }
        }
    }

    #[test]
    fn character_attribute_ocr_accepts_page_gate_and_level_pair() {
        let hit = |text: &str, confidence: f32| OcrHit {
            text: text.into(),
            center_x: 0,
            center_y: 0,
            confidence,
        };
        assert!(attribute_page_from_hits(&[hit("属性", 0.55)]));
        assert!(attribute_page_from_hits(&[
            hit("武器", 0.1),
            hit("属性", 0.99),
        ]));
        for invalid_gate in [
            vec![],
            vec![hit("武器", 0.99)],
            vec![hit("属性", 0.49)],
            vec![hit("属性", f32::NAN)],
        ] {
            assert!(!attribute_page_from_hits(&invalid_gate));
        }

        let details =
            character_attribute_details_from_hits(&[hit("Lv.90", 0.95), hit("90", 0.99)]).unwrap();
        assert_eq!((details.level, details.level_limit), (90, 90));
        // A glyph scoring below the old 0.90 floor must not void the sample.
        let loose =
            character_attribute_details_from_hits(&[hit("90", 0.88), hit("90", 0.91)]).unwrap();
        assert_eq!((loose.level, loose.level_limit), (90, 90));
        // Trailing digits are ignored, as in C# `NumberRegex.Matches[0..2]`.
        let extra = character_attribute_details_from_hits(&[hit("90/90/90", 0.99)]).unwrap();
        assert_eq!((extra.level, extra.level_limit), (90, 90));
        for invalid_level in [
            vec![],
            vec![hit("90", 0.99)],
            vec![hit("90/89", 0.99)],
            vec![hit("90", 0.99), hit("90", 0.49)],
            vec![hit("90/90", f32::INFINITY)],
        ] {
            assert!(character_attribute_details_from_hits(&invalid_level).is_none());
        }
    }

    #[test]
    fn character_attribute_normalized_roi_preserves_scaled_pixel_bounds() {
        for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
            let pixel = character_attribute_roi(width, height).unwrap();
            let normalized = character_attribute_roi_to_normalized(pixel, width, height);
            assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
            assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
            assert_eq!(
                (normalized.x1 * width as f32).ceil() as u32,
                pixel.x + pixel.width
            );
            assert_eq!(
                (normalized.y1 * height as f32).ceil() as u32,
                pixel.y + pixel.height
            );
        }
    }

    #[test]
    fn fishing_ocr_roi_is_exact_top_center_third() {
        for (width, height, expected) in [
            (1_920, 1_080, (640, 0, 1_280, 540)),
            (1_919, 1_079, (639, 0, 1_278, 539)),
            (1_280, 720, (426, 0, 852, 360)),
            (3, 3, (1, 0, 2, 1)),
        ] {
            let roi = fishing_bite_roi(width, height);
            // Match recognize_frame_roi's floor/ceil conversion to pixels.
            let actual = [
                (roi.x0 * width as f32).floor() as u32,
                (roi.y0 * height as f32).floor() as u32,
                (roi.x1 * width as f32).ceil() as u32,
                (roi.y1 * height as f32).ceil() as u32,
            ];
            let expected = [expected.0, expected.1, expected.2, expected.3];
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn screen_classification_uses_specific_ui_precedence() {
        assert_eq!(classify_screens(&UiScreens::default()), UiCategory::Unknown);
        assert_eq!(
            classify_screens(&UiScreens {
                talk: true,
                paimon_menu: true,
                ..Default::default()
            }),
            UiCategory::Talk
        );
        assert_eq!(
            classify_screens(&UiScreens {
                paimon_menu: true,
                ..Default::default()
            }),
            UiCategory::Gameplay
        );
        assert_eq!(
            classify_screens(&UiScreens {
                inventory: true,
                ..Default::default()
            }),
            UiCategory::Inventory
        );
        assert_eq!(
            classify_screens(&UiScreens {
                paimon_menu: true,
                inventory: true,
                ..Default::default()
            }),
            UiCategory::Gameplay
        );
        assert_eq!(
            classify_screens(&UiScreens {
                paimon_menu: true,
                inventory: true,
                in_domain: true,
                ..Default::default()
            }),
            UiCategory::Domain
        );
    }
}
