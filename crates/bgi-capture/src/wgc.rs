use std::collections::VecDeque;
use std::mem::size_of;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, HWND, LPARAM, POINT, RECT, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11CreateDevice,
    ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter1, IDXGIDevice};
use windows::Win32::Graphics::Gdi::MapWindowPoints;
use windows::Win32::System::Com::CoIncrementMTAUsage;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetClientRect, GetMessageW, GetWindowRect, IsIconic, IsWindow, MSG,
    PM_NOREMOVE, PeekMessageW, PostThreadMessageW, TranslateMessage, WM_APP,
};
use windows::core::{IInspectable, Interface};
use tokio::sync::watch;

use crate::{CaptureError, FrameView, PixelFormat, RoiRect};
use crate::gpu_bgr::{Bgr24Crop, GpuBgr24Packer, MAX_MULTI_ROI};
use crate::pool::{FrameBufferPool, PooledBuffer};

// 3 slots: 1 held in the non-destructive mailbox + 1 actively borrowed by owner readback + 1 free for DWM.
const CAPTURE_POOL_SIZE: i32 = 3;
const FRAME_WAIT_TIMEOUT: Duration = Duration::from_millis(200);
const CTRL_WAIT_TIMEOUT: Duration = Duration::from_millis(1000);
const WM_WGC_EXEC: u32 = WM_APP + 101;
const WM_WGC_SHUTDOWN: u32 = WM_APP + 102;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ClientAreaOffsets {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

struct HeldWgcFrame {
    frame: Direct3D11CaptureFrame,
    pool_gen: u64,
    arrived_at: Instant,
    arrival_seq: u64,
}

impl Drop for HeldWgcFrame {
    fn drop(&mut self) {
        let _ = self.frame.Close();
    }
}

// Safety: WinRT Direct3D11CaptureFrame from CreateFreeThreaded is MTA agile;
// texture access stays serialized on the CaptureService owner thread, and Drop only calls Close().
unsafe impl Send for HeldWgcFrame {}
unsafe impl Sync for HeldWgcFrame {}

struct MailboxSlot<T> {
    is_capturing: bool,
    pool_generation: u64,
    next_arrival_seq: u64,
    produced: Option<Arc<T>>,
}

impl<T> MailboxSlot<T> {
    fn new() -> Self {
        Self {
            is_capturing: true,
            pool_generation: 1,
            next_arrival_seq: 0,
            produced: None,
        }
    }

    fn peek(&self) -> Option<Arc<T>> {
        self.produced.as_ref().map(Arc::clone)
    }

    fn replace_with(&mut self, value: impl FnOnce(u64, u64) -> T) -> (Option<Arc<T>>, u64) {
        let pool_gen = self.pool_generation;
        self.next_arrival_seq = self.next_arrival_seq.wrapping_add(1);
        let seq = self.next_arrival_seq;
        let old = self.produced.replace(Arc::new(value(pool_gen, seq)));
        (old, seq)
    }
}

type WgcMailbox = MailboxSlot<HeldWgcFrame>;

// Safety: WinRT Direct3D11CaptureFrame from CreateFreeThreaded is MTA agile.
unsafe impl Send for WgcMailbox {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WgcReadbackMode {
    Auto,
    Sync,
    PingPong,
}

impl WgcReadbackMode {
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "sync" => Self::Sync,
            "pingpong" => Self::PingPong,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Sync => "sync",
            Self::PingPong => "pingpong",
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Sync => 1,
            Self::PingPong => 2,
        }
    }

    fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Sync,
            2 => Self::PingPong,
            _ => Self::Auto,
        }
    }

    pub fn use_pingpong(self, _soft_interval_ms: u32) -> bool {
        // Aligned Sync readback takes ~1.6ms at 1080p, whereas PingPong adds a full
        // frame (~16-19ms) of end-to-end latency. Default Auto to Sync for lowest latency.
        matches!(self, Self::PingPong)
    }
}

struct WgcTelemetry {
    interval_ms: AtomicU32,
    readback_mode: AtomicU8,
    arrivals: AtomicU64,
    copied_frames: AtomicU64,
    throttled_skips: AtomicU64,
    recreates: AtomicU64,
    min_interval_supported: AtomicBool,
    gpu_bgr_cs: AtomicBool,
    adapter_name: Mutex<String>,
}

impl WgcTelemetry {
    fn new(interval_ms: u32) -> Self {
        Self {
            interval_ms: AtomicU32::new(interval_ms),
            readback_mode: AtomicU8::new(WgcReadbackMode::Auto.to_u8()),
            arrivals: AtomicU64::new(0),
            copied_frames: AtomicU64::new(0),
            throttled_skips: AtomicU64::new(0),
            recreates: AtomicU64::new(0),
            min_interval_supported: AtomicBool::new(false),
            gpu_bgr_cs: AtomicBool::new(false),
            adapter_name: Mutex::new(String::from("Unknown")),
        }
    }
}

struct WgcShared {
    mailbox: Mutex<WgcMailbox>,
    cv: Condvar,
    arrived_tx: watch::Sender<u64>,
    telemetry: WgcTelemetry,
}

type WgcTaskFn = Box<dyn FnOnce(&mut WgcSessionOwner) + Send>;

struct WgcSessionOwner {
    hwnd: HWND,
    winrt_device: IDirect3DDevice,
    item: GraphicsCaptureItem,
    frame_pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    cap_size: SizeInt32,
    client_offsets: ClientAreaOffsets,
    closed_token: i64,
    frame_arrived_token: i64,
}

impl WgcSessionOwner {
    fn close(self) {
        let _ = self.item.RemoveClosed(self.closed_token);
        let _ = self.frame_pool.RemoveFrameArrived(self.frame_arrived_token);
        let _ = self.session.Close();
        let _ = self.frame_pool.Close();
    }
}

static WINRT_MTA_ANCHOR: OnceLock<usize> = OnceLock::new();

/// Keeps process-wide WinRT MTA alive so `windows-rs` static `FactoryCache` pointers never dangle.
fn ensure_winrt_mta_anchor() {
    let _ = WINRT_MTA_ANCHOR.get_or_init(|| {
        unsafe { CoIncrementMTAUsage() }
            .map(|c| c.0 as usize)
            .unwrap_or(0)
    });
}

struct RoInitGuard {
    should_uninit: bool,
}

impl RoInitGuard {
    fn init_mta() -> Result<Self, CaptureError> {
        ensure_winrt_mta_anchor();
        match unsafe { RoInitialize(RO_INIT_MULTITHREADED) } {
            Ok(()) => Ok(Self {
                should_uninit: true,
            }),
            Err(e) if e.code() == RPC_E_CHANGED_MODE => Ok(Self {
                should_uninit: false,
            }),
            Err(e) => Err(CaptureError::Api(format!("RoInitialize(MTA) 失败: {e}"))),
        }
    }
}

impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe { RoUninitialize() };
        }
    }
}

struct WgcInitPayload {
    thread_id: u32,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    cap_size: SizeInt32,
    client_offsets: ClientAreaOffsets,
}

unsafe impl Send for WgcInitPayload {}

/// Self-written WGC backend: FFmpeg lifecycle/thread-affinity + Sunshine 2-slot zero-D3D arrival + on-demand synchronous GPU BGR24 packing.
pub struct WgcCapturer {
    hwnd: HWND,
    d3d_device: ID3D11Device,
    d3d_context: ID3D11DeviceContext,
    shared: Arc<WgcShared>,
    wgc_thread_id: u32,
    task_queue: Arc<Mutex<VecDeque<WgcTaskFn>>>,
    shutting_down: Arc<AtomicBool>,
    thread_handle: Option<JoinHandle<()>>,
    cap_size: SizeInt32,
    client_offsets: ClientAreaOffsets,
    current_gen: u64,
    packer: GpuBgr24Packer,
    roi_packer: Option<GpuBgr24Packer>,
    cached_bgr: Vec<u8>,
    cached_view: Option<Arc<FrameView>>,
    cached_w: u32,
    cached_h: u32,
    last_ts: i64,
    last_arrived_at: Option<Instant>,
    last_full_arrival_seq: u64,
    last_capture_at: Option<Instant>,
    pending_slot: Option<(usize, bool, u32, u32, i64, Instant)>,
    next_slot: usize,
    last_roi_fallback_full: bool,
}

