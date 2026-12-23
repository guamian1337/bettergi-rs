use opencv::prelude::MatTraitConst;

use std::path::PathBuf;
use std::time::{Duration, Instant};

use bgi_control::{CvDebugResult, LogLevel, LogPublisher};
use bgi_cv::artifact_salvage::{
    ArtifactSalvageMatcher, ArtifactSalvageObservation, resize_card_for_icon,
};
use bgi_cv::assets::{AssetCatalog, teyvat_map_dir_override};
use bgi_cv::attribute_page::attribute_tab_ocr_image;
use bgi_cv::auto_pick_templates::{AutoPickObservation, AutoPickPromptMatcher};
use bgi_cv::auto_wood_templates::{AutoWoodMatcher, AutoWoodObservation, AutoWoodProbes};
use bgi_cv::chest_templates::{ChestMatcher, ChestObservation};
use bgi_cv::combat_templates::{
    AvatarActiveCheckContext, CombatTemplateMatcher, asset_scale, to_gray,
};
use bgi_cv::expedition::{ExpeditionMatcher, ExpeditionObservation};
use bgi_cv::fishing_templates::FishingMatcher;
use bgi_cv::matchers::{
    extract_minimap_bgr, frame_to_bgr_mat, with_minimap_bgr_view, with_strided_bgr_view,
};
use bgi_cv::orientation::{MiniMapPreprocessor, compute_character_orientation};
use bgi_cv::quick_triggers::{AutoSkipTemplateMatcher, QuickTeleportMatcher, QuickTeleportProbe};
use bgi_cv::reward_cards::{
    REWARD_BAND_ROI_1080P, RewardCountPreparation, detect_reward_card_rects, prepare_reward_card,
};
use bgi_cv::reward_templates::RewardTemplateMatcher;
use bgi_cv::sift_map::{BigMapSiftMatcher, MiniMapSiftLocalizer, SceneMapKind, SubMapSiftMatcher};
use bgi_cv::teyvat_minimap::{FineGrayMode, LayerLoadScope, TeyvatMiniMapLocalizer};
use bgi_cv::ui_templates::{
    MotionStatus as CvMotionStatus, ScreenProbe, UiScreenMatcher, UiScreenProbes, UiTemplateMatcher,
};
use bgi_infer::combat_classifier::{CombatClassifier, CombatModelKind};
use bgi_infer::paddle_ocr::{NormalizedRoi, PaddleOcrEngine, PaddleOcrPaths};
use bgi_infer::{
    ItemIconMatch, ItemIconRecognizer, MiningDetector, OcrResult,
    WeaponNameCatalog, WorldDetection, WorldDetector,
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


mod combat_pick;
mod map;
pub(crate) use map::{minimap_roi_rect, motion_status_roi_rect};
mod ocr_ui;
mod tasks;
#[cfg(test)]
mod tests;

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
    active_map: SceneMapKind,
    submap_matchers: std::collections::HashMap<SceneMapKind, SubMapSiftMatcher>,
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
    tree_detector: Option<MiningDetector>,
    world_detector: Option<WorldDetector>,
    weapon_name_catalog: Option<WeaponNameCatalog>,
    combat_classifier: Option<CombatClassifier>,
    combat_load_e: Option<bool>,
    combat_matcher: Option<CombatTemplateMatcher>,
    ocr: Option<PaddleOcrEngine>,
    ocr_backend: bgi_infer::paddle_ocr::OcrBackend,
    map_gray_mode: FineGrayMode,
    map_assets_gen: u64,
    last_minimap_pos: Option<(f32, f32)>,
    consecutive_minimap_template_misses: u32,
    cooking_ui_checked: Option<Instant>,
    cooking_page: bool,
    cooking_confirm: Option<(i32, i32)>,
    cooking_recover: Option<(i32, i32)>,
    log_pub: LogPublisher,
    last_failed_save: Option<Instant>,
    auto_wood_report: Option<AutoWoodReport>,
}

