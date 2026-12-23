//! 进阶同台延迟基准测试 v2：
//!   1. `BitBlt(desktop)`（GetDC(NULL) 桌面 DC）vs `BitBlt(hwnd)`（bgi-capture 现用）vs `WGC-Sync`
//!   2. 低延迟队列：`IDXGIDevice1::SetMaximumFrameLatency(1)` / `IDXGISwapChain2` Waitable Object
//!   3. 模拟游戏真实 ~6ms GPU 渲染负载（HLSL Compute Shader 实测校准），同时统计：
//!        - `帧开始→读完`（模拟输入采样→抓图读完）
//!        - `Present提交→读完`（纯 DWM + 抓图延迟）
//!        - `API耗时`（单次抓图 CPU/GPU 阻塞时长）
//!
//! 运行方式：
//!   cargo run --release -p bgi-capture --example capture_latency_bench_v2

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use bgi_capture::{BitBltCapturer, FrameBufferPool, PooledBuffer, WgcCapturer, WgcReadbackMode};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_UNORDERED_ACCESS, D3D11_BUFFER_DESC, D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_FLAG,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_QUERY_DESC, D3D11_QUERY_TIMESTAMP,
    D3D11_QUERY_TIMESTAMP_DISJOINT, D3D11_QUERY_DATA_TIMESTAMP_DISJOINT, D3D11_RESOURCE_MISC_FLAG,
    D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_UAV_DIMENSION_BUFFER,
    D3D11_UNORDERED_ACCESS_VIEW_DESC, D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT,
    D3D11_USAGE_IMMUTABLE, D3D11_BIND_CONSTANT_BUFFER, D3D11CreateDevice, ID3D11Buffer,
    ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11RenderTargetView,
    ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32_UINT, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT, DXGI_SWAP_EFFECT_DISCARD,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter1, IDXGIDevice,
    IDXGIDevice1, IDXGIFactory2, IDXGISwapChain1, IDXGISwapChain2,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HBITMAP, HDC, HGDIOBJ, MapWindowPoints,
    ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow,
    DispatchMessageW, GetClientRect, HWND_TOPMOST, IDC_ARROW, IsIconic, IsWindow, LoadCursorW,
    MSG, PM_REMOVE, PeekMessageW, RegisterClassW, SW_SHOW, SWP_SHOWWINDOW, SetWindowPos,
    ShowWindow, TranslateMessage, WM_DESTROY, WNDCLASSW, WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE,
};
use windows::core::{Interface, PCSTR, PCWSTR, w};

const WIN_W: u32 = 1920;
const WIN_H: u32 = 1080;
const RING_SIZE: usize = 4096;
const RING_MASK: usize = RING_SIZE - 1;
const CHECKSUM_XOR: u8 = 0xA5;

const GPU_LOAD_CS_HLSL: &str = r#"
cbuffer Params : register(b0) {
    uint iters;
    uint seed;
    uint2 pad;
};
RWBuffer<uint> outBuf : register(u0);

[numthreads(256, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID) {
    uint x = tid.x ^ seed;
    [loop]
    for (uint i = 0; i < iters; ++i) {
        x = x * 1664525u + 1013904223u;
        x ^= (x >> 13);
    }
    outBuf[tid.x] = x;
}
"#;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SwapMode {
    Blt,
    Flip,
}

#[derive(Debug, Clone, Copy)]
struct ScenarioCfg {
    title: &'static str,
    swap_mode: SwapMode,
    max_latency_1: bool,
    sync_interval: u32,
    target_fps: Option<u32>,
    target_gpu_ms: f64,
    test_hwnd_blt: bool,
}

struct SharedTimeline {
    epoch: Instant,
    /// (frame_id, frame_start_ns, submit_ns, present_ret_ns)
    ring: Vec<(AtomicU64, AtomicU64, AtomicU64, AtomicU64)>,
    latest_submitted_id: AtomicU32,
    present_intervals_us: Mutex<Vec<f64>>,
    present_calls_us: Mutex<Vec<f64>>,
    gpu_ms_samples: Mutex<Vec<f64>>,
    stop: AtomicBool,
}

impl SharedTimeline {
    fn new() -> Self {
        let mut ring = Vec::with_capacity(RING_SIZE);
        for _ in 0..RING_SIZE {
            ring.push((
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
                AtomicU64::new(0),
            ));
        }
        Self {
            epoch: Instant::now(),
            ring,
            latest_submitted_id: AtomicU32::new(0),
            present_intervals_us: Mutex::new(Vec::new()),
            present_calls_us: Mutex::new(Vec::new()),
            gpu_ms_samples: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        }
    }

    fn now_ns(&self) -> u64 {
        self.epoch.elapsed().as_nanos() as u64
    }

    fn record_submit(&self, frame_id: u32, frame_start_ns: u64) -> u64 {
        let t = self.now_ns();
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        slot.1.store(frame_start_ns, Ordering::Release);
        slot.2.store(t, Ordering::Release);
        slot.3.store(0, Ordering::Release);
        slot.0.store(frame_id as u64, Ordering::Release);
        self.latest_submitted_id.store(frame_id, Ordering::Release);
        t
    }

