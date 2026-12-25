//! 单一所有权抓图服务（Single-Owner Capture Service）。
//!
//! 设计目标：
//! 1. 由唯一的后台 OS 线程 `bgi-capture-owner` 独占 `CapturerBackend`（WGC / BitBlt / DwmShared），
//!    彻底消除跨线程 `Mutex<ActiveCapturer>`、`try_lock()` 丢帧与多方掏空 WGC `mailbox`。
//! 2. 所有帧均携带真实抵达时间（WGC `FrameArrived` 时间戳）与 `frame_ts`（`SystemRelativeTime`）
//!    以及严格单调的 `seq`。
//! 3. 对「先做键鼠操作 → 再看图判断结果」提供统一的因果新鲜度屏障（[`ActionSettle`] +
//!    [`CaptureService::wait_for_view_after_action`]），禁止散落魔法延时或只看 `seq`。

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use bgi_capture::{
    CaptureError, CapturedFrame, CapturerBackend, FrameBufferPool, FrameView, LatestFrameHub,
    RoiRect, WgcReadbackMode,
};
use bgi_control::{CaptureMode, LogLevel};

/// 消费者持有的抓图需求声明。
/// 任意任务 / Host 持有 [`CaptureLease`] 期间，`CaptureService` 自动汇总并集需求
/// （最低间隔、是否需要 Hub 推帧、是否需要全屏），对象 `Drop` 时自动注销。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LeaseDemand {
    pub full_frame: bool,
    pub publish_to_hub: bool,
    pub min_interval_ms: u32,
}

impl LeaseDemand {
    pub(crate) fn pathing_task() -> Self {
        // 真·按需模式：PathingHost 直接经 CaptureService 非破坏性 peek 最新 GPU 帧，
        // 不再要求主循环 60Hz 空推小地图/运动状态到 Hub。
        Self {
            full_frame: false,
            publish_to_hub: false,
            min_interval_ms: 50,
        }
    }

