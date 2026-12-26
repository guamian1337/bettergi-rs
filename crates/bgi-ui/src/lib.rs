pub use bgi_ui_slint::{AppWindow, CaptureStore, HomeStore, LogsStore, ModalStore, PathingStore, RepoStore, ScriptGroupStore, ScriptsStore, SettingsStore, ShellStore, TasksStore, TriggersStore};
use bgi_ui_slint::*;

mod callbacks;
#[macro_use]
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
const TOAST_TTL_ACTION: Duration = Duration::from_secs(6);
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

#[derive(Debug, Clone)]
pub(crate) enum PendingConfirmAction {
    DeleteGroup { name: String },
    DeleteOneDragonProfile { name: String },
    ResetRepo,
    ResetAllHotkeys,
    ArtifactSalvageExecute { max_star: u8 },
    BatchAddPathsToGroup {
        group: String,
        items: Vec<bgi_control::BatchScriptGroupProject>,
    },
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
        missing_script_folder: Option<String>,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct SettingsEditModal {
    pub target: SettingsModalTarget,
    pub controls: Vec<JsSettingControlSummary>,
    pub visible_indices: Vec<usize>,
    pub values: serde_json::Value,
    pub run_num: i32,
}

pub(crate) enum PendingCommandMeta {
    None,
    CapturerToggle,
    SelectGroupOnOk(String),
    RepoPaths(Vec<String>),
    RepoSubscribeToGroup {
        paths: Vec<String>,
        group: String,
        count: usize,
    },
    RenameGroup { old_name: String, new_name: String },
}

const PENDING_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct PendingReply {
    pub label: String,
    pub silent_on_ok: bool,
    pub ok_toast: Option<String>,
    pub meta: PendingCommandMeta,
    pub sent_at: Instant,
    pub rx: oneshot::Receiver<Result<(), String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToastAction {
    RepoAddedToGroup { group: String },
}

impl ToastAction {
    pub(crate) fn primary_label(&self) -> &'static str {
        match self {
            Self::RepoAddedToGroup { .. } => "去查看",
        }
    }

    pub(crate) fn secondary_label(&self) -> &'static str {
        match self {
            Self::RepoAddedToGroup { .. } => "立即运行",
        }
    }
}

