//! 快速生活辅助、圣遗物自动分解执行与键鼠宏录制器。
//!
//! 对照 C#：
//! - `QuickSereniteaPotTask.cs`：一键进出尘歌壶
//! - `QuickBuyTask.cs`：商店/阿圆一键拉满买空
//! - `QuickForge`：铁匠台一键收取/继续锻造
//! - `QuickEnhanceArtifactMacro.cs` / `TurnAroundMacro.cs`：圣遗物快捷强化与转身
//! - `AutoArtifactSalvageTask.cs`：快速选择 <= max_star (1..=4) 并执行分解
//! - `KeyMouseRecordPageViewModel.cs`：录制全局键盘+鼠标操作并保存为 `MacroScript` JSON

#![allow(unsafe_op_in_unsafe_fn)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bgi_capture::{CapturedFrame, FrameBufferPool};
use bgi_control::{CaptureMode, LogLevel, LogPublisher};
use serde::Serialize;
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos};

use crate::capture_host::ActiveCapturer;
use crate::cv_service::CvOcrServices;

fn scale_pt(x_1080: f64, y_1080: f64, w: u32, h: u32) -> (i32, i32) {
    let sx = w as f64 / 1920.0;
    let sy = h as f64 / 1080.0;
    ((x_1080 * sx).round() as i32, (y_1080 * sy).round() as i32)
}

fn client_size(hwnd: isize) -> (u32, u32) {
    let mut rect = RECT::default();
    let ok = unsafe { GetClientRect(HWND(hwnd as *mut _), &mut rect) }.is_ok();
    if ok && rect.right > rect.left && rect.bottom > rect.top {
        (
            (rect.right - rect.left) as u32,
            (rect.bottom - rect.top) as u32,
        )
    } else {
        (1920, 1080)
    }
}

fn sleep_cancel(ms: u64, cancel: &AtomicBool) -> Result<(), String> {
    let started = Instant::now();
    let target = Duration::from_millis(ms);
    while started.elapsed() < target {
        if cancel.load(Ordering::Acquire) {
            return Err("已取消".to_string());
        }
        std::thread::sleep((target - started.elapsed()).min(Duration::from_millis(40)));
    }
    Ok(())
}