    pub(crate) fn script_task() -> Self {
        // JS 脚本显式抓图（captureGameRegion / OCR / 换队）走 WGC 非破坏性 peek 按需读全屏；
        // 默认不强占 60Hz 全屏回读，跑图时由 `run_pathing` 的 `pathing_task()` 租约自动拉升。
        Self {
            full_frame: false,
            publish_to_hub: false,
            min_interval_ms: 50,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct LeaseSummary {
    pub active_count: usize,
    pub full_frame: bool,
    pub publish_to_hub: bool,
    pub min_interval_ms: Option<u32>,
}

#[derive(Default)]
struct LeaseRegistry {
    next_id: AtomicU64,
    active: Mutex<BTreeMap<u64, LeaseDemand>>,
}

impl LeaseRegistry {
    fn acquire(self: &Arc<Self>, demand: LeaseDemand) -> CaptureLease {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        self.active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id, demand);
        CaptureLease {
            id,
            registry: Arc::clone(self),
        }
    }

    fn summary(&self) -> LeaseSummary {
        let guard = self.active.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = LeaseSummary {
            active_count: guard.len(),
            ..Default::default()
        };
        for d in guard.values() {
            out.full_frame |= d.full_frame;
            out.publish_to_hub |= d.publish_to_hub;
            out.min_interval_ms = Some(match out.min_interval_ms {
                Some(cur) => cur.min(d.min_interval_ms),
                None => d.min_interval_ms,
            });
        }
        out
    }
}

/// RAII 抓图需求租约：存活期间声明需求生效，`Drop` 时自动注销。
pub(crate) struct CaptureLease {
    id: u64,
    registry: Arc<LeaseRegistry>,
}

impl Drop for CaptureLease {
    fn drop(&mut self) {
        self.registry
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

impl std::fmt::Debug for CaptureLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureLease").field("id", &self.id).finish()
    }
}

/// 动作完成后等待画面真正生效的统一基准延时（集中管理，避免各任务散落魔法数字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ActionSettle {
    /// 相机视角 / 小地图箭头响应（约 1~3 帧 @ 60fps）。
    CameraTurn,
}

impl ActionSettle {
    pub(crate) fn duration(self) -> Duration {
        match self {
            Self::CameraTurn => Duration::from_millis(45),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CaptureTarget {
    pub hwnd: isize,
    pub mode: CaptureMode,
    pub interval_ms: u32,
    pub readback_mode: WgcReadbackMode,
}

impl CaptureTarget {
    pub(crate) fn task(hwnd: isize, mode: CaptureMode) -> Self {
        Self {
            hwnd,
            mode,
            interval_ms: 16,
            readback_mode: WgcReadbackMode::Auto,
        }
    }
}

type LogCallback = Arc<dyn Fn(LogLevel, String) + Send + Sync>;

enum CaptureCmd {
    Close {
        reply: mpsc::SyncSender<Option<String>>,
    },
    #[cfg(test)]
    IsOpen {
        reply: mpsc::SyncSender<bool>,
    },
    SyncConfig {
        target: Option<CaptureTarget>,
        reply: mpsc::SyncSender<Option<String>>,
    },
    SubscribeFrameArrived {
        reply: mpsc::SyncSender<Option<tokio::sync::watch::Receiver<u64>>>,
    },
    CaptureFull {
        target: CaptureTarget,
        pool: Arc<FrameBufferPool>,
        bypass_throttle: bool,
        reply: mpsc::SyncSender<Result<Option<CapturedFrame>, String>>,
    },
    CaptureRoi {
        target: CaptureTarget,
        pool: Arc<FrameBufferPool>,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
        reply: mpsc::SyncSender<Result<Option<CapturedFrame>, String>>,
    },
    CaptureRois {
        target: CaptureTarget,
        pool: Arc<FrameBufferPool>,
        rois: Vec<RoiRect>,
        reply: mpsc::SyncSender<Result<Option<FrameView>, String>>,
    },
    CaptureRoisAfter {
        target: CaptureTarget,
        pool: Arc<FrameBufferPool>,
        action_at: Instant,
        settle: Duration,
        timeout: Duration,
        rois: Vec<RoiRect>,
        reply: mpsc::SyncSender<Result<Option<FrameView>, String>>,
    },
    CaptureStreamView {
        target: CaptureTarget,
        pool: Arc<FrameBufferPool>,
        bypass_throttle: bool,
        rois: Option<Vec<RoiRect>>,
        publish_to_hub: bool,
        reply: mpsc::SyncSender<Result<Option<(u64, Arc<FrameView>, bool)>, String>>,
    },
    Shutdown,
}

struct CaptureServiceInner {
    tx: Sender<CaptureCmd>,
    hub: Arc<LatestFrameHub>,
    pool: Arc<FrameBufferPool>,
    leases: Arc<LeaseRegistry>,
    shutdown_requested: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for CaptureServiceInner {
    fn drop(&mut self) {
        self.shutdown_requested.store(true, Ordering::Release);
        let _ = self.tx.send(CaptureCmd::Shutdown);
        if let Ok(mut guard) = self.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }
}

/// 线程安全、可廉价 `Clone` 的单一所有权抓图服务句柄。
#[derive(Clone)]
pub(crate) struct CaptureService {
    inner: Arc<CaptureServiceInner>,
}

impl CaptureService {
    #[cfg(test)]
    pub(crate) fn new(pool: Arc<FrameBufferPool>, hub: Arc<LatestFrameHub>) -> Self {
        Self::with_logger(pool, hub, None)
    }

    pub(crate) fn with_logger(
        pool: Arc<FrameBufferPool>,
        hub: Arc<LatestFrameHub>,
        logger: Option<LogCallback>,
    ) -> Self {
        let (tx, rx) = mpsc::channel::<CaptureCmd>();
        let hub_thread = Arc::clone(&hub);
        let shutdown_requested = Arc::new(AtomicBool::new(false));
        let shutdown_thread = Arc::clone(&shutdown_requested);
        let handle = thread::Builder::new()
            .name("bgi-capture-owner".to_string())
            .spawn(move || run_owner_loop(rx, hub_thread, logger, shutdown_thread))
            .expect("spawn bgi-capture-owner failed");
        Self {
            inner: Arc::new(CaptureServiceInner {
                tx,
                hub,
                pool,
                leases: Arc::new(LeaseRegistry::default()),
                shutdown_requested,
                thread: Mutex::new(Some(handle)),
            }),
        }
    }

    pub(crate) fn acquire_lease(&self, demand: LeaseDemand) -> CaptureLease {
        self.inner.leases.acquire(demand)
    }

    pub(crate) fn lease_summary(&self) -> LeaseSummary {
        self.inner.leases.summary()
    }

    #[cfg(test)]
    pub(crate) fn is_open(&self) -> bool {
        let (reply, rx) = mpsc::sync_channel(1);
        if self.inner.tx.send(CaptureCmd::IsOpen { reply }).is_err() {
            return false;
        }
        rx.recv().unwrap_or(false)
    }

    pub(crate) fn close(&self) -> Option<String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner.tx.send(CaptureCmd::Close { reply }).ok()?;
        rx.recv().ok().flatten()
    }

    pub(crate) fn shutdown(&self) {
        self.inner.shutdown_requested.store(true, Ordering::Release);
        let _ = self.inner.tx.send(CaptureCmd::Shutdown);
        if let Ok(mut guard) = self.inner.thread.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
    }

    pub(crate) fn sync_config(&self, mut target: Option<CaptureTarget>) -> Option<String> {
        if let Some(t) = target.as_mut() {
            clamp_interval_with_leases(t, &self.inner.leases);
        }
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::SyncConfig { target, reply })
            .ok()?;
        rx.recv().ok().flatten()
    }

    pub(crate) fn subscribe_wgc_frame_arrived(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::SubscribeFrameArrived { reply })
            .ok()?;
        rx.recv().ok().flatten()
    }

    pub(crate) fn capture_full_default_pool(
        &self,
        target: CaptureTarget,
        bypass_throttle: bool,
    ) -> Result<Option<CapturedFrame>, String> {
        self.capture_full(target, &self.inner.pool, bypass_throttle)
    }

    pub(crate) fn capture_full(
        &self,
        mut target: CaptureTarget,
        pool: &Arc<FrameBufferPool>,
        bypass_throttle: bool,
    ) -> Result<Option<CapturedFrame>, String> {
        clamp_interval_with_leases(&mut target, &self.inner.leases);
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::CaptureFull {
                target,
                pool: Arc::clone(pool),
                bypass_throttle,
                reply,
            })
            .map_err(|_| "抓图服务已关闭".to_string())?;
        rx.recv().map_err(|_| "抓图服务无响应".to_string())?
    }