pub(crate) struct StatusToast {
    pub(crate) text: String,
    pub(crate) is_error: bool,
    pub(crate) action: Option<ToastAction>,
    pub(crate) created_at: Instant,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct AddProjectKey {
    pub tab: i32,
    pub id: String,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct AddProjectSelection {
    order: Vec<AddProjectKey>,
    by_tab: [HashSet<String>; 4],
}

impl AddProjectSelection {
    pub(crate) fn contains(&self, tab: i32, id: &str) -> bool {
        usize::try_from(tab)
            .ok()
            .and_then(|t| self.by_tab.get(t))
            .is_some_and(|set| set.contains(id))
    }

    pub(crate) fn insert(&mut self, tab: i32, id: impl Into<String>) -> bool {
        let Ok(t) = usize::try_from(tab) else {
            return false;
        };
        let Some(set) = self.by_tab.get_mut(t) else {
            return false;
        };
        let id = id.into();
        if set.insert(id.clone()) {
            self.order.push(AddProjectKey { tab, id });
            true
        } else {
            false
        }
    }

    pub(crate) fn remove(&mut self, tab: i32, id: &str) -> bool {
        let Ok(t) = usize::try_from(tab) else {
            return false;
        };
        let Some(set) = self.by_tab.get_mut(t) else {
            return false;
        };
        if set.remove(id) {
            self.order.retain(|k| k.tab != tab || k.id != id);
            true
        } else {
            false
        }
    }

    pub(crate) fn clear(&mut self) {
        self.order.clear();
        for set in &mut self.by_tab {
            set.clear();
        }
    }

    pub(crate) fn drain_ordered(&mut self) -> Vec<AddProjectKey> {
        for set in &mut self.by_tab {
            set.clear();
        }
        std::mem::take(&mut self.order)
    }

    pub(crate) fn len(&self) -> usize {
        self.order.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn tab_count(&self, tab: i32) -> usize {
        usize::try_from(tab)
            .ok()
            .and_then(|t| self.by_tab.get(t))
            .map_or(0, HashSet::len)
    }

    pub(crate) fn tab_counts(&self) -> [i32; 4] {
        [
            self.by_tab[0].len() as i32,
            self.by_tab[1].len() as i32,
            self.by_tab[2].len() as i32,
            self.by_tab[3].len() as i32,
        ]
    }

    pub(crate) fn ordered(&self) -> &[AddProjectKey] {
        &self.order
    }
}

pub(crate) struct UiState {
    pub client: ControlClient,
    pub last_snapshot: Arc<UiSnapshot>,
    pub snapshot_hydrated: bool,
    pub logs: VecDeque<LogEntry>,
    pub logs_hydrated: bool,
    pub last_log_seq: u64,
    pub raw_keys: VecDeque<String>,
    pub raw_keys_ver: u64,
    pub last_raw_keys_ver: u64,
    pub pending_replies: Vec<PendingReply>,
    pub status_toast: Option<StatusToast>,
    pub capturer_starting: bool,
    pub auto_saved_until: Option<Instant>,
    pub last_preview_seq: u64,
    pub selected_group_name: String,
    pub window_hwnds: Vec<Option<isize>>,
    pub settings_modal: Option<SettingsEditModal>,
    pub pending_confirm: Option<PendingConfirmAction>,
    pub on_theme_changed: Rc<RefCell<Option<Rc<dyn Fn(bool)>>>>,
    pub last_paths_key: Option<state_sync::PathsFilterKey>,
    pub last_path_target_group: String,
    pub expanded_pathing_dirs: HashSet<String>,
    pub pathing_expand_version: u64,
    pub path_filter_due_at: Option<Instant>,
    pub js_filter_due_at: Option<Instant>,
    pub last_repo_key: Option<state_sync::RepoFilterKey>,
    pub repo_data_version: u64,
    pub repo_sub_version: u64,
    pub repo_entries_meta: Option<state_sync::RepoEntriesMeta>,
    pub repo_sub_meta: Option<state_sync::RepoSubMeta>,
    pub repo_search_index: Vec<String>,
    pub repo_model: Option<Rc<state_sync::RepoFilteredModel>>,
    pub expanded_repo_dirs: HashSet<String>,
    pub repo_expand_version: u64,
    pub repo_filter_due_at: Option<Instant>,
    pub pending_repo_paths: HashSet<String>,
    pub repo_pending_version: u64,
    pub selected_repo_paths: HashSet<String>,
    pub repo_selection_version: u64,
    pub add_project_selected: AddProjectSelection,
    pub add_project_modal_tab: i32,
    pub add_project_target_group: String,
    pub add_project_only_unadded: bool,
    pub add_project_expanded_dirs: HashSet<String>,
    pub add_project_filter_due_at: Option<Instant>,
    pub last_logs_key: Option<state_sync::LogsFilterKey>,
    pub log_filter_due_at: Option<Instant>,
    pub dropped_log_events: u64,
    pub filtered_logs_model: Rc<slint::VecModel<LogItem>>,
    pub filtered_logs_filter: Option<state_sync::LogFilterKey>,
    pub filtered_logs_last_seq: u64,
    pub last_recent_log_seq: u64,
    pub last_js_key: Option<state_sync::JsFilterKey>,
    pub last_script_groups_key: Option<state_sync::ScriptGroupsKey>,
    pub last_window_title_key: Option<state_sync::WindowTitleKey>,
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
            raw_keys_ver: 0,
            last_raw_keys_ver: u64::MAX,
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
            last_path_target_group: String::new(),
            expanded_pathing_dirs: HashSet::new(),
            pathing_expand_version: 0,
            path_filter_due_at: None,
            js_filter_due_at: None,
            last_repo_key: None,
            repo_data_version: 0,
            repo_sub_version: 0,
            repo_entries_meta: None,
            repo_sub_meta: None,
            repo_search_index: Vec::new(),
            repo_model: None,
            expanded_repo_dirs: HashSet::new(),
            repo_expand_version: 0,
            repo_filter_due_at: None,
            pending_repo_paths: HashSet::new(),
            repo_pending_version: 0,
            selected_repo_paths: HashSet::new(),
            repo_selection_version: 0,
            add_project_selected: AddProjectSelection::default(),
            add_project_modal_tab: 0,
            add_project_target_group: String::new(),
            add_project_only_unadded: false,
            add_project_expanded_dirs: HashSet::new(),
            add_project_filter_due_at: None,
            last_logs_key: None,
            log_filter_due_at: None,
            dropped_log_events: 0,
            filtered_logs_model: Rc::new(slint::VecModel::default()),
            filtered_logs_filter: None,
            filtered_logs_last_seq: 0,
            last_recent_log_seq: 0,
            last_js_key: None,
            last_script_groups_key: None,
            last_window_title_key: None,
        }
    }

    pub(crate) fn send_cmd(&mut self, label: impl Into<String>, cmd: CoreCommand) {
        self.send_cmd_inner(label, cmd, false, None, None);
    }

    pub(crate) fn send_cmd_silent(&mut self, label: impl Into<String>, cmd: CoreCommand) {
        self.send_cmd_inner(label, cmd, true, None, None);
    }

    pub(crate) fn send_cmd_with_ok_toast(
        &mut self,
        label: impl Into<String>,
        cmd: CoreCommand,
        ok_toast: impl Into<String>,
    ) {
        self.send_cmd_inner(label, cmd, false, Some(ok_toast.into()), None);
    }

    pub(crate) fn send_cmd_select_group_on_ok(
        &mut self,
        label: impl Into<String>,
        cmd: CoreCommand,
        group: String,
    ) {
        self.send_cmd_inner(label, cmd, false, None, Some(PendingCommandMeta::SelectGroupOnOk(group)));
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

    fn finish_pending_meta(&mut self, meta: PendingCommandMeta, succeeded: bool) {
        match meta {
            PendingCommandMeta::CapturerToggle => self.capturer_starting = false,
            PendingCommandMeta::SelectGroupOnOk(name) => {
                if succeeded {
                    self.selected_group_name = name;
                }
            }
            PendingCommandMeta::RepoPaths(paths)
            | PendingCommandMeta::RepoSubscribeToGroup { paths, .. } => {
                self.clear_pending_repo_paths(&paths);
            }
            PendingCommandMeta::RenameGroup { old_name, new_name } => {
                if succeeded && self.selected_group_name == old_name {
                    self.selected_group_name = new_name;
                }
            }
            PendingCommandMeta::None => {}
        }
    }

    fn send_cmd_inner(
        &mut self,
        label: impl Into<String>,
        cmd: CoreCommand,
        silent_on_ok: bool,
        ok_toast: Option<String>,
        meta_override: Option<PendingCommandMeta>,
    ) {
        let label = label.into();
        let meta = if let Some(m) = meta_override {
            m
        } else {
            match &cmd {
                CoreCommand::SetCapturerActive(_) => PendingCommandMeta::CapturerToggle,
                CoreCommand::SubscribeRepoPaths {
                    paths,
                    add_to_group: Some(group),
                } => PendingCommandMeta::RepoSubscribeToGroup {
                    count: paths.len(),
                    paths: paths.clone(),
                    group: group.clone(),
                },
                CoreCommand::SubscribeRepoPaths {
                    paths,
                    add_to_group: None,
                }
                | CoreCommand::UnsubscribeRepoPaths { paths, .. } => {
                    PendingCommandMeta::RepoPaths(paths.clone())
                }
                CoreCommand::RenameScriptGroup { old_name, new_name } => {
                    PendingCommandMeta::RenameGroup {
                        old_name: old_name.clone(),
                        new_name: new_name.clone(),
                    }
                }
                _ => PendingCommandMeta::None,
            }
        };
        match self.client.send_cmd(cmd) {
            Ok(rx) => self.pending_replies.push(PendingReply {
                label,
                silent_on_ok,
                ok_toast,
                meta,
                sent_at: Instant::now(),
                rx,
            }),
            Err(err) => {
                self.finish_pending_meta(meta, false);
                tracing::error!(target: "bgi::ui", label = %label, error = %err, "command dispatch failed");
                self.set_toast(format_command_error(&label, &err.to_string()), true);
            }
        }
    }

    pub(crate) fn set_toast(&mut self, msg: impl Into<String>, is_error: bool) {
        let text = msg.into();
        if is_error {
            tracing::error!(target: "bgi::ui", "{text}");
        }
        if !is_error
            && let Some(StatusToast { is_error: cur_is_err, created_at: ts, .. }) = &self.status_toast
            && *cur_is_err
            && ts.elapsed() < TOAST_ERROR_PROTECT
        {
            return;
        }
        self.status_toast = Some(StatusToast {
            text,
            is_error,
            action: None,
            created_at: Instant::now(),
        });
    }

    pub(crate) fn set_toast_with_action(&mut self, msg: impl Into<String>, action: ToastAction) {
        let text = msg.into();
        if let Some(StatusToast { is_error: cur_is_err, created_at: ts, .. }) = &self.status_toast
            && *cur_is_err
            && ts.elapsed() < TOAST_ERROR_PROTECT
        {
            return;
        }
        self.status_toast = Some(StatusToast {
            text,
            is_error: false,
            action: Some(action),
            created_at: Instant::now(),
        });
    }

    pub(crate) fn dismiss_toast(&mut self) {
        self.status_toast = None;
    }

    pub(crate) fn poll_replies(&mut self) {
        let pending = std::mem::take(&mut self.pending_replies);
        let mut remaining = Vec::with_capacity(pending.len());
        for mut reply in pending {
            match reply.rx.try_recv() {
                Ok(Ok(())) => match reply.meta {
                    PendingCommandMeta::RepoSubscribeToGroup {
                        paths,
                        group,
                        count,
                    } => {
                        self.clear_pending_repo_paths(&paths);
                        if reply.silent_on_ok {
                            self.auto_saved_until = Some(Instant::now() + Duration::from_secs(2));
                        }
                        self.set_toast_with_action(
                            format!("已将 {count} 项加入自由清单「{group}」"),
                            ToastAction::RepoAddedToGroup { group },
                        );
                    }
                    other => {
                        self.finish_pending_meta(other, true);
                        if let Some(msg) = reply.ok_toast {
                            self.set_toast(msg, false);
                        } else if reply.silent_on_ok {
                            self.auto_saved_until = Some(Instant::now() + Duration::from_secs(2));
                        } else {
                            self.set_toast(format!("{}已完成", reply.label), false);
                        }
                    }
                },
                Ok(Err(err)) => {
                    self.finish_pending_meta(reply.meta, false);
                    tracing::error!(target: "bgi::ui", label = %reply.label, error = %err, "command execution failed");
                    self.set_toast(format_command_error(&reply.label, &err), true);
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    if reply.sent_at.elapsed() >= PENDING_REPLY_TIMEOUT {
                        self.finish_pending_meta(reply.meta, false);
                        self.set_toast(
                            format!("{}超时未响应，请稍后重试或查看运行日志", reply.label),
                            true,
                        );
                    } else {
                        remaining.push(reply);
                    }
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.finish_pending_meta(reply.meta, false);
                    self.set_toast(
                        format!("{}失败：后台通道已关闭，请尝试重启应用", reply.label),
                        true,
                    );
                }
            }
        }
        self.pending_replies = remaining;
        if let Some(StatusToast {
            is_error: is_err,
            action,
            created_at: ts,
            ..
        }) = &self.status_toast
        {
            let ttl = if *is_err {
                TOAST_TTL_ERROR
            } else if action.is_some() {
                TOAST_TTL_ACTION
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
                self.push_log_single(entry);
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
                    self.set_toast(format!("已触发快捷键「{combo}」：{}", action.label()), false);
                }
                CoreEvent::RawKeyObserved {
                    vk,
                    pressed,
                    combo,
                    ..
                } => {
                    let state_str = if pressed { "按下" } else { "松开" };
                    let line = format!("{combo}（VK 0x{vk:02X}）{state_str}");
                    if self.raw_keys.len() >= MAX_RAW_KEY_HISTORY {
                        self.raw_keys.pop_front();
                    }
                    self.raw_keys.push_back(line);
                    self.raw_keys_ver = self.raw_keys_ver.wrapping_add(1);
                }
            }
        }
        let dropped = self.client.dropped_event_count();
        if dropped != self.dropped_log_events {
            self.dropped_log_events = dropped;
            changed = true;
        }
        changed
    }

    fn push_log(&mut self, entry: LogEntry) {
        if self.last_log_seq > 0 && entry.seq > self.last_log_seq.saturating_add(1) {
            let missed = self.client.recent_logs_since(self.last_log_seq);
            for prev in missed {
                if prev.seq < entry.seq {
                    self.push_log_single(prev);
                }
            }
        }
        self.push_log_single(entry);
    }

    fn push_log_single(&mut self, entry: LogEntry) {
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

    /// 主窗口隐藏或最小化时的轻量后台轮询（拉取命令回复与事件队列）。
    pub fn poll_background(&self) {
        let Ok(mut st) = self.state.try_borrow_mut() else {
            callbacks::warn_reentrant_borrow("controller.poll_background");
            return;
        };
        st.poll_replies();
        st.drain_events();
    }

    /// 注册主题切换回调，供宿主（如 `ui_host.rs`）同步刷新 Windows DWM 标题栏深浅色。
    pub fn set_on_theme_changed(&self, cb: impl Fn(bool) + 'static) {
        let Ok(st) = self.state.try_borrow() else {
            callbacks::warn_reentrant_borrow("controller.set_on_theme_changed");
            return;
        };
        let Ok(mut hook) = st.on_theme_changed.try_borrow_mut() else {
            callbacks::warn_reentrant_borrow("controller.set_on_theme_changed.hook");
            return;
        };
        *hook = Some(Rc::new(cb));
    }

    fn try_begin_sync(&self) -> Option<std::cell::RefMut<'_, UiState>> {
        match self.state.try_borrow_mut() {
            Ok(guard) => Some(guard),
            Err(_) => {
                callbacks::warn_reentrant_borrow("controller.sync_from_core");
                None
            }
        }
    }

    fn take_theme_changed_hook(&self) -> Option<Rc<dyn Fn(bool)>> {
        let st = match self.state.try_borrow() {
            Ok(guard) => guard,
            Err(_) => {
                callbacks::warn_reentrant_borrow("controller.set_theme");
                return None;
            }
        };
        match st.on_theme_changed.try_borrow() {
            Ok(hook) => hook.clone(),
            Err(_) => {
                callbacks::warn_reentrant_borrow("controller.set_theme.hook");
                None
            }
        }
    }

    /// 从 `ControlClient` 拉取最新快照、事件与画面预览，同步到 Slint 窗口。
    /// 返回当前的 `pip_active` 状态供宿主同步窗口置顶/尺寸。
    pub fn sync_from_core(&self, window: &AppWindow, force: bool) -> bool {
        let Some(mut st) = self.try_begin_sync() else {
            return window.global::<ShellStore>().get_pip_active();
        };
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
            state_sync::sync_raw_keys_to_window(window, &mut st, force);
        }

        let repo_debounce_due = st
            .repo_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        let repo_pending_changed = st
            .last_repo_key
            .as_ref()
            .is_some_and(|k| k.pending_version != st.repo_pending_version);
        if repo_debounce_due || repo_pending_changed {
            st.repo_filter_due_at = None;
            let snap = st.last_snapshot.clone();
            state_sync::sync_repo_entries_to_window(window, &mut st, &snap, false);
        }
        let path_debounce_due = st
            .path_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        if path_debounce_due {
            st.path_filter_due_at = None;
            let snap = st.last_snapshot.clone();
            state_sync::sync_paths_to_window(window, &mut st, &snap, false);
        }
        let js_debounce_due = st
            .js_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        if js_debounce_due {
            st.js_filter_due_at = None;
            let snap = st.last_snapshot.clone();
            state_sync::sync_js_scripts_to_window(window, &mut st, &snap, false);
        }
        let add_project_debounce_due = st
            .add_project_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        if add_project_debounce_due {
            st.add_project_filter_due_at = None;
            if window.global::<ModalStore>().get_add_project_modal_open() {
                let snap = st.last_snapshot.clone();
                state_sync::sync_add_project_modal_items(window, &st, &snap);
            }
        }
        let log_debounce_due = st
            .log_filter_due_at
            .is_some_and(|due| Instant::now() >= due);
        if log_debounce_due {
            st.log_filter_due_at = None;
            state_sync::sync_logs_to_window(window, &mut st, true);
        }

        let preview_visible = window.global::<ShellStore>().get_pip_active()
            || (window.get_active_tab() == NavTab::Capture.index()
                && window.get_capture_sub_tab() == 0);
        st.client.set_preview_consumer_active(preview_visible);

        if preview_visible
            && let Some(frame) = st.client.latest_preview()
            && frame.seq != st.last_preview_seq
            && frame.width > 0
            && frame.height > 0
            && (frame.width as usize)
                .checked_mul(frame.height as usize)
                .and_then(|px| px.checked_mul(4))
                == Some(frame.rgba.len())
        {
            st.last_preview_seq = frame.seq;
            let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
                &frame.rgba,
                frame.width,
                frame.height,
            );
            window.global::<CaptureStore>().set_preview_image(slint::Image::from_rgba8(buf));
            window.global::<ShellStore>().set_has_preview(true);
        }

