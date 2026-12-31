//! Combat-side team, active-avatar and E/Q vision integration.
//!
//! Model/template preparation is fail-closed and happens before capture. Individual
//! avatar inference failures are recoverable through same-frame OCR; unknown team
//! identities remain explicit `None` values for the combat engine to reject.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use bgi_cv::combat_templates::{
    AvatarActiveCheckContext, CombatLayout, CombatTemplateMatcher, LayoutSource, asset_scale,
    avatar_ocr_rect, avatar_side_icon_rect, combat_rois_pixel, index_rect_refresh_eligible,
    is_white_rect_view, refresh_index_rects,
};
use bgi_cv::{ImageView, PixelRect, color_code, hsv_white_mask_view};
use bgi_infer::combat_classifier::CombatClassification;
use bgi_pathing::PathingHost;
use bgi_task::fight::avatar::{Avatar, CombatAvatar, CombatAvatarTable};
use bgi_task::fight::io::{
    ESkillReadiness, FightIo, FightLogLevel, RecognitionMethod, SkillCdState, TeamRecognition,
    TeamSlot,
};

use crate::fight_host::{extract_chinese, try_parse_double};
use crate::pathing_host::CorePathingHost;

const CLASSIFY_CONFIDENCE: f32 = 0.7;
const QIN_OR_COSTUME_CONFIDENCE: f32 = 0.51;
/// 分类器 + OCR 交叉验证所需的分类器最低置信度。
const CROSS_VERIFY_CLASSIFY_CONFIDENCE: f32 = 0.25;
/// OCR 唯一子串容错所需的 OCR 最低置信度。
const OCR_SUBSTRING_MIN_CONFIDENCE: f64 = 0.5;
const FAILURE_DUMP_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Debug, Default)]
struct FailureDumpState {
    by_category: HashMap<String, (String, Instant)>,
}

impl FailureDumpState {
    fn should_save(&mut self, category: &str, state: &str) -> bool {
        let now = Instant::now();
        let changed = self
            .by_category
            .get(category)
            .is_none_or(|(previous, _)| previous != state);
        let due = self
            .by_category
            .get(category)
            .is_none_or(|(_, at)| at.elapsed() >= FAILURE_DUMP_INTERVAL);
        if changed || due {
            self.by_category
                .insert(category.to_string(), (state.to_string(), now));
            true
        } else {
            false
        }
    }
}

/// 进程级共享 `MaskDrawingBoard`（方案 A；业务线程 `set`，`MaskOverlay` 渲染）。
pub fn global_mask_board() -> std::sync::Arc<bgi_mask::MaskDrawingBoard> {
    static BOARD: std::sync::OnceLock<std::sync::Arc<bgi_mask::MaskDrawingBoard>> =
        std::sync::OnceLock::new();
    BOARD
        .get_or_init(|| std::sync::Arc::new(bgi_mask::MaskDrawingBoard::new()))
        .clone()
}

/// 仅在显式设置 `BGI_COMBAT_DEBUG_MASK=1` 时绘制战斗识别调试框，
/// 避免地图追踪途中执行 `combat_script` 弹出调试框并触发 1080p 软件遮罩重绘。
fn combat_debug_mask_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("BGI_COMBAT_DEBUG_MASK")
            .is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
    })
}

/// 清理战斗识别相关的全部遮罩组（`combat.layout` / `combat.team` / `combat.active`）。
pub(crate) fn clear_combat_vision_masks() {
    global_mask_board().clear_prefix(bgi_mask::MaskKind::Recognition, "combat.");
}

/// RAII 守卫：战斗入口退出（含提前返回或取消）时自动清理战斗识别遮罩。
pub(crate) struct CombatMaskGuard;

impl Drop for CombatMaskGuard {
    fn drop(&mut self) {
        clear_combat_vision_masks();
    }
}

/// 队伍角色识别缓存（对齐 C# `RunnerContext._combatScenes`）：
/// 按 `hwnd` 隔离，记录当前队伍已识别到的角色；
/// - 全部可控槽位均识别完成（`identities_complete == true`）后，后续 `combat_script` / 路径采集直接复用缓存，零重复识图；
/// - 仅部分槽位识别到时也缓存已知槽位，后续补识别按槽位无冲突合并，直至全部补齐；
/// - 换队、重登/千星奇域、独立任务/配置组结束或窗口切换时清空。
#[derive(Debug, Default)]
pub(crate) struct TeamRecognitionCache {
    hwnd: Option<isize>,
    team: Option<TeamRecognition>,
}

impl TeamRecognitionCache {
    /// 查询可供当前脚本复用的缓存队伍。
    /// - 完整队伍直接命中（即使所需角色不在队伍中也直接复用，避免无意义重识）；
    /// - 部分队伍仅当 `required_names` 非空且全部已在缓存中时命中。
    pub(crate) fn get_for_script(
        &self,
        hwnd: isize,
        required_names: &[&str],
    ) -> Option<TeamRecognition> {
        if self.hwnd != Some(hwnd) {
            return None;
        }
        let team = self.team.as_ref()?;
        if team.identities_complete {
            return Some(team.clone());
        }
        if !required_names.is_empty()
            && required_names.iter().all(|name| {
                team.slots
                    .iter()
                    .any(|slot| slot.name.as_deref() == Some(*name))
            })
        {
            return Some(team.clone());
        }
        None
    }

    /// 写入新识别的队伍并在同窗口、同槽位数且无角色冲突时合并补全缺失槽位。
    pub(crate) fn store_merged(&mut self, hwnd: isize, fresh: TeamRecognition) -> TeamRecognition {
        if self.hwnd != Some(hwnd) {
            self.hwnd = Some(hwnd);
            self.team = None;
        }
        let merged = if let Some(prev) = self.team.as_ref()
            && !fresh.identities_complete
            && prev.slots.len() == fresh.slots.len()
            && prev.slots.iter().zip(&fresh.slots).all(|(p, f)| {
                match (p.name.as_deref(), f.name.as_deref()) {
                    (Some(pn), Some(fn_)) => pn == fn_,
                    _ => true,
                }
            }) {
            let slots: Vec<TeamSlot> = prev
                .slots
                .iter()
                .zip(fresh.slots)
                .map(|(p, f)| if f.name.is_some() { f } else { p.clone() })
                .collect();
            let identities_complete = !slots.is_empty()
                && slots.iter().all(|slot| slot.name.is_some())
                && slots
                    .iter()
                    .enumerate()
                    .all(|(idx, slot)| slot.position == idx + 1);
            TeamRecognition {
                slots,
                player_count: fresh.player_count,
                max_controllable_avatars: fresh.max_controllable_avatars,
                is_host: fresh.is_host,
                identities_complete,
            }
        } else {
            fresh
        };
        if merged.slots.iter().any(|slot| slot.name.is_some()) {
            self.team = Some(merged.clone());
        }
        merged
    }

