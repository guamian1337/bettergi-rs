//! 基于外部 `ffmpeg`（CPU `libsvtav1`）的 AV1 MP4 帧录制与回放模块。
//!
//! 输出文件：
//! - 视频：`<stem>.mp4`（AV1 `yuv420p`，`+faststart` 便于播放器拖动审查）
//! - 时间戳 sidecar：`<stem>.jsonl`（首行为 header，后续每行对应一帧的 `idx/seq/ts_ns/frame_ts`）
//!
//! 录制采用后台线程 + 有界队列，队列满时直接丢帧并计数，绝不反压抓图或触发器主循环。

use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{CapturedFrame, FrameBufferPool, PixelFormat};

const SIDECAR_VERSION: u16 = 1;
const DEFAULT_FPS: u32 = 30;
const DEFAULT_CRF: u32 = 32;
const DEFAULT_PRESET: u8 = 10;
const MAX_FRAME_BYTES: usize = 512 * 1024 * 1024;
const ENCODER_QUEUE_CAPACITY: usize = 8;
const STDERR_TAIL_LIMIT: usize = 4096;
const MAX_DUP_GAP_SECS: u64 = 5;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Error)]
pub enum ReplayError {
    #[error("回放 I/O 失败: {0}")]
    Io(#[from] io::Error),
    #[error("回放元数据解析失败: {0}")]
    Metadata(String),
    #[error("未找到可用的 ffmpeg 或缺少 libsvtav1 编码器: {0}")]
    FfmpegUnavailable(String),
    #[error("ffmpeg 执行失败: {0}")]
    FfmpegFailed(String),
    #[error("不支持的录制/回放格式: {0}")]
    UnsupportedFormat(String),
    #[error("回放帧尺寸无效: {width}x{height}")]
    InvalidDimensions { width: u32, height: u32 },
    #[error("像素长度与图像尺寸不匹配")]
    InvalidPixelLength,
    #[error("帧过大")]
    FrameTooLarge,
    #[error("时间戳无效")]
    InvalidTimestamp,
    #[error("编码器已退出: {0}")]
    EncoderClosed(String),
}

/// AV1 CPU 录制参数（外部 `ffmpeg` + `libsvtav1`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecorderOptions {
    pub fps: u32,
    pub crf: u32,
    pub preset: u8,
}

impl Default for RecorderOptions {
    fn default() -> Self {
        Self {
            fps: DEFAULT_FPS,
            crf: DEFAULT_CRF,
            preset: DEFAULT_PRESET,
        }
    }
}

impl RecorderOptions {
    fn sanitized(self) -> Self {
        Self {
            fps: self.fps.clamp(1, 60),
            crf: self.crf.min(63),
            preset: self.preset.min(13),
        }
    }
}

/// 录制完成后的统计摘要。
#[derive(Debug, Clone)]
pub struct RecordSummary {
    pub path: PathBuf,
    pub sidecar_path: PathBuf,
    pub frames: u64,
    pub dropped_frames: u64,
}

/// 单帧录制/回放数据（携带真实采集时间戳与 `seq`）。
#[derive(Debug, Clone)]
pub struct FrameRecord {
    pub seq: u64,
    pub captured_at: SystemTime,
    pub frame_ts: i64,
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    pub pixels: Vec<u8>,
}