        if st.last_snapshot.capturer_active {
            st.capturer_starting = false;
        }
        let shell = window.global::<ShellStore>();
        set_if_changed!(shell, get_capturer_starting, set_capturer_starting, st.capturer_starting);
        let auto_saved_visible = st
            .auto_saved_until
            .is_some_and(|until| Instant::now() < until);
        if !auto_saved_visible {
            st.auto_saved_until = None;
        }
        set_if_changed!(shell, get_auto_saved_visible, set_auto_saved_visible, auto_saved_visible);

        if let Some(toast) = &st.status_toast {
            let (action_label, secondary_label) = match &toast.action {
                Some(action) => (action.primary_label(), action.secondary_label()),
                None => ("", ""),
            };
            set_str_if_changed!(shell, get_toast_text, set_toast_text, toast.text.as_str());
            set_if_changed!(shell, get_toast_is_error, set_toast_is_error, toast.is_error);
            set_str_if_changed!(shell, get_toast_action_label, set_toast_action_label, action_label);
            set_str_if_changed!(shell, get_toast_secondary_label, set_toast_secondary_label, secondary_label);
        } else if !shell.get_toast_text().is_empty() {
            shell.set_toast_text(SharedString::new());
            set_if_changed!(shell, get_toast_is_error, set_toast_is_error, false);
            set_str_if_changed!(shell, get_toast_action_label, set_toast_action_label, "");
            set_str_if_changed!(shell, get_toast_secondary_label, set_toast_secondary_label, "");
        }

