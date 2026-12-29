use serde::{Deserialize, Serialize};

use crate::config::{default_fishing_timeout, default_mining_max_shots, default_mining_timeout};

/// Capture backend mode exposed cleanly in settings and UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Default)]
pub enum CaptureMode {
    BitBlt,
    #[default]
    Wgc,
}

impl<'de> Deserialize<'de> for CaptureMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        enum CaptureModeCompat {
            BitBlt,
            Wgc,
            #[serde(other)]
            Unknown,
        }

        match CaptureModeCompat::deserialize(deserializer)? {
            CaptureModeCompat::BitBlt => Ok(Self::BitBlt),
            CaptureModeCompat::Wgc | CaptureModeCompat::Unknown => Ok(Self::Wgc),
        }
    }
}

impl CaptureMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::BitBlt => "BitBlt",
            Self::Wgc => "WGC (自研双缓冲)",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskOutcome {
    Success,
    Partial,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskReport {
    pub task_id: u64,
    pub task_name: String,
    pub outcome: TaskOutcome,
    pub runs_completed: u32,
    pub runs_requested: u32,
    pub current_index: Option<usize>,
    pub total_points: usize,
    pub failure: Option<String>,
    pub stage: String,
    pub elapsed_ms: u64,
}

/// Logical task state tracked by core and rendered in UI snapshots.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TaskState {
    #[default]
    Idle,
    Previewing,
    Pathing {
        task_id: u64,
        task_name: String,
        current_index: usize,
        total_points: usize,
    },
    Cooking {
        task_id: u64,
        task_name: String,
    },
    ClaimingRewards {
        task_id: u64,
        task_name: String,
    },
    OpeningChest {
        task_id: u64,
        task_name: String,
    },
    AutoWood {
        task_id: u64,
        task_name: String,
    },
    OneKeyExpedition {
        task_id: u64,
        task_name: String,
    },
    SalvagePreview {
        task_id: u64,
        task_name: String,
    },
    Fishing {
        task_id: u64,
        task_name: String,
    },
    Mining {
        task_id: u64,
        task_name: String,
    },
    Fighting {
        task_id: u64,
        task_name: String,
    },
    Script {
        task_id: u64,
        task_name: String,
    },
    Stopping {
        task_id: u64,
        task_name: String,
        current_index: usize,
        total_points: usize,
    },
    Error(String),
}

impl TaskState {
    pub fn is_task_active(&self) -> bool {
        matches!(
            self,
            Self::Pathing { .. }
                | Self::Cooking { .. }
                | Self::ClaimingRewards { .. }
                | Self::OpeningChest { .. }
                | Self::AutoWood { .. }
                | Self::OneKeyExpedition { .. }
                | Self::SalvagePreview { .. }
                | Self::Fishing { .. }
                | Self::Mining { .. }
                | Self::Fighting { .. }
                | Self::Script { .. }
                | Self::Stopping { .. }
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowCandidate {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathSummary {
    pub name: String,
    pub file_path: String,
    pub waypoint_count: usize,
    pub supported_count: usize,
    pub skipped_actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskLimitsConfig {
    pub reward_claim_max_clicks: usize,
    pub reward_claim_timeout_ms: u64,
    pub auto_open_chest_timeout_ms: u64,
    pub auto_open_chest_target_lost_timeout_ms: u64,
    pub auto_open_chest_verify_timeout_ms: u64,
    pub auto_wood_total_timeout_ms: u64,
    pub auto_wood_gain_timeout_ms: u64,
    pub auto_wood_login_timeout_ms: u64,
    pub auto_wood_menu_timeout_ms: u64,
    pub auto_wood_logout_confirm_timeout_ms: u64,
    pub auto_wood_empty_ocr_limit: u8,
    #[serde(default = "default_fishing_timeout")]
    pub fishing_total_timeout_ms: u64,
    #[serde(default = "default_mining_max_shots")]
    pub mining_max_shots: u8,
    #[serde(default = "default_mining_timeout")]
    pub mining_total_timeout_ms: u64,
}

impl Default for TaskLimitsConfig {
    fn default() -> Self {
        Self {
            reward_claim_max_clicks: 30,
            reward_claim_timeout_ms: 30_000,
            auto_open_chest_timeout_ms: 60_000,
            auto_open_chest_target_lost_timeout_ms: 1500,
            auto_open_chest_verify_timeout_ms: 2000,
            auto_wood_total_timeout_ms: 120_000,
            auto_wood_gain_timeout_ms: 30_000,
            auto_wood_login_timeout_ms: 90_000,
            auto_wood_menu_timeout_ms: 10_000,
            auto_wood_logout_confirm_timeout_ms: 15_000,
            auto_wood_empty_ocr_limit: 3,
            fishing_total_timeout_ms: default_fishing_timeout(),
            mining_max_shots: default_mining_max_shots(),
            mining_total_timeout_ms: default_mining_timeout(),
        }
    }
}

impl TaskLimitsConfig {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=100).contains(&self.reward_claim_max_clicks) {
            return Err("单页领取点击上限必须在 1..=100".into());
        }
        for (name, value, min, max) in [
            ("领取总超时", self.reward_claim_timeout_ms, 1000, 600_000),
            (
                "开箱总超时",
                self.auto_open_chest_timeout_ms,
                1000,
                3_600_000,
            ),
            (
                "开箱目标丢失超时",
                self.auto_open_chest_target_lost_timeout_ms,
                500,
                10_000,
            ),
            (
                "开箱验证超时",
                self.auto_open_chest_verify_timeout_ms,
                500,
                30_000,
            ),
            (
                "砍树总超时",
                self.auto_wood_total_timeout_ms,
                1000,
                3_600_000,
            ),
            (
                "砍树收益超时",
                self.auto_wood_gain_timeout_ms,
                1000,
                600_000,
            ),
            (
                "砍树登录超时",
                self.auto_wood_login_timeout_ms,
                1000,
                600_000,
            ),
            ("砍树菜单超时", self.auto_wood_menu_timeout_ms, 1000, 60_000),
            (
                "砍树退出确认超时",
                self.auto_wood_logout_confirm_timeout_ms,
                1000,
                60_000,
            ),
        ] {
            if !(min..=max).contains(&value) {
                return Err(format!("{name}必须在 {min}..={max} ms"));
            }
        }
        if !(1..=10).contains(&self.auto_wood_empty_ocr_limit) {
            return Err("砍树空 OCR 上限必须在 1..=10".into());
        }
        if !(1000..=3_600_000).contains(&self.fishing_total_timeout_ms) {
            return Err("钓鱼总超时必须在 1000..=3600000 ms".into());
        }
        if !(1..=20).contains(&self.mining_max_shots) {
            return Err("采矿射击次数上限必须在 1..=20".into());
        }
        if !(1000..=3_600_000).contains(&self.mining_total_timeout_ms) {
            return Err("采矿总超时必须在 1000..=3600000 ms".into());
        }
        Ok(())
    }
}
