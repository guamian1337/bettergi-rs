use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant, SystemTime};

use bgi_capture::{CapturedFrame, FrameBufferPool, FrameRecorder, FrameReplay};
use bgi_control::{CoreEndpoint, LogLevel, TriggerLeaseStatus, UiSnapshot};
use bgi_pathing::{OcrHit, PathingTaskConfig};
use bgi_task::{
    AutoPickConfig, AutoPickGateState, AutoPickMatcher, AutoPickPrompt, AutoPickPromptGate,
    Decision, DecisionAction, FrameContext, OcrCandidate, PauseController, RoiCenter, RuntimeError,
    Trigger, TriggerDispatcher, TriggerLease, TriggerLeaseRegistry, TriggerMode, UiCategory,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

#[path = "builtin_triggers.rs"]
mod builtin_triggers;

use builtin_triggers::{
    AutoEatRuntimeSettings, AutoSkipRuntimeSettings, install_builtin_triggers_with_settings,
};

pub(crate) const STANDALONE_AUTO_PICK_TASK_ID: u64 = u64::MAX;

pub(crate) struct AutoPickExecutionContext {
    pub(crate) prompt: AutoPickPrompt,
    pub(crate) frame_id: u64,
    pub(crate) frame_size: (u32, u32),
    pub(crate) hwnd: isize,
    pub(crate) task_id: u64,
    pub(crate) observed_at: Instant,
}

/// 经状态机与名单校验通过后的非阻塞拾取执行计划（由独立工作线程执行按键，绝不阻塞 `bgi-core-rt` 主循环）。
pub(crate) struct AutoPickInputPlan {
    pub(crate) hwnd: isize,
    pub(crate) vk: u16,
    pub(crate) hold_ms: u64,
    pub(crate) frame_size: (u32, u32),
    pub(crate) observed_at: Instant,
    pub(crate) item_label: String,
    pub(crate) force: bool,
    pub(crate) log_level: LogLevel,
}

pub(crate) struct TriggerRuntime {
    dispatcher: TriggerDispatcher,
    pool: FrameBufferPool,
    recorder: Option<FrameRecorder>,
    last_recorded_at: Option<Instant>,
    replay: Option<FrameReplay>,
    pending_pathing: Option<(String, String)>,
    pending_auto_pick: bool,
    force_auto_pick: bool,
    auto_pick_config: Option<AutoPickConfig>,
    auto_pick_matcher: AutoPickMatcher,
    auto_pick_gate: AutoPickPromptGate,
    auto_pick_vk: u16,
    last_pick_log: Option<(String, u64)>,
    last_serviced_item: Option<(String, Instant)>,
    consecutive_same_item_picks: u32,
    auto_pick_backoff_until: Option<Instant>,
    standalone_auto_pick: bool,
    auto_skip: bool,
    auto_eat: bool,
    quick_teleport: bool,
    pending_quick_teleport: bool,
    auto_fishing_trigger: bool,
    pending_auto_fishing: bool,
    auto_skip_settings: Arc<AutoSkipRuntimeSettings>,
    auto_eat_settings: Arc<AutoEatRuntimeSettings>,
}

impl TriggerRuntime {
    pub(crate) fn new(auto_skip: bool, auto_eat: bool) -> Self {
        let auto_skip_settings = Arc::new(AutoSkipRuntimeSettings::default());
        let auto_eat_settings = Arc::new(AutoEatRuntimeSettings::default());
        let mut runtime = Self {
            dispatcher: TriggerDispatcher::new(TriggerMode::Config),
            pool: FrameBufferPool::new(2),
            recorder: None,
            last_recorded_at: None,
            replay: None,
            pending_pathing: None,
            pending_auto_pick: false,
            force_auto_pick: false,
            auto_pick_config: None,
            auto_pick_matcher: AutoPickMatcher::new(),
            auto_pick_gate: AutoPickPromptGate::default(),
            auto_pick_vk: 0x46, // VK_F
            last_pick_log: None,
            last_serviced_item: None,
            consecutive_same_item_picks: 0,
            auto_pick_backoff_until: None,
            standalone_auto_pick: false,
            auto_skip,
            auto_eat,
            quick_teleport: false,
            pending_quick_teleport: false,
            auto_fishing_trigger: false,
            pending_auto_fishing: false,
            auto_skip_settings: auto_skip_settings.clone(),
            auto_eat_settings: auto_eat_settings.clone(),
        };
        runtime
            .install(install_builtin_triggers_with_settings(
                auto_skip,
                auto_eat,
                auto_skip_settings,
                auto_eat_settings,
            ))
            .expect("安装内置触发器失败");
        runtime
    }

    pub(crate) fn has_triggers(&self) -> bool {
        self.dispatcher.has_triggers()
    }

    pub(crate) fn lease_status(&self) -> Vec<TriggerLeaseStatus> {
        self.dispatcher
            .leases()
            .snapshot()
            .into_iter()
            .map(|lease| TriggerLeaseStatus {
                id: lease.id,
                name: lease.name,
                options: lease.options,
            })
            .collect()
    }

    pub(crate) fn task_leases(&self) -> TriggerLeaseRegistry {
        self.dispatcher.leases().clone()
    }

    pub(crate) fn create_pathing_trigger_leases(
        &self,
        config: &PathingTaskConfig,
        auto_pick_available: bool,
    ) -> Result<Vec<TriggerLease>, String> {
        let mut leases = Vec::new();
        let path_request_options = if config
            .realtime_triggers
            .get(builtin_triggers::PATH_REQUEST_TRIGGER_NAME)
            .copied()
            .unwrap_or(false)
        {
            let options = config
                .realtime_trigger_options
                .get(builtin_triggers::PATH_REQUEST_TRIGGER_NAME)
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            builtin_triggers::validate_options(&options)
                .map_err(|e| format!("PathRequest 配置无效: {e}"))?;
            Some(options)
        } else {
            None
        };
        if auto_pick_available
            && config
                .realtime_triggers
                .get(builtin_triggers::AUTO_PICK_TRIGGER_NAME)
                .copied()
                .unwrap_or(true)
        {
            leases.push(
                self.task_leases()
                    .lease(
                        builtin_triggers::AUTO_PICK_TRIGGER_NAME,
                        // 对齐公版 TaskTriggerDispatcher (50ms 每帧检测，不抽帧)。
                        serde_json::json!({"request_every_n": 1}),
                    )
                    .map_err(|e| format!("创建自动拾取触发器租约失败: {e}"))?,
            );
        }
        if let Some(options) = path_request_options {
            leases.push(
                self.task_leases()
                    .lease(builtin_triggers::PATH_REQUEST_TRIGGER_NAME, options)
                    .map_err(|e| format!("创建路径请求触发器租约失败: {e}"))?,
            );
        }
        Ok(leases)
    }

    pub(crate) fn has_pending_pathing(&self) -> bool {
        self.pending_pathing.is_some()
    }

    pub(crate) fn task_pauses(&self) -> PauseController {
        self.dispatcher.pauses().clone()
    }

    pub(crate) fn set_auto_pick_config(&mut self, config: Option<AutoPickConfig>) {
        self.auto_pick_config = config;
        self.auto_pick_matcher = AutoPickMatcher::new();
        self.auto_pick_gate.reset();
        self.pending_auto_pick = false;
        self.force_auto_pick = false;
        self.last_pick_log = None;
        self.last_serviced_item = None;
        self.consecutive_same_item_picks = 0;
        self.auto_pick_backoff_until = None;
    }

    /// 对齐 C# `AutoPickTrigger.ShouldLogPick`：同一物品名 5 帧内只在 Info 日志输出一次，允许继续补按。
    fn should_log_pick(&mut self, item_label: &str, frame_id: u64) -> bool {
        let should_log = match &self.last_pick_log {
            Some((prev_text, prev_frame)) => {
                prev_text != item_label || frame_id.saturating_sub(*prev_frame) >= 5
            }
            None => true,
        };
        self.last_pick_log = Some((item_label.to_string(), frame_id));
        should_log
    }

    pub(crate) fn take_auto_pick_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_auto_pick)
    }

    pub(crate) fn take_auto_pick_force(&mut self) -> bool {
        std::mem::take(&mut self.force_auto_pick)
    }

    /// 返回当前高频快路径自动拾取是否处于激活且未暂停状态；返回 `Some(force_interaction)`。
    /// 供 `capture_tick` 绕过 50ms `FrameScheduler` 直接驱动高频非阻塞自动拾取。
    pub(crate) fn auto_pick_fast_state(&self) -> Option<bool> {
        if self.dispatcher.pauses().is_paused() {
            return None;
        }
        match self.dispatcher.mode() {
            TriggerMode::Task => {
                let leases = self.dispatcher.leases().snapshot();
                let lease = leases
                    .into_iter()
                    .find(|l| l.name == builtin_triggers::AUTO_PICK_TRIGGER_NAME)?;
                let force = lease
                    .options
                    .get("forceInteraction")
                    .or_else(|| lease.options.get("force_interaction"))
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(false);
                if force || self.auto_pick_config.is_some() {
                    Some(force)
                } else {
                    None
                }
            }
            TriggerMode::Config => {
                (self.standalone_auto_pick && self.auto_pick_config.is_some()).then_some(false)
            }
        }
    }

    /// 当画面中 `[F]` 交互提示完全消失时推进状态机：
    /// 清除上一物品的同项淡出防重锁，使连续出现同名第二个掉落物时 0ms 立即拾取（保留满仓退避计时器）。
    pub(crate) fn on_auto_pick_prompt_absent(&mut self) {
        self.last_serviced_item = None;
        self.consecutive_same_item_picks = 0;
    }

    pub(crate) fn observe_auto_pick_prompt(&mut self, identity: Option<u64>) -> AutoPickGateState {
        if identity.is_none() {
            self.on_auto_pick_prompt_absent();
        }
        self.auto_pick_gate.observe(identity, Instant::now())
    }

    /// 评估本次 OCR 识别结果并推进拾取状态机；通过校验且原子拿到输入排他暂停租约时
    /// 返回 `(AutoPickInputPlan, PauseLease)`，由调用方在非阻塞工作线程上执行按键，
    /// 彻底消除对 `bgi-core-rt` 事件循环的同步阻塞与状态机提交竞态。
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_auto_pick_action(
        &mut self,
        context: &AutoPickExecutionContext,
        active_task_id: Option<u64>,
        selected_hwnd: Option<isize>,
        hits: Vec<OcrHit>,
        cancelled: bool,
        force: bool,
        core: &CoreEndpoint,
    ) -> Option<(AutoPickInputPlan, bgi_task::PauseLease)> {
        use bgi_task::{AUTO_PICK_MAX_OBSERVATION_AGE, AutoPickGateState};

        let valid_task = context.task_id != 0
            && (active_task_id == Some(context.task_id)
                || (self.standalone_auto_pick
                    && active_task_id.is_none()
                    && context.task_id == STANDALONE_AUTO_PICK_TASK_ID));
        if !valid_task
            || selected_hwnd != Some(context.hwnd)
            || context.frame_size.0 == 0
            || context.frame_size.1 == 0
            || cancelled
            || self.dispatcher.pauses().is_paused()
            || context.observed_at.elapsed() > AUTO_PICK_MAX_OBSERVATION_AGE
            || self.observe_auto_pick_prompt(Some(context.prompt.identity))
                != AutoPickGateState::Ready(context.prompt.identity)
        {
            return None;
        }
        let config = if force {
            self.auto_pick_config.as_ref()
        } else {
            Some(self.auto_pick_config.as_ref()?)
        };
        let now = Instant::now();
        if self
            .auto_pick_backoff_until
            .is_some_and(|until| now < until)
        {
            return None;
        }
        let mut matched_item: Option<String> = None;
        let accepted = if force {
            true
        } else {
            let config = config?;
            let mut hit_text = None;
            for hit in hits {
                let candidate_text = hit.text.clone();
                let decision = self.auto_pick_matcher.decide(
                    &OcrCandidate {
                        text: hit.text,
                        confidence: f64::from(hit.confidence),
                        roi_center: RoiCenter {
                            x: f64::from(hit.center_x) / f64::from(context.frame_size.0),
                            y: f64::from(hit.center_y) / f64::from(context.frame_size.1),
                        },
                    },
                    config,
                    now,
                );
                if decision.should_interact() {
                    hit_text = Some(candidate_text);
                    break;
                }
            }
            matched_item = hit_text;
            matched_item.is_some()
        };
        if !accepted {
            return None;
        }
        let item_label = if force {
            "强制交互".to_string()
        } else {
            matched_item.unwrap_or_default()
        };
        // 显式物品切换状态机：
        // 1. 同一物品在 110ms 内（游戏按 F 后的拾取消失动画期）不重复砸 F；若中途提示消失或切换为新物品，0ms 立刻触发；
        // 2. 同一物品连续按 F 达到 5 次仍未消失（典型如圣遗物背包空间不足），退避 1.5s 防止持续弹窗卡死开图。
        if !force
            && let Some((prev_item, prev_at)) = &self.last_serviced_item
            && prev_item == &item_label
        {
            let since_last = now.saturating_duration_since(*prev_at);
            if since_last < Duration::from_millis(110) {
                return None;
            }
            if since_last <= Duration::from_millis(2500) && self.consecutive_same_item_picks >= 5 {
                self.auto_pick_backoff_until = Some(now + Duration::from_millis(1500));
                self.consecutive_same_item_picks = 0;
                core.emit_log(
                    LogLevel::Warn,
                    "AutoPick",
                    format!(
                        "自动拾取：连续多次拾取「{item_label}」未消失（疑似圣遗物背包空间不足或交互受阻），退避 1.5s 避免持续弹窗"
                    ),
                );
                return None;
            }
        }
        let Ok(Some(pause_guard)) = self.dispatcher.pauses().try_pause() else {
            return None;
        };
        self.auto_pick_gate.mark_serviced(context.prompt.identity);
        if !force {
            let same_within_window = self.last_serviced_item.as_ref().is_some_and(|(prev, at)| {
                prev == &item_label
                    && now.saturating_duration_since(*at) <= Duration::from_millis(2500)
            });
            if same_within_window {
                self.consecutive_same_item_picks =
                    self.consecutive_same_item_picks.saturating_add(1);
            } else {
                self.consecutive_same_item_picks = 1;
            }
            self.last_serviced_item = Some((item_label.clone(), now));
        }
        let log_level = if self.should_log_pick(&item_label, context.frame_id) {
            LogLevel::Info
        } else {
            LogLevel::Debug
        };
        Some((
            AutoPickInputPlan {
                hwnd: context.hwnd,
                vk: self.auto_pick_vk,
                hold_ms: 20,
                frame_size: context.frame_size,
                observed_at: context.observed_at,
                item_label,
                force,
                log_level,
            },
            pause_guard,
        ))
    }

    #[cfg(test)]
    pub(crate) fn apply_auto_pick_hits(
        &mut self,
        context: &AutoPickExecutionContext,
        active_task_id: Option<u64>,
        selected_hwnd: Option<isize>,
        hits: Vec<OcrHit>,
        cancelled: bool,
        core: &CoreEndpoint,
    ) -> usize {
        self.apply_auto_pick_hits_impl(
            context,
            active_task_id,
            selected_hwnd,
            hits,
            cancelled,
            false,
            core,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn apply_auto_pick_hits_impl(
        &mut self,
        context: &AutoPickExecutionContext,
        active_task_id: Option<u64>,
        selected_hwnd: Option<isize>,
        hits: Vec<OcrHit>,
        cancelled: bool,
        force: bool,
        core: &CoreEndpoint,
    ) -> usize {
        use bgi_task::AUTO_PICK_MAX_OBSERVATION_AGE;

        let Some((plan, _pause)) = self.prepare_auto_pick_action(
            context,
            active_task_id,
            selected_hwnd,
            hits,
            cancelled,
            force,
            core,
        ) else {
            return 0;
        };
        if bgi_input::key_tap_checked_if(
            plan.hwnd,
            plan.vk,
            plan.hold_ms,
            plan.frame_size,
            || {
                let valid_now = active_task_id == Some(context.task_id)
                    || (self.standalone_auto_pick
                        && active_task_id.is_none()
                        && context.task_id == STANDALONE_AUTO_PICK_TASK_ID);
                valid_now
                    && selected_hwnd == Some(plan.hwnd)
                    && !cancelled
                    && plan.observed_at.elapsed() <= AUTO_PICK_MAX_OBSERVATION_AGE
                    && _pause.is_active()
            },
        )
        .is_err()
        {
            self.auto_pick_matcher.reset_cooldown();
            return 0;
        }
        core.emit_log(
            plan.log_level,
            "AutoPick",
            if plan.force {
                "自动拾取：强制交互".to_string()
            } else {
                format!(
                    "自动拾取：按 {} 拾取「{}」",
                    char::from(plan.vk as u8),
                    plan.item_label
                )
            },
        );
        1
    }

    pub(crate) fn set_builtin_config(&mut self, auto_skip: bool, auto_eat: bool) {
        self.auto_skip = auto_skip;
        self.auto_eat = auto_eat;
        self.dispatcher
            .set_enabled(&[builtin_triggers::AUTO_SKIP_TRIGGER_NAME], auto_skip);
        self.dispatcher
            .set_enabled(&[builtin_triggers::AUTO_EAT_TRIGGER_NAME], auto_eat);
    }

    pub(crate) fn set_combat_cd_enabled(&mut self, enabled: bool) {
        self.dispatcher
            .set_enabled(&[builtin_triggers::COMBAT_CD_TRIGGER_NAME], enabled);
    }

    pub(crate) fn set_auto_eat_observation(&mut self, observation: bgi_task::AutoEatObservation) {
        self.dispatcher.set_auto_eat_observation(observation);
    }

    pub(crate) fn set_auto_skip_option_present(&self, present: bool) {
        self.auto_skip_settings
            .option_present
            .store(present, Ordering::Relaxed);
    }

    pub(crate) fn set_auto_skip_options(&self, quick_advance: bool, interval_ms: u64) {
        self.auto_skip_settings
            .quick_advance
            .store(quick_advance, Ordering::Relaxed);
        self.auto_skip_settings
            .interval_ms
            .store(interval_ms.clamp(50, 5000), Ordering::Relaxed);
    }

    pub(crate) fn set_auto_eat_options(&self, recover_ms: u64, revive_ms: u64) {
        self.auto_eat_settings
            .recover_cooldown_ms
            .store(recover_ms.clamp(200, 30_000), Ordering::Relaxed);
        self.auto_eat_settings
            .revive_cooldown_ms
            .store(revive_ms.clamp(200, 30_000), Ordering::Relaxed);
    }

    pub(crate) fn set_quick_teleport_enabled(&mut self, enabled: bool) {
        self.quick_teleport = enabled;
        self.dispatcher
            .set_enabled(&[builtin_triggers::QUICK_TELEPORT_TRIGGER_NAME], enabled);
        if !enabled {
            self.pending_quick_teleport = false;
        }
    }

    pub(crate) fn take_quick_teleport_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_quick_teleport)
    }

    pub(crate) fn set_auto_fishing_trigger(&mut self, enabled: bool) {
        self.auto_fishing_trigger = enabled;
        self.dispatcher
            .set_enabled(&[builtin_triggers::AUTO_FISHING_TRIGGER_NAME], enabled);
        if !enabled {
            self.pending_auto_fishing = false;
        }
    }

    pub(crate) fn take_auto_fishing_request(&mut self) -> bool {
        std::mem::take(&mut self.pending_auto_fishing)
    }

    pub(crate) fn set_auto_pick_vk(&mut self, key_vk: u16) {
        self.auto_pick_vk = key_vk;
    }

    pub(crate) fn set_standalone_auto_pick(
        &mut self,
        enabled: bool,
        config: Option<AutoPickConfig>,
        key_vk: u16,
    ) {
        self.standalone_auto_pick = enabled;
        self.auto_pick_vk = key_vk;
        self.dispatcher
            .set_enabled(&[builtin_triggers::AUTO_PICK_TRIGGER_NAME], enabled);
        if self.dispatcher.mode() == TriggerMode::Config {
            self.set_auto_pick_config(if enabled { config } else { None });
        }
    }

    pub(crate) fn set_task_mode(&mut self, enabled: bool) {
        let mode = if enabled {
            TriggerMode::Task
        } else {
            TriggerMode::Config
        };
        if self.dispatcher.mode() == mode {
            return;
        }
        self.dispatcher.set_mode(mode);
        self.dispatcher.set_enabled(
            &[builtin_triggers::AUTO_PICK_TRIGGER_NAME],
            !enabled && self.standalone_auto_pick,
        );
    }

    pub(crate) fn request_pathing(
        &mut self,
        name: &str,
        snapshot: &UiSnapshot,
    ) -> Result<(), String> {
        if self.pending_pathing.is_some() {
            return Err("已有寻路请求待处理，拒绝重复请求".into());
        }

        let path = snapshot
            .paths
            .iter()
            .find(|path| path.name == name)
            .ok_or_else(|| format!("未找到名称精确匹配的寻路路径: {name}"))?;
        if path.file_path.trim().is_empty() {
            return Err(format!("寻路路径 {name} 的文件路径为空"));
        }
        self.pending_pathing = Some((name.to_string(), path.file_path.clone()));
        Ok(())
    }

    pub(crate) fn take_pathing_request(&mut self) -> Option<(String, String)> {
        self.pending_pathing.take()
    }

    pub(crate) fn clear_pending_pathing(&mut self) {
        self.pending_pathing = None;
    }

    pub(crate) fn install(&mut self, triggers: Vec<Box<dyn Trigger>>) -> Result<(), RuntimeError> {
        self.dispatcher.replace_triggers(triggers)
    }

    pub(crate) fn start_recording(&mut self, path: impl AsRef<Path>) -> Result<std::path::PathBuf, String> {
        if self.recorder.is_some() {
            return Err("AV1 帧录制已在进行".into());
        }
        if self.replay.is_some() {
            return Err("请先停止回放再开始录制".into());
        }
        let target = resolve_replay_target(path.as_ref());
        let recorder = FrameRecorder::create(target).map_err(|e| e.to_string())?;
        let output_path = recorder.path().to_path_buf();
        self.recorder = Some(recorder);
        self.last_recorded_at = None;
        Ok(output_path)
    }

    pub(crate) fn is_recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub(crate) fn record_view(
        &mut self,
        seq: u64,
        view: &bgi_capture::FrameView,
    ) -> Result<(), String> {
        let Some(recorder) = self.recorder.as_mut() else {
            return Ok(());
        };
        let Some(full_bytes) = view.as_full_slice() else {
            return Ok(());
        };
        // 轻微节流到 ~30fps（留 5ms 容差），真实 1:1 时间轴由编码器按 ts_ns CFR 对齐补帧
        let now = view.captured_at;
        if let Some(prev) = self.last_recorded_at
            && now.saturating_duration_since(prev) < Duration::from_millis(28)
        {
            return Ok(());
        }
        let queued = recorder
            .record_pixels(
                seq,
                SystemTime::now(),
                view.frame_ts,
                view.full_width,
                view.full_height,
                view.format,
                full_bytes,
            )
            .map_err(|e| e.to_string())?;
        if queued {
            self.last_recorded_at = Some(now);
        }
        Ok(())
    }

    pub(crate) fn stop_recording(&mut self) -> Result<Option<bgi_capture::RecordSummary>, String> {
        let Some(recorder) = self.recorder.take() else {
            return Ok(None);
        };
        self.last_recorded_at = None;
        recorder.finish().map(Some).map_err(|e| e.to_string())
    }

    pub(crate) fn abort_recording(&mut self) {
        self.recorder = None;
        self.last_recorded_at = None;
    }

    pub(crate) fn set_replay(&mut self, path: impl AsRef<Path>) -> Result<std::path::PathBuf, String> {
        if self.recorder.is_some() {
            return Err("请先停止录制再开始回放".into());
        }
        let target = resolve_replay_target(path.as_ref());
        let replay = FrameReplay::open(target).map_err(|e| e.to_string())?;
        let resolved = replay.path().to_path_buf();
        self.replay = Some(replay);
        Ok(resolved)
    }

    pub(crate) fn clear_replay(&mut self) {
        self.replay = None;
    }

    pub(crate) fn is_replaying(&self) -> bool {
        self.replay.is_some()
    }

    pub(crate) fn next_frame(&mut self) -> Result<Option<(u64, CapturedFrame)>, String> {
        let Some(replay) = self.replay.as_mut() else {
            return Ok(None);
        };
        replay
            .next_frame()
            .map_err(|e| e.to_string())
            .map(|record| {
                record.map(|record| {
                    let seq = record.seq;
                    let frame = record.into_frame(&self.pool);
                    (seq, frame)
                })
            })
    }

    pub(crate) fn dispatch(
        &mut self,
        seq: u64,
        frame: &bgi_capture::FrameView,
        snapshot: &UiSnapshot,
        ui: UiCategory,
        core: &CoreEndpoint,
    ) -> Result<Vec<Decision>, RuntimeError> {
        let foreground = snapshot.selected_window.as_ref().is_some_and(|window| {
            let hwnd = HWND(window.hwnd as *mut _);
            let active = unsafe { GetForegroundWindow() };
            !active.is_invalid() && active == hwnd
        });
        let context = FrameContext {
            frame_id: seq,
            captured_at: Instant::now(),
            pixels: frame.as_full_slice().unwrap_or(&[]),
            width: frame.full_width,
            height: frame.full_height,
            bgr24: frame.format.is_bgr24(),
            ui,
            foreground,
            requires_foreground: true,
        };
        let decisions = self.dispatcher.tick(&context, Instant::now())?;
        for failure in self.dispatcher.take_failures() {
            core.emit_log(
                LogLevel::Warn,
                "Trigger",
                format!(
                    "{} {} 失败: {}",
                    failure.name, failure.callback, failure.message
                ),
            );
        }
        Ok(decisions)
    }

    pub(crate) fn process_decisions(
        &mut self,
        decisions: Vec<Decision>,
        snapshot: &UiSnapshot,
        core: &CoreEndpoint,
    ) {
        for decision in decisions {
            match decision.action {
                DecisionAction::Log(message) => core.emit_log(LogLevel::Info, "Trigger", message),
                DecisionAction::RequestTask(name) => match self.request_pathing(&name, snapshot) {
                    Ok(()) => core.emit_log(
                        LogLevel::Info,
                        "Trigger",
                        format!("寻路任务请求已接受: {name}"),
                    ),
                    Err(error) => core.emit_log(
                        LogLevel::Warn,
                        "Trigger",
                        format!("寻路任务请求 {name} 失败: {error}"),
                    ),
                },
                DecisionAction::Custom(name)
                    if name == "AutoEatRecover" || name == "AutoEatRevive" =>
                {
                    let _pause = self
                        .dispatcher
                        .pauses()
                        .pause()
                        .expect("pause owner overflow");
                    bgi_input::key_tap(0x5A, 80);
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    let message = if name == "AutoEatRevive" {
                        "检测到复活图标，按 Z 复活"
                    } else {
                        "检测到低血与营养袋，按 Z 进食"
                    };
                    core.emit_log(LogLevel::Info, "AutoEat", message);
                }
                DecisionAction::Custom(name)
                    if name == builtin_triggers::AUTO_SKIP_TRIGGER_NAME =>
                {
                    let _pause = self
                        .dispatcher
                        .pauses()
                        .pause()
                        .expect("pause owner overflow");
                    bgi_input::key_tap(0x20, 80);
                }
                DecisionAction::Custom(name)
                    if name == builtin_triggers::AUTO_PICK_FORCE_ACTION =>
                {
                    self.pending_auto_pick = true;
                    self.force_auto_pick = true;
                }
                DecisionAction::Custom(name)
                    if name == builtin_triggers::AUTO_PICK_TRIGGER_NAME =>
                {
                    self.pending_auto_pick = true;
                    self.force_auto_pick = false;
                }
                DecisionAction::Custom(name)
                    if name == builtin_triggers::QUICK_TELEPORT_TRIGGER_NAME =>
                {
                    self.pending_quick_teleport = true;
                }
                DecisionAction::Custom(name)
                    if name == builtin_triggers::AUTO_FISHING_TRIGGER_NAME =>
                {
                    self.pending_auto_fishing = true;
                }
                DecisionAction::Custom(name) => core.emit_log(
                    LogLevel::Debug,
                    "Trigger",
                    format!("自定义触发器动作: {name}"),
                ),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use bgi_control::{PathSummary, TaskState, create_control_bus};
    use builtin_triggers::{PATH_REQUEST_TRIGGER_NAME, PathRequestTrigger};
    use serde_json::{Value, json};

    fn frame(frame_id: u64, foreground: bool) -> FrameContext<'static> {
        FrameContext {
            frame_id,
            captured_at: Instant::now(),
            pixels: &[],
            width: 1920,
            height: 1080,
            bgr24: true,
            ui: UiCategory::Unknown,
            foreground,
            requires_foreground: true,
        }
    }

    fn tick(runtime: &mut TriggerRuntime, frame_id: u64, foreground: bool) -> Vec<Decision> {
        runtime
            .dispatcher
            .tick(&frame(frame_id, foreground), Instant::now())
            .unwrap()
    }

    fn path_snapshot() -> UiSnapshot {
        UiSnapshot {
            paths: vec![PathSummary {
                name: "Daily route".into(),
                file_path: r"D:\paths\daily.json".into(),
                waypoint_count: 2,
                supported_count: 2,
                skipped_actions: Vec::new(),
            }],
            ..UiSnapshot::default()
        }
    }

    #[test]
    fn builtin_switches_preserve_state_and_follow_task_mode() {
        let mut runtime = TriggerRuntime::new(true, true);
        let mut context = frame(1, true);
        context.ui = UiCategory::Talk;
        assert_eq!(
            runtime
                .dispatcher
                .tick(&context, Instant::now())
                .unwrap()
                .len(),
            1
        );
        runtime.set_builtin_config(true, false);
        assert!(
            runtime
                .dispatcher
                .tick(&context, Instant::now())
                .unwrap()
                .is_empty()
        );
        runtime.set_builtin_config(true, true);
        context.captured_at += std::time::Duration::from_millis(250);
        assert_eq!(
            runtime
                .dispatcher
                .tick(&context, Instant::now())
                .unwrap()
                .len(),
            1
        );

        runtime.set_task_mode(true);
        // 对齐 C# TaskTriggerDispatcher.BeginTask：进入任务模式后，全局 AutoSkip/AutoEat 自动停用，
        // 仅允许任务自身显式租约或 ignore_pause=true 的常驻触发器运行。
        assert!(runtime.task_leases().snapshot().is_empty());
        assert!(!runtime.has_triggers());
        assert!(tick(&mut runtime, 15, true).is_empty());

        // 预留的 CombatCd 常驻触发器不受任务模式与 PauseController 暂停影响。
        runtime.set_combat_cd_enabled(true);
        let _pause = runtime.task_pauses().pause().unwrap();
        assert!(runtime.has_triggers());
        assert!(tick(&mut runtime, 16, true).is_empty());
        drop(_pause);
        runtime.set_combat_cd_enabled(false);

        runtime.set_task_mode(false);
        assert!(runtime.task_leases().snapshot().is_empty());
        assert!(runtime.has_triggers());
    }

    #[test]
    fn auto_eat_requires_gameplay_foreground_and_observed_recovery() {
        let mut runtime = TriggerRuntime::new(false, true);
        let mut context = frame(1, true);
        context.ui = UiCategory::Gameplay;
        assert!(
            runtime
                .dispatcher
                .tick(&context, Instant::now())
                .unwrap()
                .is_empty()
        );
        runtime.set_auto_eat_observation(bgi_task::AutoEatObservation {
            low_hp: true,
            recovery_icon: true,
            resurrection_icon: false,
        });
        let decisions = runtime.dispatcher.tick(&context, Instant::now()).unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(
            decisions[0].action,
            DecisionAction::Custom("AutoEatRecover".into())
        );
        context.foreground = false;
        assert!(
            runtime
                .dispatcher
                .tick(&context, context.captured_at)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn auto_skip_is_talk_only_foreground_only_and_rate_limited() {
        use builtin_triggers::AUTO_SKIP_TRIGGER_NAME;
        let mut runtime = TriggerRuntime::new(true, false);
        assert!(runtime.has_triggers());
        let mut context = frame(1, true);
        context.ui = UiCategory::Gameplay;
        let now = Instant::now();
        assert!(runtime.dispatcher.tick(&context, now).unwrap().is_empty());
        context.ui = UiCategory::Talk;
        context.foreground = false;
        assert!(runtime.dispatcher.tick(&context, now).unwrap().is_empty());
        context.foreground = true;
        let decisions = runtime.dispatcher.tick(&context, now).unwrap();
        assert_eq!(decisions.len(), 1);
        assert_eq!(decisions[0].trigger, AUTO_SKIP_TRIGGER_NAME);
        assert!(runtime.dispatcher.tick(&context, now).unwrap().is_empty());
        runtime.set_builtin_config(false, false);
        assert!(!runtime.has_triggers());
    }

    #[test]
    fn builtin_path_request_is_installed_and_requires_task_mode_and_lease() {
        let mut runtime = TriggerRuntime::new(false, false);
        assert!(!runtime.has_triggers());
        assert_eq!(runtime.dispatcher.mode(), TriggerMode::Config);

        let leases = runtime.task_leases();
        let lease = leases
            .lease(
                PATH_REQUEST_TRIGGER_NAME,
                json!({"task_name": "Daily route", "request_every_n": 3}),
            )
            .unwrap();
        assert!(tick(&mut runtime, 6, true).is_empty());

        runtime.set_task_mode(true);
        assert_eq!(
            tick(&mut runtime, 6, true),
            vec![Decision {
                trigger: PATH_REQUEST_TRIGGER_NAME.into(),
                action: DecisionAction::RequestTask("Daily route".into()),
            }]
        );
        assert!(tick(&mut runtime, 7, true).is_empty());
        assert!(tick(&mut runtime, 6, false).is_empty());

        let pauses = runtime.task_pauses();
        let pause = pauses.pause().unwrap();
        assert!(tick(&mut runtime, 9, true).is_empty());
        drop(pause);
        assert_eq!(tick(&mut runtime, 9, true).len(), 1);

        drop(lease);
        assert!(tick(&mut runtime, 12, true).is_empty());
        runtime.set_task_mode(false);
        assert_eq!(runtime.dispatcher.mode(), TriggerMode::Config);
    }

    #[test]
    fn pathing_trigger_leases_are_explicit_and_preserve_auto_pick() {
        let mut runtime = TriggerRuntime::new(false, false);
        let mut config = bgi_pathing::PathingTaskConfig::default();
        assert!(
            runtime
                .create_pathing_trigger_leases(&config, false)
                .unwrap()
                .is_empty()
        );

        config
            .realtime_triggers
            .insert(PATH_REQUEST_TRIGGER_NAME.into(), true);
        config.realtime_trigger_options.insert(
            PATH_REQUEST_TRIGGER_NAME.into(),
            json!({"task_name": "Daily route", "request_every_n": 3}),
        );
        let mut leases = runtime
            .create_pathing_trigger_leases(&config, true)
            .unwrap();
        assert_eq!(leases.len(), 2);
        assert_eq!(leases[0].name(), builtin_triggers::AUTO_PICK_TRIGGER_NAME);
        assert_eq!(leases[1].name(), PATH_REQUEST_TRIGGER_NAME);
        let status = runtime.lease_status();
        assert_eq!(status.len(), 2);
        assert_eq!(status[1].name, PATH_REQUEST_TRIGGER_NAME);
        assert_eq!(status[1].options["task_name"], "Daily route");
        assert_eq!(status[1].options["request_every_n"], 3);

        runtime.set_task_mode(true);
        let decisions = tick(&mut runtime, 12, true);
        assert!(decisions.iter().any(|decision| {
            decision.action == DecisionAction::RequestTask("Daily route".into())
        }));
        assert!(decisions.iter().any(|decision| {
            decision.action
                == DecisionAction::Custom(builtin_triggers::AUTO_PICK_TRIGGER_NAME.into())
        }));

        leases.pop();
        assert_eq!(runtime.lease_status().len(), 1);
        let decisions = tick(&mut runtime, 12, true);
        assert_eq!(decisions.len(), 1);
        assert_eq!(
            decisions[0].trigger,
            builtin_triggers::AUTO_PICK_TRIGGER_NAME
        );
        leases.clear();
        assert!(!runtime.has_triggers());
        assert!(runtime.lease_status().is_empty());
    }

    #[test]
    fn script_auto_pick_lease_supports_force_and_default_options() {
        let mut runtime = TriggerRuntime::new(false, false);
        runtime.set_task_mode(true);
        let lease = runtime
            .task_leases()
            .lease(
                "AutoPick",
                json!({"forceInteraction": true, "textList": ["测试"]}),
            )
            .unwrap();
        let decisions = tick(&mut runtime, 4, true);
        assert!(decisions.iter().any(|decision| {
            decision.action
                == DecisionAction::Custom(builtin_triggers::AUTO_PICK_FORCE_ACTION.into())
        }));
        drop(lease);

        let lease = runtime
            .task_leases()
            .lease("AutoPick", Value::Null)
            .unwrap();
        let decisions = tick(&mut runtime, 8, true);
        assert!(decisions.iter().any(|decision| {
            decision.action
                == DecisionAction::Custom(builtin_triggers::AUTO_PICK_TRIGGER_NAME.into())
        }));
        drop(lease);
    }

    #[test]
    fn path_request_lease_rejects_invalid_options_without_side_effects() {
        let runtime = TriggerRuntime::new(false, false);
        let mut config = bgi_pathing::PathingTaskConfig::default();
        config
            .realtime_triggers
            .insert(PATH_REQUEST_TRIGGER_NAME.into(), true);
        for options in [
            Value::Null,
            json!({"task_name": "Daily route"}),
            json!({"task_name": " ", "request_every_n": 3}),
            json!({"task_name": "Daily route", "request_every_n": 0}),
            json!({"task_name": "Daily route", "request_every_n": -1}),
            json!({"task_name": "Daily route", "request_every_n": 3, "extra": true}),
        ] {
            config
                .realtime_trigger_options
                .insert(PATH_REQUEST_TRIGGER_NAME.into(), options);
            assert!(
                runtime
                    .create_pathing_trigger_leases(&config, true)
                    .is_err()
            );
            assert!(runtime.dispatcher.leases().snapshot().is_empty());
        }
    }

    #[test]
    fn path_request_lease_is_released_during_unwind() {
        let runtime = TriggerRuntime::new(false, false);
        let mut config = bgi_pathing::PathingTaskConfig::default();
        config
            .realtime_triggers
            .insert(PATH_REQUEST_TRIGGER_NAME.into(), true);
        config.realtime_trigger_options.insert(
            PATH_REQUEST_TRIGGER_NAME.into(),
            json!({"task_name": "Daily route", "request_every_n": 3}),
        );
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _lease = runtime
                .create_pathing_trigger_leases(&config, false)
                .unwrap();
            panic!("injected pathing panic");
        }));
        assert!(result.is_err());
        assert!(runtime.dispatcher.leases().snapshot().is_empty());
    }

    #[test]
    fn task_lease_activates_auto_pick_and_releases_capture_demand() {
        let mut runtime = TriggerRuntime::new(false, false);
        let leases = runtime.task_leases();
        runtime.set_task_mode(true);
        assert!(!runtime.has_triggers());
        let lease = leases
            .lease(
                builtin_triggers::AUTO_PICK_TRIGGER_NAME,
                json!({"request_every_n": 4}),
            )
            .unwrap();
        assert!(runtime.has_triggers());
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        let decisions = tick(&mut runtime, 4, true);
        runtime.process_decisions(decisions, &UiSnapshot::default(), &core);
        assert!(runtime.take_auto_pick_request());
        assert!(!runtime.take_auto_pick_request());
        drop(lease);
        assert!(!runtime.has_triggers());
    }

    #[test]
    fn path_request_options_are_strictly_validated() {
        let mut trigger = PathRequestTrigger::new();
        let invalid = vec![
            Value::Null,
            json!({}),
            json!({"task_name": "Daily route"}),
            json!({"request_every_n": 3}),
            json!({"task_name": 1, "request_every_n": 3}),
            json!({"task_name": "   ", "request_every_n": 3}),
            json!({"task_name": "Daily route", "request_every_n": 0}),
            json!({"task_name": "Daily route", "request_every_n": -1}),
            json!({"task_name": "Daily route", "request_every_n": 1.0}),
            json!({"task_name": "Daily route", "request_every_n": "3"}),
            json!({"task_name": "Daily route", "request_every_n": 3, "extra": true}),
        ];
        for options in invalid {
            assert!(trigger.on_enable(&options).is_err(), "{options}");
            assert!(trigger.on_capture(&frame(3, true)).unwrap().is_empty());
        }

        trigger
            .on_enable(&json!({"task_name": "Daily route", "request_every_n": 3}))
            .unwrap();
        assert_eq!(trigger.on_capture(&frame(6, true)).unwrap().len(), 1);
        assert!(trigger.on_capture(&frame(7, true)).unwrap().is_empty());
        assert!(trigger.on_capture(&frame(6, false)).unwrap().is_empty());
    }

    fn auto_pick_context() -> AutoPickExecutionContext {
        AutoPickExecutionContext {
            prompt: AutoPickPrompt {
                identity: 7,
                text_roi: bgi_task::AutoPickTextRoi {
                    x0: 0.1,
                    y0: 0.1,
                    x1: 0.2,
                    y1: 0.2,
                },
            },
            frame_id: 1,
            frame_size: (1920, 1080),
            hwnd: 0,
            task_id: 9,
            observed_at: Instant::now(),
        }
    }

    fn auto_pick_hits() -> Vec<OcrHit> {
        vec![OcrHit {
            text: "矿".into(),
            center_x: 200,
            center_y: 200,
            confidence: 0.99,
        }]
    }

    fn auto_pick_runtime() -> TriggerRuntime {
        let mut runtime = TriggerRuntime::new(false, false);
        let mut config = AutoPickConfig::default();
        config.whitelist.push("矿".into());
        runtime.set_auto_pick_config(Some(config));
        runtime
    }

    #[test]
    fn auto_pick_completion_rejects_invalid_or_unstable_context() {
        for case in [
            "task",
            "window",
            "cancelled",
            "stale",
            "paused",
            "no-config",
            "no-hits",
            "rejected-hits",
        ] {
            let mut runtime = auto_pick_runtime();
            let mut context = auto_pick_context();
            let (_, _, core) = create_control_bus(UiSnapshot::default());
            let mut task_id = Some(context.task_id);
            let mut selected_hwnd = Some(context.hwnd);
            let mut cancelled = false;
            let mut hits = auto_pick_hits();
            let mut _pause = None;
            match case {
                "task" => task_id = Some(context.task_id + 1),
                "window" => selected_hwnd = Some(context.hwnd + 1),
                "cancelled" => cancelled = true,
                "stale" => {
                    context.observed_at -=
                        bgi_task::AUTO_PICK_MAX_OBSERVATION_AGE + Duration::from_millis(1);
                }
                "paused" => {
                    _pause = Some(runtime.task_pauses().pause().unwrap());
                }
                "no-config" => runtime.set_auto_pick_config(None),
                "no-hits" => hits.clear(),
                "rejected-hits" => hits[0].text = "聊天".into(),
                _ => unreachable!(),
            }
            for _ in 0..2 {
                runtime.observe_auto_pick_prompt(Some(context.prompt.identity));
            }
            assert_eq!(
                runtime.apply_auto_pick_hits(
                    &context,
                    task_id,
                    selected_hwnd,
                    hits,
                    cancelled,
                    &core,
                ),
                0,
                "case={case}"
            );
            assert_eq!(
                runtime.observe_auto_pick_prompt(Some(context.prompt.identity)),
                AutoPickGateState::Ready(context.prompt.identity),
                "case={case}"
            );
        }
    }

    #[test]
    fn failed_checked_input_does_not_service_auto_pick_prompt() {
        let mut runtime = auto_pick_runtime();
        let context = auto_pick_context();
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        for _ in 0..2 {
            runtime.observe_auto_pick_prompt(Some(context.prompt.identity));
        }
        assert_eq!(
            runtime.apply_auto_pick_hits(
                &context,
                Some(context.task_id),
                Some(context.hwnd),
                auto_pick_hits(),
                false,
                &core,
            ),
            0
        );
        assert_eq!(
            runtime.observe_auto_pick_prompt(Some(context.prompt.identity)),
            AutoPickGateState::Ready(context.prompt.identity)
        );
    }

    #[test]
    fn auto_pick_prompt_stays_ready_after_mark_serviced_without_cooldown() {
        let mut runtime = auto_pick_runtime();
        let identity = 7;
        assert_eq!(
            runtime.observe_auto_pick_prompt(Some(identity)),
            AutoPickGateState::Ready(identity)
        );
        runtime.auto_pick_gate.mark_serviced(identity);
        assert_eq!(
            runtime.observe_auto_pick_prompt(Some(identity)),
            AutoPickGateState::Ready(identity)
        );
    }

    #[test]
    fn pathing_request_resolves_an_exact_name() {
        let mut runtime = TriggerRuntime::new(false, false);
        let snapshot = path_snapshot();

        runtime.request_pathing("Daily route", &snapshot).unwrap();
        assert_eq!(
            runtime.take_pathing_request(),
            Some(("Daily route".into(), r"D:\paths\daily.json".into()))
        );
        assert_eq!(runtime.take_pathing_request(), None);
        assert!(runtime.request_pathing("daily route", &snapshot).is_err());
        assert!(runtime.request_pathing("Daily", &snapshot).is_err());
        assert!(runtime.request_pathing("missing", &snapshot).is_err());

        let mut empty_file = snapshot.clone();
        empty_file.paths[0].file_path.clear();
        assert!(runtime.request_pathing("Daily route", &empty_file).is_err());
    }

    #[test]
    fn pathing_request_queues_during_active_and_stopping_tasks() {
        let mut runtime = TriggerRuntime::new(false, false);
        let mut snapshot = path_snapshot();

        for task_state in [
            TaskState::Pathing {
                task_id: 7,
                task_name: "Daily route".into(),
                current_index: 0,
                total_points: 2,
            },
            TaskState::Stopping {
                task_id: 7,
                task_name: "Daily route".into(),
                current_index: 0,
                total_points: 2,
            },
        ] {
            snapshot.task_state = task_state;
            runtime.request_pathing("Daily route", &snapshot).unwrap();
            assert!(runtime.has_pending_pathing());
            assert!(runtime.take_pathing_request().is_some());
            assert!(!runtime.has_pending_pathing());
        }

        runtime.request_pathing("Daily route", &snapshot).unwrap();
        let error = runtime
            .request_pathing("Daily route", &snapshot)
            .unwrap_err();
        assert!(error.contains("待处理"));
        assert!(runtime.take_pathing_request().is_some());
    }

    #[test]
    fn request_task_decisions_report_success_and_failure() {
        let mut runtime = TriggerRuntime::new(false, false);
        let snapshot = path_snapshot();
        let (client, _, core) = create_control_bus(snapshot.clone());

        runtime.process_decisions(
            vec![
                Decision {
                    trigger: "test".into(),
                    action: DecisionAction::Log("log".into()),
                },
                Decision {
                    trigger: PATH_REQUEST_TRIGGER_NAME.into(),
                    action: DecisionAction::RequestTask("Daily route".into()),
                },
                Decision {
                    trigger: PATH_REQUEST_TRIGGER_NAME.into(),
                    action: DecisionAction::RequestTask("missing".into()),
                },
                Decision {
                    trigger: "test".into(),
                    action: DecisionAction::Custom("custom".into()),
                },
            ],
            &snapshot,
            &core,
        );

        let logs = client.recent_logs();
        assert_eq!(logs.len(), 4);
        assert_eq!(logs[0].level, LogLevel::Info);
        assert_eq!(logs[0].message, "log");
        assert_eq!(logs[1].level, LogLevel::Info);
        assert!(logs[1].message.contains("Daily route"));
        assert_eq!(logs[2].level, LogLevel::Warn);
        assert!(logs[2].message.contains("missing"));
        assert_eq!(logs[3].level, LogLevel::Debug);
        assert_eq!(logs[3].message, "自定义触发器动作: custom");
        assert_eq!(
            runtime.take_pathing_request(),
            Some(("Daily route".into(), r"D:\paths\daily.json".into()))
        );
    }

    #[test]
    fn standalone_auto_pick_enables_trigger_and_emits_request() {
        let mut runtime = TriggerRuntime::new(false, false);
        assert!(!runtime.has_triggers());
        runtime.set_standalone_auto_pick(true, Some(AutoPickConfig::default()), 0x46);
        assert!(runtime.has_triggers());
        let decisions = tick(&mut runtime, 4, true);
        assert!(decisions.iter().any(|d| d.trigger == builtin_triggers::AUTO_PICK_TRIGGER_NAME));
        runtime.set_standalone_auto_pick(false, None, 0x46);
        assert!(!runtime.has_triggers());
    }

    #[test]
    fn standalone_auto_pick_keeps_firing_after_ui_grace_expires() {
        let mut runtime = TriggerRuntime::new(false, false);
        runtime.set_standalone_auto_pick(true, Some(AutoPickConfig::default()), 0x46);
        let now = Instant::now();
        let first = runtime
            .dispatcher
            .tick(&frame(1, true), now)
            .unwrap();
        assert!(first.iter().any(|d| d.trigger == builtin_triggers::AUTO_PICK_TRIGGER_NAME));

        let after_grace = runtime
            .dispatcher
            .tick(&frame(2, true), now + Duration::from_secs(31))
            .unwrap();
        assert!(after_grace.iter().any(|d| d.trigger == builtin_triggers::AUTO_PICK_TRIGGER_NAME));
    }

    #[test]
    fn should_log_pick_deduplicates_within_five_frames() {
        let mut runtime = TriggerRuntime::new(false, false);
        assert!(runtime.should_log_pick("日落果", 10));
        assert!(!runtime.should_log_pick("日落果", 11));
        assert!(!runtime.should_log_pick("日落果", 14));
        assert!(!runtime.should_log_pick("日落果", 15));
        assert!(runtime.should_log_pick("日落果", 20));
        assert!(runtime.should_log_pick("树莓", 21));
    }

    #[test]
    fn prepare_auto_pick_action_state_machine_handles_same_item_guard_prompt_absence_and_diff_item() {
        let mut runtime = TriggerRuntime::new(false, false);
        let mut config = AutoPickConfig::default();
        config.whitelist.push("白铁块".into());
        config.whitelist.push("日落果".into());
        runtime.set_auto_pick_config(Some(config));
        let ctx = auto_pick_context();
        let (_, _, core) = create_control_bus(UiSnapshot::default());
        let ore_hits = vec![OcrHit {
            text: "白铁块".into(),
            center_x: 200,
            center_y: 200,
            confidence: 0.99,
        }];

        // 首次拾取「白铁块」：立即放行并拿到排他暂停租约
        let first = runtime.prepare_auto_pick_action(
            &ctx,
            Some(ctx.task_id),
            Some(ctx.hwnd),
            ore_hits.clone(),
            false,
            false,
            &core,
        );
        assert!(first.is_some());
        let (plan1, pause1) = first.unwrap();
        assert_eq!(plan1.item_label, "白铁块");
        // 排他暂停租约持有期间，重复准备被阻断
        assert!(
            runtime
                .prepare_auto_pick_action(
                    &ctx,
                    Some(ctx.task_id),
                    Some(ctx.hwnd),
                    ore_hits.clone(),
                    false,
                    false,
                    &core,
                )
                .is_none()
        );
        drop(pause1);

        // 释放暂停后，110ms 淡出保护期内同名「白铁块」不重复砸 F
        assert!(
            runtime
                .prepare_auto_pick_action(
                    &ctx,
                    Some(ctx.task_id),
                    Some(ctx.hwnd),
                    ore_hits,
                    false,
                    false,
                    &core,
                )
                .is_none()
        );

        // 切换为不同物品「日落果」：0ms 立即放行，无冷却延迟
        let diff_hits = vec![OcrHit {
            text: "日落果".into(),
            center_x: 200,
            center_y: 200,
            confidence: 0.99,
        }];
        let second = runtime.prepare_auto_pick_action(
            &ctx,
            Some(ctx.task_id),
            Some(ctx.hwnd),
            diff_hits.clone(),
            false,
            false,
            &core,
        );
        assert!(second.is_some());
        assert_eq!(second.as_ref().unwrap().0.item_label, "日落果");
        drop(second);

        // 提示短暂消失（observe_auto_pick_prompt(None)）立刻清除同项淡出锁，第二个同名「日落果」0ms 放行
        runtime.observe_auto_pick_prompt(None);
        let third = runtime.prepare_auto_pick_action(
            &ctx,
            Some(ctx.task_id),
            Some(ctx.hwnd),
            diff_hits,
            false,
            false,
            &core,
        );
        assert!(third.is_some());
        assert_eq!(third.as_ref().unwrap().0.item_label, "日落果");
    }

    #[test]
    fn prepare_auto_pick_action_engages_bag_full_backoff_after_five_consecutive_same_item_picks() {
        let mut runtime = TriggerRuntime::new(false, false);
        let mut config = AutoPickConfig::default();
        config.whitelist.push("白铁块".into());
        runtime.set_auto_pick_config(Some(config));
        let ctx = auto_pick_context();
        let (client, _, core) = create_control_bus(UiSnapshot::default());
        let ore_hits = vec![OcrHit {
            text: "白铁块".into(),
            center_x: 200,
            center_y: 200,
            confidence: 0.99,
        }];

        for i in 0..5 {
            if let Some((_, prev_at)) = runtime.last_serviced_item.as_mut() {
                *prev_at -= Duration::from_millis(120);
            }
            let res = runtime.prepare_auto_pick_action(
                &ctx,
                Some(ctx.task_id),
                Some(ctx.hwnd),
                ore_hits.clone(),
                false,
                false,
                &core,
            );
            assert!(res.is_some(), "attempt {i} should pass before backoff");
        }

        // 第 6 次同项仍未消失：触发 1.5s 满仓退避并写警告日志
        if let Some((_, prev_at)) = runtime.last_serviced_item.as_mut() {
            *prev_at -= Duration::from_millis(120);
        }
        assert!(
            runtime
                .prepare_auto_pick_action(
                    &ctx,
                    Some(ctx.task_id),
                    Some(ctx.hwnd),
                    ore_hits.clone(),
                    false,
                    false,
                    &core,
                )
                .is_none()
        );
        assert!(runtime.auto_pick_backoff_until.is_some());
        assert!(
            client
                .recent_logs()
                .iter()
                .any(|l| l.level == LogLevel::Warn && l.message.contains("退避 1.5s"))
        );

        // 退避期内即使提示消失后重新出现也不再刷 F
        runtime.observe_auto_pick_prompt(None);
        assert!(
            runtime
                .prepare_auto_pick_action(
                    &ctx,
                    Some(ctx.task_id),
                    Some(ctx.hwnd),
                    ore_hits,
                    false,
                    false,
                    &core,
                )
                .is_none()
        );
    }

    #[test]
    fn auto_pick_fast_state_respects_pause_mode_and_force_option() {
        let mut runtime = TriggerRuntime::new(false, false);
        assert_eq!(runtime.auto_pick_fast_state(), None);

        // 独立模式开启
        runtime.set_standalone_auto_pick(true, Some(AutoPickConfig::default()), 0x46);
        assert_eq!(runtime.auto_pick_fast_state(), Some(false));
        let pause = runtime.task_pauses().pause().unwrap();
        assert_eq!(runtime.auto_pick_fast_state(), None);
        drop(pause);
        assert_eq!(runtime.auto_pick_fast_state(), Some(false));

        // 任务模式：需持有 AutoPick 租约；支持 forceInteraction（即使无名单配置）
        runtime.set_task_mode(true);
        assert_eq!(runtime.auto_pick_fast_state(), None);
        runtime.set_auto_pick_config(None);
        let force_lease = runtime
            .task_leases()
            .lease("AutoPick", json!({"forceInteraction": true}))
            .unwrap();
        assert_eq!(runtime.auto_pick_fast_state(), Some(true));
        drop(force_lease);
        assert_eq!(runtime.auto_pick_fast_state(), None);

        let normal_lease = runtime
            .task_leases()
            .lease("AutoPick", Value::Null)
            .unwrap();
        assert_eq!(runtime.auto_pick_fast_state(), None);
        runtime.set_auto_pick_config(Some(AutoPickConfig::default()));
        assert_eq!(runtime.auto_pick_fast_state(), Some(false));
        drop(normal_lease);
        assert_eq!(runtime.auto_pick_fast_state(), None);
    }

    #[test]
    fn resolve_replay_target_uses_user_log_replay_and_anchors_relative_paths() {
        assert_eq!(
            resolve_replay_target(Path::new("")),
            crate::logging::replay_dir_path()
        );
        assert_eq!(
            resolve_replay_target(Path::new("   ")),
            crate::logging::replay_dir_path()
        );
        assert_eq!(
            resolve_replay_target(Path::new("custom/test.mp4")),
            crate::config_store::app_root().join("custom/test.mp4")
        );
        let abs = std::env::temp_dir().join("clip.mp4");
        assert_eq!(resolve_replay_target(&abs), abs);
    }
}

/// 统一录制/回放目标路径：留空落到 `User/log/replay`，相对路径锚定到 `app_root`，不受命令行 CWD 影响。
fn resolve_replay_target(path: &Path) -> std::path::PathBuf {
    let trimmed = path.to_string_lossy();
    let trimmed = trimmed.trim();
    if trimmed.is_empty() {
        return crate::logging::replay_dir_path();
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        crate::config_store::app_root().join(p)
    }
}