        st.last_snapshot.pip_active
    }

    pub fn set_tab(&self, window: &AppWindow, tab: NavTab, sub_tab: usize) {
        window.set_active_tab(tab.index());
        match tab {
            NavTab::Triggers => window.set_triggers_sub_tab(sub_tab as i32),
            NavTab::Tasks => window.set_tasks_sub_tab(sub_tab as i32),
            NavTab::Capture => window.set_capture_sub_tab(sub_tab as i32),
            NavTab::Settings => window.set_settings_sub_tab(sub_tab as i32),
            _ => {}
        }
    }

    pub fn set_theme(&self, window: &AppWindow, mode: ThemeMode) {
        let dark = matches!(mode, ThemeMode::Dark);
        window.global::<Theme>().set_dark(dark);
        window.set_dark_theme(dark);
        if let Some(cb) = self.take_theme_changed_hook() {
            cb(dark);
        }
    }

    pub fn import_dropped_files(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        let Ok(mut st) = self.state.try_borrow_mut() else {
            callbacks::warn_reentrant_borrow("controller.import_dropped_files");
            return;
        };
        st.send_cmd("导入拖入路线", CoreCommand::ImportPathingFiles { paths });
    }
}

pub(crate) fn format_command_error(label: &str, raw_err: &str) -> String {
    let trimmed = raw_err.trim();
    if trimmed.is_empty() {
        return format!("{label}失败，请查看运行日志");
    }
    let mut lines = trimmed.lines().map(str::trim).filter(|l| !l.is_empty());
    let first_line = lines.next().unwrap_or(trimmed);
    let has_more_lines = lines.next().is_some();
    let max_chars = 100;
    let char_count = first_line.chars().count();
    if has_more_lines || char_count > max_chars {
        let shortened: String = first_line.chars().take(max_chars).collect();
        let ellipsis = if char_count > max_chars { "…" } else { "" };
        format!("{label}失败：{shortened}{ellipsis}（详情见运行日志）")
    } else {
        format!("{label}失败：{first_line}")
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

    #[test]
    fn push_log_backfills_seq_gap_from_recent_logs_since() {
        let (client, _disp, core) = create_control_bus(UiSnapshot::default());
        core.emit_log(bgi_control::LogLevel::Info, "Test", "m1");
        core.emit_log(bgi_control::LogLevel::Info, "Test", "m2");
        core.emit_log(bgi_control::LogLevel::Info, "Test", "m3");
        core.emit_log(bgi_control::LogLevel::Info, "Test", "m4");

        let mut st = UiState::new(client);
        let first = st.client.try_recv_event().expect("first event");
        if let CoreEvent::Log(e) = first {
            st.push_log(e);
        }
        st.logs_hydrated = true;
        assert_eq!(st.last_log_seq, 1);

        // Simulate receiving seq 4 after seq 2 & 3 were dropped from the bounded channel.
        let _ = st.client.try_recv_event();
        let _ = st.client.try_recv_event();
        let fourth = st.client.try_recv_event().expect("fourth event");
        if let CoreEvent::Log(e) = fourth {
            assert_eq!(e.seq, 4);
            st.push_log(e);
        }
        let seqs: Vec<u64> = st.logs.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
        assert_eq!(st.last_log_seq, 4);
    }

    #[test]
    fn poll_replies_cleans_up_pending_repo_on_error_and_protects_error_toast() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);
        let (tx, rx) = oneshot::channel();
        st.pending_repo_paths.insert("js/demo".to_string());
        st.pending_replies.push(PendingReply {
            label: "订阅资源".to_string(),
            silent_on_ok: false,
            ok_toast: None,
            meta: PendingCommandMeta::RepoPaths(vec!["js/demo".to_string()]),
            sent_at: Instant::now(),
            rx,
        });
        let _ = tx.send(Err("网络超时".to_string()));
        st.poll_replies();

        assert!(st.pending_repo_paths.is_empty());
        let StatusToast { text: msg, is_error: is_err, .. } = st.status_toast.as_ref().expect("error toast present");
        assert!(*is_err);
        assert!(msg.contains("网络超时"));

        // Normal toast must not overwrite active error toast within TOAST_ERROR_PROTECT
        st.set_toast("普通提示", false);
        let StatusToast { text: msg2, is_error: is_err2, .. } = st.status_toast.as_ref().expect("still error toast");
        assert!(*is_err2);
        assert!(msg2.contains("网络超时"));
    }

    #[test]
    fn poll_replies_times_out_and_releases_pending_repo_paths() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);
        let (_tx, rx) = oneshot::channel();
        st.pending_repo_paths.insert("pathing/a.json".to_string());
        st.pending_replies.push(PendingReply {
            label: "更新订阅".to_string(),
            silent_on_ok: false,
            ok_toast: None,
            meta: PendingCommandMeta::RepoPaths(vec!["pathing/a.json".to_string()]),
            sent_at: Instant::now() - Duration::from_secs(35),
            rx,
        });
        st.poll_replies();

        assert!(st.pending_repo_paths.is_empty());
        assert!(st.pending_replies.is_empty());
        let StatusToast { text: msg, is_error: is_err, .. } = st.status_toast.as_ref().expect("timeout toast present");
        assert!(*is_err);
        assert!(msg.contains("超时未响应"));
    }

    #[test]
    fn poll_replies_handles_closed_channel_and_silent_auto_save() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);

        // Silent ok -> sets auto_saved_until without normal toast
        let (tx_ok, rx_ok) = oneshot::channel();
        st.pending_replies.push(PendingReply {
            label: "保存设置".to_string(),
            silent_on_ok: true,
            ok_toast: None,
            meta: PendingCommandMeta::None,
            sent_at: Instant::now(),
            rx: rx_ok,
        });
        let _ = tx_ok.send(Ok(()));
        st.poll_replies();
        assert!(st.auto_saved_until.is_some());
        assert!(st.status_toast.is_none());

        // Dropped sender -> closed error toast + capturer_starting reset
        let (tx_closed, rx_closed) = oneshot::channel();
        drop(tx_closed);
        st.capturer_starting = true;
        st.pending_replies.push(PendingReply {
            label: "启动抓屏".to_string(),
            silent_on_ok: false,
            ok_toast: None,
            meta: PendingCommandMeta::CapturerToggle,
            sent_at: Instant::now(),
            rx: rx_closed,
        });
        st.poll_replies();
        assert!(!st.capturer_starting);
        let StatusToast { text: msg, is_error: is_err, .. } = st.status_toast.as_ref().expect("closed toast present");
        assert!(*is_err);
        assert!(msg.contains("后台通道已关闭"));
    }

    #[test]
    fn finish_pending_meta_handles_rename_group_only_on_success() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);
        st.selected_group_name = "旧合集".to_string();

        // Failure must NOT rename selected_group_name
        st.finish_pending_meta(
            PendingCommandMeta::RenameGroup {
                old_name: "旧合集".to_string(),
                new_name: "新合集".to_string(),
            },
            false,
        );
        assert_eq!(st.selected_group_name, "旧合集");

        // Success MUST rename selected_group_name
        st.finish_pending_meta(
            PendingCommandMeta::RenameGroup {
                old_name: "旧合集".to_string(),
                new_name: "新合集".to_string(),
            },
            true,
        );
        assert_eq!(st.selected_group_name, "新合集");

        // CapturerToggle clears capturer_starting on failure
        st.capturer_starting = true;
        st.finish_pending_meta(PendingCommandMeta::CapturerToggle, false);
        assert!(!st.capturer_starting);

        // RepoPaths removes pending entries and bumps repo_pending_version
        st.pending_repo_paths.insert("pathing/demo.json".to_string());
        let before_ver = st.repo_pending_version;
        st.finish_pending_meta(
            PendingCommandMeta::RepoPaths(vec!["pathing/demo.json".to_string()]),
            false,
        );
        assert!(st.pending_repo_paths.is_empty());
        assert_eq!(st.repo_pending_version, before_ver.wrapping_add(1));
    }

    #[test]
    fn controller_try_borrow_mut_guards_prevent_reentrant_panic() {
        let (client, _disp, mut core) = create_control_bus(UiSnapshot::default());
        let controller = BgiSlintController {
            state: Rc::new(RefCell::new(UiState::new(client))),
        };
        let original_called = Rc::new(std::cell::Cell::new(false));
        let overwritten_called = Rc::new(std::cell::Cell::new(false));
        let orig_flag = original_called.clone();
        let over_flag = overwritten_called.clone();

        controller.set_on_theme_changed(move |_| {
            orig_flag.set(true);
        });

        // Hold an active mutable borrow to simulate re-entrant callback dispatch.
        let guard = controller.state.borrow_mut();
        controller.poll_background();
        controller.import_dropped_files(vec!["demo.json".to_string()]);
        controller.set_on_theme_changed(move |_| {
            over_flag.set(true);
        });
        assert!(controller.try_begin_sync().is_none());
        assert!(controller.take_theme_changed_hook().is_none());
        drop(guard);

        // No command should have been dispatched during the reentrant guard block.
        assert!(core.cmd_rx.try_recv().is_err());

        // Original hook must remain intact and NOT be overwritten.
        let hook = controller
            .take_theme_changed_hook()
            .expect("original hook preserved");
        hook(true);
        assert!(original_called.get());
        assert!(!overwritten_called.get());
    }

    #[test]
    fn set_theme_hook_clone_releases_borrow_before_callback() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let state = Rc::new(RefCell::new(UiState::new(client)));
        let controller = BgiSlintController {
            state: state.clone(),
        };
        let called_with = Rc::new(RefCell::new(None));
        let called_with_cb = called_with.clone();
        let state_cb = state.clone();

        controller.set_on_theme_changed(move |dark| {
            // Must succeed without RefCell panic: controller state borrow is already released.
            let mut st = state_cb.borrow_mut();
            st.set_toast(if dark { "dark" } else { "light" }, false);
            *called_with_cb.borrow_mut() = Some(dark);
        });

        let hook = controller.take_theme_changed_hook().expect("hook registered");
        hook(true);
        assert_eq!(*called_with.borrow(), Some(true));
        assert!(state.borrow().status_toast.is_some());
    }

    #[test]
    fn poll_replies_repo_subscribe_to_group_sets_action_toast_and_clears_on_error() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);

        // Success with silent_on_ok still surfaces actionable toast ("去查看" / "立即运行")
        let (tx_ok, rx_ok) = oneshot::channel();
        st.pending_repo_paths.insert("pathing/a.json".to_string());
        st.pending_repo_paths.insert("pathing/b.json".to_string());
        st.pending_replies.push(PendingReply {
            label: "批量订阅".to_string(),
            silent_on_ok: true,
            ok_toast: None,
            meta: PendingCommandMeta::RepoSubscribeToGroup {
                paths: vec!["pathing/a.json".to_string(), "pathing/b.json".to_string()],
                group: "挖矿路线".to_string(),
                count: 2,
            },
            sent_at: Instant::now(),
            rx: rx_ok,
        });
        let _ = tx_ok.send(Ok(()));
        st.poll_replies();

        assert!(st.pending_repo_paths.is_empty());
        assert!(st.auto_saved_until.is_some());
        let toast = st.status_toast.as_ref().expect("action toast present");
        assert!(!toast.is_error);
        assert_eq!(toast.text, "已将 2 项加入自由清单「挖矿路线」");
        assert_eq!(
            toast.action,
            Some(ToastAction::RepoAddedToGroup {
                group: "挖矿路线".to_string(),
            })
        );
        let action = toast.action.as_ref().unwrap();
        assert_eq!(action.primary_label(), "去查看");
        assert_eq!(action.secondary_label(), "立即运行");

        // Error clears pending_repo_paths and sets error toast without action buttons
        let (tx_err, rx_err) = oneshot::channel();
        st.pending_repo_paths.insert("js/demo".to_string());
        st.pending_replies.push(PendingReply {
            label: "订阅并加入合集".to_string(),
            silent_on_ok: true,
            ok_toast: None,
            meta: PendingCommandMeta::RepoSubscribeToGroup {
                paths: vec!["js/demo".to_string()],
                group: "日常清单".to_string(),
                count: 1,
            },
            sent_at: Instant::now(),
            rx: rx_err,
        });
        let _ = tx_err.send(Err("下载失败".to_string()));
        st.poll_replies();

        assert!(st.pending_repo_paths.is_empty());
        let err_toast = st.status_toast.as_ref().expect("error toast present");
        assert!(err_toast.is_error);
        assert!(err_toast.action.is_none());
        assert!(err_toast.text.contains("下载失败"));
    }

    #[test]
    fn format_command_error_keeps_short_detail_and_compacts_multiline_errors() {
        assert_eq!(
            format_command_error("导出诊断包", "   "),
            "导出诊断包失败，请查看运行日志"
        );
        assert_eq!(
            format_command_error("保存配置", "磁盘空间不足"),
            "保存配置失败：磁盘空间不足"
        );
        let multi = format_command_error("检查更新", "网络连接超时\nat src/net.rs:42\nbacktrace...");
        assert_eq!(
            multi,
            "检查更新失败：网络连接超时（详情见运行日志）"
        );
        let long_err = "错误".repeat(80);
        let compacted = format_command_error("运行脚本", &long_err);
        assert!(compacted.starts_with("运行脚本失败："));
        assert!(compacted.contains("…（详情见运行日志）"));
    }

    #[test]
    fn poll_replies_success_toast_only_fires_on_ok_and_clears_pending_repo_paths() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);

        let (tx_ok, rx_ok) = oneshot::channel();
        st.pending_repo_paths.insert("js/demo".to_string());
        st.pending_replies.push(PendingReply {
            label: "订阅资源".to_string(),
            silent_on_ok: false,
            ok_toast: Some("已订阅 1 项资源".to_string()),
            meta: PendingCommandMeta::RepoPaths(vec!["js/demo".to_string()]),
            sent_at: Instant::now(),
            rx: rx_ok,
        });
        let _ = tx_ok.send(Ok(()));
        st.poll_replies();
        assert!(st.pending_repo_paths.is_empty());
        let ok_toast = st.status_toast.as_ref().expect("ok toast present");
        assert!(!ok_toast.is_error);
        assert_eq!(ok_toast.text, "已订阅 1 项资源");

        let (tx_err, rx_err) = oneshot::channel();
        st.pending_repo_paths.insert("js/demo2".to_string());
        st.pending_replies.push(PendingReply {
            label: "订阅资源".to_string(),
            silent_on_ok: false,
            ok_toast: Some("已订阅 1 项资源".to_string()),
            meta: PendingCommandMeta::RepoPaths(vec!["js/demo2".to_string()]),
            sent_at: Instant::now(),
            rx: rx_err,
        });
        let _ = tx_err.send(Err("权限不足".to_string()));
        st.poll_replies();
        assert!(st.pending_repo_paths.is_empty());
        let err_toast = st.status_toast.as_ref().expect("err toast present");
        assert!(err_toast.is_error);
        assert_eq!(err_toast.text, "订阅资源失败：权限不足");
    }

    #[test]
    fn finish_pending_meta_select_group_only_on_success() {
        let (client, _disp, _core) = create_control_bus(UiSnapshot::default());
        let mut st = UiState::new(client);
        st.selected_group_name = "原清单".to_string();

        st.finish_pending_meta(PendingCommandMeta::SelectGroupOnOk("新清单".to_string()), false);
        assert_eq!(st.selected_group_name, "原清单");

        st.finish_pending_meta(PendingCommandMeta::SelectGroupOnOk("新清单".to_string()), true);
        assert_eq!(st.selected_group_name, "新清单");
    }
}
