use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use bgi_control::{LogLevel, LogPublisher};
use bgi_cv::artifact_salvage::{
    ArtifactSalvageMatcher, ArtifactSalvageObservation, resize_card_for_icon_view,
};
use bgi_cv::assets::{AssetCatalog, teyvat_map_dir_override};
use bgi_cv::attribute_page::attribute_tab_ocr_image_view;
use bgi_cv::auto_pick_templates::{AutoPickObservation, AutoPickPromptMatcher};
use bgi_cv::auto_wood_templates::{AutoWoodMatcher, AutoWoodObservation, AutoWoodProbes};
use bgi_cv::chest_templates::{ChestMatcher, ChestObservation};
use bgi_cv::combat_templates::{
    AvatarActiveCheckContext, CombatTemplateMatcher, asset_scale,
};
use bgi_cv::expedition::{ExpeditionMatcher, ExpeditionObservation};
use bgi_cv::fishing_templates::FishingMatcher;
use bgi_cv::matchers::extract_minimap_bgr_view;
use bgi_cv::orientation::MiniMapPreprocessor;
use bgi_cv::quick_triggers::{AutoSkipTemplateMatcher, QuickTeleportMatcher, QuickTeleportProbe};
use bgi_cv::reward_templates::RewardTemplateMatcher;
use bgi_cv::sift_map::{BigMapSiftMatcher, MiniMapSiftLocalizer, SceneMapKind, SubMapSiftMatcher};
use bgi_cv::teyvat_minimap::{
    MapLocConfig, MapMemoryStats, MapPerfPreset, TeyvatMiniMapLocalizer,
};
use bgi_cv::ui_templates::{
    MotionStatus as CvMotionStatus, ScreenProbe, UiScreenMatcher, UiScreenProbes, UiTemplateMatcher,
};
use bgi_infer::combat_classifier::{CombatClassifier, CombatModelKind};
use bgi_infer::paddle_ocr::{NormalizedRoi, PaddleOcrEngine, PaddleOcrPaths};
use bgi_infer::{
    ItemIconMatch, ItemIconRecognizer, MiningDetector, OcrResult, WeaponNameCatalog,
    WorldDetection, WorldDetector,
};
use bgi_pathing::{BigMapLayerButtons, MinimapObservation, MotionStatus, OcrHit};
use bgi_task::{
    CharacterAttributeDetails, CharacterAttributePixelRoi, FishingObservation,
    MAX_SALVAGE_CELLS_PER_PAGE, MiningDetection, MiningObservation, TalentDetails, TalentPixelRoi,
    UiCategory, WeaponDetails, WeaponPixelRoi, character_attribute_roi, filter_ore_detections,
    is_talent_detail_text, parse_character_level_pair, parse_talent_bonus,
    parse_talent_level, parse_talent_type, parse_weapon_level_pair, select_nearest_mining_target,
    talent_rois, weapon_rois,
};

use crate::pathing_host::to_projection;

mod combat_pick;
mod map;
pub(crate) use map::{minimap_roi_rect, motion_status_roi_rect, paimon_menu_roi_rect};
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