unsafe impl Send for WgcCapturer {}

impl WgcCapturer {
    pub fn new(hwnd: isize, min_update_interval_ms: u32) -> Result<Self, CaptureError> {
        let hwnd_win = HWND(hwnd as *mut _);
        if unsafe { !IsWindow(Some(hwnd_win)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(hwnd_win).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let (arrived_tx, _arrived_rx) = watch::channel(0u64);
        let shared = Arc::new(WgcShared {
            mailbox: Mutex::new(WgcMailbox::new()),
            cv: Condvar::new(),
            arrived_tx,
            telemetry: WgcTelemetry::new(min_update_interval_ms),
        });
        let task_queue: Arc<Mutex<VecDeque<WgcTaskFn>>> = Arc::new(Mutex::new(VecDeque::new()));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let (init_tx, init_rx) = mpsc::channel::<Result<WgcInitPayload, CaptureError>>();

        let shared_thread = shared.clone();
        let queue_thread = task_queue.clone();
        let shut_thread = shutting_down.clone();

        let thread_handle = thread::Builder::new()
            .name("bgi-wgc-ctrl".to_string())
            .spawn(move || {
                run_wgc_thread(
                    hwnd,
                    min_update_interval_ms,
                    shared_thread,
                    queue_thread,
                    shut_thread,
                    init_tx,
                );
            })
            .map_err(|e| CaptureError::Api(format!("启动 WGC 控制线程失败: {e}")))?;

        let init = match init_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(payload)) => payload,
            Ok(Err(e)) => {
                shutting_down.store(true, Ordering::Release);
                let _ = thread_handle.join();
                return Err(e);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                shutting_down.store(true, Ordering::Release);
                let _ = thread_handle.join();
                return Err(CaptureError::Api("WGC 初始化线程异常退出".into()));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                shutting_down.store(true, Ordering::Release);
                // Detach on a background reaper so we neither leak indefinitely once
                // `setup_wgc_session` returns nor deadlock the caller if the OS/D3D call hangs.
                if let Err(e) = thread::Builder::new()
                    .name("bgi-wgc-reap".to_string())
                    .spawn(move || {
                        let _ = thread_handle.join();
                    })
                {
                    tracing::warn!(
                        target: "bgi::capture",
                        error = %e,
                        "启动 bgi-wgc-reap 回收线程失败"
                    );
                }
                return Err(CaptureError::Api("WGC 初始化超时".into()));
            }
        };

        let packer = GpuBgr24Packer::new(&init.d3d_device);
        shared
            .telemetry
            .gpu_bgr_cs
            .store(packer.is_gpu_cs_active(), Ordering::Relaxed);

        Ok(Self {
            hwnd: hwnd_win,
            d3d_device: init.d3d_device,
            d3d_context: init.d3d_context,
            shared,
            wgc_thread_id: init.thread_id,
            task_queue,
            shutting_down,
            thread_handle: Some(thread_handle),
            cap_size: init.cap_size,
            client_offsets: init.client_offsets,
            current_gen: 1,
            packer,
            roi_packer: None,
            cached_bgr: Vec::new(),
            cached_view: None,
            cached_w: 0,
            cached_h: 0,
            last_ts: 0,
            last_arrived_at: None,
            last_full_arrival_seq: 0,
            last_capture_at: None,
            pending_slot: None,
            next_slot: 0,
            last_roi_fallback_full: false,
        })
    }

    pub fn set_min_update_interval_ms(&self, min_update_interval_ms: u32) {
        let prev = self
            .shared
            .telemetry
            .interval_ms
            .swap(min_update_interval_ms, Ordering::Relaxed);
        if prev != min_update_interval_ms
            && self
                .shared
                .telemetry
                .min_interval_supported
                .load(Ordering::Acquire)
        {
            let target_ms = effective_min_interval_ms(min_update_interval_ms);
            let _ = self.dispatch_on_wgc_thread(move |owner| {
                let _ = owner
                    .session
                    .SetMinUpdateInterval(Duration::from_millis(target_ms as u64).into());
            });
        }
    }

    pub fn set_readback_mode(&self, mode: WgcReadbackMode) {
        self.shared
            .telemetry
            .readback_mode
            .store(mode.to_u8(), Ordering::Relaxed);
    }

    pub fn subscribe_frame_arrived(&self) -> watch::Receiver<u64> {
        self.shared.arrived_tx.subscribe()
    }

    /// Blocks on the zero-D3D mailbox `Condvar` until a frame arrives with
    /// `arrived_at >= action_at + settle`, or `timeout` elapses (returns `Ok(false)` on still scene).
    pub fn wait_arrival_after(
        &self,
        action_at: Instant,
        settle: Duration,
        timeout: Duration,
    ) -> Result<bool, CaptureError> {
        let min_arrived_at = action_at + settle;
        let deadline = Instant::now() + timeout;
        let mut guard = self.shared.mailbox.lock().unwrap();
        while guard.is_capturing {
            if guard
                .produced
                .as_ref()
                .is_some_and(|h| h.arrived_at >= min_arrived_at)
            {
                return Ok(true);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(false);
            }
            let (g, _) = self
                .shared
                .cv
                .wait_timeout(guard, deadline.saturating_duration_since(now))
                .unwrap();
            guard = g;
        }
        Err(CaptureError::InvalidWindow)
    }

    pub fn needs_reopen_for_interval(&self, _interval_ms: u32) -> bool {
        // Never tear down and rebuild D3D11 + WGC on older Windows where
        // SetMinUpdateInterval is unsupported; rely on soft throttling instead.
        false
    }

    pub fn diagnostics_summary(&self) -> String {
        let adapter = self
            .shared
            .telemetry
            .adapter_name
            .lock()
            .map(|g| g.clone())
            .unwrap_or_else(|_| "Unknown".to_string());
        let bgr_mode = if self.shared.telemetry.gpu_bgr_cs.load(Ordering::Relaxed) {
            "GPU-CS-BGR24"
        } else {
            "CPU-BGR24"
        };
        let soft_ms = self.shared.telemetry.interval_ms.load(Ordering::Relaxed);
        let os_interval_desc = if self
            .shared
            .telemetry
            .min_interval_supported
            .load(Ordering::Acquire)
        {
            format!("{}ms", effective_min_interval_ms(soft_ms))
        } else {
            "SoftOnly".to_string()
        };
        let readback_mode = match WgcReadbackMode::from_u8(
            self.shared.telemetry.readback_mode.load(Ordering::Relaxed),
        ) {
            WgcReadbackMode::Auto => "Auto",
            WgcReadbackMode::Sync => "Sync",
            WgcReadbackMode::PingPong => "PingPong",
        };
        format!(
            "self-wgc(Pool={CAPTURE_POOL_SIZE}, {readback_mode}, {bgr_mode}), adapter={}, min_interval={} (soft={}ms), arrivals={}, copied={}, recreates={}, throttled_skips={}",
            adapter,
            os_interval_desc,
            soft_ms,
            self.shared.telemetry.arrivals.load(Ordering::Relaxed),
            self.shared.telemetry.copied_frames.load(Ordering::Relaxed),
            self.shared.telemetry.recreates.load(Ordering::Relaxed),
            self.shared
                .telemetry
                .throttled_skips
                .load(Ordering::Relaxed),
        )
    }

    /// Captures full frame in BGR24 via ping-pong double-buffered GPU readback
    /// (`D3D11_MAP_FLAG_DO_NOT_WAIT`), falling back to synchronous wait on cold-start.
    /// Returns `(width, height, buffer, reused)`.
    pub fn capture_bgr_ex(
        &mut self,
        pool: &FrameBufferPool,
        bypass_soft_throttle: bool,
    ) -> Result<(u32, u32, PooledBuffer, bool), CaptureError> {
        let (w, h, buf, reused, _, _) = self.capture_bgr_ex_meta(pool, bypass_soft_throttle)?;
        Ok((w, h, buf, reused))
    }

