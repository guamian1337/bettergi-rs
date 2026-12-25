//! `HtmlMask` WebView2 透明遮罩宿主（基于 `wry`）。
//!
//! 对齐 C# `HtmlMask.cs` 与 `HtmlMaskWindow.xaml.cs`：
//! - 独立 Win32 STA 消息线程承载 WebView2 子视图，避免阻塞 UI 主线程或 Core 循环；
//! - 通过自定义协议 `bgihtml` 安全提供脚本目录内静态页面（无 `file://` CORS 限制）；
//! - 自动跟踪目标游戏窗口客户区位置与尺寸，支持 `setClickThrough` 实时切换鼠标穿透；
//! - 提供与 C# 一致的 `window.htmlMask.request / onMessage` 双向消息桥接。

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroIsize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, OnceLock};
use std::time::Duration;

use bgi_control::{LogLevel, LogPublisher};
use raw_window_handle::{HasWindowHandle, HandleError, RawWindowHandle, Win32WindowHandle, WindowHandle};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Notify, oneshot};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmExtendFrameIntoClientArea,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GWL_EXSTYLE, GetClientRect, GetMessageW, GetSystemMetrics, GetWindowLongW, HWND_TOPMOST,
    IsIconic, IsWindow, KillTimer, MSG, PostMessageW, PostQuitMessage, PostThreadMessageW,
    RegisterClassW, SM_CXSCREEN, SM_CYSCREEN, SW_HIDE, SW_SHOWNOACTIVATE, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowLongW, SetWindowPos, ShowWindow,
    TranslateMessage, WM_APP, WM_DESTROY, WM_ERASEBKGND, WM_TIMER, WNDCLASSW, WS_CLIPCHILDREN,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use windows::core::w;
use wry::http::{Request, Response, StatusCode};
use wry::{PageLoadEvent, WebContext, WebViewBuilder};

const WM_APP_FLUSH: u32 = WM_APP + 101;
const WM_APP_CLICK_THROUGH: u32 = WM_APP + 102;
const WM_APP_CLOSE: u32 = WM_APP + 103;
const TIMER_TRACK_GAME: usize = 1;

const HTML_MASK_BRIDGE_JS: &str = r#"
(function () {
  if (window.htmlMask) return;
  window.htmlMask = {
    _callbacks: {},
    _seq: 0,
    request: function (url, data) {
      return new Promise(function (resolve, reject) {
        var id = '__req_' + (++window.htmlMask._seq);
        window.htmlMask._callbacks[id] = { resolve: resolve, reject: reject };
        try {
          window.ipc.postMessage(JSON.stringify({
            url: String(url || ''),
            data: data === undefined ? {} : data,
            requestId: id
          }));
        } catch (err) {
          delete window.htmlMask._callbacks[id];
          reject(err);
        }
      });
    },
    send: function (url, data) {
      window.ipc.postMessage(JSON.stringify({
        url: String(url || ''),
        data: data === undefined ? {} : data
      }));
    },
    onMessage: null,
    _dispatch: function (raw) {
      try {
        var msg = typeof raw === 'string' ? JSON.parse(raw) : raw;
        if (msg && msg.requestId && window.htmlMask._callbacks[msg.requestId]) {
          var cb = window.htmlMask._callbacks[msg.requestId];
          delete window.htmlMask._callbacks[msg.requestId];
          cb.resolve(msg);
        } else if (window.htmlMask.onMessage) {
          var result = window.htmlMask.onMessage(msg);
          if (msg && msg.requestId && result !== undefined) {
            Promise.resolve(result).then(function (data) {
              window.ipc.postMessage(JSON.stringify({
                requestId: msg.requestId,
                url: '/__response__',
                data: data
              }));
            });
          }
        }
      } catch (e) {
        if (window.htmlMask.onMessage) window.htmlMask.onMessage(raw);
      }
    }
  };
})();
"#;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HtmlMessage {
    pub url: String,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
}

struct HtmlWindowState {
    id: String,
    target_hwnd: isize,
    to_html: Mutex<VecDeque<HtmlMessage>>,
    from_html: Mutex<VecDeque<HtmlMessage>>,
    notify: Arc<Notify>,
    js_pending: Mutex<HashMap<String, oneshot::Sender<Option<String>>>>,
    click_through: AtomicBool,
    alive: AtomicBool,
    nav_done: AtomicBool,
    win_hwnd: AtomicIsize,
    win_thread_id: AtomicU32,
}

