use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use bgi_control::{CommandDispatcher, ControlClient, CoreCommand, OverlayReader};
use bgi_ui::{AppWindow, BgiSlintController};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{CloseRequestResponse, ComponentHandle, LogicalSize, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, IsIconic, PostMessageW,
    SW_RESTORE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow,
    SetWindowPos, ShowWindow, WM_SETICON,
};

const DEFAULT_WINDOW_WIDTH: f32 = 1120.0;
const DEFAULT_WINDOW_HEIGHT: f32 = 740.0;
const PIP_WIDTH: f32 = 360.0;
const PIP_HEIGHT_WITH_PREVIEW: f32 = 260.0;
const PIP_HEIGHT_NO_PREVIEW: f32 = 104.0;
const CAPTION_COLOR_DARK_BGR: u32 = 0x0025_1A15; // #151a25 in COLORREF (0x00BBGGRR)
const CAPTION_COLOR_LIGHT_BGR: u32 = 0x00FF_FFFF; // #ffffff

struct MainUiRuntime {
    window: slint::Weak<AppWindow>,
    controller: Rc<BgiSlintController>,
    preview_gate: OverlayReader,
    dispatcher: CommandDispatcher,
    pip_active: bool,
    pip_has_preview: bool,
    normal_size: LogicalSize,
    geometry_restored: bool,
    last_dark_theme: Option<bool>,
    icon_applied: bool,
    hicon_raw: Arc<AtomicIsize>,
}

thread_local! {
    static MAIN_UI_RUNTIME: RefCell<Option<MainUiRuntime>> = const { RefCell::new(None) };
}

/// Slint 主窗口宿主，运行在主线程的 Slint 事件循环上。
pub struct UiHost {
    window: AppWindow,
    _poll_timer: Timer,
}

impl UiHost {
    pub fn create(
        client: ControlClient,
        dispatcher: CommandDispatcher,
        hicon_raw: Arc<AtomicIsize>,
        on_quit: Box<dyn Fn()>,
    ) -> Result<Self, String> {
        let window = AppWindow::new().map_err(|e| format!("创建 Slint 主窗口失败: {e}"))?;
        let preview_gate = client.overlay_reader();

        let scheduled = Arc::new(AtomicBool::new(false));
        let scheduled_waker = scheduled.clone();
        client.waker_slot().set(Some(Arc::new(move || {
            if !scheduled_waker.swap(true, Ordering::AcqRel) {
                let flag = scheduled_waker.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    flag.store(false, Ordering::Release);
                    sync_on_main_thread(false);
                });
            }
        })));

        let controller = Rc::new(BgiSlintController::attach(&window, client, on_quit));
        controller.set_on_theme_changed(|dark| {
            on_theme_changed(dark);
        });

        // 点右上角关闭按钮时先保存窗口几何，再隐藏到系统托盘，不销毁事件循环
        window.window().on_close_requested(|| {
            MAIN_UI_RUNTIME.with(|slot| {
                if let Some(rt) = slot.borrow_mut().as_mut() {
                    if let Some(win) = rt.window.upgrade() {
                        save_window_geometry_if_normal(&win, rt);
                    }
                    rt.preview_gate.set_preview_consumer_active(false);
                }
            });
            CloseRequestResponse::HideWindow
        });

        MAIN_UI_RUNTIME.with(|slot| {
            *slot.borrow_mut() = Some(MainUiRuntime {
                window: window.as_weak(),
                controller,
                preview_gate,
                dispatcher,
                pip_active: false,
                pip_has_preview: false,
                normal_size: LogicalSize::new(DEFAULT_WINDOW_WIDTH, DEFAULT_WINDOW_HEIGHT),
                geometry_restored: false,
                last_dark_theme: None,
                icon_applied: false,
                hicon_raw,
            });
        });

        // 定时轮询命令回执、toast 过期与预览帧，避免无 waker 事件时状态滞后
        let poll_timer = Timer::default();
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(100), || {
            sync_on_main_thread(false);
        });

        Ok(Self {
            window,
            _poll_timer: poll_timer,
        })
    }

    pub fn show(&self) {
        MAIN_UI_RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow_mut().as_mut() {
                restore_window_geometry_if_needed(&self.window, rt);
            }
        });
        if let Err(err) = self.window.show() {
            tracing::error!("显示主窗口失败: {err}");
        }
        MAIN_UI_RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow_mut().as_mut() {
                apply_icon_if_needed(&self.window, rt);
                sync_theme_titlebar_if_changed(&self.window, rt);
            }
        });
        sync_on_main_thread(true);
    }

    #[allow(dead_code)]
    pub fn hide(&self) {
        MAIN_UI_RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow_mut().as_mut() {
                save_window_geometry_if_normal(&self.window, rt);
                rt.preview_gate.set_preview_consumer_active(false);
            }
        });
        let _ = self.window.hide();
    }
}