    /// Zero-double-copy full-frame capture: maps GPU staging directly into a `PooledBuffer`
    /// wrapped in `Arc<FrameView>` (1 CPU memcpy instead of `staging -> cached_bgr -> pool`).
    /// Reused/throttled calls return an `Arc::clone` of the cached view with zero memcpy.
    pub fn capture_bgr_view_meta(
        &mut self,
        pool: &FrameBufferPool,
        bypass_soft_throttle: bool,
        next_seq: u64,
    ) -> Result<(Arc<FrameView>, bool), CaptureError> {
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let now = Instant::now();
        let soft_interval = self.shared.telemetry.interval_ms.load(Ordering::Relaxed);
        let readback_mode = WgcReadbackMode::from_u8(
            self.shared.telemetry.readback_mode.load(Ordering::Relaxed),
        );
        let use_pingpong = readback_mode.use_pingpong(soft_interval);
        let mut completed_pending = false;
        if let Some((slot, used_cs, out_w, out_h, frame_ts, arrived_at)) = self.pending_slot {
            let exact_bytes = (out_w as usize) * (out_h as usize) * 3;
            let mut out = pool.checkout_empty(exact_bytes);
            match self.packer.try_map_staged_bgr24(
                &self.d3d_context,
                used_cs,
                slot,
                !use_pingpong,
                out_w,
                out_h,
                out.as_mut_vec(),
            ) {
                Ok(true) => {
                    let view = Arc::new(FrameView::from_full_frame_at(
                        next_seq,
                        frame_ts,
                        arrived_at,
                        out_w,
                        out_h,
                        PixelFormat::Bgr24,
                        out,
                    ));
                    self.cached_view = Some(Arc::clone(&view));
                    self.cached_w = out_w;
                    self.cached_h = out_h;
                    self.last_ts = frame_ts;
                    self.last_arrived_at = Some(arrived_at);
                    self.pending_slot = None;
                    self.shared
                        .telemetry
                        .copied_frames
                        .fetch_add(1, Ordering::Relaxed);
                    completed_pending = true;
                }
                Ok(false) => {}
                Err(e) => {
                    self.pending_slot = None;
                    return Err(e);
                }
            }
        }

        let stage_interval_ms = effective_stage_interval_ms(soft_interval);
        if self.pending_slot.is_none()
            && !completed_pending
            && !bypass_soft_throttle
            && let Some(ref view) = self.cached_view
            && should_throttle_capture(self.last_capture_at, true, stage_interval_ms, now)
        {
            self.shared
                .telemetry
                .throttled_skips
                .fetch_add(1, Ordering::Relaxed);
            return Ok((Arc::clone(view), true));
        }

        if self.pending_slot.is_none() {
            let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
            let need_wait = self.cached_view.is_none();
            if let Some(held) = self.peek_produced_frame(need_wait, deadline)? {
                let frame_gen = held.pool_gen;
                let arrived_at = held.arrived_at;
                let arrival_seq = held.arrival_seq;
                if frame_gen != self.current_gen {
                    drop(held);
                    if let Some(ref view) = self.cached_view {
                        return Ok((Arc::clone(view), !completed_pending));
                    }
                    return Err(CaptureError::FrameNotReady);
                }
                if arrival_seq == self.last_full_arrival_seq
                    && let Some(ref view) = self.cached_view
                {
                    drop(held);
                    return Ok((Arc::clone(view), !completed_pending));
                }
                let Ok(content_size) = held.frame.ContentSize() else {
                    drop(held);
                    if let Some(ref view) = self.cached_view {
                        return Ok((Arc::clone(view), !completed_pending));
                    }
                    return Err(CaptureError::FrameNotReady);
                };
                if content_size.Width <= 0 || content_size.Height <= 0 {
                    drop(held);
                    if let Some(ref view) = self.cached_view {
                        return Ok((Arc::clone(view), !completed_pending));
                    }
                    return Err(CaptureError::FrameNotReady);
                }
                if content_size.Width != self.cap_size.Width
                    || content_size.Height != self.cap_size.Height
                {
                    drop(held);
                    if unsafe { IsIconic(self.hwnd).as_bool() } {
                        return Err(CaptureError::WindowMinimized);
                    }
                    self.recreate_pool_for_size(content_size)?;
                    return Err(CaptureError::FrameNotReady);
                }

                let frame_ts = held.frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
                if frame_ts != 0
                    && frame_ts == self.last_ts
                    && let Some(ref view) = self.cached_view
                {
                    self.last_full_arrival_seq = arrival_seq;
                    drop(held);
                    return Ok((Arc::clone(view), !completed_pending));
                }

                let slot = self.next_slot & 1;
                let staged = match extract_frame_texture(&held.frame) {
                    Ok(src_tex) => {
                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                        unsafe { src_tex.GetDesc(&mut src_desc) };
                        if src_desc.Width == 0 || src_desc.Height == 0 {
                            Err(CaptureError::FrameNotReady)
                        } else {
                            let (left, top, out_w, out_h) = clamp_client_crop(
                                self.client_offsets,
                                src_desc.Width,
                                src_desc.Height,
                            );
                            self.packer
                                .stage_cropped_bgr24_slot(
                                    &self.d3d_device,
                                    &self.d3d_context,
                                    &src_tex,
                                    src_desc.Format,
                                    Bgr24Crop {
                                        x: left,
                                        y: top,
                                        width: out_w,
                                        height: out_h,
                                    },
                                    slot,
                                )
                                .map(|used_cs| (used_cs, out_w, out_h))
                        }
                    }
                    Err(e) => Err(e),
                };
                drop(held);

                let (used_cs, out_w, out_h) = staged?;
                self.next_slot = (slot + 1) & 1;
                self.last_capture_at = Some(now);
                self.last_full_arrival_seq = arrival_seq;

                if self.cached_view.is_none() || !use_pingpong {
                    let exact_bytes = (out_w as usize) * (out_h as usize) * 3;
                    let mut out = pool.checkout_empty(exact_bytes);
                    self.packer.try_map_staged_bgr24(
                        &self.d3d_context,
                        used_cs,
                        slot,
                        true,
                        out_w,
                        out_h,
                        out.as_mut_vec(),
                    )?;
                    let view = Arc::new(FrameView::from_full_frame_at(
                        next_seq,
                        frame_ts,
                        arrived_at,
                        out_w,
                        out_h,
                        PixelFormat::Bgr24,
                        out,
                    ));
                    self.cached_view = Some(Arc::clone(&view));
                    self.cached_w = out_w;
                    self.cached_h = out_h;
                    self.last_ts = frame_ts;
                    self.last_arrived_at = Some(arrived_at);
                    self.shared
                        .telemetry
                        .copied_frames
                        .fetch_add(1, Ordering::Relaxed);
                    return Ok((view, false));
                }

                self.pending_slot = Some((slot, used_cs, out_w, out_h, frame_ts, arrived_at));
            }
        }

        if let Some(ref view) = self.cached_view {
            Ok((Arc::clone(view), !completed_pending))
        } else {
            Err(CaptureError::FrameNotReady)
        }
    }