/// Builds a validated `Bgr24` [`bgi_cv::ImageView`] from a tightly packed BGR24/BGRA32 frame.
/// BGR24 is zero-copy; BGRA32 converts once via [`bgi_cv::CvImage`].
pub(crate) fn with_frame_image_view<R>(
    bytes: &[u8],
    width: u32,
    height: u32,
    is_bgr24: bool,
    f: impl FnOnce(bgi_cv::ImageView<'_>) -> Result<R, String>,
) -> Result<R, String> {
    let format = if is_bgr24 {
        bgi_cv::ImageFormat::Bgr24
    } else {
        bgi_cv::ImageFormat::Bgra32
    };
    let view = bgi_cv::ImageView::from_tight(bytes, width, height, format)
        .map_err(|e| e.to_string())?;
    if is_bgr24 {
        f(view)
    } else {
        let bgr = bgi_cv::CvImage::from_view(view)
            .and_then(|img| img.cvt_color(bgi_cv::color_code::BGRA2BGR))
            .map_err(|e| e.to_string())?;
        let bgr_view = bgr.as_image_view().map_err(|e| e.to_string())?;
        f(bgr_view)
    }
}

/// Builds a validated `Bgr24` [`bgi_cv::ImageView`] from a strided BGR24/BGRA32 ROI slice.
/// BGR24 is zero-copy; BGRA32 converts only the ROI via [`bgi_cv::CvImage`].
pub(crate) fn with_strided_image_view<R>(
    bytes: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    is_bgr24: bool,
    f: impl FnOnce(bgi_cv::ImageView<'_>) -> Result<R, String>,
) -> Result<R, String> {
    let format = if is_bgr24 {
        bgi_cv::ImageFormat::Bgr24
    } else {
        bgi_cv::ImageFormat::Bgra32
    };
    let view = bgi_cv::ImageView::try_new(bytes, width, height, stride, format)
        .map_err(|e| e.to_string())?;
    if is_bgr24 {
        f(view)
    } else {
        let bgr = bgi_cv::CvImage::from_view(view)
            .and_then(|img| img.cvt_color(bgi_cv::color_code::BGRA2BGR))
            .map_err(|e| e.to_string())?;
        let bgr_view = bgr.as_image_view().map_err(|e| e.to_string())?;
        f(bgr_view)
    }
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

/// Domain 1: PaddleOCR engine.
struct OcrState {
    ocr: Option<PaddleOcrEngine>,
}

/// Domain 2: Minimap / BigMap SIFT matchers, orientation preprocessor, and map cache state.
struct MapState {
    sift: Option<BigMapSiftMatcher>,
    minimap: Option<TeyvatMiniMapLocalizer>,
    minimap_sift: Option<MiniMapSiftLocalizer>,
    minimap_match_method: Option<String>,
    active_map: SceneMapKind,
    submap_matchers: std::collections::HashMap<SceneMapKind, SubMapSiftMatcher>,
    orient: Option<MiniMapPreprocessor>,
    map_assets_gen: u64,
    last_minimap_pos: Option<(f32, f32)>,
    consecutive_minimap_template_misses: u32,
    loc_config: MapLocConfig,
}

/// Domain 3: Heavy ONNX vision models (YOLO, item icons, combat classifier) and weapon catalog.
struct HeavyInferState {
    item_icon_recognizer: Option<ItemIconRecognizer>,
    mining_detector: Option<MiningDetector>,
    tree_detector: Option<MiningDetector>,
    world_detector: Option<WorldDetector>,
    weapon_name_catalog: Option<WeaponNameCatalog>,
    combat_classifier: Option<CombatClassifier>,
    combat_load_e: Option<bool>,
    combat_matcher: Option<CombatTemplateMatcher>,
}

/// Domain 4: Lightweight OpenCV template matchers and UI debounce caches.
struct TemplateState {
    ui_matcher: Option<UiTemplateMatcher>,
    ui_screens: Option<UiScreenMatcher>,
    reward_matcher: Option<RewardTemplateMatcher>,
    chest_matcher: Option<ChestMatcher>,
    auto_pick_matcher: Option<AutoPickPromptMatcher>,
    fishing_matcher: Option<FishingMatcher>,
    expedition_matcher: Option<ExpeditionMatcher>,
    auto_wood_matcher: Option<AutoWoodMatcher>,
    artifact_salvage_matcher: Option<ArtifactSalvageMatcher>,
    auto_skip_matcher: Option<AutoSkipTemplateMatcher>,
    quick_teleport_matcher: Option<QuickTeleportMatcher>,
    cooking_ui_checked: Option<Instant>,
    cooking_page: bool,
    cooking_confirm: Option<(i32, i32)>,
    cooking_recover: Option<(i32, i32)>,
    auto_wood_report: Option<AutoWoodReport>,
}

/// Manages lazy-loaded CV/OCR engines across four independent lock domains:
/// - `ocr`: PaddleOCR sessions and idle unload timer
/// - `map`: minimap / bigmap SIFT matchers and camera orientation
/// - `infer`: YOLO / ItemV2 / Combat ONNX models
/// - `templates`: lightweight OpenCV UI template matchers
///
/// Lock invariant: never hold two domain locks simultaneously (`ocr`, `map`, `infer`, `templates`),
/// making deadlocks impossible and isolating mutex poisoning per domain.
pub(crate) struct CvOcrServices {
    assets: RwLock<AssetCatalog>,
    log_pub: LogPublisher,
    auto_pick_shared: Arc<Mutex<Option<AutoPickPromptMatcher>>>,
    last_failed_save: Mutex<Option<Instant>>,
    last_orient_save: Mutex<Option<Instant>>,
    orient_video: Mutex<Option<crate::orient_recorder::OrientVideoRecorder>>,
    team_cache: Mutex<crate::combat_vision::TeamRecognitionCache>,
    ocr: Mutex<OcrState>,
    map: Mutex<MapState>,
    infer: Mutex<HeavyInferState>,
    templates: Mutex<TemplateState>,
}

impl CvOcrServices {
    pub(crate) fn log_publisher(&self) -> LogPublisher {
        self.log_pub.clone()
    }

    pub(crate) fn cached_team_for_script(
        &self,
        hwnd: isize,
        required_names: &[&str],
    ) -> Option<bgi_task::fight::io::TeamRecognition> {
        self.team_cache
            .lock()
            .unwrap()
            .get_for_script(hwnd, required_names)
    }

    pub(crate) fn update_team_cache(
        &self,
        hwnd: isize,
        team: bgi_task::fight::io::TeamRecognition,
    ) -> bgi_task::fight::io::TeamRecognition {
        self.team_cache.lock().unwrap().store_merged(hwnd, team)
    }

    pub(crate) fn clear_team_cache(&self) {
        self.team_cache.lock().unwrap().clear();
    }

    pub(crate) fn new(assets_dir: PathBuf, log_pub: LogPublisher) -> Self {
        let assets = AssetCatalog::load(&assets_dir, "zh-CN")
            .or_else(|_| AssetCatalog::embedded_fallback(&assets_dir))
            .unwrap_or_else(|_| {
                AssetCatalog::embedded_fallback(".").expect("working directory exists")
            });
        Self {
            assets: RwLock::new(assets),
            log_pub,
            auto_pick_shared: Arc::new(Mutex::new(None)),
            last_failed_save: Mutex::new(None),
            last_orient_save: Mutex::new(None),
            orient_video: Mutex::new(None),
            team_cache: Mutex::new(crate::combat_vision::TeamRecognitionCache::default()),
            ocr: Mutex::new(OcrState {
                ocr: None,
            }),
            map: Mutex::new(MapState {
                sift: None,
                minimap: None,
                minimap_sift: None,
                minimap_match_method: None,
                active_map: SceneMapKind::Teyvat,
                submap_matchers: std::collections::HashMap::new(),
                orient: None,
                map_assets_gen: 0,
                last_minimap_pos: None,
                consecutive_minimap_template_misses: 0,
                loc_config: MapLocConfig::default(),
            }),
            infer: Mutex::new(HeavyInferState {
                item_icon_recognizer: None,
                mining_detector: None,
                tree_detector: None,
                world_detector: None,
                weapon_name_catalog: None,
                combat_classifier: None,
                combat_load_e: None,
                combat_matcher: None,
            }),
            templates: Mutex::new(TemplateState {
                ui_matcher: None,
                ui_screens: None,
                reward_matcher: None,
                chest_matcher: None,
                auto_pick_matcher: None,
                fishing_matcher: None,
                expedition_matcher: None,
                auto_wood_matcher: None,
                artifact_salvage_matcher: None,
                auto_skip_matcher: None,
                quick_teleport_matcher: None,
                cooking_ui_checked: None,
                cooking_page: false,
                cooking_confirm: None,
                cooking_recover: None,
                auto_wood_report: None,
            }),
        }
    }

    pub(crate) fn assets_root(&self) -> PathBuf {
        self.assets.read().unwrap().root().to_path_buf()
    }

    fn load_asset_template(&self, key: &str) -> Result<PathBuf, String> {
        self.assets
            .read()
            .unwrap()
            .template(key)
            .map_err(|e| e.to_string())
    }

    fn load_asset_model(&self, key: &str) -> Result<PathBuf, String> {
        self.assets
            .read()
            .unwrap()
            .model(key)
            .map_err(|e| e.to_string())
    }

    fn resolve_ocr_paths(&self) -> Result<PaddleOcrPaths, String> {
        let assets = self.assets.read().unwrap();
        let (det, rec, dict) = assets.ocr_paths().map_err(|e| {
            format!(
                "PaddleOCR 模型配置或文件缺失（不回退到 PP-OCRv6_small/V5/V4）: {e}"
            )
        })?;
        Ok(PaddleOcrPaths {
            ort_dll_path: None,
            det_model_path: det,
            rec_model_path: rec,
            rec_yml_path: dict,
        })
    }

    /// Teyvat map directory. Prefer explicit `BGI_MAP_ASSETS_DIR` override,
    /// then `AssetCatalog`, then `assets_root/Map/Teyvat`.
    fn teyvat_map_dir(&self) -> PathBuf {
        if let Some(override_dir) = teyvat_map_dir_override() {
            return override_dir;
        }
        let assets = self.assets.read().unwrap();
        assets
            .map("Teyvat")
            .unwrap_or_else(|_| assets.root().join("Map").join("Teyvat"))
    }

    fn submap_dir(&self, kind: SceneMapKind) -> PathBuf {
        let assets = self.assets.read().unwrap();
        assets
            .map(kind.as_str())
            .unwrap_or_else(|_| assets.root().join("Map").join(kind.as_str()))
    }

    #[allow(clippy::too_many_arguments)]
    fn record_failed_capture(
        &self,
        tag: &str,
        reason: &str,
        bytes: &[u8],
        width: u32,
        height: u32,
        is_bgr24: bool,
        throttle: bool,
    ) -> Option<PathBuf> {
        let should_save = {
            let mut last = self.last_failed_save.lock().unwrap();
            let ok = !throttle || last.is_none_or(|t| t.elapsed() >= Duration::from_secs(1));
            if ok {
                *last = Some(Instant::now());
            }
            ok
        };

        let saved_path = if should_save {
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
        &self,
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

    pub(crate) fn orient_debug_enabled() -> bool {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            std::env::var("BGI_SAVE_ORIENT_IMAGES")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        })
    }

    fn orient_debug_format() -> crate::logging::OrientImageFormat {
        static FMT: std::sync::OnceLock<crate::logging::OrientImageFormat> =
            std::sync::OnceLock::new();
        *FMT.get_or_init(|| {
            std::env::var("BGI_SAVE_ORIENT_FORMAT")
                .map(|v| crate::logging::OrientImageFormat::from_env_str(&v))
                .unwrap_or(crate::logging::OrientImageFormat::Webp)
        })
    }

    fn orient_debug_pack_tar() -> bool {
        static PACK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *PACK.get_or_init(|| {
            std::env::var("BGI_SAVE_ORIENT_PACK")
                .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        })
    }

    fn orient_debug_interval() -> Duration {
        static INTERVAL: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
        *INTERVAL.get_or_init(|| {
            let ms = std::env::var("BGI_SAVE_ORIENT_INTERVAL_MS")
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(200);
            Duration::from_millis(ms)
        })
    }

    pub(crate) fn maybe_save_orient_debug_view(
        &self,
        meta: crate::orient_recorder::OrientFrameMeta<'_>,
        view: bgi_cv::ImageView<'_>,
    ) {
        if !Self::orient_debug_enabled() {
            return;
        }
        let interval = Self::orient_debug_interval();
        if !interval.is_zero() {
            let mut last = self.last_orient_save.lock().unwrap();
            if last.is_some_and(|t| t.elapsed() < interval) {
                return;
            }
            *last = Some(Instant::now());
        }
        let fmt = Self::orient_debug_format();
        let video_spec = match fmt {
            crate::logging::OrientImageFormat::Av1 => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: true,
                    ffv1: false,
                    x264_rgb: false,
                    x264_y444: false,
                })
            }
            crate::logging::OrientImageFormat::Ffv1 => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: false,
                    ffv1: true,
                    x264_rgb: false,
                    x264_y444: false,
                })
            }
            crate::logging::OrientImageFormat::X264Rgb => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: false,
                    ffv1: false,
                    x264_rgb: true,
                    x264_y444: false,
                })
            }
            crate::logging::OrientImageFormat::X264 => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: false,
                    ffv1: false,
                    x264_rgb: false,
                    x264_y444: true,
                })
            }
            crate::logging::OrientImageFormat::Both => {
                Some(crate::orient_recorder::OrientVideoSpec::BOTH_AV1_FFV1)
            }
            crate::logging::OrientImageFormat::Av1X264Rgb => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: true,
                    ffv1: false,
                    x264_rgb: true,
                    x264_y444: false,
                })
            }
            crate::logging::OrientImageFormat::Av1X264 => {
                Some(crate::orient_recorder::OrientVideoSpec {
                    av1: true,
                    ffv1: false,
                    x264_rgb: false,
                    x264_y444: true,
                })
            }
            _ => None,
        };
        if let Some(spec) = video_spec {
            let mut guard = self.orient_video.lock().unwrap();
            let rec = guard.get_or_insert_with(|| {
                crate::orient_recorder::OrientVideoRecorder::new(
                    crate::logging::orient_debug_dir_path(),
                    crate::logging::orient_debug_base_name(),
                    spec,
                )
            });
            if let Err(err) = rec.record_frame(view, meta) {
                self.log_pub.emit(
                    LogLevel::Warn,
                    "CV",
                    format!("[角度调试] 写入视频流失败 ({}): {err}", meta.source),
                );
            }
            return;
        }
        let tag = meta.image_tag();
        match crate::logging::save_orient_debug_view(
            &tag,
            view,
            fmt,
            Self::orient_debug_pack_tar(),
        ) {
            Ok(p) => {
                self.log_pub.emit(
                    LogLevel::Debug,
                    "CV",
                    format!("[角度调试] 已保存小地图 ({tag}): {}", p.display()),
                );
            }
            Err(err) => {
                self.log_pub.emit(
                    LogLevel::Warn,
                    "CV",
                    format!("[角度调试] 保存小地图失败 ({tag}): {err}"),
                );
            }
        }
    }

    /// 返回当前活动地图的预热参数；若对应引擎已常驻则返回 `None`。
    pub(crate) fn map_prewarm_plan(&self) -> Option<(SceneMapKind, bool, PathBuf, u64)> {
        let (kind, use_sift, assets_gen) = {
            let map = self.map.lock().unwrap();
            let kind = map.active_map;
            if !kind.is_teyvat() {
                if map.submap_matchers.contains_key(&kind) {
                    return None;
                }
                (kind, false, map.map_assets_gen)
            } else {
                let use_sift = map.uses_sift_minimap();
                if use_sift {
                    if map.minimap_sift.is_some() {
                        return None;
                    }
                } else if map.minimap.is_some() {
                    return None;
                }
                (kind, use_sift, map.map_assets_gen)
            }
        };
        let dir = if !kind.is_teyvat() {
            self.submap_dir(kind)
        } else {
            self.teyvat_map_dir()
        };
        Some((kind, use_sift, dir, assets_gen))
    }

    pub(crate) fn install_prewarmed_minimap(
        &self,
        assets_gen: u64,
        mut localizer: TeyvatMiniMapLocalizer,
    ) {
        let mut map = self.map.lock().unwrap();
        if map.map_assets_gen == assets_gen && map.minimap.is_none() {
            if localizer.config().load_scope != map.loc_config.load_scope {
                return;
            }
            localizer.set_config(map.loc_config.clone());
            map.minimap = Some(localizer);
        }
    }

    pub(crate) fn install_prewarmed_minimap_sift(
        &self,
        assets_gen: u64,
        localizer: MiniMapSiftLocalizer,
    ) {
        let mut map = self.map.lock().unwrap();
        if map.map_assets_gen == assets_gen && map.minimap_sift.is_none() {
            map.minimap_sift = Some(localizer);
        }
    }

    pub(crate) fn install_prewarmed_submap(
        &self,
        assets_gen: u64,
        kind: SceneMapKind,
        matcher: SubMapSiftMatcher,
    ) {
        let mut map = self.map.lock().unwrap();
        if map.map_assets_gen == assets_gen && !map.submap_matchers.contains_key(&kind) {
            map.submap_matchers.insert(kind, matcher);
        }
    }

    fn with_ocr<R>(&self, f: impl FnOnce(&mut PaddleOcrEngine) -> Result<R, String>) -> Result<R, String> {
        let mut state = self.ocr.lock().unwrap();
        self.ensure_ocr_locked(&mut state)?;
        let engine = state.ocr.as_mut().unwrap();
        f(engine)
    }

    fn try_with_ocr<R>(
        &self,
        f: impl FnOnce(&mut PaddleOcrEngine) -> Result<R, String>,
    ) -> Option<Result<R, String>> {
        let mut state = self.ocr.try_lock().ok()?;
        if let Err(e) = self.ensure_ocr_locked(&mut state) {
            return Some(Err(e));
        }
        let engine = state.ocr.as_mut().unwrap();
        Some(f(engine))
    }

    fn ensure_ocr_locked(&self, state: &mut OcrState) -> Result<(), String> {
        if state.ocr.is_none() {
            let paths = self.resolve_ocr_paths()?;
            self.log_pub.emit(
                LogLevel::Info,
                "OCR",
                format!(
                    "已配置 PaddleOCR 模型: backend=ort, det={}, rec={}",
                    paths.det_model_path.display(),
                    paths.rec_model_path.display()
                ),
            );
            let engine = PaddleOcrEngine::new(paths);
            state.ocr = Some(engine);
        }
        Ok(())
    }

    pub(crate) fn set_assets_dir(&self, dir: PathBuf) {
        let next_assets = AssetCatalog::load(&dir, "zh-CN")
            .or_else(|_| AssetCatalog::embedded_fallback(&dir))
            .unwrap_or_else(|_| {
                AssetCatalog::embedded_fallback(".").expect("working directory exists")
            });
        *self.assets.write().unwrap() = next_assets;

        // Reset each domain independently without holding multiple domain locks at once.
        {
            let mut map = self.map.lock().unwrap();
            map.sift = None;
            map.minimap = None;
            map.minimap_sift = None;
            map.last_minimap_pos = None;
            map.consecutive_minimap_template_misses = 0;
            map.submap_matchers.clear();
            map.map_assets_gen = map.map_assets_gen.wrapping_add(1);
        }
        {
            let mut ocr = self.ocr.lock().unwrap();
            ocr.ocr = None;
        }
        {
            let mut infer = self.infer.lock().unwrap();
            infer.item_icon_recognizer = None;
            infer.mining_detector = None;
            infer.tree_detector = None;
            infer.world_detector = None;
            infer.weapon_name_catalog = None;
            infer.combat_classifier = None;
            infer.combat_load_e = None;
        }
        {
            let mut tpl = self.templates.lock().unwrap();
            tpl.ui_matcher = None;
            tpl.ui_screens = None;
            tpl.reward_matcher = None;
            tpl.chest_matcher = None;
            tpl.auto_pick_matcher = None;
            tpl.fishing_matcher = None;
            tpl.expedition_matcher = None;
            tpl.auto_wood_matcher = None;
            tpl.artifact_salvage_matcher = None;
            tpl.auto_skip_matcher = None;
            tpl.quick_teleport_matcher = None;
            tpl.cooking_ui_checked = None;
            tpl.cooking_page = false;
            tpl.cooking_confirm = None;
            tpl.cooking_recover = None;
            tpl.auto_wood_report = None;
        }
        *self.auto_pick_shared.lock().unwrap() = None;
    }

    fn ensure_ui_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a UiTemplateMatcher, String> {
        if tpl.ui_matcher.is_none() {
            let external = (|| {
                UiTemplateMatcher::from_assets(
                    self.load_asset_template("ui.map_underground_switch")?,
                    self.load_asset_template("ui.map_underground_to_ground")?,
                    self.load_asset_template("ui.key_space")?,
                    self.load_asset_template("ui.key_x")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.ui_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => UiTemplateMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.ui_matcher.as_ref().unwrap())
    }

    fn ensure_ui_screens_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a UiScreenMatcher, String> {
        if tpl.ui_screens.is_none() {
            let external = (|| {
                UiScreenMatcher::from_assets(
                    self.load_asset_template("ui.paimon_menu")?,
                    self.load_asset_template("ui.inventory")?,
                    self.load_asset_template("ui.in_domain")?,
                    self.load_asset_template("ui.cook_icon")?,
                    self.load_asset_template("ui.white_confirm")?,
                    self.load_asset_template("ui.white_recover")?,
                    self.load_asset_template("ui.talk")?,
                    self.load_asset_template("ui.recovery")?,
                    self.load_asset_template("ui.resurrection")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.ui_screens = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => UiScreenMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.ui_screens.as_ref().unwrap())
    }

    fn ensure_reward_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a RewardTemplateMatcher, String> {
        if tpl.reward_matcher.is_none() {
            let external = (|| {
                RewardTemplateMatcher::from_assets(
                    self.load_asset_template("ui.claim_text")?,
                    self.load_asset_template("ui.claim_gift")?,
                    self.load_asset_template("ui.click_blank_continue")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.reward_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => RewardTemplateMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.reward_matcher.as_ref().unwrap())
    }

    fn ensure_chest_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a ChestMatcher, String> {
        if tpl.chest_matcher.is_none() {
            let external = (|| {
                ChestMatcher::from_assets(
                    self.load_asset_template("ui.chest")?,
                    self.load_asset_template("ui.chest_f_icon")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.chest_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => ChestMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.chest_matcher.as_ref().unwrap())
    }

    fn ensure_auto_pick_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a AutoPickPromptMatcher, String> {
        if tpl.auto_pick_matcher.is_none() {
            let external = (|| {
                AutoPickPromptMatcher::from_assets(
                    self.load_asset_template("ui.auto_pick.pick")?,
                    self.load_asset_template("ui.auto_pick.l")?,
                    self.load_asset_template("ui.auto_pick.settings")?,
                    self.load_asset_template("ui.auto_pick.chat")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.auto_pick_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => AutoPickPromptMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.auto_pick_matcher.as_ref().unwrap())
    }

    fn ensure_fishing_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a FishingMatcher, String> {
        if tpl.fishing_matcher.is_none() {
            let external = (|| {
                FishingMatcher::from_assets(
                    self.load_asset_template("ui.fishing.exit_fishing")?,
                    self.load_asset_template("ui.fishing.wait_bite")?,
                    self.load_asset_template("ui.fishing.lift_rod")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.fishing_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => FishingMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.fishing_matcher.as_ref().unwrap())
    }

    fn ensure_expedition_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a ExpeditionMatcher, String> {
        if tpl.expedition_matcher.is_none() {
            tpl.expedition_matcher = Some(ExpeditionMatcher::new().map_err(|e| e.to_string())?);
        }
        Ok(tpl.expedition_matcher.as_ref().unwrap())
    }

    fn ensure_auto_wood_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a mut AutoWoodMatcher, String> {
        if tpl.auto_wood_matcher.is_none() {
            let external = (|| {
                AutoWoodMatcher::from_assets(
                    self.load_asset_template("ui.auto_wood.gadget")?,
                    self.load_asset_template("ui.auto_wood.menu")?,
                    self.load_asset_template("ui.auto_wood.confirm")?,
                    self.load_asset_template("ui.auto_wood.enter_game")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.auto_wood_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => AutoWoodMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.auto_wood_matcher.as_mut().unwrap())
    }

    fn ensure_artifact_salvage_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a mut ArtifactSalvageMatcher, String> {
        if tpl.artifact_salvage_matcher.is_none() {
            let external = (|| {
                ArtifactSalvageMatcher::from_assets(
                    self.load_asset_template("ui.artifact_salvage.inventory")?,
                    self.load_asset_template("ui.artifact_salvage.confirm")?,
                    self.load_asset_template("ui.artifact_salvage.black_confirm")?,
                )
                .map_err(|e| e.to_string())
            })();
            tpl.artifact_salvage_matcher = Some(match external {
                Ok(matcher) => matcher,
                Err(_) => ArtifactSalvageMatcher::new().map_err(|e| e.to_string())?,
            });
        }
        Ok(tpl.artifact_salvage_matcher.as_mut().unwrap())
    }

    fn ensure_auto_skip_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a AutoSkipTemplateMatcher, String> {
        if tpl.auto_skip_matcher.is_none() {
            tpl.auto_skip_matcher = Some(
                AutoSkipTemplateMatcher::new().map_err(|e| format!("加载自动剧情模板失败: {e}"))?,
            );
        }
        Ok(tpl.auto_skip_matcher.as_ref().unwrap())
    }

    fn ensure_quick_teleport_matcher_locked<'a>(
        &self,
        tpl: &'a mut TemplateState,
    ) -> Result<&'a QuickTeleportMatcher, String> {
        if tpl.quick_teleport_matcher.is_none() {
            tpl.quick_teleport_matcher = Some(
                QuickTeleportMatcher::new().map_err(|e| format!("加载快速传送模板失败: {e}"))?,
            );
        }
        Ok(tpl.quick_teleport_matcher.as_ref().unwrap())
    }

    fn ensure_item_icon_recognizer_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
    ) -> Result<&'a mut ItemIconRecognizer, String> {
        if infer.item_icon_recognizer.is_none() {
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
            infer.item_icon_recognizer = Some(recognizer);
        }
        Ok(infer.item_icon_recognizer.as_mut().unwrap())
    }

    fn ensure_mining_detector_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
    ) -> Result<&'a mut MiningDetector, String> {
        if infer.mining_detector.is_none() {
            let model_path = self
                .load_asset_model("mine")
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
            infer.mining_detector = Some(detector);
        }
        Ok(infer.mining_detector.as_mut().unwrap())
    }

    fn ensure_tree_detector_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
    ) -> Result<&'a mut MiningDetector, String> {
        if infer.tree_detector.is_none() {
            let model_path = self
                .load_asset_model("tree")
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
            infer.tree_detector = Some(detector);
        }
        Ok(infer.tree_detector.as_mut().unwrap())
    }

    fn ensure_weapon_name_catalog_locked<'a>(
        &self,
        infer: &'a mut HeavyInferState,
    ) -> Result<&'a mut WeaponNameCatalog, String> {
        if infer.weapon_name_catalog.is_none() {
            let path = self
                .assets_root()
                .join("Model")
                .join("ItemV2")
                .join("item.csv");
            let catalog = WeaponNameCatalog::from_path(&path)
                .map_err(|error| format!("加载武器名称表 {} 失败: {error}", path.display()))?;
            infer.weapon_name_catalog = Some(catalog);
        }
        Ok(infer.weapon_name_catalog.as_mut().unwrap())
    }

    #[allow(dead_code)]
    pub(crate) fn map_loc_config(&self) -> MapLocConfig {
        self.map.lock().unwrap().loc_config.clone()
    }

    pub(crate) fn set_map_perf_preset_str(&self, raw: &str) -> Result<(MapPerfPreset, &'static str), String> {
        let (preset, canonical) = parse_map_perf_preset(raw).ok_or_else(|| {
            format!("无效的地图定位性能档位: {raw}（仅支持 low_memory、balanced 或 high_speed）")
        })?;
        self.set_map_perf_preset(preset);
        Ok((preset, canonical))
    }

    pub(crate) fn set_map_perf_preset(&self, preset: MapPerfPreset) {
        self.set_map_loc_config(MapLocConfig::from_preset(preset));
    }

    #[allow(dead_code)]
    pub(crate) fn set_map_loc_config(&self, config: MapLocConfig) {
        let mut map = self.map.lock().unwrap();
        let scope_changed = map
            .minimap
            .as_ref()
            .is_some_and(|m| m.config().load_scope != config.load_scope);
        let allow_sift = config.allow_sift_fallback;
        map.loc_config = config.clone();
        if !allow_sift {
            map.consecutive_minimap_template_misses = 0;
        }
        if scope_changed {
            map.minimap = None;
        } else if let Some(localizer) = map.minimap.as_mut() {
            localizer.set_config(config);
        }
    }

    #[allow(dead_code)]
    pub(crate) fn map_memory_stats(&self) -> MapMemoryStats {
        let map = self.map.lock().unwrap();
        if let Some(localizer) = map.minimap.as_ref() {
            localizer.memory_stats()
        } else {
            MapMemoryStats {
                pyramid_bytes: 0,
                coarse_bytes: 0,
                sparse_fine_bytes: 0,
                rescue_bytes: 0,
                tile_cache_bytes: 0,
                tier0_fft_cache_bytes: 0,
            }
        }
    }

    fn ensure_minimap_locked<'a>(
        &self,
        map: &'a mut MapState,
    ) -> Result<&'a mut TeyvatMiniMapLocalizer, String> {
        if map.minimap.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let config = map.loc_config.clone();
            let started = Instant::now();
            let mut localizer =
                TeyvatMiniMapLocalizer::with_config(&teyvat_dir, config.clone())
                    .map_err(|e| e.to_string())?;
            localizer.ensure_loaded().map_err(|e| e.to_string())?;
            let stats = localizer.memory_stats();
            self.log_pub.emit(
                LogLevel::Info,
                "CV",
                format!(
                    "[小地图] 已加载模板 ({} 层, scope={:?}, {:.0}ms, total={:.1} MiB, 0.5x 稀疏瓦片={:.1} MiB, fft={:.1} MiB)",
                    localizer.loaded_layer_count(),
                    config.load_scope,
                    started.elapsed().as_secs_f32() * 1000.0,
                    stats.total_bytes() as f64 / (1024.0 * 1024.0),
                    stats.sparse_fine_bytes as f64 / (1024.0 * 1024.0),
                    stats.tier0_fft_cache_bytes as f64 / (1024.0 * 1024.0),
                ),
            );
            map.minimap = Some(localizer);
        }
        Ok(map.minimap.as_mut().unwrap())
    }

    fn ensure_minimap_sift_locked<'a>(
        &self,
        map: &'a mut MapState,
    ) -> Result<&'a mut MiniMapSiftLocalizer, String> {
        if map.minimap_sift.is_none() {
            let teyvat_dir = self.teyvat_map_dir();
            let started = Instant::now();
            let mut localizer = MiniMapSiftLocalizer::new(&teyvat_dir).map_err(|e| e.to_string())?;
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
            map.minimap_sift = Some(localizer);
        }
        Ok(map.minimap_sift.as_mut().unwrap())
    }

    fn ensure_sift_locked<'a>(
        &self,
        map: &'a mut MapState,
    ) -> Result<&'a mut BigMapSiftMatcher, String> {
        if map.sift.is_none() {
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
            map.sift = Some(sift);
        }
        Ok(map.sift.as_mut().unwrap())
    }

    fn ensure_submap_locked<'a>(
        &self,
        map: &'a mut MapState,
        kind: SceneMapKind,
    ) -> Result<&'a mut SubMapSiftMatcher, String> {
        if !map.submap_matchers.contains_key(&kind) {
            // 仅保留当前活跃子图，切区即释放旧子图金字塔/特征库
            map.submap_matchers.clear();
            let dir = self.submap_dir(kind);
            let started = Instant::now();
            let mut matcher = SubMapSiftMatcher::new(kind, &dir).map_err(|e| e.to_string())?;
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
            map.submap_matchers.insert(kind, matcher);
        }
        Ok(map.submap_matchers.get_mut(&kind).unwrap())
    }
}

/// 解析持久化的地图定位性能档位字符串，归一化为规范键值。
pub(crate) fn parse_map_perf_preset(raw: &str) -> Option<(MapPerfPreset, &'static str)> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "low_memory" | "low" => Some((MapPerfPreset::LowMemory, "low_memory")),
        "balanced" | "default" | "" => Some((MapPerfPreset::Balanced, "balanced")),
        "high_speed" | "high" => Some((MapPerfPreset::HighSpeed, "high_speed")),
        _ => None,
    }
}

