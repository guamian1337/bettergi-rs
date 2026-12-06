use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bgi_task::{
    AutoEatAction, AutoEatController, AutoEatObservation, AutoSkipController, Decision,
    DecisionAction, FrameContext, RuntimeError, Trigger, TriggerSpec, UiCategory,
};
use serde_json::Value;

pub(super) const PATH_REQUEST_TRIGGER_NAME: &str = "PathRequest";
pub(super) const AUTO_PICK_TRIGGER_NAME: &str = "AutoPick";
pub(super) const AUTO_PICK_FORCE_ACTION: &str = "AutoPickForce";
pub(super) const AUTO_SKIP_TRIGGER_NAME: &str = "AutoSkip";
pub(super) const AUTO_EAT_TRIGGER_NAME: &str = "AutoEat";
pub(super) const QUICK_TELEPORT_TRIGGER_NAME: &str = "QuickTeleport";
pub(super) const AUTO_FISHING_TRIGGER_NAME: &str = "AutoFishing";
/// 战斗 CD 监测触发器（预留常驻通道：`ignore_pause: true`，不受任务模式与 PauseController 暂停影响）。
pub(super) const COMBAT_CD_TRIGGER_NAME: &str = "CombatCd";

#[derive(Debug)]
pub(super) struct AutoSkipRuntimeSettings {
    pub(super) quick_advance: AtomicBool,
    pub(super) interval_ms: AtomicU64,
    pub(super) option_present: AtomicBool,
}

impl Default for AutoSkipRuntimeSettings {
    fn default() -> Self {
        Self {
            quick_advance: AtomicBool::new(true),
            interval_ms: AtomicU64::new(200),
            option_present: AtomicBool::new(false),
        }
    }
}

#[derive(Debug)]
pub(super) struct AutoEatRuntimeSettings {
    pub(super) recover_cooldown_ms: AtomicU64,
    pub(super) revive_cooldown_ms: AtomicU64,
}

impl Default for AutoEatRuntimeSettings {
    fn default() -> Self {
        Self {
            recover_cooldown_ms: AtomicU64::new(1000),
            revive_cooldown_ms: AtomicU64::new(2000),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct PathRequestTrigger {
    options: Option<PathRequestOptions>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PathRequestOptions {
    task_name: String,
    request_every_n: u64,
}

impl PathRequestTrigger {
    pub(super) fn new() -> Self {
        Self::default()
    }
}

impl Trigger for PathRequestTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: PATH_REQUEST_TRIGGER_NAME.into(),
            priority: 0,
            enabled: false,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Unknown,
            ignore_pause: false,
        }
    }

    fn on_enable(&mut self, options: &Value) -> Result<(), RuntimeError> {
        self.options = None;
        self.options = Some(parse_options(options)?);
        Ok(())
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.options = None;
        Ok(())
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        let Some(options) = &self.options else {
            return Ok(Vec::new());
        };
        if !frame.foreground || !frame.frame_id.is_multiple_of(options.request_every_n) {
            return Ok(Vec::new());
        }

        Ok(vec![Decision {
            trigger: PATH_REQUEST_TRIGGER_NAME.into(),
            action: DecisionAction::RequestTask(options.task_name.clone()),
        }])
    }
}

#[derive(Debug, Default)]
pub(super) struct AutoPickTrigger {
    enabled: bool,
    request_every_n: Option<u64>,
    force_interaction: bool,
}

impl Trigger for AutoPickTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: AUTO_PICK_TRIGGER_NAME.into(),
            priority: -10,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Unknown,
            ignore_pause: false,
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_enable(&mut self, options: &Value) -> Result<(), RuntimeError> {
        self.force_interaction = false;
        self.request_every_n = Some(1);
        if options.is_null() {
            return Ok(());
        }
        let object = options
            .as_object()
            .ok_or_else(|| auto_pick_error("选项必须是 JSON 对象"))?;
        let mut unknown: Vec<_> = object
            .keys()
            .filter(|key| {
                !matches!(
                    key.as_str(),
                    "request_every_n"
                        | "forceInteraction"
                        | "force_interaction"
                        | "textList"
                        | "TextList"
                )
            })
            .cloned()
            .collect();
        unknown.sort_unstable();
        if !unknown.is_empty() {
            return Err(auto_pick_error(format!(
                "包含未知选项: {}",
                unknown.join(", ")
            )));
        }
        if let Some(interval) = object.get("request_every_n") {
            self.request_every_n = Some(
                interval
                    .as_u64()
                    .filter(|interval| *interval > 0)
                    .ok_or_else(|| auto_pick_error("request_every_n 必须是大于 0 的整数"))?,
            );
        }
        self.force_interaction = object
            .get("forceInteraction")
            .or_else(|| object.get("force_interaction"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        // textList 在 C# 当前 AutoPickTrigger 执行链中同样未被读取，接受但不伪造筛选行为。
        Ok(())
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.request_every_n = None;
        self.force_interaction = false;
        Ok(())
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        if !frame.foreground
            || !frame
                .frame_id
                .is_multiple_of(self.request_every_n.unwrap_or(1))
        {
            return Ok(Vec::new());
        }
        Ok(vec![Decision {
            trigger: AUTO_PICK_TRIGGER_NAME.into(),
            action: DecisionAction::Custom(
                if self.force_interaction {
                    AUTO_PICK_FORCE_ACTION
                } else {
                    AUTO_PICK_TRIGGER_NAME
                }
                .into(),
            ),
        }])
    }
}

#[derive(Debug, Default)]
pub(super) struct AutoSkipTrigger {
    enabled: bool,
    controller: AutoSkipController,
    settings: Arc<AutoSkipRuntimeSettings>,
}

impl AutoSkipTrigger {
    pub(super) fn new(enabled: bool, settings: Arc<AutoSkipRuntimeSettings>) -> Self {
        Self {
            enabled,
            controller: AutoSkipController::default(),
            settings,
        }
    }
}

impl Trigger for AutoSkipTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: AUTO_SKIP_TRIGGER_NAME.into(),
            priority: 20,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Talk,
            ignore_pause: false,
        }
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.controller.reset();
        Ok(())
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        if !self.settings.quick_advance.load(Ordering::Relaxed)
            || self.settings.option_present.load(Ordering::Relaxed)
        {
            return Ok(Vec::new());
        }
        self.controller
            .set_advance_interval_ms(self.settings.interval_ms.load(Ordering::Relaxed));
        if self.controller.observe(
            frame.ui == UiCategory::Talk,
            frame.foreground,
            frame.captured_at,
        ) != bgi_task::AutoSkipEvent::Advance
        {
            return Ok(Vec::new());
        }
        Ok(vec![Decision {
            trigger: AUTO_SKIP_TRIGGER_NAME.into(),
            action: DecisionAction::Custom(AUTO_SKIP_TRIGGER_NAME.into()),
        }])
    }
}

