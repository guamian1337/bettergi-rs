use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use arc_swap::ArcSwap;
use tokio::sync::{mpsc, oneshot, watch};

use crate::command::{CommandEnvelope, CoreCommand, CoreEvent, LogEntry, LogLevel};
use crate::snapshot::{FramePreview, UiSnapshot};

pub const MAX_LOG_HISTORY: usize = 1000;

pub type SharedPreview = Arc<ArcSwap<Option<Arc<FramePreview>>>>;
pub type UiWakeCallback = Arc<dyn Fn() + Send + Sync>;
pub type TimestampProvider = Arc<dyn Fn() -> String + Send + Sync>;
pub type LogMirrorCallback = Arc<dyn Fn(&LogEntry) + Send + Sync>;

/// Shared log sink bridging `CoreEndpoint::emit_log`, `tracing` layers, disk persistence, and UI.
#[derive(Clone)]
pub struct LogPublisher {
    event_tx: mpsc::Sender<CoreEvent>,
    waker_slot: UiWakerSlot,
    log_seq: Arc<AtomicU64>,
    start_instant: std::time::Instant,
    history: Arc<Mutex<VecDeque<LogEntry>>>,
    timestamp_fn: Arc<ArcSwap<Option<TimestampProvider>>>,
    mirror_slot: Arc<ArcSwap<Option<LogMirrorCallback>>>,
}

impl LogPublisher {
    /// Installs an optional wall-clock timestamp formatter (e.g. `HH:MM:SS.mmm`).
    pub fn set_timestamp_provider(&self, provider: Option<TimestampProvider>) {
        self.timestamp_fn.store(Arc::new(provider));
    }

    /// Installs an optional synchronous sink (such as rolling file + stderr mirror).
    /// Implementations must NOT call `tracing::*!` inside this callback.
    pub fn set_mirror(&self, mirror: Option<LogMirrorCallback>) {
        self.mirror_slot.store(Arc::new(mirror));
    }

    pub fn emit(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        let seq = self.log_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let elapsed_ms = self.start_instant.elapsed().as_millis() as u64;
        let timestamp = self
            .timestamp_fn
            .load()
            .as_ref()
            .as_ref()
            .map(|cb| cb())
            .unwrap_or_else(|| format!("{:>7}ms", elapsed_ms));
        let entry = LogEntry {
            seq,
            elapsed_ms,
            timestamp,
            level,
            target: target.into(),
            message: message.into(),
        };

        {
            let mut guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
            if guard.len() >= MAX_LOG_HISTORY {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
        }

        if let Some(mirror) = self.mirror_slot.load().as_ref() {
            mirror(&entry);
        }

        let _ = self.event_tx.try_send(CoreEvent::Log(entry));
        self.waker_slot.wake();
    }
}

/// Thread-safe UI repaint hook registered only while the UI window is open.
#[derive(Clone, Default)]
pub struct UiWakerSlot {
    inner: Arc<ArcSwap<Option<UiWakeCallback>>>,
}

impl UiWakerSlot {
    pub fn set(&self, waker: Option<UiWakeCallback>) {
        self.inner.store(Arc::new(waker));
    }

    pub fn wake(&self) {
        if let Some(cb) = self.inner.load().as_ref() {
            cb();
        }
    }
}

pub struct ControlClient {
    cmd_tx: mpsc::Sender<CommandEnvelope>,
    snapshot_rx: watch::Receiver<Arc<UiSnapshot>>,
    event_rx: mpsc::Receiver<CoreEvent>,
    preview_slot: SharedPreview,
    preview_consumer_active: Arc<AtomicBool>,
    waker_slot: UiWakerSlot,
    log_history: Arc<Mutex<VecDeque<LogEntry>>>,
}

impl ControlClient {
    /// Non-blocking command dispatch so UI thread never stalls.
    pub fn send_cmd(
        &self,
        cmd: CoreCommand,
    ) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .try_send(CommandEnvelope {
                cmd,
                reply: reply_tx,
            })
            .map_err(|err| format!("控制通道拥塞或已关闭: {err}"))?;
        Ok(reply_rx)
    }

    /// Reads the latest snapshot and immediately drops the watch lock guard.
    pub fn snapshot(&mut self) -> Arc<UiSnapshot> {
        self.snapshot_rx.borrow_and_update().clone()
    }

    pub fn has_snapshot_update(&self) -> bool {
        self.snapshot_rx.has_changed().unwrap_or(false)
    }

    pub fn try_recv_event(&mut self) -> Option<CoreEvent> {
        self.event_rx.try_recv().ok()
    }

