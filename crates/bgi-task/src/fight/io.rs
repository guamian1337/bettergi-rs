//! 战斗引擎 I/O 抽象（`FightIo`）。
//!
//! 引擎（[`crate::fight::engine`]）只依赖本 trait：控制流/时序/判定在引擎侧，
//! 截图、OCR、模板匹配、键鼠输入由 bgi-app 的 `WindowsFightIo` 适配器实现，
//! 单测用 Mock 注入。默认实现让适配器可渐进补齐、Mock 只实现用到的能力。

use crate::fight::avatar::CombatAvatar;

/// 技能就绪三态。识别失败必须保持 Unknown，不能推断为就绪。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum SkillCdState {
    Ready,
    Cooldown,
    #[default]
    Unknown,
}

/// E 技能分类结果；`cd_seconds` 仅在 Cooldown 且同帧 OCR 有效时提供。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ESkillReadiness {
    pub state: SkillCdState,
    pub cd_seconds: Option<f64>,
}

impl ESkillReadiness {
    pub const fn ready() -> Self {
        Self {
            state: SkillCdState::Ready,
            cd_seconds: None,
        }
    }

    pub const fn cooldown(cd_seconds: f64) -> Self {
        Self {
            state: SkillCdState::Cooldown,
            cd_seconds: Some(cd_seconds),
        }
    }

    pub const fn unknown() -> Self {
        Self {
            state: SkillCdState::Unknown,
            cd_seconds: None,
        }
    }
}

/// 队伍槽位身份的识别来源。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum RecognitionMethod {
    /// 侧边头像分类器。
    AvatarClassifier,
    /// OCR 兜底。
    Ocr,
    #[default]
    Unknown,
}

/// 一个可控队伍槽位；`position` 为游戏内 1 起的编号。
#[derive(Debug, Clone, PartialEq)]
pub struct TeamSlot {
    pub position: usize,
    /// 未识别出身份时为 None，绝不填入占位角色名。
    pub name: Option<String>,
    /// 归一化置信度（0.0..=1.0）。
    pub confidence: f64,
    pub method: RecognitionMethod,
}

impl TeamSlot {
    pub fn recognized(position: usize, name: impl Into<String>, confidence: f64) -> Self {
        Self {
            position,
            name: Some(name.into()),
            confidence: confidence.clamp(0.0, 1.0),
            method: RecognitionMethod::AvatarClassifier,
        }
    }

    pub fn unknown(position: usize) -> Self {
        Self {
            position,
            name: None,
            confidence: 0.0,
            method: RecognitionMethod::Unknown,
        }
    }
}

/// 队伍识别快照。槽位数可以少于四人；身份完整性由适配器显式报告。
#[derive(Debug, Clone, PartialEq)]
pub struct TeamRecognition {
    pub slots: Vec<TeamSlot>,
    pub player_count: usize,
    pub max_controllable_avatars: usize,
    pub is_host: bool,
    pub identities_complete: bool,
}

impl TeamRecognition {
    /// 为纯调用方/测试构造单人完整队伍；置信度未知但身份已知。
    pub fn from_names<S: AsRef<str>>(names: &[S]) -> Self {
        let identities_complete =
            !names.is_empty() && names.iter().all(|name| !name.as_ref().trim().is_empty());
        let slots = names
            .iter()
            .enumerate()
            .map(|(i, name)| {
                if name.as_ref().trim().is_empty() {
                    TeamSlot::unknown(i + 1)
                } else {
                    TeamSlot::recognized(i + 1, name.as_ref(), 1.0)
                }
            })
            .collect();
        Self {
            slots,
            player_count: 1,
            max_controllable_avatars: names.len(),
            is_host: true,
            identities_complete,
        }
    }

    /// 按槽位顺序返回已知身份。战斗入口必须另外检查 `identities_complete`。
    pub fn names(&self) -> Vec<String> {
        self.slots
            .iter()
            .filter_map(|slot| slot.name.clone())
            .collect()
    }
}