    /// 清空队伍缓存（换队、任务/配置组结束、重登等场景调用）。
    pub(crate) fn clear(&mut self) {
        self.hwnd = None;
        self.team = None;
    }
}

/// Long-lived visual context owned by one `CorePathingHost` instance.
#[derive(Debug)]
pub(crate) struct CombatVisionState {
    pub(crate) matcher: Option<CombatTemplateMatcher>,
    pub(crate) layout: Option<CombatLayout>,
    pub(crate) active_context: AvatarActiveCheckContext,
    pub(crate) last_team: Option<TeamRecognition>,
    pub(crate) enable_e_skill_classify: bool,
    /// 方案 A `MaskSink`：把 `Index*`/`arrow`/`avatar_roi`/`ocr_roi`/标签/出战/编号框刷新等写成 `MaskShape`。
    pub(crate) mask: Option<std::sync::Arc<bgi_mask::MaskDrawingBoard>>,
    failure_dumps: FailureDumpState,
}

impl CombatVisionState {
    pub(crate) fn new(enable_e_skill_classify: bool) -> Self {
        Self {
            matcher: None,
            layout: None,
            active_context: AvatarActiveCheckContext::default(),
            last_team: None,
            enable_e_skill_classify,
            mask: combat_debug_mask_enabled().then(global_mask_board),
            failure_dumps: FailureDumpState::default(),
        }
    }
}

use bgi_mask::MaskSink as _;

/// `PixelRect` → `MaskShape::Rect`.
fn mask_rect(r: PixelRect, stroke: Option<bgi_mask::Stroke>) -> bgi_mask::MaskShape {
    bgi_mask::MaskShape::Rect {
        bounds: bgi_mask::RectPx::new(r.x as f32, r.y as f32, r.width as f32, r.height as f32),
        stroke,
    }
}

const MASK_RED: bgi_mask::Stroke = bgi_mask::Stroke::new(bgi_mask::Rgba::RED, 2.0);
const MASK_GREEN: bgi_mask::Stroke = bgi_mask::Stroke::new(bgi_mask::Rgba::LIME_GREEN, 2.0);

/// 将头像分类器英文标签（自动剥离 `Costume` 后缀）映射为已知标准中文名。
fn map_classifier_label_to_name(label: &str) -> Result<String, String> {
    // C# strips the first Costume suffix before looking up nameEn.
    let name_en = label.split_once("Costume").map_or(label, |(base, _)| base);
    if name_en.is_empty() || name_en.eq_ignore_ascii_case("Unknown") {
        return Err(format!("unmapped nameEn={name_en}"));
    }
    let table = CombatAvatarTable::global();
    let name = table
        .standardize_english_name(name_en)
        .filter(|name| *name != "未知角色")
        .map(str::to_owned)
        .ok_or_else(|| format!("unmapped nameEn={name_en}"))?;
    if !table.is_known_avatar_name(&name) {
        return Err(format!(
            "mapped name is not known to CombatAvatarTable: {name}"
        ));
    }
    Ok(name)
}

pub(crate) fn avatar_identity_from_label(
    classification: &CombatClassification,
) -> Result<(String, f32), String> {
    let label = classification.label.as_str();
    let threshold = if label.starts_with("Qin") || label.contains("Costume") {
        QIN_OR_COSTUME_CONFIDENCE
    } else {
        CLASSIFY_CONFIDENCE
    };
    if !classification.confidence.is_finite() || classification.confidence < threshold {
        return Err(format!(
            "confidence={:.4} threshold={threshold:.2}",
            classification.confidence
        ));
    }
    let name = map_classifier_label_to_name(label)?;
    Ok((name, threshold))
}

/// 分类器高置信度未通过时的多级兜底解析：
/// 1. OCR 中文精确匹配（含别名）；
/// 2. 分类器 Top1 + OCR 子串交叉验证（任一方存在背景干扰/缺字但双方互相印证时采信）；
/// 3. OCR 唯一子串容错（缺字或多余噪点字，仅当全表唯一命中时采信）。
pub(crate) fn resolve_fallback_slot_identity(
    classification: Option<&CombatClassification>,
    ocr_text: Option<&str>,
    ocr_confidence: f64,
) -> Option<(String, f64, &'static str)> {
    let text = ocr_text?;
    let chinese = extract_chinese(text);
    if chinese.is_empty() {
        return None;
    }
    let table = CombatAvatarTable::global();
    let clamped_ocr_conf = if ocr_confidence.is_finite() {
        ocr_confidence.clamp(0.0, 1.0)
    } else {
        0.0
    };

    // 1. 精确匹配标准角色名（对齐 C# IsGenshinAvatarName；不走玩家脚本别名，避免如“神里绫人”缺字成“神里”时误判为“神里绫华”）
    if let Some(cfg) = table
        .get(&chinese)
        .filter(|cfg| cfg.name != "未知角色")
    {
        return Some((cfg.name.clone(), clamped_ocr_conf, "ocr_exact"));
    }

    if chinese.chars().count() < 2 {
        return None;
    }

    // 2. 分类器 Top1 + OCR 交叉验证（如分类器 Top1=Ineffa#0.43 + OCR="涅芙"）
    if let Some(cls) = classification
        && cls.confidence.is_finite()
        && cls.confidence >= CROSS_VERIFY_CLASSIFY_CONFIDENCE
        && let Ok(cls_name) = map_classifier_label_to_name(&cls.label)
        && (cls_name.contains(&chinese)
            || (cls_name.chars().count() >= 2 && chinese.contains(&cls_name)))
    {
        let merged_conf = f64::from(cls.confidence)
            .max(clamped_ocr_conf)
            .clamp(0.0, 1.0);
        return Some((cls_name, merged_conf, "cross_verified"));
    }

    // 3. OCR 唯一子串容错（仅全局唯一命中且 OCR 置信度达标时采信）
    if clamped_ocr_conf >= OCR_SUBSTRING_MIN_CONFIDENCE
        && let Some(name) = table.unique_substring_match(&chinese)
    {
        return Some((name.to_string(), clamped_ocr_conf, "ocr_unique_substring"));
    }

    None
}

fn e_state_from_label(label: &str, name_en: &str) -> (SkillCdState, &'static str) {
    if label
        .split_whitespace()
        .nth(1)
        .is_none_or(|part| !part.eq_ignore_ascii_case(name_en))
    {
        return (SkillCdState::Unknown, "avatar_mismatch");
    }
    let parts: Vec<&str> = label.split_whitespace().collect();
    if parts.len() < 4 {
        return (SkillCdState::Unknown, "malformed_label");
    }
    if !parts[2].eq_ignore_ascii_case("01") {
        return (SkillCdState::Cooldown, "non_01_code");
    }
    let lower = label.to_lowercase();
    // `nocd` contains `cd`; this order is required.
    if lower.contains("nocd") {
        (SkillCdState::Ready, "classifier_nocd")
    } else if lower.contains("cd") {
        (SkillCdState::Cooldown, "classifier_cd")
    } else {
        (SkillCdState::Unknown, "unknown_label")
    }
}