#[derive(Debug, Default)]
pub(super) struct AutoEatTrigger {
    enabled: bool,
    controller: AutoEatController,
    observation: AutoEatObservation,
    settings: Arc<AutoEatRuntimeSettings>,
}

impl AutoEatTrigger {
    pub(super) fn new(enabled: bool, settings: Arc<AutoEatRuntimeSettings>) -> Self {
        Self {
            enabled,
            settings,
            ..Self::default()
        }
    }
}

impl Trigger for AutoEatTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: AUTO_EAT_TRIGGER_NAME.into(),
            priority: 25,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Gameplay,
            ignore_pause: false,
        }
    }

    fn observe(&mut self, observation: AutoEatObservation) {
        self.observation = observation;
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.controller.reset();
        self.observation = AutoEatObservation::default();
        Ok(())
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        self.controller.set_cooldowns(
            self.settings.recover_cooldown_ms.load(Ordering::Relaxed),
            self.settings.revive_cooldown_ms.load(Ordering::Relaxed),
        );
        let Some(action) = self.controller.observe(
            self.observation,
            frame.ui == UiCategory::Gameplay,
            frame.foreground,
            frame.captured_at,
        ) else {
            return Ok(Vec::new());
        };
        let name = match action {
            AutoEatAction::Recover => "AutoEatRecover",
            AutoEatAction::Revive => "AutoEatRevive",
        };
        Ok(vec![Decision {
            trigger: AUTO_EAT_TRIGGER_NAME.into(),
            action: DecisionAction::Custom(name.into()),
        }])
    }
}

#[derive(Debug, Default)]
pub(super) struct QuickTeleportTrigger {
    enabled: bool,
    last_probe: Option<Instant>,
}

impl Trigger for QuickTeleportTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: QUICK_TELEPORT_TRIGGER_NAME.into(),
            priority: 21,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Unknown,
            ignore_pause: false,
        }
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.last_probe = None;
        Ok(())
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        if !frame.foreground {
            return Ok(Vec::new());
        }
        if self
            .last_probe
            .is_some_and(|last| frame.captured_at.duration_since(last) < Duration::from_millis(300))
        {
            return Ok(Vec::new());
        }
        self.last_probe = Some(frame.captured_at);
        Ok(vec![Decision {
            trigger: QUICK_TELEPORT_TRIGGER_NAME.into(),
            action: DecisionAction::Custom(QUICK_TELEPORT_TRIGGER_NAME.into()),
        }])
    }
}

