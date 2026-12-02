#[allow(unused_imports)]
use super::*;

pub(super) fn group_command_action(cmd: &CoreCommand) -> Option<String> {
    match cmd {
                    CoreCommand::RefreshScriptGroups => Some("refresh".to_string()),
                    CoreCommand::RefreshJsScripts => Some("refresh_js".to_string()),
                    CoreCommand::OpenJsScriptDir => Some("open_js_dir".to_string()),
                    CoreCommand::BrowseImportJsScriptDir => Some("browse_import_js".to_string()),
                    CoreCommand::ImportJsScriptDirs { .. } => Some("import_js".to_string()),
                    CoreCommand::SaveJsStandaloneSettings { folder_name, .. } => {
                        Some(format!("save_js_settings:{folder_name}"))
                    }
                    CoreCommand::BrowsePathingDir => Some("browse_pathing_dir".to_string()),
                    CoreCommand::OpenPathingDir => Some("open_pathing_dir".to_string()),
                    CoreCommand::BrowseImportPathingFiles => {
                        Some("browse_import_pathing".to_string())
                    }
                    CoreCommand::ImportPathingFiles { .. } => Some("import_pathing".to_string()),
                    CoreCommand::StartJsScript { folder_name } => {
                        Some(format!("start_js:{folder_name}"))
                    }
                    CoreCommand::StopActiveScript => Some("stop_active_script".to_string()),
                    CoreCommand::EmergencyStop => Some("emergency_stop".to_string()),
                    CoreCommand::StartKeyMouseScript { name } => {
                        Some(format!("start_km:{name}"))
                    }
                    CoreCommand::StartKeyMouseRecording => Some("start_km_rec".to_string()),
                    CoreCommand::StopKeyMouseRecording { .. } => Some("stop_km_rec".to_string()),
                    CoreCommand::StartOneDragon(_) => Some("start_one_dragon".to_string()),
                    CoreCommand::StartScriptGroup { name, from_index } => {
                        Some(format!("start:{name}:{}", from_index.unwrap_or(-1)))
                    }
                    CoreCommand::StopScriptGroup => Some("stop".to_string()),
                    CoreCommand::CreateScriptGroup { name } => Some(format!("create:{name}")),
                    CoreCommand::DeleteScriptGroup { name } => Some(format!("delete:{name}")),
                    CoreCommand::RenameScriptGroup { old_name, new_name } => {
                        Some(format!("rename:{old_name}->{new_name}"))
                    }
                    CoreCommand::DuplicateScriptGroup {
                        source_name,
                        new_name,
                    } => Some(format!("duplicate:{source_name}->{new_name}")),
                    CoreCommand::AddScriptGroupProject { group, name, .. } => {
                        Some(format!("add:{group}/{name}"))
                    }
                    CoreCommand::BatchAddScriptGroupProjects { group, items } => {
                        Some(format!("batch_add:{group}:{}", items.len()))
                    }
                    CoreCommand::ToggleScriptGroupProject { group, index, .. } => {
                        Some(format!("toggle:{group}/{index}"))
                    }
                    CoreCommand::MoveScriptGroupProject {
                        group,
                        index,
                        target_index,
                    } => Some(format!("move:{group}/{index}->{target_index}")),
                    CoreCommand::UpdateScriptGroupProject { group, index, .. } => {
                        Some(format!("update:{group}/{index}"))
                    }
                    CoreCommand::UpdateScriptGroupOptions { group, .. } => {
                        Some(format!("update_opts:{group}"))
                    }
                    CoreCommand::RemoveScriptGroupProject { group, index } => {
                        Some(format!("remove:{group}/{index}"))
                    }
                    CoreCommand::SetScriptRepoConfig(_) => Some("set_repo_cfg".to_string()),
                    CoreCommand::UpdateScriptRepo => Some("update_repo".to_string()),
                    CoreCommand::BrowseImportRepoZip => Some("browse_import_repo_zip".to_string()),
                    CoreCommand::ImportRepoZip { .. } => Some("import_repo_zip".to_string()),
                    CoreCommand::ResetScriptRepo => Some("reset_repo".to_string()),
                    CoreCommand::SubscribeRepoPaths { .. } => Some("subscribe_repo".to_string()),
                    CoreCommand::UnsubscribeRepoPaths { .. } => Some("unsubscribe_repo".to_string()),
                    CoreCommand::UpdateAllSubscribedScripts => Some("update_all_subscribed".to_string()),
                    CoreCommand::ImportSubscriptionUri { .. } => Some("import_sub_uri".to_string()),
                    CoreCommand::OpenReposDir => Some("open_repos_dir".to_string()),
                    _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_group_command(
    cmd: &CoreCommand,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    trigger_runtime: &mut TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    active_script: &mut Option<ActiveScript>,
    next_task_id: &mut u64,
    group_task_id: &mut Option<u64>,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    script_tx: &mpsc::UnboundedSender<ScriptFinished>,
    dialog_tx: &mpsc::UnboundedSender<CoreCommand>,
    core: &CoreEndpoint,
    user_dir: &PathBuf,
    repos_dir: &PathBuf,
    repo_tx: &mpsc::UnboundedSender<RepoAsyncResult>,
    group_runner: &mut GroupRunner,
    km_recorder: &mut crate::quick_tasks::KeyMouseRecorder,
    persisted_config_path: &PathBuf,
    previous_config: &bgi_control::CoreConfig,
) -> Result<(), String> {
                    let result = match cmd {
                        CoreCommand::RefreshScriptGroups => group_runner
                            .reload()
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                let (js_valid, js_invalid) =
                                    crate::script_group::list_js_scripts_with_diagnostics(
                                        &user_dir,
                                    );
                                snapshot.js_scripts = js_valid;
                                snapshot.invalid_js_scripts = js_invalid;
                                snapshot.key_mouse_scripts =
                                    crate::script_group::list_key_mouse_scripts(&user_dir);
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!(
                                        "已刷新 {} 个配置组、{} 个 JS 脚本、{} 个键鼠宏",
                                        snapshot.script_groups.len(),
                                        snapshot.js_scripts.len(),
                                        snapshot.key_mouse_scripts.len(),
                                    ),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        CoreCommand::RefreshJsScripts => {
                            let (js_valid, js_invalid) =
                                crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
                            snapshot.js_scripts = js_valid;
                            snapshot.invalid_js_scripts = js_invalid;
                            snapshot.key_mouse_scripts =
                                crate::script_group::list_key_mouse_scripts(&user_dir);
                            core.emit_log(
                                LogLevel::Info,
                                "Script",
                                format!(
                                    "已扫描 {} 个 JS 脚本、{} 个键鼠宏（异常 {} 个）",
                                    snapshot.js_scripts.len(),
                                    snapshot.key_mouse_scripts.len(),
                                    snapshot.invalid_js_scripts.len(),
                                ),
                            );
                            Ok(())
                        }
                        CoreCommand::OpenJsScriptDir => {
                            let dir = user_dir.join("JsScript");
                            crate::shell_dialogs::open_dir_in_explorer(&dir).map(|_| {
                                core.emit_log(
                                    LogLevel::Info,
                                    "Script",
                                    format!("已打开 JS 脚本目录: {}", dir.display()),
                                );
                            })
                        }
                        CoreCommand::BrowseImportJsScriptDir => {
                            let tx = dialog_tx.clone();
                            let initial = Some(user_dir.join("JsScript"));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_folder(
                                        "选择 JS 脚本项目文件夹（含 manifest.json）",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(Some(folder))) => {
                                        let _ = tx.send(CoreCommand::ImportJsScriptDirs {
                                            paths: vec![folder.to_string_lossy().into_owned()],
                                        });
                                    }
                                    Ok(Ok(None)) => {}
                                    Ok(Err(e)) => {
                                        log_pub.emit(LogLevel::Warn, "Script", e);
                                    }
                                    Err(e) => {
                                        log_pub.emit(
                                            LogLevel::Warn,
                                            "Script",
                                            format!("文件夹选择线程异常: {e}"),
                                        );
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportJsScriptDirs { paths } => {
                            match crate::script_group::import_js_script_dirs(&user_dir, paths) {
                                Ok(imported) => {
                                    let (js_valid, js_invalid) =
                                        crate::script_group::list_js_scripts_with_diagnostics(
                                            &user_dir,
                                        );
                                    snapshot.js_scripts = js_valid;
                                    snapshot.invalid_js_scripts = js_invalid;
                                    core.emit_log(
                                        LogLevel::Info,
                                        "Script",
                                        format!("已导入 {} 个 JS 脚本: {}", imported.len(), imported.join(", ")),
                                    );
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        CoreCommand::SaveJsStandaloneSettings {
                            folder_name,
                            settings,
                        } => crate::script_group::save_standalone_js_settings(
                            &user_dir,
                            folder_name,
                            settings,
                        )
                        .map(|_| {
                            let (js_valid, js_invalid) =
                                crate::script_group::list_js_scripts_with_diagnostics(&user_dir);
                            snapshot.js_scripts = js_valid;
                            snapshot.invalid_js_scripts = js_invalid;
                            core.emit_log(
                                LogLevel::Info,
                                "Script",
                                format!("已保存 JS 脚本「{folder_name}」参数设置"),
                            );
                        }),
                        CoreCommand::BrowsePathingDir => {
                            let tx = dialog_tx.clone();
                            let initial = (!snapshot.config.pathing_dir.trim().is_empty())
                                .then(|| PathBuf::from(&snapshot.config.pathing_dir));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_folder(
                                        "选择地图追踪路径文件夹",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(Some(folder))) => {
                                        let _ = tx.send(CoreCommand::SetPathingDir(
                                            folder.to_string_lossy().into_owned(),
                                        ));
                                    }
                                    Ok(Ok(None)) => {}
                                    Ok(Err(e)) => log_pub.emit(LogLevel::Warn, "Pathing", e),
                                    Err(e) => log_pub.emit(
                                        LogLevel::Warn,
                                        "Pathing",
                                        format!("目录选择线程异常: {e}"),
                                    ),
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::OpenPathingDir => {
                            let dir = if snapshot.config.pathing_dir.trim().is_empty() {
                                user_dir.join("AutoPathing")
                            } else {
                                PathBuf::from(&snapshot.config.pathing_dir)
                            };
                            crate::shell_dialogs::open_dir_in_explorer(&dir).map(|_| {
                                core.emit_log(
                                    LogLevel::Info,
                                    "Pathing",
                                    format!("已打开路径目录: {}", dir.display()),
                                );
                            })
                        }
                        CoreCommand::BrowseImportPathingFiles => {
                            let tx = dialog_tx.clone();
                            let initial = (!snapshot.config.pathing_dir.trim().is_empty())
                                .then(|| PathBuf::from(&snapshot.config.pathing_dir));
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_json_files(
                                        "选择要导入的地图追踪路线 (.json)",
                                        initial.as_deref(),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(files)) if !files.is_empty() => {
                                        let paths = files
                                            .into_iter()
                                            .map(|p| p.to_string_lossy().into_owned())
                                            .collect();
                                        let _ = tx.send(CoreCommand::ImportPathingFiles { paths });
                                    }
                                    Ok(Ok(_)) => {}
                                    Ok(Err(e)) => log_pub.emit(LogLevel::Warn, "Pathing", e),
                                    Err(e) => log_pub.emit(
                                        LogLevel::Warn,
                                        "Pathing",
                                        format!("文件选择线程异常: {e}"),
                                    ),
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportPathingFiles { paths } => {
                            let dest = if snapshot.config.pathing_dir.trim().is_empty() {
                                let auto_dir = user_dir.join("AutoPathing");
                                snapshot.config.pathing_dir =
                                    auto_dir.to_string_lossy().into_owned();
                                let _ = persist_config(
                                    &persisted_config_path,
                                    &previous_config,
                                    &snapshot.config,
                                    &core,
                                );
                                auto_dir
                            } else {
                                PathBuf::from(&snapshot.config.pathing_dir)
                            };
                            match crate::script_group::import_pathing_files(&dest, paths) {
                                Ok(count) => {
                                    let scan_dir = dest.to_string_lossy().into_owned();
                                    let scanned = tokio::task::spawn_blocking(move || {
                                        bgi_pathing::scan_path_directory(scan_dir, usize::MAX)
                                    })
                                    .await
                                    .unwrap_or_default();
                                    snapshot.paths = scanned;
                                    if snapshot.active_path_file.is_none() {
                                        snapshot.active_path_file =
                                            snapshot.paths.first().map(|p| p.file_path.clone());
                                    }
                                    core.emit_log(
                                        LogLevel::Info,
                                        "Pathing",
                                        format!(
                                            "已导入 {count} 条路线至 {}（当前共 {} 条）",
                                            dest.display(),
                                            snapshot.paths.len()
                                        ),
                                    );
                                    Ok(())
                                }
                                Err(e) => Err(e),
                            }
                        }
                        CoreCommand::StartJsScript { folder_name } => {
                            if active_script.is_some()
                                || active_pathing.is_some()
                                || snapshot.task_state.is_task_active()
                            {
                                Err("已有任务或脚本正在运行，请先停止".to_string())
                            } else {
                                match crate::script_group::load_standalone_js(
                                    &user_dir,
                                    folder_name,
                                ) {
                                    Ok((project_dir, main, settings)) => advance_group_step(
                                        Step::RunScript {
                                            project_dir,
                                            main,
                                            settings,
                                        },
                                        group_runner,
                                        snapshot,
                                        raw_hub,
                                        &capturer,
                                        &pool,
                                        frame_seq,
                                        dbg_seq,
                                        pace,
                                        &cv_ocr,
                                        trigger_runtime,
                                        active_pathing,
                                        next_task_id,
                                        &pathing_tx,
                                        active_script,
                                        &script_tx,
                                        &core,
                                        group_task_id,
                                    )
                                    .await,
                                    Err(e) => Err(e),
                                }
                            }
                        }
                        CoreCommand::StartKeyMouseScript { name } => {
                            if active_script.is_some()
                                || active_pathing.is_some()
                                || snapshot.task_state.is_task_active()
                            {
                                Err("已有任务或脚本正在运行，请先停止".to_string())
                            } else {
                                let km_dir = user_dir.join("KeyMouseScript");
                                let mut path = km_dir.join(name);
                                if !path.is_file() && !name.to_ascii_lowercase().ends_with(".json") {
                                    path = km_dir.join(format!("{name}.json"));
                                }
                                if !path.is_file() {
                                    Err(format!("找不到键鼠脚本: {}", path.display()))
                                } else {
                                    advance_group_step(
                                        Step::RunKeyMouse {
                                            name: name.clone(),
                                            path,
                                        },
                                        group_runner,
                                        snapshot,
                                        raw_hub,
                                        &capturer,
                                        &pool,
                                        frame_seq,
                                        dbg_seq,
                                        pace,
                                        &cv_ocr,
                                        trigger_runtime,
                                        active_pathing,
                                        next_task_id,
                                        &pathing_tx,
                                        active_script,
                                        &script_tx,
                                        &core,
                                        group_task_id,
                                    )
                                    .await
                                }
                            }
                        }
                        CoreCommand::StartKeyMouseRecording => {
                            if km_recorder.is_active() {
                                Err("键鼠宏正在录制中".to_string())
                            } else {
                                let hwnd = snapshot
                                    .selected_window
                                    .as_ref()
                                    .map(|w| w.hwnd)
                                    .unwrap_or(0);
                                km_recorder.start(hwnd);
                                snapshot.key_mouse_recording = true;
                                core.emit_log(
                                    LogLevel::Info,
                                    "KeyMouseRecord",
                                    "已开始录制全局键盘与鼠标操作",
                                );
                                Ok(())
                            }
                        }
                        CoreCommand::StopKeyMouseRecording { name } => {
                            if !km_recorder.is_active() {
                                Err("当前未在录制键鼠宏".to_string())
                            } else {
                                match km_recorder.stop_and_save(&user_dir, name.as_deref()) {
                                    Ok(saved) => {
                                        snapshot.key_mouse_recording = false;
                                        snapshot.key_mouse_scripts =
                                            crate::script_group::list_key_mouse_scripts(&user_dir);
                                        core.emit_log(
                                            LogLevel::Info,
                                            "KeyMouseRecord",
                                            format!("已保存键鼠宏: {}", saved.display()),
                                        );
                                        Ok(())
                                    }
                                    Err(e) => {
                                        snapshot.key_mouse_recording = false;
                                        Err(e)
                                    }
                                }
                            }
                        }
                        CoreCommand::StartOneDragon(cfg) => {
                            let cfg = cfg.clone();
                            snapshot.config.one_dragon = cfg.clone();
                            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
                            let user_dir_clone = user_dir.clone();
                            let domain_cfg = snapshot.config.auto_domain.clone();
                            let boss_cfg = snapshot.config.auto_boss.clone();
                            let stygian_cfg = snapshot.config.auto_stygian.clone();
                            let ley_line_cfg = snapshot.config.auto_ley_line.clone();
                            let notif_cfg = snapshot.config.notification.clone();
                            let log_pub = core.log_publisher();
                            let requested = cfg.steps.iter().filter(|s| s.enabled).count().max(1) as u32;
                            let title = format!("一条龙：{}", cfg.profile_name);
                            crate::commands::spawn_host_task(
                                snapshot,
                                &capturer,
                                &pool,
                                &cv_ocr,
                                trigger_runtime,
                                active_pathing,
                                next_task_id,
                                &pathing_tx,
                                "bgi-one-dragon",
                                &title,
                                "one_dragon",
                                requested,
                                move |host| {
                                    crate::daily_suite::run_one_dragon(
                                        host,
                                        &assets_dir,
                                        &user_dir_clone,
                                        &cfg,
                                        &domain_cfg,
                                        &boss_cfg,
                                        &stygian_cfg,
                                        &ley_line_cfg,
                                        &notif_cfg,
                                        &log_pub,
                                    )
                                },
                            )
                        }
                        CoreCommand::StopActiveScript => {
                            if let Some(active) = active_script.take() {
                                active.cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            if group_runner.is_running() {
                                group_runner.stop();
                                *group_task_id = None;
                                snapshot.script_group_progress = None;
                            }
                            snapshot.active_script_name = None;
                            trigger_runtime.set_task_mode(false);
                            core.emit_log(LogLevel::Info, "Script", "已请求停止当前脚本");
                            Ok(())
                        }
                        CoreCommand::EmergencyStop => {
                            if let Some(active) = active_script.take() {
                                active.cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            if group_runner.is_running() {
                                group_runner.stop();
                                *group_task_id = None;
                                snapshot.script_group_progress = None;
                            }
                            snapshot.active_script_name = None;
                            for id in crate::html_mask_host::get_window_ids() {
                                crate::html_mask_host::close_window(&id);
                            }
                            handle_command(
                                CoreCommand::EmergencyStop,
                                snapshot,
                                raw_hub,
                                &capturer,
                                &pool,
                                frame_seq,
                                dbg_seq,
                                pace,
                                &cv_ocr,
                                trigger_runtime,
                                active_pathing,
                                next_task_id,
                                &pathing_tx,
                                &core,
                            )
                            .await
                        }
                        CoreCommand::StopScriptGroup => {
                            if let Some(active) = active_script.take() {
                                active.cancel.store(true, std::sync::atomic::Ordering::Release);
                            }
                            snapshot.active_script_name = None;
                            group_runner.stop();
                            trigger_runtime.set_task_mode(false);
                            *group_task_id = None;
                            snapshot.script_group_progress = None;
                            // 若当前路径任务属于配置组，一并停止。
                            if active_pathing.is_some() {
                                stop_and_join_active_pathing(
                                    snapshot,
                                    active_pathing,
                                    &core,
                                    "配置组已停止",
                                )
                                .await
                                .ok();
                                trigger_runtime.set_task_mode(false);
                            }
                            core.emit_log(LogLevel::Info, "ScriptGroup", "已停止配置组");
                            Ok(())
                        }
                        CoreCommand::StartScriptGroup { name, from_index } => {
                            if active_script.is_some() || active_pathing.is_some() || snapshot.task_state.is_task_active() {
                                Err("已有任务或 JS 脚本在执行，无法启动配置组".to_string())
                            } else {
                                group_runner.set_pathing_root(resolve_pathing_root(&snapshot));
                                match group_runner.start(name, *from_index) {
                                    Ok(step) => {
                                        snapshot.script_group_progress = group_runner.progress();
                                        advance_group_step(
                                            step,
                                            group_runner,
                                            snapshot,
                                            raw_hub,
                                            &capturer,
                                            &pool,
                                            frame_seq,
                                            dbg_seq,
                                            pace,
                                            &cv_ocr,
                                            trigger_runtime,
                                            active_pathing,
                                            next_task_id,
                                            &pathing_tx,
                                            active_script,
                                            &script_tx,
                                            &core,
                                            group_task_id,
                                        )
                                        .await
                                    }
                                    Err(error) => Err(error),
                                }
                            }
                        }
                        CoreCommand::CreateScriptGroup { name } => {
                            group_runner
                                .create_group(name)
                                .map(|_| {
                                    snapshot.script_groups = group_runner.summaries();
                                    core.emit_log(
                                        LogLevel::Info,
                                        "ScriptGroup",
                                        format!("已新建配置组「{name}」"),
                                    );
                                })
                                .map_err(|e| e.to_string())
                        }
                        CoreCommand::DeleteScriptGroup { name } => {
                            group_runner
                                .delete_group(name)
                                .map(|_| {
                                    snapshot.script_groups = group_runner.summaries();
                                    core.emit_log(
                                        LogLevel::Info,
                                        "ScriptGroup",
                                        format!("已删除配置组「{name}」"),
                                    );
                                })
                                .map_err(|e| e.to_string())
                        }
                        CoreCommand::RenameScriptGroup { old_name, new_name } => group_runner
                            .rename_group(old_name, new_name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已重命名配置组「{old_name}」->「{new_name}」"),
                                );
                            }),
                        CoreCommand::DuplicateScriptGroup {
                            source_name,
                            new_name,
                        } => group_runner
                            .duplicate_group(source_name, new_name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已复制配置组「{source_name}」->「{new_name}」"),
                                );
                            }),
                        CoreCommand::AddScriptGroupProject {
                            group,
                            project_type,
                            folder_name,
                            name,
                        } => group_runner
                            .add_project(group, project_type, folder_name, name)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已往「{group}」添加项目「{name}」（{project_type}）"),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        CoreCommand::BatchAddScriptGroupProjects { group, items } => group_runner
                            .batch_add_projects(group, items)
                            .map(|count| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已批量往「{group}」添加 {count} 个项目"),
                                );
                            }),
                        CoreCommand::ToggleScriptGroupProject {
                            group,
                            index,
                            enabled,
                        } => group_runner
                            .toggle_project(group, *index, *enabled)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                            }),
                        CoreCommand::MoveScriptGroupProject {
                            group,
                            index,
                            target_index,
                        } => group_runner
                            .move_project(group, *index, *target_index)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                            }),
                        CoreCommand::UpdateScriptGroupProject {
                            group,
                            index,
                            run_num,
                            js_script_settings,
                        } => group_runner
                            .update_project(group, *index, *run_num, js_script_settings.clone())
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已更新配置组「{group}」项目 #{index} 设置"),
                                );
                            }),
                        CoreCommand::UpdateScriptGroupOptions {
                            group,
                            notify_on_complete,
                        } => group_runner
                            .update_group_options(group, *notify_on_complete)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已更新配置组「{group}」选项"),
                                );
                            }),
                        CoreCommand::RemoveScriptGroupProject { group, index } => group_runner
                            .remove_project(group, *index)
                            .map(|_| {
                                snapshot.script_groups = group_runner.summaries();
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptGroup",
                                    format!("已从「{group}」删除项目序号 {index}"),
                                );
                            })
                            .map_err(|e| e.to_string()),
                        CoreCommand::OpenReposDir => {
                            crate::shell_dialogs::open_dir_in_explorer(repos_dir).map(|_| {
                                core.emit_log(
                                    LogLevel::Info,
                                    "ScriptRepo",
                                    format!("已打开仓库目录: {}", repos_dir.display()),
                                );
                            })
                        }
                        CoreCommand::SetScriptRepoConfig(cfg) => {
                            snapshot.config.script_repo = cfg.clone();
                            persist_config(
                                persisted_config_path,
                                previous_config,
                                &snapshot.config,
                                core,
                            )?;
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let repo_cfg = snapshot.config.script_repo.clone();
                            let rtx = repo_tx.clone();
                            tokio::spawn(async move {
                                let cat = tokio::task::spawn_blocking(move || {
                                    crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &repo_cfg,
                                        false,
                                        String::new(),
                                    )
                                })
                                .await
                                .unwrap_or_default();
                                let _ = rtx.send(RepoAsyncResult {
                                    catalog: cat,
                                    rescan_local: false,
                                    toast_log: None,
                                    updated_config_time: None,
                                    add_to_group: None,
                                });
                            });
                            Ok(())
                        }
                        CoreCommand::UpdateScriptRepo => {
                            if snapshot.repo_catalog.updating {
                                return Err("仓库正在更新中，请稍候".to_string());
                            }
                            let url = crate::script_repo::resolve_repo_url(&snapshot.config.script_repo)
                                .ok_or_else(|| "请先在脚本仓库页面填写有效的自定义仓库 URL".to_string())?;
                            snapshot.repo_catalog.updating = true;
                            snapshot.repo_catalog.progress_text = "正在拉取脚本仓库索引...".to_string();
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let rtx = repo_tx.clone();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let upd = crate::script_repo::updater::update_center_repo(&rdir, &url);
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (upd, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok((_, changed)), cat)) => {
                                        let now = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap_or_default()
                                            .as_secs();
                                        let msg = if changed {
                                            format!("脚本仓库更新成功（共 {} 条资源）", cat.entries.len())
                                        } else {
                                            format!("脚本仓库已是最新版本（共 {} 条资源）", cat.entries.len())
                                        };
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Info, msg)),
                                            updated_config_time: Some(now),
                                            add_to_group: None,
                                        });
                                    }
                                    Ok((Err(e), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("更新脚本仓库失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: Default::default(),
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("更新仓库线程异常: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::BrowseImportRepoZip => {
                            let tx = dialog_tx.clone();
                            let initial = repos_dir.clone();
                            let log_pub = core.log_publisher();
                            tokio::spawn(async move {
                                match tokio::task::spawn_blocking(move || {
                                    crate::shell_dialogs::pick_zip_file(
                                        "选择脚本仓库离线压缩包 (.zip)",
                                        Some(&initial),
                                    )
                                })
                                .await
                                {
                                    Ok(Ok(Some(path))) => {
                                        let _ = tx.send(CoreCommand::ImportRepoZip {
                                            path: path.to_string_lossy().into_owned(),
                                        });
                                    }
                                    Ok(Ok(None)) => {}
                                    Ok(Err(e)) => log_pub.emit(LogLevel::Warn, "ScriptRepo", e),
                                    Err(e) => log_pub.emit(
                                        LogLevel::Warn,
                                        "ScriptRepo",
                                        format!("选择压缩包线程异常: {e}"),
                                    ),
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportRepoZip { path } => {
                            if snapshot.repo_catalog.updating {
                                return Err("仓库正在更新中，请稍候".to_string());
                            }
                            snapshot.repo_catalog.updating = true;
                            snapshot.repo_catalog.progress_text = "正在解压导入离线仓库包...".to_string();
                            let zip_path = PathBuf::from(path);
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let rtx = repo_tx.clone();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let imp = crate::script_repo::updater::import_local_repo_zip(&rdir, &zip_path);
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (imp, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok(_), cat)) => {
                                        let now = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap_or_default()
                                            .as_secs();
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Info, "离线脚本仓库 ZIP 导入完成".to_string())),
                                            updated_config_time: Some(now),
                                            add_to_group: None,
                                        });
                                    }
                                    Ok((Err(e), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("导入仓库 ZIP 失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: Default::default(),
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("导入线程异常: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ResetScriptRepo => {
                            if snapshot.repo_catalog.updating {
                                return Err("仓库正在更新中，请稍后再重置".to_string());
                            }
                            let url = crate::script_repo::resolve_repo_url(&snapshot.config.script_repo);
                            crate::script_repo::updater::reset_repo_dir(repos_dir, url.as_deref())?;
                            snapshot.repo_catalog = crate::script_repo::index::build_repo_catalog_snapshot(
                                repos_dir,
                                user_dir,
                                &snapshot.config.script_repo,
                                false,
                                String::new(),
                            );
                            core.emit_log(LogLevel::Info, "ScriptRepo", "已重置本地脚本仓库缓存");
                            Ok(())
                        }
                        CoreCommand::SubscribeRepoPaths { paths, add_to_group } => {
                            if paths.is_empty() {
                                return Err("未选择要订阅的路径".to_string());
                            }
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let paths_clone = paths.clone();
                            let group_opt = add_to_group.clone().filter(|g| !g.trim().is_empty());
                            let rtx = repo_tx.clone();
                            snapshot.repo_catalog.updating = true;
                            snapshot.repo_catalog.progress_text = format!("正在订阅并检出 {} 项...", paths.len());
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let sub = crate::script_repo::checkout::subscribe_and_checkout(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        &paths_clone,
                                    );
                                    let batch = group_opt.map(|g| {
                                        let items = repo_paths_to_batch_items(&paths_clone, &udir);
                                        (g, items)
                                    });
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (sub, batch, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok((ok, fail)), batch, cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: true,
                                            toast_log: Some((
                                                LogLevel::Info,
                                                format!("订阅检出完成：成功 {ok} 项，失败 {fail} 项"),
                                            )),
                                            updated_config_time: None,
                                            add_to_group: batch,
                                        });
                                    }
                                    Ok((Err(e), _, cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("订阅失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: Default::default(),
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("订阅线程异常: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::UnsubscribeRepoPaths { paths, delete_local } => {
                            let paths_clone = paths.clone();
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let del = *delete_local;
                            let rtx = repo_tx.clone();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let unsub = crate::script_repo::checkout::unsubscribe_paths(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        &paths_clone,
                                        del,
                                    );
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (unsub, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok(cnt), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: del,
                                            toast_log: Some((LogLevel::Info, format!("已取消订阅 {cnt} 项"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Ok((Err(e), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("取消订阅失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(_) => {}
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::UpdateAllSubscribedScripts => {
                            if snapshot.repo_catalog.updating {
                                return Err("仓库正在更新中，请稍候".to_string());
                            }
                            snapshot.repo_catalog.updating = true;
                            snapshot.repo_catalog.progress_text = "正在同步并更新全部已订阅脚本...".to_string();
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let rtx = repo_tx.clone();
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let upd = crate::script_repo::checkout::update_all_subscribed(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                    );
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (upd, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok((ok, fail)), cat)) => {
                                        let now = std::time::SystemTime::now()
                                            .duration_since(std::time::UNIX_EPOCH)
                                            .unwrap_or_default()
                                            .as_secs();
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: ok > 0,
                                            toast_log: Some((
                                                LogLevel::Info,
                                                format!("已更新全部订阅脚本：成功 {ok} 项，失败 {fail} 项"),
                                            )),
                                            updated_config_time: Some(now),
                                            add_to_group: None,
                                        });
                                    }
                                    Ok((Err(e), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("一键更新订阅失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(e) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: Default::default(),
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("更新线程异常: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                }
                            });
                            Ok(())
                        }
                        CoreCommand::ImportSubscriptionUri { uri } => {
                            let parsed = crate::script_repo::index::parse_subscription_uri(uri)?;
                            let rdir = repos_dir.clone();
                            let udir = user_dir.clone();
                            let cfg = snapshot.config.script_repo.clone();
                            let rtx = repo_tx.clone();
                            snapshot.repo_catalog.updating = true;
                            snapshot.repo_catalog.progress_text = format!("正在导入订阅链接 ({} 项)...", parsed.len());
                            tokio::spawn(async move {
                                let res = tokio::task::spawn_blocking(move || {
                                    let sub = crate::script_repo::checkout::subscribe_and_checkout(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        &parsed,
                                    );
                                    let cat = crate::script_repo::index::build_repo_catalog_snapshot(
                                        &rdir,
                                        &udir,
                                        &cfg,
                                        false,
                                        String::new(),
                                    );
                                    (sub, cat)
                                })
                                .await;
                                match res {
                                    Ok((Ok((ok, fail)), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: true,
                                            toast_log: Some((
                                                LogLevel::Info,
                                                format!("订阅链接导入完成：成功 {ok} 项，失败 {fail} 项"),
                                            )),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Ok((Err(e), cat)) => {
                                        let _ = rtx.send(RepoAsyncResult {
                                            catalog: cat,
                                            rescan_local: false,
                                            toast_log: Some((LogLevel::Error, format!("导入订阅链接失败: {e}"))),
                                            updated_config_time: None,
                                            add_to_group: None,
                                        });
                                    }
                                    Err(_) => {}
                                }
                            });
                            Ok(())
                        }
                        _ => Ok(()),
                    };
    result
}
