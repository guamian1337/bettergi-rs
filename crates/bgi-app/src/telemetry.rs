//! 结构化“决策因果 Span 树”遥测系统。
//!
//! 通过独立的 `tracing_subscriber::Layer`（[`CausalTraceLayer`]）捕获 `bgi::*` 目标下的
//! 全部结构化 Span 与 Event，维护 `trace_id -> parent_id -> span_id` 因果链路，并同时：
//! 1. 滚动写入 `<exe_dir>/log/traces/trace-YYYY-MM-DD.jsonl`（每行一条自包含 JSON 记录），
//!    可直接被 Rerun 多轨时间轴、日报生成器或大模型 Reflexion 消费；
//! 2. 缓存在内存环形缓冲区中，支持按 `trace_id` 实时组装嵌套因果树或导出失败现场快照。

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::Context;
use tracing_subscriber::registry::LookupSpan;

use crate::logging::{local_date_and_time, log_dir_path};

pub const TELEMETRY_SCHEMA_VERSION: u32 = 1;
const MAX_TRACE_FILES: usize = 14;
const MAX_FAILURE_DUMPS: usize = 30;
const MAX_RING_RECORDS: usize = 4096;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const OPEN_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

fn write_stderr_lossy(line: &str) {
    let mut err = io::stderr();
    let _ = writeln!(err, "{line}");
}

fn jsonl_recording_enabled_from_env() -> bool {
    std::env::var("BGI_TRACE_JSONL")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

static NEXT_TRACE_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_SPAN_ID: AtomicU64 = AtomicU64::new(1);
static GLOBAL_STORE: OnceLock<Arc<TelemetryStore>> = OnceLock::new();

pub fn traces_dir_path() -> PathBuf {
    log_dir_path().join("traces")
}

pub fn open_traces_dir() -> Result<PathBuf, String> {
    let dir = traces_dir_path();
    fs::create_dir_all(&dir).map_err(|e| format!("创建遥测目录失败 ({}): {e}", dir.display()))?;
    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);
    let result = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            None,
            windows::core::w!("open"),
            windows::core::PCWSTR(wide.as_ptr()),
            None,
            None,
            windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!("ShellExecuteW 打开遥测目录失败 (code={code})"));
    }
    Ok(dir)
}

pub fn telemetry_target_filter() -> Targets {
    Targets::new().with_target("bgi::", LevelFilter::TRACE)
}

fn unix_time_us() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros().min(u64::MAX as u128) as u64)
        .unwrap_or(0)
}

fn category_from_target(target: &str) -> String {
    target
        .strip_prefix("bgi::")
        .map(|rest| rest.split("::").next().unwrap_or(rest))
        .unwrap_or(target)
        .to_owned()
}

fn current_thread_label() -> String {
    std::thread::current()
        .name()
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| format!("{:?}", std::thread::current().id()))
}

/// 一条扁平化的结构化因果遥测记录（JSONL 单行）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "record", rename_all = "snake_case")]
pub enum CausalRecord {
    Span {
        v: u32,
        trace_id: u64,
        span_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_id: Option<u64>,
        name: String,
        target: String,
        category: String,
        level: String,
        ts: String,
        start_us: u64,
        duration_us: u64,
        thread: String,
        fields: BTreeMap<String, Value>,
    },
    Event {
        v: u32,
        trace_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        span_id: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent_id: Option<u64>,
        name: String,
        target: String,
        category: String,
        level: String,
        ts: String,
        t_us: u64,
        thread: String,
        fields: BTreeMap<String, Value>,
    },
}

impl CausalRecord {
    pub fn trace_id(&self) -> u64 {
        match self {
            Self::Span { trace_id, .. } | Self::Event { trace_id, .. } => *trace_id,
        }
    }
}

