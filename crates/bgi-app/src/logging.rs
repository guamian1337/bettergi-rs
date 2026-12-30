use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bgi_control::{LogEntry, LogLevel, LogPublisher, LogSink};
use image::RgbImage;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::Context;
use tracing_subscriber::prelude::*;
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{EnvFilter, Layer};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, w};

const MAX_LOG_AGE_DAYS: i64 = 14;
const MAX_LOG_TOTAL_BYTES: u64 = 100 * 1024 * 1024;
const MAX_FAILED_IMAGES: usize = 50;
const FLUSH_INTERVAL: Duration = Duration::from_secs(1);
const OPEN_RETRY_COOLDOWN: Duration = Duration::from_secs(5);

fn write_stderr_lossy(line: &str) {
    let mut err = io::stderr();
    let _ = writeln!(err, "{line}");
}

static FAILED_IMG_SEQ: AtomicU64 = AtomicU64::new(0);
static LOCAL_OFFSET_SECS: OnceLock<i64> = OnceLock::new();

pub fn log_dir_path() -> PathBuf {
    crate::config_store::user_dir().join("log")
}

pub fn replay_dir_path() -> PathBuf {
    log_dir_path().join("replay")
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    (year, m, d)
}

fn local_offset_secs() -> i64 {
    *LOCAL_OFFSET_SECS.get_or_init(|| {
        let st = unsafe { GetLocalTime() };
        let local_days = days_from_civil(i64::from(st.wYear), i64::from(st.wMonth), i64::from(st.wDay));
        let local_secs = local_days * 86_400
            + i64::from(st.wHour) * 3600
            + i64::from(st.wMinute) * 60
            + i64::from(st.wSecond);
        let utc_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        // Round to nearest minute to absorb sub-second skew between the two clock reads.
        ((local_secs - utc_secs) as f64 / 60.0).round() as i64 * 60
    })
}

pub fn format_unix_ms_local(unix_ms: u64) -> (String, String) {
    let total_secs = (unix_ms / 1000) as i64 + local_offset_secs();
    let ms = unix_ms % 1000;
    let days = total_secs.div_euclid(86_400);
    let rem = total_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    (
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{hour:02}:{minute:02}:{second:02}.{ms:03}"),
    )
}

pub fn local_date_and_time() -> (String, String) {
    let unix_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(u64::MAX as u128) as u64)
        .unwrap_or(0);
    format_unix_ms_local(unix_ms)
}

pub fn open_log_dir() -> Result<PathBuf, String> {
    let dir = log_dir_path();
    fs::create_dir_all(&dir).map_err(|e| format!("创建日志目录失败 ({}): {e}", dir.display()))?;

    let mut wide: Vec<u16> = dir.as_os_str().encode_wide().collect();
    wide.push(0);

    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(wide.as_ptr()),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        return Err(format!("ShellExecuteW 打开日志目录失败 (code={code})"));
    }
    Ok(dir)
}

pub fn failed_dir_path() -> PathBuf {
    log_dir_path().join("failed")
}

pub fn waypoints_dir_path() -> PathBuf {
    log_dir_path().join("waypoints")
}

