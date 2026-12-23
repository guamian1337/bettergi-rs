//! 同台延迟基准测试：BitBlt vs WGC (Sync / PingPong)
//! 模拟 DX11 游戏渲染：
//!   - BLT  (`DXGI_SWAP_EFFECT_DISCARD`, BufferCount=1)  — 不开翻转
//!   - FLIP (`DXGI_SWAP_EFFECT_FLIP_DISCARD`, BufferCount=2) — 翻转模型
//!
//! 延迟定义（真实端到端，而不是单纯 API 调用耗时）：
//!   将递增 `frame_id` 直接编码进 DX11 后备缓冲区像素 `(R, G, B)`：
//!     R = frame_id & 0xFF
//!     G = (frame_id >> 8) & 0xFF
//!     B = R ^ 0xA5  (校验字节，全黑 0,0,0 或色彩异常会立刻被识别)
//!   在调用 `Present()` 前后记录高精度时间戳 `t_submit` / `t_present_ret`。
//!   抓图完成后从像素中解码 `frame_id`，计算：
//!     - `e2e_submit_ms` = t_capture_done - t_submit(frame_id)
//!     - `e2e_pres_ms`   = t_capture_done - t_present_ret(frame_id)
//!     - `api_ms`        = t_capture_done - t_capture_start
//!     - `frame_age`     = latest_submitted_id - captured_frame_id
//!
//! 运行方式（建议 release）：
//!   cargo run --release -p bgi-capture --example capture_latency_bench

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use bgi_capture::{
    BitBltCapturer, FrameBufferPool, WgcCapturer, WgcReadbackMode,
};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
    ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_EFFECT_DISCARD, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
    IDXGIAdapter1, IDXGIDevice, IDXGIFactory2, IDXGISwapChain1, IDXGISwapChain3,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, HWND_TOPMOST, LoadCursorW, MSG, PM_REMOVE, PeekMessageW,
    RegisterClassW, SW_SHOW, SWP_SHOWWINDOW, SetWindowPos, ShowWindow, TranslateMessage,
    WM_DESTROY, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{Interface, w};

const WIN_W: u32 = 1920;
const WIN_H: u32 = 1080;
const RING_SIZE: usize = 4096;
const RING_MASK: usize = RING_SIZE - 1;
const CHECKSUM_XOR: u8 = 0xA5;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapMode {
    Blt,
    Flip,
}

