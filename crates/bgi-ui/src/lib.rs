slint::include_modules!();

mod callbacks;
mod state_sync;

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bgi_control::{
    ControlClient, CoreCommand, CoreEvent, JsSettingControlSummary, LogEntry, MAX_LOG_HISTORY,
    UiSnapshot,
};
use slint::{ComponentHandle, SharedString};
use tokio::sync::oneshot;

const MAX_LOGS: usize = MAX_LOG_HISTORY;
const MAX_EVENTS_PER_TICK: usize = 64;
const MAX_RAW_KEY_HISTORY: usize = 32;
const TOAST_TTL_NORMAL: Duration = Duration::from_secs(3);
const TOAST_TTL_ERROR: Duration = Duration::from_secs(7);
const TOAST_ERROR_PROTECT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeMode {
    #[default]
    Dark,
    Light,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavTab {
    Home,
    Triggers,
    Tasks,
    Repo,
    ScriptGroup,
    Scripts,
    Pathing,
    Capture,
    Input,
    Logs,
    Settings,
}

impl NavTab {
    pub fn index(self) -> i32 {
        match self {
            Self::Home => 0,
            Self::Triggers => 1,
            Self::Tasks => 2,
            Self::Repo => 3,
            Self::ScriptGroup => 4,
            Self::Scripts => 5,
            Self::Pathing => 6,
            Self::Capture => 7,
            Self::Input => 8,
            Self::Logs => 9,
            Self::Settings => 10,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiShellAction {
    None,
    HideToTray,
    QuitApp,
}

#[derive(Debug, Clone)]
pub(crate) enum PendingConfirmAction {
    DeleteGroup { name: String },
    RemoveGroupProject { group: String, index: i32 },
    ResetRepo,
    UnsubscribeDeleteLocal { rel_path: String },
    ResetAllHotkeys,
    ArtifactSalvageExecute { max_star: u8 },
    QuitApp,
}

#[derive(Debug, Clone)]
pub(crate) enum SettingsModalTarget {
    StandaloneJs {
        folder_name: String,
    },
    GroupProject {
        group: String,
        index: i32,
        has_params: bool,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct SettingsEditModal {
    #[allow(dead_code)]
    pub title: String,
    pub target: SettingsModalTarget,
    pub controls: Vec<JsSettingControlSummary>,
    pub values: serde_json::Value,
    pub run_num: i32,
}

pub(crate) struct UiState {
    pub client: ControlClient,
    pub last_snapshot: Arc<UiSnapshot>,
    pub snapshot_hydrated: bool,
    pub logs: VecDeque<LogEntry>,
    pub logs_hydrated: bool,
    pub last_log_seq: u64,
    pub raw_keys: VecDeque<String>,
    pub pending_replies: Vec<(String, bool, Vec<String>, oneshot::Receiver<Result<(), String>>)>,
    pub status_toast: Option<(String, bool, Instant)>,
    pub capturer_starting: bool,
    pub auto_saved_until: Option<Instant>,
    pub last_preview_seq: u64,
    pub selected_group_name: String,
    pub window_hwnds: Vec<Option<isize>>,
    pub settings_modal: Option<SettingsEditModal>,
    pub pending_confirm: Option<PendingConfirmAction>,
    pub on_theme_changed: Rc<RefCell<Option<Box<dyn Fn(bool)>>>>,
    pub last_paths_key: Option<(usize, u64, String, i32, String)>,
    pub last_repo_key: Option<(u64, u64, i32, i32, i32, String)>,
    pub repo_data_version: u64,
    pub repo_catalog_meta: Option<(usize, String, usize, usize, bool)>,
    pub repo_search_index: Vec<String>,
    pub last_repo_folders_key: Option<(u64, i32, i32)>,
    pub repo_groups_cache: Vec<String>,
    pub repo_folders_cache: Vec<String>,
    pub repo_filter_due_at: Option<Instant>,
    pub pending_repo_paths: HashSet<String>,
    pub repo_pending_version: u64,
    pub last_logs_key: Option<(u64, usize, i32, String)>,
    pub last_js_key: Option<(usize, u64, String, String)>,
    pub last_window_title: String,
}

impl UiState {
    pub(crate) fn new(mut client: ControlClient) -> Self {
        let initial = client.snapshot();
        Self {
            client,
            last_snapshot: initial,
            snapshot_hydrated: false,
            logs: VecDeque::with_capacity(MAX_LOGS),
            logs_hydrated: false,
            last_log_seq: 0,
            raw_keys: VecDeque::with_capacity(MAX_RAW_KEY_HISTORY),
            pending_replies: Vec::new(),
            status_toast: None,
            capturer_starting: false,
            auto_saved_until: None,
            last_preview_seq: 0,
            selected_group_name: String::new(),
            window_hwnds: vec![None],
            settings_modal: None,
            pending_confirm: None,
            on_theme_changed: Rc::new(RefCell::new(None)),
            last_paths_key: None,
            last_repo_key: None,
            repo_data_version: 0,
            repo_catalog_meta: None,
            repo_search_index: Vec::new(),
            last_repo_folders_key: None,
            repo_groups_cache: Vec::new(),
            repo_folders_cache: Vec::new(),
            repo_filter_due_at: None,
            pending_repo_paths: HashSet::new(),
            repo_pending_version: 0,
            last_logs_key: None,
            last_js_key: None,
            last_window_title: String::new(),
        }
    }

    pub(crate) fn send_cmd(&mut self, label: impl Into<String>, cmd: CoreCommand) {
        self.send_cmd_inner(label, cmd, false);
    }

    pub(crate) fn send_cmd_silent(&mut self, label: impl Into<String>, cmd: CoreCommand) {
        self.send_cmd_inner(label, cmd, true);
    }

    fn clear_pending_repo_paths(&mut self, paths: &[String]) {
        let mut removed = false;
        for path in paths {
            if self.pending_repo_paths.remove(path) {
                removed = true;
            }
        }
        if removed {
            self.repo_pending_version = self.repo_pending_version.wrapping_add(1);
        }
    }

    fn send_cmd_inner(&mut self, label: impl Into<String>, cmd: CoreCommand, silent_on_ok: bool) {
        let label = label.into();
        let repo_paths = match &cmd {
            CoreCommand::SubscribeRepoPaths { paths, .. }
            | CoreCommand::UnsubscribeRepoPaths { paths, .. } => paths.clone(),
            _ => Vec::new(),
        };
        match self.client.send_cmd(cmd) {
            Ok(rx) => self.pending_replies.push((label, silent_on_ok, repo_paths, rx)),
            Err(err) => {
                if label == "开始监听" || label == "停止监听" {
                    self.capturer_starting = false;
                }
                if !repo_paths.is_empty() {
                    self.clear_pending_repo_paths(&repo_paths);
                }
                self.set_toast(format!("{label} 失败: {err}"), true);
            }
        }
    }

    pub(crate) fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        if !is_error
            && let Some((_, cur_is_err, ts)) = &self.status_toast
            && *cur_is_err
            && ts.elapsed() < TOAST_ERROR_PROTECT
        {
            return;
        }
        self.status_toast = Some((msg.into(), is_error, Instant::now()));
    }

    pub(crate) fn dismiss_toast(&mut self) {
        self.status_toast = None;
    }

    pub(crate) fn poll_replies(&mut self) {
        let pending = std::mem::take(&mut self.pending_replies);
        let mut remaining = Vec::with_capacity(pending.len());
        for (label, silent_on_ok, repo_paths, mut rx) in pending {
            let is_capturer_cmd = label == "开始监听" || label == "停止监听";
            match rx.try_recv() {
                Ok(Ok(())) => {
                    if is_capturer_cmd {
                        self.capturer_starting = false;
                    }
                    if !repo_paths.is_empty() {
                        self.clear_pending_repo_paths(&repo_paths);
                    }
                    if silent_on_ok {
                        self.auto_saved_until = Some(Instant::now() + Duration::from_secs(2));
                    } else {
                        self.set_toast(format!("{label} 已完成"), false);
                    }
                }
                Ok(Err(err)) => {
                    if is_capturer_cmd {
                        self.capturer_starting = false;
                    }
                    if !repo_paths.is_empty() {
                        self.clear_pending_repo_paths(&repo_paths);
                    }
                    self.set_toast(format!("{label} 失败: {err}"), true);
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    remaining.push((label, silent_on_ok, repo_paths, rx));
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    if is_capturer_cmd {
                        self.capturer_starting = false;
                    }
                    if !repo_paths.is_empty() {
                        self.clear_pending_repo_paths(&repo_paths);
                    }
                }
            }
        }
        self.pending_replies = remaining;
        if let Some((_, is_err, ts)) = self.status_toast {
            let ttl = if is_err {
                TOAST_TTL_ERROR
            } else {
                TOAST_TTL_NORMAL
            };
            if ts.elapsed() > ttl {
                self.status_toast = None;
            }
        }
    }

    pub(crate) fn drain_events(&mut self) -> bool {
        let mut changed = false;
        if !self.logs_hydrated {
            for entry in self.client.recent_logs() {
                self.push_log(entry);
            }
            self.logs_hydrated = true;
            changed = true;
        }

        for _ in 0..MAX_EVENTS_PER_TICK {
            let Some(ev) = self.client.try_recv_event() else {
                break;
            };
            changed = true;
            match ev {
                CoreEvent::Log(entry) => self.push_log(entry),
                CoreEvent::HotkeyTriggered { action, combo } => {
                    self.set_toast(format!("触发热键 [{}] -> {}", combo, action.label()), false);
                }
                CoreEvent::RawKeyObserved {
                    vk,
                    pressed,
                    combo,
                    ..
                } => {
                    let state_str = if pressed { "按下" } else { "松开" };
                    let line = format!("{combo} (VK 0x{vk:02X}) {state_str}");
                    if self.raw_keys.len() >= MAX_RAW_KEY_HISTORY {
                        self.raw_keys.pop_front();
                    }
                    self.raw_keys.push_back(line);
                }
            }
        }
        changed
    }

    fn push_log(&mut self, entry: LogEntry) {
        if entry.seq <= self.last_log_seq {
            return;
        }
        self.last_log_seq = entry.seq;
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(entry);
    }
}

/// Slint 主窗口控制器：负责将 `ControlClient` 的状态与命令双向绑定到 `AppWindow`。
pub struct BgiSlintController {
    state: Rc<RefCell<UiState>>,
}

impl BgiSlintController {
    pub fn attach(
        window: &AppWindow,
        client: ControlClient,
        on_quit: Box<dyn Fn()>,
    ) -> Self {
        let state = Rc::new(RefCell::new(UiState::new(client)));
        callbacks::wire_callbacks(window, state.clone(), on_quit);
        let controller = Self { state };
        controller.sync_from_core(window, true);
        controller
    }

    /// 注册主题切换回调，供宿主（如 `ui_host.rs`）同步刷新 Windows DWM 标题栏深浅色。
    /// Lightweight background polling when main window is hidden/minimized.
    pub fn poll_background(&self) {
        let mut st = self.state.borrow_mut();
        st.poll_replies();
        st.drain_events();
    }

    pub fn set_on_theme_changed(&self, cb: impl Fn(bool) + 'static) {
        *self.state.borrow().on_theme_changed.borrow_mut() = Some(Box::new(cb));
    }

    /// 从 `ControlClient` 拉取最新快照、事件与画面预览，同步到 Slint 窗口。
    /// 返回当前的 `pip_active` 状态供宿主同步窗口置顶/尺寸。
    pub fn sync_from_core(&self, window: &AppWindow, force: bool) -> bool {
        let mut st = self.state.borrow_mut();
        st.poll_replies();
        let events_changed = st.drain_events();
        let snap_changed = force || !st.snapshot_hydrated || st.client.has_snapshot_update();

        if snap_changed {
            let snap = st.client.snapshot();
            let prev = if st.snapshot_hydrated {
                Some(std::mem::replace(&mut st.last_snapshot, snap.clone()))
            } else {
                st.last_snapshot = snap.clone();
                None
            };
            st.snapshot_hydrated = true;
            state_sync::apply_snapshot(window, &mut st, &snap, prev.as_deref());
        }

        if events_changed || force {
            state_sync::sync_logs_to_window(window, &mut st, force);
            state_sync::sync_raw_keys_to_window(window, &st);
        }

        let repo_debounce_due = st
            .repo_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        let repo_pending_changed = st
            .last_repo_key
            .as_ref()
            .is_some_and(|k| k.1 != st.repo_pending_version);
        if repo_debounce_due || repo_pending_changed {
            st.repo_filter_due_at = None;
            let snap = st.last_snapshot.clone();
            state_sync::sync_repo_entries_to_window(window, &mut st, &snap, false);
        }

        let preview_visible = window.get_pip_active()
            || (window.get_active_tab() == NavTab::Capture.index()
                && window.get_capture_sub_tab() == 0);
        st.client.set_preview_consumer_active(preview_visible);

        if preview_visible
            && let Some(frame) = st.client.latest_preview()
            && frame.seq != st.last_preview_seq
            && frame.width > 0
            && frame.height > 0
            && frame.rgba.len() == (frame.width as usize) * (frame.height as usize) * 4
        {
            st.last_preview_seq = frame.seq;
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                &frame.rgba,
                frame.width,
                frame.height,
            );
            window.set_preview_image(slint::Image::from_rgba8(buf));
            window.set_has_preview(true);
        }

        if st.last_snapshot.capturer_active {
            st.capturer_starting = false;
        }
        if window.get_capturer_starting() != st.capturer_starting {
            window.set_capturer_starting(st.capturer_starting);
        }
        let auto_saved_visible = st
            .auto_saved_until
            .is_some_and(|until| Instant::now() < until);
        if !auto_saved_visible {
            st.auto_saved_until = None;
        }
        if window.get_auto_saved_visible() != auto_saved_visible {
            window.set_auto_saved_visible(auto_saved_visible);
        }

        if let Some((msg, is_err, _)) = &st.status_toast {
            window.set_toast_text(SharedString::from(msg.as_str()));
            window.set_toast_is_error(*is_err);
        } else if !window.get_toast_text().is_empty() {
            window.set_toast_text(SharedString::new());
            window.set_toast_is_error(false);
        }

        st.last_snapshot.pip_active
    }

    pub fn set_tab(&self, window: &AppWindow, tab: NavTab, sub_tab: usize) {
        window.set_active_tab(tab.index());
        match tab {
            NavTab::Triggers => window.set_triggers_sub_tab(sub_tab as i32),
            NavTab::Tasks => window.set_tasks_sub_tab(sub_tab as i32),
            NavTab::Scripts => window.set_scripts_sub_tab(sub_tab as i32),
            NavTab::Capture => window.set_capture_sub_tab(sub_tab as i32),
            NavTab::Settings => window.set_settings_sub_tab(sub_tab as i32),
            _ => {}
        }
    }

    pub fn set_theme(&self, window: &AppWindow, mode: ThemeMode) {
        let dark = matches!(mode, ThemeMode::Dark);
        window.global::<Theme>().set_dark(dark);
        window.set_dark_theme(dark);
        if let Some(cb) = self.state.borrow().on_theme_changed.borrow().as_ref() {
            cb(dark);
        }
    }

    pub fn import_dropped_files(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let mut st = self.state.borrow_mut();
        st.send_cmd("拖入路线文件", CoreCommand::ImportPathingFiles { paths });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bgi_control::create_control_bus;

    #[test]
    fn nav_tab_indices_are_contiguous() {
        let tabs = [
            NavTab::Home,
            NavTab::Triggers,
            NavTab::Tasks,
            NavTab::Repo,
            NavTab::ScriptGroup,
            NavTab::Scripts,
            NavTab::Pathing,
            NavTab::Capture,
            NavTab::Input,
            NavTab::Logs,
            NavTab::Settings,
        ];
        for (i, tab) in tabs.into_iter().enumerate() {
            assert_eq!(tab.index(), i as i32);
        }
    }

    #[test]
    fn ui_state_hydrates_logs_and_deduplicates_seq() {
        let (client, _disp, core) = create_control_bus(UiSnapshot::default());
        core.emit_log(bgi_control::LogLevel::Info, "Test", "hello 1");
        core.emit_log(bgi_control::LogLevel::Warn, "Test", "hello 2");

        let mut st = UiState::new(client);
        assert!(st.drain_events());
        assert_eq!(st.logs.len(), 2);
        assert_eq!(st.last_log_seq, 2);

        // Drain again without new events -> no duplicate
        let _ = st.drain_events();
        assert_eq!(st.logs.len(), 2);
    }
}