    /// Captures full frame in BGR24 returning `(width, height, buffer, reused, frame_ts, arrived_at)`.
    pub fn capture_bgr_ex_meta(
        &mut self,
        pool: &FrameBufferPool,
        bypass_soft_throttle: bool,
    ) -> Result<(u32, u32, PooledBuffer, bool, i64, Instant), CaptureError> {
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let now = Instant::now();
        let soft_interval = self.shared.telemetry.interval_ms.load(Ordering::Relaxed);
        let readback_mode = WgcReadbackMode::from_u8(
            self.shared.telemetry.readback_mode.load(Ordering::Relaxed),
        );
        let use_pingpong = readback_mode.use_pingpong(soft_interval);
        let mut completed_pending = false;
        if let Some((slot, used_cs, out_w, out_h, frame_ts, arrived_at)) = self.pending_slot {
            match self.packer.try_map_staged_bgr24(
                &self.d3d_context,
                used_cs,
                slot,
                !use_pingpong,
                out_w,
                out_h,
                &mut self.cached_bgr,
            ) {
                Ok(true) => {
                    self.cached_w = out_w;
                    self.cached_h = out_h;
                    self.last_ts = frame_ts;
                    self.last_arrived_at = Some(arrived_at);
                    self.pending_slot = None;
                    self.shared
                        .telemetry
                        .copied_frames
                        .fetch_add(1, Ordering::Relaxed);
                    completed_pending = true;
                }
                Ok(false) => {
                    // GPU work still in flight for this slot; do not overwrite it.
                }
                Err(e) => {
                    self.pending_slot = None;
                    return Err(e);
                }
            }
        }

        let stage_interval_ms = effective_stage_interval_ms(soft_interval);
        if self.pending_slot.is_none()
            && !completed_pending
            && !bypass_soft_throttle
            && self.has_cached_full()
            && should_throttle_capture(self.last_capture_at, true, stage_interval_ms, now)
        {
            self.shared
                .telemetry
                .throttled_skips
                .fetch_add(1, Ordering::Relaxed);
            let (w, h, buf) = self.checkout_cached_full(pool);
            return Ok((w, h, buf, true, self.last_ts, self.last_arrived_at.unwrap_or(now)));
        }

        // Only submit a new frame when no staging slot is in flight.
        if self.pending_slot.is_none() {
            // Pull newest frame from mailbox (only block up to FRAME_WAIT_TIMEOUT on cold-start `!has_cached_full()`).
            let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
            let need_wait = !self.has_cached_full();
            if let Some(held) = self.peek_produced_frame(need_wait, deadline)? {
                let frame_gen = held.pool_gen;
                let arrived_at = held.arrived_at;
                let arrival_seq = held.arrival_seq;
                if frame_gen != self.current_gen {
                    drop(held);
                    if self.has_cached_full() {
                        let (w, h, buf) = self.checkout_cached_full(pool);
                        return Ok((
                            w,
                            h,
                            buf,
                            !completed_pending,
                            self.last_ts,
                            self.last_arrived_at.unwrap_or(now),
                        ));
                    }
                    return Err(CaptureError::FrameNotReady);
                }
                if arrival_seq == self.last_full_arrival_seq && self.has_cached_full() {
                    drop(held);
                    let (w, h, buf) = self.checkout_cached_full(pool);
                    return Ok((
                        w,
                        h,
                        buf,
                        !completed_pending,
                        self.last_ts,
                        self.last_arrived_at.unwrap_or(now),
                    ));
                }
                let Ok(content_size) = held.frame.ContentSize() else {
                    drop(held);
                    if self.has_cached_full() {
                        let (w, h, buf) = self.checkout_cached_full(pool);
                        return Ok((
                            w,
                            h,
                            buf,
                            !completed_pending,
                            self.last_ts,
                            self.last_arrived_at.unwrap_or(now),
                        ));
                    }
                    return Err(CaptureError::FrameNotReady);
                };
                if content_size.Width <= 0 || content_size.Height <= 0 {
                    drop(held);
                    if self.has_cached_full() {
                        let (w, h, buf) = self.checkout_cached_full(pool);
                        return Ok((
                            w,
                            h,
                            buf,
                            !completed_pending,
                            self.last_ts,
                            self.last_arrived_at.unwrap_or(now),
                        ));
                    }
                    return Err(CaptureError::FrameNotReady);
                }
                if content_size.Width != self.cap_size.Width
                    || content_size.Height != self.cap_size.Height
                {
                    drop(held);
                    if unsafe { IsIconic(self.hwnd).as_bool() } {
                        return Err(CaptureError::WindowMinimized);
                    }
                    self.recreate_pool_for_size(content_size)?;
                    return Err(CaptureError::FrameNotReady);
                }

                let frame_ts = held.frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
                if frame_ts != 0 && frame_ts == self.last_ts && self.has_cached_full() {
                    self.last_full_arrival_seq = arrival_seq;
                    drop(held);
                    let (w, h, buf) = self.checkout_cached_full(pool);
                    return Ok((
                        w,
                        h,
                        buf,
                        !completed_pending,
                        self.last_ts,
                        self.last_arrived_at.unwrap_or(now),
                    ));
                }

                let slot = self.next_slot & 1;
                let staged = match extract_frame_texture(&held.frame) {
                    Ok(src_tex) => {
                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                        unsafe { src_tex.GetDesc(&mut src_desc) };
                        if src_desc.Width == 0 || src_desc.Height == 0 {
                            Err(CaptureError::FrameNotReady)
                        } else {
                            let (left, top, out_w, out_h) = clamp_client_crop(
                                self.client_offsets,
                                src_desc.Width,
                                src_desc.Height,
                            );
                            self.packer
                                .stage_cropped_bgr24_slot(
                                    &self.d3d_device,
                                    &self.d3d_context,
                                    &src_tex,
                                    src_desc.Format,
                                    Bgr24Crop {
                                        x: left,
                                        y: top,
                                        width: out_w,
                                        height: out_h,
                                    },
                                    slot,
                                )
                                .map(|used_cs| (used_cs, out_w, out_h))
                        }
                    }
                    Err(e) => Err(e),
                };
                drop(held);

                let (used_cs, out_w, out_h) = staged?;
                self.next_slot = (slot + 1) & 1;
                self.last_capture_at = Some(now);
                self.last_full_arrival_seq = arrival_seq;

                if self.cached_w == 0 || !use_pingpong {
                    // Cold-start or FFmpeg-style sync mode: map immediately for zero extra frame latency.
                    self.packer.try_map_staged_bgr24(
                        &self.d3d_context,
                        used_cs,
                        slot,
                        true,
                        out_w,
                        out_h,
                        &mut self.cached_bgr,
                    )?;
                    self.cached_w = out_w;
                    self.cached_h = out_h;
                    self.last_ts = frame_ts;
                    self.last_arrived_at = Some(arrived_at);
                    self.shared
                        .telemetry
                        .copied_frames
                        .fetch_add(1, Ordering::Relaxed);
                    let (w, h, buf) = self.checkout_cached_full(pool);
                    return Ok((w, h, buf, false, frame_ts, arrived_at));
                }

                // PingPong mode: leave GPU readback in flight and poll it on the next call.
                self.pending_slot = Some((slot, used_cs, out_w, out_h, frame_ts, arrived_at));
            }
        }

        if self.has_cached_full() {
            let (w, h, buf) = self.checkout_cached_full(pool);
            Ok((
                w,
                h,
                buf,
                !completed_pending,
                self.last_ts,
                self.last_arrived_at.unwrap_or(now),
            ))
        } else {
            Err(CaptureError::FrameNotReady)
        }
    }

