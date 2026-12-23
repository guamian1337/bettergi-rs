use std::sync::Arc;
use std::time::{Duration, Instant};

use bgi_capture::{CapturedFrame, CapturerBackend, FrameBufferPool, frame_to_preview};
use bgi_control::{CaptureMode, CoreEndpoint, LogLevel, UiSnapshot};

pub(crate) type ActiveCapturer = Option<(isize, CaptureMode, CapturerBackend)>;

pub(crate) struct CapturePaceState {
    window_start: Instant,
    window_frames: u64,
    pub(crate) last_stats_publish: Instant,
    pub(crate) window_minimized: bool,
}

impl CapturePaceState {
    pub(crate) fn new() -> Self {
        let now = Instant::now();
        Self {
            window_start: now,
            window_frames: 0,
            last_stats_publish: now,
            window_minimized: false,
        }
    }

    pub(crate) fn reset(&mut self) {
        let now = Instant::now();
        self.window_start = now;
        self.window_frames = 0;
        self.last_stats_publish = now;
        self.window_minimized = false;
    }
}

pub(crate) fn close_capturer(capturer: &mut ActiveCapturer, core: &CoreEndpoint) {
    if let Some((_, _, backend)) = capturer.take()
        && let Some(diag) = backend.diagnostics()
    {
        core.emit_log(LogLevel::Info, "Capture", format!("会话关闭: {diag}"));
    }
}

pub(crate) fn release_idle_capturer(
    snapshot: &UiSnapshot,
    capturer: &mut ActiveCapturer,
    core: &CoreEndpoint,
) {
    if !snapshot.preview_enabled
        && !snapshot.capturer_active
        && !snapshot.task_state.is_task_active()
    {
        close_capturer(capturer, core);
    }
}

pub(crate) fn desired_wgc_interval_ms(snapshot: &UiSnapshot) -> u32 {
    let preview_ms = (1000 / snapshot.config.preview_fps.clamp(1, 60)).max(16);
    if snapshot.task_state.is_task_active() {
        16
    } else if (snapshot.triggers_active || snapshot.config.skill_cd.enabled)
        && snapshot.capturer_active
    {
        preview_ms.min(50)
    } else {
        preview_ms
    }
}

pub(crate) fn sync_capturer_interval(
    snapshot: &UiSnapshot,
    capturer: &mut ActiveCapturer,
    core: &CoreEndpoint,
) {
    let interval_ms = desired_wgc_interval_ms(snapshot);
    let reopen = capturer
        .as_ref()
        .is_some_and(|(_, _, backend)| backend.needs_reopen_for_interval(interval_ms));
    if reopen {
        close_capturer(capturer, core);
    } else if let Some((_, _, backend)) = capturer.as_ref() {
        backend.set_min_update_interval_ms(interval_ms);
        backend.set_wgc_readback_mode(bgi_capture::WgcReadbackMode::parse(
            &snapshot.config.wgc_readback_mode,
        ));
    }
}

fn ensure_capturer<'a>(
    snapshot: &UiSnapshot,
    capturer: &'a mut ActiveCapturer,
    core: &CoreEndpoint,
) -> Result<&'a mut CapturerBackend, String> {
    let Some(win) = &snapshot.selected_window else {
        return Err("尚未选择目标窗口".to_string());
    };
    let mode = snapshot.config.capture_mode;

    let need_reopen = match capturer {
        Some((h, m, _)) => *h != win.hwnd || *m != mode,
        None => true,
    };

    if need_reopen {
        close_capturer(capturer, core);
        let interval_ms = desired_wgc_interval_ms(snapshot);
        let backend =
            CapturerBackend::open(win.hwnd, mode, interval_ms).map_err(|e| e.to_string())?;
        backend.set_wgc_readback_mode(bgi_capture::WgcReadbackMode::parse(
            &snapshot.config.wgc_readback_mode,
        ));
        if let Some(diag) = backend.diagnostics() {
            core.emit_log(LogLevel::Info, "Capture", format!("会话启动: {diag}"));
        }
        *capturer = Some((win.hwnd, mode, backend));
    }

    Ok(&mut capturer.as_mut().unwrap().2)
}