fn q_state_from_label(label: &str) -> (SkillCdState, &'static str) {
    let lower = label.to_lowercase();
    if lower.contains("cd 1") {
        (SkillCdState::Cooldown, "classifier_cd_1")
    } else if lower.contains("energy 1") && lower.contains("cd 0") {
        (SkillCdState::Ready, "classifier_energy_1_cd_0")
    } else if lower.contains("energy 0") && lower.contains("cd 0") {
        // 能量为空（含刚释放大招消耗能量、动画切入前）：明确未就绪，不能判成 Unknown
        (SkillCdState::Cooldown, "classifier_energy_0_cd_0")
    } else if lower.contains("energy h") && lower.contains("cd 0") {
        // 能量半满、无 CD：明确未就绪，不能判成 Unknown
        (SkillCdState::Cooldown, "classifier_energy_h_cd_0")
    } else {
        (SkillCdState::Unknown, "unknown_label")
    }
}

fn top_candidates(classification: &CombatClassification) -> String {
    classification
        .candidates
        .iter()
        .take(3)
        .map(|candidate| format!("{}#{:.4}", candidate.label, candidate.confidence))
        .collect::<Vec<_>>()
        .join(",")
}

fn save_combat_failure(
    host: &mut CorePathingHost,
    category: &str,
    state: &str,
    tag: &str,
    frame: ImageView<'_>,
    crop: Option<ImageView<'_>>,
) {
    if !host
        .combat_vision
        .failure_dumps
        .should_save(category, state)
    {
        return;
    }
    let mut saved = Vec::new();
    let mut errors = Vec::new();
    if let Some(crop) = crop {
        match crate::logging::save_failed_view(tag, crop) {
            Ok(path) => saved.push(path),
            Err(error) => errors.push(format!("crop: {error}")),
        }
    }
    match crate::logging::save_failed_view(&format!("{tag}_frame"), frame) {
        Ok(path) => saved.push(path),
        Err(error) => errors.push(format!("frame: {error}")),
    }
    let paths = saved
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(",");
    let suffix = if errors.is_empty() {
        format!(" saved={paths}")
    } else {
        format!(" saved={paths} save_errors={}", errors.join(";"))
    };
    FightIo::log(
        host,
        FightLogLevel::Warn,
        format!("[战斗视觉] 失败图 tag={tag} state={state}{suffix}"),
    );
}

pub(crate) fn record_combat_failure(host: &mut CorePathingHost, tag: &str, state: &str) {
    let frame = match host.capture_bgr_frame() {
        Ok(frame) => frame,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[战斗视觉] 失败图 tag={tag} 截图失败: {error}"),
            );
            return;
        }
    };
    let Ok(frame_view) = frame.as_image_view() else {
        return;
    };
    save_combat_failure(host, tag, state, tag, frame_view, None);
}

pub(crate) fn prepare_combat_vision(host: &mut CorePathingHost) -> Result<(), String> {
    let load_e = host.combat_vision.enable_e_skill_classify;
    {
        host.cv_ocr.prepare_combat_vision(load_e)?;
    }
    if host.combat_vision.matcher.is_none() {
        let matcher = CombatTemplateMatcher::new().map_err(|error| {
            let message = format!("[战斗视觉] 嵌入模板加载失败: {error}");
            FightIo::log(host, FightLogLevel::Error, message.clone());
            message
        })?;
        host.combat_vision.matcher = Some(matcher);
        FightIo::log(
            host,
            FightLogLevel::Debug,
            "[战斗视觉] 模板就绪 source=embedded count=7".to_string(),
        );
    }
    Ok(())
}

/// 优先复用已缓存队伍（对齐 C# `RunnerContext.GetCombatScenes`），未命中再执行视觉识别并写入缓存。
pub(crate) fn recognize_team_cached(
    host: &mut CorePathingHost,
    required_names: &[&str],
) -> Result<TeamRecognition, String> {
    if let Some(cached) = host
        .cv_ocr
        .cached_team_for_script(host.hwnd, required_names)
    {
        prepare_combat_vision(host)?;
        host.combat_vision.last_team = Some(cached.clone());
        FightIo::log(
            host,
            FightLogLevel::Debug,
            format!(
                "[队伍缓存] 复用已识别队伍: [{}]",
                cached.names().join(", ")
            ),
        );
        return Ok(cached);
    }
    recognize_team_with_retry(host)
}

/// Five captures at most, one second apart. Asset preparation errors are returned
/// immediately, before the first capture.
pub(crate) fn recognize_team_with_retry(
    host: &mut CorePathingHost,
) -> Result<TeamRecognition, String> {
    prepare_combat_vision(host)?;
    let mut last_error = String::new();
    for attempt in 0..5 {
        if FightIo::is_cancelled(host) {
            return Err("已取消".to_string());
        }
        match recognize_team_once(host, attempt + 1) {
            Ok(team) => {
                let merged = host.cv_ocr.update_team_cache(host.hwnd, team);
                host.combat_vision.active_context.reset();
                host.combat_vision.last_team = Some(merged.clone());
                return Ok(merged);
            }
            Err(error) => {
                last_error = error;
                if attempt < 4 {
                    FightIo::log(
                        host,
                        FightLogLevel::Warn,
                        format!(
                            "[队伍识别] attempt={} 失败，1 秒后重试: {last_error}",
                            attempt + 1
                        ),
                    );
                    PathingHost::sleep_ms(host, 1000);
                }
            }
        }
    }
    let message = format!("识别队伍角色失败（已重试 5 次）: {last_error}");
    FightIo::log(host, FightLogLevel::Error, message.clone());
    Err(message)
}

struct SlotObservation {
    avatar_roi: PixelRect,
    ocr_roi: Option<PixelRect>,
    classification: Option<CombatClassification>,
    classification_error: Option<String>,
    ocr_text: Option<String>,
    ocr_confidence: f64,
    ocr_error: Option<String>,
}

