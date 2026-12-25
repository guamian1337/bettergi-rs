use std::cell::RefCell;
use std::num::NonZeroIsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use bgi_control::{CommandDispatcher, CoreCommand, OverlayReader};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, HBITMAP,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, GetCursorPos, HICON, ICONINFO,
    IDI_APPLICATION, LoadIconW, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MF_UNCHECKED,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_COMMAND,
    WM_DESTROY, WM_LBUTTONDBLCLK, WM_RBUTTONUP, WNDCLASSW,
};
use windows::core::{PCWSTR, w};

const LOGO_PNG: &[u8] = include_bytes!("../../../assets/logo.png");

pub const WM_APP_TRAY: u32 = WM_APP + 10;
pub const WM_APP_OPEN_UI: u32 = WM_APP + 11;
pub const WM_APP_CAPTURE_ONCE: u32 = WM_APP + 12;
pub const WM_APP_EMERGENCY_STOP: u32 = WM_APP + 13;

const CMD_STATUS: usize = 1000;
const CMD_OPEN_UI: usize = 1001;
const CMD_CAPTURE_ONCE: usize = 1002;
const CMD_EMERGENCY_STOP: usize = 1003;
const CMD_QUIT: usize = 1004;
const CMD_TOGGLE_AUTO_PICK: usize = 1005;
const CMD_TOGGLE_AUTO_SKIP: usize = 1006;

static TASKBAR_CREATED_MSG: AtomicU32 = AtomicU32::new(0);

struct TrayContext {
    reader: OverlayReader,
    dispatcher: CommandDispatcher,
    hicon: HICON,
    last_tip: String,
    available: Arc<AtomicBool>,
}

fn add_tray_icon(hwnd: HWND, hicon: HICON, tip: &str) -> bool {
    let mut nid = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_APP_TRAY,
        hIcon: hicon,
        ..Default::default()
    };
    write_nid_tip(&mut nid, tip);
    unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() }
}