fn capture_one(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
) -> Result<CapturedFrame, String> {
    for _ in 0..25 {
        let mut guard = capturer.lock().unwrap();
        let reopen = match &*guard {
            Some((h, m, _)) => *h != hwnd || *m != mode,
            None => true,
        };
        if reopen {
            *guard = None;
            let backend = bgi_capture::CapturerBackend::open(hwnd, mode, 16)
                .map_err(|e| format!("打开抓图失败: {e}"))?;
            *guard = Some((hwnd, mode, backend));
        }
        let backend = &mut guard.as_mut().unwrap().2;
        match backend.capture(pool) {
            Ok(f) => return Ok(f),
            Err(bgi_capture::CaptureError::FrameNotReady) => {
                drop(guard);
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(e) => {
                *guard = None;
                return Err(format!("抓图失败: {e}"));
            }
        }
    }
    Err("等待画面就绪超时".to_string())
}

fn ocr_hits_roi(
    cv: &Arc<Mutex<CvOcrServices>>,
    frame: &CapturedFrame,
    roi: [f32; 4],
) -> Result<Vec<bgi_pathing::OcrHit>, String> {
    cv.lock().unwrap().ocr_roi_step(
        frame.data.as_slice(),
        frame.width,
        frame.height,
        frame.format.is_bgr24(),
        roi[0],
        roi[1],
        roi[2],
        roi[3],
    )
}

fn find_and_click_ocr(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    cv: &Arc<Mutex<CvOcrServices>>,
    roi: [f32; 4],
    keywords: &[&str],
) -> Result<Option<String>, String> {
    let frame = capture_one(hwnd, mode, capturer, pool)?;
    let hits = ocr_hits_roi(cv, &frame, roi)?;
    for hit in hits {
        if keywords.iter().any(|kw| hit.text.contains(kw)) {
            if bgi_input::mouse_left_click_client_checked(hwnd, hit.center_x, hit.center_y) {
                return Ok(Some(hit.text));
            }
            return Err("窗口未处于前台，已停止操作".to_string());
        }
    }
    Ok(None)
}

pub(crate) fn run_quick_enhance_artifact(
    hwnd: isize,
    wait_delay_ms: u64,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    bgi_input::focus_window(hwnd);
    let (w, h) = client_size(hwnd);
    let (x1, y1) = scale_pt(1760.0, 770.0, w, h);
    let (x2, y2) = scale_pt(1760.0, 1020.0, w, h);
    let (x3, y3) = scale_pt(150.0, 150.0, w, h);
    let (x4, y4) = scale_pt(150.0, 220.0, w, h);

    if !bgi_input::mouse_left_click_client_checked(hwnd, x1, y1) {
        return Err("游戏窗口不在前台".into());
    }
    std::thread::sleep(Duration::from_millis(100));
    bgi_input::mouse_left_click_client_checked(hwnd, x2, y2);
    std::thread::sleep(Duration::from_millis(100 + wait_delay_ms.min(2000)));
    bgi_input::mouse_left_click_client_checked(hwnd, x3, y3);
    std::thread::sleep(Duration::from_millis(100));
    bgi_input::mouse_left_click_client_checked(hwnd, x4, y4);
    std::thread::sleep(Duration::from_millis(100));
    bgi_input::mouse_move_to_client(hwnd, x1, y1);
    log_pub.emit(LogLevel::Info, "QuickMacro", "已执行圣遗物快捷强化一轮");
    Ok(())
}

pub(crate) fn run_turn_around_macro(hwnd: isize, mouse_dx: i32) -> Result<(), String> {
    bgi_input::focus_window(hwnd);
    let dx = if mouse_dx == 0 { 200 } else { mouse_dx };
    bgi_input::mouse_move_rel(dx, 0);
    Ok(())
}

pub(crate) fn run_quick_buy(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    cv: &Arc<Mutex<CvOcrServices>>,
    cancel: &AtomicBool,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    bgi_input::focus_window(hwnd);
    sleep_cancel(120, cancel)?;
    let frame = capture_one(hwnd, mode, capturer, pool)?;
    let (w, h) = (frame.width, frame.height);
    let top_hits = ocr_hits_roi(cv, &frame, [0.55, 0.0, 1.0, 0.14]).unwrap_or_default();
    let is_pot_shop = top_hits
        .iter()
        .any(|t| t.text.contains("洞天宝钱") || t.text.contains("宝钱"));

    if is_pot_shop {
        let (sx, sy) = scale_pt(1450.0, 690.0, w, h);
        bgi_input::mouse_move_to_client(hwnd, sx, sy);
        sleep_cancel(80, cancel)?;
        bgi_input::mouse_left_down();
        sleep_cancel(50, cancel)?;
        bgi_input::mouse_move_rel(1000, 0);
        sleep_cancel(180, cancel)?;
        bgi_input::mouse_left_up();
        sleep_cancel(180, cancel)?;
        let (bx, by) = scale_pt(1600.0, 1020.0, w, h);
        bgi_input::mouse_left_click_client_checked(hwnd, bx, by);
        sleep_cancel(200, cancel)?;
        let (cx, cy) = scale_pt(960.0, 850.0, w, h);
        bgi_input::mouse_left_click_client_checked(hwnd, cx, cy);
        log_pub.emit(LogLevel::Info, "QuickBuy", "已完成尘歌壶阿圆商店一键最大购买");
        return Ok(());
    }

    // 通用商店/兑换页
    let s = (w as f64 / 1920.0).min(h as f64 / 1080.0);
    let buy_x = (w as f64 - 225.0 * s).round() as i32;
    let buy_y = (h as f64 - 60.0 * s).round() as i32;
    bgi_input::mouse_left_click_client_checked(hwnd, buy_x, buy_y);
    sleep_cancel(120, cancel)?;

    let (sx, sy) = scale_pt(742.0, 601.0, w, h);
    bgi_input::mouse_move_to_client(hwnd, sx, sy);
    sleep_cancel(80, cancel)?;
    bgi_input::mouse_left_down();
    sleep_cancel(50, cancel)?;
    bgi_input::mouse_move_rel(1000, 0);
    sleep_cancel(180, cancel)?;
    bgi_input::mouse_left_up();
    sleep_cancel(120, cancel)?;

    let (cx, cy) = scale_pt(1100.0, 780.0, w, h);
    bgi_input::mouse_left_click_client_checked(hwnd, cx, cy);
    sleep_cancel(220, cancel)?;
    bgi_input::mouse_left_click_client_checked(hwnd, buy_x, buy_y);
    log_pub.emit(LogLevel::Info, "QuickBuy", "已执行商店一键最大兑换/购买");
    Ok(())
}

pub(crate) fn run_quick_forge(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    cv: &Arc<Mutex<CvOcrServices>>,
    cancel: &AtomicBool,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    bgi_input::focus_window(hwnd);
    sleep_cancel(120, cancel)?;
    if let Some(hit) = find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.55, 0.78, 1.0, 1.0],
        &["全部领取", "领取", "开始锻造", "确认"],
    )? {
        sleep_cancel(250, cancel)?;
        let _ = find_and_click_ocr(
            hwnd,
            mode,
            capturer,
            pool,
            cv,
            [0.30, 0.55, 0.75, 0.90],
            &["确认", "确定"],
        );
        log_pub.emit(LogLevel::Info, "QuickForge", format!("已点击锻造按钮「{hit}」"));
        Ok(())
    } else {
        Err("未在右下角识别到全部领取或开始锻造按钮".into())
    }
}

