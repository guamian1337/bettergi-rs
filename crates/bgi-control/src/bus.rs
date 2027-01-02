use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use tokio::sync::{mpsc, oneshot, watch};

use crate::command::{CommandEnvelope, CoreCommand, CoreEvent, LogEntry, LogLevel};
use crate::snapshot::{FramePreview, UiSnapshot};

pub const MAX_LOG_HISTORY: usize = 1000;

pub type SharedPreview = Arc<ArcSwap<Option<Arc<FramePreview>>>>;
pub type UiWakeCallback = Arc<dyn Fn() + Send + Sync>;
pub type TimestampProvider = Arc<dyn Fn() -> String + Send + Sync>;
pub type LogMirrorCallback = Arc<dyn Fn(&LogEntry) + Send + Sync>;

/// Pluggable log sink backend (rolling text file, future SQLite/DB, etc.).
/// Implementations must NOT call `tracing::*!` inside `write`/`flush`.
pub trait LogSink: Send + Sync + 'static {
    fn write(&self, entry: &LogEntry);
    fn flush(&self) {}
    fn failed_write_count(&self) -> u64 {
        0
    }
}

/// Shared log sink bridging `CoreEndpoint::emit_log`, `tracing` layers, disk persistence, and UI.
#[derive(Clone)]
pub struct LogPublisher {
    event_tx: mpsc::Sender<CoreEvent>,
    waker_slot: UiWakerSlot,
    log_seq: Arc<AtomicU64>,
    published_log_seq: Arc<AtomicU64>,
    dropped_events: Arc<AtomicU64>,
    start_instant: std::time::Instant,
    history: Arc<Mutex<VecDeque<LogEntry>>>,
    timestamp_fn: Arc<ArcSwap<Option<TimestampProvider>>>,
    mirror_slot: Arc<ArcSwap<Option<LogMirrorCallback>>>,
    sinks: Arc<ArcSwap<Vec<Arc<dyn LogSink>>>>,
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

    /// Registers a pluggable [`LogSink`] backend invoked synchronously for every log entry.
    pub fn add_sink(&self, sink: Arc<dyn LogSink>) {
        let mut next = (**self.sinks.load()).clone();
        next.push(sink);
        self.sinks.store(Arc::new(next));
    }

    /// Flushes all registered [`LogSink`] backends.
    pub fn flush_sinks(&self) {
        for sink in self.sinks.load().iter() {
            sink.flush();
        }
    }

    /// Returns total number of log write errors across all registered [`LogSink`] backends.
    pub fn failed_write_count(&self) -> u64 {
        self.sinks
            .load()
            .iter()
            .map(|sink| sink.failed_write_count())
            .sum()
    }

    /// Returns total number of events dropped due to bounded event channel overflow.
    pub fn dropped_event_count(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
    }

    /// Returns retained log entries in chronological order.
    pub fn recent_logs(&self) -> Vec<LogEntry> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Returns retained log entries strictly newer than `after_seq`.
    pub fn recent_logs_since(&self, after_seq: u64) -> Vec<LogEntry> {
        self.history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }

    /// Returns the sequence number of the latest log entry retained in history (`0` if empty).
    pub fn latest_log_seq(&self) -> u64 {
        self.published_log_seq.load(Ordering::Acquire)
    }

    /// Returns `(latest_seq, entries)` with up to `limit` most recent non-Debug log entries
    /// in chronological order, cloning only the returned entries.
    pub fn recent_non_debug_logs(&self, limit: usize) -> (u64, Vec<LogEntry>) {
        if limit == 0 {
            return (self.latest_log_seq(), Vec::new());
        }
        let guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
        let latest_seq = guard.back().map(|e| e.seq).unwrap_or(0);
        let mut entries: Vec<LogEntry> = guard
            .iter()
            .rev()
            .filter(|e| e.level != LogLevel::Debug)
            .take(limit)
            .cloned()
            .collect();
        entries.reverse();
        (latest_seq, entries)
    }

    pub fn emit(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        self.emit_with_context(level, target, message, None, None);
    }