thread_local! {
    static TRAY_CONTEXT: RefCell<Option<TrayContext>> = const { RefCell::new(None) };
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn write_nid_tip(nid: &mut NOTIFYICONDATAW, text: &str) {
    nid.szTip.fill(0);
    let max_units = nid.szTip.len().saturating_sub(1);
    let encoded: Vec<u16> = text.encode_utf16().take(max_units).collect();
    nid.szTip[..encoded.len()].copy_from_slice(&encoded);
}

fn format_status_label(snap: &bgi_control::UiSnapshot) -> String {
    if let Some(s) = crate::format_task_status_suffix(&snap.task_state) {
        s
    } else if snap.capturer_active {
        "截图器运行中".to_string()
    } else if snap.preview_enabled {
        "抓图预览中".to_string()
    } else {
        "待命中".to_string()
    }
}

pub struct TrayHost {
    pub hwnd: HWND,
    pub hicon: HICON,
    owns_icon: bool,
    last_tooltip: RefCell<String>,
}

impl TrayHost {
    pub fn create(
        overlay_reader: OverlayReader,
        dispatcher: CommandDispatcher,
        tray_available: Arc<AtomicBool>,
    ) -> windows::core::Result<Self> {
        let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }?.into();
        let class_name: PCWSTR = w!("BetterGI_RS_TrayHost");
        let tb_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        TASKBAR_CREATED_MSG.store(tb_msg, Ordering::Release);

        let (hicon, owns_icon) = create_logo_hicon()
            .map(|h| (h, true))
            .unwrap_or_else(|| unsafe {
                (LoadIconW(None, IDI_APPLICATION).unwrap_or_default(), false)
            });

        let wc = WNDCLASSW {
            lpfnWndProc: Some(tray_wnd_proc),
            hInstance: hinstance,
            hIcon: hicon,
            lpszClassName: class_name,
            ..Default::default()
        };
        unsafe {
            RegisterClassW(&wc);
        }

        let hwnd = unsafe {
            CreateWindowExW(
                Default::default(),
                class_name,
                w!("BetterGI-RS Tray"),
                Default::default(),
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinstance),
                None,
            )
        }?;

        let initial_tip = format!("BetterGI-RS [PID:{}] 待命中", std::process::id());
        let added = add_tray_icon(hwnd, hicon, &initial_tip);
        tray_available.store(added, Ordering::Release);
        if !added {
            tracing::warn!("Shell_NotifyIconW(NIM_ADD) 失败，关闭主窗口将直接退出（等待 TaskbarCreated 恢复）");
        }

        TRAY_CONTEXT.with(|slot| {
            *slot.borrow_mut() = Some(TrayContext {
                reader: overlay_reader,
                dispatcher,
                hicon,
                last_tip: initial_tip.clone(),
                available: tray_available,
            });
        });

        Ok(Self {
            hwnd,
            hicon,
            owns_icon,
            last_tooltip: RefCell::new(initial_tip),
        })
    }

    pub fn update_tooltip(&self) {
        let next_tip = TRAY_CONTEXT.with(|slot| {
            let mut guard = slot.borrow_mut();
            let Some(ctx) = guard.as_mut() else {
                return None;
            };
            let snap = ctx.reader.snapshot();
            let status = format_status_label(&snap);
            let win_tag = snap
                .selected_window
                .as_ref()
                .map(|w| w.process_name.as_str())
                .unwrap_or("未绑定");
            Some(format!(
                "BetterGI-RS [PID:{}] {} | {}",
                std::process::id(),
                status,
                win_tag
            ))
        });

        let Some(tip) = next_tip else {
            return;
        };
        if *self.last_tooltip.borrow() == tip {
            return;
        }
        *self.last_tooltip.borrow_mut() = tip.clone();
        TRAY_CONTEXT.with(|slot| {
            if let Some(ctx) = slot.borrow_mut().as_mut() {
                ctx.last_tip = tip.clone();
            }
        });

        let mut nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            uFlags: NIF_TIP,
            ..Default::default()
        };
        write_nid_tip(&mut nid, &tip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        TRAY_CONTEXT.with(|slot| {
            *slot.borrow_mut() = None;
        });
        let nid = NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: 1,
            ..Default::default()
        };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
            }
            if self.owns_icon && !self.hicon.is_invalid() {
                let _ = DestroyIcon(self.hicon);
            }
        }
    }
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let tb_created = TASKBAR_CREATED_MSG.load(Ordering::Acquire);
    if tb_created != 0 && msg == tb_created {
        TRAY_CONTEXT.with(|slot| {
            if let Some(ctx) = slot.borrow().as_ref() {
                let restored = add_tray_icon(hwnd, ctx.hicon, &ctx.last_tip);
                ctx.available.store(restored, Ordering::Release);
                if restored {
                    tracing::info!("检测到资源管理器重启，已重建系统托盘图标");
                }
            }
        });
        return LRESULT(0);
    }
    match msg {
        WM_APP_TRAY => {
            let event = (lparam.0 & 0xFFFF) as u32;
            if event == WM_LBUTTONDBLCLK {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_OPEN_UI, WPARAM(0), LPARAM(0));
                }
            } else if event == WM_RBUTTONUP {
                show_context_menu(hwnd);
            }
            LRESULT(0)
        }
        WM_COMMAND => {
            let cmd = wparam.0 & 0xFFFF;
            match cmd {
                CMD_OPEN_UI => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_OPEN_UI, WPARAM(0), LPARAM(0));
                },
                CMD_CAPTURE_ONCE => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_CAPTURE_ONCE, WPARAM(0), LPARAM(0));
                },
                CMD_EMERGENCY_STOP => unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_APP_EMERGENCY_STOP, WPARAM(0), LPARAM(0));
                },
                CMD_TOGGLE_AUTO_PICK => {
                    TRAY_CONTEXT.with(|slot| {
                        if let Some(ctx) = slot.borrow_mut().as_mut() {
                            let cur = ctx.reader.snapshot().config.pathing_auto_pick;
                            let _ = ctx.dispatcher.try_send(CoreCommand::SetPathingAutoPick(!cur));
                        }
                    });
                }
                CMD_TOGGLE_AUTO_SKIP => {
                    TRAY_CONTEXT.with(|slot| {
                        if let Some(ctx) = slot.borrow_mut().as_mut() {
                            let cur = ctx.reader.snapshot().config.auto_skip;
                            let _ = ctx.dispatcher.try_send(CoreCommand::SetAutoSkipEnabled(!cur));
                        }
                    });
                }
                CMD_QUIT => {
                    TRAY_CONTEXT.with(|slot| {
                        if let Some(ctx) = slot.borrow().as_ref()
                            && let Err(err) = ctx.dispatcher.try_send(CoreCommand::EmergencyStop)
                        {
                            tracing::warn!("托盘退出前发送急停命令失败: {err}");
                        }
                    });
                    unsafe {
                        PostQuitMessage(0);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => LRESULT(0),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn show_context_menu(hwnd: HWND) {
    let Ok(menu) = (unsafe { CreatePopupMenu() }) else {
        return;
    };
    let (status_text, auto_pick, auto_skip) = TRAY_CONTEXT.with(|slot| {
        if let Some(ctx) = slot.borrow_mut().as_mut() {
            let snap = ctx.reader.snapshot();
            (
                format!("状态: {} [PID:{}]", format_status_label(&snap), std::process::id()),
                snap.config.pathing_auto_pick,
                snap.config.auto_skip,
            )
        } else {
            (format!("状态: 未知 [PID:{}]", std::process::id()), false, false)
        }
    });
    let status_wide = to_wide_null(&status_text);
    let pick_flags = MF_STRING | if auto_pick { MF_CHECKED } else { MF_UNCHECKED };
    let skip_flags = MF_STRING | if auto_skip { MF_CHECKED } else { MF_UNCHECKED };

    unsafe {
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_GRAYED,
            CMD_STATUS,
            PCWSTR(status_wide.as_ptr()),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_OPEN_UI, w!("打开主界面"));
        let _ = AppendMenuW(menu, pick_flags, CMD_TOGGLE_AUTO_PICK, w!("自动拾取"));
        let _ = AppendMenuW(menu, skip_flags, CMD_TOGGLE_AUTO_SKIP, w!("自动剧情"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_CAPTURE_ONCE, w!("单帧抓图测试"));
        let _ = AppendMenuW(menu, MF_STRING, CMD_EMERGENCY_STOP, w!("急停 (释放按键)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(menu, MF_STRING, CMD_QUIT, w!("彻底退出 BetterGI"));

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);
        let _ = TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
    }
}

fn create_logo_hicon() -> Option<HICON> {
    let img = image::load_from_memory(LOGO_PNG).ok()?;
    let resized = img
        .resize_exact(32, 32, image::imageops::FilterType::Triangle)
        .to_rgba8();

    let hdc = unsafe { CreateCompatibleDC(None) };
    if hdc.is_invalid() {
        return None;
    }

    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 32,
            biHeight: -32,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        bmiColors: [Default::default()],
    };

    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
    let color_bmp: HBITMAP =
        unsafe { CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        unsafe {
            let _ = DeleteObject(color_bmp.into());
            let _ = DeleteDC(hdc);
        }
        return None;
    }

    let dst = unsafe { std::slice::from_raw_parts_mut(bits as *mut u8, 32 * 32 * 4) };
    for (i, px) in resized.pixels().enumerate() {
        let base = i * 4;
        dst[base] = px[2];
        dst[base + 1] = px[1];
        dst[base + 2] = px[0];
        dst[base + 3] = px[3];
    }

    let mask_bytes = [0u8; 32 * 4];
    let mask_bmp = unsafe { CreateBitmap(32, 32, 1, 1, Some(mask_bytes.as_ptr() as *const _)) };

    let info = ICONINFO {
        fIcon: true.into(),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask_bmp,
        hbmColor: color_bmp,
    };

    let icon = unsafe { CreateIconIndirect(&info) }.ok();
    unsafe {
        if !mask_bmp.is_invalid() {
            let _ = DeleteObject(mask_bmp.into());
        }
        let _ = DeleteObject(color_bmp.into());
        let _ = DeleteDC(hdc);
    }
    let _ = NonZeroIsize::new(icon.map(|i| i.0 as isize).unwrap_or(0))?;
    icon
}
