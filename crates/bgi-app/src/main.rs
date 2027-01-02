#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture_host;
mod capture_service;
mod combat_vision;
mod commands;
mod config_store;
mod core;
mod crafting_bench;
mod cv_service;
mod daily_suite;
mod domain_leyline;
mod fight_host;
mod fishing_host;
mod game_loading;
mod logging;
mod html_mask_host;
mod http_client;
mod mask_overlay;
mod mining_host;
mod notifier;
mod orient_recorder;
mod overlay_features;
mod pathing_actions;
mod pathing_host;
mod quick_tasks;
mod script_group;
mod script_macro;
mod script_repo;
mod shell_dialogs;
mod skill_cd;
mod stygian;
mod task_runtime;
mod telemetry;
mod tray;
mod trigger_runtime;
mod ui_host;
#[cfg(test)]
mod ui_preview;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use bgi_control::{CoreCommand, UiSnapshot, create_control_bus};
#[cfg(not(feature = "sys-alloc"))]
use mimalloc::MiMalloc;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LPARAM, WPARAM,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, GetSystemMetrics, KillTimer, MB_ICONINFORMATION, MB_OK, MSG,
    MessageBoxW, PM_REMOVE, PeekMessageW, PostThreadMessageW, SM_REMOTESESSION, SetTimer,
    TranslateMessage, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_QUIT, WM_TIMER,
};
use windows::core::{PCWSTR, w};

use crate::core::{StartupAction, StartupRequest, spawn_core_actor};
use crate::tray::{TrayHost, WM_APP_CAPTURE_ONCE, WM_APP_EMERGENCY_STOP, WM_APP_OPEN_UI};
use crate::ui_host::{UiHost, show_main_window_from_any_thread};

#[cfg(not(feature = "sys-alloc"))]
#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

#[cfg(feature = "sys-alloc")]
#[global_allocator]
static GLOBAL: std::alloc::System = std::alloc::System;

const OVERLAY_SYNC_TIMER_ID: usize = 9001;

fn single_instance_mutex_name(data_root: &std::path::Path) -> String {
    let canonical = std::fs::canonicalize(data_root).unwrap_or_else(|_| data_root.to_path_buf());
    let mut norm = canonical.to_string_lossy().replace('/', "\\");
    if let Some(stripped) = norm.strip_prefix("\\\\?\\") {
        norm = stripped.to_string();
    }
    while norm.len() > 3 && norm.ends_with('\\') {
        norm.pop();
    }
    let lowered = norm.to_ascii_lowercase();
    // FNV-1a 64-bit hash: stable across runs & Rust versions.
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in lowered.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("Local\\BetterGI_RS_SingleInstance_{hash:016x}")
}

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

enum SingleInstanceResult {
    Acquired(SingleInstanceGuard),
    AlreadyExists,
    Error(String),
}

fn acquire_single_instance_mutex(name: &str) -> SingleInstanceResult {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    let handle = match unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr())) } {
        Ok(h) => h,
        Err(err) => return SingleInstanceResult::Error(err.to_string()),
    };
    let last_err = unsafe { GetLastError() };
    if last_err == ERROR_ALREADY_EXISTS {
        unsafe {
            let _ = CloseHandle(handle);
        }
        return SingleInstanceResult::AlreadyExists;
    }
    SingleInstanceResult::Acquired(SingleInstanceGuard(handle))
}

const CLI_HELP_TEXT: &str = "\
BetterGI-RS 命令行用法:
  bettergi.exe [选项] [动作]

实例与界面选项:
  --profile <名称>               指定独立配置档案目录
  --data-dir <路径>              指定独立数据目录
  --minimized                    启动后最小化到系统托盘
  --software-ui                  强制使用 CPU 软件渲染 UI

自动化动作（互斥，大小写不敏感）:
  --start | start | bettergi://start
                                 绑定游戏窗口并开启抓帧（支持联动启动）
  --start-one-dragon [配置名] | startOneDragon [配置名]
                                 执行一条龙任务（配置名不匹配时回退当前配置）
  --start-groups <组1> [组2...] | --startGroups <组1> [组2...]
                                 顺序执行一个或多个配置组（也支持逗号分隔）

结束与帮助:
  --exit-after                   配合 --start-one-dragon / --start-groups，完成后自动退出
  -h, --help                     显示本帮助信息并退出

说明:
  - 多开请为各实例传入不同的 --profile 或 --data-dir。
  - 若同数据目录实例已在运行，自动化参数不会弹窗阻塞，将输出错误并以退出码 1 退出。
";

#[cfg(windows)]
fn attach_parent_console() -> bool {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    unsafe extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
    }
    unsafe { AttachConsole(ATTACH_PARENT_PROCESS) != 0 }
}

#[cfg(not(windows))]
fn attach_parent_console() -> bool {
    false
}