    pub fn emit_with_context(
        &self,
        level: LogLevel,
        target: impl Into<String>,
        message: impl Into<String>,
        task_id: Option<u64>,
        trace_id: Option<u64>,
    ) {
        let elapsed_ms = self.start_instant.elapsed().as_millis() as u64;
        let unix_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
            .unwrap_or(0);
        let timestamp = self
            .timestamp_fn
            .load()
            .as_ref()
            .as_ref()
            .map(|cb| cb())
            .unwrap_or_else(|| format!("{:>7}ms", elapsed_ms));
        let mut entry = LogEntry {
            seq: 0,
            elapsed_ms,
            timestamp,
            level,
            target: target.into(),
            message: message.into(),
            task_id,
            trace_id,
            unix_ms,
        };

        {
            let mut guard = self.history.lock().unwrap_or_else(|e| e.into_inner());
            // Assign seq under the history lock so history stays strictly ordered by seq
            // and `published_log_seq` never advances ahead of what is readable in history.
            let seq = self.log_seq.fetch_add(1, Ordering::AcqRel) + 1;
            entry.seq = seq;
            if guard.len() >= MAX_LOG_HISTORY {
                guard.pop_front();
            }
            guard.push_back(entry.clone());
            self.published_log_seq.store(seq, Ordering::Release);
        }

        if let Some(mirror) = self.mirror_slot.load().as_ref() {
            mirror(&entry);
        }
        for sink in self.sinks.load().iter() {
            sink.write(&entry);
        }

        if self.event_tx.try_send(CoreEvent::Log(entry)).is_err() {
            self.dropped_events.fetch_add(1, Ordering::Relaxed);
        }
        self.waker_slot.wake();
    }
}

/// Thread-safe UI repaint hook registered only while the UI window is open.
///
/// Built-in wakeup coalescing (`pending`) ensures bursts of `wake()` calls invoke
/// the registered callback only on `false -> true` transitions. The UI consumer
/// **must** call [`UiWakerSlot::clear_pending`] *before* draining snapshot/events
/// so concurrent updates can never lose a wakeup.
#[derive(Clone)]
pub struct UiWakerSlot {
    inner: Arc<ArcSwap<Option<UiWakeCallback>>>,
    pending: Arc<AtomicBool>,
}