    pub(crate) fn capture_roi(
        &self,
        target: CaptureTarget,
        pool: &Arc<FrameBufferPool>,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<Option<CapturedFrame>, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::CaptureRoi {
                target,
                pool: Arc::clone(pool),
                x,
                y,
                width,
                height,
                reply,
            })
            .map_err(|_| "抓图服务已关闭".to_string())?;
        rx.recv().map_err(|_| "抓图服务无响应".to_string())?
    }

    pub(crate) fn capture_rois(
        &self,
        target: CaptureTarget,
        pool: &Arc<FrameBufferPool>,
        rois: &[RoiRect],
    ) -> Result<Option<FrameView>, String> {
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::CaptureRois {
                target,
                pool: Arc::clone(pool),
                rois: rois.to_vec(),
                reply,
            })
            .map_err(|_| "抓图服务已关闭".to_string())?;
        rx.recv().map_err(|_| "抓图服务无响应".to_string())?
    }

    pub(crate) fn capture_stream_view(
        &self,
        mut target: CaptureTarget,
        pool: &Arc<FrameBufferPool>,
        bypass_throttle: bool,
        rois: Option<&[RoiRect]>,
        publish_to_hub: bool,
    ) -> Result<Option<(u64, Arc<FrameView>, bool)>, String> {
        clamp_interval_with_leases(&mut target, &self.inner.leases);
        let (reply, rx) = mpsc::sync_channel(1);
        self.inner
            .tx
            .send(CaptureCmd::CaptureStreamView {
                target,
                pool: Arc::clone(pool),
                bypass_throttle,
                rois: rois.map(|r| r.to_vec()),
                publish_to_hub,
                reply,
            })
            .map_err(|_| "抓图服务已关闭".to_string())?;
        rx.recv().map_err(|_| "抓图服务无响应".to_string())?
    }

    /// 动作-观察因果屏障（兼容 WGC 事件流与 BitBlt 同步拉取）：
    /// - BitBlt：无 `FrameArrived`，直接补齐剩余 `settle` 后同步拉取 `required_rois`。
    /// - WGC：优先等待 `LatestFrameHub` 发布真实抵达时间 `>= action_at + settle`
    ///   且覆盖所有 `required_rois` 的新帧；若因画面静止超时且会话健康，
    ///   补齐剩余 `settle` 后回退到非破坏性 `peek` 当前槽位最新帧按需回读，绝不因静止报错。
    pub(crate) fn wait_for_view_after_action(
        &self,
        target: CaptureTarget,
        min_seq_exclusive: u64,
        action_at: Option<Instant>,
        settle: ActionSettle,
        hub_wait_timeout: Duration,
        required_rois: &[RoiRect],
    ) -> Result<Option<Arc<FrameView>>, String> {
        let settle_dur = settle.duration();
        let use_hub = self.inner.leases.summary().publish_to_hub || self.inner.hub.has_subscribers();
        if target.mode != CaptureMode::BitBlt && use_hub {
            let deadline = Instant::now() + hub_wait_timeout;
            let mut cursor_seq = min_seq_exclusive;

            while Instant::now() < deadline {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let maybe_view = match action_at {
                    Some(t) => self
                        .inner
                        .hub
                        .wait_after_action(cursor_seq, t, settle_dur, remaining),
                    None => self.inner.hub.wait_next_after(cursor_seq, remaining),
                };
                let Some(view) = maybe_view else {
                    break;
                };
                cursor_seq = view.seq;
                if required_rois.iter().all(|r| view.covers(*r)) {
                    return Ok(Some(view));
                }
            }
        } else if target.mode != CaptureMode::BitBlt
            && let Some(t) = action_at
            && !required_rois.is_empty()
        {
            // 真·按需路径：直接在 WGC 零 D3D mailbox Condvar 上等到动作生效后的新帧，
            // 再非破坏性 peek 只回读所需 ROI；画面静止超时自动回退读取当前槽位最新帧。
            let (reply, rx) = mpsc::sync_channel(1);
            self.inner
                .tx
                .send(CaptureCmd::CaptureRoisAfter {
                    target,
                    pool: Arc::clone(&self.inner.pool),
                    action_at: t,
                    settle: settle_dur,
                    timeout: hub_wait_timeout.max(settle_dur),
                    rois: required_rois.to_vec(),
                    reply,
                })
                .map_err(|_| "抓图服务已关闭".to_string())?;
            let view = rx.recv().map_err(|_| "抓图服务无响应".to_string())??;
            return Ok(view.map(Arc::new));
        }

        // BitBlt 同步拉取或 WGC 静止超时回退：补齐剩余 settle 后非破坏性读取当前最新帧。
        if let Some(t) = action_at {
            let elapsed = t.elapsed();
            if elapsed < settle_dur {
                thread::sleep(settle_dur - elapsed);
            }
        }
        let view = if required_rois.is_empty() {
            self.capture_full(target, &self.inner.pool, true)?
                .map(|f| {
                    FrameView::from_full_frame_at(
                        0,
                        f.frame_ts,
                        f.captured_at,
                        f.width,
                        f.height,
                        f.format,
                        f.data,
                    )
                })
        } else {
            self.capture_rois(target, &self.inner.pool, required_rois)?
        };
        Ok(view.map(Arc::new))
    }
}

