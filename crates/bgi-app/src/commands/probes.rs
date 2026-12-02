#[allow(unused_imports)]
use super::*;

pub(super) async fn run_cv_probe<F>(
    snapshot: &UiSnapshot,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
    op: F,
) -> Result<CvDebugResult, String>
where
    F: FnOnce(&mut CvOcrServices, &[u8], u32, u32, bool, u64) -> Result<CvDebugResult, String>
        + Send
        + 'static,
{
    ensure_task_inactive(snapshot)?;
    let captured = {
        let mut cap_guard = capturer.lock().unwrap();
        let res = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
        release_idle_capturer(snapshot, &mut cap_guard, core);
        res
    };
    let Some(frame) = captured? else {
        return Err("当前帧尚未就绪".to_string());
    };
    *dbg_seq += 1;
    let seq = *dbg_seq;
    let cv = cv_ocr.clone();
    tokio::task::spawn_blocking(move || {
        let mut guard = cv.lock().unwrap();
        op(
            &mut guard,
            frame.data.as_slice(),
            frame.width,
            frame.height,
            frame.format.is_bgr24(),
            seq,
        )
    })
    .await
    .map_err(|e| e.to_string())?
}

const WEAPON_RETRY_DELAY: Duration = Duration::from_millis(200);
const TALENT_RETRY_DELAY: Duration = Duration::from_millis(200);
const CHARACTER_ATTRIBUTE_RETRY_DELAY: Duration = Duration::from_millis(200);
const REWARD_RESULT_RETRY_DELAY: Duration = Duration::from_millis(200);
const EXPEDITION_RETRY_DELAY: Duration = Duration::from_millis(200);
const MINING_RETRY_DELAY: Duration = Duration::from_millis(200);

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
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = WeaponRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试武器详情识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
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
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = TalentRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试天赋详情识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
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
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = CharacterAttributeRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试角色属性识别".to_string());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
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