/// 战斗控制流错误。重试类错误用类型判别，禁止依赖错误文本包含关系。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FightError {
    #[error("请求重试")]
    Retry,
    #[error("{0}")]
    Revive(String),
    #[error("{0}")]
    Swimming(String),
    #[error("战斗身份识别失败：{0}")]
    Identity(String),
    #[error("切换角色失败：{name}（已尝试 {attempts} 次）")]
    Switch { name: String, attempts: u32 },
    #[error("{0}")]
    Io(String),
}

impl FightError {
    /// 仅恢复动作需要上层重试；身份和切人失败不得被通用重试分支吞掉。
    pub fn is_retry(&self) -> bool {
        matches!(self, Self::Retry | Self::Revive(_) | Self::Swimming(_))
    }
}

impl From<String> for FightError {
    fn from(value: String) -> Self {
        Self::Io(value)
    }
}

/// 引擎日志级别（适配器负责映射到 UI 事件通道；bgi-task 不依赖 bgi-control）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FightLogLevel {
    Error,
    Warn,
    Info,
    Debug,
}

/// 引擎使用的虚拟键码（C# `KeyBindingsConfig` 默认键位）。
pub mod fight_vk {
    pub const ELEMENTAL_SKILL: u16 = 0x45; // E
    pub const ELEMENTAL_BURST: u16 = 0x51; // Q
    pub const OPEN_PARTY_SETUP: u16 = 0x4C; // L（编队界面）
    pub const DROP: u16 = 0x58; // X（取消/丢弃）
    pub const JUMP: u16 = 0x20; // Space
    pub const NORMAL_ATTACK: u16 = 0x01; // VK_LBUTTON（鼠标左键）
    pub const SPRINT_MOUSE: u16 = 0x02; // VK_RBUTTON（鼠标右键）
    pub const MOVE_FORWARD: u16 = 0x57; // W
    pub const MOVE_BACKWARD: u16 = 0x53; // S
    pub const MOVE_LEFT: u16 = 0x41; // A
    pub const MOVE_RIGHT: u16 = 0x44; // D
    pub const INTERACT: u16 = 0x46; // F
    pub const ESC: u16 = 0x1B; // Esc

    /// 切换队伍成员 1-5（数字键）。
    pub fn switch_member(index: usize) -> u16 {
        // C# SimulateSwitchAction：index 1-5 → SwitchMember1..5（默认键 1-5）
        match index {
            1..=5 => 0x30 + index as u16,
            _ => 0,
        }
    }
}

/// 战斗中截图/输入/CV 的注入接口。
///
/// CV 方法返回"原语级"结果（CD 秒数、像素颜色、矩形列表），
/// 合法性校验与状态机留在引擎侧，保证纯逻辑可测。
#[allow(unused_variables)]
pub trait FightIo {
    // ---- 控制 ----

    /// 外部取消（CancellationToken 等价物）。
    fn is_cancelled(&self) -> bool {
        false
    }

    /// 睡眠；引擎在关键点之后自行检查 [`Self::is_cancelled`]。
    /// 适配器应实现为不可取消的物理等待（与 C# `Sleep(ms)` 宏语义一致处由调用点区分）。
    fn sleep_ms(&mut self, ms: u64) {
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }

    /// 日志输出（UI 事件通道 + tracing）。
    fn log(&mut self, level: FightLogLevel, message: String) {
        match level {
            FightLogLevel::Error => tracing::error!("{message}"),
            FightLogLevel::Warn => tracing::warn!("{message}"),
            _ => tracing::info!("{message}"),
        }
    }

    /// 可选的战斗失败诊断钩子；纯逻辑实现默认无操作。
    fn record_combat_failure(&mut self, _tag: &str, _state: &str) {}

    /// 释放全部按键（`InputHub.ReleaseAll()`）。
    fn release_all_keys(&mut self) {}

    // ---- 输入原语 ----

    fn key_down(&mut self, vk: u16) {}
    fn key_up(&mut self, vk: u16) {}
    /// 单击（按下后短暂保持再松开）。
    fn key_tap(&mut self, vk: u16, hold_ms: u64) {}
    fn mouse_left_click(&mut self) {}
    fn mouse_left_down(&mut self) {}
    fn mouse_left_up(&mut self) {}
    fn mouse_right_down(&mut self) {}
    fn mouse_right_up(&mut self) {}
    fn mouse_middle_click(&mut self) {}
    /// 鼠标相对移动（`MoveMouseBy`，正数右移）。
    fn mouse_move_rel(&mut self, dx: i32, dy: i32) {}
    /// 滚轮，正数向前。
    fn mouse_wheel(&mut self, notches: i32) {}