fn recognize_team_once(
    host: &mut CorePathingHost,
    attempt: usize,
) -> Result<TeamRecognition, String> {
    let frame = host.capture_bgr_frame()?;
    let frame_view = frame.as_image_view().map_err(|e| e.to_string())?;
    let width = frame.cols();
    let height = frame.rows();
    let scale = asset_scale(width, height);
    let matcher = host
        .combat_vision
        .matcher
        .as_ref()
        .expect("prepare_combat_vision loaded the matcher")
        .clone();
    let multiplayer = matcher
        .detect_multiplayer_view(frame_view)
        .map_err(|error| format!("联机检测失败: {error}"))?;
    let status = multiplayer.status;
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[联机检测] multiplayer={} host={} players={} max_control={} source={:?} p_matches={} attempt={attempt}",
            status.is_in_multi_game,
            status.is_host,
            status.player_count,
            status
                .max_control_avatar_count()
                .map_err(|error| error.to_string())?,
            multiplayer.source,
            multiplayer.p_matches.len()
        ),
    );
    let layout = matcher
        .discover_layout_or_fixed_view(frame_view, status, scale)
        .map_err(|error| format!("队伍布局识别失败: {error}"))?;
    if layout.source == LayoutSource::FixedFallback {
        FightIo::log(
            host,
            FightLogLevel::Warn,
            format!(
                "[队伍布局] 动态布局失败，使用固定布局 reason={}",
                layout.fallback_reason.as_deref().unwrap_or("unknown")
            ),
        );
    }
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[队伍布局] source={:?} slots={} index={:?} scores={:?} reconstructed={:?} arrow={:?} grass_dew={} scale={scale:.4} frame={width}x{height}",
            layout.source,
            layout.index_rects.len(),
            layout.index_rects,
            layout.index_scores,
            layout.reconstructed,
            layout.arrow,
            layout.grass_dew_offset_applied
        ),
    );
    let avatar_rois = layout.avatar_pixel_rois();
    let ocr_rois = layout.ocr_pixel_rois();
    if avatar_rois.is_empty() {
        return Err("队伍布局没有可控角色槽位".to_string());
    }

    let mut observations = Vec::with_capacity(avatar_rois.len());
    for (index, (&avatar_roi, &ocr_roi)) in avatar_rois.iter().zip(&ocr_rois).enumerate() {
        let Some(avatar_roi) = avatar_roi else {
            return Err(format!("槽位 {} 头像 ROI 无效", index + 1));
        };
        frame_view
            .subview(avatar_roi)
            .map_err(|error| format!("槽位 {} 头像 ROI 无效: {error}", index + 1))?;
        observations.push(SlotObservation {
            avatar_roi,
            ocr_roi,
            classification: None,
            classification_error: None,
            ocr_text: None,
            ocr_confidence: 0.0,
            ocr_error: None,
        });
    }

    {
        let cv = &host.cv_ocr;
        cv.with_combat_classifier(host.combat_vision.enable_e_skill_classify, |_| Ok(()))?;
        for (index, observation) in observations.iter_mut().enumerate() {
            let crop_view = frame_view
                .subview(observation.avatar_roi)
                .map_err(|error| format!("槽位 {} 头像 ROI 无效: {error}", index + 1))?;
            let accepted = match cv.with_combat_classifier(
                host.combat_vision.enable_e_skill_classify,
                |classifier| {
                    classifier
                        .classify_avatar_view(crop_view)
                        .map_err(|e| e.to_string())
                },
            ) {
                Ok(classification) => {
                    let accepted = avatar_identity_from_label(&classification).is_ok();
                    observation.classification = Some(classification);
                    accepted
                }
                Err(error) => {
                    observation.classification_error =
                        Some(format!("slot={} error={error}", index + 1));
                    false
                }
            };
            if accepted {
                continue;
            }
            let Some(ocr_roi) = observation.ocr_roi else {
                observation.ocr_error = Some(format!("slot={} ocr_roi 无效", index + 1));
                continue;
            };
            match cv.ocr_script_mat(&frame, Some(ocr_roi)) {
                Ok(result) => {
                    observation.ocr_confidence = result
                        .regions
                        .iter()
                        .map(|region| f64::from(region.score))
                        .fold(0.0_f64, f64::max);
                    observation.ocr_text = Some(result.text);
                }
                Err(error) => observation.ocr_error = Some(error),
            }
        }
    }

    let mut slots = Vec::with_capacity(observations.len());
    for (index, observation) in observations.into_iter().enumerate() {
        let position = index + 1;
        let classifier_result = observation
            .classification
            .as_ref()
            .map(avatar_identity_from_label)
            .transpose();
        let (slot, fallback_reason) = match classifier_result {
            Ok(Some((name, _))) => (
                TeamSlot {
                    position,
                    name: Some(name),
                    confidence: observation.classification.as_ref().unwrap().confidence as f64,
                    method: RecognitionMethod::AvatarClassifier,
                },
                None,
            ),
            Ok(None) => (TeamSlot::unknown(position), Some("not_classified".into())),
            Err(error) => {
                let reason = observation.classification_error.clone().unwrap_or(error);
                (TeamSlot::unknown(position), Some(reason))
            }
        };

        let candidates = observation
            .classification
            .as_ref()
            .map(top_candidates)
            .unwrap_or_else(|| "-".to_string());
        let raw_label = observation
            .classification
            .as_ref()
            .map(|value| value.label.as_str())
            .unwrap_or("-");
        let confidence = observation
            .classification
            .as_ref()
            .map_or(0.0, |value| value.confidence);
        FightIo::log(
            host,
            FightLogLevel::Debug,
            format!(
                "[队伍槽位] position={position} avatar_roi={:?} ocr_roi={:?} label={raw_label} confidence={confidence:.4} top3={candidates} raw_ocr={:?} ocr_confidence={:.4} ocr_error={:?} infer_error={:?}",
                observation.avatar_roi,
                observation.ocr_roi,
                observation.ocr_text,
                observation.ocr_confidence,
                observation.ocr_error,
                observation.classification_error
            ),
        );

        let mut slot = slot;
        let mut fallback_detail: Option<&'static str> = None;
        if let Some(reason) = fallback_reason {
            FightIo::log(
                host,
                FightLogLevel::Debug,
                format!("[队伍槽位] position={position} 分类不可用，回退 OCR reason={reason}"),
            );
            if let Some((name, conf, detail)) = resolve_fallback_slot_identity(
                observation.classification.as_ref(),
                observation.ocr_text.as_deref(),
                observation.ocr_confidence,
            ) {
                slot = TeamSlot {
                    position,
                    name: Some(name),
                    confidence: conf,
                    method: RecognitionMethod::Ocr,
                };
                fallback_detail = Some(detail);
            }
        }
        if slot.name.is_none() {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[队伍槽位] position={position} 身份未知 final=Unknown"),
            );
            let crop_view = frame_view.subview(observation.avatar_roi).ok();
            let failure_state = observation
                .classification
                .as_ref()
                .map_or("unknown", |cls| cls.label.as_str());
            save_combat_failure(
                host,
                &format!("team_slot_{position}_unknown"),
                failure_state,
                &format!("team_slot_{position}"),
                frame_view,
                crop_view,
            );
        } else {
            let detail_suffix = fallback_detail
                .map(|detail| format!(" detail={detail}"))
                .unwrap_or_default();
            FightIo::log(
                host,
                FightLogLevel::Debug,
                format!(
                    "[队伍槽位] position={position} name={} confidence={:.4} source={:?}{detail_suffix} final=Known",
                    slot.name.as_deref().unwrap_or("未知"),
                    slot.confidence,
                    slot.method
                ),
            );
        }
        slots.push(slot);
    }

    let identities_complete = !slots.is_empty()
        && slots.iter().all(|slot| slot.name.is_some())
        && slots
            .iter()
            .enumerate()
            .all(|(index, slot)| slot.position == index + 1);
    let max_controllable = status
        .max_control_avatar_count()
        .map_err(|error| error.to_string())?;
    let team = TeamRecognition {
        slots,
        player_count: status.player_count as usize,
        max_controllable_avatars: max_controllable as usize,
        is_host: status.is_host,
        identities_complete,
    };
    // 方案 A：写 `MaskShape` 到 `MaskSink`（Recognition 组；`show_recognition`/`OverrideRecognitionStroke` 控制）
    host.combat_vision.layout = Some(layout);
    {
        let mask = host.combat_vision.mask.clone();
        if let Some(m) = mask {
            if let Some(layout) = host.combat_vision.layout.as_ref() {
                let mut layout_shapes: Vec<bgi_mask::MaskShape> = Vec::new();
                for r in layout.index_pixel_rects().into_iter().flatten() {
                    layout_shapes.push(mask_rect(r, Some(MASK_RED)));
                }
                for r in layout.avatar_pixel_rois().into_iter().flatten() {
                    layout_shapes.push(mask_rect(r, Some(MASK_GREEN)));
                }
                for r in layout.ocr_pixel_rois().into_iter().flatten() {
                    layout_shapes.push(mask_rect(r, Some(MASK_GREEN)));
                }
                if let Some(arrow) = &layout.arrow {
                    let r = arrow.rect;
                    if r.x >= 0 && r.y >= 0 && r.width > 0 && r.height > 0 {
                        layout_shapes.push(mask_rect(
                            PixelRect::new(r.x as u32, r.y as u32, r.width as u32, r.height as u32),
                            Some(MASK_GREEN),
                        ));
                    }
                }
                m.set(
                    bgi_mask::MaskGroup::recognition("combat.layout")
                        .with_z_index(crate::overlay_features::Z_COMBAT),
                    layout_shapes,
                );

                let team_shapes: Vec<bgi_mask::MaskShape> = team
                    .slots
                    .iter()
                    .map(|slot| bgi_mask::MaskShape::Text {
                        text: format!(
                            "{}:{}:{:?}",
                            slot.position,
                            slot.name.as_deref().unwrap_or("Unknown"),
                            slot.method
                        ),
                        origin: bgi_mask::Pt::new(8.0, 8.0 + (slot.position as f32 - 1.0) * 28.0),
                        style: None,
                    })
                    .collect();
                m.set(
                    bgi_mask::MaskGroup::recognition("combat.team")
                        .with_z_index(crate::overlay_features::Z_COMBAT),
                    team_shapes,
                );
            }
        }
    }
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[队伍识别] final players={} host={} max_control={max_controllable} identities_complete={identities_complete} slots=[{}]",
            team.player_count,
            team.is_host,
            team.slots
                .iter()
                .map(|slot| format!(
                    "{}:{}:{:?}",
                    slot.position,
                    slot.name.as_deref().unwrap_or("Unknown"),
                    slot.method
                ))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    );
    Ok(team)
}

