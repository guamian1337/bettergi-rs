use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::time::Duration;

use bgi_control::ControlClient;
use bgi_ui::{AppWindow, BgiSlintController};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{CloseRequestResponse, ComponentHandle, LogicalSize, Timer, TimerMode};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_NOTOPMOST, HWND_TOPMOST, ICON_BIG, ICON_SMALL, PostMessageW, SW_RESTORE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SetForegroundWindow, SetWindowPos, ShowWindow, WM_SETICON,
};

struct MainUiRuntime {
    window: slint::Weak<AppWindow>,
    controller: Rc<BgiSlintController>,
    pip_active: bool,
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
        hicon_raw: Arc<AtomicIsize>,
        on_quit: Box<dyn Fn()>,
    ) -> Result<Self, String> {
        let window = AppWindow::new().map_err(|e| format!("创建 Slint 主窗口失败: {e}"))?;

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

        // 点右上角关闭按钮时仅隐藏到系统托盘，不销毁事件循环
        window
            .window()
            .on_close_requested(|| CloseRequestResponse::HideWindow);

        MAIN_UI_RUNTIME.with(|slot| {
            *slot.borrow_mut() = Some(MainUiRuntime {
                window: window.as_weak(),
                controller,
                pip_active: false,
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
        if let Err(err) = self.window.show() {
            tracing::error!("显示主窗口失败: {err}");
        }
        MAIN_UI_RUNTIME.with(|slot| {
            if let Some(rt) = slot.borrow_mut().as_mut() {
                apply_icon_if_needed(&self.window, rt);
            }
        });
        sync_on_main_thread(true);
    }

    #[allow(dead_code)]
    pub fn hide(&self) {
        let _ = self.window.hide();
    }
}

impl Drop for UiHost {
    fn drop(&mut self) {
        MAIN_UI_RUNTIME.with(|slot| {
            *slot.borrow_mut() = None;
        });
    }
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
            let pip = rt.controller.sync_from_core(&win, true);
            sync_pip_window_style(&win, &mut rt.pip_active, pip);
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
        if win.window().is_visible() {
            apply_icon_if_needed(&win, rt);
        }
        let pip = rt.controller.sync_from_core(&win, force);
        sync_pip_window_style(&win, &mut rt.pip_active, pip);
    });
}

fn sync_pip_window_style(window: &AppWindow, prev_pip: &mut bool, pip_active: bool) {
    if pip_active == *prev_pip {
        return;
    }
    *prev_pip = pip_active;

    if pip_active {
        window.window().set_size(LogicalSize::new(360.0, 260.0));
    } else {
        window.window().set_size(LogicalSize::new(1120.0, 740.0));
    }

    if let Some(hwnd) = extract_hwnd(window) {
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