impl CvOcrServices {
    pub(crate) fn log_publisher(&self) -> LogPublisher {
        self.log_pub.clone()
    }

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
            active_map: SceneMapKind::Teyvat,
            submap_matchers: std::collections::HashMap::new(),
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
            tree_detector: None,
            world_detector: None,
            weapon_name_catalog: None,
            combat_classifier: None,
            combat_load_e: None,
            combat_matcher: None,
            ocr: None,
            ocr_backend: bgi_infer::paddle_ocr::OcrBackend::Ort,
            map_assets_gen: 0,
            last_minimap_pos: None,
            consecutive_minimap_template_misses: 0,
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

    pub(crate) fn effective_map_gray_mode(&self) -> FineGrayMode {
        // 环境变量 BGI_MAP_GRAY_MODE 优先于 core_config.json 的 map_gray_mode。
        match std::env::var("BGI_MAP_GRAY_MODE") {
            Ok(v) if !v.is_empty() => FineGrayMode::parse(&v),
            _ => self.map_gray_mode,
        }
    }

    pub(crate) fn set_map_gray_mode(&mut self, mode: FineGrayMode) {
        let prev_effective = self.effective_map_gray_mode();
        self.map_gray_mode = mode;
        if prev_effective != self.effective_map_gray_mode() {
            self.minimap = None;
            self.map_assets_gen = self.map_assets_gen.wrapping_add(1);
        }
    }

    /// 返回当前活动地图的预热参数；若对应引擎已常驻则返回 `None`。
    pub(crate) fn map_prewarm_plan(&self) -> Option<(SceneMapKind, bool, PathBuf, FineGrayMode, u64)> {
        let kind = self.active_map;
        if !kind.is_teyvat() {
            if self.submap_matchers.contains_key(&kind) {
                return None;
            }
            return Some((
                kind,
                false,
                self.submap_dir(kind),
                self.effective_map_gray_mode(),
                self.map_assets_gen,
            ));
        }
        let use_sift = self.uses_sift_minimap();
        if use_sift {
            if self.minimap_sift.is_some() {
                return None;
            }
        } else if self.minimap.is_some() {
            return None;
        }
        Some((
            kind,
            use_sift,
            self.teyvat_map_dir(),
            self.effective_map_gray_mode(),
            self.map_assets_gen,
        ))
    }

    pub(crate) fn install_prewarmed_minimap(&mut self, assets_gen: u64, localizer: TeyvatMiniMapLocalizer) {
        if self.map_assets_gen == assets_gen && self.minimap.is_none() {
            self.minimap = Some(localizer);
        }
    }

    pub(crate) fn install_prewarmed_minimap_sift(&mut self, assets_gen: u64, localizer: MiniMapSiftLocalizer) {
        if self.map_assets_gen == assets_gen && self.minimap_sift.is_none() {
            self.minimap_sift = Some(localizer);
        }
    }

    pub(crate) fn install_prewarmed_submap(&mut self, assets_gen: u64, kind: SceneMapKind, matcher: SubMapSiftMatcher) {
        if self.map_assets_gen == assets_gen && !self.submap_matchers.contains_key(&kind) {
            self.submap_matchers.insert(kind, matcher);
        }
    }