    // ---- CV 原语 ----

    /// 游戏窗口视口尺寸（寻敌旋转步进用 `宽/6` 等，默认 1920×1080）。
    fn viewport_size(&mut self) -> (i32, i32) {
        (1920, 1080)
    }

    /// 战斗前准备长生命周期视觉上下文（模型/模板/编号框缓存）。
    fn prepare_combat_vision(&mut self) -> Result<(), String> {
        Ok(())
    }

    /// 识别当前队伍。失败返回 Err（引擎不重试，适配器负责 5 次×1s 重试逻辑）。
    fn recognize_team(&mut self) -> Result<TeamRecognition, String> {
        Err("FightIo::recognize_team 未实现".to_string())
    }

    /// 当前出战角色编号（1 起）；-1 未知，-2 需重试
    /// （`PartyAvatarSideIndexHelper.GetAvatarIndexIsActiveWithContext` 语义）。
    fn active_avatar_index(&mut self) -> i32 {
        -1
    }

    /// 屏幕上是否存在任意角色编号块（`HasAnyIndexRect`，Q 动画/编队检测用）。
    fn has_any_index_rect(&mut self) -> bool {
        false
    }

    /// E 分类不可用/关闭时返回 None，引擎保留原有 OCR/CD 跟踪行为。
    /// Some(Unknown) 表示分类器已参与但无法判定，此时不得再退回 OCR 猜测。
    fn read_e_skill_state(&mut self, _config: &CombatAvatar) -> Option<ESkillReadiness> {
        None
    }

    /// 仅 E 分类不可用/关闭时使用：OCR 读取当前出战角色 E 技能剩余 CD（秒）。
    /// 返回 None = 未读到数字；引擎负责 `0 < cd <= config.skill_cd` 合法性校验。
    /// 读到有效值时适配器可不做记录，引擎统一写 [`crate::fight::avatar::record_e_cd`]。
    fn read_skill_cd(&mut self, config: &CombatAvatar) -> Option<f64> {
        None
    }