    pub fn recent_logs(&self) -> Vec<LogEntry> {
        self.log_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn latest_preview(&self) -> Option<Arc<FramePreview>> {
        self.preview_slot.load_full().as_ref().clone()
    }

    pub fn set_preview_consumer_active(&self, active: bool) {
        self.preview_consumer_active.store(active, Ordering::Release);
    }

    pub fn waker_slot(&self) -> &UiWakerSlot {
        &self.waker_slot
    }

    /// Creates a lightweight read-only handle for the overlay/tray thread.
    pub fn overlay_reader(&self) -> OverlayReader {
        OverlayReader {
            snapshot_rx: self.snapshot_rx.clone(),
            log_history: self.log_history.clone(),
            preview_consumer_active: self.preview_consumer_active.clone(),
        }
    }
}

/// Read-only snapshot and log accessor usable from background Win32 overlay threads.
#[derive(Clone)]
pub struct OverlayReader {
    snapshot_rx: watch::Receiver<Arc<UiSnapshot>>,
    log_history: Arc<Mutex<VecDeque<LogEntry>>>,
    preview_consumer_active: Arc<AtomicBool>,
}

impl OverlayReader {
    pub fn snapshot(&mut self) -> Arc<UiSnapshot> {
        self.snapshot_rx.borrow_and_update().clone()
    }

    pub fn recent_logs(&self) -> Vec<LogEntry> {
        self.log_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    pub fn set_preview_consumer_active(&self, active: bool) {
        self.preview_consumer_active.store(active, Ordering::Release);
    }
}

/// Lightweight command handle suitable for tray menus or non-UI callers.
#[derive(Clone)]
pub struct CommandDispatcher {
    cmd_tx: mpsc::Sender<CommandEnvelope>,
}

impl CommandDispatcher {
    pub fn try_send(
        &self,
        cmd: CoreCommand,
    ) -> Result<oneshot::Receiver<Result<(), String>>, String> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.cmd_tx
            .try_send(CommandEnvelope {
                cmd,
                reply: reply_tx,
            })
            .map_err(|err| format!("控制通道拥塞或已关闭: {err}"))?;
        Ok(reply_rx)
    }
}

pub struct CoreEndpoint {
    pub cmd_rx: mpsc::Receiver<CommandEnvelope>,
    snapshot_tx: watch::Sender<Arc<UiSnapshot>>,
    event_tx: mpsc::Sender<CoreEvent>,
    preview_slot: SharedPreview,
    preview_consumer_active: Arc<AtomicBool>,
    waker_slot: UiWakerSlot,
    log_publisher: LogPublisher,
}

impl CoreEndpoint {
    pub fn publish_snapshot(&self, snapshot: Arc<UiSnapshot>) {
        let _ = self.snapshot_tx.send(snapshot);
        self.waker_slot.wake();
    }

    pub fn publish_preview(&self, preview: FramePreview) {
        self.preview_slot.store(Arc::new(Some(Arc::new(preview))));
        self.waker_slot.wake();
    }

    pub fn clear_preview(&self) {
        self.preview_slot.store(Arc::new(None));
        self.waker_slot.wake();
    }

    pub fn is_preview_consumer_active(&self) -> bool {
        self.preview_consumer_active.load(Ordering::Acquire)
    }

    pub fn log_publisher(&self) -> LogPublisher {
        self.log_publisher.clone()
    }

    /// Bounded non-blocking event emission (`try_send` never back-pressures core tasks).
    pub fn emit_event(&self, event: CoreEvent) {
        let _ = self.event_tx.try_send(event);
        self.waker_slot.wake();
    }

    pub fn emit_log(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        self.log_publisher.emit(level, target, message);
    }
}

pub fn create_control_bus(
    initial_snapshot: UiSnapshot,
) -> (ControlClient, CommandDispatcher, CoreEndpoint) {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (snapshot_tx, snapshot_rx) = watch::channel(Arc::new(initial_snapshot));
    let (event_tx, event_rx) = mpsc::channel(512);
    let preview_slot: SharedPreview = Arc::new(ArcSwap::from_pointee(None));
    let preview_consumer_active = Arc::new(AtomicBool::new(true));
    let waker_slot = UiWakerSlot::default();
    let log_history = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_HISTORY)));
    let log_publisher = LogPublisher {
        event_tx: event_tx.clone(),
        waker_slot: waker_slot.clone(),
        log_seq: Arc::new(AtomicU64::new(0)),
        start_instant: std::time::Instant::now(),
        history: log_history.clone(),
        timestamp_fn: Arc::new(ArcSwap::from_pointee(None)),
        mirror_slot: Arc::new(ArcSwap::from_pointee(None)),
    };

    let dispatcher = CommandDispatcher {
        cmd_tx: cmd_tx.clone(),
    };
    let client = ControlClient {
        cmd_tx,
        snapshot_rx,
        event_rx,
        preview_slot: preview_slot.clone(),
        preview_consumer_active: preview_consumer_active.clone(),
        waker_slot: waker_slot.clone(),
        log_history,
    };
    let core = CoreEndpoint {
        cmd_rx,
        snapshot_tx,
        event_tx,
        preview_slot,
        preview_consumer_active,
        waker_slot,
        log_publisher,
    };

    (client, dispatcher, core)
}