/// 清洗用于文件名的路线名称（保留中文/字母数字/下划线/连字符，替换 Windows 非法字符）。
pub fn sanitize_filename_component(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .take(64)
        .collect();
    let trimmed = cleaned.trim_matches(['.', ' ', '_']);
    if trimmed.is_empty() {
        "route".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Saves a full-screen debug PNG on waypoint arrival into `data_root()/log/waypoints/`.
#[allow(clippy::too_many_arguments)]
pub fn save_waypoint_image(
    route_name: &str,
    waypoint_index: usize,
    x: f64,
    y: f64,
    width: u32,
    height: u32,
    is_bgr24: bool,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    save_waypoint_image_in_dir(
        &waypoints_dir_path(),
        route_name,
        waypoint_index,
        x,
        y,
        width,
        height,
        is_bgr24,
        bytes,
    )
}

#[allow(clippy::too_many_arguments)]
fn save_waypoint_image_in_dir(
    dir: &Path,
    route_name: &str,
    waypoint_index: usize,
    x: f64,
    y: f64,
    width: u32,
    height: u32,
    is_bgr24: bool,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if width == 0 || height == 0 {
        return Err(format!("无效分辨率 {width}x{height}，跳过保存"));
    }
    let bpp = if is_bgr24 { 3 } else { 4 };
    let expected = (width as usize) * (height as usize) * bpp;
    if bytes.len() < expected {
        return Err(format!(
            "像素缓冲不足 ({width}x{height} bpp={bpp}, 期望 {expected}, 实际 {})",
            bytes.len()
        ));
    }
    fs::create_dir_all(dir)
        .map_err(|e| format!("创建点位截图目录失败 ({}): {e}", dir.display()))?;
    let st = unsafe { GetLocalTime() };
    let safe_route = sanitize_filename_component(route_name);
    let filename = format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}_{:03}-{safe_route}-wp{waypoint_index}-{x:.0}_{y:.0}.png",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    );
    let path = dir.join(filename);
    let px_count = (width as usize) * (height as usize);
    let mut rgb = Vec::with_capacity(px_count * 3);
    for px in bytes[..expected].chunks_exact(bpp) {
        rgb.push(px[2]);
        rgb.push(px[1]);
        rgb.push(px[0]);
    }
    let img = RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| format!("构建 PNG 图像失败 ({width}x{height})"))?;
    img.save(&path)
        .map_err(|e| format!("保存点位截图出错 ({}): {e}", path.display()))?;
    Ok(path)
}

/// Saves a failed CV/capture frame as RGB PNG into `<exe_dir>/log/failed/` and prunes old snapshots.
pub fn save_failed_image(
    tag: &str,
    width: u32,
    height: u32,
    is_bgr24: bool,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    save_failed_image_in_dir(&failed_dir_path(), tag, width, height, is_bgr24, bytes)
}

pub fn save_failed_view(tag: &str, view: bgi_cv::ImageView<'_>) -> Result<PathBuf, String> {
    if view.is_empty() || view.format != bgi_cv::ImageFormat::Bgr24 {
        return Err(format!(
            "失败截图必须是有效的 Bgr24 ImageView，实际为 {}x{}、格式 {:?}",
            view.width, view.height, view.format
        ));
    }
    let expected = (view.width as usize)
        .checked_mul(view.height as usize)
        .and_then(|px| px.checked_mul(3))
        .ok_or_else(|| "失败截图尺寸计算溢出".to_string())?;
    let owned;
    let bytes = if view.is_tight() {
        view.data.get(..expected).ok_or_else(|| {
            format!(
                "失败截图缓冲区不足 ({}x{}, 期望 {expected}, 实际 {})",
                view.width,
                view.height,
                view.data.len()
            )
        })?
    } else {
        owned = view.to_owned_image();
        owned.data()
    };
    save_failed_image(tag, view.width, view.height, true, bytes)
}

fn save_failed_image_in_dir(
    dir: &Path,
    tag: &str,
    width: u32,
    height: u32,
    is_bgr24: bool,
    bytes: &[u8],
) -> Result<PathBuf, String> {
    if width == 0 || height == 0 {
        return Err(format!("无效分辨率 {width}x{height}，跳过保存"));
    }
    let bpp = if is_bgr24 { 3 } else { 4 };
    let expected = (width as usize) * (height as usize) * bpp;
    if bytes.len() < expected {
        return Err(format!(
            "像素缓冲不足 ({width}x{height} bpp={bpp}, 期望 {expected}, 实际 {})",
            bytes.len()
        ));
    }

    fs::create_dir_all(dir)
        .map_err(|e| format!("创建失败截图目录失败 ({}): {e}", dir.display()))?;

    let st = unsafe { GetLocalTime() };
    let seq = FAILED_IMG_SEQ.fetch_add(1, Ordering::Relaxed) + 1;
    let safe_tag: String = tag
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let filename = if crate::config_store::has_custom_data_dir() {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}_{:03}-{safe_tag}-{seq}.png",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
        )
    } else {
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}_{:03}-p{}-{safe_tag}-{seq}.png",
            st.wYear,
            st.wMonth,
            st.wDay,
            st.wHour,
            st.wMinute,
            st.wSecond,
            st.wMilliseconds,
            std::process::id()
        )
    };
    let path = dir.join(filename);

    let px_count = (width as usize) * (height as usize);
    let mut rgb = Vec::with_capacity(px_count * 3);
    for px in bytes[..expected].chunks_exact(bpp) {
        rgb.push(px[2]); // R
        rgb.push(px[1]); // G
        rgb.push(px[0]); // B
    }
    let img = RgbImage::from_raw(width, height, rgb)
        .ok_or_else(|| format!("构建 PNG 图像失败 ({width}x{height})"))?;
    img.save(&path)
        .map_err(|e| format!("保存失败截图出错 ({}): {e}", path.display()))?;

    prune_old_failed_images(dir, MAX_FAILED_IMAGES);
    Ok(path)
}