impl HtmlWindowState {
    fn post_thread(&self, msg: u32) {
        // 优先 PostMessageW 投递到窗口句柄，避免 WebView2/COM 子消息循环丢弃无 hwnd 的 PostThreadMessageW
        let hwnd = self.win_hwnd.load(Ordering::Acquire);
        if hwnd != 0 {
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd as *mut _)), msg, WPARAM(0), LPARAM(0));
            }
            return;
        }
        let tid = self.win_thread_id.load(Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn cleanup_pending(&self) {
        self.alive.store(false, Ordering::Release);
        let mut pending = self.js_pending.lock().unwrap();
        for (_, tx) in pending.drain() {
            let _ = tx.send(None);
        }
        self.notify.notify_waiters();
    }
}

static WINDOWS: OnceLock<Mutex<HashMap<String, Arc<HtmlWindowState>>>> = OnceLock::new();
static NEXT_WINDOW_SEQ: AtomicU64 = AtomicU64::new(1);
static NEXT_REQ_SEQ: AtomicU64 = AtomicU64::new(1);
static CLASS_ONCE: Once = Once::new();

fn registry() -> &'static Mutex<HashMap<String, Arc<HtmlWindowState>>> {
    WINDOWS.get_or_init(|| Mutex::new(HashMap::new()))
}

struct RawHwnd(isize);

impl HasWindowHandle for RawHwnd {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        let nz = NonZeroIsize::new(self.0).ok_or(HandleError::Unavailable)?;
        let handle = Win32WindowHandle::new(nz);
        Ok(unsafe { WindowHandle::borrow_raw(RawWindowHandle::Win32(handle)) })
    }
}

pub(crate) fn show_window(
    url_or_path: &str,
    requested_id: Option<&str>,
    project_dir: &Path,
    target_hwnd: isize,
    log_pub: LogPublisher,
) -> Result<String, String> {
    let trimmed = url_or_path.trim();
    if trimmed.is_empty() {
        return Err("URL 不能为空".to_string());
    }

    let final_url = if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        trimmed.to_string()
    } else {
        let rel = bgi_script::safe_relative(trimmed)
            .ok_or_else(|| format!("非法 HTML 遮罩路径: {trimmed}"))?;
        let full = project_dir.join(&rel);
        if !full.is_file() {
            return Err(format!("HTML 遮罩文件不存在: {}", full.display()));
        }
        let rel_posix = rel.to_string_lossy().replace('\\', "/");
        format!("http://bgihtml.localhost/{rel_posix}")
    };

    let id = requested_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let seq = NEXT_WINDOW_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("html_mask_{seq}")
        });

    {
        let guard = registry().lock().unwrap();
        if let Some(existing) = guard.get(&id)
            && existing.alive.load(Ordering::Acquire)
        {
            return Ok(id);
        }
    }

    let state = Arc::new(HtmlWindowState {
        id: id.clone(),
        target_hwnd,
        to_html: Mutex::new(VecDeque::new()),
        from_html: Mutex::new(VecDeque::new()),
        notify: Arc::new(Notify::new()),
        js_pending: Mutex::new(HashMap::new()),
        click_through: AtomicBool::new(true),
        alive: AtomicBool::new(true),
        nav_done: AtomicBool::new(false),
        win_hwnd: AtomicIsize::new(0),
        win_thread_id: AtomicU32::new(0),
    });

    {
        let mut guard = registry().lock().unwrap();
        guard.insert(id.clone(), state.clone());
    }

    let (ready_tx, ready_rx) = std::sync::mpsc::sync_channel::<Result<(), String>>(1);
    let project_root = std::fs::canonicalize(project_dir).unwrap_or_else(|_| project_dir.to_path_buf());
    let thread_state = state.clone();
    let thread_id_label = id.clone();

    std::thread::Builder::new()
        .name(format!("bgi-html-mask-{thread_id_label}"))
        .spawn(move || {
            run_webview_thread(thread_state, final_url, project_root, ready_tx, log_pub);
        })
        .map_err(|e| {
            registry().lock().unwrap().remove(&id);
            format!("启动 HTML 遮罩线程失败: {e}")
        })?;

    match ready_rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(())) => Ok(id),
        Ok(Err(err)) => {
            registry().lock().unwrap().remove(&id);
            Err(err)
        }
        Err(_) => {
            state.post_thread(WM_APP_CLOSE);
            registry().lock().unwrap().remove(&id);
            Err("初始化 WebView2 HTML 遮罩窗口超时".to_string())
        }
    }
}

