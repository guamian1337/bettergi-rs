mod capture_host;
mod combat_vision;
mod commands;
mod config_store;
mod core;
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
mod overlay_features;
mod pathing_actions;
mod pathing_host;
mod quick_tasks;
mod script_group;
mod script_macro;
mod script_repo;
mod shell_dialogs;
mod skill_cd;
mod task_runtime;
mod telemetry;
mod tray;
mod trigger_runtime;
mod ui_host;
#[cfg(test)]
mod ui_preview;

use bgi_control::{CoreCommand, UiSnapshot, create_control_bus};
use mimalloc::MiMalloc;
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PM_REMOVE, PeekMessageW, PostQuitMessage, TranslateMessage,
    WM_QUIT,
};

use crate::core::spawn_core_actor;
use crate::tray::{TrayHost, WM_APP_CAPTURE_ONCE, WM_APP_EMERGENCY_STOP, WM_APP_OPEN_UI};
use crate::ui_host::{UiHost, WM_APP_CLOSE_UI, WM_APP_QUIT_APP};

#[global_allocator]
static GLOBAL: MiMalloc = MiMalloc;

fn main() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    config_store::ensure_app_directories_and_migrate();
    let persisted_config_path = config_store::config_path();
    let (initial_config, config_load_error) =
        config_store::load_initial_config(&persisted_config_path);
    let initial_snapshot = UiSnapshot {
        config: initial_config,
        ..UiSnapshot::default()
    };
    let (mut client, dispatcher, core_endpoint) = create_control_bus(initial_snapshot.clone());
    let _log_guard = logging::init_logging(core_endpoint.log_publisher());
    if initial_snapshot.config.telemetry_jsonl_enabled
        && let Some(store) = telemetry::global_store()
    {
        store.set_jsonl_enabled(true);
    }
    if let Some(error) = config_load_error {
        core_endpoint.emit_log(
            bgi_control::LogLevel::Error,
            "Config",
            format!("{error}；本次使用默认配置，不覆盖损坏文件"),
        );
    }
    tracing::info!(
        "BetterGI 启动，日志目录: {}",
        logging::log_dir_path().display()
    );

    let core_handle = spawn_core_actor(core_endpoint, initial_snapshot, persisted_config_path);

    let tray = TrayHost::create().expect("创建系统托盘失败");
    let start_minimized = std::env::args().any(|a| a == "--minimized");

    let mut ui_host: Option<UiHost> = if start_minimized {
        None
    } else {
        match UiHost::open(&tray, &client) {
            Ok(host) => Some(host),
            Err(err) => {
                tracing::error!("打开主窗口失败: {err}");
                None
            }
        }
    };

    // 方案 A 遮罩（独立透明窗口；`combat_vision` 写 `global_mask_board`；A1 失败自动降级 A2）。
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

    let mut msg = MSG::default();
    let mut quit_loop = false;
    while !quit_loop && unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let mut batch_msg = msg;
        loop {
            match batch_msg.message {
                WM_QUIT => {
                    quit_loop = true;
                    break;
                }
                WM_APP_OPEN_UI => {
                    if ui_host.is_none() {
                        match UiHost::open(&tray, &client) {
                            Ok(host) => ui_host = Some(host),
                            Err(err) => tracing::error!("重建主窗口失败: {err}"),
                        }
                    }
                }
                WM_APP_CLOSE_UI => {
                    if let Some(host) = ui_host.take() {
                        host.teardown(&client);
                    }
                }
                WM_APP_CAPTURE_ONCE => {
                    let _ = dispatcher.try_send(CoreCommand::CaptureSingleFrame);
                }
                WM_APP_EMERGENCY_STOP => {
                    let _ = dispatcher.try_send(CoreCommand::EmergencyStop);
                }
                WM_APP_QUIT_APP => unsafe {
                    PostQuitMessage(0);
                },
                crate::mask_overlay::WM_MASK_REPAINT => {
                    if let Some(overlay) = mask_overlay.as_mut() {
                        sync_mask_overlay(overlay, &mut client);
                        overlay.render_if_needed();
                    }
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

        if let Some(overlay) = mask_overlay.as_mut() {
            sync_mask_overlay(overlay, &mut client);
            overlay.render_if_needed();
        }

        if let Some(host) = ui_host.as_mut() {
            if host.close_requested() {
                if let Some(taken) = ui_host.take() {
                    taken.teardown(&client);
                }
            } else {
                host.render_if_needed(&mut client);
                if host.close_requested()
                    && let Some(taken) = ui_host.take()
                {
                    taken.teardown(&client);
                }
            }
        }
    }

    if let Some(host) = ui_host.take() {
        host.teardown(&client);
    }
    if let Some(overlay) = mask_overlay.take() {
        overlay.close();
    }

    drop(tray);
    let _ = dispatcher.try_send(CoreCommand::ShutdownCore);
    core_handle.join();
}

fn sync_mask_overlay(
    overlay: &mut crate::mask_overlay::MaskOverlay,
    client: &mut bgi_control::ControlClient,
) {
    use bgi_mask::MaskSink as _;

    let snap = client.snapshot();
    let game_hwnd = snap.selected_window.as_ref().map(|w| w.hwnd);
    let is_capturing = game_hwnd.is_some()
        && (snap.capturer_active
            || snap.preview_enabled
            || snap.task_state.is_task_active()
            || snap.script_group_progress.is_some());
    overlay.sync_with_game_window(game_hwnd, is_capturing);

    let hud_group = bgi_mask::MaskGroup::feature("hud.overlay");
    if !is_capturing {
        overlay.board().clear(&hud_group);
        return;
    }

    let (w, h) = overlay.size_px();
    if w < 64 || h < 64 {
        return;
    }
    let logs = client.recent_logs();
    let shapes = build_mask_hud_shapes(&snap, &logs, w, h);
    overlay.board().set(hud_group, shapes);
}

fn format_task_status_suffix(task_state: &bgi_control::TaskState) -> Option<String> {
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
        | TaskState::Fighting { task_name, .. } => Some(task_name.clone()),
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

    // 1. 磨砂深色圆角卡片（取代全屏绿框）
    shapes.push(bgi_mask::MaskShape::FilledRect {
        bounds: bgi_mask::RectPx::new(x, card_y, card_w, card_h),
        fill: Some(bgi_mask::Rgba::new(15, 19, 28, 178)),
        stroke: Some(bgi_mask::Stroke::new(
            bgi_mask::Rgba::new(255, 255, 255, 34),
            1.0,
        )),
        corner_radius_dip: 10.0,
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
                fg: Some(bgi_mask::Rgba::new(125, 211, 252, 240)),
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
                bgi_mask::Rgba::new(255, 255, 255, 22),
                1.0,
            )),
        });

        let max_half_units = ((card_w - pad_x * 2.0) / (7.5 * scale)).floor().max(24.0) as usize;
        let log_start_y = div_y + divider_gap;
        for (i, entry) in recent_logs.iter().enumerate() {
            let color = match entry.level {
                bgi_control::LogLevel::Error => bgi_mask::Rgba::new(248, 113, 113, 250),
                bgi_control::LogLevel::Warn => bgi_mask::Rgba::new(251, 191, 36, 245),
                bgi_control::LogLevel::Info | bgi_control::LogLevel::Debug => {
                    bgi_mask::Rgba::new(210, 220, 232, 235)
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
            },
            bgi_control::LogEntry {
                seq: 2,
                elapsed_ms: 20,
                timestamp: "10:00:01".to_string(),
                level: bgi_control::LogLevel::Info,
                target: "Pathing".to_string(),
                message: "TpTask: 开始传送至 (489.4, 222.3)".to_string(),
            },
            bgi_control::LogEntry {
                seq: 3,
                elapsed_ms: 30,
                timestamp: "10:00:02".to_string(),
                level: bgi_control::LogLevel::Info,
                target: "CV".to_string(),
                message: "大地图 SIFT 定位成功 (inliers=174)".to_string(),
            },
            bgi_control::LogEntry {
                seq: 4,
                elapsed_ms: 40,
                timestamp: "10:00:03".to_string(),
                level: bgi_control::LogLevel::Warn,
                target: "Pathing".to_string(),
                message: "前方坡度较大，尝试绕行或攀爬".to_string(),
            },
        ];
        (snap, logs)
    }

    #[test]
    fn build_mask_hud_shapes_formats_script_group_pathing_and_logs() {
        let (snap, logs) = sample_hud_snapshot_and_logs();
        let shapes = build_mask_hud_shapes(&snap, &logs, 1920, 1080);
        // 卡片 + 2 圆点 + 主标题 + 副标题 + 分割线 + 3 非 Debug 日志 = 9 个图元，不含全屏边框
        assert_eq!(shapes.len(), 9);
        assert!(matches!(shapes[0], bgi_mask::MaskShape::FilledRect { .. }));
        match &shapes[3] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(text.contains("配置组 · 日常采集 [1/3]"));
            }
            other => panic!("expected title text, got {other:?}"),
        }
        match &shapes[4] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(text.contains("202璃月-渌华池3 · 寻路「202璃月-渌华池3」[2/6]"));
            }
            other => panic!("expected subtitle text, got {other:?}"),
        }
        match &shapes[6] {
            bgi_mask::MaskShape::Text { text, .. } => {
                assert!(!text.contains("ignored debug"));
                assert!(text.contains("[Pathing] TpTask: 开始传送至"));
            }
            other => panic!("expected log text, got {other:?}"),
        }
    }

    #[test]
    #[ignore = "renders offscreen HUD preview PNG"]
    fn render_redesigned_hud_preview_png() {
        use egui_wgpu::wgpu;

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

        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..wgpu::InstanceDescriptor::new_without_display_handle()
        });
        let adapter = rt
            .block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                force_fallback_adapter: true,
                compatible_surface: None,
                ..Default::default()
            }))
            .unwrap();
        let (device, queue) = rt
            .block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))
            .unwrap();
        let tex_format = wgpu::TextureFormat::Rgba8Unorm;
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("hud_preview"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: tex_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&wgpu::TextureViewDescriptor::default());
        let mut renderer = bgi_mask::egui_wgpu::EguiWgpuMaskRenderer::new(&device, tex_format);
        bgi_ui::BgiAppUi::configure_context(&renderer.ctx);
        renderer.render_to_view(
            &device,
            &queue,
            &mask_snap,
            &view,
            [w, h],
            1.0,
            wgpu::Color::TRANSPARENT,
        );

        let padded = (w * 4).div_ceil(256) * 256;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("hud_readback"),
            size: (padded * h) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        queue.submit(std::iter::once(enc.finish()));
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        rx.recv().unwrap().unwrap();

        let data = slice.get_mapped_range().unwrap();
        let mut out_rgba = vec![0u8; (w * h * 4) as usize];
        // 合成到浅蓝绿游戏风棋盘格背景上，方便直接预览透明磨砂效果
        for y in 0..h {
            for x in 0..w {
                let tile = ((x / 32) + (y / 32)) % 2 == 1;
                let (br, bg, bb) = if tile { (198.0f32, 218.0, 232.0) } else { (222.0f32, 236.0, 245.0) };
                let s = (y * padded + x * 4) as usize;
                let sr = data[s] as f32;
                let sg = data[s + 1] as f32;
                let sb = data[s + 2] as f32;
                let sa = data[s + 3] as f32 / 255.0;
                let d = ((y * w + x) * 4) as usize;
                // premultiplied over
                out_rgba[d] = (sr + br * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 1] = (sg + bg * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 2] = (sb + bb * (1.0 - sa)).clamp(0.0, 255.0) as u8;
                out_rgba[d + 3] = 255;
            }
        }
        drop(data);
        buf.unmap();
        let img = image::RgbaImage::from_raw(w, h, out_rgba).unwrap();
        img.save(&out_path).unwrap();
    }
}
mod script_host;
mod script_modules;