fn prune_old_failed_images(dir: &Path, keep: usize) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(|res| res.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".png") {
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

fn log_file_name(date: &str) -> String {
    if crate::config_store::has_custom_data_dir() {
        format!("bettergi-{date}.log")
    } else {
        format!("bettergi-{date}-p{}.log", std::process::id())
    }
}

struct RollingFileLogger {
    log_dir: PathBuf,
    current_date: String,
    writer: Option<BufWriter<File>>,
    last_flush: Instant,
    retry_after: Option<Instant>,
    /// write_entry 已写入但尚未 flush 的标记；空闲进程靠后台线程据此刷盘。
    dirty: bool,
    failed_writes: Arc<AtomicU64>,
    #[cfg(test)]
    open_attempts: u64,
}

impl RollingFileLogger {
    fn new(log_dir: PathBuf, failed_writes: Arc<AtomicU64>) -> Self {
        let mut logger = Self {
            log_dir,
            current_date: String::new(),
            writer: None,
            last_flush: Instant::now(),
            retry_after: None,
            dirty: false,
            failed_writes,
            #[cfg(test)]
            open_attempts: 0,
        };
        let (date, _) = local_date_and_time();
        if let Err(err) = logger.ensure_writer(&date) {
            logger.record_io_error("open", &err);
        }
        logger
    }

    fn record_io_error(&self, op: &str, err: &io::Error) {
        let count = self.failed_writes.fetch_add(1, Ordering::Relaxed) + 1;
        if count == 1 || count.is_multiple_of(100) {
            write_stderr_lossy(&format!("[LogSink] 日志文件 {op} 失败 (累计 {count} 次): {err}"));
        }
    }

    fn ensure_writer(&mut self, date: &str) -> io::Result<()> {
        if self.writer.is_some() && self.current_date == date {
            return Ok(());
        }
        if let Some(until) = self.retry_after
            && Instant::now() < until
        {
            return Err(io::Error::other("日志文件打开失败退避中"));
        }

        if let Some(mut old) = self.writer.take()
            && let Err(err) = old.flush()
        {
            self.record_io_error("flush_old", &err);
        }

        #[cfg(test)]
        {
            self.open_attempts += 1;
        }
        let open_res = (|| -> io::Result<File> {
            fs::create_dir_all(&self.log_dir)?;
            let file_path = self.log_dir.join(log_file_name(date));
            OpenOptions::new()
                .create(true)
                .append(true)
                .open(file_path)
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
        cleanup_old_logs(&self.log_dir, date, MAX_LOG_AGE_DAYS, MAX_LOG_TOTAL_BYTES);
        Ok(())
    }

    fn write_entry(&mut self, date: &str, line: &str, force_flush: bool) {
        if let Err(err) = self.ensure_writer(date) {
            self.record_io_error("ensure_writer", &err);
            return;
        }
        let mut flush_err: Option<io::Error> = None;
        let mut write_err: Option<io::Error> = None;
        if let Some(writer) = self.writer.as_mut() {
            if let Err(err) = writeln!(writer, "{line}") {
                write_err = Some(err);
            } else {
                self.dirty = true;
                if force_flush || self.last_flush.elapsed() >= FLUSH_INTERVAL {
                    if let Err(err) = writer.flush() {
                        flush_err = Some(err);
                    } else {
                        self.dirty = false;
                        self.last_flush = Instant::now();
                    }
                }
            }
        }
        if let Some(err) = write_err {
            self.record_io_error("write", &err);
        }
        if let Some(err) = flush_err {
            self.record_io_error("flush", &err);
        }
    }

    fn flush(&mut self) {
        let mut flush_err: Option<io::Error> = None;
        if let Some(writer) = self.writer.as_mut() {
            if let Err(err) = writer.flush() {
                flush_err = Some(err);
            }
            self.last_flush = Instant::now();
        }
        self.dirty = false;
        if let Some(err) = flush_err {
            self.record_io_error("flush", &err);
        }
    }

    /// 空闲期刷盘：仅当有未落盘内容时才执行 I/O。
    fn flush_if_dirty(&mut self) {
        if self.dirty {
            self.flush();
        }
    }
}

/// Pluggable rolling-file + stderr [`LogSink`] backend.
pub struct RollingFileLogSink {
    log_dir: PathBuf,
    logger: Arc<Mutex<RollingFileLogger>>,
    failed_writes: Arc<AtomicU64>,
}

impl RollingFileLogSink {
    pub fn new(log_dir: PathBuf) -> Self {
        let failed_writes = Arc::new(AtomicU64::new(0));
        let logger = Arc::new(Mutex::new(RollingFileLogger::new(
            log_dir.clone(),
            failed_writes.clone(),
        )));
        Self {
            log_dir,
            logger,
            failed_writes,
        }
    }

    pub fn flush_if_dirty(&self) {
        let mut guard = self.logger.lock().unwrap_or_else(|err| err.into_inner());
        guard.flush_if_dirty();
    }

    /// 供 panic hook 调用：优先 `try_lock()` 避免同线程持锁重入死锁；
    /// 若锁已被占用则直接无锁追加写入 `log_dir/panic.log`。
    pub fn write_panic(&self, date: &str, line: &str) {
        write_stderr_lossy(line);
        match self.logger.try_lock() {
            Ok(mut guard) => {
                guard.write_entry(date, line, true);
                guard.flush();
            }
            Err(std::sync::TryLockError::Poisoned(err)) => {
                let mut guard = err.into_inner();
                guard.write_entry(date, line, true);
                guard.flush();
            }
            Err(std::sync::TryLockError::WouldBlock) => {
                let _ = fs::create_dir_all(&self.log_dir);
                let panic_path = self.log_dir.join("panic.log");
                if let Ok(mut file) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(panic_path)
                {
                    let _ = writeln!(file, "{line}");
                    let _ = file.flush();
                }
            }
        }
    }
}

impl LogSink for RollingFileLogSink {
    fn write(&self, entry: &LogEntry) {
        let (date, time) = if entry.unix_ms > 0 {
            format_unix_ms_local(entry.unix_ms)
        } else {
            let (d, t) = local_date_and_time();
            (d, if entry.timestamp.is_empty() { t } else { entry.timestamp.clone() })
        };
        let line = format_log_line(&date, &time, entry);
        #[cfg(debug_assertions)]
        write_stderr_lossy(&line);
        let force_flush = matches!(entry.level, LogLevel::Warn | LogLevel::Error);
        let mut guard = self.logger.lock().unwrap_or_else(|err| err.into_inner());
        guard.write_entry(&date, &line, force_flush);
    }

    fn flush(&self) {
        let mut guard = self.logger.lock().unwrap_or_else(|err| err.into_inner());
        guard.flush();
    }

    fn failed_write_count(&self) -> u64 {
        self.failed_writes.load(Ordering::Relaxed)
    }
}

fn parse_log_date_days(file_name: &str) -> Option<i64> {
    let rest = file_name.strip_prefix("bettergi-")?;
    let date = rest.get(..10)?;
    let mut parts = date.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

fn cleanup_old_logs(log_dir: &Path, today_date: &str, max_age_days: i64, max_total_bytes: u64) {
    let Ok(entries) = fs::read_dir(log_dir) else {
        return;
    };
    let today_days = parse_log_date_days(&format!("bettergi-{today_date}.log"));
    let mut files: Vec<(String, PathBuf, Option<i64>, u64)> = entries
        .filter_map(|res| res.ok())
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with("bettergi-") && name.ends_with(".log") {
                let path = entry.path();
                let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
                let day = parse_log_date_days(&name);
                Some((name, path, day, size))
            } else {
                None
            }
        })
        .collect();

    // Filenames use YYYY-MM-DD so lexicographical order matches chronological order.
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let mut kept = Vec::with_capacity(files.len());
    let mut total_bytes: u64 = 0;
    for item in files {
        let expired = match (today_days, item.2) {
            (Some(today), Some(file_day)) => today - file_day >= max_age_days,
            _ => false,
        };
        if expired {
            let _ = fs::remove_file(&item.1);
        } else {
            total_bytes = total_bytes.saturating_add(item.3);
            kept.push(item);
        }
    }

    // Enforce total size cap oldest-first while preserving the newest log file.
    let mut idx = 0;
    while total_bytes > max_total_bytes && kept.len().saturating_sub(idx) > 1 {
        let (_, ref path, _, size) = kept[idx];
        if fs::remove_file(path).is_ok() {
            total_bytes = total_bytes.saturating_sub(size);
        }
        idx += 1;
    }
}

fn format_log_line(date: &str, time: &str, entry: &LogEntry) -> String {
    let mut ctx = String::new();
    if let Some(tid) = entry.task_id {
        ctx.push_str(&format!("[task={tid}]"));
    }
    if let Some(tr) = entry.trace_id {
        ctx.push_str(&format!("[trace={tr}]"));
    }
    format!(
        "[{date} {time}][{}][{}]{ctx} {}",
        entry.level.tag(),
        entry.target,
        entry.message
    )
}

#[derive(Default)]
struct MessageFieldVisitor {
    message: Option<String>,
    fields: Vec<String>,
}

impl MessageFieldVisitor {
    fn record_pair(&mut self, field: &Field, value: String) {
        if field.name() == "message" {
            self.message = Some(value);
        } else {
            self.fields.push(format!("{}={}", field.name(), value));
        }
    }

    fn finish(self) -> String {
        match (self.message, self.fields.is_empty()) {
            (Some(msg), true) => msg,
            (Some(msg), false) => format!("{msg} ({})", self.fields.join(", ")),
            (None, false) => self.fields.join(", "),
            (None, true) => String::new(),
        }
    }
}

impl Visit for MessageFieldVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.record_pair(field, value.to_owned());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        let rendered = format!("{value:?}");
        // Tracing sometimes records `message` through `record_debug` with surrounding quotes.
        let trimmed = if field.name() == "message"
            && rendered.starts_with('"')
            && rendered.ends_with('"')
            && rendered.len() >= 2
        {
            rendered[1..rendered.len() - 1].to_owned()
        } else {
            rendered
        };
        self.record_pair(field, trimmed);
    }
}