/// 组装后的嵌套因果 Span 树节点，便于失败自反思（Reflexion）或日报消费。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceTreeNode {
    pub span_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    pub name: String,
    pub target: String,
    pub category: String,
    pub level: String,
    pub ts: String,
    pub start_us: u64,
    pub duration_us: u64,
    pub thread: String,
    pub fields: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<TraceTreeEvent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<TraceTreeNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceTreeEvent {
    pub name: String,
    pub target: String,
    pub category: String,
    pub level: String,
    pub ts: String,
    pub t_us: u64,
    pub thread: String,
    pub fields: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceTreeSnapshot {
    pub v: u32,
    pub trace_id: u64,
    pub roots: Vec<TraceTreeNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub orphan_events: Vec<TraceTreeEvent>,
}

#[derive(Default)]
struct JsonFieldVisitor {
    fields: BTreeMap<String, Value>,
}

impl Visit for JsonFieldVisitor {
    fn record_f64(&mut self, field: &Field, value: f64) {
        let v = serde_json::Number::from_f64(value)
            .map(Value::Number)
            .unwrap_or_else(|| Value::String(value.to_string()));
        self.fields.insert(field.name().to_owned(), v);
    }

    fn record_i64(&mut self, field: &Field, value: i64) {
        self.fields
            .insert(field.name().to_owned(), Value::Number(value.into()));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.fields
            .insert(field.name().to_owned(), Value::Number(value.into()));
    }

    fn record_i128(&mut self, field: &Field, value: i128) {
        if let Ok(v) = i64::try_from(value) {
            self.fields
                .insert(field.name().to_owned(), Value::Number(v.into()));
        } else {
            self.fields
                .insert(field.name().to_owned(), Value::String(value.to_string()));
        }
    }

    fn record_u128(&mut self, field: &Field, value: u128) {
        if let Ok(v) = u64::try_from(value) {
            self.fields
                .insert(field.name().to_owned(), Value::Number(v.into()));
        } else {
            self.fields
                .insert(field.name().to_owned(), Value::String(value.to_string()));
        }
    }

    fn record_bool(&mut self, field: &Field, value: bool) {
        self.fields
            .insert(field.name().to_owned(), Value::Bool(value));
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        self.fields
            .insert(field.name().to_owned(), Value::String(value.to_owned()));
    }

    fn record_error(&mut self, field: &Field, value: &(dyn std::error::Error + 'static)) {
        self.fields
            .insert(field.name().to_owned(), Value::String(value.to_string()));
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let rendered = format!("{value:?}");
        let trimmed = if field.name() == "message"
            && rendered.starts_with('"')
            && rendered.ends_with('"')
            && rendered.len() >= 2
        {
            rendered[1..rendered.len() - 1].to_owned()
        } else {
            rendered
        };
        self.fields
            .insert(field.name().to_owned(), Value::String(trimmed));
    }
}

pub(crate) struct SpanData {
    pub(crate) trace_id: u64,
    span_id: u64,
    parent_id: Option<u64>,
    name: String,
    target: String,
    category: String,
    level: String,
    ts: String,
    start_us: u64,
    started_at: Instant,
    thread: String,
    pub(crate) fields: BTreeMap<String, Value>,
}

fn trace_file_name(date: &str) -> String {
    if crate::config_store::has_custom_data_dir() {
        format!("trace-{date}.jsonl")
    } else {
        format!("trace-{date}-p{}.jsonl", std::process::id())
    }
}

/// Pluggable telemetry sink backend (rolling JSONL file, future SQLite/DB, etc.).
pub trait TelemetrySink: Send + Sync + 'static {
    fn write(&self, date: &str, record: &CausalRecord, force_flush: bool);
    fn flush(&self) {}
    fn try_flush(&self) {}
    fn flush_if_dirty(&self) {
        self.flush();
    }
    fn failed_write_count(&self) -> u64 {
        0
    }
}

struct RollingTraceWriter {
    dir: PathBuf,
    current_date: String,
    writer: Option<BufWriter<File>>,
    last_flush: Instant,
    retry_after: Option<Instant>,
    dirty: bool,
    failed_writes: Arc<AtomicU64>,
}

impl RollingTraceWriter {
    fn new(dir: PathBuf, failed_writes: Arc<AtomicU64>) -> Self {
        Self {
            dir,
            current_date: String::new(),
            writer: None,
            last_flush: Instant::now(),
            retry_after: None,
            dirty: false,
            failed_writes,
        }
    }

    fn record_io_error(&self, op: &str, err: &dyn std::fmt::Display) {
        let count = self.failed_writes.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 || count.is_multiple_of(100) {
            write_stderr_lossy(&format!("[Telemetry] JSONL {op} 失败 (累计 {count} 次): {err}"));
        }
    }

    fn ensure_writer(&mut self, date: &str) -> io::Result<()> {
        if self.writer.is_some() && self.current_date == date {
            return Ok(());
        }
        if let Some(until) = self.retry_after
            && Instant::now() < until
        {
            return Err(io::Error::other("遥测文件打开失败退避中"));
        }
        if let Some(mut old) = self.writer.take()
            && let Err(err) = old.flush()
        {
            self.record_io_error("flush_old", &err);
        }
        let open_res = (|| -> io::Result<File> {
            fs::create_dir_all(&self.dir)?;
            let path = self.dir.join(trace_file_name(date));
            OpenOptions::new().create(true).append(true).open(path)
        })();
        let file = match open_res {
            Ok(f) => {
                self.retry_after = None;
                f
            }
            Err(err) => {
                self.retry_after = Some(Instant::now() + OPEN_RETRY_COOLDOWN);
                return Err(err);
            }
        };
        self.current_date = date.to_owned();
        self.writer = Some(BufWriter::new(file));
        self.last_flush = Instant::now();
        cleanup_old_traces(&self.dir, MAX_TRACE_FILES);
        Ok(())
    }

    fn write_record(&mut self, date: &str, record: &CausalRecord, force_flush: bool) {
        if let Err(err) = self.ensure_writer(date) {
            self.record_io_error("ensure_writer", &err);
            return;
        }
        let mut io_err: Option<String> = None;
        if let Some(writer) = self.writer.as_mut() {
            if let Err(err) = serde_json::to_writer(&mut *writer, record) {
                io_err = Some(format!("serialize: {err}"));
            } else if let Err(err) = writeln!(writer) {
                io_err = Some(format!("writeln: {err}"));
            } else {
                self.dirty = true;
                if force_flush || self.last_flush.elapsed() >= FLUSH_INTERVAL {
                    if let Err(err) = writer.flush() {
                        io_err = Some(format!("flush: {err}"));
                    } else {
                        self.dirty = false;
                        self.last_flush = Instant::now();
                    }
                }
            }
        }
        if let Some(msg) = io_err {
            self.record_io_error("write", &msg);
        }
    }

    fn flush(&mut self) {
        let mut err_msg: Option<String> = None;
        if let Some(writer) = self.writer.as_mut() {
            if let Err(err) = writer.flush() {
                err_msg = Some(err.to_string());
            }
            self.last_flush = Instant::now();
        }
        self.dirty = false;
        if let Some(msg) = err_msg {
            self.record_io_error("flush", &msg);
        }
    }

    fn flush_if_dirty(&mut self) {
        if self.dirty {
            self.flush();
        }
    }
}

struct RollingTraceSink {
    writer: Mutex<RollingTraceWriter>,
    failed_writes: Arc<AtomicU64>,
}

impl RollingTraceSink {
    fn new(dir: PathBuf) -> Arc<Self> {
        let failed_writes = Arc::new(AtomicU64::new(0));
        Arc::new(Self {
            writer: Mutex::new(RollingTraceWriter::new(dir, failed_writes.clone())),
            failed_writes,
        })
    }
}

impl TelemetrySink for RollingTraceSink {
    fn write(&self, date: &str, record: &CausalRecord, force_flush: bool) {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        guard.write_record(date, record, force_flush);
    }

    fn flush(&self) {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        guard.flush();
    }

    fn try_flush(&self) {
        match self.writer.try_lock() {
            Ok(mut guard) => guard.flush(),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().flush(),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
    }

    fn flush_if_dirty(&self) {
        let mut guard = self.writer.lock().unwrap_or_else(|e| e.into_inner());
        guard.flush_if_dirty();
    }

    fn failed_write_count(&self) -> u64 {
        self.failed_writes.load(Ordering::Relaxed)
    }
}

fn cleanup_old_traces(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("trace-") && name.ends_with(".jsonl") {
                Some((name, entry.path()))
            } else {
                None
            }
        })
        .collect();

    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let remove_count = files.len().saturating_sub(keep);
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}