pub(crate) fn run_quick_serenitea_pot(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    cv: &Arc<Mutex<CvOcrServices>>,
    cancel: &AtomicBool,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    bgi_input::focus_window(hwnd);
    sleep_cancel(150, cancel)?;
    // 打开背包 (VK_B = 0x42)
    bgi_input::key_tap(0x42, 40);
    sleep_cancel(750, cancel)?;

    let (w, h) = client_size(hwnd);
    // 切到小道具分类页
    let (gx, gy) = scale_pt(1050.0, 50.0, w, h);
    bgi_input::mouse_left_click_client_checked(hwnd, gx, gy);
    sleep_cancel(350, cancel)?;

    // 点击“尘歌壶”图标/右侧按钮放置
    let mut found = find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.05, 0.12, 0.70, 0.85],
        &["尘歌壶"],
    )?;
    if found.is_none() {
        // 如果右侧标题已显示尘歌壶，直接点击右下角“放置”
        found = find_and_click_ocr(
            hwnd,
            mode,
            capturer,
            pool,
            cv,
            [0.65, 0.80, 1.0, 1.0],
            &["放置", "使用"],
        )?;
    } else {
        sleep_cancel(250, cancel)?;
        let _ = find_and_click_ocr(
            hwnd,
            mode,
            capturer,
            pool,
            cv,
            [0.65, 0.80, 1.0, 1.0],
            &["放置", "使用"],
        );
    }
    if found.is_none() {
        let s = (w as f64 / 1920.0).min(h as f64 / 1080.0);
        let px = (w as f64 - 225.0 * s).round() as i32;
        let py = (h as f64 - 60.0 * s).round() as i32;
        bgi_input::mouse_left_click_client_checked(hwnd, px, py);
    }
    sleep_cancel(900, cancel)?;

    // 确认进入/离开尘歌壶交互提示并按 F
    for _ in 0..8 {
        let frame = capture_one(hwnd, mode, capturer, pool)?;
        let hits = ocr_hits_roi(cv, &frame, [0.55, 0.35, 0.85, 0.70]).unwrap_or_default();
        if hits
            .iter()
            .any(|t| (t.text.contains("进入") || t.text.contains("离开")) && t.text.contains("尘歌壶"))
        {
            bgi_input::key_tap(0x46, 50);
            log_pub.emit(LogLevel::Info, "QuickSereniteaPot", "识别到尘歌壶交互，已按 F 进入/离开");
            return Ok(());
        }
        sleep_cancel(250, cancel)?;
    }
    log_pub.emit(LogLevel::Info, "QuickSereniteaPot", "已尝试放置尘歌壶，未检测到交互提示");
    Ok(())
}