impl SwapMode {
    fn label(self) -> &'static str {
        match self {
            Self::Blt => "BLT(DISCARD, Buf=1, 不开翻转)",
            Self::Flip => "FLIP(FLIP_DISCARD, Buf=2, 翻转模型)",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::Blt => "BLT",
            Self::Flip => "FLIP",
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct PacingMode {
    label: &'static str,
    sync_interval: u32,
    target_fps: Option<u32>,
}

struct SharedTimeline {
    epoch: Instant,
    /// Slot stores (frame_id, submit_ns, present_ret_ns)
    ring: Vec<(AtomicU64, AtomicU64, AtomicU64)>,
    latest_submitted_id: AtomicU32,
    latest_presented_id: AtomicU32,
    occluded_count: AtomicU64,
    present_intervals_us: Mutex<Vec<f64>>,
    present_calls_us: Mutex<Vec<f64>>,
    stop: AtomicBool,
}

impl SharedTimeline {
    fn new() -> Self {
        let mut ring = Vec::with_capacity(RING_SIZE);
        for _ in 0..RING_SIZE {
            ring.push((AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0)));
        }
        Self {
            epoch: Instant::now(),
            ring,
            latest_submitted_id: AtomicU32::new(0),
            latest_presented_id: AtomicU32::new(0),
            occluded_count: AtomicU64::new(0),
            present_intervals_us: Mutex::new(Vec::new()),
            present_calls_us: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    fn record_submit(&self, frame_id: u32) -> u64 {
        let t = self.now_ns();
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        slot.1.store(t, Ordering::Release);
        slot.2.store(0, Ordering::Release);
        slot.0.store(frame_id as u64, Ordering::Release);
        self.latest_submitted_id.store(frame_id, Ordering::Release);
        t
    }

    fn record_present_ret(&self, frame_id: u32) -> u64 {
        let t = self.now_ns();
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        if slot.0.load(Ordering::Acquire) == frame_id as u64 {
            slot.2.store(t, Ordering::Release);
        }
        self.latest_presented_id.store(frame_id, Ordering::Release);
        t
    }

    fn lookup(&self, frame_id: u32) -> Option<(u64, u64)> {
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        let id = slot.0.load(Ordering::Acquire);
        if id != frame_id as u64 {
            return None;
        }
        let t_sub = slot.1.load(Ordering::Acquire);
        let t_ret = slot.2.load(Ordering::Acquire);
        Some((t_sub, t_ret))
    }

    fn clear_render_stats(&self) {
        self.present_intervals_us.lock().unwrap().clear();
        self.present_calls_us.lock().unwrap().clear();
    }
}

#[derive(Debug, Clone)]
struct Sample {
    frame_id: u32,
    e2e_submit_ms: f64,
    e2e_pres_ms: Option<f64>,
    api_ms: f64,
    frame_age: i32,
}

#[derive(Default)]
struct BenchStats {
    backend: String,
    duration_s: f64,
    calls: u64,
    unique_frames: u64,
    duplicate_frames: u64,
    black_frames: u64,
    invalid_frames: u64,
    torn_frames: u64,
    errors: u64,
    samples: Vec<Sample>,
}

impl BenchStats {
    fn print_summary(&self) {
        let uniq_fps = if self.duration_s > 0.0 {
            self.unique_frames as f64 / self.duration_s
        } else {
            0.0
        };
        let call_fps = if self.duration_s > 0.0 {
            self.calls as f64 / self.duration_s
        } else {
            0.0
        };

        if self.samples.is_empty() {
            println!(
                "  [{:<14}] 无有效帧! calls={} uniq={} black={} invalid={} torn={} err={}",
                self.backend,
                self.calls,
                self.unique_frames,
                self.black_frames,
                self.invalid_frames,
                self.torn_frames,
                self.errors
            );
            return;
        }

        let mut e2e: Vec<f64> = self.samples.iter().map(|s| s.e2e_submit_ms).collect();
        let mut e2e_ret: Vec<f64> = self.samples.iter().filter_map(|s| s.e2e_pres_ms).collect();
        let mut api: Vec<f64> = self.samples.iter().map(|s| s.api_ms).collect();
        let mut ages: Vec<f64> = self.samples.iter().map(|s| s.frame_age as f64).collect();
        e2e.sort_by(|a, b| a.partial_cmp(b).unwrap());
        e2e_ret.sort_by(|a, b| a.partial_cmp(b).unwrap());
        api.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ages.sort_by(|a, b| a.partial_cmp(b).unwrap());

        println!(
            "  [{:<14}] 有效FPS={:>5.1} (调用={:>5.1}) | 端到端(Present提交→读完) min={:>5.2} p50={:>5.2} p95={:>5.2} p99={:>5.2} max={:>5.2} ms | Present返回→读完 p50={:>5.2} ms | API耗时 p50={:>5.2} p95={:>5.2} ms | 滞后帧数 avg={:>4.2} max={:.0} | 异常(黑={}/错={}/撕={}/重复={})",
            self.backend,
            uniq_fps,
            call_fps,
            pct(&e2e, 0.0),
            pct(&e2e, 0.50),
            pct(&e2e, 0.95),
            pct(&e2e, 0.99),
            pct(&e2e, 1.0),
            if e2e_ret.is_empty() { -1.0 } else { pct(&e2e_ret, 0.50) },
            pct(&api, 0.50),
            pct(&api, 0.95),
            ages.iter().sum::<f64>() / ages.len() as f64,
            pct(&ages, 1.0),
            self.black_frames,
            self.invalid_frames,
            self.torn_frames,
            self.duplicate_frames,
        );
    }
}

fn pct(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn encode_color(frame_id: u32) -> [f32; 4] {
    let r = (frame_id & 0xFF) as u8;
    let g = ((frame_id >> 8) & 0xFF) as u8;
    let b = r ^ CHECKSUM_XOR;
    [r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0]
}

enum DecodeResult {
    Ok(u32),
    Black,
    Torn,
    Invalid(u8, u8, u8),
}

fn decode_pixel(buf: &[u8], w: u32, h: u32, bpp: usize, x: u32, y: u32) -> Option<(u8, u8, u8)> {
    if x >= w || y >= h {
        return None;
    }
    let off = ((y as usize) * (w as usize) + (x as usize)) * bpp;
    if off + 3 > buf.len() {
        return None;
    }
    // Both BGRA32 and BGR24 store [B, G, R, ...] in memory.
    let b = buf[off];
    let g = buf[off + 1];
    let r = buf[off + 2];
    Some((b, g, r))
}

fn decode_frame_id(buf: &[u8], w: u32, h: u32, bpp: usize) -> DecodeResult {
    if w < 32 || h < 32 {
        return DecodeResult::Invalid(0, 0, 0);
    }
    let pts = [
        (16, 16),
        (w - 16, 16),
        (16, h - 16),
        (w - 16, h - 16),
        (w / 2, h / 2),
    ];
    let Some(first) = decode_pixel(buf, w, h, bpp, pts[0].0, pts[0].1) else {
        return DecodeResult::Invalid(0, 0, 0);
    };
    for &(x, y) in &pts[1..] {
        let Some(p) = decode_pixel(buf, w, h, bpp, x, y) else {
            return DecodeResult::Invalid(0, 0, 0);
        };
        if p != first {
            return DecodeResult::Torn;
        }
    }
    let (b, g, r) = first;
    if b == 0 && g == 0 && r == 0 {
        return DecodeResult::Black;
    }
    if b != (r ^ CHECKSUM_XOR) {
        return DecodeResult::Invalid(b, g, r);
    }
    let id = (r as u32) | ((g as u32) << 8);
    if id == 0 {
        DecodeResult::Black
    } else {
        DecodeResult::Ok(id)
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_test_window(title: &str) -> HWND {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let class_name = w!("BgiCaptureLatencyBenchWnd");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            hCursor: LoadCursorW(None, windows::Win32::UI::WindowsAndMessaging::IDC_ARROW)
                .unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let ex_style = WS_EX_APPWINDOW;
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: WIN_W as i32,
            bottom: WIN_H as i32,
        };
        let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;

        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            windows::core::PCWSTR(wide_title.as_ptr()),
            style,
            120,
            80,
            win_w,
            win_h,
            None,
            None,
            Some(hinstance),
            None,
        )
        .expect("CreateWindowExW failed");

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            120,
            80,
            win_w,
            win_h,
            SWP_SHOWWINDOW,
        );
        hwnd
    }
}

fn pump_messages() {
    unsafe {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn init_d3d11_and_swapchain(
    hwnd: HWND,
    swap_mode: SwapMode,
) -> (
    ID3D11Device,
    ID3D11DeviceContext,
    IDXGISwapChain1,
    ID3D11RenderTargetView,
    String,
) {
    unsafe {
        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut context),
        )
        .expect("D3D11CreateDevice failed");
        let device = device.unwrap();
        let context = context.unwrap();

        let dxgi_device: IDXGIDevice = device.cast().unwrap();
        let adapter: IDXGIAdapter1 = dxgi_device.GetAdapter().unwrap().cast().unwrap();
        let adapter_desc = adapter.GetDesc1().unwrap();
        let end = adapter_desc
            .Description
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(adapter_desc.Description.len());
        let adapter_name = String::from_utf16_lossy(&adapter_desc.Description[..end]);

        let factory: IDXGIFactory2 = adapter.GetParent().unwrap();
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: WIN_W,
            Height: WIN_H,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: match swap_mode {
                SwapMode::Blt => 1,
                SwapMode::Flip => 2,
            },
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: match swap_mode {
                SwapMode::Blt => DXGI_SWAP_EFFECT_DISCARD,
                SwapMode::Flip => DXGI_SWAP_EFFECT_FLIP_DISCARD,
            },
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        let swap_chain = factory
            .CreateSwapChainForHwnd(&device, hwnd, &desc, None, None)
            .expect("CreateSwapChainForHwnd failed");

        let actual_desc = swap_chain.GetDesc1().unwrap();
        let sc3_idx = swap_chain
            .cast::<IDXGISwapChain3>()
            .ok()
            .map(|sc3| sc3.GetCurrentBackBufferIndex());

        let back_buffer: ID3D11Texture2D = swap_chain.GetBuffer(0).unwrap();
        let mut rtv: Option<ID3D11RenderTargetView> = None;
        device
            .CreateRenderTargetView(&back_buffer, None, Some(&mut rtv))
            .expect("CreateRenderTargetView failed");
        let rtv = rtv.unwrap();

        let info = format!(
            "adapter={}, GetDesc1.SwapEffect={:?}, BufferCount={}, {}x{}, sc3_backbuf_idx={:?}",
            adapter_name,
            actual_desc.SwapEffect,
            actual_desc.BufferCount,
            actual_desc.Width,
            actual_desc.Height,
            sc3_idx,
        );
        (device, context, swap_chain, rtv, info)
    }
}

fn pace_until(target: Instant) {
    loop {
        let now = Instant::now();
        if now >= target {
            return;
        }
        let rem = target - now;
        if rem > Duration::from_millis(16) {
            thread::sleep(Duration::from_millis(8));
        } else if rem > Duration::from_millis(2) {
            thread::yield_now();
        } else {
            std::hint::spin_loop();
        }
    }
}

fn run_bitblt(
    hwnd: isize,
    timeline: Arc<SharedTimeline>,
    duration: Duration,
    label: &str,
) -> BenchStats {
    let mut stats = BenchStats {
        backend: label.to_string(),
        ..Default::default()
    };
    let mut cap = match BitBltCapturer::new(hwnd) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("BitBlt init error: {e}");
            stats.errors += 1;
            return stats;
        }
    };
    let pool = FrameBufferPool::new(2);
    // Warmup
    let _ = cap.capture(&pool);