pub(crate) fn active_avatar_index(host: &mut CorePathingHost) -> i32 {
    let frame = match host.capture_bgr_frame() {
        Ok(frame) => frame,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[当前角色] 截图失败 code=-1 error={error}"),
            );
            return -1;
        }
    };
    let gray = match frame.to_gray() {
        Ok(gray) => gray,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[当前角色] 灰度转换失败 code=-1 error={error}"),
            );
            return -1;
        }
    };
    let Ok(frame_view) = frame.as_image_view() else {
        return -1;
    };
    let Ok(gray_view) = gray.as_image_view() else {
        return -1;
    };
    let scale = asset_scale(frame.cols(), frame.rows());
    let matcher = match host.combat_vision.matcher.as_ref() {
        Some(matcher) => matcher.clone(),
        None => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                "[当前角色] 模板未准备 code=-1".to_string(),
            );
            return -1;
        }
    };
    if host.combat_vision.layout.is_none() {
        let status = match matcher.detect_multiplayer_view(frame_view) {
            Ok(detection) => detection.status,
            Err(error) => {
                FightIo::log(
                    host,
                    FightLogLevel::Warn,
                    format!("[当前角色] 无布局且联机检测失败 code=-1 error={error}"),
                );
                return -1;
            }
        };
        match matcher.discover_layout_or_fixed_view(frame_view, status, scale) {
            Ok(layout) => host.combat_vision.layout = Some(layout),
            Err(error) => {
                FightIo::log(
                    host,
                    FightLogLevel::Warn,
                    format!("[当前角色] 无布局且布局发现失败 code=-1 error={error}"),
                );
                return -1;
            }
        }
    }
    let layout = host
        .combat_vision
        .layout
        .as_ref()
        .expect("layout discovered");
    let result = match matcher.detect_active_avatar_view(
        gray_view,
        &layout.index_rects,
        scale,
        &mut host.combat_vision.active_context,
    ) {
        Ok(result) => result,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[当前角色] 检测失败 code=-1 error={error}"),
            );
            return -1;
        }
    };
    // 方案 A：`[当前角色]` shapes（出战槽位 + 箭头）
    if let Some(m) = host.combat_vision.mask.clone() {
        let mut shapes = Vec::new();
        if let Some(idx) = result.detection.index {
            if let Some(Some(r)) = layout.index_pixel_rects().get(usize::from(idx) - 1) {
                shapes.push(mask_rect(*r, Some(MASK_GREEN)));
            }
        }
        if let Some(arrow) = result.detection.arrow {
            let r = arrow.rect;
            if r.x >= 0 && r.y >= 0 && r.width > 0 && r.height > 0 {
                shapes.push(mask_rect(
                    PixelRect::new(r.x as u32, r.y as u32, r.width as u32, r.height as u32),
                    Some(MASK_GREEN),
                ));
            }
        }
        m.set(
            bgi_mask::MaskGroup::recognition("combat.active")
                .with_z_index(crate::overlay_features::Z_COMBAT),
            shapes,
        );
    }
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[当前角色] method={:?} evidence={:?} votes={:?} arrow={:?} arrow_counts={:?} failed_count={} layout={:?}",
            result.detection.method,
            result.detection.evidence,
            result.detection.votes,
            result.detection.arrow,
            result.context.active_index_by_arrow_count,
            result.context.total_check_failed_count,
            layout.source
        ),
    );
    if result.code > 0 {
        FightIo::log(
            host,
            FightLogLevel::Debug,
            format!(
                "[当前角色] final index={} method={:?}",
                result.code, result.detection.method
            ),
        );
        return result.code;
    }
    if result.code == -2 {
        FightIo::log(
            host,
            FightLogLevel::Debug,
            "[当前角色] final code=-2 method=ArrowPending 无输入重试".to_string(),
        );
        return result.code;
    }

    let failed_count = result.context.total_check_failed_count;
    let level = if failed_count >= 3 {
        FightLogLevel::Error
    } else {
        FightLogLevel::Warn
    };
    FightIo::log(
        host,
        level,
        format!(
            "[当前角色] final code=-1 method={:?} failed_count={failed_count}",
            result.detection.method
        ),
    );
    let expected = host
        .combat_vision
        .last_team
        .as_ref()
        .map_or(0, |team| team.slots.len());
    let observed = host
        .combat_vision
        .layout
        .as_ref()
        .map_or(0, |layout| layout.index_rects.len());
    if index_rect_refresh_eligible(result.context.total_check_failed_count, observed, expected) {
        save_combat_failure(
            host,
            "layout_refresh",
            &format!("failed_{}", result.context.total_check_failed_count),
            "layout_refresh",
            frame_view,
            None,
        );
        let status = match matcher.detect_multiplayer_view(frame_view) {
            Ok(detection) => detection.status,
            Err(error) => {
                FightIo::log(
                    host,
                    FightLogLevel::Warn,
                    format!("[编号框刷新] 联机检测失败: {error}"),
                );
                return -1;
            }
        };
        match matcher.discover_dynamic_layout_view(gray_view, status, scale) {
            Ok(dynamic) => {
                let (level, message) = {
                    let layout = host.combat_vision.layout.as_mut().expect("layout exists");
                    match refresh_index_rects(&mut layout.index_rects, &dynamic) {
                        Ok(refresh) if refresh.accepted => {
                            layout.avatar_rois = layout
                                .index_rects
                                .iter()
                                .map(|rect| avatar_side_icon_rect(*rect, scale))
                                .collect::<Result<Vec<_>, _>>()
                                .unwrap_or_default();
                            layout.ocr_rois = layout
                                .index_rects
                                .iter()
                                .map(|rect| avatar_ocr_rect(*rect, scale))
                                .collect::<Result<Vec<_>, _>>()
                                .unwrap_or_default();
                            layout.source = dynamic.source;
                            layout.index_scores = dynamic.index_scores;
                            layout.reconstructed = dynamic.reconstructed;
                            layout.arrow = dynamic.arrow;
                            layout.grass_dew_offset_applied = false;
                            layout.fallback_reason = None;
                            host.combat_vision
                                .active_context
                                .reset_failures_after_success_or_refresh();
                            (
                                FightLogLevel::Debug,
                                format!(
                                    "[编号框刷新] accepted=true slots={} source={:?} previous={:?} replacement={:?}",
                                    layout.index_rects.len(),
                                    layout.source,
                                    refresh.previous,
                                    refresh.replacement
                                ),
                            )
                        }
                        Ok(refresh) => (
                            FightLogLevel::Warn,
                            format!("[编号框刷新] accepted=false reason={:?}", refresh.reason),
                        ),
                        Err(error) => (
                            FightLogLevel::Warn,
                            format!("[编号框刷新] 更新失败: {error}"),
                        ),
                    }
                };
                FightIo::log(host, level, message);
            }
            Err(error) => FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[编号框刷新] 动态发现失败: {error}"),
            ),
        }
    } else {
        save_combat_failure(
            host,
            "active_unknown",
            &format!("{:?}", result.detection.method),
            "active_unknown",
            frame_view,
            None,
        );
    }
    -1
}

