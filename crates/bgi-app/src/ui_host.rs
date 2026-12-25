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
    cached_hwnd: Option<HWND>,
    hicon_raw: Arc<AtomicIsize>,
    tray_available: Arc<AtomicBool>,
    on_quit: Box<dyn Fn()>,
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
        tray_available: Arc<AtomicBool>,
        on_quit: Box<dyn Fn()>,
    ) -> Result<Self, String> {
        let window = AppWindow::new().map_err(|e| format!("创建 Slint 主窗口失败: {e}"))?;
        let preview_gate = client.overlay_reader();

        let scheduled = Arc::new(AtomicBool::new(false));
        let scheduled_waker = scheduled.clone();
        client.waker_slot().set(Some(Arc::new(move || {
            if !scheduled_waker.swap(true, Ordering::AcqRel) {
                let flag = scheduled_waker.clone();
                if let Err(err) = slint::invoke_from_event_loop(move || {
                    flag.store(false, Ordering::Release);
                    sync_on_main_thread(false);
                }) {
                    scheduled_waker.store(false, Ordering::Release);
                    tracing::warn!("Slint waker invoke_from_event_loop 失败: {err}");
                }
            }
        })));

        let controller = Rc::new(BgiSlintController::attach(&window, client, Box::new(|| {
            let _ = slint::quit_event_loop();
        })));
        controller.set_on_theme_changed(|dark| {
            on_theme_changed(dark);
        });

        // 点右上角关闭按钮时先保存窗口几何；托盘可用则隐藏到托盘，不可用则直接退出避免失联
        window.window().on_close_requested(|| {
            let should_quit = MAIN_UI_RUNTIME.with(|slot| {
                let Ok(mut guard) = slot.try_borrow_mut() else {
                    tracing::warn!("on_close_requested 检测到 MAIN_UI_RUNTIME 重入借用，跳过几何保存");
                    return false;
                };
                if let Some(rt) = guard.as_mut() {
                    if let Some(win) = rt.window.upgrade() {
                        save_window_geometry_if_normal(&win, rt);
                    }
                    rt.preview_gate.set_preview_consumer_active(false);
                    if !rt.tray_available.load(Ordering::Acquire) {
                        (rt.on_quit)();
                        return true;
                    }
                }
                false
            });
            if should_quit {
                tracing::warn!("系统托盘不可用，关闭主窗口直接退出 BetterGI-RS");
            }
            CloseRequestResponse::HideWindow
        });

        MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!("UiHost::create 检测到 MAIN_UI_RUNTIME 重入借用，跳过运行时注册");
                return;
            };
            *guard = Some(MainUiRuntime {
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
                cached_hwnd: None,
                hicon_raw,
                tray_available,
                on_quit,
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
        let pending_restore = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!("UiHost::show 检测到 MAIN_UI_RUNTIME 重入借用，跳过几何恢复");
                return None;
            };
            guard
                .as_mut()
                .and_then(|rt| take_window_geometry_restore(&self.window, rt))
        });
        if let Some(pending) = pending_restore {
            apply_window_geometry_restore(&self.window, pending);
        }
        if let Err(err) = self.window.show() {
            tracing::error!("显示主窗口失败: {err}");
        }
        let theme_update = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!("UiHost::show 检测到 MAIN_UI_RUNTIME 重入借用，跳过图标与标题栏同步");
                return None;
            };
            let rt = guard.as_mut()?;
            apply_icon_if_needed(&self.window, rt);
            take_theme_titlebar_update(&self.window, rt)
        });
        if let Some((hwnd, dark)) = theme_update {
            apply_dwm_titlebar(hwnd, dark);
        }
        sync_on_main_thread(true);
    }
}

impl Drop for UiHost {
    fn drop(&mut self) {
        MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!("UiHost::drop 检测到 MAIN_UI_RUNTIME 重入借用，跳过运行时清理");
                return;
            };
            if let Some(rt) = guard.take() {
                save_window_geometry_if_normal(&self.window, &rt);
                rt.preview_gate.set_preview_consumer_active(false);
            }
        });
    }
}

/// 主题切换即时刷新 DWM 标题栏颜色钩子（供 Slint 宿主或外部调用）。
pub fn on_theme_changed(dark: bool) {
    if let Err(err) = slint::invoke_from_event_loop(move || {
        let hwnd_opt = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!("on_theme_changed 检测到 MAIN_UI_RUNTIME 重入借用，跳过标题栏主题更新");
                return None;
            };
            let Some(rt) = guard.as_mut() else {
                return None;
            };
            let Some(win) = rt.window.upgrade() else {
                return None;
            };
            rt.last_dark_theme = Some(dark);
            get_or_cache_hwnd(&win, rt)
        });
        if let Some(hwnd) = hwnd_opt {
            apply_dwm_titlebar(hwnd, dark);
        }
    }) {
        tracing::warn!(?err, "failed to schedule UI callback on event loop");
    }
}

