use std::sync::Arc;
use std::time::{Duration, Instant};

use bgi_capture::{CapturedFrame, FrameBufferPool, frame_to_preview};
use bgi_control::{CoreEndpoint, UiSnapshot};

pub(crate) use crate::capture_service::{ActionSettle, CaptureService, CaptureTarget};

/// 兼容旧命名的别名：现已升级为单一所有权 `CaptureService`（内部无 `Mutex<CapturerBackend>`）。
pub(crate) type ActiveCapturer = CaptureService;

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

pub(crate) fn target_for_snapshot(snapshot: &UiSnapshot) -> Result<CaptureTarget, String> {
    let Some(win) = &snapshot.selected_window else {
        return Err("尚未选择目标窗口".to_string());
    };
    Ok(CaptureTarget {
        hwnd: win.hwnd,
        mode: snapshot.config.capture_mode,
        interval_ms: desired_wgc_interval_ms(snapshot),
        readback_mode: bgi_capture::WgcReadbackMode::parse(&snapshot.config.wgc_readback_mode),
    })
}

pub(crate) fn close_capturer(capturer: &CaptureService, _core: &CoreEndpoint) {
    let _ = capturer.close();
}

pub(crate) fn release_idle_capturer(
    snapshot: &UiSnapshot,
    capturer: &CaptureService,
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
    capturer: &CaptureService,
    _core: &CoreEndpoint,
) {
    let target = target_for_snapshot(snapshot).ok();
    let _ = capturer.sync_config(target);
}

pub(crate) fn is_event_delivery_mode(snapshot: &UiSnapshot) -> bool {
    bgi_capture::CaptureDeliveryMode::parse(&snapshot.config.capture_delivery_mode)
        == bgi_capture::CaptureDeliveryMode::Event
}

pub(crate) fn subscribe_wgc_frame_arrived(
    capturer: &CaptureService,
) -> Option<tokio::sync::watch::Receiver<u64>> {
    capturer.subscribe_wgc_frame_arrived()
}

pub(crate) fn capture_raw_frame(
    snapshot: &UiSnapshot,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    _core: &CoreEndpoint,
) -> Result<Option<CapturedFrame>, String> {
    let target = target_for_snapshot(snapshot)?;
    let bypass = snapshot.task_state.is_task_active() || capturer.lease_summary().active_count > 0;
    capturer.capture_full(target, pool, bypass)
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
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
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
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    pace: &mut CapturePaceState,
    _core: &CoreEndpoint,
    rois: Option<&[bgi_capture::RoiRect]>,
    publish_to_hub: bool,
) -> Result<Option<(u64, Arc<bgi_capture::FrameView>, bool)>, String> {
    let started = Instant::now();
    let target = target_for_snapshot(snapshot)?;
    let bypass = snapshot.task_state.is_task_active() || capturer.lease_summary().active_count > 0;
    let Some((seq, view, reused)) =
        capturer.capture_stream_view(target, pool, bypass, rois, publish_to_hub)?
    else {
        return Ok(None);
    };
    if !reused {
        let capture_ms = started.elapsed().as_secs_f32() * 1000.0;
        record_capture_stats(snapshot, pace, view.full_width, view.full_height, capture_ms);
        *frame_seq = (*frame_seq).max(seq);
    }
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
        let dst_row =
            &mut rgba[(dy as usize) * (dst_w as usize) * 4..(dy as usize + 1) * (dst_w as usize) * 4];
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
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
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