pub(crate) fn run_artifact_salvage_execute(
    hwnd: isize,
    mode: CaptureMode,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    cv: &Arc<Mutex<CvOcrServices>>,
    cancel: &AtomicBool,
    max_star: u8,
    log_pub: &LogPublisher,
) -> Result<(), String> {
    let max_star = max_star.clamp(1, 4);
    bgi_input::focus_window(hwnd);
    sleep_cancel(150, cancel)?;

    // 若当前在背包界面而非分解界面，先尝试点左下“分解”
    if let Ok(Some(clicked)) = find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.0, 0.85, 0.35, 1.0],
        &["分解"],
    ) {
        log_pub.emit(LogLevel::Info, "ArtifactSalvage", format!("进入分解界面（点击「{clicked}」）"));
        sleep_cancel(900, cancel)?;
    }

    // 点击“快速选择”
    let quick_hit = find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.0, 0.82, 0.32, 1.0],
        &["快速选择"],
    )?;
    if quick_hit.is_none() {
        return Err("未识别到「快速选择」按钮，请先打开背包圣遗物分页或分解界面".into());
    }
    sleep_cancel(450, cancel)?;

    // 若最高星级 < 4，反选高星（2星/3星/4星）
    if max_star < 4 {
        let frame = capture_one(hwnd, mode, capturer, pool)?;
        let hits = ocr_hits_roi(cv, &frame, [0.0, 0.15, 0.35, 0.90])?;
        for star in (max_star + 1)..=4 {
            let pat = format!("{star}星圣遗物");
            if let Some(hit) = hits.iter().find(|h| h.text.contains(&pat)) {
                bgi_input::mouse_left_click_client_checked(hwnd, hit.center_x, hit.center_y);
                sleep_cancel(300, cancel)?;
            }
        }
    }

    // 确认快速选择
    if find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.0, 0.78, 0.45, 1.0],
        &["确认选择", "确认", "确定"],
    )?
    .is_none()
    {
        let (w, h) = client_size(hwnd);
        let (x, y) = scale_pt(250.0, 1015.0, w, h);
        bgi_input::mouse_left_click_client_checked(hwnd, x, y);
    }
    sleep_cancel(900, cancel)?;

    // 点击右下“分解”
    if find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.68, 0.82, 1.0, 1.0],
        &["分解"],
    )?
    .is_none()
    {
        return Err("未识别到右下角「分解」执行按钮".into());
    }
    sleep_cancel(800, cancel)?;

    // 二次确认弹窗点击“确认”
    if let Some(confirm) = find_and_click_ocr(
        hwnd,
        mode,
        capturer,
        pool,
        cv,
        [0.35, 0.55, 0.78, 0.88],
        &["确认", "确定"],
    )? {
        log_pub.emit(
            LogLevel::Info,
            "ArtifactSalvage",
            format!("已完成 ≤{max_star} 星圣遗物自动分解（点击「{confirm}」）"),
        );
    } else {
        log_pub.emit(
            LogLevel::Warn,
            "ArtifactSalvage",
            format!("已点击 ≤{max_star} 星分解按钮（未弹出确认或暂无可分解圣遗物）"),
        );
    }
    Ok(())
}