fn clamp_interval_with_leases(target: &mut CaptureTarget, leases: &LeaseRegistry) {
    if let Some(min_ms) = leases.summary().min_interval_ms {
        target.interval_ms = target.interval_ms.min(min_ms);
    }
}

fn close_active(
    active: &mut Option<(isize, CaptureMode, CapturerBackend)>,
    logger: Option<&LogCallback>,
) -> Option<String> {
    let (_, _, backend) = active.take()?;
    let diag = backend.diagnostics();
    if let (Some(log), Some(d)) = (logger, diag.as_ref()) {
        log(LogLevel::Info, format!("会话关闭: {d}"));
    }
    diag
}

fn ensure_open<'a>(
    active: &'a mut Option<(isize, CaptureMode, CapturerBackend)>,
    target: CaptureTarget,
    logger: Option<&LogCallback>,
) -> Result<&'a mut CapturerBackend, String> {
    let need_reopen = match active {
        Some((h, m, _)) => *h != target.hwnd || *m != target.mode,
        None => true,
    };
    if need_reopen {
        let _ = close_active(active, logger);
        let backend = CapturerBackend::open(target.hwnd, target.mode, target.interval_ms)
            .map_err(|e| format!("打开抓图会话失败: {e}"))?;
        backend.set_wgc_readback_mode(target.readback_mode);
        if let (Some(log), Some(diag)) = (logger, backend.diagnostics()) {
            log(LogLevel::Info, format!("会话启动: {diag}"));
        }
        *active = Some((target.hwnd, target.mode, backend));
    } else if let Some((_, _, backend)) = active.as_mut() {
        backend.set_min_update_interval_ms(target.interval_ms);
        backend.set_wgc_readback_mode(target.readback_mode);
    }
    Ok(&mut active.as_mut().unwrap().2)
}