pub(crate) fn has_any_index_rect(host: &mut CorePathingHost) -> bool {
    let frame = match host.capture_bgr_frame() {
        Ok(frame) => frame,
        Err(_) => return false,
    };
    let gray = match frame.to_gray() {
        Ok(gray) => gray,
        Err(_) => return false,
    };
    let Ok(frame_view) = frame.as_image_view() else {
        return false;
    };
    let Ok(gray_view) = gray.as_image_view() else {
        return false;
    };
    let scale = asset_scale(frame.cols(), frame.rows());
    let matcher = match host.combat_vision.matcher.as_ref() {
        Some(matcher) => matcher.clone(),
        None => return false,
    };
    if host.combat_vision.layout.is_none() {
        let status = match matcher.detect_multiplayer_view(frame_view) {
            Ok(detection) => detection.status,
            Err(_) => return false,
        };
        match matcher.discover_layout_or_fixed_view(frame_view, status, scale) {
            Ok(layout) => host.combat_vision.layout = Some(layout),
            Err(_) => return false,
        }
    }
    let found = host.combat_vision.layout.as_ref().is_some_and(|layout| {
        layout.index_pixel_rects().into_iter().flatten().any(|rect| {
            gray_view
                .subview(rect)
                .ok()
                .and_then(|view| is_white_rect_view(view).ok())
                .unwrap_or(false)
        })
    });
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!("[编号框存在性] final={found}"),
    );
    found
}

fn readiness_unknown(
    host: &mut CorePathingHost,
    skill: &str,
    reason: &str,
    frame: ImageView<'_>,
    crop: Option<ImageView<'_>>,
    classification: Option<&CombatClassification>,
) -> SkillCdState {
    let state = classification.map_or_else(
        || reason.to_string(),
        |value| format!("{}:{:.4}", value.label, value.confidence),
    );
    FightIo::log(
        host,
        FightLogLevel::Warn,
        format!("[技能就绪] skill={skill} final=Unknown reason={reason} evidence={state}"),
    );
    save_combat_failure(
        host,
        &format!("readiness_unknown_{skill}"),
        &state,
        &format!("readiness_unknown_{skill}"),
        frame,
        crop,
    );
    SkillCdState::Unknown
}

