#[allow(unused_imports)]
use super::*;

/// 启动需要游戏窗口的配置组/脚本步骤前，若当前未绑定或句柄已失效则自动重绑游戏窗口。
async fn ensure_selected_window_bound(snapshot: &mut UiSnapshot, core: &CoreEndpoint) {
    let needs_refresh = match snapshot.selected_window.as_ref() {
        None => true,
        Some(win) => {
            win.hwnd == 0
                || !unsafe {
                    windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(
                        windows::Win32::Foundation::HWND(win.hwnd as *mut std::ffi::c_void),
                    ))
                    .as_bool()
                }
        }
    };
    if !needs_refresh {
        return;
    }
    let pref = snapshot.config.preferred_process.clone();
    let Ok(list) = tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref)).await
    else {
        return;
    };
    snapshot.selected_window = find_preferred_game_window(&list, &snapshot.config.preferred_process);
    snapshot.available_windows = Arc::new(list);
    if let Some(win) = &snapshot.selected_window {
        core.emit_log(
            LogLevel::Info,
            "Capture",
            format!("自动绑定游戏窗口 -> {} ({}x{})", win.title, win.width, win.height),
        );
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn advance_group_step(
    mut step: Step,
    group_runner: &mut GroupRunner,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<bgi_input::RawInputHub>,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<CvOcrServices>,
    trigger_runtime: &mut TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    active_script: &mut Option<ActiveScript>,
    script_tx: &mpsc::UnboundedSender<ScriptFinished>,
    core: &CoreEndpoint,
    group_task_id: &mut Option<u64>,
) -> Result<(), String> {
    // 非 Pathing 项目：记录日志后自动推进，不占用任务槽。
    loop {
        match step {
            Step::Unsupported { project_type } => {
                core.emit_log(
                    LogLevel::Warn,
                    "ScriptGroup",
                    format!("项目类型 {project_type} 暂不支持，跳过该项"),
                );
                step = group_runner.on_finished(false).unwrap_or(Step::Done);
            }
            Step::RunKeyMouse { name, path } => {
                ensure_selected_window_bound(snapshot, core).await;
                let Some(window) = snapshot.selected_window.as_ref() else {
                    return Err("执行键鼠脚本前请先绑定游戏窗口".to_string());
                };
                let hwnd = window.hwnd;
                let json = std::fs::read_to_string(&path)
                    .map_err(|e| format!("读取键鼠脚本 {} 失败: {e}", path.display()))?;
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let script_id = *next_task_id;
                *next_task_id += 1;
                let lease = capturer.acquire_lease(crate::capture_service::LeaseDemand::script_task());
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                    _capture_lease: Some(lease),
                });
                let task_label = format!("键鼠: {name}");
                snapshot.active_script_name = Some(task_label.clone());
                snapshot.task_state = TaskState::Script {
                    task_id: script_id,
                    task_name: task_label,
                };
                trigger_runtime.set_task_mode(true);
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("开始执行键鼠脚本「{name}」"),
                );
                let finished_tx = script_tx.clone();
                tokio::spawn(async move {
                    let started = std::time::Instant::now();
                    let run_res = tokio::task::spawn_blocking(move || {
                        bgi_input::focus_window(hwnd);
                        crate::script_host::play_key_mouse_standalone(hwnd, &cancel, &json)
                    })
                    .await
                    .map_err(|e| e.to_string())
                    .and_then(|r| r);
                    let outcome = match run_res {
                        Ok(()) => Ok(bgi_script::ScriptOutcome {
                            completed: true,
                            error: None,
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                        Err(err) if err.contains("取消") => Err(bgi_script::ScriptError::Cancelled),
                        Err(err) => Ok(bgi_script::ScriptOutcome {
                            completed: false,
                            error: Some(err),
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                    };
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result: outcome,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::RunShell {
                command,
                disable,
                timeout_secs,
                output,
            } => {
                if disable || command.trim().is_empty() {
                    core.emit_log(
                        LogLevel::Warn,
                        "ScriptGroup",
                        "Shell 任务为空或已被禁用，跳过",
                    );
                    step = group_runner.on_finished(false).unwrap_or(Step::Done);
                    continue;
                }
                let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
                let script_id = *next_task_id;
                *next_task_id += 1;
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                    _capture_lease: None,
                });
                let task_label = format!("Shell: {command}");
                snapshot.active_script_name = Some(task_label.clone());
                snapshot.task_state = TaskState::Script {
                    task_id: script_id,
                    task_name: task_label,
                };
                core.emit_log(
                    LogLevel::Info,
                    "Shell",
                    format!("执行 Shell: {command} (超时 {}s)", timeout_secs),
                );
                let finished_tx = script_tx.clone();
                let log_pub = core.log_publisher();
                tokio::spawn(async move {
                    let started = std::time::Instant::now();
                    let mut cmd = tokio::process::Command::new("cmd");
                    cmd.args(["/C", &command]);
                    #[cfg(windows)]
                    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
                    let res = if timeout_secs <= 0 {
                        cmd.spawn()
                            .map(|_child| String::new())
                            .map_err(|e| e.to_string())
                    } else {
                        let deadline = Duration::from_secs(timeout_secs.max(1) as u64);
                        tokio::select! {
                            out = tokio::time::timeout(deadline, cmd.output()) => match out {
                                Ok(Ok(o)) if o.status.success() => {
                                    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
                                }
                                Ok(Ok(o)) => Err(format!(
                                    "Shell 退出码 {:?}: {}",
                                    o.status.code(),
                                    String::from_utf8_lossy(&o.stderr).trim()
                                )),
                                Ok(Err(e)) => Err(e.to_string()),
                                Err(_) => Err(format!("Shell 执行超时 ({timeout_secs}s)")),
                            },
                            _ = async {
                                while !cancel.load(std::sync::atomic::Ordering::Acquire) {
                                    tokio::time::sleep(Duration::from_millis(80)).await;
                                }
                            } => Err("已取消".to_string()),
                        }
                    };
                    if output && let Ok(ref text) = res {
                        let trimmed = text.trim();
                        if !trimmed.is_empty() {
                            log_pub.emit(LogLevel::Info, "Shell", trimmed.to_string());
                        }
                    }
                    let outcome = match res {
                        Ok(_) => Ok(bgi_script::ScriptOutcome {
                            completed: true,
                            error: None,
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                        Err(e) if e == "已取消" => Err(bgi_script::ScriptError::Cancelled),
                        Err(e) => Ok(bgi_script::ScriptOutcome {
                            completed: false,
                            error: Some(e),
                            log_calls: 0,
                            leaked_handles: 0,
                        }),
                    };
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result: outcome,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::RunScript {
                project_dir,
                main,
                settings,
            } => {
                use crate::script_host::CoreHostKernel;
                use bgi_script::{Engine, QuickJsEngine};

                let script_run = bgi_script::ScriptRun {
                    project_dir: project_dir.clone(),
                    main: main.clone(),
                    settings: match settings {
                        serde_json::Value::Object(map) => {
                            map.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
                        }
                        _ => std::collections::BTreeMap::new(),
                    },
                    cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
                    allowed_methods: Vec::new(),
                };
                let cancel = script_run.cancel.clone();
                let mut script_kernel = CoreHostKernel::new(
                    core.log_publisher(),
                    project_dir.clone(),
                    cancel.clone(),
                )
                .with_notification_config(snapshot.config.notification.clone());
                ensure_selected_window_bound(snapshot, core).await;
                if let Some(window) = snapshot.selected_window.as_ref() {
                    script_kernel = script_kernel.with_runtime(
                        window.hwnd,
                        window.process_name.clone(),
                        snapshot.config.restore_focus_on_lost,
                        snapshot.config.capture_mode,
                        capturer.clone(),
                        pool.clone(),
                        cv_ocr.clone(),
                        std::path::PathBuf::from(&snapshot.config.assets_dir),
                        std::path::PathBuf::from(&snapshot.config.pathing_dir),
                        pathing_tx.clone(),
                        trigger_runtime.task_pauses(),
                        trigger_runtime.task_leases(),
                        crate::mining_host::MiningActionLimits::from(&snapshot.config.task_limits),
                        snapshot.config.enable_e_skill_classify,
                    );
                } else {
                    core.emit_log(
                        LogLevel::Warn,
                        "ScriptGroup",
                        "未找到目标游戏窗口，JS 脚本将以无窗口模式运行（无法识图或执行自动拾取）",
                    );
                }
                let kernel = std::sync::Arc::new(script_kernel);
                crate::overlay_features::clear_script_recognition_masks();
                crate::overlay_features::js_mask_clear_all();
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("执行 JS 脚本「{}」", project_dir.display()),
                );
                let script_id = *next_task_id;
                *next_task_id += 1;
                let lease = capturer.acquire_lease(crate::capture_service::LeaseDemand::script_task());
                *active_script = Some(ActiveScript {
                    id: script_id,
                    cancel: cancel.clone(),
                    _capture_lease: Some(lease),
                });
                let script_label = project_dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("JS")
                    .to_string();
                let task_label = format!("JS: {script_label}");
                snapshot.active_script_name = Some(task_label.clone());
                snapshot.task_state = TaskState::Script {
                    task_id: script_id,
                    task_name: task_label,
                };
                trigger_runtime.set_task_mode(true);
                trigger_runtime.set_auto_pick_vk(crate::commands::auto_pick_key_vk(
                    &snapshot.config.auto_pick_key,
                ));
                match crate::commands::load_auto_pick_config_with_options(&snapshot.config) {
                    Ok(config) => trigger_runtime.set_auto_pick_config(Some(config)),
                    Err(error) => {
                        core.emit_log(
                            LogLevel::Warn,
                            "AutoPick",
                            format!("JS 拾取配置加载失败，使用默认配置: {error}"),
                        );
                        trigger_runtime.set_auto_pick_config(Some(Default::default()));
                    }
                }
                let finished_tx = script_tx.clone();
                tokio::spawn(async move {
                    use tracing::Instrument as _;
                    let script_label = script_run
                        .project_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(ToOwned::to_owned)
                        .unwrap_or_else(|| script_run.main.clone());
                    let script_span = tracing::info_span!(
                        target: "bgi::script",
                        "script.run",
                        task_kind = "js_script",
                        script_id = script_id,
                        script = %script_label,
                        ok = tracing::field::Empty,
                        error = tracing::field::Empty
                    );
                    let started = std::time::Instant::now();
                    let result = QuickJsEngine
                        .run(&script_run, kernel)
                        .instrument(script_span.clone())
                        .await;
                    match &result {
                        Ok(_) => {
                            script_span.record("ok", true);
                        }
                        Err(err) => {
                            script_span.record("ok", false);
                            script_span.record("error", err.to_string().as_str());
                        }
                    }
                    let _ = finished_tx.send(ScriptFinished {
                        id: script_id,
                        result,
                        elapsed_ms: started.elapsed().as_millis(),
                    });
                });
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::Done => {
                let notify = group_runner.current_notify_on_complete();
                let group_name = group_runner.current_group_name().to_string();
                group_runner.stop();
                snapshot.script_group_progress = None;
                *group_task_id = None;
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("配置组「{group_name}」执行结束"),
                );
                if notify || snapshot.config.notification.include_task_events {
                    crate::notifier::notify_async(
                        snapshot.config.notification.clone(),
                        core.log_publisher(),
                        crate::notifier::NotificationPayload::new(
                            "ScriptGroupEnd",
                            "Success",
                            format!("配置组「{group_name}」执行结束"),
                        ),
                    );
                }
                return Ok(());
            }
            Step::RunBuiltin {
                name,
                kind,
                settings,
                group_overrides,
            } => {
                ensure_selected_window_bound(snapshot, core).await;
                let requested_id = *next_task_id;
                let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
                let active_ov = group_overrides.as_ref().filter(|o| o.use_custom_tasks);
                let base_domain = active_ov
                    .and_then(|o| o.auto_domain.clone())
                    .unwrap_or_else(|| snapshot.config.auto_domain.clone());
                let base_boss = active_ov
                    .and_then(|o| o.auto_boss.clone())
                    .unwrap_or_else(|| snapshot.config.auto_boss.clone());
                let base_stygian = active_ov
                    .and_then(|o| o.auto_stygian.clone())
                    .unwrap_or_else(|| snapshot.config.auto_stygian.clone());
                let base_ley_line = active_ov
                    .and_then(|o| o.auto_ley_line.clone())
                    .unwrap_or_else(|| snapshot.config.auto_ley_line.clone());
                let base_fight_override = active_ov.and_then(|o| o.auto_fight.clone());
                let base_country = active_ov
                    .map(|o| o.guild_country.trim())
                    .filter(|s| !s.is_empty())
                    .unwrap_or("蒙德");

                let domain_cfg = merge_builtin_cfg(base_domain, settings.as_ref());
                let boss_cfg = merge_builtin_cfg(base_boss, settings.as_ref());
                let stygian_cfg = merge_builtin_cfg(base_stygian, settings.as_ref());
                let ley_line_cfg = merge_builtin_cfg(base_ley_line, settings.as_ref());
                let guild_country = settings
                    .as_ref()
                    .and_then(|v| v.get("country"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(base_country)
                    .to_string();
                let cfg_source = if active_ov.is_some() {
                    "本组独立任务设置"
                } else {
                    "全局独立任务设置"
                };
                core.emit_log(
                    LogLevel::Info,
                    "ScriptGroup",
                    format!("执行内置任务「{name}」（配置来源：{cfg_source}）"),
                );
                let log_pub = core.log_publisher();
                let title = format!("任务清单：{name}");
                crate::commands::spawn_host_task(
                    snapshot,
                    capturer,
                    pool,
                    cv_ocr,
                    trigger_runtime,
                    active_pathing,
                    next_task_id,
                    pathing_tx,
                    "bgi-group-builtin",
                    &title,
                    "script_group_builtin",
                    1,
                    move |host| {
                        host.fight_config_override = base_fight_override;
                        crate::daily_suite::run_builtin_step(
                            host,
                            &assets_dir,
                            &kind,
                            &domain_cfg,
                            &boss_cfg,
                            &stygian_cfg,
                            &ley_line_cfg,
                            &guild_country,
                            &log_pub,
                        )?;
                        Ok(1)
                    },
                )?;
                *group_task_id = Some(requested_id);
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
            Step::RunPath(path) => {
                ensure_selected_window_bound(snapshot, core).await;
                // 记录即将启动的任务 id，供 Finished 分支识别。
                let requested_id = *next_task_id;
                let previous_file = snapshot.active_path_file.clone();
                snapshot.active_path_file = Some(path.clone());
                let result = handle_command(
                    CoreCommand::StartBasicPathing,
                    snapshot,
                    raw_hub,
                    capturer,
                    pool,
                    frame_seq,
                    dbg_seq,
                    pace,
                    cv_ocr,
                    trigger_runtime,
                    active_pathing,
                    next_task_id,
                    pathing_tx,
                    core,
                )
                .await;
                snapshot.active_path_file = previous_file;
                if let Err(error) = result {
                    snapshot.active_path_file = Some(path);
                    return Err(error);
                }
                *group_task_id = Some(requested_id);
                snapshot.script_group_progress = group_runner.progress();
                return Ok(());
            }
        }
    }
}

fn merge_builtin_cfg<T: serde::Serialize + serde::de::DeserializeOwned>(
    base: T,
    overrides: Option<&serde_json::Value>,
) -> T {
    let Some(serde_json::Value::Object(ov_map)) = overrides else {
        return base;
    };
    let Ok(mut base_val) = serde_json::to_value(&base) else {
        return base;
    };
    let Some(base_map) = base_val.as_object_mut() else {
        return base;
    };
    for (k, v) in ov_map {
        let coerced = match (base_map.get(k), v) {
            (Some(serde_json::Value::Number(_)), serde_json::Value::String(s)) => {
                if let Ok(n) = s.trim().parse::<u64>() {
                    serde_json::Value::Number(n.into())
                } else {
                    continue;
                }
            }
            _ => v.clone(),
        };
        base_map.insert(k.clone(), coerced);
    }
    serde_json::from_value(base_val).unwrap_or(base)
}