pub(super) fn reward_result_probe_result(
    seq: u64,
    attempts: usize,
    state: RewardResultRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, ocr_text) = match state {
        RewardResultRecognitionState::Ready(page) => {
            let mut lines = vec![format!("卡片数量：{}", page.0.len()), format!("采样次数：{attempts}")];
            for (index, card) in page.0.iter().enumerate() {
                lines.push(format!(
                    "#{}：{} × {}",
                    index + 1,
                    card.identity.as_ref().map_or("未知名称", |item| item.name.as_str()),
                    card.count.map_or_else(|| "未知".into(), |count| count.to_string())
                ));
            }
            ("奖励结果页（三次稳定识别）".into(), lines.join("\n"))
        }
        RewardResultRecognitionState::Pending | RewardResultRecognitionState::Failed => (
            format!("奖励结果页（{attempts} 次采样未稳定）"),
            "未获得稳定结果。\n请手动停在 1920×1080 奖励结果页；卡片名称必须由 ItemV2 可靠识别，数量 OCR 置信度必须 ≥ 0.90。\n数量无法严格识别时显示“未知”，绝不默认按 1 累计。\n本测试不点击、不翻页、不领取、不按 ESC。".into(),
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

pub(super) async fn run_reward_result_probe(
    snapshot: &UiSnapshot,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = RewardResultRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试奖励结果页识别".into());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
            guard.detect_reward_result_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        let state = stability.observe(sample);
        if state != RewardResultRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < REWARD_RESULT_MAX_ATTEMPTS {
            tokio::time::sleep(REWARD_RESULT_RETRY_DELAY).await;
        }
    };
    Ok(reward_result_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

pub(super) fn expedition_probe_result(
    seq: u64,
    attempts: usize,
    state: ExpeditionRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, text) = match state {
        ExpeditionRecognitionState::Ready(page_state) => (
            "派遣页面（三次稳定识别）".into(),
            format!("{}\n采样次数：{attempts}", page_state.label()),
        ),
        ExpeditionRecognitionState::Pending | ExpeditionRecognitionState::Failed => (
            format!("派遣页面（{attempts} 次采样未获得明确结论）"),
            "未检测到唯一明确的“全部领取”或“再次派遣”图标。\n这不等于“无奖励”或“零完成”；未知页面一律不推断。\n本测试不点击、不领取、不翻页、不按 ESC。".into(),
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
        ocr_text: Some(text),
        elapsed_ms: Some(elapsed_ms),
    }
}

pub(super) async fn run_expedition_probe(
    snapshot: &UiSnapshot,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = ExpeditionRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试派遣页面识别".into());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
            guard.detect_expedition_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())??;
        let state = stability.observe(sample);
        if state != ExpeditionRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < EXPEDITION_MAX_ATTEMPTS {
            tokio::time::sleep(EXPEDITION_RETRY_DELAY).await;
        }
    };
    Ok(expedition_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

pub(super) fn mining_probe_result(
    seq: u64,
    attempts: usize,
    state: MiningRecognitionState,
    elapsed_ms: f32,
) -> CvDebugResult {
    let (source_label, text) = match state {
        MiningRecognitionState::Ready(observation) => match observation.target {
            Some(target) => (
                "自动采矿（三次稳定识别）".into(),
                format!(
                    "检测到矿石目标（仅识别）\n聚类数：{}\n目标框：x={}, y={}, {}×{}\n目标中心：({:.1}, {:.1})\n采样次数：{attempts}",
                    observation.cluster_count,
                    target.rect.x,
                    target.rect.y,
                    target.rect.width,
                    target.rect.height,
                    target.center_x,
                    target.center_y
                ),
            ),
            None => (
                "自动采矿（三次稳定识别）".into(),
                format!(
                    "连续 3 帧未检测到置信度 ≥ 0.70 的 ore。\n仅代表当前稳定画面，不保证镜头外没有矿石。\n采样次数：{attempts}"
                ),
            ),
        },
        MiningRecognitionState::Pending => (
            format!("自动采矿（{attempts} 次采样未获得明确结论）"),
            "尚未获得连续一致的采矿观察。\n未知不等于无矿。\n本测试不聚焦、不移动鼠标、不点击、不切换角色、不发送按键。".into(),
        ),
        MiningRecognitionState::Unknown(reason) => (
            format!("自动采矿（{attempts} 次采样未获得明确结论）"),
            format!(
                "{reason}\n未知不等于无矿。\n请确认 Assets 中 Model/Mine/bgi_mine.onnx 存在且 ONNX Runtime 可加载。\n本测试不聚焦、不移动鼠标、不点击、不切换角色、不发送按键。"
            ),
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
        ocr_text: Some(text),
        elapsed_ms: Some(elapsed_ms),
    }
}

pub(super) async fn run_mining_probe(
    snapshot: &UiSnapshot,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    dbg_seq: &mut u64,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    core: &CoreEndpoint,
) -> Result<CvDebugResult, String> {
    ensure_task_inactive(snapshot)?;
    let started = Instant::now();
    let mut stability = MiningRecognitionStability::default();
    let mut attempts = 0;
    let (seq, state) = loop {
        let captured = {
            let mut cap_guard = capturer.lock().unwrap();
            let result = capture_raw_frame(snapshot, &mut cap_guard, pool, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            result?
        };
        let Some(frame) = captured else {
            return Err("当前帧尚未就绪，请重试自动采矿识别".into());
        };
        *dbg_seq += 1;
        attempts += 1;
        let cv = cv_ocr.clone();
        let sample = tokio::task::spawn_blocking(move || {
            let mut guard = cv.lock().unwrap();
            guard.detect_mining_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        })
        .await
        .map_err(|error| error.to_string())?;
        let state = match sample {
            Ok(observation) => stability.observe(Some(observation)),
            Err(error) => {
                core.emit_log(
                    LogLevel::Warn,
                    "CV",
                    format!("[自动采矿只读识别] 推理失败，按未知处理: {error}"),
                );
                stability.reject("模型加载或推理失败，结果未知")
            }
        };
        if state != MiningRecognitionState::Pending {
            break (*dbg_seq, state);
        }
        if attempts < MINING_MAX_ATTEMPTS {
            tokio::time::sleep(MINING_RETRY_DELAY).await;
        }
    };
    Ok(mining_probe_result(
        seq,
        attempts,
        state,
        started.elapsed().as_secs_f32() * 1000.0,
    ))
}

