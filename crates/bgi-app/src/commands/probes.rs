#[allow(unused_imports)]
use super::*;

const WEAPON_RETRY_DELAY: Duration = Duration::from_millis(200);
const TALENT_RETRY_DELAY: Duration = Duration::from_millis(200);
const CHARACTER_ATTRIBUTE_RETRY_DELAY: Duration = Duration::from_millis(200);

pub(super) fn weapon_probe_result(
    seq: u64,
    attempts: usize,
    state: WeaponRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, ocr_text) = match state {
        WeaponRecognitionState::Ready(details) => (
            "武器详情（三次稳定识别）".to_string(),
            format!(
                "名称：{}\n当前等级：{}\n等级上限：{}\n采样次数：{attempts}",
                details.name, details.level, details.level_limit
            ),
        ),
        WeaponRecognitionState::Pending | WeaponRecognitionState::Failed => (
            format!("武器详情（{attempts} 次采样未稳定）"),
            "未获得稳定结果。\n请手动停在武器详情页；名称和等级区域的所有 OCR 置信度必须 ≥ 0.90。\n本测试不点击、不升级、不分解。".to_string(),
        ),
    };
    CvDebugResult {
        updated_seq: seq,
        source_label,
        game_x: None,
        game_y: None,
        match_confidence: None,
        floor: None,
        camera_angle: None,
        camera_confidence: None,
        character_angle: None,
        ocr_text: Some(ocr_text),
        elapsed_ms: Some(elapsed_ms),
    }
}

pub(super) async fn run_weapon_probe(
    snapshot: &UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<CvOcrServices>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = WeaponRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let result = capture_raw_frame(snapshot, capturer, pool, core);
            release_idle_capturer(snapshot, capturer, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试武器详情识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let guard = &cv;
            guard.detect_weapon_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        let state = stability.observe(sample);
        if state != WeaponRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < WEAPON_MAX_OCR_ATTEMPTS {
            tokio::time::sleep(WEAPON_RETRY_DELAY).await;
        }
    };
    Ok(weapon_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

pub(super) fn talent_probe_result(
    seq: u64,
    attempts: usize,
    state: TalentRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, ocr_text) = match state {
        TalentRecognitionState::Ready(details) => (
            "天赋详情（三次稳定识别）".to_string(),
            format!(
                "天赋类型：{}\n显示等级：{}\n天赋等级+3：{}\n采样次数：{attempts}",
                details.talent_type.label(),
                details.level,
                if details.has_bonus { "是" } else { "否" }
            ),
        ),
        TalentRecognitionState::Pending | TalentRecognitionState::Failed => (
            format!("天赋详情（{attempts} 次采样未稳定）"),
            "未获得稳定结果。\n请手动停在天赋详情页；“天赋介绍”、类型和等级区域的所有 OCR 置信度必须 ≥ 0.90。\n加成区域应为空，或明确显示“天赋等级+3”；异常非空文本会拒绝结果。\n本测试不点击、不切换天赋、不升级。".to_string(),
        ),
    };
    CvDebugResult {
        updated_seq: seq,
        source_label,
        game_x: None,
        game_y: None,
        match_confidence: None,
        floor: None,
        camera_angle: None,
        camera_confidence: None,
        character_angle: None,
        ocr_text: Some(ocr_text),
        elapsed_ms: Some(elapsed_ms),
    }
}

pub(super) async fn run_talent_probe(
    snapshot: &UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<CvOcrServices>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = TalentRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let result = capture_raw_frame(snapshot, capturer, pool, core);
            release_idle_capturer(snapshot, capturer, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试天赋详情识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let guard = &cv;
            guard.detect_talent_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        let state = stability.observe(sample);
        if state != TalentRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < TALENT_MAX_OCR_ATTEMPTS {
            tokio::time::sleep(TALENT_RETRY_DELAY).await;
        }
    };
    Ok(talent_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

pub(super) fn character_attribute_probe_result(
    seq: u64,
    attempts: usize,
    state: CharacterAttributeRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, ocr_text) = match state {
        CharacterAttributeRecognitionState::Ready(details) => (
            "角色属性（三次稳定识别）".to_string(),
            format!(
                "当前等级：{}\n等级上限：{}\n采样次数：{attempts}",
                details.level, details.level_limit
            ),
        ),
        CharacterAttributeRecognitionState::Pending | CharacterAttributeRecognitionState::Failed => (
            format!("角色属性（{attempts} 次采样未稳定）"),
            "未获得稳定结果。\n请手动停在角色属性页；等级区域需连续 3 次识别出相同的「当前等级/等级上限」。\n本测试不点击、不切换角色、不升级。".to_string(),
        ),
    };
    CvDebugResult {
        updated_seq: seq,
        source_label,
        game_x: None,
        game_y: None,
        match_confidence: None,
        floor: None,
        camera_angle: None,
        camera_confidence: None,
        character_angle: None,
        ocr_text: Some(ocr_text),
        elapsed_ms: Some(elapsed_ms),
    }
}

pub(super) async fn run_character_attribute_probe(
    snapshot: &UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<CvOcrServices>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = CharacterAttributeRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let result = capture_raw_frame(snapshot, capturer, pool, core);
            release_idle_capturer(snapshot, capturer, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试角色属性识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let guard = &cv;
            guard.detect_character_attribute_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        let state = stability.observe(sample);
        if state != CharacterAttributeRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < CHARACTER_ATTRIBUTE_MAX_OCR_ATTEMPTS {
            tokio::time::sleep(CHARACTER_ATTRIBUTE_RETRY_DELAY).await;
        }
    };
    Ok(character_attribute_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