/// 跨线程唤醒并前置显示 Slint 主窗口（供系统托盘线程调用）。
pub fn show_main_window_from_any_thread() {
    if let Err(err) = slint::invoke_from_event_loop(|| {
        let prepared = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!(
                    "show_main_window_from_any_thread 检测到 MAIN_UI_RUNTIME 重入借用，跳过窗口唤醒"
                );
                return None;
            };
            let Some(rt) = guard.as_mut() else {
                return None;
            };
            let Some(win) = rt.window.upgrade() else {
                return None;
            };
            let pending_restore = take_window_geometry_restore(&win, rt);
            Some((win, Rc::clone(&rt.controller), pending_restore))
        });
        let Some((win, controller, pending_restore)) = prepared else {
            return;
        };
        if let Some(pending) = pending_restore {
            apply_window_geometry_restore(&win, pending);
        }
        if let Err(err) = win.show() {
            tracing::error!("唤醒主窗口失败: {err}");
        }
        let hwnd_opt = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!(
                    "show_main_window_from_any_thread 检测到 MAIN_UI_RUNTIME 重入借用，跳过图标应用与 HWND 获取"
                );
                return None;
            };
            let Some(rt) = guard.as_mut() else {
                return None;
            };
            apply_icon_if_needed(&win, rt);
            get_or_cache_hwnd(&win, rt)
        });
        if let Some(hwnd) = hwnd_opt {
            unsafe {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
        let pip = controller.sync_from_core(&win, true);
        let pending_style = MAIN_UI_RUNTIME.with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                tracing::warn!(
                    "show_main_window_from_any_thread 检测到 MAIN_UI_RUNTIME 重入借用，跳过标题栏与画中画同步"
                );
                return None;
            };
            let rt = guard.as_mut()?;
            Some((
                take_theme_titlebar_update(&win, rt),
                take_pip_window_update(&win, rt, pip),
            ))
        });
        if let Some((theme_update, pip_update)) = pending_style {
            if let Some((hwnd, dark)) = theme_update {
                apply_dwm_titlebar(hwnd, dark);
            }
            if let Some(update) = pip_update {
                apply_pip_window_update(&win, update);
            }
        }
    }) {
        tracing::warn!(?err, "failed to schedule UI callback on event loop");
    }
}

fn sync_on_main_thread(force: bool) {
    let prepared = MAIN_UI_RUNTIME.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            tracing::warn!("sync_on_main_thread 检测到 MAIN_UI_RUNTIME 重入借用，跳过本次同步");
            return None;
        };
        let Some(rt) = guard.as_mut() else {
            return None;
        };
        let Some(win) = rt.window.upgrade() else {
            return None;
        };
        let hwnd = get_or_cache_hwnd(&win, rt);
        let visible = win.window().is_visible() && !hwnd.is_some_and(is_window_minimized);
        if !visible {
            rt.preview_gate.set_preview_consumer_active(false);
        } else {
            apply_icon_if_needed(&win, rt);
        }
        Some((win, Rc::clone(&rt.controller), visible))
    });
    let Some((win, controller, visible)) = prepared else {
        return;
    };
    if !visible {
        controller.poll_background();
        return;
    }
    let pip = controller.sync_from_core(&win, force);
    let pending_style = MAIN_UI_RUNTIME.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else {
            tracing::warn!(
                "sync_on_main_thread 检测到 MAIN_UI_RUNTIME 重入借用，跳过标题栏与画中画同步"
            );
            return None;
        };
        let rt = guard.as_mut()?;
        Some((
            take_theme_titlebar_update(&win, rt),
            take_pip_window_update(&win, rt, pip),
        ))
    });
    if let Some((theme_update, pip_update)) = pending_style {
        if let Some((hwnd, dark)) = theme_update {
            apply_dwm_titlebar(hwnd, dark);
        }
        if let Some(update) = pip_update {
            apply_pip_window_update(&win, update);
        }
    }
}

