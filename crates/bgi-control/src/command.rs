use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;

use crate::config::*;
use crate::hotkey::{HotkeyAction, HotkeyBinding};
use crate::snapshot::BatchScriptGroupProject;
use crate::task::CaptureMode;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LogLevel {
    Debug,
    Info,
    Warn,
    Error,
}

impl LogLevel {
    pub fn tag(self) -> &'static str {
        match self {
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
        }
    }

    pub fn rank(self) -> u8 {
        match self {
            Self::Debug => 0,
            Self::Info => 1,
            Self::Warn => 2,
            Self::Error => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub timestamp: String,
    pub level: LogLevel,
    pub target: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<u64>,
    #[serde(default)]
    pub unix_ms: u64,
}

/// Events sent over bounded mpsc from core to UI (`try_send` on core side).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CoreEvent {
    Log(LogEntry),
    HotkeyTriggered {
        action: HotkeyAction,
        combo: String,
    },
    RawKeyObserved {
        vk: u16,
        scan_code: u16,
        extended: bool,
        pressed: bool,
        combo: String,
    },
}

/// Commands sent from UI/Tray to core with optional completion receipt.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum CoreCommand {
    RefreshWindows,
    SelectWindow {
        hwnd: Option<isize>,
    },
    SetCaptureMode(CaptureMode),
    SetCapturerActive(bool),
    SetPreviewEnabled(bool),
    SetCaptureNoRender(bool),
    SetPreviewFps(u32),
    CaptureSingleFrame,
    StartFrameRecording(String),
    StopFrameRecording,
    StartFrameReplay(String),
    StopFrameReplay,
    SetPathingDir(String),
    BrowsePathingDir,
    OpenPathingDir,
    BrowseImportPathingFiles,
    ImportPathingFiles {
        paths: Vec<String>,
    },
    SetPathingRuns(u32),
    SetPathingLoopDelayMs(u64),
    SetPathingWaitForLoading(bool),
    SetPathingAutoPick(bool),
    SetAutoPickOptions {
        mode: AutoPickListMode,
        fuzzy: bool,
        key: String,
        custom_words: String,
        #[serde(default = "default_true")]
        rec_only: bool,
    },
    SetAutoSkipEnabled(bool),
    SetAutoSkipOptions {
        quick_advance: bool,
        interval_ms: u64,
        option_mode: AutoSkipOptionMode,
        option_delay_ms: u64,
        custom_options: String,
        submit_goods: bool,
    },
    SetAutoEatEnabled(bool),
    SetAutoEatOptions {
        recover_cooldown_ms: u64,
        revive_cooldown_ms: u64,
    },
    SetQuickTeleportEnabled(bool),
    SetQuickTeleportOptions {
        list_click_delay_ms: u64,
        wait_panel_delay_ms: u64,
        require_alt: bool,
    },
    RefreshFightStrategies,
    SetAutoFightConfig(AutoFightConfig),
    StartAutoFight {
        strategy: String,
        timeout_secs: u64,
    },
    SetTelemetryJsonlEnabled(bool),
    SetDebugSaveWaypointScreenshots(bool),
    OpenTracesDir,
    SetAutoCookIntervalMs(u64),
    SetAutoCookStopOnRecover(bool),
    SetAutoCookTimeoutMs(u64),
    SetAssetsDir(String),
    SetPreferredProcess(String),
    SetRestoreFocusOnLost(bool),
    SetUiRenderMode(String),
    SetWgcReadbackMode(String),
    SetMapZoomWheelIntervalMs(u64),
    SetOpenCvThreads(i32),
    SetMapPerfPreset(String),
    SetEnableESkillClassify(bool),
    RefreshPaths,
    SelectPath {
        file_path: String,
    },
    ProbeWeaponDetails,
    ProbeTalentDetails,
    ProbeCharacterAttributes,
    StartMining,
    BeginHotkeyCapture(Option<HotkeyAction>),
    UpdateHotkey(HotkeyBinding),
    StartBasicPathing,
    StartAutoCook,
    ClaimCurrentPageRewards,
    ClaimVisiblePageRewards,
    OpenCurrentChest,
    StartAutoWood {
        verify_gain: bool,
    },
    StartOneKeyExpedition,
    StartArtifactSalvagePreview,
    StartFishing {
        dry_run: bool,
    },
    SetFishingDryRun(bool),
    SetAutoFishingTriggerEnabled(bool),
    SetSkillCdConfig(SkillCdConfig),
    RefreshJsScripts,
    OpenJsScriptDir,
    BrowseImportJsScriptDir,
    ImportJsScriptDirs {
        paths: Vec<String>,
    },
    SaveJsStandaloneSettings {
        folder_name: String,
        settings: serde_json::Value,
    },
    StartJsScript {
        folder_name: String,
    },
    StopActiveScript,
    StartKeyMouseScript {
        name: String,
    },
    RenameKeyMouseScript {
        old_name: String,
        new_name: String,
    },
    DeleteKeyMouseScript {
        name: String,
    },
    StartQuickSereniteaPot,
    StartQuickBuy,
    StartQuickForge,
    RunQuickEnhanceArtifact,
    RunTurnAroundMacro,
    StartArtifactSalvageExecute {
        max_star: u8,
    },
    StartContinuousFishing {
        dry_run: bool,
    },
    StartKeyMouseRecording,
    StopKeyMouseRecording {
        name: Option<String>,
    },
    SetMacroConfig(MacroConfig),
    SetAutoDomainConfig(AutoDomainConfig),
    StartAutoDomain(AutoDomainConfig),
    SetAutoLeyLineConfig(AutoLeyLineConfig),
    StartAutoLeyLineOutcrop(AutoLeyLineConfig),
    SetAutoMusicGameConfig(AutoMusicGameConfig),
    StartAutoMusicGame(AutoMusicGameConfig),
    SetAutoBossConfig(AutoBossConfig),
    StartAutoBoss(AutoBossConfig),
    SetAutoStygianConfig(AutoStygianConfig),
    StartAutoStygian(AutoStygianConfig),
    SetUseRedeemCodeConfig(UseRedeemCodeConfig),
    StartUseRedeemCode(UseRedeemCodeConfig),
    SetOneDragonConfig(OneDragonConfig),
    SetOneDragonProfiles {
        profiles: Vec<OneDragonConfig>,
        active_name: String,
    },
    StartOneDragon(OneDragonConfig),
    ProbeCharacterProfile,
    SetMapMaskConfig(MapMaskConfig),
    SetHtmlMaskConfig(HtmlMaskConfig),
    SetPictureInPictureEnabled(bool),
    /// 配置组：刷新列表（从 User/ScriptGroup 重新加载）。
    RefreshScriptGroups,
    /// 配置组：按名称启动，可选从断点项目索引开始。
    StartScriptGroup {
        name: String,
        from_index: Option<i32>,
    },
    /// 配置组：停止并保留断点。
    StopScriptGroup,
    /// 配置组：新建空组。
    CreateScriptGroup {
        name: String,
    },
    /// 配置组：按模板新建组（"" = 空白清单，"one_dragon" = 每日一条龙默认步骤）。
    CreateScriptGroupWithTemplate {
        name: String,
        template: String,
    },
    /// 配置组：删除组（同时删除其 JSON 文件）。
    DeleteScriptGroup {
        name: String,
    },
    /// 配置组：重命名组。
    RenameScriptGroup {
        old_name: String,
        new_name: String,
    },
    /// 配置组：复制组。
    DuplicateScriptGroup {
        source_name: String,
        new_name: String,
    },
    /// 配置组：新增一个项目。
    AddScriptGroupProject {
        group: String,
        project_type: String,
        folder_name: String,
        name: String,
    },
    /// 配置组：批量新增多个项目。
    BatchAddScriptGroupProjects {
        group: String,
        items: Vec<BatchScriptGroupProject>,
    },
    /// 配置组：启用或禁用单个项目。
    ToggleScriptGroupProject {
        group: String,
        index: i32,
        enabled: bool,
    },
    /// 配置组：原子地全部启用或全部禁用组内项目（单次落盘与单次快照推送）。
    SetAllScriptGroupProjectsEnabled {
        group: String,
        enabled: bool,
    },
    /// 配置组：移动项目顺序并重排序号。
    MoveScriptGroupProject {
        group: String,
        index: i32,
        target_index: i32,
    },
    /// 配置组：更新单个项目的运行次数或 JS 参数配置。
    UpdateScriptGroupProject {
        group: String,
        index: i32,
        run_num: i32,
        js_script_settings: Option<serde_json::Value>,
    },
    /// 配置组：更新组级选项（如完成后推送通知）。
    UpdateScriptGroupOptions {
        group: String,
        notify_on_complete: bool,
    },
    /// 配置组：更新组级独立任务设置（跟随全局或使用本组独立覆写）。
    UpdateScriptGroupTaskOverrides {
        group: String,
        overrides: GroupTaskOverrides,
    },
    /// 配置组：删除一个项目（按索引）。
    RemoveScriptGroupProject {
        group: String,
        index: i32,
    },
    StopPathing,
    SetScriptRepoConfig(ScriptRepoConfig),
    SetRepoDeleteLocalOnUnsub(bool),
    UpdateScriptRepo,
    CancelUpdateCenterRepo,
    BrowseImportRepoZip,
    ImportRepoZip {
        path: String,
    },
    ResetScriptRepo,
    SubscribeRepoPaths {
        paths: Vec<String>,
        add_to_group: Option<String>,
    },
    UnsubscribeRepoPaths {
        paths: Vec<String>,
        delete_local: bool,
    },
    UpdateAllSubscribedScripts,
    ImportSubscriptionUri {
        uri: String,
    },
    OpenReposDir,
    SetNotificationConfig(NotificationConfig),
    TestNotification {
        channel: String,
    },
    SetGenshinStartConfig(GenshinStartConfig),
    DetectGenshinInstallPath,
    BrowseGenshinInstallPath,
    LaunchGenshinGame,
    SetDarkTheme {
        dark: bool,
    },
    SetWindowGeometry {
        x: Option<i32>,
        y: Option<i32>,
        width: Option<u32>,
        height: Option<u32>,
    },
    ResetHotkey {
        action: HotkeyAction,
    },
    ClearHotkey {
        action: HotkeyAction,
    },
    ResetAllHotkeys,
    ExportDiagnosticBundle,
    OpenLogDir,
    EmergencyStop,
    ShutdownCore,
}

pub struct CommandEnvelope {
    pub cmd: CoreCommand,
    pub reply: oneshot::Sender<Result<(), String>>,
}