pub(crate) fn read_e_skill_state(
    host: &mut CorePathingHost,
    config: &CombatAvatar,
) -> Option<ESkillReadiness> {
    if !host.combat_vision.enable_e_skill_classify {
        return None;
    }
    let frame = match host.capture_bgr_frame() {
        Ok(frame) => frame,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=E final=Unknown reason=capture error={error}"),
            );
            return Some(ESkillReadiness::unknown());
        }
    };
    let Ok(frame_view) = frame.as_image_view() else {
        return Some(ESkillReadiness::unknown());
    };
    let rois = match combat_rois_pixel(
        frame.cols(),
        frame.rows(),
        asset_scale(frame.cols(), frame.rows()),
    ) {
        Ok(rois) => rois,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=E final=Unknown reason=roi error={error}"),
            );
            return Some(ESkillReadiness::unknown());
        }
    };
    let crop_view = match frame_view.subview(rois.e_classify) {
        Ok(crop) => crop,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=E final=Unknown reason=crop error={error}"),
            );
            return Some(ESkillReadiness::unknown());
        }
    };
    let (classification, cd_seconds) = {
        let cv = &host.cv_ocr;
        let classification = match cv.with_combat_classifier(true, |classifier| {
            classifier
                .classify_e_view(crop_view)
                .map_err(|error| format!("[技能就绪] skill=E 推理失败: {error}"))
        }) {
            Ok(classification) => classification,
            Err(error) => {
                FightIo::log(host, FightLogLevel::Error, error);
                return Some(ESkillReadiness::unknown());
            }
        };
        let mut cd_seconds = None;
        if classification.confidence.is_finite()
            && classification.confidence > CLASSIFY_CONFIDENCE
            && e_state_from_label(&classification.label, &config.name_en).0
                == SkillCdState::Cooldown
        {
            // Prepare the OCR image lazily only when the classifier reports Cooldown.
            let cd_image = hsv_white_mask_view(frame_view, rois.e_cooldown)
                .ok()
                .and_then(|mask| mask.cvt_color(color_code::GRAY2BGR).ok());
            if let Some(cd_view) = cd_image.as_ref().and_then(|img| img.as_image_view().ok()) {
                cd_seconds = cv
                    .ocr_rec_only_view(cd_view)
                    .ok()
                    .and_then(|result| try_parse_double(&result.text))
                    .filter(|cd| *cd > 0.0 && *cd <= config.skill_cd);
            }
        }
        (classification, cd_seconds)
    };
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[技能就绪] skill=E avatar={} name_en={} roi={:?} cd_roi={:?} label={} confidence={:.4} top3={} ocr_cd={:?}",
            config.name,
            config.name_en,
            rois.e_classify,
            rois.e_cooldown,
            classification.label,
            classification.confidence,
            top_candidates(&classification),
            cd_seconds
        ),
    );
    if !classification.confidence.is_finite() || classification.confidence <= CLASSIFY_CONFIDENCE {
        return Some(ESkillReadiness {
            state: readiness_unknown(
                host,
                "E",
                "low_confidence",
                frame_view,
                Some(crop_view),
                Some(&classification),
            ),
            cd_seconds: None,
        });
    }
    let (state, source) = e_state_from_label(&classification.label, &config.name_en);
    if state == SkillCdState::Unknown {
        return Some(ESkillReadiness {
            state: readiness_unknown(
                host,
                "E",
                source,
                frame_view,
                Some(crop_view),
                Some(&classification),
            ),
            cd_seconds: None,
        });
    }
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[技能就绪] skill=E avatar={} final={state:?} source={source} label={} confidence={:.4} cd={:?}",
            config.name, classification.label, classification.confidence, cd_seconds
        ),
    );
    Some(ESkillReadiness {
        state,
        cd_seconds: (state == SkillCdState::Cooldown)
            .then_some(cd_seconds)
            .flatten(),
    })
}

pub(crate) fn burst_state(host: &mut CorePathingHost) -> SkillCdState {
    let frame = match host.capture_bgr_frame() {
        Ok(frame) => frame,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=Q final=Unknown reason=capture error={error}"),
            );
            return SkillCdState::Unknown;
        }
    };
    let Ok(frame_view) = frame.as_image_view() else {
        return SkillCdState::Unknown;
    };
    let rois = match combat_rois_pixel(
        frame.cols(),
        frame.rows(),
        asset_scale(frame.cols(), frame.rows()),
    ) {
        Ok(rois) => rois,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=Q final=Unknown reason=roi error={error}"),
            );
            return SkillCdState::Unknown;
        }
    };
    let crop_view = match frame_view.subview(rois.q_classify) {
        Ok(crop) => crop,
        Err(error) => {
            FightIo::log(
                host,
                FightLogLevel::Warn,
                format!("[技能就绪] skill=Q final=Unknown reason=crop error={error}"),
            );
            return SkillCdState::Unknown;
        }
    };
    let classification = {
        let cv = &host.cv_ocr;
        match cv.with_combat_classifier(
            host.combat_vision.enable_e_skill_classify,
            |classifier| {
                classifier
                    .classify_q_view(crop_view)
                    .map_err(|error| format!("[技能就绪] skill=Q 推理失败: {error}"))
            },
        ) {
            Ok(classification) => Some(classification),
            Err(error) => {
                FightIo::log(host, FightLogLevel::Error, error);
                None
            }
        }
    };
    let Some(classification) = classification else {
        return readiness_unknown(host, "Q", "inference", frame_view, Some(crop_view), None);
    };
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[技能就绪] skill=Q roi={:?} label={} confidence={:.4} top3={}",
            rois.q_classify,
            classification.label,
            classification.confidence,
            top_candidates(&classification)
        ),
    );
    if !classification.confidence.is_finite() || classification.confidence <= CLASSIFY_CONFIDENCE {
        return readiness_unknown(
            host,
            "Q",
            "low_confidence",
            frame_view,
            Some(crop_view),
            Some(&classification),
        );
    }
    let (state, source) = q_state_from_label(&classification.label);
    if state == SkillCdState::Unknown {
        return readiness_unknown(
            host,
            "Q",
            source,
            frame_view,
            Some(crop_view),
            Some(&classification),
        );
    }
    FightIo::log(
        host,
        FightLogLevel::Debug,
        format!(
            "[技能就绪] skill=Q final={state:?} source={source} label={} confidence={:.4}",
            classification.label, classification.confidence
        ),
    );
    state
}