impl Drop for UiHost {
    fn drop(&mut self) {
        MAIN_UI_RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow_mut().take() {
                save_window_geometry_if_normal(&self.window, &rt);
                rt.preview_gate.set_preview_consumer_active(false);
            }
        });
    }
}

/// 主题切换即时刷新 DWM 标题栏颜色钩子（供 Slint 宿主或外部调用）。
pub fn on_theme_changed(dark: bool) {
    let _ = slint::invoke_from_event_loop(move || {
        MAIN_UI_RUNTIME.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(rt) = guard.as_mut() else {
                return;
            };
            let Some(win) = rt.window.upgrade() else {
                return;
            };
            rt.last_dark_theme = Some(dark);
            if let Some(hwnd) = extract_hwnd(&win) {
                apply_dwm_titlebar(hwnd, dark);
            }
        });
    });
}

/// 跨线程唤醒并前置显示 Slint 主窗口（供系统托盘线程调用）。
pub fn show_main_window_from_any_thread() {
    let _ = slint::invoke_from_event_loop(|| {
        MAIN_UI_RUNTIME.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(rt) = guard.as_mut() else {
                return;
            };
            let Some(win) = rt.window.upgrade() else {
                return;
            };
            restore_window_geometry_if_needed(&win, rt);
            if let Err(err) = win.show() {
                tracing::error!("唤醒主窗口失败: {err}");
            }
            apply_icon_if_needed(&win, rt);
            if let Some(hwnd) = extract_hwnd(&win) {
                unsafe {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            rt.preview_gate.set_preview_consumer_active(true);
            let pip = rt.controller.sync_from_core(&win, true);
            sync_theme_titlebar_if_changed(&win, rt);
            sync_pip_window_style(&win, rt, pip);
        });
    });
}

fn sync_on_main_thread(force: bool) {
    MAIN_UI_RUNTIME.with(|slot| {
        let mut guard = slot.borrow_mut();
        let Some(rt) = guard.as_mut() else {
            return;
        };
        let Some(win) = rt.window.upgrade() else {
            return;
        };
        let hwnd = extract_hwnd(&win);
        let visible = win.window().is_visible() && !hwnd.is_some_and(is_window_minimized);
        rt.preview_gate.set_preview_consumer_active(visible);
        if !visible {
            rt.controller.poll_background();
            return;
        }
        apply_icon_if_needed(&win, rt);
        let pip = rt.controller.sync_from_core(&win, force);
        sync_theme_titlebar_if_changed(&win, rt);
        sync_pip_window_style(&win, rt, pip);
    });
}

fn is_window_minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

fn apply_dwm_titlebar(hwnd: HWND, dark: bool) {
    let use_dark: i32 = i32::from(dark);
    let caption_color: u32 = if dark {
        CAPTION_COLOR_DARK_BGR
    } else {
        CAPTION_COLOR_LIGHT_BGR
    };
    // Win10 不支持 DWMWA_CAPTION_COLOR 时会返回错误，静默忽略以保持兼容。
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&use_dark as *const i32).cast(),
            size_of::<i32>() as u32,
        );
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            (&caption_color as *const u32).cast(),
            size_of::<u32>() as u32,
        );
    }
}

fn sync_theme_titlebar_if_changed(window: &AppWindow, rt: &mut MainUiRuntime) {
    let dark = window.get_dark_theme();
    if rt.last_dark_theme == Some(dark) {
        return;
    }
    if let Some(hwnd) = extract_hwnd(window) {
        apply_dwm_titlebar(hwnd, dark);
        rt.last_dark_theme = Some(dark);
    }
}