    fn ensure_minimap(&mut self) -> Result<&mut TeyvatMiniMapLocalizer, String> {
        if self.minimap.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let started = Instant::now();
            let mode = self.effective_map_gray_mode();
            let mut localizer = TeyvatMiniMapLocalizer::new_with_mode(
                &teyvat_dir,
                LayerLoadScope::AllLayers,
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
                MiniMapSiftLocalizer::new(&teyvat_dir)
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
                    "已配置 PaddleOCR 模型: backend={}, det={}, rec={}",
                    self.ocr_backend.as_config_str(),
                    paths.det_model_path.display(),
                    paths.rec_model_path.display()
                ),
            );
            let mut engine = PaddleOcrEngine::new(paths);
            engine.set_backend(self.ocr_backend);
            self.ocr = Some(engine);
        } else if let Some(engine) = self.ocr.as_mut() {
            engine.set_backend(self.ocr_backend);
        }
        Ok(self.ocr.as_mut().unwrap())
    }

    pub(crate) fn set_ocr_backend(&mut self, backend: bgi_infer::paddle_ocr::OcrBackend) {
        if self.ocr_backend != backend {
            self.ocr_backend = backend;
            if let Some(engine) = self.ocr.as_mut() {
                engine.set_backend(backend);
            }
        }
    }

    /// Loads all combat models before the first capture. E is optional and is never
    /// loaded while the feature is disabled. A changed E setting is applied only at
    /// a preparation boundary, not while a combat recognition loop is running.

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

    fn ensure_tree_detector(&mut self) -> Result<&mut MiningDetector, String> {
        if self.tree_detector.is_none() {
            let model_path = self
                .assets
                .model("tree")
                .ok()
                .filter(|p| p.is_file())
                .or_else(|| {
                    let p = self
                        .assets_root()
                        .join("Model")
                        .join("Domain")
                        .join("bgi_tree.onnx");
                    p.is_file().then_some(p)
                })
                .or_else(|| {
                    let p = PathBuf::from("assets/Model/Domain/bgi_tree.onnx");
                    p.is_file().then_some(p)
                })
                .ok_or_else(|| "石化古树 YOLO 模型 Model/Domain/bgi_tree.onnx 不存在".to_string())?;
            let started = Instant::now();
            let detector = MiningDetector::from_paths_with_confidence(&model_path, None, 0.35)
                .map_err(|error| format!("加载石化古树模型失败: {error}"))?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[自动秘境] bgi_tree 已加载 (model={}, {:.0}ms)",
                    detector.model_path().display(),
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
            self.tree_detector = Some(detector);
        }
        Ok(self.tree_detector.as_mut().unwrap())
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


    pub(crate) fn assets_root(&self) -> &std::path::Path {
        self.assets.root()
    }

    /// Teyvat map directory. Prefer explicit `BGI_MAP_ASSETS_DIR` override,
    /// then `AssetCatalog`, then `assets_root/Map/Teyvat`.
    fn teyvat_map_dir(&self) -> PathBuf {
        teyvat_map_dir_override()
            .or_else(|| self.assets.map("Teyvat").ok())
            .unwrap_or_else(|| self.assets_root().join("Map").join("Teyvat"))
    }

    fn submap_dir(&self, kind: SceneMapKind) -> PathBuf {
        self.assets
            .map(kind.as_str())
            .unwrap_or_else(|_| self.assets_root().join("Map").join(kind.as_str()))
    }

    fn ensure_submap(&mut self, kind: SceneMapKind) -> Result<&mut SubMapSiftMatcher, String> {
        if !self.submap_matchers.contains_key(&kind) {
            let dir = self.submap_dir(kind);
            let started = Instant::now();
            let mut matcher = SubMapSiftMatcher::new(kind, &dir)
                .map_err(|e| e.to_string())?;
            matcher.ensure_loaded().map_err(|e| e.to_string())?;
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "已加载子地图 {}({}) SIFT 特征库: {} 层 ({:.0}ms)",
                    kind.display_name(),
                    kind.as_str(),
                    matcher.loaded_layer_count(),
                    started.elapsed().as_secs_f32() * 1000.0
                ),
            );
            self.submap_matchers.insert(kind, matcher);
        }
        Ok(self.submap_matchers.get_mut(&kind).unwrap())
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
        self.tree_detector = None;
        self.weapon_name_catalog = None;
        self.combat_classifier = None;
        self.combat_load_e = None;
        self.ocr = None;
        self.last_minimap_pos = None;
        self.submap_matchers.clear();
        self.map_assets_gen = self.map_assets_gen.wrapping_add(1);
    }

}