pub(crate) fn exists(id: &str) -> bool {
    registry()
        .lock()
        .unwrap()
        .get(id)
        .is_some_and(|w| w.alive.load(Ordering::Acquire))
}

pub(crate) fn get_window_ids() -> Vec<String> {
    registry()
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, w)| w.alive.load(Ordering::Acquire))
        .map(|(k, _)| k.clone())
        .collect()
}

pub(crate) fn has_active_window() -> bool {
    registry()
        .lock()
        .unwrap()
        .values()
        .any(|w| w.alive.load(Ordering::Acquire))
}

pub(crate) fn is_any_mask_foreground() -> bool {
    registry().lock().unwrap().values().any(|w| {
        if !w.alive.load(Ordering::Acquire) {
            return false;
        }
        let hwnd = w.win_hwnd.load(Ordering::Acquire);
        hwnd != 0 && bgi_input::is_foreground_window(hwnd)
    })
}

pub(crate) fn close_window(id: &str) -> bool {
    let removed = registry().lock().unwrap().remove(id);
    if let Some(state) = removed {
        state.cleanup_pending();
        state.post_thread(WM_APP_CLOSE);
        true
    } else {
        false
    }
}

pub(crate) fn close_all_and_wait(timeout: Duration) {
    let states: Vec<Arc<HtmlWindowState>> = {
        let mut guard = registry().lock().unwrap();
        guard.drain().map(|(_, s)| s).collect()
    };
    for state in &states {
        state.cleanup_pending();
        state.post_thread(WM_APP_CLOSE);
    }
    if states.is_empty() {
        return;
    }
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if states.iter().all(|s| !s.alive.load(Ordering::Acquire)) {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn set_click_through(id: &str, enabled: bool) -> Result<(), String> {
    let state = registry()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| format!("HTML 遮罩窗口不存在或已关闭: {id}"))?;
    state.click_through.store(enabled, Ordering::Release);
    state.post_thread(WM_APP_CLICK_THROUGH);
    Ok(())
}

pub(crate) fn get_click_through(id: &str) -> bool {
    registry()
        .lock()
        .unwrap()
        .get(id)
        .is_some_and(|w| w.click_through.load(Ordering::Acquire))
}

pub(crate) fn toggle_click_through(id: &str) -> Result<bool, String> {
    let state = registry()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .ok_or_else(|| format!("HTML 遮罩窗口不存在或已关闭: {id}"))?;
    let next = !state.click_through.load(Ordering::Acquire);
    state.click_through.store(next, Ordering::Release);
    state.post_thread(WM_APP_CLICK_THROUGH);
    Ok(next)
}

pub(crate) fn send_to_html(id: &str, url: &str, json_data: &str) -> Result<(), String> {
    let state = registry()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .filter(|w| w.alive.load(Ordering::Acquire))
        .ok_or_else(|| format!("HTML 遮罩窗口不存在或已关闭: {id}"))?;
    state.to_html.lock().unwrap().push_back(HtmlMessage {
        url: url.to_string(),
        data: parse_json_data(json_data),
        request_id: None,
    });
    state.post_thread(WM_APP_FLUSH);
    Ok(())
}

pub(crate) fn respond_to_html(
    id: &str,
    request_id: &str,
    json_data: &str,
) -> Result<(), String> {
    if request_id.trim().is_empty() {
        return Err("requestId 不能为空".to_string());
    }
    let state = registry()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .filter(|w| w.alive.load(Ordering::Acquire))
        .ok_or_else(|| format!("HTML 遮罩窗口不存在或已关闭: {id}"))?;
    state.to_html.lock().unwrap().push_back(HtmlMessage {
        url: "/__response__".to_string(),
        data: parse_json_data(json_data),
        request_id: Some(request_id.to_string()),
    });
    state.post_thread(WM_APP_FLUSH);
    Ok(())
}

pub(crate) fn poll_from_html(id: &str) -> Option<String> {
    let state = registry().lock().unwrap().get(id).cloned()?;
    let msg = state.from_html.lock().unwrap().pop_front()?;
    serde_json::to_string(&msg).ok()
}

pub(crate) fn poll_all_from_html(id: &str) -> String {
    let Some(state) = registry().lock().unwrap().get(id).cloned() else {
        return "[]".to_string();
    };
    let items: Vec<HtmlMessage> = state.from_html.lock().unwrap().drain(..).collect();
    serde_json::to_string(&items).unwrap_or_else(|_| "[]".to_string())
}

pub(crate) async fn receive_from_html(
    id: &str,
    timeout_ms: u64,
    cancel: &AtomicBool,
) -> Option<String> {
    let state = registry().lock().unwrap().get(id).cloned()?;
    let deadline = (timeout_ms > 0).then(|| tokio::time::Instant::now() + Duration::from_millis(timeout_ms));

    loop {
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        if let Some(msg) = state.from_html.lock().unwrap().pop_front() {
            return serde_json::to_string(&msg).ok();
        }
        if !state.alive.load(Ordering::Acquire) {
            return None;
        }

        let notified = state.notify.notified();
        if let Some(dl) = deadline {
            let now = tokio::time::Instant::now();
            if now >= dl {
                return None;
            }
            let wait = (dl - now).min(Duration::from_millis(100));
            let _ = tokio::time::timeout(wait, notified).await;
        } else {
            let _ = tokio::time::timeout(Duration::from_millis(100), notified).await;
        }
    }
}

pub(crate) async fn request_html(
    id: &str,
    url: &str,
    json_data: &str,
    timeout_ms: u64,
    cancel: &AtomicBool,
) -> Result<Option<String>, String> {
    let state = registry()
        .lock()
        .unwrap()
        .get(id)
        .cloned()
        .filter(|w| w.alive.load(Ordering::Acquire))
        .ok_or_else(|| format!("HTML 遮罩窗口不存在或已关闭: {id}"))?;

    let req_id = format!("rs_req_{}", NEXT_REQ_SEQ.fetch_add(1, Ordering::Relaxed));
    let (tx, rx) = oneshot::channel::<Option<String>>();
    state.js_pending.lock().unwrap().insert(req_id.clone(), tx);
    state.to_html.lock().unwrap().push_back(HtmlMessage {
        url: url.to_string(),
        data: parse_json_data(json_data),
        request_id: Some(req_id.clone()),
    });
    state.post_thread(WM_APP_FLUSH);

    let result = if timeout_ms > 0 {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        tokio::pin!(rx);
        loop {
            if cancel.load(Ordering::Acquire) {
                break None;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                break None;
            }
            let step = (deadline - now).min(Duration::from_millis(100));
            match tokio::time::timeout(step, &mut rx).await {
                Ok(Ok(val)) => break val,
                Ok(Err(_)) => break None,
                Err(_) => continue,
            }
        }
    } else {
        tokio::pin!(rx);
        loop {
            if cancel.load(Ordering::Acquire) {
                break None;
            }
            match tokio::time::timeout(Duration::from_millis(100), &mut rx).await {
                Ok(Ok(val)) => break val,
                Ok(Err(_)) => break None,
                Err(_) => continue,
            }
        }
    };

    state.js_pending.lock().unwrap().remove(&req_id);
    Ok(result)
}

fn parse_json_data(raw: &str) -> Option<Value> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str::<Value>(trimmed)
        .ok()
        .or_else(|| Some(Value::String(raw.to_string())))
}

