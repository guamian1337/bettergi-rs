//! JS 键鼠宏执行器。
//!
//! 解析和调度不依赖 Windows；真实输入通过 [`ActionSink`] 注入，便于用模拟输入做回归。

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::Value;

pub(crate) trait ActionSink {
    fn window_size(&self) -> Result<(u32, u32), String>;
    fn dpi_scale(&self) -> f32;
    fn focus(&mut self);
    fn key_down(&mut self, vk: u16);
    fn key_up(&mut self, vk: u16);
    fn mouse_move_to(&mut self, x: i32, y: i32);
    fn mouse_move_by(&mut self, dx: i32, dy: i32);
    fn mouse_down(&mut self, button: MouseButton);
    fn mouse_up(&mut self, button: MouseButton);
    fn mouse_wheel(&mut self, notches: i32);
    fn camera_orientation(&mut self) -> Result<i32, String>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MouseButton {
    Left,
    Right,
    Middle,
}

impl MouseButton {
    fn parse(raw: Option<&str>) -> Option<Self> {
        match raw.unwrap_or("left").to_ascii_lowercase().as_str() {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MacroScript {
    #[serde(default)]
    pub macro_events: Vec<MacroEvent>,
    pub info: Option<MacroInfo>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MacroInfo {
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub width: i32,
    #[serde(default)]
    pub height: i32,
    #[serde(default = "default_dpi")]
    pub record_dpi: f64,
}

fn default_dpi() -> f64 {
    1.0
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MacroEvent {
    #[serde(rename = "type", deserialize_with = "deserialize_event_type")]
    pub event_type: MacroEventType,
    pub key_code: Option<u16>,
    #[serde(default)]
    pub mouse_x: i32,
    #[serde(default)]
    pub mouse_y: i32,
    pub mouse_button: Option<String>,
    #[serde(default)]
    pub time: f64,
    pub camera_orientation: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MacroEventType {
    KeyDown,
    KeyUp,
    MouseMoveTo,
    MouseMoveBy,
    MouseDown,
    MouseUp,
    MouseWheel,
}

impl MacroEventType {
    fn from_value(value: &Value) -> Option<Self> {
        if let Some(number) = value.as_i64() {
            return match number {
                0 => Some(Self::KeyDown),
                1 => Some(Self::KeyUp),
                2 => Some(Self::MouseMoveTo),
                3 => Some(Self::MouseMoveBy),
                4 => Some(Self::MouseDown),
                5 => Some(Self::MouseUp),
                6 => Some(Self::MouseWheel),
                _ => None,
            };
        }
        let normalized: String = value
            .as_str()?
            .chars()
            .filter(|ch| ch.is_ascii_alphanumeric())
            .collect::<String>()
            .to_ascii_lowercase();
        match normalized.as_str() {
            "keydown" => Some(Self::KeyDown),
            "keyup" => Some(Self::KeyUp),
            "mousemoveto" => Some(Self::MouseMoveTo),
            "mousemoveby" => Some(Self::MouseMoveBy),
            "mousedown" => Some(Self::MouseDown),
            "mouseup" => Some(Self::MouseUp),
            "mousewheel" => Some(Self::MouseWheel),
            _ => None,
        }
    }
}

fn deserialize_event_type<'de, D>(deserializer: D) -> Result<MacroEventType, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Value::deserialize(deserializer)?;
    MacroEventType::from_value(&value)
        .ok_or_else(|| serde::de::Error::custom(format!("未知 MacroEventType: {value}")))
}

impl MacroScript {
    pub fn parse(json: &str) -> Result<Self, String> {
        if json.trim().is_empty() {
            return Err("键鼠脚本 JSON 为空".into());
        }
        json5::from_str(json).map_err(|e| format!("键鼠脚本 JSON 解析失败: {e}"))
    }

    /// 对齐 C# `KeyMouseScript.Adapt`：绝对坐标按捕获区缩放，相对移动只按 DPI 缩放。
    pub fn adapt(&mut self, width: u32, height: u32, dpi_scale: f32) {
        let Some(info) = self.info.as_ref().filter(|i| i.width > 0 && i.height > 0) else {
            return;
        };
        for event in &mut self.macro_events {
            match event.event_type {
                MacroEventType::MouseMoveTo
                | MacroEventType::MouseDown
                | MacroEventType::MouseUp => {
                    event.mouse_x = ((event.mouse_x - info.x) as f64 * width as f64
                        / info.width as f64)
                        .round() as i32;
                    event.mouse_y = ((event.mouse_y - info.y) as f64 * height as f64
                        / info.height as f64)
                        .round() as i32;
                }
                MacroEventType::MouseMoveBy => {
                    if info.record_dpi > 0.0 {
                        event.mouse_x = (event.mouse_x as f64 / info.record_dpi * dpi_scale as f64)
                            .round() as i32;
                        event.mouse_y = (event.mouse_y as f64 / info.record_dpi * dpi_scale as f64)
                            .round() as i32;
                    }
                }
                _ => {}
            }
        }
    }
}

pub(crate) fn play_key_mouse(
    script: &str,
    cancel: &AtomicBool,
    sink: &mut dyn ActionSink,
) -> Result<(), String> {
    let mut script = MacroScript::parse(script)?;
    let (width, height) = sink.window_size()?;
    script.adapt(width, height, sink.dpi_scale());
    sink.focus();
    let started = Instant::now();
    for event in &mut script.macro_events {
        cancellable_wait_until(started, event.time, cancel)?;
        match event.event_type {
            MacroEventType::KeyDown => sink.key_down(required_key(event)?),
            MacroEventType::KeyUp => sink.key_up(required_key(event)?),
            MacroEventType::MouseMoveTo => sink.mouse_move_to(event.mouse_x, event.mouse_y),
            MacroEventType::MouseMoveBy => {
                if let Some(recorded) = event.camera_orientation {
                    let current = sink.camera_orientation()?;
                    let mut diff = (current - recorded + 180) % 360 - 180;
                    if diff < -180 {
                        diff += 360;
                    }
                    if diff != 0 && diff.abs() < 8 {
                        event.mouse_x -= diff;
                    }
                }
                sink.mouse_move_by(event.mouse_x, event.mouse_y);
            }
            MacroEventType::MouseDown => {
                sink.mouse_move_to(event.mouse_x, event.mouse_y);
                if let Some(button) = MouseButton::parse(event.mouse_button.as_deref()) {
                    sink.mouse_down(button);
                }
            }
            MacroEventType::MouseUp => {
                sink.mouse_move_to(event.mouse_x, event.mouse_y);
                if let Some(button) = MouseButton::parse(event.mouse_button.as_deref()) {
                    sink.mouse_up(button);
                }
            }
            MacroEventType::MouseWheel => {
                let notches = (event.mouse_y as f64 / 120.0) as i32;
                if notches != 0 {
                    sink.mouse_wheel(notches);
                }
            }
        }
    }
    Ok(())
}

fn required_key(event: &MacroEvent) -> Result<u16, String> {
    event
        .key_code
        .filter(|vk| *vk > 0)
        .ok_or_else(|| format!("{:?} 缺少 keyCode", event.event_type))
}

fn cancellable_wait_until(
    started: Instant,
    target_ms: f64,
    cancel: &AtomicBool,
) -> Result<(), String> {
    if !target_ms.is_finite() || target_ms < 0.0 {
        return Err(format!("宏事件时间无效: {target_ms}"));
    }
    let target = Duration::from_secs_f64(target_ms / 1000.0);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("键鼠脚本已取消".into());
        }
        let remaining = target.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

pub(crate) fn sleep_cancelable(ms: u64, cancel: &AtomicBool) -> Result<(), String> {
    let started = Instant::now();
    let total = Duration::from_millis(ms);
    loop {
        if cancel.load(Ordering::Acquire) {
            return Err("任务已取消".into());
        }
        let remaining = total.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(20)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockSink {
        calls: Mutex<Vec<String>>,
    }

    impl MockSink {
        fn push(&self, value: String) {
            self.calls.lock().unwrap().push(value);
        }
    }

    impl ActionSink for MockSink {
        fn window_size(&self) -> Result<(u32, u32), String> {
            Ok((1280, 720))
        }
        fn dpi_scale(&self) -> f32 {
            1.5
        }
        fn focus(&mut self) {
            self.push("focus".into());
        }
        fn key_down(&mut self, vk: u16) {
            self.push(format!("down:{vk}"));
        }
        fn key_up(&mut self, vk: u16) {
            self.push(format!("up:{vk}"));
        }
        fn mouse_move_to(&mut self, x: i32, y: i32) {
            self.push(format!("to:{x},{y}"));
        }
        fn mouse_move_by(&mut self, dx: i32, dy: i32) {
            self.push(format!("by:{dx},{dy}"));
        }
        fn mouse_down(&mut self, button: MouseButton) {
            self.push(format!("md:{button:?}"));
        }
        fn mouse_up(&mut self, button: MouseButton) {
            self.push(format!("mu:{button:?}"));
        }
        fn mouse_wheel(&mut self, notches: i32) {
            self.push(format!("wheel:{notches}"));
        }
        fn camera_orientation(&mut self) -> Result<i32, String> {
            Ok(2)
        }
    }

    #[test]
    fn parses_comments_trailing_commas_and_adapts_coordinates() {
        let mut script = MacroScript::parse(
            r#"{
          // comment
          info: { x: 10, y: 20, width: 1920, height: 1080, recordDpi: 1 },
          macroEvents: [
            { type: 2, mouseX: 970, mouseY: 560, time: 0 },
            { type: 3, mouseX: 10, mouseY: -20, time: 1 },
          ],
        }"#,
        )
        .unwrap();
        script.adapt(1280, 720, 1.5);
        assert_eq!(
            (
                script.macro_events[0].mouse_x,
                script.macro_events[0].mouse_y
            ),
            (640, 360)
        );
        assert_eq!(
            (
                script.macro_events[1].mouse_x,
                script.macro_events[1].mouse_y
            ),
            (15, -30)
        );
    }

    #[test]
    fn macro_executes_all_event_types_and_camera_correction() {
        let script = r#"{
          macroEvents: [
            {type:0,keyCode:69,time:0},{type:1,keyCode:69,time:0},
            {type:2,mouseX:10,mouseY:20,time:0},
            {type:3,mouseX:10,mouseY:20,cameraOrientation:0,time:0},
            {type:4,mouseButton:"Left",time:0},{type:5,mouseButton:"Left",time:0},
            {type:6,mouseY:-120,time:0}
          ]
        }"#;
        let cancel = AtomicBool::new(false);
        let mut sink = MockSink::default();
        play_key_mouse(script, &cancel, &mut sink).unwrap();
        let calls = sink.calls.lock().unwrap().join("|");
        assert!(calls.contains("down:69|up:69"), "{calls}");
        assert!(calls.contains("to:10,20"), "{calls}");
        assert!(calls.contains("by:8,20"), "{calls}");
        assert!(calls.contains("md:Left"), "{calls}");
        assert!(calls.contains("mu:Left"), "{calls}");
        assert!(calls.ends_with("wheel:-1"), "{calls}");
    }
}