    let mut last_id = 0u32;
    let start = Instant::now();
    while start.elapsed() < duration {
        let t0 = Instant::now();
        let res = cap.capture(&pool);
        let t1 = Instant::now();
        let api_ms = t1.duration_since(t0).as_secs_f64() * 1000.0;
        let cap_done_ns = timeline.now_ns();
        stats.calls += 1;

        match res {
            Ok(frame) => {
                match decode_frame_id(frame.2.as_slice(), frame.0, frame.1, 4) {
                    DecodeResult::Ok(id) => {
                        if id == last_id {
                            stats.duplicate_frames += 1;
                        } else {
                            last_id = id;
                            stats.unique_frames += 1;
                            if let Some((t_sub, t_ret)) = timeline.lookup(id) {
                                let e2e_sub = cap_done_ns.saturating_sub(t_sub) as f64 / 1e6;
                                let e2e_ret = if t_ret > 0 {
                                    Some(cap_done_ns.saturating_sub(t_ret) as f64 / 1e6)
                                } else {
                                    None
                                };
                                let latest = timeline.latest_submitted_id.load(Ordering::Acquire);
                                let age = latest.wrapping_sub(id) as i32;
                                stats.samples.push(Sample {
                                    frame_id: id,
                                    e2e_submit_ms: e2e_sub,
                                    e2e_pres_ms: e2e_ret,
                                    api_ms,
                                    frame_age: age,
                                });
                            }
                        }
                    }
                    DecodeResult::Black => stats.black_frames += 1,
                    DecodeResult::Torn => stats.torn_frames += 1,
                    DecodeResult::Invalid(_, _, _) => stats.invalid_frames += 1,
                }
            }
            Err(_) => stats.errors += 1,
        }
        // Yield briefly to avoid starving render/DWM thread on tight polling.
        std::thread::yield_now();
    }
    stats.duration_s = start.elapsed().as_secs_f64();
    stats
}