struct UiAndFileTracingLayer {
    publisher: LogPublisher,
}

impl<S> Layer<S> for UiAndFileTracingLayer
where
    S: tracing::Subscriber + for<'a> LookupSpan<'a>,
{
    fn on_event(&self, event: &tracing::Event<'_>, ctx: Context<'_, S>) {
        let level = match *event.metadata().level() {
            tracing::Level::ERROR => LogLevel::Error,
            tracing::Level::WARN => LogLevel::Warn,
            tracing::Level::INFO => LogLevel::Info,
            tracing::Level::DEBUG | tracing::Level::TRACE => LogLevel::Debug,
        };

        let mut task_id = None;
        let mut trace_id = None;
        if let Some(scope) = ctx.event_scope(event) {
            for span in scope.from_root() {
                let ext = span.extensions();
                if let Some(data) = ext.get::<crate::telemetry::SpanData>() {
                    if trace_id.is_none() {
                        trace_id = Some(data.trace_id);
                    }
                    if task_id.is_none() {
                        task_id = data.fields.get("task_id").and_then(serde_json::Value::as_u64);
                    }
                }
            }
        }

        let mut visitor = MessageFieldVisitor::default();
        event.record(&mut visitor);
        let msg = visitor.finish();
        self.publisher
            .emit_with_context(level, event.metadata().target(), msg, task_id, trace_id);
    }
}