pub struct TelemetryStore {
    traces_dir: Option<PathBuf>,
    jsonl_enabled: AtomicBool,
    sink: Mutex<Option<Arc<dyn TelemetrySink>>>,
    log_publisher: OnceLock<bgi_control::LogPublisher>,
    failures_dir: Option<PathBuf>,
    max_failure_dumps: usize,
    ring: Mutex<VecDeque<CausalRecord>>,
    max_ring: usize,
}

impl TelemetryStore {
    /// 创建遥测存储：
    /// - 内存环形缓冲与失败现场自动导出始终启用（黑匣子模式，平时零磁盘 I/O）；
    /// - `record_jsonl == true` 时同步滚动写入全量 `trace-YYYY-MM-DD.jsonl`，并支持运行时热切换。
    pub fn with_options(dir: PathBuf, record_jsonl: bool) -> Arc<Self> {
        let failures_dir = Some(dir.join("failures"));
        let sink: Option<Arc<dyn TelemetrySink>> =
            record_jsonl.then(|| RollingTraceSink::new(dir.clone()) as Arc<dyn TelemetrySink>);
        Arc::new(Self {
            traces_dir: Some(dir),
            jsonl_enabled: AtomicBool::new(record_jsonl),
            sink: Mutex::new(sink),
            log_publisher: OnceLock::new(),
            failures_dir,
            max_failure_dumps: MAX_FAILURE_DUMPS,
            ring: Mutex::new(VecDeque::with_capacity(MAX_RING_RECORDS.min(512))),
            max_ring: MAX_RING_RECORDS,
        })
    }

    #[allow(dead_code)]
    pub fn with_dir(dir: PathBuf) -> Arc<Self> {
        Self::with_options(dir, true)
    }