pub(crate) fn is_event_delivery_mode(snapshot: &UiSnapshot) -> bool {
    bgi_capture::CaptureDeliveryMode::parse(&snapshot.config.capture_delivery_mode)
        == bgi_capture::CaptureDeliveryMode::Event
}

pub(crate) fn subscribe_wgc_frame_arrived(
    capturer: &ActiveCapturer,
) -> Option<tokio::sync::watch::Receiver<u64>> {
    capturer
        .as_ref()
        .and_then(|(_, _, backend)| backend.subscribe_frame_arrived())
}

pub(crate) fn capture_raw_frame(
    snapshot: &UiSnapshot,
    capturer: &mut ActiveCapturer,
    pool: &FrameBufferPool,
    core: &CoreEndpoint,
) -> Result<Option<CapturedFrame>, String> {
    let bypass = snapshot.task_state.is_task_active();
    let backend = ensure_capturer(snapshot, capturer, core)?;
    match backend.capture_ex(pool, bypass) {
        Ok(res) => Ok(Some(res)),
        Err(bgi_capture::CaptureError::FrameNotReady) => Ok(None),
        Err(e) => {
            close_capturer(capturer, core);
            Err(e.to_string())
        }
    }
}

fn record_capture_stats(
    snapshot: &mut UiSnapshot,
    pace: &mut CapturePaceState,
    sw: u32,
    sh: u32,
    capture_ms: f32,
) {
    pace.window_frames += 1;
    let elapsed = pace.window_start.elapsed();
    if elapsed >= Duration::from_millis(500) {
        snapshot.capture_stats.measured_fps = (pace.window_frames as f32) / elapsed.as_secs_f32();
        pace.window_start = Instant::now();
        pace.window_frames = 0;
    }
    snapshot.capture_stats.captured_frames += 1;
    snapshot.capture_stats.source_width = sw;
    snapshot.capture_stats.source_height = sh;
    snapshot.capture_stats.last_capture_ms = capture_ms;
}

pub(crate) fn capture_frame(
    snapshot: &mut UiSnapshot,
    capturer: &mut ActiveCapturer,
    pool: &FrameBufferPool,
    frame_seq: &mut u64,
    pace: &mut CapturePaceState,
    core: &CoreEndpoint,
) -> Result<Option<(u64, CapturedFrame)>, String> {
    let started = Instant::now();
    let Some(frame) = capture_raw_frame(snapshot, capturer, pool, core)? else {
        return Ok(None);
    };
    if !frame.reused {
        let capture_ms = started.elapsed().as_secs_f32() * 1000.0;
        record_capture_stats(snapshot, pace, frame.width, frame.height, capture_ms);
        *frame_seq += 1;
    }
    Ok(Some((*frame_seq, frame)))
}

pub(crate) fn capture_frame_view(
    snapshot: &mut UiSnapshot,
    capturer: &mut ActiveCapturer,
    pool: &FrameBufferPool,
    frame_seq: &mut u64,
    pace: &mut CapturePaceState,
    core: &CoreEndpoint,
    rois: Option<&[bgi_capture::RoiRect]>,
) -> Result<Option<(u64, bgi_capture::FrameView, bool)>, String> {
    let started = Instant::now();
    if let Some(list) = rois.filter(|r| !r.is_empty()) {
        let backend = ensure_capturer(snapshot, capturer, core)?;
        let mut view = match backend.capture_rois(pool, list) {
            Ok(v) => v,
            Err(bgi_capture::CaptureError::FrameNotReady) => return Ok(None),
            Err(e) => {
                close_capturer(capturer, core);
                return Err(e.to_string());
            }
        };
        let capture_ms = started.elapsed().as_secs_f32() * 1000.0;
        record_capture_stats(snapshot, pace, view.full_width, view.full_height, capture_ms);
        *frame_seq += 1;
        view.seq = *frame_seq;
        return Ok(Some((*frame_seq, view, false)));
    }
    let bypass = snapshot.task_state.is_task_active();
    let backend = ensure_capturer(snapshot, capturer, core)?;
    let frame = match backend.capture_ex(pool, bypass) {
        Ok(f) => f,
        Err(bgi_capture::CaptureError::FrameNotReady) => return Ok(None),
        Err(e) => {
            close_capturer(capturer, core);
            return Err(e.to_string());
        }
    };
    let reused = frame.reused;
    if !reused {
        let capture_ms = started.elapsed().as_secs_f32() * 1000.0;
        record_capture_stats(snapshot, pace, frame.width, frame.height, capture_ms);
        *frame_seq += 1;
    }
    let seq = *frame_seq;
    let view = bgi_capture::FrameView::from_full_frame(
        seq,
        0,
        frame.width,
        frame.height,
        frame.format,
        frame.data,
    );
    Ok(Some((seq, view, reused)))
}