pub struct LoggingGuard {
    log_sink: Arc<RollingFileLogSink>,
    telemetry_store: Arc<crate::telemetry::TelemetryStore>,
}

impl Drop for LoggingGuard {
    fn drop(&mut self) {
        self.log_sink.flush();
        self.telemetry_store.flush();
    }
}

pub fn init_logging(publisher: LogPublisher) -> LoggingGuard {
    let log_dir = log_dir_path();
    let log_sink = Arc::new(RollingFileLogSink::new(log_dir));
    let telemetry_store = crate::telemetry::init_global_store();
    telemetry_store.set_log_publisher(publisher.clone());

    publisher.set_timestamp_provider(Some(Arc::new(|| local_date_and_time().1)));
    publisher.add_sink(log_sink.clone());

    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| {
        EnvFilter::new("info,wgpu=warn,wgpu_core=warn,wgpu_hal=warn,naga=warn,i_slint_renderer_skia=warn")
    });

    // Register CausalTraceLayer first so SpanData is populated before UiAndFileTracingLayer reads it.
    let _ = tracing_subscriber::registry()
        .with(
            crate::telemetry::CausalTraceLayer::new(telemetry_store.clone())
                .with_filter(crate::telemetry::telemetry_target_filter()),
        )
        .with(
            UiAndFileTracingLayer {
                publisher: publisher.clone(),
            }
            .with_filter(env_filter),
        )
        .try_init();

    // 空闲期刷盘线程：没有新日志时 write_entry 永远不会触发定时 flush，
    // 空闲进程的启动日志会一直滞留在 BufWriter 里（debug 下常见 Warn/Error
    // 强刷掩盖了这个问题）。每 FLUSH_INTERVAL 检查一次 dirty 标记。
    let flusher = log_sink.clone();
    let telemetry_flusher = telemetry_store.clone();
    let _ = std::thread::Builder::new()
        .name("log-flush".into())
        .spawn(move || {
            loop {
                std::thread::sleep(FLUSH_INTERVAL);
                flusher.flush_if_dirty();
                telemetry_flusher.flush_if_dirty();
            }
        });

    install_panic_hook(publisher, log_sink.clone(), telemetry_store.clone());

    LoggingGuard {
        log_sink,
        telemetry_store,
    }
}