fn target_client_rect(target_hwnd: isize) -> (i32, i32, i32, i32, bool) {
    if target_hwnd != 0 {
        let h = HWND(target_hwnd as *mut _);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                if IsIconic(h).as_bool() {
                    return (0, 0, 1920, 1080, false);
                }
                let mut rc = RECT::default();
                let mut pt = POINT::default();
                if GetClientRect(h, &mut rc).is_ok() && ClientToScreen(h, &mut pt).as_bool() {
                    let w = (rc.right - rc.left).max(320);
                    let h_px = (rc.bottom - rc.top).max(240);
                    return (pt.x, pt.y, w, h_px, true);
                }
            }
        }
    }
    let sw = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1280);
    let sh = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(720);
    (0, 0, sw, sh, true)
}

fn run_webview_thread(
    state: Arc<HtmlWindowState>,
    url: String,
    project_root: PathBuf,
    ready_tx: std::sync::mpsc::SyncSender<Result<(), String>>,
    log_pub: LogPublisher,
) {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    let tid = unsafe { GetCurrentThreadId() };
    state.win_thread_id.store(tid, Ordering::Release);

    let (x, y, w, h, visible) = target_client_rect(state.target_hwnd);
    let hwnd = match create_overlay_hwnd(x, y, w, h, visible) {
        Ok(h) => h,
        Err(err) => {
            let _ = ready_tx.send(Err(err));
            state.cleanup_pending();
            unsafe { CoUninitialize() };
            return;
        }
    };
    state.win_hwnd.store(hwnd.0 as isize, Ordering::Release);

    let data_dir = crate::config_store::user_dir().join("WebView2Data");
    let _ = std::fs::create_dir_all(&data_dir);
    let mut web_ctx = WebContext::new(Some(data_dir));

    let ipc_state = state.clone();
    let nav_state = state.clone();
    let proto_root = project_root.clone();
    let raw_hwnd = RawHwnd(hwnd.0 as isize);

    let webview = WebViewBuilder::new_with_web_context(&mut web_ctx)
        .with_transparent(true)
        .with_initialization_script(HTML_MASK_BRIDGE_JS)
        .with_custom_protocol("bgihtml".into(), move |_webview_id, req| {
            serve_project_asset(&proto_root, req)
        })
        .with_ipc_handler(move |req| {
            handle_ipc_message(&ipc_state, req.body());
        })
        .with_on_page_load_handler(move |event, _url| {
            if matches!(event, PageLoadEvent::Finished) {
                nav_state.nav_done.store(true, Ordering::Release);
                nav_state.post_thread(WM_APP_FLUSH);
            } else if matches!(event, PageLoadEvent::Started) {
                nav_state.nav_done.store(false, Ordering::Release);
            }
        })
        .with_url(&url)
        .build(&raw_hwnd);

    let webview = match webview {
        Ok(wv) => wv,
        Err(err) => {
            let _ = ready_tx.send(Err(format!("创建 WebView2 遮罩失败: {err}")));
            unsafe {
                let _ = DestroyWindow(hwnd);
                CoUninitialize();
            }
            state.cleanup_pending();
            return;
        }
    };

    let _ = ready_tx.send(Ok(()));
    log_pub.emit(
        LogLevel::Info,
        "HtmlMask",
        format!("HTML 遮罩窗口已打开 [{}] -> {url}", state.id),
    );

    unsafe {
        let _ = SetTimer(Some(hwnd), TIMER_TRACK_GAME, 120, None);
    }

    let mut last_rect = (x, y, w, h, visible);
    let mut last_click_through = true;
    let flush_to_html = |state: &HtmlWindowState, webview: &wry::WebView| {
        if !state.nav_done.load(Ordering::Acquire) {
            return;
        }
        let pending: Vec<HtmlMessage> = state.to_html.lock().unwrap().drain(..).collect();
        for item in pending {
            if let Ok(json) = serde_json::to_string(&item)
                && let Ok(js_arg) = serde_json::to_string(&json)
            {
                let _ = webview.evaluate_script(&format!(
                    "window.htmlMask && window.htmlMask._dispatch({js_arg});"
                ));
            }
        }
    };
    let sync_click_through = |state: &HtmlWindowState, last_ct: &mut bool| {
        let ct = state.click_through.load(Ordering::Acquire);
        if ct != *last_ct {
            *last_ct = ct;
            apply_click_through_style(hwnd, ct);
            if ct && state.target_hwnd != 0 {
                bgi_input::focus_window(state.target_hwnd);
            }
        }
    };
    // 处理 show 返回瞬间即调用 setClickThrough 的竞态
    sync_click_through(&state, &mut last_click_through);

    let mut msg = MSG::default();
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).into() {
            match msg.message {
                WM_APP_FLUSH => {
                    flush_to_html(&state, &webview);
                }
                WM_APP_CLICK_THROUGH => {
                    sync_click_through(&state, &mut last_click_through);
                }
                WM_APP_CLOSE => {
                    if state.target_hwnd != 0 && !last_click_through {
                        bgi_input::focus_window(state.target_hwnd);
                    }
                    let _ = KillTimer(Some(hwnd), TIMER_TRACK_GAME);
                    let _ = DestroyWindow(hwnd);
                    PostQuitMessage(0);
                    continue;
                }
                WM_TIMER if msg.wParam.0 == TIMER_TRACK_GAME => {
                    if !state.alive.load(Ordering::Acquire) {
                        if state.target_hwnd != 0 && !last_click_through {
                            bgi_input::focus_window(state.target_hwnd);
                        }
                        let _ = KillTimer(Some(hwnd), TIMER_TRACK_GAME);
                        let _ = DestroyWindow(hwnd);
                        PostQuitMessage(0);
                        continue;
                    }
                    sync_click_through(&state, &mut last_click_through);
                    flush_to_html(&state, &webview);
                    let cur = target_client_rect(state.target_hwnd);
                    if cur != last_rect {
                        last_rect = cur;
                        if cur.4 {
                            let _ = SetWindowPos(
                                hwnd,
                                Some(HWND_TOPMOST),
                                cur.0,
                                cur.1,
                                cur.2,
                                cur.3,
                                SWP_NOACTIVATE,
                            );
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                        } else {
                            let _ = ShowWindow(hwnd, SW_HIDE);
                        }
                    }
                }
                _ => {}
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    drop(webview);
    registry().lock().unwrap().remove(&state.id);
    state.cleanup_pending();
    unsafe {
        CoUninitialize();
    }
}

fn handle_ipc_message(state: &HtmlWindowState, raw: &str) {
    // 收到页面 IPC 即表明 JS 桥接已就绪，避免 PageLoadEvent::Finished 晚于首个请求导致响应滞留
    if !state.nav_done.swap(true, Ordering::AcqRel) {
        state.post_thread(WM_APP_FLUSH);
    }
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        state.from_html.lock().unwrap().push_back(HtmlMessage {
            url: String::new(),
            data: Some(Value::String(raw.to_string())),
            request_id: None,
        });
        state.notify.notify_waiters();
        return;
    };

    let url = val
        .get("url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let request_id = val
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::to_string);
    let data = val.get("data").cloned();

    if url == "/__response__"
        && let Some(rid) = &request_id
        && let Some(tx) = state.js_pending.lock().unwrap().remove(rid)
    {
        let encoded = data
            .as_ref()
            .and_then(|d| serde_json::to_string(d).ok())
            .or_else(|| Some("null".to_string()));
        let _ = tx.send(encoded);
        return;
    }

    state.from_html.lock().unwrap().push_back(HtmlMessage {
        url,
        data,
        request_id,
    });
    state.notify.notify_waiters();
}