    fn record_present_ret(&self, frame_id: u32) -> u64 {
        let t = self.now_ns();
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        if slot.0.load(Ordering::Acquire) == frame_id as u64 {
            slot.3.store(t, Ordering::Release);
        }
        t
    }

    fn lookup(&self, frame_id: u32) -> Option<(u64, u64, u64)> {
        let slot = &self.ring[(frame_id as usize) & RING_MASK];
        if slot.0.load(Ordering::Acquire) != frame_id as u64 {
            return None;
        }
        Some((
            slot.1.load(Ordering::Acquire),
            slot.2.load(Ordering::Acquire),
            slot.3.load(Ordering::Acquire),
        ))
    }

    fn clear_render_stats(&self) {
        self.present_intervals_us.lock().unwrap().clear();
        self.present_calls_us.lock().unwrap().clear();
        self.gpu_ms_samples.lock().unwrap().clear();
    }
}

/// Desktop-DC (`GetDC(None)`) BitBlt capturer for client area apples-to-apples comparison.
struct DesktopBitBltCapturer {
    hwnd: HWND,
    width: i32,
    height: i32,
    hdc_screen: HDC,
    hdc_dest: HDC,
    hbitmap: HBITMAP,
    old_obj: HGDIOBJ,
    bits_ptr: *const u8,
}

unsafe impl Send for DesktopBitBltCapturer {}

impl DesktopBitBltCapturer {
    fn new(hwnd: isize) -> Result<Self, String> {
        let hwnd = HWND(hwnd as *mut _);
        unsafe {
            let mut r = RECT::default();
            GetClientRect(hwnd, &mut r).map_err(|e| format!("GetClientRect: {e}"))?;
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            let hdc_screen = GetDC(None);
            if hdc_screen.is_invalid() {
                return Err("GetDC(NULL) failed".into());
            }
            let hdc_dest = CreateCompatibleDC(Some(hdc_screen));
            if hdc_dest.is_invalid() {
                let _ = ReleaseDC(None, hdc_screen);
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: w,
                    biHeight: -h,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                bmiColors: [Default::default()],
            };
            let mut bits: *mut c_void = null_mut();
            let hbitmap = CreateDIBSection(Some(hdc_dest), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection: {e}"))?;
            let old_obj = SelectObject(hdc_dest, hbitmap.into());
            Ok(Self {
                hwnd,
                width: w,
                height: h,
                hdc_screen,
                hdc_dest,
                hbitmap,
                old_obj,
                bits_ptr: bits as *const u8,
            })
        }
    }

    fn capture(&mut self, pool: &FrameBufferPool) -> Result<(u32, u32, PooledBuffer), String> {
        unsafe {
            if !IsWindow(Some(self.hwnd)).as_bool() || IsIconic(self.hwnd).as_bool() {
                return Err("window invalid/minimized".into());
            }
            let mut pt = POINT { x: 0, y: 0 };
            let mut pts = [pt];
            MapWindowPoints(Some(self.hwnd), None, &mut pts);
            pt = pts[0];

            // Omit CAPTUREBLT for direct apples-to-apples comparison.
            BitBlt(
                self.hdc_dest,
                0,
                0,
                self.width,
                self.height,
                Some(self.hdc_screen),
                pt.x,
                pt.y,
                SRCCOPY,
            )
            .map_err(|e| format!("BitBlt(desktop): {e}"))?;

            let len = (self.width as usize) * (self.height as usize) * 4;
            let src = std::slice::from_raw_parts(self.bits_ptr, len);
            let out = pool.checkout_copy(src);
            Ok((self.width as u32, self.height as u32, out))
        }
    }
}

impl Drop for DesktopBitBltCapturer {
    fn drop(&mut self) {
        unsafe {
            if !self.old_obj.is_invalid() {
                let _ = SelectObject(self.hdc_dest, self.old_obj);
            }
            if !self.hbitmap.is_invalid() {
                let _ = DeleteObject(self.hbitmap.into());
            }
            if !self.hdc_dest.is_invalid() {
                let _ = DeleteDC(self.hdc_dest);
            }
            if !self.hdc_screen.is_invalid() {
                let _ = ReleaseDC(None, self.hdc_screen);
            }
        }
    }
}

struct GpuLoad {
    cs: ID3D11ComputeShader,
    uav: ID3D11UnorderedAccessView,
    cb: ID3D11Buffer,
    iters: u32,
    groups: u32,
    disjoint_q: ID3D11Query,
    start_q: ID3D11Query,
    end_q: ID3D11Query,
    query_inflight: bool,
}

impl GpuLoad {
    fn new(device: &ID3D11Device, ctx: &ID3D11DeviceContext, target_ms: f64) -> Self {
        unsafe {
            let mut blob: Option<ID3DBlob> = None;
            let mut err: Option<ID3DBlob> = None;
            let hr = D3DCompile(
                GPU_LOAD_CS_HLSL.as_ptr() as *const _,
                GPU_LOAD_CS_HLSL.len(),
                PCSTR::null(),
                None,
                None,
                windows::core::s!("main"),
                windows::core::s!("cs_5_0"),
                0,
                0,
                &mut blob,
                Some(&mut err),
            );
            if let Err(e) = hr {
                if let Some(eb) = err {
                    let s = std::slice::from_raw_parts(eb.GetBufferPointer() as *const u8, eb.GetBufferSize());
                    eprintln!("HLSL compile error: {}", String::from_utf8_lossy(s));
                }
                panic!("D3DCompile failed: {e}");
            }
            let blob = blob.unwrap();
            let bc = std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize());
            let mut cs: Option<ID3D11ComputeShader> = None;
            device.CreateComputeShader(bc, None, Some(&mut cs)).expect("CreateComputeShader");
            let cs = cs.unwrap();

            let groups = 256u32; // 256 * 256 = 65536 threads
            let elem_count = groups * 256;
            let buf_desc = D3D11_BUFFER_DESC {
                ByteWidth: elem_count * 4,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_FLAG(0).0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_FLAG(0).0 as u32,
                StructureByteStride: 0,
            };
            let mut out_buf: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&buf_desc, None, Some(&mut out_buf)).expect("CreateBuffer out");
            let out_buf = out_buf.unwrap();

