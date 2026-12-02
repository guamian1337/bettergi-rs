use serde::{Deserialize, Serialize};

/// Supported global hotkey actions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HotkeyAction {
    StartStopPathing,
    EmergencyStop,
    TogglePreview,
    TestPing,
}

impl HotkeyAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::StartStopPathing => "启动 / 停止基础寻路",
            Self::EmergencyStop => "全局急停 (释放按键)",
            Self::TogglePreview => "开关抓图预览",
            Self::TestPing => "热键测试信号",
        }
    }
}

/// Physical modifier keys tracked by `RawInputHub`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct ModifierMask {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub win: bool,
}

impl ModifierMask {
    pub fn format_prefix(self) -> String {
        let mut parts = Vec::with_capacity(4);
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        if self.win {
            parts.push("Win");
        }
        parts.join("+")
    }
}

/// Format a human-readable Win32 virtual-key + modifier string.
pub fn format_hotkey(modifiers: ModifierMask, vk: u16) -> String {
    let key_name = vk_name(vk);
    let prefix = modifiers.format_prefix();
    if prefix.is_empty() {
        key_name
    } else {
        format!("{prefix}+{key_name}")
    }
}

/// Minimal readable Win32 virtual key naming table.
pub fn vk_name(vk: u16) -> String {
    match vk {
        0 => "未绑定".to_string(),
        0x08 => "Backspace".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x13 => "Pause".to_string(),
        0x1B => "Esc".to_string(),
        0x20 => "Space".to_string(),
        0x21 => "PageUp".to_string(),
        0x22 => "PageDown".to_string(),
        0x23 => "End".to_string(),
        0x24 => "Home".to_string(),
        0x25 => "Left".to_string(),
        0x26 => "Up".to_string(),
        0x27 => "Right".to_string(),
        0x28 => "Down".to_string(),
        0x2C => "PrintScreen".to_string(),
        0x2D => "Insert".to_string(),
        0x2E => "Delete".to_string(),
        0x30..=0x39 => format!("{}", (vk as u8) as char),
        0x41..=0x5A => format!("{}", (vk as u8) as char),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        0x70..=0x87 => format!("F{}", vk - 0x6F),
        0xA0 => "LShift".to_string(),
        0xA1 => "RShift".to_string(),
        0xA2 => "LCtrl".to_string(),
        0xA3 => "RCtrl".to_string(),
        0xA4 => "LAlt".to_string(),
        0xA5 => "RAlt".to_string(),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xC0 => "`".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xDE => "'".to_string(),
        _ => format!("VK(0x{vk:02X})"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub action: HotkeyAction,
    pub vk: u16,
    pub modifiers: ModifierMask,
}

impl HotkeyBinding {
    pub fn display_combo(&self) -> String {
        format_hotkey(self.modifiers, self.vk)
    }
}