fn auto_pick_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::Trigger {
        name: AUTO_PICK_TRIGGER_NAME.into(),
        callback: "on_enable",
        message: message.into(),
    }
}

pub(super) fn install_builtin_triggers_with_settings(
    auto_skip: bool,
    auto_eat: bool,
    auto_skip_settings: Arc<AutoSkipRuntimeSettings>,
    auto_eat_settings: Arc<AutoEatRuntimeSettings>,
) -> Vec<Box<dyn Trigger>> {
    vec![
        Box::new(PathRequestTrigger::new()),
        Box::new(AutoPickTrigger::default()),
        Box::new(AutoSkipTrigger::new(auto_skip, auto_skip_settings)),
        Box::new(AutoEatTrigger::new(auto_eat, auto_eat_settings)),
        Box::new(QuickTeleportTrigger::default()),
        Box::new(AutoFishingTrigger::default()),
        Box::new(CombatCdTrigger::default()),
    ]
}

/// 预留给战斗 CD 监测的常驻触发器：`ignore_pause = true` 确保在任务隔离与输入暂停期间仍保持活跃。
#[derive(Debug, Default)]
pub(super) struct CombatCdTrigger {
    enabled: bool,
}

impl Trigger for CombatCdTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: COMBAT_CD_TRIGGER_NAME.into(),
            priority: 30,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Unknown,
            ignore_pause: true,
        }
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_capture(&mut self, _frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        Ok(Vec::new())
    }
}

#[derive(Debug, Default)]
pub(super) struct AutoFishingTrigger {
    enabled: bool,
    last_probe: Option<Instant>,
}

impl Trigger for AutoFishingTrigger {
    fn spec(&self) -> TriggerSpec {
        TriggerSpec {
            name: AUTO_FISHING_TRIGGER_NAME.into(),
            priority: 15,
            enabled: self.enabled,
            exclusive: false,
            background: false,
            supported_ui: UiCategory::Unknown,
            ignore_pause: false,
        }
    }

    fn on_disable(&mut self) -> Result<(), RuntimeError> {
        self.last_probe = None;
        Ok(())
    }

    fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    fn on_capture(&mut self, frame: &FrameContext<'_>) -> Result<Vec<Decision>, RuntimeError> {
        if !frame.foreground {
            return Ok(Vec::new());
        }
        if self
            .last_probe
            .is_some_and(|last| frame.captured_at.duration_since(last) < Duration::from_millis(600))
        {
            return Ok(Vec::new());
        }
        self.last_probe = Some(frame.captured_at);
        Ok(vec![Decision {
            trigger: AUTO_FISHING_TRIGGER_NAME.into(),
            action: DecisionAction::Custom(AUTO_FISHING_TRIGGER_NAME.into()),
        }])
    }
}

#[allow(dead_code)]
pub(super) fn install_builtin_triggers(auto_skip: bool, auto_eat: bool) -> Vec<Box<dyn Trigger>> {
    install_builtin_triggers_with_settings(
        auto_skip,
        auto_eat,
        Arc::new(AutoSkipRuntimeSettings::default()),
        Arc::new(AutoEatRuntimeSettings::default()),
    )
}

pub(crate) fn validate_options(options: &Value) -> Result<(), RuntimeError> {
    parse_options(options).map(|_| ())
}

fn parse_options(options: &Value) -> Result<PathRequestOptions, RuntimeError> {
    let object = options
        .as_object()
        .ok_or_else(|| options_error("选项必须是 JSON 对象"))?;

    let mut unknown: Vec<_> = object
        .keys()
        .filter(|key| !matches!(key.as_str(), "task_name" | "request_every_n"))
        .cloned()
        .collect();
    unknown.sort_unstable();
    if !unknown.is_empty() {
        return Err(options_error(format!(
            "包含未知选项: {}",
            unknown.join(", ")
        )));
    }

    let task_name = object
        .get("task_name")
        .and_then(Value::as_str)
        .filter(|name| !name.trim().is_empty())
        .ok_or_else(|| options_error("task_name 必须是非空字符串"))?;
    let request_every_n = object
        .get("request_every_n")
        .and_then(Value::as_u64)
        .filter(|interval| *interval > 0)
        .ok_or_else(|| options_error("request_every_n 必须是大于 0 的整数"))?;

    Ok(PathRequestOptions {
        task_name: task_name.to_string(),
        request_every_n,
    })
}

fn options_error(message: impl Into<String>) -> RuntimeError {
    RuntimeError::Trigger {
        name: PATH_REQUEST_TRIGGER_NAME.into(),
        callback: "on_enable",
        message: message.into(),
    }
}