    pub fn capture_bgr_roi_meta(
        &mut self,
        pool: &FrameBufferPool,
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    ) -> Result<(u32, u32, PooledBuffer, i64, Instant), CaptureError> {
        if width == 0 || height == 0 {
            return Err(CaptureError::Api("ROI 宽高不能为 0".into()));
        }
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        let need_wait = self.cached_w == 0;
        let Some(held) = self.peek_produced_frame(need_wait, deadline)? else {
            if self.cached_w > 0 {
                let (rw, rh, buf) = self.checkout_cached_roi(pool, x, y, width, height);
                return Ok((
                    rw,
                    rh,
                    buf,
                    self.last_ts,
                    self.last_arrived_at.unwrap_or_else(Instant::now),
                ));
            }
            return Err(CaptureError::FrameNotReady);
        };
        let frame_gen = held.pool_gen;
        let arrived_at = held.arrived_at;

        if frame_gen != self.current_gen {
            drop(held);
            if self.cached_w > 0 {
                let (rw, rh, buf) = self.checkout_cached_roi(pool, x, y, width, height);
                return Ok((
                    rw,
                    rh,
                    buf,
                    self.last_ts,
                    self.last_arrived_at.unwrap_or_else(Instant::now),
                ));
            }
            return Err(CaptureError::FrameNotReady);
        }

        let Ok(content_size) = held.frame.ContentSize() else {
            drop(held);
            return Err(CaptureError::FrameNotReady);
        };
        if content_size.Width <= 0 || content_size.Height <= 0 {
            drop(held);
            return Err(CaptureError::FrameNotReady);
        }
        if content_size.Width != self.cap_size.Width
            || content_size.Height != self.cap_size.Height
        {
            drop(held);
            self.recreate_pool_for_size(content_size)?;
            return Err(CaptureError::FrameNotReady);
        }

        let frame_ts = held.frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
        let staged = match extract_frame_texture(&held.frame) {
            Ok(src_tex) => {
                let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { src_tex.GetDesc(&mut src_desc) };
                if src_desc.Width == 0 || src_desc.Height == 0 {
                    Err(CaptureError::FrameNotReady)
                } else {
                    let (left, top, client_w, client_h) =
                        clamp_client_crop(self.client_offsets, src_desc.Width, src_desc.Height);
                    let cx = left + x.min(client_w.saturating_sub(1));
                    let cy = top + y.min(client_h.saturating_sub(1));
                    let cw = width.min(left + client_w - cx).max(1);
                    let ch = height.min(top + client_h - cy).max(1);
                    let roi_packer = self
                        .roi_packer
                        .get_or_insert_with(|| GpuBgr24Packer::new(&self.d3d_device));
                    roi_packer
                        .stage_cropped_bgr24(
                            &self.d3d_device,
                            &self.d3d_context,
                            &src_tex,
                            src_desc.Format,
                            Bgr24Crop {
                                x: cx,
                                y: cy,
                                width: cw,
                                height: ch,
                            },
                        )
                        .map(|used_cs| (used_cs, cw, ch))
                }
            }
            Err(e) => Err(e),
        };
        drop(held);

        let (used_cs, out_w, out_h) = staged?;
        let roi_packer = self.roi_packer.as_ref().expect("roi_packer initialized");
        let mut out = pool.checkout_empty((out_w as usize) * (out_h as usize) * 3);
        roi_packer.map_staged_bgr24(
            &self.d3d_context,
            used_cs,
            out_w,
            out_h,
            out.as_mut_vec(),
        )?;
        self.shared
            .telemetry
            .copied_frames
            .fetch_add(1, Ordering::Relaxed);
        Ok((out_w, out_h, out, frame_ts, arrived_at))
    }

    /// Captures up to `MAX_MULTI_ROI` client sub-rectangles in a single GPU pass via
    /// `GpuBgr24Packer::stage_multi_roi_bgr24`, returning a zero-copy `FrameView`.
    /// On-demand single-slot Sync readback; immediately closes the WinRT frame after staging.
    pub fn capture_bgr_rois(
        &mut self,
        pool: &FrameBufferPool,
        rois: &[RoiRect],
    ) -> Result<FrameView, CaptureError> {
        if rois.is_empty() {
            let (w, h, data, _, frame_ts, arrived_at) = self.capture_bgr_ex_meta(pool, true)?;
            return Ok(FrameView::from_full_frame_at(
                0,
                frame_ts,
                arrived_at,
                w,
                h,
                PixelFormat::Bgr24,
                data,
            ));
        }
        if unsafe { !IsWindow(Some(self.hwnd)).as_bool() } {
            return Err(CaptureError::InvalidWindow);
        }
        if unsafe { IsIconic(self.hwnd).as_bool() } {
            return Err(CaptureError::WindowMinimized);
        }

        // Non-destructive borrow: always retains the newest frame in the mailbox so
        // concurrent/sequential ROI reads never starve each other or falsely report FrameNotReady.
        let deadline = Instant::now() + FRAME_WAIT_TIMEOUT;
        let Some(held) = self.peek_produced_frame(true, deadline)? else {
            return Err(CaptureError::FrameNotReady);
        };
        let frame_gen = held.pool_gen;
        let arrived_at = held.arrived_at;

        if frame_gen != self.current_gen {
            drop(held);
            return Err(CaptureError::FrameNotReady);
        }

        let Ok(content_size) = held.frame.ContentSize() else {
            drop(held);
            return Err(CaptureError::FrameNotReady);
        };
        if content_size.Width <= 0 || content_size.Height <= 0 {
            drop(held);
            return Err(CaptureError::FrameNotReady);
        }
        if content_size.Width != self.cap_size.Width
            || content_size.Height != self.cap_size.Height
        {
            drop(held);
            self.recreate_pool_for_size(content_size)?;
            return Err(CaptureError::FrameNotReady);
        }

        let frame_ts = held.frame.SystemRelativeTime().map(|t| t.Duration).unwrap_or(0);
        let mut fallback_full = false;
        let staged = match extract_frame_texture(&held.frame) {
            Ok(src_tex) => {
                let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { src_tex.GetDesc(&mut src_desc) };
                if src_desc.Width == 0 || src_desc.Height == 0 {
                    Err(CaptureError::FrameNotReady)
                } else {
                    let (left, top, client_w, client_h) =
                        clamp_client_crop(self.client_offsets, src_desc.Width, src_desc.Height);
                    let normalized =
                        crate::frame_view::normalize_rois(rois, client_w, client_h, MAX_MULTI_ROI);
                    if normalized.is_empty() {
                        Err(CaptureError::Api("所有 ROI 均超出窗口范围或为空".into()))
                    } else if crate::frame_view::rois_exceed_full_frame_threshold(
                        &normalized,
                        client_w,
                        client_h,
                    ) {
                        fallback_full = true;
                        Err(CaptureError::FrameNotReady)
                    } else {
                        let crops: Vec<Bgr24Crop> = normalized
                            .iter()
                            .map(|clamped| Bgr24Crop {
                                x: left + clamped.x,
                                y: top + clamped.y,
                                width: clamped.width,
                                height: clamped.height,
                            })
                            .collect();
                        let roi_packer = self
                            .roi_packer
                            .get_or_insert_with(|| GpuBgr24Packer::new(&self.d3d_device));
                        roi_packer
                            .stage_multi_roi_bgr24(
                                &self.d3d_device,
                                &self.d3d_context,
                                &src_tex,
                                src_desc.Format,
                                &crops,
                            )
                            .map(|(used_cs, mut patches, total_bytes)| {
                                for (patch, rect) in patches.iter_mut().zip(normalized.iter()) {
                                    patch.rect = *rect;
                                }
                                (used_cs, patches, total_bytes, client_w, client_h)
                            })
                    }
                }
            }
            Err(e) => Err(e),
        };
        drop(held);
        if fallback_full {
            if !self.last_roi_fallback_full {
                self.last_roi_fallback_full = true;
                tracing::debug!(
                    target: "bgi::capture",
                    roi_count = rois.len(),
                    "Multi-ROI 面积超过阈值，回退至整帧抓取"
                );
            }
            let (w, h, data, _, frame_ts, arrived_at) = self.capture_bgr_ex_meta(pool, true)?;
            return Ok(FrameView::from_full_frame_at(
                0,
                frame_ts,
                arrived_at,
                w,
                h,
                PixelFormat::Bgr24,
                data,
            ));
        }
        self.last_roi_fallback_full = false;

        let (used_cs, patches, total_bytes, client_w, client_h) = staged?;
        let roi_packer = self.roi_packer.as_ref().expect("roi_packer initialized");
        let mut out = pool.checkout_empty(total_bytes as usize);
        roi_packer.map_staged_multi_roi_bgr24(
            &self.d3d_context,
            used_cs,
            total_bytes,
            out.as_mut_vec(),
        )?;
        let seq = self
            .shared
            .telemetry
            .copied_frames
            .fetch_add(1, Ordering::Relaxed)
            + 1;
        Ok(FrameView::from_patches_at(
            seq,
            frame_ts,
            arrived_at,
            client_w,
            client_h,
            PixelFormat::Bgr24,
            patches,
            out,
        ))
    }

    fn peek_produced_frame(
        &self,
        wait_if_empty: bool,
        deadline: Instant,
    ) -> Result<Option<Arc<HeldWgcFrame>>, CaptureError> {
        let mut guard = self.shared.mailbox.lock().unwrap();
        if !guard.is_capturing {
            return Err(CaptureError::InvalidWindow);
        }
        if guard.produced.is_none() && wait_if_empty {
            while guard.is_capturing && guard.produced.is_none() {
                let now = Instant::now();
                if now >= deadline {
                    break;
                }
                let (g, _) = self
                    .shared
                    .cv
                    .wait_timeout(guard, deadline.saturating_duration_since(now))
                    .unwrap();
                guard = g;
            }
            if !guard.is_capturing {
                return Err(CaptureError::InvalidWindow);
            }
        }
        Ok(guard.peek())
    }