    #[cfg(test)]
    pub fn in_memory(max_ring: usize) -> Arc<Self> {
        Arc::new(Self {
            traces_dir: None,
            jsonl_enabled: AtomicBool::new(false),
            sink: Mutex::new(None),
            log_publisher: OnceLock::new(),
            failures_dir: None,
            max_failure_dumps: MAX_FAILURE_DUMPS,
            ring: Mutex::new(VecDeque::with_capacity(max_ring.min(512))),
            max_ring,
        })
    }

    pub fn set_log_publisher(&self, publisher: bgi_control::LogPublisher) {
        let _ = self.log_publisher.set(publisher);
    }

    /// 运行时热切换全量 JSONL 录制开关；关闭时会先刷盘并释放文件句柄。
    pub fn set_jsonl_enabled(&self, enabled: bool) {
        self.jsonl_enabled.store(enabled, Ordering::Release);
        let mut guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        if enabled {
            if guard.is_none()
                && let Some(dir) = &self.traces_dir
            {
                *guard = Some(RollingTraceSink::new(dir.clone()));
            }
        } else if let Some(old) = guard.take() {
            old.flush();
        }
    }

    pub fn failed_write_count(&self) -> u64 {
        let guard = self.sink.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_ref().map_or(0, |s| s.failed_write_count())
    }

    fn push(&self, date: &str, record: CausalRecord, force_flush: bool) {
        if self.jsonl_enabled.load(Ordering::Acquire) {
            let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(sink) = sink {
                sink.write(date, &record, force_flush);
            }
        }
        let mut ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        if ring.len() >= self.max_ring {
            ring.pop_front();
        }
        ring.push_back(record);
    }

    pub fn flush(&self) {
        let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink.flush();
        }
    }

    pub fn try_flush(&self) {
        let sink = match self.sink.try_lock() {
            Ok(guard) => guard.clone(),
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner().clone(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if let Some(sink) = sink {
            sink.try_flush();
        }
    }

    pub fn flush_if_dirty(&self) {
        let sink = self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
        if let Some(sink) = sink {
            sink.flush_if_dirty();
        }
    }

    #[allow(dead_code)]
    pub fn recent_records(&self, limit: usize) -> Vec<CausalRecord> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        let skip = ring.len().saturating_sub(limit);
        ring.iter().skip(skip).cloned().collect()
    }

    pub fn records_for_trace(&self, trace_id: u64) -> Vec<CausalRecord> {
        let ring = self.ring.lock().unwrap_or_else(|e| e.into_inner());
        ring.iter()
            .filter(|r| r.trace_id() == trace_id)
            .cloned()
            .collect()
    }

    /// 将指定 `trace_id` 下的扁平 Span/Event 组装成嵌套因果树。
    pub fn build_trace_tree(&self, trace_id: u64) -> Option<TraceTreeSnapshot> {
        let records = self.records_for_trace(trace_id);
        build_trace_tree_from_records(trace_id, &records)
    }

    fn dump_failure_trace(&self, trace_id: u64, tag: &str) -> Result<Option<PathBuf>, String> {
        let Some(dir) = &self.failures_dir else {
            return Ok(None);
        };
        self.dump_trace_tree_in_dir(dir, trace_id, tag, self.max_failure_dumps)
            .map(Some)
    }

    fn dump_trace_tree_in_dir(
        &self,
        dir: &Path,
        trace_id: u64,
        tag: &str,
        keep: usize,
    ) -> Result<PathBuf, String> {
        let snapshot = self
            .build_trace_tree(trace_id)
            .ok_or_else(|| format!("未在内存遥测缓冲中找到 trace_id={trace_id}"))?;
        fs::create_dir_all(dir)
            .map_err(|e| format!("创建失败因果树目录失败 ({}): {e}", dir.display()))?;
        let safe_tag = sanitize_file_tag(tag);
        let (date, time) = local_date_and_time();
        let stamp_date = date.replace('-', "");
        let stamp_time = time.replace(':', "").replace('.', "_");
        let path = dir.join(format!(
            "failure-{stamp_date}-{stamp_time}-{safe_tag}-t{trace_id}.json"
        ));
        let content = serde_json::to_string_pretty(&snapshot)
            .map_err(|e| format!("序列化因果树失败: {e}"))?;
        fs::write(&path, content).map_err(|e| format!("写入因果树文件失败: {e}"))?;
        prune_old_failure_dumps(dir, keep);
        Ok(path)
    }
}