pub(crate) fn full_frame_view_to_preview(
    view: &bgi_capture::FrameView,
    max_w: u32,
    max_h: u32,
    capture_ms: f32,
) -> Option<bgi_capture::FramePreview> {
    let pixels = view.as_full_slice()?;
    let src_w = view.full_width;
    let src_h = view.full_height;
    if !view.format.is_bgr24() {
        return Some(bgi_capture::bgra_to_preview(
            view.seq, src_w, src_h, pixels, max_w, max_h, capture_ms,
        ));
    }
    let bpp = 3usize;
    if src_w == 0 || src_h == 0 || pixels.len() < (src_w as usize) * (src_h as usize) * bpp {
        return Some(bgi_capture::FramePreview {
            seq: view.seq,
            width: 1,
            height: 1,
            source_width: src_w,
            source_height: src_h,
            capture_ms,
            rgba: vec![0, 0, 0, 255],
        });
    }
    let scale = ((max_w as f32) / (src_w as f32))
        .min((max_h as f32) / (src_h as f32))
        .min(1.0);
    let dst_w = ((src_w as f32) * scale).round().max(1.0) as u32;
    let dst_h = ((src_h as f32) * scale).round().max(1.0) as u32;
    let sx_lut: Vec<usize> = (0..dst_w)
        .map(|dx| {
            (((dx as u64) * (src_w as u64) / (dst_w as u64)).min((src_w - 1) as u64) as usize) * bpp
        })
        .collect();
    let src_stride = (src_w as usize) * bpp;
    let mut rgba = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];
    for dy in 0..dst_h {
        let sy = ((dy as u64) * (src_h as u64) / (dst_h as u64)).min((src_h - 1) as u64) as usize;
        let src_row = &pixels[sy * src_stride..(sy + 1) * src_stride];
        let dst_row = &mut rgba[(dy as usize) * (dst_w as usize) * 4..(dy as usize + 1) * (dst_w as usize) * 4];
        for (dx, &sx) in sx_lut.iter().enumerate() {
            let di = dx * 4;
            dst_row[di] = src_row[sx + 2];
            dst_row[di + 1] = src_row[sx + 1];
            dst_row[di + 2] = src_row[sx];
            dst_row[di + 3] = 255;
        }
    }
    Some(bgi_capture::FramePreview {
        seq: view.seq,
        width: dst_w,
        height: dst_h,
        source_width: src_w,
        source_height: src_h,
        capture_ms,
        rgba,
    })
}

pub(crate) fn capture_once(
    snapshot: &mut UiSnapshot,
    capturer: &mut ActiveCapturer,
    pool: &FrameBufferPool,
    frame_seq: &mut u64,
    pace: &mut CapturePaceState,
    core: &CoreEndpoint,
) -> Result<(), String> {
    let Some((seq, frame)) = capture_frame(snapshot, capturer, pool, frame_seq, pace, core)? else {
        return Ok(());
    };
    let capture_ms = snapshot.capture_stats.last_capture_ms;
    if snapshot.config.capture_only_no_render {
        drop(frame);
    } else {
        let preview = frame_to_preview(seq, &frame, 960, 540, capture_ms);
        core.publish_preview(preview);
    }
    if pace.last_stats_publish.elapsed() >= Duration::from_secs(1) {
        pace.last_stats_publish = Instant::now();
        core.publish_snapshot(Arc::new(snapshot.clone()));
    }
    Ok(())
}