    fn recreate_pool_for_size(&mut self, new_size: SizeInt32) -> Result<(), CaptureError> {
        self.shared
            .telemetry
            .recreates
            .fetch_add(1, Ordering::Relaxed);
        let shared = self.shared.clone();
        let (done_tx, done_rx) =
            mpsc::channel::<Result<(SizeInt32, ClientAreaOffsets, u64), CaptureError>>();

        self.dispatch_on_wgc_thread(move |owner| {
            let res = (|| {
                owner
                    .frame_pool
                    .Recreate(
                        &owner.winrt_device,
                        DirectXPixelFormat::B8G8R8A8UIntNormalized,
                        CAPTURE_POOL_SIZE,
                        new_size,
                    )
                    .map_err(|e| CaptureError::Api(format!("WGC FramePool::Recreate 失败: {e}")))?;

                let old = {
                    let mut guard = shared.mailbox.lock().unwrap();
                    guard.pool_generation = guard.pool_generation.wrapping_add(1);
                    let pool_gen = guard.pool_generation;
                    let old = guard.produced.take();
                    (old, pool_gen)
                };
                drop(old.0);
                let pool_gen = old.1;

                owner.cap_size = new_size;
                owner.client_offsets = calculate_client_area(owner.hwnd, new_size);
                Ok((owner.cap_size, owner.client_offsets, pool_gen))
            })();
            let _ = done_tx.send(res);
        })?;

        let (cap_size, offsets, new_gen) = done_rx
            .recv_timeout(CTRL_WAIT_TIMEOUT)
            .map_err(|_| CaptureError::Api("等待 WGC Recreate 超时".into()))??;

        self.cap_size = cap_size;
        self.client_offsets = offsets;
        self.current_gen = new_gen;
        self.packer.reset_buffers();
        if let Some(rp) = self.roi_packer.as_mut() {
            rp.reset_buffers();
        }
        self.pending_slot = None;
        self.next_slot = 0;
        self.cached_bgr.clear();
        self.cached_view = None;
        self.cached_w = 0;
        self.cached_h = 0;
        self.last_ts = 0;
        self.last_arrived_at = None;
        self.last_full_arrival_seq = 0;
        Ok(())
    }

    fn has_cached_full(&self) -> bool {
        self.cached_w > 0
            && (!self.cached_bgr.is_empty()
                || self
                    .cached_view
                    .as_deref()
                    .and_then(FrameView::as_full_slice)
                    .is_some())
    }

    fn checkout_cached_full(&self, pool: &FrameBufferPool) -> (u32, u32, PooledBuffer) {
        let src = if !self.cached_bgr.is_empty() {
            self.cached_bgr.as_slice()
        } else if let Some(s) = self.cached_view.as_deref().and_then(FrameView::as_full_slice) {
            s
        } else {
            &[]
        };
        let out = pool.checkout_copy(src);
        (self.cached_w, self.cached_h, out)
    }

    fn checkout_cached_roi(
        &self,
        pool: &FrameBufferPool,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> (u32, u32, PooledBuffer) {
        let rx = x.min(self.cached_w.saturating_sub(1));
        let ry = y.min(self.cached_h.saturating_sub(1));
        let rw = w.min(self.cached_w - rx).max(1);
        let rh = h.min(self.cached_h - ry).max(1);
        let row_bytes = (rw as usize) * 3;
        let src_stride = (self.cached_w as usize) * 3;
        let mut out = pool.checkout(row_bytes * (rh as usize));
        let dst = out.as_mut_slice();
        let src_slice = if !self.cached_bgr.is_empty() {
            self.cached_bgr.as_slice()
        } else if let Some(s) = self.cached_view.as_deref().and_then(FrameView::as_full_slice) {
            s
        } else {
            &[]
        };
        for row in 0..(rh as usize) {
            let s_off = ((ry as usize) + row) * src_stride + (rx as usize) * 3;
            let d_off = row * row_bytes;
            if s_off + row_bytes <= src_slice.len() {
                dst[d_off..d_off + row_bytes]
                    .copy_from_slice(&src_slice[s_off..s_off + row_bytes]);
            }
        }
        (rw, rh, out)
    }

    fn dispatch_on_wgc_thread<F>(&self, f: F) -> Result<(), CaptureError>
    where
        F: FnOnce(&mut WgcSessionOwner) + Send + 'static,
    {
        if self.shutting_down.load(Ordering::Acquire) {
            return Err(CaptureError::InvalidWindow);
        }
        self.task_queue.lock().unwrap().push_back(Box::new(f));
        unsafe {
            PostThreadMessageW(self.wgc_thread_id, WM_WGC_EXEC, WPARAM(0), LPARAM(0)).map_err(
                |e| CaptureError::Api(format!("PostThreadMessageW(WM_WGC_EXEC) 失败: {e}")),
            )?;
        }
        Ok(())
    }
}

impl Drop for WgcCapturer {
    fn drop(&mut self) {
        self.shutting_down.store(true, Ordering::Release);
        let old = {
            let mut guard = self.shared.mailbox.lock().unwrap();
            guard.is_capturing = false;
            let old = guard.produced.take();
            self.shared.cv.notify_all();
            old
        };
        drop(old);
        if self.wgc_thread_id != 0 {
            unsafe {
                let _ =
                    PostThreadMessageW(self.wgc_thread_id, WM_WGC_SHUTDOWN, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(handle) = self.thread_handle.take() {
            let _ = handle.join();
        }
        self.packer.reset_buffers();
        if let Some(rp) = self.roi_packer.as_mut() {
            rp.reset_buffers();
        }
    }
}

fn run_wgc_thread(
    hwnd_raw: isize,
    min_update_interval_ms: u32,
    shared: Arc<WgcShared>,
    task_queue: Arc<Mutex<VecDeque<WgcTaskFn>>>,
    shutting_down: Arc<AtomicBool>,
    init_tx: mpsc::Sender<Result<WgcInitPayload, CaptureError>>,
) {
    let _prev_dpi: DPI_AWARENESS_CONTEXT =
        unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    let _ro = match RoInitGuard::init_mta() {
        Ok(g) => g,
        Err(e) => {
            let _ = init_tx.send(Err(e));
            return;
        }
    };

    let mut msg = MSG::default();
    unsafe {
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
    }

    let mut owner = match setup_wgc_session(hwnd_raw, min_update_interval_ms, &shared) {
        Ok((owner, d3d_device, d3d_context)) => {
            let payload = WgcInitPayload {
                thread_id: unsafe { GetCurrentThreadId() },
                d3d_device,
                d3d_context,
                cap_size: owner.cap_size,
                client_offsets: owner.client_offsets,
            };
            let _ = init_tx.send(Ok(payload));
            Some(owner)
        }
        Err(e) => {
            let _ = init_tx.send(Err(e));
            None
        }
    };

    if owner.is_some() {
        while !shutting_down.load(Ordering::Acquire) {
            let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
            if ret <= 0 {
                break;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_WGC_SHUTDOWN {
                break;
            }
            if msg.hwnd.is_invalid() && msg.message == WM_WGC_EXEC {
                drain_wgc_tasks(&task_queue, owner.as_mut());
                continue;
            }
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            drain_wgc_tasks(&task_queue, owner.as_mut());
        }
    }

    task_queue.lock().unwrap().clear();
    if let Some(o) = owner.take() {
        o.close();
    }
}

fn drain_wgc_tasks(
    task_queue: &Mutex<VecDeque<WgcTaskFn>>,
    mut owner: Option<&mut WgcSessionOwner>,
) {
    loop {
        let Some(task) = task_queue.lock().unwrap().pop_front() else {
            break;
        };
        if let Some(ref mut o) = owner {
            task(o);
        }
    }
}

fn setup_wgc_session(
    hwnd_raw: isize,
    min_update_interval_ms: u32,
    shared: &Arc<WgcShared>,
) -> Result<(WgcSessionOwner, ID3D11Device, ID3D11DeviceContext), CaptureError> {
    if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
        return Err(CaptureError::Api(
            "当前系统不支持 Windows Graphics Capture".into(),
        ));
    }

    let (d3d_device, d3d_context) = create_d3d11_device()?;
    if let Ok(mt) = d3d_device.cast::<ID3D11Multithread>() {
        unsafe {
            if !mt.SetMultithreadProtected(true).as_bool() {
                tracing::warn!(
                    target: "bgi::capture",
                    "ID3D11Multithread::SetMultithreadProtected(true) 返回 false"
                );
            }
        }
    }
    if let Ok(dxgi_dev) = d3d_device.cast::<IDXGIDevice>() {
        let name = query_adapter_name(&dxgi_dev);
        if let Ok(mut guard) = shared.telemetry.adapter_name.lock() {
            *guard = name;
        }
    }

    let dxgi_dev: IDXGIDevice = d3d_device
        .cast()
        .map_err(|e| CaptureError::Api(format!("查询 IDXGIDevice 失败: {e}")))?;
    let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) }.map_err(|e| {
        CaptureError::Api(format!("CreateDirect3D11DeviceFromDXGIDevice 失败: {e}"))
    })?;
    let winrt_device: IDirect3DDevice = inspectable
        .cast()
        .map_err(|e| CaptureError::Api(format!("转换 WinRT IDirect3DDevice 失败: {e}")))?;

    let hwnd = HWND(hwnd_raw as *mut _);
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()
        .map_err(|e| CaptureError::Api(format!("获取 IGraphicsCaptureItemInterop 失败: {e}")))?;
    let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd) }
        .map_err(|e| CaptureError::Api(format!("CreateForWindow 失败: {e}")))?;