impl FrameRecord {
    pub fn into_frame(self, pool: &FrameBufferPool) -> CapturedFrame {
        let mut data = pool.checkout(self.pixels.len());
        data.as_mut_slice().copy_from_slice(&self.pixels);
        CapturedFrame {
            width: self.width,
            height: self.height,
            format: self.format,
            data,
            reused: false,
            frame_ts: self.frame_ts,
            captured_at: Instant::now(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
enum SidecarLine {
    Header {
        version: u16,
        codec: String,
        encoder: String,
        width: u32,
        height: u32,
        fps: u32,
    },
    Frame {
        idx: u64,
        seq: u64,
        ts_ns: u64,
        frame_ts: i64,
        #[serde(default, skip_serializing_if = "is_false")]
        dup: bool,
    },
}

fn is_false(v: &bool) -> bool {
    !*v
}

struct PendingFrame {
    seq: u64,
    ts_ns: u64,
    frame_ts: i64,
    width: u32,
    height: u32,
    format: PixelFormat,
    pixels: Vec<u8>,
}

struct EncoderWorkerResult {
    frames: u64,
    wrote_output: bool,
    error: Option<ReplayError>,
}

struct SharedEncoderCounters {
    encoded_frames: AtomicU64,
    dropped_frames: AtomicU64,
    aborted: AtomicBool,
}

/// AV1 CPU MP4 异步录制器（基于 `ffmpeg` + `libsvtav1`）。
pub struct FrameRecorder {
    tx: Option<SyncSender<PendingFrame>>,
    worker: Option<JoinHandle<EncoderWorkerResult>>,
    path: PathBuf,
    sidecar_path: PathBuf,
    temp_video_path: PathBuf,
    temp_sidecar_path: PathBuf,
    counters: Arc<SharedEncoderCounters>,
    finished: bool,
}

impl FrameRecorder {
    /// 使用默认参数（30fps、CRF 32、preset 10）创建 AV1 MP4 录制器。
    pub fn create(path: impl AsRef<Path>) -> Result<Self, ReplayError> {
        Self::create_with_options(path, RecorderOptions::default())
    }

    /// 使用指定参数创建 AV1 MP4 录制器，并立即检查 `ffmpeg` 与 `libsvtav1` 可用性。
    pub fn create_with_options(
        path: impl AsRef<Path>,
        options: RecorderOptions,
    ) -> Result<Self, ReplayError> {
        ensure_ffmpeg_svtav1()?;
        let opts = options.sanitized();
        let target = resolve_record_path(path.as_ref())?;
        if let Some(parent) = target.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let sidecar_path = sidecar_path_for(&target);
        let temp_video_path = temp_path_for(&target);
        let temp_sidecar_path = temp_path_for(&sidecar_path);
        let counters = Arc::new(SharedEncoderCounters {
            encoded_frames: AtomicU64::new(0),
            dropped_frames: AtomicU64::new(0),
            aborted: AtomicBool::new(false),
        });
        let (tx, rx) = mpsc::sync_channel::<PendingFrame>(ENCODER_QUEUE_CAPACITY);
        let worker_counters = Arc::clone(&counters);
        let worker_temp_video = temp_video_path.clone();
        let worker_temp_sidecar = temp_sidecar_path.clone();
        let worker = thread::Builder::new()
            .name("bgi-av1-encoder".into())
            .spawn(move || {
                run_encoder_worker(
                    rx,
                    worker_temp_video,
                    worker_temp_sidecar,
                    opts,
                    worker_counters,
                )
            })
            .map_err(ReplayError::Io)?;

        Ok(Self {
            tx: Some(tx),
            worker: Some(worker),
            path: target,
            sidecar_path,
            temp_video_path,
            temp_sidecar_path,
            counters,
            finished: false,
        })
    }

    /// 将一帧异步投递到编码队列；队列满时直接丢帧并返回 `Ok(false)`。
    pub fn record_frame(
        &mut self,
        seq: u64,
        captured_at: SystemTime,
        frame: &CapturedFrame,
    ) -> Result<bool, ReplayError> {
        self.record_pixels(
            seq,
            captured_at,
            frame.frame_ts,
            frame.width,
            frame.height,
            frame.format,
            frame.data.as_slice(),
        )
    }

    /// 将原始连续像素切片异步投递到编码队列；队列满时直接丢帧并返回 `Ok(false)`。
    #[allow(clippy::too_many_arguments)]
    pub fn record_pixels(
        &mut self,
        seq: u64,
        captured_at: SystemTime,
        frame_ts: i64,
        width: u32,
        height: u32,
        format: PixelFormat,
        pixels: &[u8],
    ) -> Result<bool, ReplayError> {
        validate_dimensions(width, height, format, pixels.len())?;
        let ts_ns = system_time_to_nanos(captured_at)?;
        let Some(tx) = self.tx.as_ref() else {
            return Err(ReplayError::EncoderClosed("录制通道已关闭".into()));
        };
        let pending = PendingFrame {
            seq,
            ts_ns,
            frame_ts,
            width,
            height,
            format,
            pixels: pixels.to_vec(),
        };
        match tx.try_send(pending) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => {
                self.counters.dropped_frames.fetch_add(1, Ordering::Relaxed);
                Ok(false)
            }
            Err(TrySendError::Disconnected(_)) => {
                let reason = self
                    .finish_worker_only()
                    .and_then(|r| r.error)
                    .map(|e| e.to_string())
                    .unwrap_or_else(|| "编码线程意外退出".into());
                Err(ReplayError::EncoderClosed(reason))
            }
        }
    }

    pub fn frames(&self) -> u64 {
        self.counters.encoded_frames.load(Ordering::Relaxed)
    }

    pub fn dropped_frames(&self) -> u64 {
        self.counters.dropped_frames.load(Ordering::Relaxed)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 结束录制、等待 `ffmpeg` 刷完尾帧并原子落盘 `.mp4` 与 `.jsonl`。
    pub fn finish(mut self) -> Result<RecordSummary, ReplayError> {
        self.tx.take();
        let result = self.finish_worker_only().ok_or_else(|| {
            ReplayError::EncoderClosed("编码线程句柄已释放".into())
        })?;
        self.finished = true;
        let dropped_frames = self.counters.dropped_frames.load(Ordering::Relaxed);
        if let Some(err) = result.error {
            cleanup_temp_files(&self.temp_video_path, &self.temp_sidecar_path);
            return Err(err);
        }
        if result.wrote_output {
            replace_file(&self.temp_video_path, &self.path)?;
            replace_file(&self.temp_sidecar_path, &self.sidecar_path)?;
        } else {
            cleanup_temp_files(&self.temp_video_path, &self.temp_sidecar_path);
        }
        Ok(RecordSummary {
            path: self.path.clone(),
            sidecar_path: self.sidecar_path.clone(),
            frames: result.frames,
            dropped_frames,
        })
    }

    fn finish_worker_only(&mut self) -> Option<EncoderWorkerResult> {
        let handle = self.worker.take()?;
        match handle.join() {
            Ok(res) => Some(res),
            Err(_) => Some(EncoderWorkerResult {
                frames: self.counters.encoded_frames.load(Ordering::Relaxed),
                wrote_output: false,
                error: Some(ReplayError::EncoderClosed("编码线程 panic".into())),
            }),
        }
    }
}

impl Drop for FrameRecorder {
    fn drop(&mut self) {
        if !self.finished {
            self.counters.aborted.store(true, Ordering::Release);
            self.tx.take();
            if let Some(handle) = self.worker.take() {
                let _ = handle.join();
            }
            cleanup_temp_files(&self.temp_video_path, &self.temp_sidecar_path);
        }
    }
}

struct ActiveEncoder {
    child: Child,
    stdin: BufWriter<std::process::ChildStdin>,
    stderr_thread: Option<JoinHandle<String>>,
    sidecar: BufWriter<File>,
    src_width: u32,
    src_height: u32,
    format: PixelFormat,
    fps: u32,
    start_ts_ns: Option<u64>,
    emitted_frames: u64,
    last_frame_meta: Option<(u64, u64, i64)>,
    last_pixels: Vec<u8>,
}

impl ActiveEncoder {
    fn start(
        temp_video: &Path,
        temp_sidecar: &Path,
        first: &PendingFrame,
        opts: RecorderOptions,
    ) -> Result<Self, ReplayError> {
        let enc_w = first.width & !1;
        let enc_h = first.height & !1;
        if enc_w == 0 || enc_h == 0 {
            return Err(ReplayError::InvalidDimensions {
                width: first.width,
                height: first.height,
            });
        }
        let pix_fmt = match first.format {
            PixelFormat::Bgr24 => "bgr24",
            PixelFormat::Bgra32 => "bgra",
        };
        let mut cmd = new_hidden_command("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-y",
            "-loglevel",
            "error",
            "-f",
            "rawvideo",
            "-pix_fmt",
            pix_fmt,
            "-s",
            &format!("{}x{}", first.width, first.height),
            "-framerate",
            &opts.fps.to_string(),
            "-i",
            "pipe:0",
        ]);
        if enc_w != first.width || enc_h != first.height {
            // 奇数尺寸用裁剪取偶，保留 1:1 像素不引入缩放模糊
            cmd.args(["-vf", "crop=trunc(iw/2)*2:trunc(ih/2)*2"]);
        }
        cmd.args([
            "-an",
            "-c:v",
            "libsvtav1",
            "-preset",
            &opts.preset.to_string(),
            "-crf",
            &opts.crf.to_string(),
            "-pix_fmt",
            "yuv420p",
            "-g",
            &(opts.fps.saturating_mul(2)).max(1).to_string(),
            "-svtav1-params",
            "tune=0:lp=0",
            "-f",
            "mp4",
            "-movflags",
            "+faststart",
        ]);
        cmd.arg(temp_video);
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| ReplayError::FfmpegUnavailable(format!("启动 ffmpeg 失败: {e}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ReplayError::FfmpegFailed("无法获取 ffmpeg stdin".into()))?;
        let stderr_thread = child.stderr.take().map(spawn_stderr_reader);

        let mut sidecar = BufWriter::new(File::create(temp_sidecar)?);
        let header = SidecarLine::Header {
            version: SIDECAR_VERSION,
            codec: "av1".into(),
            encoder: "libsvtav1".into(),
            width: enc_w,
            height: enc_h,
            fps: opts.fps,
        };
        serde_json::to_writer(&mut sidecar, &header)
            .map_err(|e| ReplayError::Metadata(e.to_string()))?;
        sidecar.write_all(b"\n")?;

        Ok(Self {
            child,
            stdin: BufWriter::new(stdin),
            stderr_thread,
            sidecar,
            src_width: first.width,
            src_height: first.height,
            format: first.format,
            fps: opts.fps,
            start_ts_ns: None,
            emitted_frames: 0,
            last_frame_meta: None,
            last_pixels: Vec::new(),
        })
    }

    fn write_raw_and_meta(
        &mut self,
        idx: u64,
        seq: u64,
        ts_ns: u64,
        frame_ts: i64,
        dup: bool,
        pixels: &[u8],
    ) -> Result<(), ReplayError> {
        self.stdin.write_all(pixels).map_err(|err| {
            let detail = self.finish_after_error();
            if detail.is_empty() {
                ReplayError::Io(err)
            } else {
                ReplayError::FfmpegFailed(format!("{err}; {detail}"))
            }
        })?;
        let line = SidecarLine::Frame {
            idx,
            seq,
            ts_ns,
            frame_ts,
            dup,
        };
        serde_json::to_writer(&mut self.sidecar, &line)
            .map_err(|e| ReplayError::Metadata(e.to_string()))?;
        self.sidecar.write_all(b"\n")?;
        Ok(())
    }

    /// 按真实 `ts_ns` 时间戳对齐到目标 CFR 槽位，必要时补上一帧以保证 1:1 真实播放速度。
    fn write_frame(&mut self, frame: &PendingFrame) -> Result<u64, ReplayError> {
        let target_idx = match self.start_ts_ns {
            None => {
                self.start_ts_ns = Some(frame.ts_ns);
                0
            }
            Some(start_ts) => {
                let elapsed_ns = frame.ts_ns.saturating_sub(start_ts);
                let ideal =
                    ((u128::from(elapsed_ns) * u128::from(self.fps) + 500_000_000) / 1_000_000_000)
                        as u64;
                let max_gap = u64::from(self.fps).saturating_mul(MAX_DUP_GAP_SECS);
                if ideal > self.emitted_frames.saturating_add(max_gap) {
                    // 发生休眠或长时间中断时平移时间原点，避免灌入海量重复帧
                    let clamped_target = self.emitted_frames.saturating_add(max_gap);
                    let shifted_elapsed =
                        (u128::from(clamped_target) * 1_000_000_000 / u128::from(self.fps)) as u64;
                    self.start_ts_ns = Some(frame.ts_ns.saturating_sub(shifted_elapsed));
                    clamped_target
                } else {
                    ideal
                }
            }
        };

        // 如果到达间隔过短（已落在上一槽位），只保留新帧覆盖或忽略过密帧：
        // 丢掉多余超频帧，严格保证 MP4 时间轴不变成慢动作。
        if self.emitted_frames > 0 && target_idx < self.emitted_frames {
            return Ok(self.emitted_frames);
        }

        // 用上一帧补齐缺失的 CFR 槽位，保证实际采集 < 30fps 或卡顿时仍是 1.00x 倍速。
        if let Some((prev_seq, _prev_ts, prev_frame_ts)) = self.last_frame_meta
            && target_idx > self.emitted_frames
            && !self.last_pixels.is_empty()
        {
            let start_ts = self.start_ts_ns.unwrap_or(frame.ts_ns);
            let prev_pixels = std::mem::take(&mut self.last_pixels);
            while self.emitted_frames < target_idx {
                let idx = self.emitted_frames;
                let interp_ts = start_ts.saturating_add(
                    (u128::from(idx) * 1_000_000_000 / u128::from(self.fps)) as u64,
                );
                self.write_raw_and_meta(idx, prev_seq, interp_ts, prev_frame_ts, true, &prev_pixels)?;
                self.emitted_frames += 1;
            }
            self.last_pixels = prev_pixels;
        }

        let idx = self.emitted_frames;
        self.write_raw_and_meta(idx, frame.seq, frame.ts_ns, frame.frame_ts, false, &frame.pixels)?;
        self.emitted_frames += 1;
        self.last_frame_meta = Some((frame.seq, frame.ts_ns, frame.frame_ts));
        self.last_pixels.resize(frame.pixels.len(), 0);
        self.last_pixels.copy_from_slice(&frame.pixels);
        Ok(self.emitted_frames)
    }

    fn finish_ok(mut self) -> Result<(), ReplayError> {
        let _ = self.stdin.flush();
        drop(self.stdin);
        let status = self.child.wait()?;
        let stderr = join_stderr_reader(self.stderr_thread.take());
        if !status.success() {
            return Err(ReplayError::FfmpegFailed(format!(
                "退出码 {:?}: {}",
                status.code(),
                stderr.trim()
            )));
        }
        self.sidecar.flush()?;
        self.sidecar.get_ref().sync_data()?;
        Ok(())
    }

    fn abort(mut self) {
        drop(self.stdin);
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = join_stderr_reader(self.stderr_thread.take());
    }

    fn finish_after_error(&mut self) -> String {
        let _ = self.child.wait();
        join_stderr_reader(self.stderr_thread.take())
    }
}

fn run_encoder_worker(
    rx: mpsc::Receiver<PendingFrame>,
    temp_video: PathBuf,
    temp_sidecar: PathBuf,
    opts: RecorderOptions,
    counters: Arc<SharedEncoderCounters>,
) -> EncoderWorkerResult {
    let mut encoder: Option<ActiveEncoder> = None;
    let mut frames = 0u64;
    let mut warned_mismatch = false;

    while let Ok(frame) = rx.recv() {
        if counters.aborted.load(Ordering::Acquire) {
            if let Some(enc) = encoder.take() {
                enc.abort();
            }
            return EncoderWorkerResult {
                frames,
                wrote_output: false,
                error: None,
            };
        }
        let active = match encoder.as_mut() {
            Some(enc) => enc,
            None => match ActiveEncoder::start(&temp_video, &temp_sidecar, &frame, opts) {
                Ok(enc) => encoder.insert(enc),
                Err(err) => {
                    return EncoderWorkerResult {
                        frames,
                        wrote_output: false,
                        error: Some(err),
                    };
                }
            },
        };
        if frame.width != active.src_width
            || frame.height != active.src_height
            || frame.format != active.format
        {
            counters.dropped_frames.fetch_add(1, Ordering::Relaxed);
            if !warned_mismatch {
                warned_mismatch = true;
                tracing::warn!(
                    target: "bgi::capture",
                    expected_w = active.src_width,
                    expected_h = active.src_height,
                    actual_w = frame.width,
                    actual_h = frame.height,
                    "录制期间窗口尺寸或像素格式变化，跳过不匹配帧"
                );
            }
            continue;
        }
        match active.write_frame(&frame) {
            Ok(total) => {
                frames = total;
                counters.encoded_frames.store(frames, Ordering::Relaxed);
            }
            Err(err) => {
                if let Some(enc) = encoder.take() {
                    enc.abort();
                }
                return EncoderWorkerResult {
                    frames,
                    wrote_output: false,
                    error: Some(err),
                };
            }
        }
    }

    if counters.aborted.load(Ordering::Acquire) {
        if let Some(enc) = encoder.take() {
            enc.abort();
        }
        return EncoderWorkerResult {
            frames,
            wrote_output: false,
            error: None,
        };
    }

    let Some(enc) = encoder.take() else {
        return EncoderWorkerResult {
            frames: 0,
            wrote_output: false,
            error: None,
        };
    };
    match enc.finish_ok() {
        Ok(()) => EncoderWorkerResult {
            frames,
            wrote_output: true,
            error: None,
        },
        Err(err) => EncoderWorkerResult {
            frames,
            wrote_output: false,
            error: Some(err),
        },
    }
}

/// AV1 MP4 回放解码器（通过 `ffmpeg` 输出 `BGR24` 帧，可选读取 `.jsonl` sidecar 元数据）。
pub struct FrameReplay {
    child: Child,
    stdout: BufReader<std::process::ChildStdout>,
    stderr_thread: Option<JoinHandle<String>>,
    sidecar: Option<BufReader<File>>,
    path: PathBuf,
    width: u32,
    height: u32,
    fps: u32,
    next_idx: u64,
    finished: bool,
}

impl FrameReplay {
    /// 打开指定 `.mp4` 文件（或包含 `.mp4` 的目录，自动选取最新文件）。
    pub fn open(path: impl AsRef<Path>) -> Result<Self, ReplayError> {
        ensure_ffmpeg_present()?;
        let mp4_path = resolve_replay_path(path.as_ref())?;
        let sidecar_path = sidecar_path_for(&mp4_path);
        let (sidecar, meta_dims) = open_sidecar(&sidecar_path)?;
        let (width, height, fps) = match meta_dims {
            Some(v) => v,
            None => probe_video_dimensions(&mp4_path)?,
        };
        if width == 0 || height == 0 {
            return Err(ReplayError::InvalidDimensions { width, height });
        }
        let frame_bytes = (width as usize)
            .checked_mul(height as usize)
            .and_then(|v| v.checked_mul(3))
            .ok_or(ReplayError::FrameTooLarge)?;
        if frame_bytes > MAX_FRAME_BYTES {
            return Err(ReplayError::FrameTooLarge);
        }

        let mut cmd = new_hidden_command("ffmpeg");
        cmd.args([
            "-hide_banner",
            "-nostdin",
            "-loglevel",
            "error",
            "-i",
        ])
        .arg(&mp4_path)
        .args(["-f", "rawvideo", "-pix_fmt", "bgr24", "pipe:1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

        let mut child = cmd
            .spawn()
            .map_err(|e| ReplayError::FfmpegUnavailable(format!("启动 ffmpeg 失败: {e}")))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ReplayError::FfmpegFailed("无法获取 ffmpeg stdout".into()))?;
        let stderr_thread = child.stderr.take().map(spawn_stderr_reader);

        Ok(Self {
            child,
            stdout: BufReader::with_capacity(frame_bytes.min(4 * 1024 * 1024), stdout),
            stderr_thread,
            sidecar,
            path: mp4_path,
            width,
            height,
            fps,
            next_idx: 0,
            finished: false,
        })
    }

    pub fn next_frame(&mut self) -> Result<Option<FrameRecord>, ReplayError> {
        if self.finished {
            return Ok(None);
        }
        let frame_bytes = (self.width as usize) * (self.height as usize) * 3;
        let mut pixels = vec![0u8; frame_bytes];
        let mut offset = 0usize;
        while offset < frame_bytes {
            let read = self.stdout.read(&mut pixels[offset..])?;
            if read == 0 {
                self.finished = true;
                let status = self.child.wait()?;
                let stderr = join_stderr_reader(self.stderr_thread.take());
                if offset == 0 && status.success() {
                    return Ok(None);
                }
                return Err(ReplayError::FfmpegFailed(format!(
                    "解码提前结束 (read={offset}/{frame_bytes}, status={:?}): {}",
                    status.code(),
                    stderr.trim()
                )));
            }
            offset += read;
        }

        let idx = self.next_idx;
        self.next_idx += 1;
        let (seq, captured_at, frame_ts) = self.read_next_sidecar_meta(idx)?;
        Ok(Some(FrameRecord {
            seq,
            captured_at,
            frame_ts,
            width: self.width,
            height: self.height,
            format: PixelFormat::Bgr24,
            pixels,
        }))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn fps(&self) -> u32 {
        self.fps
    }

    fn read_next_sidecar_meta(
        &mut self,
        fallback_seq: u64,
    ) -> Result<(u64, SystemTime, i64), ReplayError> {
        let Some(reader) = self.sidecar.as_mut() else {
            return Ok((fallback_seq, SystemTime::now(), 0));
        };
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader.read_line(&mut line)?;
            if n == 0 {
                return Ok((fallback_seq, SystemTime::now(), 0));
            }
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let parsed: SidecarLine = serde_json::from_str(trimmed)
                .map_err(|e| ReplayError::Metadata(format!("sidecar 帧行无效: {e}")))?;
            if let SidecarLine::Frame {
                seq,
                ts_ns,
                frame_ts,
                ..
            } = parsed
            {
                let ts = UNIX_EPOCH
                    .checked_add(Duration::from_nanos(ts_ns))
                    .ok_or(ReplayError::InvalidTimestamp)?;
                return Ok((seq, ts, frame_ts));
            }
        }
    }
}

impl Drop for FrameReplay {
    fn drop(&mut self) {
        if !self.finished {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = join_stderr_reader(self.stderr_thread.take());
    }
}

fn new_hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

fn ensure_ffmpeg_present() -> Result<(), ReplayError> {
    static CHECK: OnceLock<Result<(), String>> = OnceLock::new();
    CHECK
        .get_or_init(|| {
            let out = new_hidden_command("ffmpeg")
                .arg("-version")
                .output()
                .map_err(|e| format!("无法执行 ffmpeg（请确保已安装并加入 PATH）: {e}"))?;
            if !out.status.success() {
                return Err(format!("ffmpeg -version 返回 {:?}", out.status.code()));
            }
            Ok(())
        })
        .clone()
        .map_err(ReplayError::FfmpegUnavailable)
}

fn ensure_ffmpeg_svtav1() -> Result<(), ReplayError> {
    static CHECK: OnceLock<Result<(), String>> = OnceLock::new();
    CHECK
        .get_or_init(|| {
            let out = new_hidden_command("ffmpeg")
                .args(["-hide_banner", "-encoders"])
                .output()
                .map_err(|e| format!("无法执行 ffmpeg（请确保已安装并加入 PATH）: {e}"))?;
            if !out.status.success() {
                return Err(format!("ffmpeg -encoders 返回 {:?}", out.status.code()));
            }
            let text = String::from_utf8_lossy(&out.stdout);
            if !text.contains("libsvtav1") {
                return Err("当前 ffmpeg 构建不包含 CPU AV1 编码器 libsvtav1".into());
            }
            Ok(())
        })
        .clone()
        .map_err(ReplayError::FfmpegUnavailable)
}

fn resolve_record_path(raw: &Path) -> Result<PathBuf, ReplayError> {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let file_name = format!("av1_{secs}.mp4");
    if raw.as_os_str().is_empty() {
        return Ok(PathBuf::from("log").join("replay").join(file_name));
    }
    let raw_str = raw.to_string_lossy();
    let looks_like_dir = raw.is_dir()
        || raw_str.ends_with('\\')
        || raw_str.ends_with('/')
        || raw.extension().is_none();
    if looks_like_dir {
        return Ok(raw.join(file_name));
    }
    let ext = raw
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "mp4" {
        Ok(raw.to_path_buf())
    } else {
        Err(ReplayError::UnsupportedFormat(format!(
            "仅支持保存为 .mp4（当前: .{ext}）"
        )))
    }
}

fn resolve_replay_path(raw: &Path) -> Result<PathBuf, ReplayError> {
    if raw.as_os_str().is_empty() {
        return resolve_replay_path(Path::new("log/replay"));
    }
    if raw.is_dir() {
        let mut newest: Option<(SystemTime, PathBuf)> = None;
        for entry in fs::read_dir(raw)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_mp4 = path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("mp4"));
            if !is_mp4 {
                continue;
            }
            let modified = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(UNIX_EPOCH);
            match &newest {
                Some((best_time, _)) if modified <= *best_time => {}
                _ => newest = Some((modified, path)),
            }
        }
        return newest
            .map(|(_, path)| path)
            .ok_or_else(|| ReplayError::Metadata(format!("目录中未找到 .mp4 文件: {}", raw.display())));
    }
    let ext = raw
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ext == "bgi" {
        return Err(ReplayError::UnsupportedFormat(
            "旧版 .bgi 原始帧格式已移除，请使用 AV1 .mp4".into(),
        ));
    }
    if ext != "mp4" {
        return Err(ReplayError::UnsupportedFormat(format!(
            "仅支持回放 .mp4 文件（当前: {}）",
            raw.display()
        )));
    }
    Ok(raw.to_path_buf())
}

fn sidecar_path_for(mp4: &Path) -> PathBuf {
    mp4.with_extension("jsonl")
}

fn temp_path_for(path: &Path) -> PathBuf {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("tmp");
    path.with_extension(format!("{ext}.tmp"))
}

fn open_sidecar(
    path: &Path,
) -> Result<(Option<BufReader<File>>, Option<(u32, u32, u32)>), ReplayError> {
    if !path.is_file() {
        return Ok((None, None));
    }
    let mut reader = BufReader::new(File::open(path)?);
    let mut first_line = String::new();
    let n = reader.read_line(&mut first_line)?;
    if n == 0 {
        return Ok((None, None));
    }
    let parsed: SidecarLine = serde_json::from_str(first_line.trim())
        .map_err(|e| ReplayError::Metadata(format!("sidecar 文件头无效: {e}")))?;
    match parsed {
        SidecarLine::Header {
            version,
            width,
            height,
            fps,
            ..
        } if version == SIDECAR_VERSION => Ok((Some(reader), Some((width, height, fps)))),
        SidecarLine::Header { version, .. } => Err(ReplayError::Metadata(format!(
            "不支持的 sidecar 版本: {version}"
        ))),
        SidecarLine::Frame { .. } => Err(ReplayError::Metadata("sidecar 缺少 header 行".into())),
    }
}

fn probe_video_dimensions(path: &Path) -> Result<(u32, u32, u32), ReplayError> {
    let out = new_hidden_command("ffmpeg")
        .args(["-hide_banner", "-i"])
        .arg(path)
        .output()
        .map_err(|e| ReplayError::FfmpegUnavailable(format!("探测视频尺寸失败: {e}")))?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    parse_ffmpeg_video_info(&stderr)
        .ok_or_else(|| ReplayError::Metadata(format!("无法从 ffmpeg 输出解析视频分辨率: {stderr}")))
}

fn parse_ffmpeg_video_info(stderr: &str) -> Option<(u32, u32, u32)> {
    for line in stderr.lines() {
        if !line.contains("Video:") {
            continue;
        }
        let mut dims: Option<(u32, u32)> = None;
        let mut fps: u32 = DEFAULT_FPS;
        for part in line.split(',') {
            let trimmed = part.trim();
            if dims.is_none() {
                let token = trimmed.split_whitespace().next().unwrap_or("");
                if let Some((w_str, h_str)) = token.split_once('x')
                    && let (Ok(w), Ok(h)) = (w_str.parse::<u32>(), h_str.parse::<u32>())
                    && w > 0
                    && h > 0
                {
                    dims = Some((w, h));
                }
            }
            if let Some(fps_str) = trimmed.strip_suffix(" fps")
                && let Ok(v) = fps_str.trim().parse::<f32>()
                && v >= 1.0
            {
                fps = v.round().clamp(1.0, 240.0) as u32;
            }
        }
        if let Some((w, h)) = dims {
            return Some((w, h, fps));
        }
    }
    None
}

fn spawn_stderr_reader(stderr: std::process::ChildStderr) -> JoinHandle<String> {
    thread::Builder::new()
        .name("bgi-ffmpeg-stderr".into())
        .spawn(move || {
            let mut buf = Vec::new();
            let mut chunk = [0u8; 1024];
            let mut reader = stderr;
            while let Ok(n) = reader.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&chunk[..n]);
                if buf.len() > STDERR_TAIL_LIMIT {
                    let drop_len = buf.len() - STDERR_TAIL_LIMIT;
                    buf.drain(..drop_len);
                }
            }
            String::from_utf8_lossy(&buf).into_owned()
        })
        .expect("spawn stderr reader thread")
}

fn join_stderr_reader(handle: Option<JoinHandle<String>>) -> String {
    handle
        .and_then(|h| h.join().ok())
        .unwrap_or_default()
}

fn validate_dimensions(
    width: u32,
    height: u32,
    format: PixelFormat,
    len: usize,
) -> Result<(), ReplayError> {
    if width == 0 || height == 0 {
        return Err(ReplayError::InvalidDimensions { width, height });
    }
    if width > 32_768 || height > 32_768 || len > MAX_FRAME_BYTES {
        return Err(ReplayError::FrameTooLarge);
    }
    let bpp = if format.is_bgr24() { 3 } else { 4 };
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(bpp))
        .ok_or(ReplayError::FrameTooLarge)?;
    if len != expected {
        return Err(ReplayError::InvalidPixelLength);
    }
    Ok(())
}

fn system_time_to_nanos(ts: SystemTime) -> Result<u64, ReplayError> {
    let dur = ts
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ReplayError::InvalidTimestamp)?;
    u64::try_from(dur.as_nanos()).map_err(|_| ReplayError::InvalidTimestamp)
}

fn cleanup_temp_files(video: &Path, sidecar: &Path) {
    let _ = fs::remove_file(video);
    let _ = fs::remove_file(sidecar);
}

fn replace_file(from: &Path, to: &Path) -> Result<(), ReplayError> {
    if let Err(error) = fs::rename(from, to) {
        if !to.exists() {
            return Err(error.into());
        }
        fs::remove_file(to)?;
        fs::rename(from, to)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!("bgi-av1-{tag}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn resolves_record_and_rejects_legacy_bgi() {
        let default_path = resolve_record_path(Path::new("")).unwrap();
        assert!(default_path.starts_with("log/replay"));
        assert_eq!(default_path.extension().and_then(|e| e.to_str()), Some("mp4"));

        let dir_like = resolve_record_path(Path::new("D:/tmp/rec_dir")).unwrap();
        assert_eq!(dir_like.parent(), Some(Path::new("D:/tmp/rec_dir")));
        assert_eq!(dir_like.extension().and_then(|e| e.to_str()), Some("mp4"));

        let explicit = resolve_record_path(Path::new("D:/tmp/demo.mp4")).unwrap();
        assert_eq!(explicit, Path::new("D:/tmp/demo.mp4"));

        assert!(matches!(
            resolve_record_path(Path::new("D:/tmp/old.bgi")),
            Err(ReplayError::UnsupportedFormat(_))
        ));
        assert!(matches!(
            resolve_replay_path(Path::new("D:/tmp/old.bgi")),
            Err(ReplayError::UnsupportedFormat(_))
        ));
    }

    #[test]
    fn parses_ffmpeg_stream_dimensions() {
        let sample = "  Stream #0:0[0x1](und): Video: av1 (libsvtav1) (Main) (av01 / 0x31307661), yuv420p(tv), 1920x1080 [SAR 1:1 DAR 16:9], 320 kb/s, 30 fps, 30 tbr, 15360 tbn (default)\n";
        assert_eq!(parse_ffmpeg_video_info(sample), Some((1920, 1080, 30)));
        let odd_fps = "  Stream #0:0: Video: av1, yuv420p, 1280x720, 59.94 fps, 60 tbr\n";
        assert_eq!(parse_ffmpeg_video_info(odd_fps), Some((1280, 720, 60)));
        assert_eq!(parse_ffmpeg_video_info("Audio: aac, 48000 Hz"), None);
    }

    #[test]
    fn records_and_replays_av1_mp4_with_sidecar() {
        if ensure_ffmpeg_svtav1().is_err() {
            return;
        }
        let dir = unique_temp_dir("roundtrip");
        let mp4 = dir.join("clip.mp4");
        let opts = RecorderOptions {
            fps: 30,
            crf: 35,
            preset: 12,
        };
        let mut recorder = FrameRecorder::create_with_options(&mp4, opts).unwrap();
        // 使用奇数尺寸验证 crop 取偶，并使用非连续 seq 验证不报跳帧错误
        let (w, h) = (321u32, 241u32);
        let seqs = [0u64, 5, 12, 20];
        let base_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        for (i, &seq) in seqs.iter().enumerate() {
            let mut pixels = vec![0u8; (w as usize) * (h as usize) * 3];
            let shade = (i * 50) as u8;
            for chunk in pixels.chunks_exact_mut(3) {
                chunk[0] = shade;
                chunk[1] = 255 - shade;
                chunk[2] = 128;
            }
            let queued = recorder
                .record_pixels(
                    seq,
                    base_time + Duration::from_millis(i as u64 * 33),
                    (i as i64 + 1) * 330_000,
                    w,
                    h,
                    PixelFormat::Bgr24,
                    &pixels,
                )
                .unwrap();
            assert!(queued);
        }
        let summary = recorder.finish().unwrap();
        assert_eq!(summary.frames, seqs.len() as u64);
        assert_eq!(summary.dropped_frames, 0);
        assert!(summary.path.is_file());
        assert!(summary.sidecar_path.is_file());

        // 通过目录打开，自动选择最新 mp4 并读取 sidecar
        let mut replay = FrameReplay::open(&dir).unwrap();
        assert_eq!(replay.dimensions(), (320, 240));
        assert_eq!(replay.fps(), 30);
        let mut replayed_seqs = Vec::new();
        let mut replayed_ts = Vec::new();
        while let Some(frame) = replay.next_frame().unwrap() {
            assert_eq!(frame.width, 320);
            assert_eq!(frame.height, 240);
            assert_eq!(frame.format, PixelFormat::Bgr24);
            replayed_seqs.push(frame.seq);
            replayed_ts.push(frame.frame_ts);
        }
        assert_eq!(replayed_seqs, seqs);
        assert_eq!(replayed_ts, vec![330_000, 660_000, 990_000, 1_320_000]);

        // 删除 sidecar 后仍可直接从 mp4 回放
        fs::remove_file(&summary.sidecar_path).unwrap();
        let mut replay_no_sidecar = FrameReplay::open(&mp4).unwrap();
        assert_eq!(replay_no_sidecar.dimensions(), (320, 240));
        let mut count = 0;
        while replay_no_sidecar.next_frame().unwrap().is_some() {
            count += 1;
        }
        assert_eq!(count, seqs.len());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn aligns_20fps_capture_to_30fps_realtime_duration() {
        if ensure_ffmpeg_svtav1().is_err() {
            return;
        }
        let dir = unique_temp_dir("realtime");
        let mp4 = dir.join("clip_20fps.mp4");
        let opts = RecorderOptions {
            fps: 30,
            crf: 35,
            preset: 12,
        };
        let mut recorder = FrameRecorder::create_with_options(&mp4, opts).unwrap();
        let (w, h) = (320u32, 240u32);
        let base_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        // 模拟 20fps（50ms 间隔）输入：0, 50, 100, 150, 200ms -> 30fps 下应补齐为 7 帧（0..=6）
        for i in 0..5u64 {
            let pixels = vec![(i * 40) as u8; (w as usize) * (h as usize) * 3];
            recorder
                .record_pixels(
                    i,
                    base_time + Duration::from_millis(i * 50),
                    (i as i64) * 500_000,
                    w,
                    h,
                    PixelFormat::Bgr24,
                    &pixels,
                )
                .unwrap();
        }
        let summary = recorder.finish().unwrap();
        assert_eq!(summary.frames, 7);
        let _ = fs::remove_dir_all(&dir);
    }
}