fn install_panic_hook(
    publisher: LogPublisher,
    log_sink: Arc<RollingFileLogSink>,
    telemetry_store: Arc<crate::telemetry::TelemetryStore>,
) {
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic_info| {
        let payload = if let Some(s) = panic_info.payload().downcast_ref::<&str>() {
            (*s).to_owned()
        } else if let Some(s) = panic_info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_owned()
        };

        let location = panic_info
            .location()
            .map(|loc| format!("{}:{}:{}", loc.file(), loc.line(), loc.column()))
            .unwrap_or_else(|| "<unknown location>".to_owned());

        let backtrace = std::backtrace::Backtrace::force_capture();
        let (date, time) = local_date_and_time();
        let message = format!("thread panicked at {location}: {payload}\n{backtrace}");
        let line = format!("[{date} {time}][ERR][panic] {message}");
        log_sink.write_panic(&date, &line);
        telemetry_store.try_flush();
        let _ = &publisher;

        prev_hook(panic_info);
    }));
}

#[cfg(test)]
mod tests {
    use bgi_control::{UiSnapshot, create_control_bus};

    use super::*;

    #[test]
    fn rolling_file_logger_prunes_by_age_and_preserves_same_day_pid_files() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("bettergi-log-test-{unique}"));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        // 1 expired file (>14 days old) + 18 same-day PID files must NOT evict same-day logs.
        fs::write(temp_dir.join("bettergi-2026-11-01-p100.log"), "old").unwrap();
        for pid in 1..=18 {
            fs::write(
                temp_dir.join(format!("bettergi-2026-11-16-p{pid}.log")),
                format!("day 16 pid {pid}"),
            )
            .unwrap();
        }
        cleanup_old_logs(&temp_dir, "2026-11-16", MAX_LOG_AGE_DAYS, MAX_LOG_TOTAL_BYTES);

        let mut names: Vec<String> = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|r| r.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with("bettergi-") && n.ends_with(".log"))
            .collect();
        names.sort();

        assert_eq!(names.len(), 18);
        assert!(!names.iter().any(|n| n.contains("2026-11-01")));

        // Verify size cap prunes oldest files first while keeping the newest.
        cleanup_old_logs(&temp_dir, "2026-11-16", MAX_LOG_AGE_DAYS, 40);
        let mut remaining: Vec<String> = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|r| r.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        remaining.sort();
        assert!(remaining.len() < 18);
        assert!(remaining.iter().any(|n| n == "bettergi-2026-11-16-p9.log"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn format_unix_ms_local_uses_single_instant() {
        let (d, t) = format_unix_ms_local(1_766_620_800_123);
        assert_eq!(d.len(), 10);
        assert_eq!(t.len(), 12);
        assert!(t.ends_with(".123"));
    }

    #[test]
    fn tracing_layer_and_emit_log_share_publisher_cleanly() {
        let (client, _dispatcher, core) = create_control_bus(UiSnapshot::default());
        let publisher = core.log_publisher();
        publisher.set_timestamp_provider(Some(Arc::new(|| "09:30:00.123".to_owned())));

        let subscriber = tracing_subscriber::registry().with(UiAndFileTracingLayer {
            publisher: publisher.clone(),
        });

        tracing::subscriber::with_default(subscriber, || {
            tracing::info!(step = 3, "pathing ready");
            tracing::warn!("low hp");
        });
        core.emit_log(LogLevel::Error, "Core", "manual error");

        let logs = client.recent_logs();
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[0].timestamp, "09:30:00.123");
        assert_eq!(logs[0].level, LogLevel::Info);
        assert!(logs[0].message.contains("pathing ready"));
        assert!(logs[0].message.contains("step=3"));

        assert_eq!(logs[1].level, LogLevel::Warn);
        assert_eq!(logs[1].message, "low hp");

        assert_eq!(logs[2].level, LogLevel::Error);
        assert_eq!(logs[2].target, "Core");
        assert_eq!(logs[2].message, "manual error");
    }

    #[test]
    fn save_waypoint_image_sanitizes_name_and_writes_png() {
        assert_eq!(sanitize_filename_component(r#"a/b:c*d?"e<f>g|h"#), "a_b_c_d__e_f_g_h");
        assert_eq!(sanitize_filename_component("   "), "route");
        let dir = std::env::temp_dir().join(format!(
            "bgi-wp-shot-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        let bgr = vec![10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120];
        let path = save_waypoint_image_in_dir(
            &dir,
            "01/妖精绿艾:测试",
            3,
            4011.5,
            10020.8,
            2,
            2,
            true,
            &bgr,
        )
        .expect("should write waypoint png");
        assert!(path.is_file());
        let name = path.file_name().unwrap().to_string_lossy();
        assert!(name.contains("01_妖精绿艾_测试-wp3-4012_10021.png"), "got {name}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_failed_image_writes_png_and_prunes_excess() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("bettergi-failed-img-test-{unique}"));
        let _ = fs::remove_dir_all(&temp_dir);

        // 4x2 BGR24 frame
        let bgr = vec![
            10u8, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120, 1, 2, 3, 4, 5, 6, 7, 8, 9, 11, 12,
            13,
        ];
        for i in 0..53 {
            let saved = save_failed_image_in_dir(&temp_dir, &format!("sift_{i}"), 4, 2, true, &bgr)
                .unwrap();
            assert!(saved.exists());
        }

        let png_count = fs::read_dir(&temp_dir)
            .unwrap()
            .filter_map(|r| r.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".png"))
            .count();
        assert_eq!(png_count, MAX_FAILED_IMAGES);

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn write_panic_avoids_same_thread_mutex_deadlock_and_writes_fallback_file() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("bettergi-panic-reentry-{unique}"));
        let _ = fs::remove_dir_all(&temp_dir);
        fs::create_dir_all(&temp_dir).unwrap();

        let sink = RollingFileLogSink::new(temp_dir.clone());
        let held_guard = sink.logger.lock().unwrap();
        sink.write_panic("2026-12-25", "[2026-12-25 12:00:00.000][ERR][panic] simulated reentry");
        drop(held_guard);

        let panic_file = temp_dir.join("panic.log");
        let content = fs::read_to_string(&panic_file).expect("fallback panic.log created");
        assert!(content.contains("simulated reentry"));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn rolling_file_logger_backs_off_when_log_dir_unwritable() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let blocker = std::env::temp_dir().join(format!("bettergi-log-blocker-{unique}"));
        fs::write(&blocker, "not a directory").unwrap();

        let failed = Arc::new(AtomicU64::new(0));
        let mut logger = RollingFileLogger::new(blocker.clone(), failed.clone());
        assert_eq!(logger.open_attempts, 1);
        assert!(logger.retry_after.is_some());

        for _ in 0..5 {
            logger.write_entry("2026-12-25", "line", false);
        }
        assert_eq!(
            logger.open_attempts, 1,
            "cooldown must prevent retrying open on every log line"
        );
        assert!(failed.load(Ordering::Relaxed) >= 1);

        let _ = fs::remove_file(&blocker);
    }
}