impl MapState {
    fn uses_sift_minimap(&self) -> bool {
        self.minimap_match_method
            .as_deref()
            .is_some_and(|m| m.eq_ignore_ascii_case("SIFT"))
    }
}

#[cfg(test)]
mod ocr_resolve_tests {
    use super::*;
    use bgi_control::{UiSnapshot, create_control_bus};

    #[test]
    fn resolve_ocr_paths_errors_when_tiny_missing_even_if_small_exists() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_assets = std::env::temp_dir().join(format!("bgi_ocr_no_fallback_{nonce}"));
        std::fs::create_dir_all(&temp_assets).unwrap();

        let index_json = serde_json::json!({
            "schema": 1,
            "default_locale": "zh-CN",
            "locales": {
                "zh-CN": {
                    "ocr": {
                        "det": "Model/PaddleOCR/Det/V6/PP-OCRv6_tiny_det_infer/slim.onnx",
                        "rec": "Model/PaddleOCR/Rec/V6/PP-OCRv6_tiny_rec_infer/slim.onnx",
                        "dict": "Model/PaddleOCR/Rec/V6/PP-OCRv6_tiny_rec_infer/inference.yml"
                    }
                }
            }
        });
        std::fs::write(
            temp_assets.join("index.json"),
            serde_json::to_vec(&index_json).unwrap(),
        )
        .unwrap();

        // 仅放置 PP-OCRv6_small，验证 resolve_ocr_paths 绝不静默回退到 small。
        for rel in [
            r"Model\PaddleOCR\Det\V6\PP-OCRv6_small_det_infer\slim.onnx",
            r"Model\PaddleOCR\Rec\V6\PP-OCRv6_small_rec_infer\slim.onnx",
            r"Model\PaddleOCR\Rec\V6\PP-OCRv6_small_rec_infer\inference.yml",
        ] {
            let p = temp_assets.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b"stub").unwrap();
        }

        let (_client, _dispatcher, core) = create_control_bus(UiSnapshot::default());
        let svc = CvOcrServices::new(temp_assets.clone(), core.log_publisher());
        let err = svc
            .resolve_ocr_paths()
            .expect_err("missing PP-OCRv6_tiny must return Err instead of falling back to small");
        assert!(
            err.contains("PP-OCRv6_tiny"),
            "error must mention missing PP-OCRv6_tiny path, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&temp_assets);
    }
}