fn get_or_cache_hwnd(win: &AppWindow, rt: &mut MainUiRuntime) -> Option<HWND> {
    if rt.cached_hwnd.is_none() {
        rt.cached_hwnd = extract_hwnd(win);
    }
    rt.cached_hwnd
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

#[derive(Debug, Clone, Copy, PartialEq)]
struct PipTransitionPlan {
    new_normal_size: Option<LogicalSize>,
    target_size: LogicalSize,
    set_topmost: Option<bool>,
}

fn plan_pip_transition(
    pip_active: bool,
    has_preview: bool,
    prev_pip_active: bool,
    prev_has_preview: bool,
    current_logical_size: Option<LogicalSize>,
    saved_normal_size: LogicalSize,
) -> Option<PipTransitionPlan> {
    let mode_changed = pip_active != prev_pip_active;
    let preview_changed_in_pip = pip_active && has_preview != prev_has_preview;
    if !mode_changed && !preview_changed_in_pip {
        return None;
    }

    let new_normal_size = if mode_changed && pip_active {
        current_logical_size.filter(|cur| cur.width >= 480.0 && cur.height >= 320.0)
    } else {
        None
    };

    let target_size = if pip_active {
        let target_h = if has_preview {
            PIP_HEIGHT_WITH_PREVIEW
        } else {
            PIP_HEIGHT_NO_PREVIEW
        };
        LogicalSize::new(PIP_WIDTH, target_h)
    } else {
        saved_normal_size
    };

    let set_topmost = mode_changed.then_some(pip_active);
    Some(PipTransitionPlan {
        new_normal_size,
        target_size,
        set_topmost,
    })
}

fn clamp_restored_window_size(width: Option<u32>, height: Option<u32>) -> Option<LogicalSize> {
    let (w, h) = (width?, height?);
    Some(LogicalSize::new(w.max(640) as f32, h.max(420) as f32))
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct GeometryRestorePlan {
    target_size: Option<LogicalSize>,
    target_pos: Option<(i32, i32)>,
}

fn plan_window_geometry_restore(
    already_restored: bool,
    width: Option<u32>,
    height: Option<u32>,
    x: Option<i32>,
    y: Option<i32>,
) -> Option<GeometryRestorePlan> {
    if already_restored {
        return None;
    }
    let target_size = clamp_restored_window_size(width, height);
    let target_pos = match (x, y) {
        (Some(px), Some(py)) => Some((px, py)),
        _ => None,
    };
    Some(GeometryRestorePlan {
        target_size,
        target_pos,
    })
}

struct PendingPipApply {
    target_size: LogicalSize,
    topmost_update: Option<(HWND, bool)>,
}

struct PendingGeometryRestore {
    target_size: Option<LogicalSize>,
    target_pos: Option<(HWND, i32, i32)>,
}

fn take_theme_titlebar_update(window: &AppWindow, rt: &mut MainUiRuntime) -> Option<(HWND, bool)> {
    let dark = window.get_dark_theme();
    if rt.last_dark_theme == Some(dark) {
        return None;
    }
    let hwnd = get_or_cache_hwnd(window, rt)?;
    rt.last_dark_theme = Some(dark);
    Some((hwnd, dark))
}

fn take_pip_window_update(
    window: &AppWindow,
    rt: &mut MainUiRuntime,
    pip_active: bool,
) -> Option<PendingPipApply> {
    let has_preview = window.global::<bgi_ui::ShellStore>().get_has_preview();
    let current_size = (pip_active && !rt.pip_active).then(|| {
        let scale = window.window().scale_factor().max(1.0);
        window.window().size().to_logical(scale)
    });
    let plan = plan_pip_transition(
        pip_active,
        has_preview,
        rt.pip_active,
        rt.pip_has_preview,
        current_size,
        rt.normal_size,
    )?;
    if let Some(normal) = plan.new_normal_size {
        rt.normal_size = normal;
    }
    rt.pip_active = pip_active;
    rt.pip_has_preview = has_preview;
    let topmost_update = plan
        .set_topmost
        .and_then(|topmost| get_or_cache_hwnd(window, rt).map(|hwnd| (hwnd, topmost)));
    Some(PendingPipApply {
        target_size: plan.target_size,
        topmost_update,
    })
}

fn apply_pip_window_update(window: &AppWindow, update: PendingPipApply) {
    window.window().set_size(update.target_size);
    if let Some((hwnd, topmost)) = update.topmost_update {
        let z_order = if topmost {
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
    let Some(hwnd) = rt.cached_hwnd.or_else(|| extract_hwnd(window)) else {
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
        if let Err(err) = rt.dispatcher.try_send(CoreCommand::SetWindowGeometry {
            x,
            y,
            width,
            height,
        }) {
            tracing::warn!(?err, "failed to persist window geometry");
        }
    }
}

fn take_window_geometry_restore(
    window: &AppWindow,
    rt: &mut MainUiRuntime,
) -> Option<PendingGeometryRestore> {
    if rt.geometry_restored {
        return None;
    }
    let snap = rt.preview_gate.snapshot();
    let plan = plan_window_geometry_restore(
        rt.geometry_restored,
        snap.config.window_width,
        snap.config.window_height,
        snap.config.window_x,
        snap.config.window_y,
    )?;
    rt.geometry_restored = true;
    if let Some(size) = plan.target_size {
        rt.normal_size = size;
    }
    let target_pos = plan
        .target_pos
        .and_then(|(x, y)| get_or_cache_hwnd(window, rt).map(|hwnd| (hwnd, x, y)));
    Some(PendingGeometryRestore {
        target_size: plan.target_size,
        target_pos,
    })
}

fn apply_window_geometry_restore(window: &AppWindow, pending: PendingGeometryRestore) {
    if let Some(size) = pending.target_size {
        window.window().set_size(size);
    }
    if let Some((hwnd, x, y)) = pending.target_pos {
        let monitor = unsafe { MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONULL) };
        if !monitor.is_invalid() {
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
    if let Some(hwnd) = get_or_cache_hwnd(window, rt) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_pip_transition_noop_when_state_unchanged() {
        let normal = LogicalSize::new(1120.0, 740.0);
        assert_eq!(
            plan_pip_transition(false, false, false, true, None, normal),
            None
        );
        assert_eq!(
            plan_pip_transition(true, true, true, true, None, normal),
            None
        );
    }

    #[test]
    fn plan_pip_transition_enter_pip_saves_valid_normal_size_and_sets_topmost() {
        let normal = LogicalSize::new(1120.0, 740.0);
        let cur = LogicalSize::new(1280.0, 800.0);
        let plan = plan_pip_transition(true, true, false, false, Some(cur), normal)
            .expect("should produce transition plan");
        assert_eq!(plan.new_normal_size, Some(cur));
        assert_eq!(
            plan.target_size,
            LogicalSize::new(PIP_WIDTH, PIP_HEIGHT_WITH_PREVIEW)
        );
        assert_eq!(plan.set_topmost, Some(true));
    }

    #[test]
    fn plan_pip_transition_enter_pip_ignores_tiny_window_and_updates_preview_height() {
        let normal = LogicalSize::new(1120.0, 740.0);
        let tiny = LogicalSize::new(360.0, 200.0);
        let enter = plan_pip_transition(true, false, false, false, Some(tiny), normal)
            .expect("enter pip without preview");
        assert_eq!(enter.new_normal_size, None);
        assert_eq!(
            enter.target_size,
            LogicalSize::new(PIP_WIDTH, PIP_HEIGHT_NO_PREVIEW)
        );
        assert_eq!(enter.set_topmost, Some(true));

        let toggle_preview = plan_pip_transition(true, true, true, false, None, normal)
            .expect("preview changed in pip");
        assert_eq!(toggle_preview.new_normal_size, None);
        assert_eq!(
            toggle_preview.target_size,
            LogicalSize::new(PIP_WIDTH, PIP_HEIGHT_WITH_PREVIEW)
        );
        assert_eq!(toggle_preview.set_topmost, None);
    }

    #[test]
    fn plan_pip_transition_exit_pip_restores_normal_size_and_clears_topmost() {
        let saved = LogicalSize::new(1280.0, 760.0);
        let plan = plan_pip_transition(false, true, true, true, None, saved)
            .expect("should exit pip");
        assert_eq!(plan.new_normal_size, None);
        assert_eq!(plan.target_size, saved);
        assert_eq!(plan.set_topmost, Some(false));
    }

    #[test]
    fn clamp_restored_window_size_enforces_minimum_bounds() {
        assert_eq!(clamp_restored_window_size(Some(800), None), None);
        assert_eq!(clamp_restored_window_size(None, Some(600)), None);
        assert_eq!(
            clamp_restored_window_size(Some(320), Some(200)),
            Some(LogicalSize::new(640.0, 420.0))
        );
        assert_eq!(
            clamp_restored_window_size(Some(1440), Some(900)),
            Some(LogicalSize::new(1440.0, 900.0))
        );
    }

    #[test]
    fn plan_window_geometry_restore_skips_when_already_restored_or_partial_pos() {
        assert_eq!(
            plan_window_geometry_restore(true, Some(1024), Some(768), Some(10), Some(20)),
            None
        );

        let partial = plan_window_geometry_restore(false, Some(500), Some(300), Some(100), None)
            .expect("should restore size only");
        assert_eq!(partial.target_size, Some(LogicalSize::new(640.0, 420.0)));
        assert_eq!(partial.target_pos, None);

        let full = plan_window_geometry_restore(false, None, None, Some(-50), Some(40))
            .expect("should restore pos only");
        assert_eq!(full.target_size, None);
        assert_eq!(full.target_pos, Some((-50, 40)));
    }
}