    let cap_size = item
        .Size()
        .map_err(|e| CaptureError::Api(format!("读取 CaptureItem::Size 失败: {e}")))?;
    if cap_size.Width <= 0 || cap_size.Height <= 0 {
        return Err(CaptureError::Api(format!(
            "窗口捕获尺寸无效: {}x{}",
            cap_size.Width, cap_size.Height
        )));
    }
    let client_offsets = calculate_client_area(hwnd, cap_size);

    let frame_pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_device,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        CAPTURE_POOL_SIZE,
        cap_size,
    )
    .map_err(|e| CaptureError::Api(format!("CreateFreeThreaded 失败: {e}")))?;

    let session = frame_pool
        .CreateCaptureSession(&item)
        .map_err(|e| CaptureError::Api(format!("CreateCaptureSession 失败: {e}")))?;

    if let Err(e) = session.SetIsCursorCaptureEnabled(false) {
        tracing::warn!(
            target: "bgi::capture",
            error = %e,
            "WGC SetIsCursorCaptureEnabled(false) 失败"
        );
    }
    if let Err(e) = session.SetIsBorderRequired(false) {
        tracing::warn!(
            target: "bgi::capture",
            error = %e,
            "WGC SetIsBorderRequired(false) 失败"
        );
    }

    let target_ms = effective_min_interval_ms(min_update_interval_ms);
    if session
        .SetMinUpdateInterval(Duration::from_millis(target_ms as u64).into())
        .is_ok()
    {
        shared
            .telemetry
            .min_interval_supported
            .store(true, Ordering::Release);
    }

    let shared_closed = shared.clone();
    let closed_token = item
        .Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                let old = {
                    let mut guard = shared_closed.mailbox.lock().unwrap();
                    guard.is_capturing = false;
                    let old = guard.produced.take();
                    shared_closed.cv.notify_all();
                    old
                };
                drop(old);
                Ok(())
            }),
        )
        .map_err(|e| CaptureError::Api(format!("注册 Item.Closed 失败: {e}")))?;

    // Sunshine low-latency FrameArrived: drain pool to newest frame, drop unconsumed old frame, ZERO D3D!
    let shared_arrived = shared.clone();
    let frame_arrived_token = frame_pool
        .FrameArrived(
            &TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(
                move |sender, _| {
                    let Some(pool) = sender.as_ref() else {
                        return Ok(());
                    };
                    let mut latest: Option<Direct3D11CaptureFrame> = None;
                    while let Ok(next) = pool.TryGetNextFrame() {
                        if let Some(prev) = latest.replace(next) {
                            let _ = prev.Close();
                        }
                    }
                    let Some(frame) = latest else {
                        return Ok(());
                    };

                    let arrived_at = Instant::now();
                    let (replaced, rejected) = {
                        let mut guard = shared_arrived.mailbox.lock().unwrap();
                        if !guard.is_capturing {
                            (None, Some(frame))
                        } else {
                            let (old, arrival_seq) = guard.replace_with(|pool_gen, seq| HeldWgcFrame {
                                frame,
                                pool_gen,
                                arrived_at,
                                arrival_seq: seq,
                            });
                            shared_arrived
                                .telemetry
                                .arrivals
                                .fetch_add(1, Ordering::Relaxed);
                            let _ = shared_arrived.arrived_tx.send_replace(arrival_seq);
                            shared_arrived.cv.notify_all();
                            (old, None)
                        }
                    };
                    if let Some(f) = rejected {
                        let _ = f.Close();
                    }
                    drop(replaced);
                    Ok(())
                },
            ),
        )
        .map_err(|e| CaptureError::Api(format!("注册 FrameArrived 失败: {e}")))?;

    session
        .StartCapture()
        .map_err(|e| CaptureError::Api(format!("StartCapture 失败: {e}")))?;

    Ok((
        WgcSessionOwner {
            hwnd,
            winrt_device,
            item,
            frame_pool,
            session,
            cap_size,
            client_offsets,
            closed_token,
            frame_arrived_token,
        },
        d3d_device,
        d3d_context,
    ))
}

fn create_d3d11_device() -> Result<(ID3D11Device, ID3D11DeviceContext), CaptureError> {
    let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
    let mut device: Option<ID3D11Device> = None;
    let mut context: Option<ID3D11DeviceContext> = None;
    for driver_type in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
        let hr = unsafe {
            D3D11CreateDevice(
                None,
                driver_type,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        };
        if hr.is_ok()
            && let (Some(d), Some(c)) = (device.take(), context.take())
        {
            return Ok((d, c));
        }
    }
    Err(CaptureError::Api("D3D11CreateDevice 初始化失败".into()))
}

fn extract_frame_texture(frame: &Direct3D11CaptureFrame) -> Result<ID3D11Texture2D, CaptureError> {
    let surface = frame
        .Surface()
        .map_err(|e| CaptureError::Api(format!("获取 Frame::Surface 失败: {e}")))?;
    let access: IDirect3DDxgiInterfaceAccess = surface
        .cast()
        .map_err(|e| CaptureError::Api(format!("查询 IDirect3DDxgiInterfaceAccess 失败: {e}")))?;
    unsafe { access.GetInterface::<ID3D11Texture2D>() }
        .map_err(|e| CaptureError::Api(format!("提取 ID3D11Texture2D 失败: {e}")))
}

fn calculate_client_area(hwnd: HWND, cap_size: SizeInt32) -> ClientAreaOffsets {
    if unsafe { IsIconic(hwnd).as_bool() } {
        return ClientAreaOffsets::default();
    }
    let mut client_rect = RECT::default();
    if unsafe { GetClientRect(hwnd, &mut client_rect) }.is_err() {
        return ClientAreaOffsets::default();
    }
    let mut pts = [
        POINT {
            x: client_rect.left,
            y: client_rect.top,
        },
        POINT {
            x: client_rect.right,
            y: client_rect.bottom,
        },
    ];
    unsafe {
        if MapWindowPoints(Some(hwnd), None, &mut pts) == 0 {
            return ClientAreaOffsets::default();
        }
    }
    let screen_client = RECT {
        left: pts[0].x,
        top: pts[0].y,
        right: pts[1].x,
        bottom: pts[1].y,
    };

    let mut frame_bounds = RECT::default();
    let dwm_ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame_bounds as *mut RECT as *mut _,
            size_of::<RECT>() as u32,
        )
    }
    .is_ok();
    let mut window_rect = RECT::default();
    let win_ok = unsafe { GetWindowRect(hwnd, &mut window_rect) }.is_ok();

    let chosen = if dwm_ok
        && (cap_size.Width == frame_bounds.right - frame_bounds.left
            || cap_size.Height == frame_bounds.bottom - frame_bounds.top)
    {
        frame_bounds
    } else if win_ok
        && (cap_size.Width == window_rect.right - window_rect.left
            || cap_size.Height == window_rect.bottom - window_rect.top)
    {
        window_rect
    } else if dwm_ok {
        frame_bounds
    } else if win_ok {
        window_rect
    } else {
        return ClientAreaOffsets::default();
    };

    ClientAreaOffsets {
        left: (screen_client.left - chosen.left).max(0) as u32,
        top: (screen_client.top - chosen.top).max(0) as u32,
        right: (chosen.right - screen_client.right).max(0) as u32,
        bottom: (chosen.bottom - screen_client.bottom).max(0) as u32,
    }
}