impl Default for UiWakerSlot {
    fn default() -> Self {
        Self {
            inner: Arc::new(ArcSwap::from_pointee(None)),
            pending: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl UiWakerSlot {
    pub fn set(&self, waker: Option<UiWakeCallback>) {
        self.inner.store(Arc::new(waker));
        // Reset pending after storing the new callback so any prior suppressed
        // wake or unset window cannot stall future wakeups.
        self.pending.swap(false, Ordering::AcqRel);
    }

    /// Clears the coalesced pending flag using an `AcqRel` RMW so it synchronizes
    /// with any prior `wake()` release sequence and cannot reorder past subsequent
    /// snapshot/event reads. Must be called **before** draining UI state.
    pub fn clear_pending(&self) {
        self.pending.swap(false, Ordering::AcqRel);
    }

    /// Returns whether a coalesced wakeup is currently pending.
    pub fn is_pending(&self) -> bool {
        self.pending.load(Ordering::Acquire)
    }

    pub fn wake(&self) {
        let guard = self.inner.load();
        let Some(cb) = guard.as_ref() else {
            return;
        };
        if !self.pending.swap(true, Ordering::AcqRel) {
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
    published_log_seq: Arc<AtomicU64>,
    dropped_events: Arc<AtomicU64>,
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

    /// Returns retained log entries strictly newer than `after_seq`.
    pub fn recent_logs_since(&self, after_seq: u64) -> Vec<LogEntry> {
        self.log_history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }

    /// Returns the sequence number of the latest log entry retained in history (`0` if empty).
    pub fn latest_log_seq(&self) -> u64 {
        self.published_log_seq.load(Ordering::Acquire)
    }

    /// Returns `(latest_seq, entries)` with up to `limit` most recent non-Debug log entries
    /// in chronological order, cloning only the returned entries.
    pub fn recent_non_debug_logs(&self, limit: usize) -> (u64, Vec<LogEntry>) {
        if limit == 0 {
            return (self.latest_log_seq(), Vec::new());
        }
        let guard = self.log_history.lock().unwrap_or_else(|e| e.into_inner());
        let latest_seq = guard.back().map(|e| e.seq).unwrap_or(0);
        let mut entries: Vec<LogEntry> = guard
            .iter()
            .rev()
            .filter(|e| e.level != LogLevel::Debug)
            .take(limit)
            .cloned()
            .collect();
        entries.reverse();
        (latest_seq, entries)
    }

    /// Returns total number of events dropped due to bounded event channel overflow.
    pub fn dropped_event_count(&self) -> u64 {
        self.dropped_events.load(Ordering::Relaxed)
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
            published_log_seq: self.published_log_seq.clone(),
            preview_consumer_active: self.preview_consumer_active.clone(),
        }
    }
}

/// Read-only snapshot and log accessor usable from background Win32 overlay threads.
#[derive(Clone)]
pub struct OverlayReader {
    snapshot_rx: watch::Receiver<Arc<UiSnapshot>>,
    log_history: Arc<Mutex<VecDeque<LogEntry>>>,
    published_log_seq: Arc<AtomicU64>,
    preview_consumer_active: Arc<AtomicBool>,
}

impl OverlayReader {
    pub fn snapshot(&mut self) -> Arc<UiSnapshot> {
        self.snapshot_rx.borrow_and_update().clone()
    }

    /// Returns the sequence number of the latest log entry retained in history (`0` if empty),
    /// without locking or cloning.
    pub fn latest_log_seq(&self) -> u64 {
        self.published_log_seq.load(Ordering::Acquire)
    }

    /// Returns `(latest_seq, entries)` with up to `limit` most recent non-Debug log entries
    /// in chronological order, cloning only the returned entries.
    pub fn recent_non_debug_logs(&self, limit: usize) -> (u64, Vec<LogEntry>) {
        if limit == 0 {
            return (self.latest_log_seq(), Vec::new());
        }
        let guard = self.log_history.lock().unwrap_or_else(|e| e.into_inner());
        let latest_seq = guard.back().map(|e| e.seq).unwrap_or(0);
        let mut entries: Vec<LogEntry> = guard
            .iter()
            .rev()
            .filter(|e| e.level != LogLevel::Debug)
            .take(limit)
            .cloned()
            .collect();
        entries.reverse();
        (latest_seq, entries)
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
        if self.event_tx.try_send(event).is_err() {
            self.log_publisher
                .dropped_events
                .fetch_add(1, Ordering::Relaxed);
        }
        self.waker_slot.wake();
    }

    pub fn emit_log(&self, level: LogLevel, target: impl Into<String>, message: impl Into<String>) {
        self.log_publisher.emit(level, target, message);
    }

    pub fn emit_log_with_context(
        &self,
        level: LogLevel,
        target: impl Into<String>,
        message: impl Into<String>,
        task_id: Option<u64>,
        trace_id: Option<u64>,
    ) {
        self.log_publisher
            .emit_with_context(level, target, message, task_id, trace_id);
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
    let dropped_events = Arc::new(AtomicU64::new(0));
    let sinks = Arc::new(ArcSwap::from_pointee(Vec::new()));
    let log_history = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_HISTORY)));
    let published_log_seq = Arc::new(AtomicU64::new(0));
    let log_publisher = LogPublisher {
        event_tx: event_tx.clone(),
        waker_slot: waker_slot.clone(),
        log_seq: Arc::new(AtomicU64::new(0)),
        published_log_seq: published_log_seq.clone(),
        dropped_events: dropped_events.clone(),
        start_instant: std::time::Instant::now(),
        history: log_history.clone(),
        timestamp_fn: Arc::new(ArcSwap::from_pointee(None)),
        mirror_slot: Arc::new(ArcSwap::from_pointee(None)),
        sinks,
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
        published_log_seq,
        dropped_events,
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