    /// 编队界面右侧"结束进度条"两像素颜色（BGR）：
    /// `[(50,768) 白块, (50,790) 黄条]`（1080p 坐标，适配器按 DPI 缩放）。
    /// None = 截图不可用。
    fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
        None
    }

    /// 左上角派蒙头像可见（主界面判定，`Bv.IsInMainUi`）。
    fn is_in_main_ui(&mut self) -> bool {
        false
    }

    /// 秘境对局结束检测（对齐 C# `AutoDomainTask.IsDomainEnd`）：
    /// 检测屏幕「挑战达成」或「自动退出」提示；非秘境战斗返回 false。
    fn is_domain_end(&mut self) -> bool {
        false
    }

    /// 处于复活确认弹窗（`Bv.IsInRevivePrompt`）。
    fn is_in_revive_prompt(&mut self) -> bool {
        false
    }

    /// 角色正在游泳（`Avatar.SwimmingConfirm`：黄色体力条连通域）。
    fn swimming_confirm(&mut self) -> bool {
        false
    }

    /// 红色血条连通域列表（`AvatarRecognition.FindBloodBars`）。
    /// 已完成：左侧 UI 区域过滤（x ≤ 200*scale 的条目不返回）。
    fn find_blood_bars(&mut self) -> Vec<(i32, i32, i32, i32)> {
        Vec::new()
    }

    /// OCR 屏幕指定矩形（1080p 逻辑坐标，适配器缩放），无结果返回 None。
    fn ocr_screen_text(&mut self, rect: (i32, i32, i32, i32)) -> Option<String> {
        None
    }

    /// 当前出战角色 Q（元素爆发）就绪状态。Unknown 时引擎不按键，也不宣称成功。
    fn burst_state(&mut self) -> SkillCdState {
        SkillCdState::Unknown
    }

    /// 当前出战角色是否处于低血量状态（`Bv.CurrentAvatarIsLowHp`，供 JSON 策略 `low-hp()` 使用）。
    fn is_current_avatar_low_hp(&mut self) -> bool {
        false
    }

    /// 视口 DPI 缩放因子（那维莱特/恰斯卡/桑多涅特化与 ScanPick 相机下移用，默认 1.0）。
    fn dpi_scale(&mut self) -> f64 {
        1.0
    }

    /// 技能图标白色冷却数字连通域检测（`AutoFightSeek.cs` `AvatarSkillAsync`）：
    /// `is_burst=false` 查 E，`true` 查 Q；连通域 > 2 返回 true（冷却中）。
    fn is_skill_icon_on_cd_by_white_pixels(&mut self, is_burst: bool) -> bool {
        false
    }

    /// 后台槽位（1..=4）Q 爆发就绪霍夫圆检测（`AutoFightSeek.cs:519-542`）。
    fn is_background_burst_ready(&mut self, slot: usize) -> bool {
        false
    }

    /// 桑多涅（木偶）红温状态特征评分（`AvatarSpecialActions.IsOverheated`）。
    fn is_sandrone_overheated(&mut self) -> bool {
        false
    }

    /// 原始 `[F]` 交互键存在性检测（对齐 C# `AutoPickAssets.PickRo`，不含自动拾取的对话/齿轮过滤副作用）。
    fn has_raw_f_key(&mut self) -> bool {
        false
    }

    // ---- 恢复动作（依赖传送/寻路基础设施，由适配器实现） ----

    /// 检测到复活弹窗后的恢复：Esc 关闭界面 + 传送七天神像复活
    /// （`Avatar.TpForRecover`）。失败返回 Err（引擎中止战斗上抛）。
    fn tp_for_recover(&mut self) -> Result<(), String> {
        Err("FightIo::tp_for_recover 未实现".to_string())
    }

    /// 战斗中检测到游泳的恢复：有 FightWaypoint 时按住右键游回战斗点，
    /// 否则传送神像（`Avatar.ThrowWhenDefeated` 游泳分支）。失败返回 Err。
    fn recover_swimming(&mut self) -> Result<(), String> {
        Err("战斗过程检测到游泳，前往七天神像重试".to_string())
    }

    // ---- 战后拾取 ----

    /// 战斗结束后掉落物拾取扫描（`ScanPickTask.Start(ct, seconds)`：
    /// 视角扫描 + 拾取提示检测 + F），由适配器组合已有 auto_pick 能力实现。
    fn pick_drops(&mut self, seconds: u64) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_recognition_preserves_non_full_layout_and_clamps_confidence() {
        let team = TeamRecognition::from_names(&["琴", "班尼特"]);
        assert_eq!(team.slots.len(), 2);
        assert_eq!(team.slots[1].position, 2);
        assert_eq!(team.names(), vec!["琴", "班尼特"]);
        assert_eq!(team.max_controllable_avatars, 2);
        assert!(team.identities_complete);

        let slot = TeamSlot::recognized(3, "钟离", 1.5);
        assert_eq!(slot.confidence, 1.0);
        assert_eq!(slot.name.as_deref(), Some("钟离"));
    }

    #[test]
    fn unknown_slot_is_not_a_known_identity() {
        let mut team = TeamRecognition::from_names(&["琴"]);
        team.slots.push(TeamSlot::unknown(2));
        team.max_controllable_avatars = 2;
        team.identities_complete = false;
        assert_eq!(team.names(), vec!["琴"]);
        assert!(!team.identities_complete);
        assert_eq!(team.slots[1].method, RecognitionMethod::Unknown);
    }

    #[test]
    fn only_recovery_errors_are_retry_signals() {
        assert!(FightError::Retry.is_retry());
        assert!(FightError::Revive("复苏".into()).is_retry());
        assert!(FightError::Swimming("游泳".into()).is_retry());
        assert!(!FightError::Identity("未知".into()).is_retry());
        assert!(
            !FightError::Switch {
                name: "钟离".into(),
                attempts: 30,
            }
            .is_retry()
        );
    }
}