// ---- KeyMouseRecorder ----

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedInfo {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    record_dpi: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedEvent {
    #[serde(rename = "type")]
    event_type: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    key_code: Option<u16>,
    mouse_x: i32,
    mouse_y: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    mouse_button: Option<&'static str>,
    time: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RecordedMacroFile {
    info: RecordedInfo,
    macro_events: Vec<RecordedEvent>,
}

pub(crate) struct KeyMouseRecorder {
    active: bool,
    hwnd: isize,
    started_at: Instant,
    events: Vec<RecordedEvent>,
    prev_mouse: [bool; 3],
    last_pos: Option<(i32, i32)>,
}

impl Default for KeyMouseRecorder {
    fn default() -> Self {
        Self {
            active: false,
            hwnd: 0,
            started_at: Instant::now(),
            events: Vec::new(),
            prev_mouse: [false; 3],
            last_pos: None,
        }
    }
}

impl KeyMouseRecorder {
    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn start(&mut self, hwnd: isize) {
        self.active = true;
        self.hwnd = hwnd;
        self.started_at = Instant::now();
        self.events.clear();
        self.prev_mouse = [false; 3];
        self.last_pos = None;
    }

    pub fn record_key(&mut self, vk: u16, pressed: bool) {
        if !self.active {
            return;
        }
        let elapsed = self.started_at.elapsed().as_secs_f64();
        let (mx, my) = self.current_client_pos();
        self.events.push(RecordedEvent {
            event_type: if pressed { 0 } else { 1 }, // KeyDown / KeyUp
            key_code: Some(vk),
            mouse_x: mx,
            mouse_y: my,
            mouse_button: None,
            time: elapsed,
        });
    }

    pub fn poll_mouse(&mut self) {
        if !self.active || self.hwnd == 0 {
            return;
        }
        let elapsed = self.started_at.elapsed().as_secs_f64();
        let (mx, my) = self.current_client_pos();
        if self.last_pos.is_none_or(|(px, py)| (px - mx).abs() > 3 || (py - my).abs() > 3) {
            self.events.push(RecordedEvent {
                event_type: 2, // MouseMoveTo
                key_code: None,
                mouse_x: mx,
                mouse_y: my,
                mouse_button: None,
                time: elapsed,
            });
            self.last_pos = Some((mx, my));
        }

        const BUTTONS: [(i32, &str); 3] = [(0x01, "left"), (0x02, "right"), (0x04, "middle")];
        for (idx, (vk, label)) in BUTTONS.into_iter().enumerate() {
            let down = unsafe { GetAsyncKeyState(vk) } < 0;
            if down != self.prev_mouse[idx] {
                self.events.push(RecordedEvent {
                    event_type: if down { 4 } else { 5 }, // MouseDown / MouseUp
                    key_code: None,
                    mouse_x: mx,
                    mouse_y: my,
                    mouse_button: Some(label),
                    time: elapsed,
                });
                self.prev_mouse[idx] = down;
            }
        }
    }

    pub fn stop_and_save(&mut self, user_dir: &Path, name: Option<&str>) -> Result<PathBuf, String> {
        self.active = false;
        let (w, h) = client_size(self.hwnd);
        let doc = RecordedMacroFile {
            info: RecordedInfo {
                x: 0,
                y: 0,
                width: w as i32,
                height: h as i32,
                record_dpi: 1.0,
            },
            macro_events: std::mem::take(&mut self.events),
        };
        let km_dir = user_dir.join("KeyMouseScript");
        std::fs::create_dir_all(&km_dir).map_err(|e| e.to_string())?;
        let base_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| {
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs();
                format!("BetterGI_GCM_{ts}")
            });
        let file_name = if base_name.to_ascii_lowercase().ends_with(".json") {
            base_name
        } else {
            format!("{base_name}.json")
        };
        let path = km_dir.join(file_name);
        let text = serde_json::to_string_pretty(&doc).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        Ok(path)
    }

    fn current_client_pos(&self) -> (i32, i32) {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok()
            && self.hwnd != 0
            && unsafe { ScreenToClient(HWND(self.hwnd as *mut _), &mut pt) }.as_bool()
        {
            return (pt.x, pt.y);
        }
        (pt.x, pt.y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_mouse_recorder_serializes_compatible_macro_json() {
        let mut rec = KeyMouseRecorder::default();
        rec.start(0);
        rec.record_key(0x46, true);
        rec.record_key(0x46, false);
        let tmp = std::env::temp_dir().join(format!("bgi_km_test_{}", std::process::id()));
        let saved = rec.stop_and_save(&tmp, Some("test_macro")).unwrap();
        let raw = std::fs::read_to_string(&saved).unwrap();
        assert!(raw.contains("\"macroEvents\""));
        assert!(raw.contains("\"keyCode\": 70"));
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