fn run_wgc(
    hwnd: isize,
    timeline: Arc<SharedTimeline>,
    duration: Duration,
    mode: WgcReadbackMode,
    label: &str,
) -> BenchStats {
    let mut stats = BenchStats {
        backend: label.to_string(),
        ..Default::default()
    };
    let mut cap = match WgcCapturer::new(hwnd, 0) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("WGC init error: {e}");
            stats.errors += 1;
            return stats;
        }
    };
    cap.set_readback_mode(mode);
    let mut rx = cap.subscribe_frame_arrived();
    let pool = FrameBufferPool::new(2);

    // Warmup: wait for a couple of real frames so WGC session settles.
    let warm_deadline = Instant::now() + Duration::from_millis(800);
    let mut warmed = 0;
    while Instant::now() < warm_deadline && warmed < 3 {
        if rx.has_changed().unwrap_or(false) {
            let _ = rx.borrow_and_update();
            if cap.capture_bgr_ex(&pool, true).is_ok() {
                warmed += 1;
            }
        } else {
            thread::yield_now();
        }
    }

    let mut last_id = 0u32;
    let start = Instant::now();
    while start.elapsed() < duration {
        if !rx.has_changed().unwrap_or(false) {
            std::hint::spin_loop();
            thread::yield_now();
            continue;
        }
        let _ = rx.borrow_and_update();

        let t0 = Instant::now();
        let res = cap.capture_bgr_ex(&pool, true);
        let t1 = Instant::now();
        let api_ms = t1.duration_since(t0).as_secs_f64() * 1000.0;
        let cap_done_ns = timeline.now_ns();
        stats.calls += 1;

        match res {
            Ok((w, h, buf, reused)) => {
                if reused {
                    stats.duplicate_frames += 1;
                    continue;
                }
                match decode_frame_id(buf.as_slice(), w, h, 3) {
                    DecodeResult::Ok(id) => {
                        if id == last_id {
                            stats.duplicate_frames += 1;
                        } else {
                            last_id = id;
                            stats.unique_frames += 1;
                            if let Some((t_sub, t_ret)) = timeline.lookup(id) {
                                let e2e_sub = cap_done_ns.saturating_sub(t_sub) as f64 / 1e6;
                                let e2e_ret = if t_ret > 0 {
                                    Some(cap_done_ns.saturating_sub(t_ret) as f64 / 1e6)
                                } else {
                                    None
                                };
                                let latest = timeline.latest_submitted_id.load(Ordering::Acquire);
                                let age = latest.wrapping_sub(id) as i32;
                                stats.samples.push(Sample {
                                    frame_id: id,
                                    e2e_submit_ms: e2e_sub,
                                    e2e_pres_ms: e2e_ret,
                                    api_ms,
                                    frame_age: age,
                                });
                            }
                        }
                    }
                    DecodeResult::Black => stats.black_frames += 1,
                    DecodeResult::Torn => stats.torn_frames += 1,
                    DecodeResult::Invalid(_, _, _) => stats.invalid_frames += 1,
                }
            }
            Err(bgi_capture::CaptureError::FrameNotReady) => {}
            Err(_) => stats.errors += 1,
        }
    }
    stats.duration_s = start.elapsed().as_secs_f64();
    println!("  [diag {:<11}] {}", label, cap.diagnostics_summary());
    stats
}