fn apply_click_through_style(hwnd: HWND, click_through: bool) {
    unsafe {
        let mut ex = GetWindowLongW(hwnd, GWL_EXSTYLE);
        let trans = WS_EX_TRANSPARENT.0 as i32;
        let no_act = WS_EX_NOACTIVATE.0 as i32;
        if click_through {
            ex |= trans | no_act;
        } else {
            ex &= !(trans | no_act);
        }
        SetWindowLongW(hwnd, GWL_EXSTYLE, ex);
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}

fn create_overlay_hwnd(x: i32, y: i32, w: i32, h: i32, visible: bool) -> Result<HWND, String> {
    let class_name = w!("BgiHtmlMaskWindow");
    let hinstance = unsafe { GetModuleHandleW(None) }.map_err(|e| e.to_string())?;
    CLASS_ONCE.call_once(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(html_mask_wnd_proc),
            hInstance: hinstance.into(),
            lpszClassName: class_name,
            ..Default::default()
        };
        RegisterClassW(&wc);
    });

    let ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE;
    let style = WS_POPUP | WS_CLIPCHILDREN | if visible { WS_VISIBLE } else { Default::default() };
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            class_name,
            w!("BetterGI HtmlMask"),
            style,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("创建 HTML 遮罩窗口失败: {e}"))?;
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
        let pref = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &pref as *const _ as *const _,
            std::mem::size_of_val(&pref) as u32,
        );
    }
    Ok(hwnd)
}

unsafe extern "system" fn html_mask_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn percent_decode_path(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn mime_for_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

fn serve_project_asset(project_root: &Path, req: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let raw_path = req.uri().path().trim_start_matches('/');
    let decoded = percent_decode_path(raw_path);
    let Some(full_path) = bgi_script::safe_join(project_root, &decoded) else {
        return Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(Cow::Borrowed(b"Forbidden".as_slice()))
            .unwrap();
    };
    let Ok(bytes) = std::fs::read(&full_path) else {
        return Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(Cow::Borrowed(b"Not Found".as_slice()))
            .unwrap();
    };
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", mime_for_path(&full_path))
        .body(Cow::Owned(bytes))
        .unwrap()
}