fn show_cli_help() {
    if cfg!(debug_assertions) || attach_parent_console() {
        println!("{CLI_HELP_TEXT}");
    } else {
        let text: Vec<u16> = CLI_HELP_TEXT
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                w!("BetterGI-RS 命令行帮助"),
                MB_OK | MB_ICONINFORMATION,
            );
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CliArgs {
    show_help: bool,
    start_minimized: bool,
    software_ui: bool,
    profile: Option<String>,
    data_dir: Option<String>,
    startup_action: Option<StartupAction>,
    exit_after: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CliError(String);

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn set_startup_action(out: &mut CliArgs, action: StartupAction) -> Result<(), CliError> {
    if out.startup_action.is_some() {
        return Err(CliError(
            "不能同时指定多个启动动作（--start / --start-one-dragon / --start-groups）".into(),
        ));
    }
    out.startup_action = Some(action);
    Ok(())
}

fn push_group_tokens(out: &mut Vec<String>, raw: &str) {
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
}

fn parse_cli_args_from(args: impl IntoIterator<Item = String>) -> Result<CliArgs, CliError> {
    let mut out = CliArgs::default();
    let mut iter = args.into_iter().peekable();
    let mut has_positional = false;

    while let Some(arg) = iter.next() {
        let lower = arg.to_ascii_lowercase();
        if lower == "-h" || lower == "--help" {
            out.show_help = true;
            return Ok(out);
        } else if lower == "--minimized" {
            out.start_minimized = true;
        } else if lower == "--software-ui" {
            out.software_ui = true;
        } else if lower == "--exit-after" {
            out.exit_after = true;
        } else if lower == "--profile" {
            out.profile = iter.next();
        } else if let Some((_, val)) = arg.split_once('=')
            && lower.starts_with("--profile=")
        {
            out.profile = Some(val.to_string());
        } else if lower == "--data-dir" {
            out.data_dir = iter.next();
        } else if let Some((_, val)) = arg.split_once('=')
            && lower.starts_with("--data-dir=")
        {
            out.data_dir = Some(val.to_string());
        } else if lower == "--start"
            || (!has_positional && (lower == "start" || lower == "bettergi://start"))
        {
            has_positional = true;
            set_startup_action(&mut out, StartupAction::StartCapture)?;
        } else if lower == "--start-one-dragon"
            || lower == "--startonedragon"
            || (!has_positional && lower == "startonedragon")
        {
            has_positional = true;
            let config_name = match iter.peek() {
                Some(next) if !next.starts_with('-') && !next.trim().is_empty() => {
                    iter.next().map(|s| s.trim().to_string())
                }
                _ => None,
            };
            set_startup_action(&mut out, StartupAction::StartOneDragon { config_name })?;
        } else if let Some((_, val)) = arg.split_once('=')
            && (lower.starts_with("--start-one-dragon=") || lower.starts_with("--startonedragon="))
        {
            let trimmed = val.trim();
            let config_name = (!trimmed.is_empty()).then(|| trimmed.to_string());
            set_startup_action(&mut out, StartupAction::StartOneDragon { config_name })?;
        } else if lower == "--start-groups" || lower == "--startgroups" {
            let mut groups = Vec::new();
            while let Some(next) = iter.peek() {
                if next.starts_with("--") || next.eq_ignore_ascii_case("-h") {
                    break;
                }
                let raw = iter.next().unwrap_or_default();
                push_group_tokens(&mut groups, &raw);
            }
            if groups.is_empty() {
                return Err(CliError("--start-groups 需要至少一个非空配置组名".into()));
            }
            set_startup_action(&mut out, StartupAction::StartGroups(groups))?;
        } else if let Some((_, val)) = arg.split_once('=')
            && (lower.starts_with("--start-groups=") || lower.starts_with("--startgroups="))
        {
            let mut groups = Vec::new();
            push_group_tokens(&mut groups, val);
            if groups.is_empty() {
                return Err(CliError("--start-groups 需要至少一个非空配置组名".into()));
            }
            set_startup_action(&mut out, StartupAction::StartGroups(groups))?;
        } else if !arg.starts_with('-') {
            has_positional = true;
        }
    }
    Ok(out)
}

fn parse_cli_args() -> Result<CliArgs, CliError> {
    parse_cli_args_from(std::env::args().skip(1))
}

enum SlintBackendDecision {
    EnvOverride(String),
    Configured {
        backend: &'static str,
        reason: &'static str,
    },
}

fn configure_slint_backend(force_software: bool, configured_mode: &str) -> SlintBackendDecision {
    if let Some(existing) = std::env::var_os("SLINT_BACKEND") {
        return SlintBackendDecision::EnvOverride(existing.to_string_lossy().into_owned());
    }
    let is_remote = unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0;
    let (backend, reason) = if force_software {
        ("winit-skia-software", "--software-ui 参数")
    } else {
        match configured_mode.trim().to_ascii_lowercase().as_str() {
            "cpu" => ("winit-skia-software", "配置 ui_render_mode=cpu"),
            "auto" if is_remote => (
                "winit-skia-software",
                "配置 ui_render_mode=auto 且检测到 RDP 远程会话",
            ),
            "auto" => ("winit-skia", "配置 ui_render_mode=auto 且为本地会话"),
            _ => (
                "winit-skia-software",
                "ui_render_mode 值无效或已移除，回退默认 CPU 软件渲染",
            ),
        }
    };
    // Safe: invoked on the main thread before spawning any worker threads or Slint.
    unsafe {
        std::env::set_var("SLINT_BACKEND", backend);
    }
    SlintBackendDecision::Configured { backend, reason }
}

pub(crate) fn normalize_opencv_threads(threads: i32) -> i32 {
    if threads <= 0 {
        0
    } else {
        threads.min(64)
    }
}

fn configure_opencv_threads(threads: i32) -> (i32, Option<Result<i32, String>>) {
    let normalized = normalize_opencv_threads(threads);
    if normalized == 0 {
        return (0, None);
    }
    // Must be called on the main thread before spawning worker threads; cv::setNumThreads is not thread-safe.
    let res = bgi_cv::set_num_threads(normalized).map_err(|e| e.to_string());
    (normalized, Some(res))
}

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cli = match parse_cli_args() {
        Ok(parsed) => parsed,
        Err(err) => {
            let _ = attach_parent_console();
            eprintln!("参数错误: {err}\n使用 --help 查看用法。");
            std::process::exit(2);
        }
    };
    if cli.show_help {
        show_cli_help();
        return;
    }
    let is_automation_cli = cli.startup_action.is_some() || cli.exit_after;
    config_store::init_data_dir(cli.profile.as_deref(), cli.data_dir.as_deref());
    let mutex_name = single_instance_mutex_name(&config_store::data_root());
    let (_single_instance, single_instance_err) =
        match acquire_single_instance_mutex(&mutex_name) {
            SingleInstanceResult::Acquired(guard) => (Some(guard), None),
            SingleInstanceResult::AlreadyExists => {
                if is_automation_cli {
                    let _ = attach_parent_console();
                    eprintln!(
                        "当前数据目录已有 BetterGI-RS 实例在运行中，自动化启动已退出。如需多开，请传入不同的 --profile 或 --data-dir 参数。"
                    );
                    std::process::exit(1);
                }
                unsafe {
                    let _ = MessageBoxW(
                        None,
                        w!("当前数据目录已有 BetterGI-RS 实例在运行中，请查看系统托盘图标。\n如需多开，请传入不同的 --profile 或 --data-dir 参数。"),
                        w!("BetterGI-RS"),
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
                return;
            }
            SingleInstanceResult::Error(err) => (None, Some(err)),
        };
    config_store::ensure_app_directories_and_migrate();
    let persisted_config_path = config_store::config_path();
    let (initial_config, config_load_error) =
        config_store::load_initial_config(&persisted_config_path);
    pathing_host::set_live_map_zoom_wheel_interval_ms(initial_config.map_zoom_wheel_interval_ms);
    let backend_decision =
        configure_slint_backend(cli.software_ui, &initial_config.ui_render_mode);
    let opencv_threads_decision = configure_opencv_threads(initial_config.opencv_threads);
    let initial_snapshot = UiSnapshot {
        config: initial_config,
        ..UiSnapshot::default()
    };
    let (client, dispatcher, core_endpoint) = create_control_bus(initial_snapshot.clone());
    let _log_guard = logging::init_logging(core_endpoint.log_publisher());
    if let Some(err) = single_instance_err {
        tracing::warn!("创建单实例互斥体失败（继续运行）: {err}");
    }
    match &backend_decision {
        SlintBackendDecision::EnvOverride(val) => {
            tracing::info!("检测到环境变量 SLINT_BACKEND={val}，已优先使用（忽略 ui_render_mode 配置）");
        }
        SlintBackendDecision::Configured { backend, reason } => {
            tracing::info!("已选择 Slint 后端 SLINT_BACKEND={backend}（原因：{reason}）");
        }
    }
    match &opencv_threads_decision {
        (0, None) => {
            tracing::info!("OpenCV 并行线程数: auto（系统默认）");
        }
        (n, Some(Ok(actual))) => {
            tracing::info!("OpenCV 并行线程数已设为: {n}（实际 get_num_threads()={actual}）");
        }
        (n, Some(Err(err))) => {
            tracing::warn!("设置 OpenCV 并行线程数 ({n}) 失败: {err}");
        }
        _ => {}
    }
    if initial_snapshot.config.telemetry_jsonl_enabled
        && let Some(store) = telemetry::global_store()
    {
        store.set_jsonl_enabled(true);
    }
    pathing_host::set_debug_save_waypoint_screenshots(
        initial_snapshot.config.debug_save_waypoint_screenshots,
    );
    if let Some(error) = config_load_error {
        core_endpoint.emit_log(
            bgi_control::LogLevel::Error,
            "Config",
            format!("{error}；本次使用默认配置，不覆盖损坏文件"),
        );
    }
    tracing::info!(
        "BetterGI v{} ({}) 启动 (PID={}, 数据目录: {}, 日志目录: {})",
        env!("CARGO_PKG_VERSION"),
        if cfg!(debug_assertions) { "debug" } else { "release" },
        std::process::id(),
        config_store::data_root().display(),
        logging::log_dir_path().display()
    );

    let startup_request = StartupRequest {
        action: cli.startup_action,
        exit_after: cli.exit_after,
    };
    let quit_flag = Arc::new(AtomicBool::new(false));
    let quit_flag_core = quit_flag.clone();
    let quit_fn: Box<dyn FnOnce() + Send> = Box::new(move || {
        quit_flag_core.store(true, Ordering::Release);
        let _ = slint::invoke_from_event_loop(|| {
            let _ = slint::quit_event_loop();
        });
    });
    let core_handle = spawn_core_actor(
        core_endpoint,
        initial_snapshot,
        persisted_config_path,
        startup_request,
        quit_fn,
    );

    let start_minimized = cli.start_minimized;
    let hicon_raw = Arc::new(AtomicIsize::new(0));
    let tray_available = Arc::new(AtomicBool::new(false));
    let tray_available_bg = tray_available.clone();
    let mut overlay_reader = client.overlay_reader();
    let tray_reader = client.overlay_reader();
    let dispatcher_bg = dispatcher.clone();
    let dispatcher_tray = dispatcher.clone();
    let hicon_bg = hicon_raw.clone();
    let (tid_tx, tid_rx) = std::sync::mpsc::channel::<u32>();

    // 独立 Win32 线程承载系统托盘与透明遮罩，避免与 Slint winit 主事件循环冲突。
    let tray_handle = std::thread::Builder::new()
        .name("bgi-tray-overlay".to_string())
        .spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            let tray = match TrayHost::create(tray_reader, dispatcher_tray, tray_available_bg.clone()) {
                Ok(t) => t,
                Err(err) => {
                    tray_available_bg.store(false, Ordering::Release);
                    tracing::error!("创建系统托盘失败（关闭主窗口将直接退出）: {err}");
                    let _ = tid_tx.send(tid);
                    return;
                }
            };
            hicon_bg.store(tray.hicon.0 as isize, Ordering::Release);
            let _ = tid_tx.send(tid);

            unsafe {
                let _ = SetTimer(Some(tray.hwnd), OVERLAY_SYNC_TIMER_ID, 250, None);
            }

            let mut mask_overlay = match crate::mask_overlay::MaskOverlay::create_with_fallback(
                crate::combat_vision::global_mask_board(),
                None,
            ) {
                Ok(overlay) => Some(overlay),
                Err(err) => {
                    tracing::warn!("创建遮罩窗口失败（继续无遮罩）: {err}");
                    None
                }
            };

            let mut hud_cache = MaskHudCache::default();
            let mut msg = MSG::default();
            let mut quit_loop = false;
            while !quit_loop && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                let mut batch_msg = msg;
                let mut need_overlay_sync = false;
                let mut need_dpi_refresh = false;
                let mut need_tooltip_update = false;
                loop {
                    match batch_msg.message {
                        WM_QUIT => {
                            quit_loop = true;
                            break;
                        }
                        WM_APP_OPEN_UI => {
                            show_main_window_from_any_thread();
                        }
                        WM_APP_CAPTURE_ONCE => {
                            let _ = dispatcher_bg.try_send(CoreCommand::CaptureSingleFrame);
                        }
                        WM_APP_EMERGENCY_STOP => {
                            let _ = dispatcher_bg.try_send(CoreCommand::EmergencyStop);
                        }
                        crate::mask_overlay::WM_MASK_REPAINT => {
                            need_overlay_sync = true;
                        }
                        WM_TIMER => {
                            need_overlay_sync = true;
                            if batch_msg.hwnd == tray.hwnd
                                && batch_msg.wParam.0 == OVERLAY_SYNC_TIMER_ID
                            {
                                need_tooltip_update = true;
                            }
                        }
                        WM_DPICHANGED | WM_DISPLAYCHANGE => {
                            need_overlay_sync = true;
                            need_dpi_refresh = true;
                        }
                        _ => {}
                    }

                    unsafe {
                        let _ = TranslateMessage(&batch_msg);
                        DispatchMessageW(&batch_msg);
                    }

                    if !unsafe { PeekMessageW(&mut batch_msg, None, 0, 0, PM_REMOVE) }.as_bool() {
                        break;
                    }
                }

                if quit_loop {
                    break;
                }

                if need_tooltip_update {
                    tray.update_tooltip();
                }

                if need_overlay_sync && let Some(overlay) = mask_overlay.as_mut() {
                    if need_dpi_refresh {
                        overlay.refresh_dpi_if_changed();
                    }
                    sync_mask_overlay(overlay, &mut overlay_reader, &mut hud_cache);
                    overlay.render_if_needed();
                }
            }

            unsafe {
                let _ = KillTimer(Some(tray.hwnd), OVERLAY_SYNC_TIMER_ID);
            }
            if let Some(overlay) = mask_overlay.take() {
                overlay.close();
            }
            drop(tray);
            let _ = slint::quit_event_loop();
        })
        .expect("启动托盘与遮罩线程失败");

    let tray_tid = tid_rx.recv().unwrap_or(0);

    let ui_host = match UiHost::create(
        client,
        dispatcher.clone(),
        hicon_raw,
        tray_available,
        Box::new(|| {
            let _ = slint::quit_event_loop();
        }),
    ) {
        Ok(host) => Some(host),
        Err(err) => {
            tracing::error!("初始化 Slint 主窗口失败: {err}");
            None
        }
    };

    if !start_minimized
        && let Some(host) = ui_host.as_ref()
    {
        host.show();
    }

    if !quit_flag.load(Ordering::Acquire)
        && let Err(err) = slint::run_event_loop_until_quit()
    {
        tracing::error!("Slint 事件循环异常退出: {err}");
    }

    drop(ui_host);

    if tray_tid != 0 {
        unsafe {
            let _ = PostThreadMessageW(tray_tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    let _ = tray_handle.join();

    let _ = dispatcher.try_send(CoreCommand::ShutdownCore);
    core_handle.join();
}

const MASK_HUD_MAX_LOGS: usize = 5;

/// `sync_mask_overlay` 的轻量 HUD 脏检查缓存：
/// 持有上一次同步的 `Arc<UiSnapshot>`（避免释放复用导致的指针 ABA 问题）、最新日志序号、
/// 遮罩尺寸及捕获状态；输入未变化时跳过 `recent_non_debug_logs`、`build_mask_hud_shapes`
/// 与 `MaskDrawingBoard::set`。
#[derive(Default)]
struct MaskHudCache {
    last_snapshot: Option<Arc<UiSnapshot>>,
    last_log_seq: Option<u64>,
    last_size: (u32, u32),
    last_capturing: bool,
    last_idle_cleared_version: Option<u64>,
}

impl MaskHudCache {
    fn is_hud_unchanged(
        &self,
        snap: &Arc<UiSnapshot>,
        latest_log_seq: u64,
        size: (u32, u32),
        is_capturing: bool,
    ) -> bool {
        self.last_capturing == is_capturing
            && self.last_size == size
            && self.last_log_seq == Some(latest_log_seq)
            && self
                .last_snapshot
                .as_ref()
                .is_some_and(|prev| Arc::ptr_eq(prev, snap))
    }

    fn record_hud(&mut self, snap: Arc<UiSnapshot>, log_seq: u64, size: (u32, u32)) {
        self.last_snapshot = Some(snap);
        self.last_log_seq = Some(log_seq);
        self.last_size = size;
        self.last_capturing = true;
        self.last_idle_cleared_version = None;
    }

    fn needs_idle_clear(&self, board_version: u64) -> bool {
        self.last_capturing || self.last_idle_cleared_version != Some(board_version)
    }

    fn mark_idle_cleared(&mut self, board_version: u64) {
        self.last_snapshot = None;
        self.last_log_seq = None;
        self.last_size = (0, 0);
        self.last_capturing = false;
        self.last_idle_cleared_version = Some(board_version);
    }
}

fn sync_mask_overlay(
    overlay: &mut crate::mask_overlay::MaskOverlay,
    reader: &mut bgi_control::OverlayReader,
    hud_cache: &mut MaskHudCache,
) {
    use bgi_mask::MaskSink as _;

    let snap = reader.snapshot();
    let game_hwnd = snap.selected_window.as_ref().map(|w| w.hwnd);
    let is_capturing = game_hwnd.is_some()
        && (snap.capturer_active
            || snap.preview_enabled
            || snap.task_state.is_task_active()
            || snap.script_group_progress.is_some());
    overlay.sync_with_game_window(game_hwnd, is_capturing);

    let hud_group = bgi_mask::MaskGroup::feature("hud.overlay")
        .with_z_index(crate::overlay_features::Z_HUD_OVERLAY);
    if !is_capturing {
        if hud_cache.needs_idle_clear(overlay.board().version()) {
            overlay.board().clear(&hud_group);
            crate::overlay_features::clear_map_mask();
            crate::overlay_features::clear_script_recognition_masks();
            crate::overlay_features::js_mask_clear_all();
            crate::combat_vision::clear_combat_vision_masks();
            hud_cache.mark_idle_cleared(overlay.board().version());
        }
        return;
    }

    let (w, h) = overlay.size_px();
    if w < 64 || h < 64 {
        return;
    }
    let latest_log_seq = reader.latest_log_seq();
    if hud_cache.is_hud_unchanged(&snap, latest_log_seq, (w, h), is_capturing) {
        return;
    }
    let (fetched_log_seq, logs) = reader.recent_non_debug_logs(MASK_HUD_MAX_LOGS);
    let shapes = build_mask_hud_shapes(&snap, &logs, w, h);
    overlay.board().set(hud_group, shapes);
    hud_cache.record_hud(snap, fetched_log_seq, (w, h));
}

pub(crate) fn format_task_status_suffix(task_state: &bgi_control::TaskState) -> Option<String> {
    use bgi_control::TaskState;
    match task_state {
        TaskState::Pathing {
            task_name,
            current_index,
            total_points,
            ..
        } => Some(format!("寻路「{task_name}」[{current_index}/{total_points}]")),
        TaskState::Stopping {
            task_name,
            current_index,
            total_points,
            ..
        } => Some(format!("正在停止「{task_name}」[{current_index}/{total_points}]")),
        TaskState::Cooking { task_name, .. }
        | TaskState::ClaimingRewards { task_name, .. }
        | TaskState::OpeningChest { task_name, .. }
        | TaskState::AutoWood { task_name, .. }
        | TaskState::OneKeyExpedition { task_name, .. }
        | TaskState::SalvagePreview { task_name, .. }
        | TaskState::Fishing { task_name, .. }
        | TaskState::Mining { task_name, .. }
        | TaskState::Fighting { task_name, .. }
        | TaskState::Script { task_name, .. } => Some(task_name.clone()),
        TaskState::Idle | TaskState::Previewing | TaskState::Error(_) => None,
    }
}

fn truncate_display_width(text: &str, max_half_units: usize) -> String {
    let mut used = 0usize;
    let mut out = String::new();
    for ch in text.chars() {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if used + w > max_half_units {
            out.push('…');
            return out;
        }
        used += w;
        out.push(ch);
    }
    out
}

pub(crate) fn build_mask_hud_shapes(
    snap: &UiSnapshot,
    logs: &[bgi_control::LogEntry],
    w: u32,
    h: u32,
) -> Vec<bgi_mask::MaskShape> {
    let scale = bgi_mask::asset_scale(w as i32, h as i32).max(0.72);
    let x = (20.0 * w as f32 / 1920.0).max(16.0);
    let bottom_pad = (72.0 * h as f32 / 1080.0).max(20.0);
    let card_w = (460.0 * scale).min((w as f32 - x * 2.0).max(260.0));
    let pad_x = 14.0 * scale;
    let pad_y = 11.0 * scale;

    let is_stopping = matches!(snap.task_state, bgi_control::TaskState::Stopping { .. });
    let task_suffix = format_task_status_suffix(&snap.task_state);
    let (title, subtitle, dot_color, dot_halo) =
        if let Some(p) = snap.script_group_progress.as_ref() {
            let idx = (p.project_index + 1).min(p.project_total.max(1));
            let title = format!(
                "配置组 · {} [{}/{}]",
                truncate_display_width(&p.group_name, 26),
                idx,
                p.project_total
            );
            let proj = p.project_name.trim_end_matches(".json");
            let sub = match task_suffix {
                Some(s) => truncate_display_width(&format!("{proj} · {s}"), 52),
                None => truncate_display_width(proj, 52),
            };
            let (dc, dh) = if is_stopping {
                (
                    bgi_mask::Rgba::new(251, 191, 36, 255),
                    bgi_mask::Rgba::new(251, 191, 36, 64),
                )
            } else {
                (
                    bgi_mask::Rgba::new(74, 222, 128, 255),
                    bgi_mask::Rgba::new(74, 222, 128, 64),
                )
            };
            (title, Some(sub), dc, dh)
        } else if let Some(s) = task_suffix {
            let (dc, dh) = if is_stopping {
                (
                    bgi_mask::Rgba::new(251, 191, 36, 255),
                    bgi_mask::Rgba::new(251, 191, 36, 64),
                )
            } else {
                (
                    bgi_mask::Rgba::new(74, 222, 128, 255),
                    bgi_mask::Rgba::new(74, 222, 128, 64),
                )
            };
            let sub = snap
                .triggers_active
                .then(|| "后台触发器已启用".to_string());
            (truncate_display_width(&s, 42), sub, dc, dh)
        } else if snap.capturer_active {
            let mut active = Vec::new();
            if snap.config.auto_skip {
                active.push("自动剧情");
            }
            if snap.config.auto_eat {
                active.push("自动吃药");
            }
            if snap.config.pathing_auto_pick {
                active.push("自动拾取(寻路)");
            }
            let sub = if active.is_empty() {
                "实时触发器未启用 · 仅遮罩待命".to_string()
            } else {
                format!("实时触发: {}", active.join(" · "))
            };
            (
                "BetterGI 截图器运行中".to_string(),
                Some(sub),
                bgi_mask::Rgba::new(74, 222, 128, 255),
                bgi_mask::Rgba::new(74, 222, 128, 64),
            )
        } else if snap.triggers_active {
            (
                "后台触发器运行中".to_string(),
                None,
                bgi_mask::Rgba::new(56, 189, 248, 255),
                bgi_mask::Rgba::new(56, 189, 248, 64),
            )
        } else if snap.preview_enabled {
            (
                "抓图预览中".to_string(),
                None,
                bgi_mask::Rgba::new(56, 189, 248, 255),
                bgi_mask::Rgba::new(56, 189, 248, 64),
            )
        } else {
            (
                "BetterGI-RS 遮罩运行中".to_string(),
                None,
                bgi_mask::Rgba::new(74, 222, 128, 255),
                bgi_mask::Rgba::new(74, 222, 128, 64),
            )
        };

    let recent_logs: Vec<&bgi_control::LogEntry> = logs
        .iter()
        .rev()
        .filter(|e| e.level != bgi_control::LogLevel::Debug)
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();

    let header_h = if subtitle.is_some() {
        42.0 * scale
    } else {
        22.0 * scale
    };
    let divider_gap = 8.0 * scale;
    let line_h = 19.5 * scale;
    let logs_h = if recent_logs.is_empty() {
        0.0
    } else {
        divider_gap * 2.0 + recent_logs.len() as f32 * line_h
    };
    let card_h = pad_y * 2.0 + header_h + logs_h;
    let card_y = (h as f32 - bottom_pad - card_h).max(16.0);

    let mut shapes = Vec::with_capacity(6 + recent_logs.len());

    // 1. 磨砂深色圆角卡片（高对比底板，兼顾雪地亮背景与夜晚暗背景）
    shapes.push(bgi_mask::MaskShape::FilledRect {
        bounds: bgi_mask::RectPx::new(x, card_y, card_w, card_h),
        fill: Some(bgi_mask::Rgba::new(13, 19, 31, 216)),
        stroke: Some(bgi_mask::Stroke::new(
            bgi_mask::Rgba::new(255, 255, 255, 54),
            1.0,
        )),
        corner_radius_dip: 10.0,
    });

    // 1.5 左侧状态色条
    shapes.push(bgi_mask::MaskShape::FilledRect {
        bounds: bgi_mask::RectPx::new(
            x + 2.0 * scale,
            card_y + 8.0 * scale,
            3.0 * scale,
            (card_h - 16.0 * scale).max(12.0),
        ),
        fill: Some(dot_color),
        stroke: None,
        corner_radius_dip: 1.5,
    });

    // 2. 左上状态呼吸点（外晕 + 核心圆点）
    let dot_center = bgi_mask::Pt::new(x + pad_x + 5.0 * scale, card_y + pad_y + 10.5 * scale);
    shapes.push(bgi_mask::MaskShape::Circle {
        center: dot_center,
        radius_px: 6.5 * scale,
        fill: Some(dot_halo),
        stroke: None,
    });
    shapes.push(bgi_mask::MaskShape::Circle {
        center: dot_center,
        radius_px: 3.5 * scale,
        fill: Some(dot_color),
        stroke: None,
    });

    // 3. 主标题与副标题
    let text_x = x + pad_x + 17.0 * scale;
    shapes.push(bgi_mask::MaskShape::Text {
        text: title,
        origin: bgi_mask::Pt::new(text_x, card_y + pad_y + 1.0 * scale),
        style: Some(bgi_mask::TextStyle {
            fg: Some(bgi_mask::Rgba::new(248, 250, 252, 250)),
            font_size_px: Some(16.5 * scale),
            bg: None,
            numeric: false,
        }),
    });
    if let Some(sub) = subtitle {
        shapes.push(bgi_mask::MaskShape::Text {
            text: sub,
            origin: bgi_mask::Pt::new(text_x, card_y + pad_y + 22.5 * scale),
            style: Some(bgi_mask::TextStyle {
                fg: Some(bgi_mask::Rgba::new(125, 211, 252, 245)),
                font_size_px: Some(13.0 * scale),
                bg: None,
                numeric: false,
            }),
        });
    }

    // 4. 分割线 + 彩色分级日志
    if !recent_logs.is_empty() {
        let div_y = card_y + pad_y + header_h + divider_gap;
        shapes.push(bgi_mask::MaskShape::Line {
            from: bgi_mask::Pt::new(x + pad_x, div_y),
            to: bgi_mask::Pt::new(x + card_w - pad_x, div_y),
            stroke: Some(bgi_mask::Stroke::new(
                bgi_mask::Rgba::new(255, 255, 255, 34),
                1.0,
            )),
        });

        let max_half_units = ((card_w - pad_x * 2.0) / (7.5 * scale)).floor().max(24.0) as usize;
        let log_start_y = div_y + divider_gap;
        for (i, entry) in recent_logs.iter().enumerate() {
            let color = match entry.level {
                bgi_control::LogLevel::Error => bgi_mask::Rgba::new(248, 113, 113, 250),
                bgi_control::LogLevel::Warn => bgi_mask::Rgba::new(251, 191, 36, 250),
                bgi_control::LogLevel::Info | bgi_control::LogLevel::Debug => {
                    bgi_mask::Rgba::new(226, 232, 240, 245)
                }
            };
            let line = truncate_display_width(
                &format!("[{}] {}", entry.target, entry.message.trim()),
                max_half_units,
            );
            shapes.push(bgi_mask::MaskShape::Text {
                text: line,
                origin: bgi_mask::Pt::new(x + pad_x, log_start_y + i as f32 * line_h),
                style: Some(bgi_mask::TextStyle {
                    fg: Some(color),
                    font_size_px: Some(13.5 * scale),
                    bg: None,
                    numeric: false,
                }),
            });
        }
    }

    shapes
}

#[cfg(test)]
mod mask_hud_tests {
    use super::*;

    fn sample_hud_snapshot_and_logs() -> (UiSnapshot, Vec<bgi_control::LogEntry>) {
        let snap = UiSnapshot {
            task_state: bgi_control::TaskState::Pathing {
                task_id: 1,
                task_name: "202璃月-渌华池3".to_string(),
                current_index: 2,
                total_points: 6,
            },
            script_group_progress: Some(bgi_control::ScriptGroupProgress {
                group_name: "日常采集".to_string(),
                project_name: "202璃月-渌华池3.json".to_string(),
                project_index: 0,
                project_total: 3,
                run_num: 1,
            }),
            ..UiSnapshot::default()
        };
        let logs = vec![
            bgi_control::LogEntry {
                seq: 1,
                elapsed_ms: 10,
                timestamp: "10:00:00".to_string(),
                level: bgi_control::LogLevel::Debug,
                target: "CV".to_string(),
                message: "ignored debug".to_string(),
                task_id: None,
                trace_id: None,
                unix_ms: 0,
            },
            bgi_control::LogEntry {
                seq: 2,
                elapsed_ms: 20,
                timestamp: "10:00:01".to_string(),
                level: bgi_control::LogLevel::Info,
                target: "Pathing".to_string(),
                message: "TpTask: 开始传送至 (489.4, 222.3)".to_string(),
                task_id: None,
                trace_id: None,
                unix_ms: 0,
            },
            bgi_control::LogEntry {
                seq: 3,
                elapsed_ms: 30,
                timestamp: "10:00:02".to_string(),
                level: bgi_control::LogLevel::Info,
                target: "CV".to_string(),
                message: "大地图 SIFT 定位成功 (inliers=174)".to_string(),
                task_id: None,
                trace_id: None,
                unix_ms: 0,
            },
            bgi_control::LogEntry {
                seq: 4,
                elapsed_ms: 40,
                timestamp: "10:00:03".to_string(),
                level: bgi_control::LogLevel::Warn,
                target: "Pathing".to_string(),
                message: "前方坡度较大，尝试绕行或攀爬".to_string(),
                task_id: None,
                trace_id: None,
                unix_ms: 0,
            },
        ];
        (snap, logs)
    }

    #[test]
    fn build_mask_hud_shapes_formats_script_group_pathing_and_logs() {
        let (snap, logs) = sample_hud_snapshot_and_logs();
        let shapes = build_mask_hud_shapes(&snap, &logs, 1920, 1080);
        // 卡片 + 左侧状态色条 + 2 圆点 + 主标题 + 副标题 + 分割线 + 3 非 Debug 日志 = 10 个图元，不含全屏边框
        assert_eq!(shapes.len(), 10);
        assert!(matches!(shapes[0], bgi_mask::MaskShape::FilledRect { .. }));
        assert!(matches!(shapes[1], bgi_mask::MaskShape::FilledRect { .. }));
        match &shapes[4] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(text.contains("配置组 · 日常采集 [1/3]"));
            }
            other => panic!("expected title text, got {other:?}"),
        }
        match &shapes[5] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(text.contains("202璃月-渌华池3 · 寻路「202璃月-渌华池3」[2/6]"));
            }
            other => panic!("expected subtitle text, got {other:?}"),
        }
        match &shapes[7] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(!text.contains("ignored debug"));
                assert!(text.contains("[Pathing] TpTask: 开始传送至"));
            }
            other => panic!("expected log text, got {other:?}"),
        }
    }

    #[test]
    fn mask_hud_cache_dirty_check_tracks_snapshot_logs_size_and_capturing() {
        let mut cache = MaskHudCache::default();
        let snap1 = Arc::new(UiSnapshot::default());
        let snap2 = Arc::new(UiSnapshot::default());

        // 初始状态未缓存，需要重建与空闲清理
        assert!(!cache.is_hud_unchanged(&snap1, 0, (1920, 1080), true));
        assert!(cache.needs_idle_clear(0));

        // 记录后：相同 Arc、相同 seq、相同尺寸、相同捕获态命中缓存
        cache.record_hud(snap1.clone(), 42, (1920, 1080));
        assert!(cache.is_hud_unchanged(&snap1, 42, (1920, 1080), true));

        // 任一维度变化均失效
        assert!(!cache.is_hud_unchanged(&snap2, 42, (1920, 1080), true));
        assert!(!cache.is_hud_unchanged(&snap1, 43, (1920, 1080), true));
        assert!(!cache.is_hud_unchanged(&snap1, 42, (1280, 720), true));
        assert!(!cache.is_hud_unchanged(&snap1, 42, (1920, 1080), false));

        // 捕获中切回空闲时必须触发一次清理；清理后同版本不再重复清理，版本变化后再次清理
        assert!(cache.needs_idle_clear(7));
        cache.mark_idle_cleared(7);
        assert!(!cache.needs_idle_clear(7));
        assert!(cache.needs_idle_clear(8));
        assert!(!cache.is_hud_unchanged(&snap1, 42, (1920, 1080), true));
    }

    #[test]
    fn build_mask_hud_shapes_uses_overlay_reader_tail_non_debug_logs() {
        let (client, _dispatcher, core_endpoint) = create_control_bus(UiSnapshot::default());
        let mut reader = client.overlay_reader();
        assert_eq!(reader.latest_log_seq(), 0);

        for i in 1..=7 {
            core_endpoint.emit_log(bgi_control::LogLevel::Info, "Core", format!("info-{i}"));
        }
        core_endpoint.emit_log(bgi_control::LogLevel::Debug, "CV", "tail-debug-ignored");

        let latest_seq = reader.latest_log_seq();
        assert_eq!(latest_seq, 8);
        let (fetched_seq, logs) = reader.recent_non_debug_logs(MASK_HUD_MAX_LOGS);
        assert_eq!(fetched_seq, latest_seq);
        assert_eq!(logs.len(), MASK_HUD_MAX_LOGS);

        let snap = reader.snapshot();
        let shapes = build_mask_hud_shapes(&snap, &logs, 1920, 1080);
        let texts: Vec<&str> = shapes
            .iter()
            .filter_map(|s| match s {
                bgi_mask::MaskShape::Text { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        // 标题 + 最近 5 条非 Debug 日志（info-3 .. info-7）
        assert_eq!(texts.len(), 6);
        assert!(texts[1].contains("info-3"));
        assert!(texts[5].contains("info-7"));
        assert!(!texts.iter().any(|t| t.contains("tail-debug-ignored")));
    }

    #[test]
    #[ignore = "renders offscreen HUD preview PNG"]
    fn render_redesigned_hud_preview_png() {
        let out_path = std::env::var("BGI_MASK_HUD_SHOT").expect("BGI_MASK_HUD_SHOT must be set");
        let (w, h) = (800u32, 460u32);
        let (snap, logs) = sample_hud_snapshot_and_logs();
        let hud_shapes = build_mask_hud_shapes(&snap, &logs, w, h);
        let mask_snap = bgi_mask::MaskSnapshot {
            version: 1,
            entries: vec![
                bgi_mask::MaskEntry {
                    group: bgi_mask::MaskGroup::feature("hud.overlay"),
                    shapes: hud_shapes,
                },
                bgi_mask::MaskEntry {
                    group: bgi_mask::MaskGroup::recognition("demo.recognition"),
                    shapes: vec![
                        bgi_mask::MaskShape::Rect {
                            bounds: bgi_mask::RectPx::new(500.0, 110.0, 170.0, 95.0),
                            stroke: Some(bgi_mask::Stroke::new(bgi_mask::Rgba::RED, 2.0)),
                        },
                        bgi_mask::MaskShape::Text {
                            text: "识别目标示例".to_string(),
                            origin: bgi_mask::Pt::new(500.0, 84.0),
                            style: Some(bgi_mask::TextStyle {
                                fg: Some(bgi_mask::Rgba::WHITE),
                                font_size_px: Some(14.0),
                                bg: Some(bgi_mask::Rgba::new(220, 38, 38, 210)),
                                numeric: false,
                            }),
                        },
                    ],
                },
            ],
            style: bgi_mask::MaskStyle::default(),
            show_recognition: true,
            metrics: bgi_mask::MaskMetrics::default(),
            target: bgi_mask::PxSize::new(w, h),
        };

        let renderer = bgi_mask::software::SoftwareMaskRenderer::new();
        let pixmap = renderer
            .render_to_pixmap(&mask_snap, bgi_mask::PxSize::new(w, h))
            .unwrap();
        let data = pixmap.data();
        let mut out_rgba = vec![0u8; (w * h * 4) as usize];
        // 合成到浅蓝绿游戏风棋盘格背景上，方便直接预览透明磨砂效果
        for y in 0..h {
            for x in 0..w {
                let tile = ((x / 32) + (y / 32)) % 2 == 1;
                let (br, bg, bb) = if tile {
                    (198.0f32, 218.0, 232.0)
                } else {
                    (222.0f32, 236.0, 245.0)
                };
                let s = ((y * w + x) * 4) as usize;
                let sr = data[s] as f32;
                let sg = data[s + 1] as f32;
                let sb = data[s + 2] as f32;
                let sa = data[s + 3] as f32 / 255.0;
                let d = s;
                // premultiplied over
                out_rgba[d] = (sr + br * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 1] = (sg + bg * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 2] = (sb + bb * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 3] = 255;
            }
        }
        let img = image::RgbaImage::from_raw(w, h, out_rgba).unwrap();
        img.save(&out_path).unwrap();
    }

    #[test]
    fn single_instance_mutex_detects_duplicate_and_releases_on_drop() {
        let name = format!("Local\\BetterGI_RS_Test_Mutex_{}", std::process::id());
        let first = match acquire_single_instance_mutex(&name) {
            SingleInstanceResult::Acquired(g) => g,
            SingleInstanceResult::AlreadyExists => panic!("expected first acquire to succeed"),
            SingleInstanceResult::Error(e) => panic!("unexpected mutex error: {e}"),
        };
        assert!(matches!(
            acquire_single_instance_mutex(&name),
            SingleInstanceResult::AlreadyExists
        ));
        drop(first);
        assert!(matches!(
            acquire_single_instance_mutex(&name),
            SingleInstanceResult::Acquired(_)
        ));
    }

    #[test]
    fn single_instance_mutex_name_isolates_distinct_profiles_and_normalizes_separators() {
        let a1 = single_instance_mutex_name(std::path::Path::new(r"D:\bgi\profiles\acc1\"));
        let a2 = single_instance_mutex_name(std::path::Path::new("d:/bgi/profiles/ACC1"));
        let b = single_instance_mutex_name(std::path::Path::new(r"D:\bgi\profiles\acc2"));
        assert_eq!(a1, a2);
        assert_ne!(a1, b);
    }

    fn parse(args: &[&str]) -> Result<CliArgs, CliError> {
        parse_cli_args_from(args.iter().map(|s| (*s).to_string()))
    }

    #[test]
    fn parse_cli_args_supports_help_and_existing_flags() {
        let h = parse(&["--help"]).unwrap();
        assert!(h.show_help);
        let hs = parse(&["-h", "--unknown"]).unwrap();
        assert!(hs.show_help);

        let full = parse(&[
            "--minimized",
            "--software-ui",
            "--profile=acc1",
            "--data-dir",
            r"D:\data",
            "--exit-after",
        ])
        .unwrap();
        assert!(full.start_minimized);
        assert!(full.software_ui);
        assert_eq!(full.profile.as_deref(), Some("acc1"));
        assert_eq!(full.data_dir.as_deref(), Some(r"D:\data"));
        assert!(full.exit_after);
        assert!(full.startup_action.is_none());
    }

    #[test]
    fn parse_cli_args_supports_start_and_one_dragon_aliases() {
        for raw in ["--start", "start", "START", "bettergi://start"] {
            let parsed = parse(&[raw, "--minimized"]).unwrap();
            assert_eq!(parsed.startup_action, Some(StartupAction::StartCapture), "{raw}");
            assert!(parsed.start_minimized);
        }

        // 不吞掉后续 --flag
        let od_no_cfg = parse(&["--start-one-dragon", "--minimized"]).unwrap();
        assert_eq!(
            od_no_cfg.startup_action,
            Some(StartupAction::StartOneDragon { config_name: None })
        );
        assert!(od_no_cfg.start_minimized);

        let od_alias = parse(&["startOneDragon", "每日配置", "--profile", "p1"]).unwrap();
        assert_eq!(
            od_alias.startup_action,
            Some(StartupAction::StartOneDragon {
                config_name: Some("每日配置".into()),
            })
        );
        assert_eq!(od_alias.profile.as_deref(), Some("p1"));

        let od_eq = parse(&["--startOneDragon=周常"]).unwrap();
        assert_eq!(
            od_eq.startup_action,
            Some(StartupAction::StartOneDragon {
                config_name: Some("周常".into()),
            })
        );
    }

    #[test]
    fn parse_cli_args_supports_start_groups_space_comma_and_dedup() {
        let space = parse(&["--startGroups", "日常", "挖矿", "日常", "--exit-after"]).unwrap();
        assert_eq!(
            space.startup_action,
            Some(StartupAction::StartGroups(vec!["日常".into(), "挖矿".into()]))
        );
        assert!(space.exit_after);

        let comma = parse(&["--start-groups=日常, 挖矿,采集,日常", "--minimized"]).unwrap();
        assert_eq!(
            comma.startup_action,
            Some(StartupAction::StartGroups(vec![
                "日常".into(),
                "挖矿".into(),
                "采集".into(),
            ]))
        );
        assert!(comma.start_minimized);

        let mixed = parse(&["--start-groups", "a,b", "c", "--profile", "alt"]).unwrap();
        assert_eq!(
            mixed.startup_action,
            Some(StartupAction::StartGroups(vec!["a".into(), "b".into(), "c".into()]))
        );
        assert_eq!(mixed.profile.as_deref(), Some("alt"));
    }

    #[test]
    fn parse_cli_args_rejects_empty_groups_and_conflicting_actions() {
        assert!(parse(&["--start-groups"]).is_err());
        assert!(parse(&["--start-groups", "--minimized"]).is_err());
        assert!(parse(&["--start-groups=,,  "]).is_err());
        assert!(parse(&["--start", "--start-one-dragon"]).is_err());
        assert!(parse(&["startOneDragon", "--start-groups", "日常"]).is_err());
    }
}
mod script_host;
mod script_modules;