fn print_head_to_head(blt: &BenchStats, wgc: &BenchStats) {
    use std::collections::HashMap;
    let mut wgc_map: HashMap<u32, f64> = HashMap::with_capacity(wgc.samples.len());
    for s in &wgc.samples {
        wgc_map.entry(s.frame_id).or_insert(s.e2e_submit_ms);
    }
    let mut deltas = Vec::new();
    let mut wgc_wins = 0usize;
    let mut bitblt_wins = 0usize;
    for s in &blt.samples {
        if let Some(&wgc_ms) = wgc_map.get(&s.frame_id) {
            let delta = s.e2e_submit_ms - wgc_ms; // >0 means WGC was faster
            if delta > 0.0 {
                wgc_wins += 1;
            } else {
                bitblt_wins += 1;
            }
            deltas.push(delta);
        }
    }
    if deltas.is_empty() {
        println!("  [同帧对决] 无重叠 frame_id（可能是其中一方黑屏/卡住/漏帧）");
        return;
    }
    deltas.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = deltas.iter().sum::<f64>() / deltas.len() as f64;
    println!(
        "  [同帧对决] 共同抓到 {} 帧 | WGC 更快={} ({:.1}%) / BitBlt 更快={} ({:.1}%) | (BitBlt - WGC) avg={:+.2}ms p50={:+.2}ms p95={:+.2}ms (正值=WGC更低延迟)",
        deltas.len(),
        wgc_wins,
        wgc_wins as f64 * 100.0 / deltas.len() as f64,
        bitblt_wins,
        bitblt_wins as f64 * 100.0 / deltas.len() as f64,
        avg,
        pct(&deltas, 0.50),
        pct(&deltas, 0.95),
    );
}