            let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: elem_count,
                        Flags: 0,
                    },
                },
            };
            let mut uav: Option<ID3D11UnorderedAccessView> = None;
            device.CreateUnorderedAccessView(&out_buf, Some(&uav_desc), Some(&mut uav)).expect("CreateUAV");
            let uav = uav.unwrap();

            let init_cb: [u32; 4] = [1000, 1, 0, 0];
            let cb_desc = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
                StructureByteStride: 0,
            };
            let srd = D3D11_SUBRESOURCE_DATA {
                pSysMem: init_cb.as_ptr() as *const c_void,
                SysMemPitch: 0,
                SysMemSlicePitch: 0,
            };
            let mut cb: Option<ID3D11Buffer> = None;
            device.CreateBuffer(&cb_desc, Some(&srd), Some(&mut cb)).expect("CreateBuffer cb");
            let cb = cb.unwrap();

            let mut disjoint_q = None;
            let mut start_q = None;
            let mut end_q = None;
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_TIMESTAMP_DISJOINT, MiscFlags: 0 }, Some(&mut disjoint_q)).unwrap();
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_TIMESTAMP, MiscFlags: 0 }, Some(&mut start_q)).unwrap();
            device.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_TIMESTAMP, MiscFlags: 0 }, Some(&mut end_q)).unwrap();

            let mut gl = Self {
                cs,
                uav,
                cb,
                iters: 1000,
                groups,
                disjoint_q: disjoint_q.unwrap(),
                start_q: start_q.unwrap(),
                end_q: end_q.unwrap(),
                query_inflight: false,
            };

            if target_ms > 0.0 {
                gl.calibrate(device, ctx, target_ms);
            }
            gl
        }
    }

    fn set_iters(&mut self, device: &ID3D11Device, iters: u32) {
        self.iters = iters.max(1);
        let init_cb: [u32; 4] = [self.iters, 42, 0, 0];
        let cb_desc = D3D11_BUFFER_DESC {
            ByteWidth: 16,
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let srd = D3D11_SUBRESOURCE_DATA {
            pSysMem: init_cb.as_ptr() as *const c_void,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        let mut cb: Option<ID3D11Buffer> = None;
        unsafe {
            device.CreateBuffer(&cb_desc, Some(&srd), Some(&mut cb)).expect("CreateBuffer cb");
        }
        self.cb = cb.unwrap();
    }

    fn measure_once_sync(&mut self, ctx: &ID3D11DeviceContext) -> f64 {
        unsafe {
            ctx.Begin(&self.disjoint_q);
            ctx.End(&self.start_q);
            ctx.CSSetShader(&self.cs, None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.CSSetUnorderedAccessViews(0, 1, Some(&Some(self.uav.clone())), None);
            ctx.Dispatch(self.groups, 1, 1);
            ctx.End(&self.end_q);
            ctx.End(&self.disjoint_q);
            ctx.Flush();

            let mut dj = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
            loop {
                let _ = ctx.GetData(
                    &self.disjoint_q,
                    Some(&mut dj as *mut _ as *mut c_void),
                    size_of::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>() as u32,
                    0,
                );
                if dj.Frequency != 0 || dj.Disjoint.as_bool() {
                    break;
                }
                std::hint::spin_loop();
            }
            let mut t0 = u64::MAX;
            let mut t1 = u64::MAX;
            loop {
                let _ = ctx.GetData(&self.start_q, Some(&mut t0 as *mut _ as *mut c_void), 8, 0);
                if t0 != u64::MAX {
                    break;
                }
                std::hint::spin_loop();
            }
            loop {
                let _ = ctx.GetData(&self.end_q, Some(&mut t1 as *mut _ as *mut c_void), 8, 0);
                if t1 != u64::MAX {
                    break;
                }
                std::hint::spin_loop();
            }
            if dj.Disjoint.as_bool() || dj.Frequency == 0 {
                0.0
            } else {
                t1.saturating_sub(t0) as f64 * 1000.0 / dj.Frequency as f64
            }
        }
    }

    fn calibrate(&mut self, device: &ID3D11Device, ctx: &ID3D11DeviceContext, target_ms: f64) {
        // Warmup
        self.set_iters(device, 2000);
        let _ = self.measure_once_sync(ctx);
        let base_ms = self.measure_once_sync(ctx).max(0.05);
        let est = (2000.0 * target_ms / base_ms).round().clamp(100.0, 500_000.0) as u32;
        self.set_iters(device, est);
        let check1 = self.measure_once_sync(ctx).max(0.05);
        let refined = (est as f64 * target_ms / check1).round().clamp(100.0, 500_000.0) as u32;
        self.set_iters(device, refined);
    }

    fn dispatch(&mut self, ctx: &ID3D11DeviceContext, out_samples: &Mutex<Vec<f64>>) {
        unsafe {
            if self.query_inflight {
                let mut dj = D3D11_QUERY_DATA_TIMESTAMP_DISJOINT::default();
                let mut t0 = u64::MAX;
                let mut t1 = u64::MAX;
                let _ = ctx.GetData(&self.disjoint_q, Some(&mut dj as *mut _ as *mut c_void), size_of::<D3D11_QUERY_DATA_TIMESTAMP_DISJOINT>() as u32, 0);
                let _ = ctx.GetData(&self.start_q, Some(&mut t0 as *mut _ as *mut c_void), 8, 0);
                let _ = ctx.GetData(&self.end_q, Some(&mut t1 as *mut _ as *mut c_void), 8, 0);
                if (dj.Frequency != 0 || dj.Disjoint.as_bool()) && t0 != u64::MAX && t1 != u64::MAX {
                    if !dj.Disjoint.as_bool() && dj.Frequency > 0 {
                        let ms = t1.saturating_sub(t0) as f64 * 1000.0 / dj.Frequency as f64;
                        out_samples.lock().unwrap().push(ms);
                    }
                    self.query_inflight = false;
                }
            }

            let record = !self.query_inflight;
            if record {
                ctx.Begin(&self.disjoint_q);
                ctx.End(&self.start_q);
            }
            ctx.CSSetShader(&self.cs, None);
            ctx.CSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
            ctx.CSSetUnorderedAccessViews(0, 1, Some(&Some(self.uav.clone())), None);
            ctx.Dispatch(self.groups, 1, 1);
            if record {
                ctx.End(&self.end_q);
                ctx.End(&self.disjoint_q);
                self.query_inflight = true;
            }
        }
    }
}

#[derive(Debug, Clone)]
struct Sample {
    frame_id: u32,
    e2e_start_ms: f64,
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
    fn print_summary(&self, show_start: bool) {
        let uniq_fps = self.unique_frames as f64 / self.duration_s.max(0.001);
        let call_fps = self.calls as f64 / self.duration_s.max(0.001);
        if self.samples.is_empty() {
            println!(
                "  [{:<16}] 无有效帧! calls={} black={} inv={} torn={} err={}",
                self.backend, self.calls, self.black_frames, self.invalid_frames, self.torn_frames, self.errors
            );
            return;
        }
        let mut e2e_s: Vec<f64> = self.samples.iter().map(|s| s.e2e_start_ms).collect();
        let mut e2e: Vec<f64> = self.samples.iter().map(|s| s.e2e_submit_ms).collect();
        let mut e2e_ret: Vec<f64> = self.samples.iter().filter_map(|s| s.e2e_pres_ms).collect();
        let mut api: Vec<f64> = self.samples.iter().map(|s| s.api_ms).collect();
        let mut ages: Vec<f64> = self.samples.iter().map(|s| s.frame_age as f64).collect();
        e2e_s.sort_by(|a, b| a.partial_cmp(b).unwrap());
        e2e.sort_by(|a, b| a.partial_cmp(b).unwrap());
        e2e_ret.sort_by(|a, b| a.partial_cmp(b).unwrap());
        api.sort_by(|a, b| a.partial_cmp(b).unwrap());
        ages.sort_by(|a, b| a.partial_cmp(b).unwrap());

        if show_start {
            println!(
                "  [{:<16}] FPS={:>5.1} (调={:>5.1}) | 帧开始→读完 p50={:>5.2} p95={:>5.2} | Present提交→读完 p50={:>5.2} p95={:>5.2} ({:>5.2}~{:>5.2}) | API p50={:>4.2} p95={:>4.2} | 滞后={:>4.2} | 黑={}/错={}/撕={}/重={}",
                self.backend,
                uniq_fps,
                call_fps,
                pct(&e2e_s, 0.50),
                pct(&e2e_s, 0.95),
                pct(&e2e, 0.50),
                pct(&e2e, 0.95),
                pct(&e2e, 0.0),
                pct(&e2e, 1.0),
                pct(&api, 0.50),
                pct(&api, 0.95),
                ages.iter().sum::<f64>() / ages.len() as f64,
                self.black_frames,
                self.invalid_frames,
                self.torn_frames,
                self.duplicate_frames,
            );
        } else {
            println!(
                "  [{:<16}] FPS={:>5.1} (调={:>5.1}) | Present提交→读完 p50={:>5.2} p95={:>5.2} ({:>5.2}~{:>5.2}) | Pres返回→读完 p50={:>5.2} | API p50={:>4.2} p95={:>4.2} | 滞后={:>4.2} | 黑={}/错={}/撕={}/重={}",
                self.backend,
                uniq_fps,
                call_fps,
                pct(&e2e, 0.50),
                pct(&e2e, 0.95),
                pct(&e2e, 0.0),
                pct(&e2e, 1.0),
                if e2e_ret.is_empty() { -1.0 } else { pct(&e2e_ret, 0.50) },
                pct(&api, 0.50),
                pct(&api, 0.95),
                ages.iter().sum::<f64>() / ages.len() as f64,
                self.black_frames,
                self.invalid_frames,
                self.torn_frames,
                self.duplicate_frames,
            );
        }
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
    Invalid,
}

fn decode_pixel(buf: &[u8], w: u32, _h: u32, bpp: usize, x: u32, y: u32) -> Option<(u8, u8, u8)> {
    let off = ((y as usize) * (w as usize) + (x as usize)) * bpp;
    if off + 3 > buf.len() {
        return None;
    }
    Some((buf[off], buf[off + 1], buf[off + 2]))
}

fn decode_frame_id(buf: &[u8], w: u32, h: u32, bpp: usize) -> DecodeResult {
    let pts = [(16, 16), (w - 16, 16), (16, h - 16), (w - 16, h - 16), (w / 2, h / 2)];
    let Some(first) = decode_pixel(buf, w, h, bpp, pts[0].0, pts[0].1) else {
        return DecodeResult::Invalid;
    };
    for &(x, y) in &pts[1..] {
        if decode_pixel(buf, w, h, bpp, x, y) != Some(first) {
            return DecodeResult::Torn;
        }
    }
    let (b, g, r) = first;
    if b == 0 && g == 0 && r == 0 {
        return DecodeResult::Black;
    }
    if b != (r ^ CHECKSUM_XOR) {
        return DecodeResult::Invalid;
    }
    let id = (r as u32) | ((g as u32) << 8);
    if id == 0 { DecodeResult::Black } else { DecodeResult::Ok(id) }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_test_window(title: &str) -> HWND {
    unsafe {
        let hinstance: HINSTANCE = GetModuleHandleW(None).unwrap().into();
        let class_name = w!("BgiCaptureLatencyBenchV2Wnd");
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            hInstance: hinstance,
            lpszClassName: class_name,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let style = WS_OVERLAPPEDWINDOW | WS_VISIBLE;
        let ex_style = WS_EX_APPWINDOW;
        let mut rect = RECT { left: 0, top: 0, right: WIN_W as i32, bottom: WIN_H as i32 };
        let _ = AdjustWindowRectEx(&mut rect, style, false, ex_style);
        let win_w = rect.right - rect.left;
        let win_h = rect.bottom - rect.top;

        let wide_title: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
        let hwnd = CreateWindowExW(
            ex_style,
            class_name,
            PCWSTR(wide_title.as_ptr()),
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
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 120, 80, win_w, win_h, SWP_SHOWWINDOW);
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

fn init_d3d11(
    hwnd: HWND,
    cfg: ScenarioCfg,
) -> (
    ID3D11Device,
    ID3D11DeviceContext,
    IDXGISwapChain1,
    ID3D11RenderTargetView,
    Option<HANDLE>,
    Option<GpuLoad>,
    String,
) {
    unsafe {
        let fl = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        let mut dev = None;
        let mut ctx = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&fl),
            D3D11_SDK_VERSION,
            Some(&mut dev),
            None,
            Some(&mut ctx),
        )
        .expect("D3D11CreateDevice");
        let dev = dev.unwrap();
        let ctx = ctx.unwrap();

        let dxgi_dev: IDXGIDevice = dev.cast().unwrap();
        if cfg.max_latency_1 && cfg.swap_mode == SwapMode::Blt {
            if let Ok(d1) = dev.cast::<IDXGIDevice1>() {
                let _ = d1.SetMaximumFrameLatency(1);
            }
        }
        let adapter: IDXGIAdapter1 = dxgi_dev.GetAdapter().unwrap().cast().unwrap();
        let factory: IDXGIFactory2 = adapter.GetParent().unwrap();
        let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);

        let use_waitable = cfg.swap_mode == SwapMode::Flip && cfg.max_latency_1;
        let flags = if use_waitable {
            DXGI_SWAP_CHAIN_FLAG_FRAME_LATENCY_WAITABLE_OBJECT.0 as u32
        } else {
            0
        };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: WIN_W,
            Height: WIN_H,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: match cfg.swap_mode {
                SwapMode::Blt => 1,
                SwapMode::Flip => 2,
            },
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: match cfg.swap_mode {
                SwapMode::Blt => DXGI_SWAP_EFFECT_DISCARD,
                SwapMode::Flip => DXGI_SWAP_EFFECT_FLIP_DISCARD,
            },
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: flags,
        };
        let sc = factory.CreateSwapChainForHwnd(&dev, hwnd, &desc, None, None).expect("CreateSwapChainForHwnd");
        let mut waitable: Option<HANDLE> = None;
        if use_waitable {
            let sc2: IDXGISwapChain2 = sc.cast().unwrap();
            sc2.SetMaximumFrameLatency(1).expect("SetMaximumFrameLatency(1)");
            waitable = Some(sc2.GetFrameLatencyWaitableObject());
        }

        let back: ID3D11Texture2D = sc.GetBuffer(0).unwrap();
        let mut rtv = None;
        dev.CreateRenderTargetView(&back, None, Some(&mut rtv)).unwrap();
        let rtv = rtv.unwrap();

        let gpu_load = if cfg.target_gpu_ms > 0.0 {
            Some(GpuLoad::new(&dev, &ctx, cfg.target_gpu_ms))
        } else {
            None
        };
        let info = format!(
            "SwapEffect={:?}, Buf={}, waitable={}, max_lat_1={}, gpu_iters={}",
            sc.GetDesc1().unwrap().SwapEffect,
            sc.GetDesc1().unwrap().BufferCount,
            waitable.is_some(),
            cfg.max_latency_1,
            gpu_load.as_ref().map(|g| g.iters).unwrap_or(0),
        );
        (dev, ctx, sc, rtv, waitable, gpu_load, info)
    }
}

fn run_bitblt_hwnd(hwnd: isize, tl: Arc<SharedTimeline>, dur: Duration, label: &str) -> BenchStats {
    let mut stats = BenchStats { backend: label.to_string(), ..Default::default() };
    let mut cap = BitBltCapturer::new(hwnd).expect("BitBlt hwnd init");
    let pool = FrameBufferPool::new(2);
    let _ = cap.capture(&pool);
    let mut last_id = 0u32;
    let start = Instant::now();
    while start.elapsed() < dur {
        let t0 = Instant::now();
        let res = cap.capture(&pool);
        let api_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let done_ns = tl.now_ns();
        stats.calls += 1;
        match res {
            Ok((w, h, buf)) => record_decode(&mut stats, &tl, &mut last_id, buf.as_slice(), w, h, 4, done_ns, api_ms),
            Err(_) => stats.errors += 1,
        }
        thread::yield_now();
    }
    stats.duration_s = start.elapsed().as_secs_f64();
    stats
}

fn run_bitblt_desktop(hwnd: isize, tl: Arc<SharedTimeline>, dur: Duration, label: &str) -> BenchStats {
    let mut stats = BenchStats { backend: label.to_string(), ..Default::default() };
    let mut cap = DesktopBitBltCapturer::new(hwnd).expect("BitBlt desktop init");
    let pool = FrameBufferPool::new(2);
    let _ = cap.capture(&pool);
    let mut last_id = 0u32;
    let start = Instant::now();
    while start.elapsed() < dur {
        let t0 = Instant::now();
        let res = cap.capture(&pool);
        let api_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let done_ns = tl.now_ns();
        stats.calls += 1;
        match res {
            Ok((w, h, buf)) => record_decode(&mut stats, &tl, &mut last_id, buf.as_slice(), w, h, 4, done_ns, api_ms),
            Err(_) => stats.errors += 1,
        }
        thread::yield_now();
    }
    stats.duration_s = start.elapsed().as_secs_f64();
    stats
}

fn run_wgc(hwnd: isize, tl: Arc<SharedTimeline>, dur: Duration, label: &str) -> BenchStats {
    let mut stats = BenchStats { backend: label.to_string(), ..Default::default() };
    let mut cap = WgcCapturer::new(hwnd, 0).expect("WGC init");
    cap.set_readback_mode(WgcReadbackMode::Sync);
    let mut rx = cap.subscribe_frame_arrived();
    let pool = FrameBufferPool::new(2);

    let wd = Instant::now() + Duration::from_millis(800);
    let mut warmed = 0;
    while Instant::now() < wd && warmed < 3 {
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
    while start.elapsed() < dur {
        if !rx.has_changed().unwrap_or(false) {
            std::hint::spin_loop();
            thread::yield_now();
            continue;
        }
        let _ = rx.borrow_and_update();
        let t0 = Instant::now();
        let res = cap.capture_bgr_ex(&pool, true);
        let api_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let done_ns = tl.now_ns();
        stats.calls += 1;
        match res {
            Ok((w, h, buf, reused)) => {
                if reused {
                    stats.duplicate_frames += 1;
                } else {
                    record_decode(&mut stats, &tl, &mut last_id, buf.as_slice(), w, h, 3, done_ns, api_ms);
                }
            }
            Err(bgi_capture::CaptureError::FrameNotReady) => {}
            Err(_) => stats.errors += 1,
        }
    }
    stats.duration_s = start.elapsed().as_secs_f64();
    stats
}

fn record_decode(
    stats: &mut BenchStats,
    tl: &SharedTimeline,
    last_id: &mut u32,
    buf: &[u8],
    w: u32,
    h: u32,
    bpp: usize,
    done_ns: u64,
    api_ms: f64,
) {
    match decode_frame_id(buf, w, h, bpp) {
        DecodeResult::Ok(id) => {
            if id == *last_id {
                stats.duplicate_frames += 1;
            } else {
                *last_id = id;
                stats.unique_frames += 1;
                if let Some((t_start, t_sub, t_ret)) = tl.lookup(id) {
                    let latest = tl.latest_submitted_id.load(Ordering::Acquire);
                    stats.samples.push(Sample {
                        frame_id: id,
                        e2e_start_ms: done_ns.saturating_sub(t_start) as f64 / 1e6,
                        e2e_submit_ms: done_ns.saturating_sub(t_sub) as f64 / 1e6,
                        e2e_pres_ms: if t_ret > 0 { Some(done_ns.saturating_sub(t_ret) as f64 / 1e6) } else { None },
                        api_ms,
                        frame_age: latest.wrapping_sub(id) as i32,
                    });
                }
            }
        }
        DecodeResult::Black => stats.black_frames += 1,
        DecodeResult::Torn => stats.torn_frames += 1,
        DecodeResult::Invalid => stats.invalid_frames += 1,
    }
}

fn print_head_to_head(a: &BenchStats, b: &BenchStats, name_a: &str, name_b: &str) {
    let mut b_map: HashMap<u32, f64> = HashMap::with_capacity(b.samples.len());
    for s in &b.samples {
        b_map.entry(s.frame_id).or_insert(s.e2e_submit_ms);
    }
    let mut deltas = Vec::new();
    let mut b_wins = 0usize;
    let mut a_wins = 0usize;
    for s in &a.samples {
        if let Some(&b_ms) = b_map.get(&s.frame_id) {
            let d = s.e2e_submit_ms - b_ms; // >0 means B (WGC) faster
            if d > 0.0 {
                b_wins += 1;
            } else {
                a_wins += 1;
            }
            deltas.push(d);
        }
    }
    if deltas.is_empty() {
        println!("  [同帧对决] 无重叠帧");
        return;
    }
    deltas.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let avg = deltas.iter().sum::<f64>() / deltas.len() as f64;
    println!(
        "  [同帧对决] 重叠 {} 帧 | {}更快={} ({:.1}%) / {}更快={} ({:.1}%) | ({}-{}) avg={:+.2}ms p50={:+.2}ms p95={:+.2}ms",
        deltas.len(),
        name_b, b_wins, b_wins as f64 * 100.0 / deltas.len() as f64,
        name_a, a_wins, a_wins as f64 * 100.0 / deltas.len() as f64,
        name_a, name_b, avg, pct(&deltas, 0.50), pct(&deltas, 0.95),
    );
}

fn print_render_summary(tl: &SharedTimeline) {
    let mut iv = tl.present_intervals_us.lock().unwrap().clone();
    let mut pc = tl.present_calls_us.lock().unwrap().clone();
    let mut gm = tl.gpu_ms_samples.lock().unwrap().clone();
    iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    pc.sort_by(|a, b| a.partial_cmp(b).unwrap());
    gm.sort_by(|a, b| a.partial_cmp(b).unwrap());
    if !iv.is_empty() {
        let fps = 1e6 / (iv.iter().sum::<f64>() / iv.len() as f64).max(1.0);
        let gpu_desc = if gm.is_empty() {
            String::new()
        } else {
            format!(" | GPU耗时 p50={:.2} p95={:.2} ms", pct(&gm, 0.50), pct(&gm, 0.95))
        };
        println!(
            "  [渲染] 实际FPS={:.1} | 帧间隔 p50={:.2} p95={:.2} ms | Present p50={:.2} p95={:.2} ms{}",
            fps,
            pct(&iv, 0.50) / 1000.0,
            pct(&iv, 0.95) / 1000.0,
            pct(&pc, 0.50) / 1000.0,
            pct(&pc, 0.95) / 1000.0,
            gpu_desc,
        );
    }
}

fn run_scenario(cfg: ScenarioCfg) {
    println!();
    println!("==========================================================================================");
    println!("场景: {}", cfg.title);
    println!("==========================================================================================");
    let hwnd = create_test_window(cfg.title);
    let hwnd_raw = hwnd.0 as isize;
    pump_messages();

    let tl = Arc::new(SharedTimeline::new());
    let (ready_tx, ready_rx) = mpsc::channel::<String>();
    let tl_r = tl.clone();

    let render_handle = thread::spawn(move || {
        let hwnd = HWND(hwnd_raw as *mut c_void);
        let (_dev, ctx, sc, rtv, waitable, mut gpu_load, info) = init_d3d11(hwnd, cfg);
        let _ = ready_tx.send(info);

        let mut frame_id = 1u32;
        let period = cfg.target_fps.map(|f| Duration::from_secs_f64(1.0 / f as f64));
        let mut next_tick = Instant::now();
        let mut last_ret: Option<Instant> = None;

        while !tl_r.stop.load(Ordering::Acquire) {
            if let Some(wh) = waitable {
                unsafe {
                    let _ = WaitForSingleObject(wh, 100);
                }
            }
            let frame_start_ns = tl_r.now_ns();
            if let Some(gl) = gpu_load.as_mut() {
                gl.dispatch(&ctx, &tl_r.gpu_ms_samples);
            }
            let color = encode_color(frame_id);
            unsafe {
                ctx.ClearRenderTargetView(&rtv, &color);
            }
            let t_sub = Instant::now();
            tl_r.record_submit(frame_id, frame_start_ns);
            let _ = unsafe { sc.Present(cfg.sync_interval, DXGI_PRESENT(0)) };
            let t_ret = Instant::now();
            tl_r.record_present_ret(frame_id);

            if let Some(prev) = last_ret {
                tl_r.present_intervals_us.lock().unwrap().push(t_ret.duration_since(prev).as_secs_f64() * 1e6);
            }
            tl_r.present_calls_us.lock().unwrap().push(t_ret.duration_since(t_sub).as_secs_f64() * 1e6);
            last_ret = Some(t_ret);

            frame_id = frame_id.wrapping_add(1);
            if frame_id == 0 || frame_id > 65500 {
                frame_id = 1;
            }
            if let Some(p) = period {
                next_tick += p;
                let now = Instant::now();
                if next_tick + p < now {
                    next_tick = now;
                }
                pace_until(next_tick);
            }
        }
        if let Some(wh) = waitable {
            unsafe {
                let _ = CloseHandle(wh);
            }
        }
    });

    let info = ready_rx.recv().unwrap();
    println!("  [DX11] {info}");
    let show_start = cfg.target_gpu_ms > 0.0;

    let settle = Instant::now() + Duration::from_millis(400);
    while Instant::now() < settle {
        pump_messages();
        thread::sleep(Duration::from_millis(16));
    }

    if cfg.test_hwnd_blt {
        tl.clear_render_stats();
        let t = tl.clone();
        let h = thread::spawn(move || run_bitblt_hwnd(hwnd_raw, t, Duration::from_secs(3), "BitBlt-hwnd(独)"));
        while !h.is_finished() { pump_messages(); thread::sleep(Duration::from_millis(16)); }
        h.join().unwrap().print_summary(show_start);
    }

    tl.clear_render_stats();
    let t = tl.clone();
    let h = thread::spawn(move || run_bitblt_desktop(hwnd_raw, t, Duration::from_secs(3), "BitBlt-桌面(独)"));
    while !h.is_finished() { pump_messages(); thread::sleep(Duration::from_millis(16)); }
    h.join().unwrap().print_summary(show_start);

    tl.clear_render_stats();
    let t = tl.clone();
    let h = thread::spawn(move || run_wgc(hwnd_raw, t, Duration::from_secs(3), "WGC-Sync(独)"));
    while !h.is_finished() { pump_messages(); thread::sleep(Duration::from_millis(16)); }
    h.join().unwrap().print_summary(show_start);
    print_render_summary(&tl);

    println!("  --- 同台并行: BitBlt-桌面 vs WGC-Sync (4s) ---");
    tl.clear_render_stats();
    let t1 = tl.clone();
    let t2 = tl.clone();
    let h1 = thread::spawn(move || run_bitblt_desktop(hwnd_raw, t1, Duration::from_secs(4), "BitBlt-桌面(同)"));
    let h2 = thread::spawn(move || run_wgc(hwnd_raw, t2, Duration::from_secs(4), "WGC-Sync(同)"));
    while !h1.is_finished() || !h2.is_finished() { pump_messages(); thread::sleep(Duration::from_millis(16)); }
    let s1 = h1.join().unwrap();
    let s2 = h2.join().unwrap();
    s1.print_summary(show_start);
    s2.print_summary(show_start);
    print_head_to_head(&s1, &s2, "BitBlt-桌面", "WGC-Sync");
    print_render_summary(&tl);

    tl.stop.store(true, Ordering::Release);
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
    println!("BitBlt(hwnd / 桌面DC) vs WGC-Sync 进阶基准测试 v2 ({WIN_W}x{WIN_H})");

    let scenarios = [
        ScenarioCfg {
            title: "1. BLT | 60 FPS 限帧 | 无负载 (桌面DC对照)",
            swap_mode: SwapMode::Blt,
            max_latency_1: false,
            sync_interval: 0,
            target_fps: Some(60),
            target_gpu_ms: 0.0,
            test_hwnd_blt: true,
        },
        ScenarioCfg {
            title: "2. FLIP | 60 FPS 限帧 | 无负载 (桌面DC对照)",
            swap_mode: SwapMode::Flip,
            max_latency_1: false,
            sync_interval: 0,
            target_fps: Some(60),
            target_gpu_ms: 0.0,
            test_hwnd_blt: false,
        },
        ScenarioCfg {
            title: "3. BLT | 120Hz VSync | MaxFrameLatency=1",
            swap_mode: SwapMode::Blt,
            max_latency_1: true,
            sync_interval: 1,
            target_fps: None,
            target_gpu_ms: 0.0,
            test_hwnd_blt: true,
        },
        ScenarioCfg {
            title: "4. FLIP | 120Hz VSync | Waitable MaxFrameLatency=1",
            swap_mode: SwapMode::Flip,
            max_latency_1: true,
            sync_interval: 1,
            target_fps: None,
            target_gpu_ms: 0.0,
            test_hwnd_blt: false,
        },
        ScenarioCfg {
            title: "5. BLT | 60 FPS 限帧 | 模拟 6ms GPU 渲染负载",
            swap_mode: SwapMode::Blt,
            max_latency_1: true,
            sync_interval: 0,
            target_fps: Some(60),
            target_gpu_ms: 6.0,
            test_hwnd_blt: true,
        },
        ScenarioCfg {
            title: "6. FLIP | 60 FPS 限帧 | Waitable MaxLatency=1 | 模拟 6ms GPU 渲染负载",
            swap_mode: SwapMode::Flip,
            max_latency_1: true,
            sync_interval: 0,
            target_fps: Some(60),
            target_gpu_ms: 6.0,
            test_hwnd_blt: false,
        },
    ];

    for sc in scenarios {
        run_scenario(sc);
    }
    println!();
    println!("v2 测试完成。");
}