/// Best-effort non-combat callers keep known slots without renumbering them.
pub(crate) fn avatars_from_team(team: &TeamRecognition) -> Vec<Avatar> {
    team.slots
        .iter()
        .filter_map(|slot| {
            slot.name
                .as_ref()
                .map(|name| Avatar::new(name.clone(), slot.position, -1.0))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn classification(label: &str, confidence: f32) -> CombatClassification {
        CombatClassification {
            label: label.to_string(),
            confidence,
            candidates: Vec::new(),
        }
    }

    #[test]
    fn avatar_thresholds_costume_qin_and_unknown_mapping_are_explicit() {
        assert!(avatar_identity_from_label(&classification("Ayaka", 0.69)).is_err());
        assert!(avatar_identity_from_label(&classification("Ayaka", 0.70)).is_ok());
        assert!(avatar_identity_from_label(&classification("Qin", 0.51)).is_ok());
        assert!(avatar_identity_from_label(&classification("AyakaCostume", 0.51)).is_ok());
        assert!(avatar_identity_from_label(&classification("NotAnAvatar", 0.99)).is_err());
        assert!(avatar_identity_from_label(&classification("Unknown", 0.99)).is_err());
    }

    #[test]
    fn fallback_identity_cross_verifies_and_uses_unique_substring() {
        // 真实故障场景：分类器 Top1 命中但受背景干扰低于 0.70，OCR 缺首字 "涅芙"
        let ineffa = classification("Ineffa", 0.4303);
        let res = resolve_fallback_slot_identity(Some(&ineffa), Some("涅芙"), 0.77);
        assert_eq!(res, Some(("伊涅芙".to_string(), 0.77, "cross_verified")));

        // 交叉验证可消解单独 OCR 有歧义的片段（"神里" + Ayaka/Ayato -> 各自对应角色）
        let ayaka = classification("Ayaka", 0.35);
        let res = resolve_fallback_slot_identity(Some(&ayaka), Some("神里"), 0.80);
        assert_eq!(res, Some(("神里绫华".to_string(), 0.80, "cross_verified")));
        let ayato = classification("Ayato", 0.35);
        let res = resolve_fallback_slot_identity(Some(&ayato), Some("神里"), 0.80);
        assert_eq!(res, Some(("神里绫人".to_string(), 0.80, "cross_verified")));

        // 分类器猜错时，OCR 唯一子串仍可救回
        let wrong_cls = classification("Mualani", 0.40);
        let res = resolve_fallback_slot_identity(Some(&wrong_cls), Some("涅芙"), 0.77);
        assert_eq!(
            res,
            Some(("伊涅芙".to_string(), 0.77, "ocr_unique_substring"))
        );

        // 分类器猜错且 OCR 片段有歧义时，必须拒绝
        let res = resolve_fallback_slot_identity(Some(&wrong_cls), Some("神里"), 0.90);
        assert_eq!(res, None);

        // 单字角色通过精确 OCR 匹配
        let res = resolve_fallback_slot_identity(Some(&wrong_cls), Some("琴"), 0.80);
        assert_eq!(res, Some(("琴".to_string(), 0.80, "ocr_exact")));

        // 分类器和 OCR 置信度都过低时拒绝
        let weak_cls = classification("Ineffa", 0.10);
        let res = resolve_fallback_slot_identity(Some(&weak_cls), Some("涅芙"), 0.30);
        assert_eq!(res, None);
    }

    #[test]
    fn e_label_contract_checks_identity_code_and_nocd_order() {
        assert_eq!(
            e_state_from_label("S Arlecchino 01 nocd", "Arlecchino"),
            (SkillCdState::Ready, "classifier_nocd")
        );
        assert_eq!(
            e_state_from_label("S Arlecchino 02 nocd", "Arlecchino"),
            (SkillCdState::Cooldown, "non_01_code")
        );
        assert_eq!(
            e_state_from_label("S Arlecchino 01 cd", "Arlecchino"),
            (SkillCdState::Cooldown, "classifier_cd")
        );
        assert_eq!(
            e_state_from_label("S Ayaka 01 nocd", "Arlecchino").0,
            SkillCdState::Unknown
        );
    }

    #[test]
    fn q_label_contract_covers_all_six_classifier_labels_and_rejects_unknown() {
        assert_eq!(
            q_state_from_label("energy 1 cd 0"),
            (SkillCdState::Ready, "classifier_energy_1_cd_0")
        );
        assert_eq!(
            q_state_from_label("energy 1 cd 1"),
            (SkillCdState::Cooldown, "classifier_cd_1")
        );
        assert_eq!(
            q_state_from_label("energy h cd 1"),
            (SkillCdState::Cooldown, "classifier_cd_1")
        );
        assert_eq!(
            q_state_from_label("energy 0 cd 1"),
            (SkillCdState::Cooldown, "classifier_cd_1")
        );
        assert_eq!(
            q_state_from_label("energy 0 cd 0"),
            (SkillCdState::Cooldown, "classifier_energy_0_cd_0")
        );
        assert_eq!(
            q_state_from_label("energy h cd 0"),
            (SkillCdState::Cooldown, "classifier_energy_h_cd_0")
        );
        assert_eq!(q_state_from_label("unexpected").0, SkillCdState::Unknown);
    }

    #[test]
    fn team_recognition_cache_reuses_complete_team_merges_partial_and_invalidates() {
        let mut cache = TeamRecognitionCache::default();
        assert!(cache.get_for_script(100, &["钟离"]).is_none());

        // 首次仅识别出 3 个槽位（2 号位缺失）
        let mut partial1 = TeamRecognition::from_names(&["钟离", "", "班尼特", "香菱"]);
        assert!(!partial1.identities_complete);
        let stored1 = cache.store_merged(100, partial1.clone());
        assert!(!stored1.identities_complete);
        // 已知角色可直接命中缓存，避免重复识图
        assert!(cache.get_for_script(100, &["钟离"]).is_some());
        // 未出现在部分缓存中的角色触发补识别
        assert!(cache.get_for_script(100, &["枫原万叶"]).is_none());
        // 空需求列表（如无前缀技能）在部分缓存下不命中，需继续补全
        assert!(cache.get_for_script(100, &[]).is_none());

        // 第二次识别出 2 号位（3 号位缺失），合并后自动补全为完整 4 人队
        let partial2 = TeamRecognition::from_names(&["钟离", "枫原万叶", "", "香菱"]);
        let merged = cache.store_merged(100, partial2);
        assert!(merged.identities_complete);
        assert_eq!(
            merged.names(),
            vec!["钟离", "枫原万叶", "班尼特", "香菱"]
        );

        // 全部 4 人识别完毕后，即使查询不在队内的角色也直接命中缓存（不再重复 OCR）
        let hit = cache.get_for_script(100, &["玛薇卡"]).expect("complete team hits");
        assert_eq!(hit.names(), vec!["钟离", "枫原万叶", "班尼特", "香菱"]);
        assert!(cache.get_for_script(100, &[]).is_some());

        // 不同窗口 hwnd 隔离
        assert!(cache.get_for_script(200, &["钟离"]).is_none());

        // 新识别结果出现槽位冲突（已换队）时直接覆盖，不混入旧队伍角色
        partial1 = TeamRecognition::from_names(&["纳西妲", "", "久岐忍", "行秋"]);
        let replaced = cache.store_merged(100, partial1);
        assert!(!replaced.identities_complete);
        assert_eq!(replaced.names(), vec!["纳西妲", "久岐忍", "行秋"]);
        assert!(cache.get_for_script(100, &["钟离"]).is_none());

        // 清空缓存后立即失效
        cache.clear();
        assert!(cache.get_for_script(100, &["纳西妲"]).is_none());
    }
}