const WAIT_SLICE: Duration = Duration::from_millis(25);

fn wait_arrival_interruptible<E: ToString>(
    timeout: Duration,
    shutdown_requested: &AtomicBool,
    mut wait_once: impl FnMut(Duration) -> Result<bool, E>,
) -> Result<bool, String> {
    let deadline = Instant::now() + timeout;
    loop {
        if shutdown_requested.load(Ordering::Acquire) {
            return Err("抓图服务已关闭".to_string());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        let slice = remaining.min(WAIT_SLICE);
        match wait_once(slice) {
            Ok(true) => return Ok(true),
            Ok(false) => {
                if Instant::now() >= deadline {
                    return Ok(false);
                }
            }
            Err(e) => return Err(e.to_string()),
        }
    }
}

fn run_owner_loop(
    rx: mpsc::Receiver<CaptureCmd>,
    hub: Arc<LatestFrameHub>,
    logger: Option<LogCallback>,
    shutdown_requested: Arc<AtomicBool>,
) {
    let mut active: Option<(isize, CaptureMode, CapturerBackend)> = None;
    let mut stream_seq: u64 = 0;

    while let Ok(cmd) = rx.recv() {
        match cmd {
            CaptureCmd::Shutdown => {
                let _ = close_active(&mut active, logger.as_ref());
                break;
            }
            CaptureCmd::Close { reply } => {
                let diag = close_active(&mut active, logger.as_ref());
                let _ = reply.send(diag);
            }
            #[cfg(test)]
            CaptureCmd::IsOpen { reply } => {
                let _ = reply.send(active.is_some());
            }
            CaptureCmd::SyncConfig { target, reply } => {
                let diag = match target {
                    None => close_active(&mut active, logger.as_ref()),
                    Some(t) => {
                        let reopen = active
                            .as_ref()
                            .is_some_and(|(h, m, b)| {
                                *h != t.hwnd
                                    || *m != t.mode
                                    || b.needs_reopen_for_interval(t.interval_ms)
                            });
                        if reopen {
                            close_active(&mut active, logger.as_ref())
                        } else {
                            if let Some((_, _, b)) = active.as_ref() {
                                b.set_min_update_interval_ms(t.interval_ms);
                                b.set_wgc_readback_mode(t.readback_mode);
                            }
                            None
                        }
                    }
                };
                let _ = reply.send(diag);
            }
            CaptureCmd::SubscribeFrameArrived { reply } => {
                let sub = active
                    .as_ref()
                    .and_then(|(_, _, b)| b.subscribe_frame_arrived());
                let _ = reply.send(sub);
            }
            CaptureCmd::CaptureFull {
                target,
                pool,
                bypass_throttle,
                reply,
            } => {
                let res = match ensure_open(&mut active, target, logger.as_ref()) {
                    Ok(backend) => match backend.capture_ex(&pool, bypass_throttle) {
                        Ok(frame) => Ok(Some(frame)),
                        Err(CaptureError::FrameNotReady) => Ok(None),
                        Err(e) => {
                            let _ = close_active(&mut active, logger.as_ref());
                            Err(e.to_string())
                        }
                    },
                    Err(e) => Err(e),
                };
                let _ = reply.send(res);
            }
            CaptureCmd::CaptureRoi {
                target,
                pool,
                x,
                y,
                width,
                height,
                reply,
            } => {
                let res = match ensure_open(&mut active, target, logger.as_ref()) {
                    Ok(backend) => match backend.capture_roi(&pool, x, y, width, height) {
                        Ok(frame) => Ok(Some(frame)),
                        Err(CaptureError::FrameNotReady) => Ok(None),
                        Err(e) => {
                            let _ = close_active(&mut active, logger.as_ref());
                            Err(e.to_string())
                        }
                    },
                    Err(e) => Err(e),
                };
                let _ = reply.send(res);
            }
            CaptureCmd::CaptureRois {
                target,
                pool,
                rois,
                reply,
            } => {
                let res = match ensure_open(&mut active, target, logger.as_ref()) {
                    Ok(backend) => match backend.capture_rois(&pool, &rois) {
                        Ok(mut view) => {
                            stream_seq = stream_seq.saturating_add(1);
                            view.seq = stream_seq;
                            Ok(Some(view))
                        }
                        Err(CaptureError::FrameNotReady) => Ok(None),
                        Err(e) => {
                            let _ = close_active(&mut active, logger.as_ref());
                            Err(e.to_string())
                        }
                    },
                    Err(e) => Err(e),
                };
                let _ = reply.send(res);
            }
            CaptureCmd::CaptureRoisAfter {
                target,
                pool,
                action_at,
                settle,
                timeout,
                rois,
                reply,
            } => {
                let res = match ensure_open(&mut active, target, logger.as_ref()) {
                    Ok(backend) => {
                        match wait_arrival_interruptible(timeout, &shutdown_requested, |slice| {
                            backend.wait_arrival_after(action_at, settle, slice)
                        }) {
                            Err(msg) => {
                                let _ = close_active(&mut active, logger.as_ref());
                                Err(msg)
                            }
                            Ok(_) => match backend.capture_rois(&pool, &rois) {
                                Ok(mut view) => {
                                    stream_seq = stream_seq.saturating_add(1);
                                    view.seq = stream_seq;
                                    Ok(Some(view))
                                }
                                Err(CaptureError::FrameNotReady) => Ok(None),
                                Err(e) => {
                                    let _ = close_active(&mut active, logger.as_ref());
                                    Err(e.to_string())
                                }
                            },
                        }
                    }
                    Err(e) => Err(e),
                };
                let _ = reply.send(res);
            }
            CaptureCmd::CaptureStreamView {
                target,
                pool,
                bypass_throttle,
                rois,
                publish_to_hub,
                reply,
            } => {
                let res = match ensure_open(&mut active, target, logger.as_ref()) {
                    Ok(backend) => {
                        if let Some(list) = rois.filter(|r| !r.is_empty()) {
                            match backend.capture_rois(&pool, &list) {
                                Ok(mut view) => {
                                    stream_seq = stream_seq.saturating_add(1);
                                    view.seq = stream_seq;
                                    let arc = Arc::new(view);
                                    if publish_to_hub {
                                        hub.publish_arc_view(Arc::clone(&arc));
                                    }
                                    Ok(Some((stream_seq, arc, false)))
                                }
                                Err(CaptureError::FrameNotReady) => Ok(None),
                                Err(e) => {
                                    let _ = close_active(&mut active, logger.as_ref());
                                    Err(e.to_string())
                                }
                            }
                        } else {
                            let candidate_seq = stream_seq.saturating_add(1);
                            match backend.capture_stream_view(&pool, bypass_throttle, candidate_seq)
                            {
                                Ok((view, reused)) => {
                                    if !reused {
                                        stream_seq = candidate_seq;
                                    }
                                    let seq = view.seq;
                                    if publish_to_hub && !reused {
                                        hub.publish_arc_view(Arc::clone(&view));
                                    }
                                    Ok(Some((seq, view, reused)))
                                }
                                Err(CaptureError::FrameNotReady) => Ok(None),
                                Err(e) => {
                                    let _ = close_active(&mut active, logger.as_ref());
                                    Err(e.to_string())
                                }
                            }
                        }
                    }
                    Err(e) => Err(e),
                };
                let _ = reply.send(res);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_lease_merges_demands_and_drops_cleanly() {
        let registry = Arc::new(LeaseRegistry::default());
        assert_eq!(registry.summary().active_count, 0);
        assert_eq!(registry.summary().min_interval_ms, None);

        let pathing = registry.acquire(LeaseDemand::pathing_task());
        let s1 = registry.summary();
        assert_eq!(s1.active_count, 1);
        assert!(!s1.full_frame);
        assert!(!s1.publish_to_hub);
        assert_eq!(s1.min_interval_ms, Some(50));

        let script = registry.acquire(LeaseDemand::script_task());
        let s2 = registry.summary();
        assert_eq!(s2.active_count, 2);
        assert!(!s2.full_frame);
        assert!(!s2.publish_to_hub);
        assert_eq!(s2.min_interval_ms, Some(50));

        drop(pathing);
        let s3 = registry.summary();
        assert_eq!(s3.active_count, 1);
        assert!(!s3.full_frame);
        assert!(!s3.publish_to_hub);
        assert_eq!(s3.min_interval_ms, Some(50));

        drop(script);
        let fast = registry.acquire(LeaseDemand {
            full_frame: true,
            publish_to_hub: true,
            min_interval_ms: 16,
        });
        let s4 = registry.summary();
        assert_eq!(s4.active_count, 1);
        assert!(s4.full_frame);
        assert!(s4.publish_to_hub);
        assert_eq!(s4.min_interval_ms, Some(16));
        drop(fast);
        assert_eq!(registry.summary().active_count, 0);
        assert_eq!(registry.summary().min_interval_ms, None);
    }

    #[test]
    fn wait_arrival_interruptible_aborts_promptly_on_shutdown() {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let t = thread::spawn(move || {
            thread::sleep(Duration::from_millis(40));
            stop_bg.store(true, Ordering::Release);
        });
        let start = Instant::now();
        let res = wait_arrival_interruptible(Duration::from_secs(2), &stop, |slice| {
            thread::sleep(slice);
            Ok::<bool, &str>(false)
        });
        let elapsed = start.elapsed();
        t.join().unwrap();
        assert!(res.is_err());
        assert!(
            elapsed < Duration::from_millis(500),
            "expected prompt abort on shutdown, took {elapsed:?}"
        );
    }
}