fn clamp_client_crop(offsets: ClientAreaOffsets, src_w: u32, src_h: u32) -> (u32, u32, u32, u32) {
    let left = offsets.left.min(src_w.saturating_sub(1));
    let top = offsets.top.min(src_h.saturating_sub(1));
    let max_w = src_w - left;
    let max_h = src_h - top;
    let out_w = max_w.saturating_sub(offsets.right).max(1);
    let out_h = max_h.saturating_sub(offsets.bottom).max(1);
    (left, top, out_w, out_h)
}

fn effective_min_interval_ms(requested_ms: u32) -> u32 {
    // FrameArrived is zero-D3D (pointer swap only). At >= 20Hz (<= 50ms),
    // disabling SetMinUpdateInterval throttling keeps the mailbox fresh and cuts
    // 20Hz e2e latency from ~27ms to ~17ms with negligible CPU/GPU overhead.
    if requested_ms <= 50 {
        0
    } else {
        (requested_ms / 2).max(16)
    }
}

fn effective_stage_interval_ms(soft_interval_ms: u32) -> u32 {
    // Absorb Windows 11 15.625ms timer jitter (e.g. 50ms -> 40ms) so early wakeups don't skip frames.
    if soft_interval_ms >= 20 {
        (soft_interval_ms * 4 / 5).max(16)
    } else {
        soft_interval_ms
    }
}

fn should_throttle_capture(
    last_at: Option<Instant>,
    has_frame: bool,
    min_update_interval_ms: u32,
    now: Instant,
) -> bool {
    if !has_frame || min_update_interval_ms == 0 {
        return false;
    }
    let Some(prev) = last_at else {
        return false;
    };
    now.saturating_duration_since(prev) < Duration::from_millis(min_update_interval_ms as u64)
}

fn query_adapter_name(dxgi_device: &IDXGIDevice) -> String {
    unsafe {
        let Ok(adapter) = dxgi_device.GetAdapter() else {
            return "Unknown".to_string();
        };
        let Ok(adapter1) = adapter.cast::<IDXGIAdapter1>() else {
            return "Unknown".to_string();
        };
        let Ok(desc) = adapter1.GetDesc1() else {
            return "Unknown".to_string();
        };
        let end = desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(desc.Description.len());
        String::from_utf16_lossy(&desc.Description[..end])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn software_throttle_gates_overdelivery_without_blocking_first_or_unthrottled() {
        let t0 = Instant::now();
        assert!(!should_throttle_capture(None, false, 100, t0));
        assert!(!should_throttle_capture(
            Some(t0),
            false,
            100,
            t0 + Duration::from_millis(5)
        ));
        assert!(!should_throttle_capture(
            Some(t0),
            true,
            0,
            t0 + Duration::from_millis(5)
        ));
        assert!(should_throttle_capture(
            Some(t0),
            true,
            100,
            t0 + Duration::from_millis(16)
        ));
        assert!(!should_throttle_capture(
            Some(t0),
            true,
            100,
            t0 + Duration::from_millis(100)
        ));
        assert_eq!(effective_stage_interval_ms(50), 40);
        assert_eq!(effective_stage_interval_ms(16), 16);
        assert_eq!(effective_min_interval_ms(0), 0);
        assert_eq!(effective_min_interval_ms(1), 0);
        assert_eq!(effective_min_interval_ms(8), 0);
        assert_eq!(effective_min_interval_ms(16), 0);
        assert_eq!(effective_min_interval_ms(33), 0);
        assert_eq!(effective_min_interval_ms(50), 0);
        assert_eq!(effective_min_interval_ms(100), 50);
    }

    #[test]
    fn readback_mode_parses_and_selects_pingpong_threshold() {
        assert_eq!(WgcReadbackMode::parse("auto"), WgcReadbackMode::Auto);
        assert_eq!(WgcReadbackMode::parse(" SYNC "), WgcReadbackMode::Sync);
        assert_eq!(WgcReadbackMode::parse("PingPong"), WgcReadbackMode::PingPong);
        assert_eq!(WgcReadbackMode::parse("unknown"), WgcReadbackMode::Auto);
        assert_eq!(WgcReadbackMode::Auto.as_str(), "auto");
        assert_eq!(WgcReadbackMode::Sync.as_str(), "sync");
        assert_eq!(WgcReadbackMode::PingPong.as_str(), "pingpong");
        assert_eq!(WgcReadbackMode::from_u8(WgcReadbackMode::Auto.to_u8()), WgcReadbackMode::Auto);
        assert_eq!(WgcReadbackMode::from_u8(WgcReadbackMode::Sync.to_u8()), WgcReadbackMode::Sync);
        assert_eq!(
            WgcReadbackMode::from_u8(WgcReadbackMode::PingPong.to_u8()),
            WgcReadbackMode::PingPong
        );
        assert!(!WgcReadbackMode::Auto.use_pingpong(16));
        assert!(!WgcReadbackMode::Auto.use_pingpong(20));
        assert!(!WgcReadbackMode::Auto.use_pingpong(21));
        assert!(!WgcReadbackMode::Auto.use_pingpong(50));
        assert!(!WgcReadbackMode::Sync.use_pingpong(16));
        assert!(WgcReadbackMode::PingPong.use_pingpong(16));
        assert!(WgcReadbackMode::PingPong.use_pingpong(100));
    }

    #[test]
    fn client_crop_clamps_safely_on_transient_shrink() {
        let offsets = ClientAreaOffsets {
            left: 8,
            top: 31,
            right: 8,
            bottom: 8,
        };
        assert_eq!(clamp_client_crop(offsets, 1936, 1119), (8, 31, 1920, 1080));
        assert_eq!(clamp_client_crop(offsets, 20, 20), (8, 19, 4, 1));
    }

    #[test]
    fn non_destructive_mailbox_peek_preserves_slot_and_drops_replaced() {
        struct DropCounter {
            seq: u64,
            pool_gen: u64,
            drops: Arc<AtomicU64>,
        }
        impl Drop for DropCounter {
            fn drop(&mut self) {
                self.drops.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicU64::new(0));
        let mut slot = MailboxSlot::<DropCounter>::new();
        assert!(slot.peek().is_none());

        // Publish frame #1
        let (old1, seq1) = slot.replace_with(|pool_gen, seq| DropCounter {
            seq,
            pool_gen,
            drops: drops.clone(),
        });
        assert!(old1.is_none());
        assert_eq!(seq1, 1);

        // Repeated peeks return the same frame without emptying the slot or dropping it.
        let p1 = slot.peek().expect("first peek");
        let p2 = slot.peek().expect("second peek");
        assert_eq!(p1.seq, 1);
        assert_eq!(p2.seq, 1);
        assert_eq!(p1.pool_gen, 1);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        // Replacing with frame #2 returns old Arc for out-of-lock drop;
        // borrowed p1/p2 keep frame #1 alive until dropped.
        let (old2, seq2) = slot.replace_with(|pool_gen, seq| DropCounter {
            seq,
            pool_gen,
            drops: drops.clone(),
        });
        assert_eq!(seq2, 2);
        assert!(old2.is_some());
        drop(old2);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(p1);
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        drop(p2);
        assert_eq!(drops.load(Ordering::Relaxed), 1);

        // Slot still holds frame #2 for subsequent peeks.
        let p3 = slot.peek().expect("frame #2 still present");
        assert_eq!(p3.seq, 2);
        drop(p3);
        drop(slot);
        assert_eq!(drops.load(Ordering::Relaxed), 2);
    }
}