fn sanitize_file_tag(tag: &str) -> String {
    let cleaned: String = tag
        .chars()
        .take(40)
        .map(|c| {
            if c.is_control()
                || matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches([' ', '.']);
    if trimmed.is_empty() {
        "task".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn prune_old_failure_dumps(dir: &Path, keep: usize) {
    if keep == 0 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("failure-") && name.ends_with(".json") {
                Some((name, entry.path()))
            } else {
                None
            }
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let remove_count = files.len().saturating_sub(keep);
    for (_, path) in files.into_iter().take(remove_count) {
        let _ = fs::remove_file(path);
    }
}

fn is_failure_root_span(category: &str, fields: &BTreeMap<String, Value>) -> bool {
    if category != "task" && category != "script" {
        return false;
    }
    if fields.get("ok") == Some(&Value::Bool(false)) {
        return true;
    }
    if fields
        .get("error")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return true;
    }
    if let Some(outcome) = fields.get("outcome").and_then(Value::as_str) {
        let lower = outcome.to_ascii_lowercase();
        if matches!(lower.as_str(), "failed" | "timeout" | "error") {
            return true;
        }
    }
    false
}

pub fn build_trace_tree_from_records(
    trace_id: u64,
    records: &[CausalRecord],
) -> Option<TraceTreeSnapshot> {
    if records.is_empty() {
        return None;
    }

    let mut nodes: HashMap<u64, TraceTreeNode> = HashMap::new();
    let mut order: Vec<u64> = Vec::new();
    let mut events_by_span: HashMap<u64, Vec<TraceTreeEvent>> = HashMap::new();
    let mut orphan_events: Vec<TraceTreeEvent> = Vec::new();

    for rec in records {
        if rec.trace_id() != trace_id {
            continue;
        }
        match rec {
            CausalRecord::Span {
                span_id,
                parent_id,
                name,
                target,
                category,
                level,
                ts,
                start_us,
                duration_us,
                thread,
                fields,
                ..
            } => {
                order.push(*span_id);
                nodes.insert(
                    *span_id,
                    TraceTreeNode {
                        span_id: *span_id,
                        parent_id: *parent_id,
                        name: name.clone(),
                        target: target.clone(),
                        category: category.clone(),
                        level: level.clone(),
                        ts: ts.clone(),
                        start_us: *start_us,
                        duration_us: *duration_us,
                        thread: thread.clone(),
                        fields: fields.clone(),
                        events: Vec::new(),
                        children: Vec::new(),
                    },
                );
            }
            CausalRecord::Event {
                span_id,
                name,
                target,
                category,
                level,
                ts,
                t_us,
                thread,
                fields,
                ..
            } => {
                let ev = TraceTreeEvent {
                    name: name.clone(),
                    target: target.clone(),
                    category: category.clone(),
                    level: level.clone(),
                    ts: ts.clone(),
                    t_us: *t_us,
                    thread: thread.clone(),
                    fields: fields.clone(),
                };
                if let Some(sid) = span_id {
                    events_by_span.entry(*sid).or_default().push(ev);
                } else {
                    orphan_events.push(ev);
                }
            }
        }
    }

    if nodes.is_empty() && orphan_events.is_empty() && events_by_span.is_empty() {
        return None;
    }

    for (sid, mut evs) in events_by_span {
        evs.sort_by_key(|e| e.t_us);
        if let Some(node) = nodes.get_mut(&sid) {
            node.events = evs;
        } else {
            orphan_events.extend(evs);
        }
    }
    orphan_events.sort_by_key(|e| e.t_us);

    // 按自底向上组装父子关系：先按 start_us 排序，确保兄弟节点保持时间顺序。
    let mut children_map: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut root_ids: Vec<u64> = Vec::new();
    for sid in &order {
        let Some(node) = nodes.get(sid) else {
            continue;
        };
        if let Some(pid) = node.parent_id
            && nodes.contains_key(&pid)
            && pid != *sid
        {
            children_map.entry(pid).or_default().push(*sid);
        } else {
            root_ids.push(*sid);
        }
    }

    fn take_subtree(
        sid: u64,
        nodes: &mut HashMap<u64, TraceTreeNode>,
        children_map: &HashMap<u64, Vec<u64>>,
    ) -> Option<TraceTreeNode> {
        let mut node = nodes.remove(&sid)?;
        if let Some(child_ids) = children_map.get(&sid) {
            for &cid in child_ids {
                if let Some(child) = take_subtree(cid, nodes, children_map) {
                    node.children.push(child);
                }
            }
            node.children.sort_by_key(|c| c.start_us);
        }
        Some(node)
    }

    let mut roots = Vec::new();
    for rid in root_ids {
        if let Some(root) = take_subtree(rid, &mut nodes, &children_map) {
            roots.push(root);
        }
    }
    roots.sort_by_key(|r| r.start_us);

    Some(TraceTreeSnapshot {
        v: TELEMETRY_SCHEMA_VERSION,
        trace_id,
        roots,
        orphan_events,
    })
}

pub fn init_global_store() -> Arc<TelemetryStore> {
    GLOBAL_STORE
        .get_or_init(|| {
            TelemetryStore::with_options(traces_dir_path(), jsonl_recording_enabled_from_env())
        })
        .clone()
}

pub fn global_store() -> Option<Arc<TelemetryStore>> {
    GLOBAL_STORE.get().cloned()
}

/// 捕获 `bgi::*` 命名空间下的结构化 Span 与 Event，维护完整因果树的 `tracing_subscriber::Layer`。
pub struct CausalTraceLayer {
    store: Arc<TelemetryStore>,
}

impl CausalTraceLayer {
    pub fn new(store: Arc<TelemetryStore>) -> Self {
        Self { store }
    }
}

impl<S> Layer<S> for CausalTraceLayer
where
    S: Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_new_span(&self, attrs: &Attributes<'_>, id: &Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };

        let parent_ref = if let Some(parent_id) = attrs.parent() {
            ctx.span(parent_id)
        } else if attrs.is_contextual() {
            ctx.lookup_current()
        } else {
            None
        };

        let (trace_id, parent_span_id) = parent_ref
            .as_ref()
            .and_then(|parent| {
                let ext = parent.extensions();
                ext.get::<SpanData>()
                    .map(|data| (data.trace_id, Some(data.span_id)))
            })
            .unwrap_or_else(|| (NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed), None));

        let span_id = NEXT_SPAN_ID.fetch_add(1, Ordering::Relaxed);
        let mut visitor = JsonFieldVisitor::default();
        attrs.record(&mut visitor);

        let meta = attrs.metadata();
        let (date, time) = local_date_and_time();
        let data = SpanData {
            trace_id,
            span_id,
            parent_id: parent_span_id,
            name: meta.name().to_owned(),
            target: meta.target().to_owned(),
            category: category_from_target(meta.target()),
            level: meta.level().as_str().to_owned(),
            ts: format!("{date} {time}"),
            start_us: unix_time_us(),
            started_at: Instant::now(),
            thread: current_thread_label(),
            fields: visitor.fields,
        };

        span.extensions_mut().insert(data);
    }

    fn on_record(&self, id: &Id, values: &Record<'_>, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(id) else {
            return;
        };
        let mut visitor = JsonFieldVisitor::default();
        values.record(&mut visitor);
        if let Some(data) = span.extensions_mut().get_mut::<SpanData>() {
            data.fields.extend(visitor.fields);
        }
    }

    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        let meta = event.metadata();
        let current = ctx.event_span(event);
        let (trace_id, span_id) = current
            .as_ref()
            .and_then(|span| {
                let ext = span.extensions();
                ext.get::<SpanData>()
                    .map(|data| (data.trace_id, Some(data.span_id)))
            })
            .unwrap_or_else(|| (NEXT_TRACE_ID.fetch_add(1, Ordering::Relaxed), None));

        let mut visitor = JsonFieldVisitor::default();
        event.record(&mut visitor);

        let (date, time) = local_date_and_time();
        let force_flush = matches!(
            *meta.level(),
            tracing::Level::ERROR | tracing::Level::WARN
        );
        let name = visitor
            .fields
            .get("event")
            .and_then(Value::as_str)
            .or_else(|| visitor.fields.get("action").and_then(Value::as_str))
            .unwrap_or_else(|| meta.name())
            .to_owned();

        let record = CausalRecord::Event {
            v: TELEMETRY_SCHEMA_VERSION,
            trace_id,
            span_id,
            parent_id: span_id,
            name,
            target: meta.target().to_owned(),
            category: category_from_target(meta.target()),
            level: meta.level().as_str().to_owned(),
            ts: format!("{date} {time}"),
            t_us: unix_time_us(),
            thread: current_thread_label(),
            fields: visitor.fields,
        };

        self.store.push(&date, record, force_flush);
    }

    fn on_close(&self, id: Id, ctx: Context<'_, S>) {
        let Some(span) = ctx.span(&id) else {
            return;
        };
        let Some(data) = span.extensions_mut().remove::<SpanData>() else {
            return;
        };

        let duration_us = data.started_at.elapsed().as_micros().min(u64::MAX as u128) as u64;
        let (date, _) = local_date_and_time();
        let force_flush = data.category == "task"
            || data.category == "script"
            || data.level == "ERROR"
            || data.level == "WARN";
        let trace_id = data.trace_id;
        let should_dump_failure = is_failure_root_span(&data.category, &data.fields);
        let failure_tag = if should_dump_failure {
            data.fields
                .get("script")
                .or_else(|| data.fields.get("task_name"))
                .and_then(Value::as_str)
                .unwrap_or(data.name.as_str())
                .to_owned()
        } else {
            String::new()
        };

        let record = CausalRecord::Span {
            v: TELEMETRY_SCHEMA_VERSION,
            trace_id: data.trace_id,
            span_id: data.span_id,
            parent_id: data.parent_id,
            name: data.name,
            target: data.target,
            category: data.category,
            level: data.level,
            ts: data.ts,
            start_us: data.start_us,
            duration_us,
            thread: data.thread,
            fields: data.fields,
        };

        self.store.push(&date, record, force_flush);

        if should_dump_failure {
            match self.store.dump_failure_trace(trace_id, &failure_tag) {
                Ok(Some(path)) => {
                    let msg = format!("任务失败，已自动导出因果树: {}", path.display());
                    if let Some(pub_ref) = self.store.log_publisher.get() {
                        pub_ref.emit_with_context(
                            bgi_control::LogLevel::Warn,
                            "Telemetry",
                            msg,
                            None,
                            Some(trace_id),
                        );
                    } else {
                        write_stderr_lossy(&format!("[Telemetry] {msg}"));
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    let msg = format!("导出失败因果树出错 (trace_id={trace_id}): {err}");
                    if let Some(pub_ref) = self.store.log_publisher.get() {
                        pub_ref.emit_with_context(
                            bgi_control::LogLevel::Error,
                            "Telemetry",
                            msg,
                            None,
                            Some(trace_id),
                        );
                    } else {
                        write_stderr_lossy(&format!("[Telemetry] {msg}"));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tracing_subscriber::prelude::*;

    #[test]
    fn causal_span_tree_links_task_fsm_vision_and_input() {
        let store = TelemetryStore::in_memory(64);
        let subscriber = tracing_subscriber::registry()
            .with(CausalTraceLayer::new(store.clone()).with_filter(telemetry_target_filter()));

        tracing::subscriber::with_default(subscriber, || {
            let task_span = tracing::info_span!(
                target: "bgi::task",
                "fight.run",
                task_name = "test_fight",
                outcome = tracing::field::Empty
            );
            let _task_guard = task_span.enter();

            {
                let fsm_span = tracing::debug_span!(
                    target: "bgi::fsm",
                    "fight.command",
                    avatar = "钟离",
                    branch = "cast_e_hold"
                );
                let _fsm_guard = fsm_span.enter();

                {
                    let vision_span = tracing::debug_span!(
                        target: "bgi::vision",
                        "combat.classify_e",
                        model = "combat_e",
                        confidence = tracing::field::Empty,
                        matched = tracing::field::Empty
                    );
                    let _v_guard = vision_span.enter();
                    vision_span.record("confidence", 0.94_f64);
                    vision_span.record("matched", true);
                }

                tracing::trace!(
                    target: "bgi::input",
                    action = "key_down",
                    vk = 0x45_u16,
                    key_name = "E",
                    ok = true
                );
            }

            task_span.record("outcome", "finished");

            // 非 bgi::* 目标不应污染因果遥测
            tracing::info!(target: "unrelated::module", "ignored");
        });

        let records = store.recent_records(32);
        assert_eq!(records.len(), 4, "expected 3 spans + 1 input event");

        let trace_id = records[0].trace_id();
        assert!(
            records.iter().all(|r| r.trace_id() == trace_id),
            "all records in the same task must share trace_id"
        );

        let tree = store
            .build_trace_tree(trace_id)
            .expect("trace tree should build");
        assert_eq!(tree.roots.len(), 1);
        let root = &tree.roots[0];
        assert_eq!(root.name, "fight.run");
        assert_eq!(root.category, "task");
        assert_eq!(root.fields.get("outcome"), Some(&Value::String("finished".into())));
        assert_eq!(root.children.len(), 1);

        let fsm = &root.children[0];
        assert_eq!(fsm.name, "fight.command");
        assert_eq!(fsm.category, "fsm");
        assert_eq!(fsm.fields.get("branch"), Some(&Value::String("cast_e_hold".into())));
        assert_eq!(fsm.children.len(), 1);
        assert_eq!(fsm.events.len(), 1);

        let vision = &fsm.children[0];
        assert_eq!(vision.name, "combat.classify_e");
        assert_eq!(vision.category, "vision");
        assert_eq!(vision.fields.get("matched"), Some(&Value::Bool(true)));
        assert!(
            (vision.fields["confidence"].as_f64().unwrap() - 0.94).abs() < 1e-6
        );

        let input_ev = &fsm.events[0];
        assert_eq!(input_ev.category, "input");
        assert_eq!(input_ev.name, "key_down");
        assert_eq!(input_ev.fields.get("vk"), Some(&Value::Number(0x45.into())));
        assert_eq!(input_ev.fields.get("ok"), Some(&Value::Bool(true)));
    }

    #[test]
    fn jsonl_roundtrip_preserves_types_and_builds_tree() {
        let dir = std::env::temp_dir().join(format!(
            "bgi-telemetry-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = TelemetryStore::with_dir(dir.clone());
        let subscriber = tracing_subscriber::registry()
            .with(CausalTraceLayer::new(store.clone()).with_filter(telemetry_target_filter()));

        tracing::subscriber::with_default(subscriber, || {
            let root = tracing::info_span!(target: "bgi::task", "pathing.run", task_id = 7_u64);
            let _g = root.enter();
            tracing::trace!(target: "bgi::input", action = "mouse_click", x = 960_i32, y = 540_i32);
        });
        store.flush();

        let (date, _) = local_date_and_time();
        let file = dir.join(trace_file_name(&date));
        let content = fs::read_to_string(&file).expect("jsonl file written");
        let parsed: Vec<CausalRecord> = content
            .lines()
            .map(|line| serde_json::from_str(line).expect("valid jsonl record"))
            .collect();
        assert_eq!(parsed.len(), 2);
        let trace_id = parsed[0].trace_id();
        let tree = build_trace_tree_from_records(trace_id, &parsed).expect("tree from jsonl");
        assert_eq!(tree.roots.len(), 1);
        assert_eq!(tree.roots[0].events.len(), 1);
        assert_eq!(tree.roots[0].events[0].fields["x"], Value::Number(960.into()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_root_span_auto_dumps_causal_tree_and_success_does_not() {
        let dir = std::env::temp_dir().join(format!(
            "bgi-telemetry-failure-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let store = TelemetryStore::with_options(dir.clone(), false);
        let subscriber = tracing_subscriber::registry()
            .with(CausalTraceLayer::new(store.clone()).with_filter(telemetry_target_filter()));

        tracing::subscriber::with_default(subscriber, || {
            // 成功任务：不应产生任何磁盘文件
            {
                let ok_span = tracing::info_span!(
                    target: "bgi::task",
                    "pathing.loop_run",
                    task_name = "ok_route",
                    outcome = "Success"
                );
                let _g = ok_span.enter();
                tracing::trace!(target: "bgi::input", action = "key_down", vk = 0x57_u16, key_name = "W", ok = true);
            }

            // 失败脚本：关闭时应自动导出 failures/failure-*.json
            {
                let fail_span = tracing::info_span!(
                    target: "bgi::script",
                    "script.run",
                    script = "AutoCommissionNova",
                    ok = tracing::field::Empty,
                    error = tracing::field::Empty
                );
                let _g = fail_span.enter();
                {
                    let ocr = tracing::debug_span!(
                        target: "bgi::vision",
                        "infer.paddle_ocr",
                        model = "paddle_ocr",
                        confidence = 0.42_f64,
                        hits = 0_u64
                    );
                    let _og = ocr.enter();
                }
                tracing::trace!(target: "bgi::input", action = "key_down", vk = 0x46_u16, key_name = "F", ok = true);
                fail_span.record("ok", false);
                fail_span.record("error", "进入委托界面失败");
            }
        });

        // 黑匣子默认模式不应写全量 jsonl
        let (date, _) = local_date_and_time();
        assert!(!dir.join(trace_file_name(&date)).exists());

        let failures_dir = dir.join("failures");
        let files: Vec<PathBuf> = fs::read_dir(&failures_dir)
            .expect("failures dir created")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .collect();
        assert_eq!(files.len(), 1, "only failed root span should dump");

        let content = fs::read_to_string(&files[0]).expect("read failure json");
        let snapshot: TraceTreeSnapshot =
            serde_json::from_str(&content).expect("valid TraceTreeSnapshot");
        assert_eq!(snapshot.roots.len(), 1);
        let root = &snapshot.roots[0];
        assert_eq!(root.name, "script.run");
        assert_eq!(root.fields["ok"], Value::Bool(false));
        assert_eq!(root.children.len(), 1);
        assert_eq!(root.children[0].name, "infer.paddle_ocr");
        assert_eq!(root.events.len(), 1);
        assert_eq!(root.events[0].fields["key_name"], Value::String("F".into()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn failure_dumps_are_pruned_to_max_limit() {
        let dir = std::env::temp_dir().join(format!(
            "bgi-telemetry-prune-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        for i in 1..=5 {
            fs::write(dir.join(format!("failure-20261201-00000{i}-test-t{i}.json")), "{}").unwrap();
        }
        prune_old_failure_dumps(&dir, 2);
        let mut remaining: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec![
                "failure-20261201-000004-test-t4.json",
                "failure-20261201-000005-test-t5.json",
            ]
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sanitize_file_tag_preserves_cjk_and_strips_windows_forbidden_chars() {
        assert_eq!(sanitize_file_tag("10-绝云间-琉璃袋-6个"), "10-绝云间-琉璃袋-6个");
        assert_eq!(sanitize_file_tag("a/b:c*d?\"e<f>g|h."), "a_b_c_d__e_f_g_h");
        assert_eq!(sanitize_file_tag("   ...  "), "task");
    }
}