fn print_render_summary(timeline: &SharedTimeline) {
    let mut intervals = timeline.present_intervals_us.lock().unwrap().clone();
    let mut calls = timeline.present_calls_us.lock().unwrap().clone();
    intervals.sort_by(|a, b| a.partial_cmp(b).unwrap());
    calls.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if !intervals.is_empty() {
        let avg_ms = intervals.iter().sum::<f64>() / intervals.len() as f64 / 1000.0;
        let fps = 1000.0 / avg_ms.max(0.001);
        println!(
            "  [渲染统计] 实际FPS={:.1} | 帧间隔 p50={:.2} p95={:.2} ms | Present()耗时 p50={:.2} p95={:.2} ms | occluded={}",
            fps,
            pct(&intervals, 0.50) / 1000.0,
            pct(&intervals, 0.95) / 1000.0,
            pct(&calls, 0.50) / 1000.0,
            pct(&calls, 0.95) / 1000.0,
            timeline.occluded_count.load(Ordering::Relaxed),
        );
    }
}

fn run_scenario(swap_mode: SwapMode, pacing: PacingMode) {
    println!();
    println!("==========================================================================================");
    println!("场景: {} | {}", swap_mode.label(), pacing.label);
    println!("==========================================================================================");

    let title = format!("BGI Latency Bench - {} - {}", swap_mode.short(), pacing.label);
    let hwnd = create_test_window(&title);
    let hwnd_raw = hwnd.0 as isize;
    pump_messages();

    let timeline = Arc::new(SharedTimeline::new());
    let (ready_tx, ready_rx) = mpsc::channel::<String>();

    let tl_render = timeline.clone();
    let render_handle = thread::Builder::new()
        .name("dx11-sim-render".to_string())
        .spawn(move || {
            let hwnd = HWND(hwnd_raw as *mut c_void);
            let (_dev, ctx, swap_chain, rtv, info) = init_d3d11_and_swapchain(hwnd, swap_mode);
            let _ = ready_tx.send(info);

            let mut frame_id: u32 = 1;
            let frame_period = pacing
                .target_fps
                .map(|fps| Duration::from_secs_f64(1.0 / fps as f64));
            let mut next_tick = Instant::now();
            let mut last_present_ret: Option<Instant> = None;

            while !tl_render.stop.load(Ordering::Acquire) {
                let color = encode_color(frame_id);
                unsafe {
                    ctx.ClearRenderTargetView(&rtv, &color);
                }

                let t_sub = Instant::now();
                tl_render.record_submit(frame_id);
                let hr = unsafe { swap_chain.Present(pacing.sync_interval, DXGI_PRESENT(0)) };
                let t_ret = Instant::now();
                tl_render.record_present_ret(frame_id);

                if hr.0 == 0x087A_0001 {
                    // DXGI_STATUS_OCCLUDED
                    tl_render.occluded_count.fetch_add(1, Ordering::Relaxed);
                }

                if let Some(prev) = last_present_ret {
                    tl_render
                        .present_intervals_us
                        .lock()
                        .unwrap()
                        .push(t_ret.duration_since(prev).as_secs_f64() * 1e6);
                }
                tl_render
                    .present_calls_us
                    .lock()
                    .unwrap()
                    .push(t_ret.duration_since(t_sub).as_secs_f64() * 1e6);
                last_present_ret = Some(t_ret);

                frame_id = frame_id.wrapping_add(1);
                if frame_id == 0 || frame_id > 65500 {
                    frame_id = 1;
                }

                if let Some(period) = frame_period {
                    next_tick += period;
                    let now = Instant::now();
                    if next_tick + period < now {
                        next_tick = now;
                    }
                    pace_until(next_tick);
                }
            }
        })
        .expect("spawn render thread failed");

    let info = ready_rx.recv().expect("render init failed");
    println!("  [SwapChain] {info}");

    // Pump messages and let window settle for 400ms
    let settle_end = Instant::now() + Duration::from_millis(400);
    while Instant::now() < settle_end {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }

    // 1. Solo BitBlt
    timeline.clear_render_stats();
    let tl = timeline.clone();
    let t_blt = thread::spawn(move || run_bitblt(hwnd_raw, tl, Duration::from_secs(3), "BitBlt(单独)"));
    while !t_blt.is_finished() {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }
    let blt_solo = t_blt.join().unwrap();
    blt_solo.print_summary();
    print_render_summary(&timeline);

    // 2. Solo WGC-Sync
    timeline.clear_render_stats();
    let tl = timeline.clone();
    let t_wgc = thread::spawn(move || {
        run_wgc(
            hwnd_raw,
            tl,
            Duration::from_secs(3),
            WgcReadbackMode::Sync,
            "WGC-Sync(单独)",
        )
    });
    while !t_wgc.is_finished() {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }
    let wgc_solo = t_wgc.join().unwrap();
    wgc_solo.print_summary();
    print_render_summary(&timeline);

    // 3. Solo WGC-PingPong
    timeline.clear_render_stats();
    let tl = timeline.clone();
    let t_wgc_pp = thread::spawn(move || {
        run_wgc(
            hwnd_raw,
            tl,
            Duration::from_secs(3),
            WgcReadbackMode::PingPong,
            "WGC-PP(单独)",
        )
    });
    while !t_wgc_pp.is_finished() {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }
    let wgc_pp_solo = t_wgc_pp.join().unwrap();
    wgc_pp_solo.print_summary();
    print_render_summary(&timeline);

    // 4. Side-by-side simultaneous: BitBlt + WGC-Sync
    println!("  --- 同台并行 (同时抓取同一窗口 4 秒) ---");
    timeline.clear_render_stats();
    let tl1 = timeline.clone();
    let tl2 = timeline.clone();
    let t_both_blt = thread::spawn(move || run_bitblt(hwnd_raw, tl1, Duration::from_secs(4), "BitBlt(同台)"));
    let t_both_wgc = thread::spawn(move || {
        run_wgc(
            hwnd_raw,
            tl2,
            Duration::from_secs(4),
            WgcReadbackMode::Sync,
            "WGC-Sync(同台)",
        )
    });
    while !t_both_blt.is_finished() || !t_both_wgc.is_finished() {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }
    let blt_both = t_both_blt.join().unwrap();
    let wgc_both = t_both_wgc.join().unwrap();
    blt_both.print_summary();
    wgc_both.print_summary();
    print_head_to_head(&blt_both, &wgc_both);
    print_render_summary(&timeline);

    timeline.stop.store(true, Ordering::Release);
    let _ = render_handle.join();
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    pump_messages();
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    println!("BitBlt vs WGC 同台延迟基准测试 (DX11 翻转模型 vs 非翻转模型, {WIN_W}x{WIN_H})");
    println!("提示: 请保持测试窗口在前台不要遮挡; 全部流程约 60 秒。");

    let pacings = [
        PacingMode {
            label: "60 FPS 限帧 (SyncInterval=0, 模拟原神锁60)",
            sync_interval: 0,
            target_fps: Some(60),
        },
        PacingMode {
            label: "原生 VSync (SyncInterval=1)",
            sync_interval: 1,
            target_fps: None,
        },
    ];

    for pacing in pacings {
        run_scenario(SwapMode::Blt, pacing);
        run_scenario(SwapMode::Flip, pacing);
    }

    println!();
    println!("测试完成。");
}