fn sync_pip_window_style(window: &AppWindow, rt: &mut MainUiRuntime, pip_active: bool) {
    let has_preview = window.get_has_preview();
    let mode_changed = pip_active != rt.pip_active;
    let preview_changed_in_pip = pip_active && has_preview != rt.pip_has_preview;
    if !mode_changed && !preview_changed_in_pip {
        return;
    }

    if mode_changed && pip_active {
        let scale = window.window().scale_factor().max(1.0);
        let cur = window.window().size().to_logical(scale);
        if cur.width >= 480.0 && cur.height >= 320.0 {
            rt.normal_size = cur;
        }
    }

    rt.pip_active = pip_active;
    rt.pip_has_preview = has_preview;

    if pip_active {
        let target_h = if has_preview {
            PIP_HEIGHT_WITH_PREVIEW
        } else {
            PIP_HEIGHT_NO_PREVIEW
        };
        window
            .window()
            .set_size(LogicalSize::new(PIP_WIDTH, target_h));
    } else {
        window.window().set_size(rt.normal_size);
    }

    if mode_changed && let Some(hwnd) = extract_hwnd(window) {
        let z_order = if pip_active {
            HWND_TOPMOST
        } else {
            HWND_NOTOPMOST
        };
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(z_order),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }
}

fn save_window_geometry_if_normal(window: &AppWindow, rt: &MainUiRuntime) {
    if rt.pip_active || !window.window().is_visible() {
        return;
    }
    let Some(hwnd) = extract_hwnd(window) else {
        return;
    };
    if is_window_minimized(hwnd) {
        return;
    }
    let mut rect = RECT::default();
    let (x, y) = if unsafe { GetWindowRect(hwnd, &mut rect) }.is_ok() {
        (Some(rect.left), Some(rect.top))
    } else {
        (None, None)
    };
    let scale = window.window().scale_factor().max(1.0);
    let logical = window.window().size().to_logical(scale);
    let width = (logical.width.round() >= 480.0).then_some(logical.width.round() as u32);
    let height = (logical.height.round() >= 320.0).then_some(logical.height.round() as u32);
    if width.is_some() || height.is_some() || (x.is_some() && y.is_some()) {
        let _ = rt.dispatcher.try_send(CoreCommand::SetWindowGeometry {
            x,
            y,
            width,
            height,
        });
    }
}

fn restore_window_geometry_if_needed(window: &AppWindow, rt: &mut MainUiRuntime) {
    if rt.geometry_restored {
        return;
    }
    rt.geometry_restored = true;
    let snap = rt.preview_gate.snapshot();
    if let (Some(w), Some(h)) = (snap.config.window_width, snap.config.window_height) {
        let lw = (w.max(640)) as f32;
        let lh = (h.max(420)) as f32;
        let size = LogicalSize::new(lw, lh);
        rt.normal_size = size;
        window.window().set_size(size);
    }
    if let (Some(x), Some(y)) = (snap.config.window_x, snap.config.window_y) {
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        if !monitor.is_invalid()
            && let Some(hwnd) = extract_hwnd(window)
        {
            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    0,
                    0,
                    SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
        }
    }
}

fn apply_icon_if_needed(window: &AppWindow, rt: &mut MainUiRuntime) {
    if rt.icon_applied {
        return;
    }
    let hicon = rt.hicon_raw.load(Ordering::Acquire);
    if hicon == 0 {
        return;
    }
    if let Some(hwnd) = extract_hwnd(window) {
        unsafe {
            let _ = PostMessageW(
                Some(hwnd),
                WM_SETICON,
                WPARAM(ICON_BIG as usize),
                LPARAM(hicon),
            );
            let _ = PostMessageW(
                Some(hwnd),
                WM_SETICON,
                WPARAM(ICON_SMALL as usize),
                LPARAM(hicon),
            );
        }
        rt.icon_applied = true;
    }
}

fn extract_hwnd(window: &AppWindow) -> Option<HWND> {
    let wh = window.window().window_handle();
    let handle = wh.window_handle().ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(win32) => {
            Some(HWND(win32.hwnd.get() as *mut std::ffi::c_void))
        }
        _ => None,
    }
}
