//! 脚本与路径目录刷新、浏览与导入命令。

#[allow(unused_imports)]
use super::super::*;
use super::GroupCommandCtx;

pub(super) async fn handle_import_dir(
    cmd: &CoreCommand,
    ctx: GroupCommandCtx<'_>,
) -> Result<(), String> {
    #[allow(unused_variables)]
    let GroupCommandCtx {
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
        active_script,
        next_task_id,
        group_task_id,
        pathing_tx,
        script_tx,
        dialog_tx,
        core,
        user_dir,
        repos_dir,
        repo_tx,
        repo_progress_tx,
        repo_cancel,
        group_runner,
        km_recorder,
        persisted_config_path,
        previous_config,
    } = ctx;
    match cmd {
        CoreCommand::RefreshScriptGroups => group_runner
            .reload()
            .map(|_| {
                snapshot.script_groups = Arc::new(group_runner.summaries());
                let (js_valid, js_invalid) =
                    crate::script_group::list_js_scripts_with_diagnostics(
                        &user_dir,
                    );
                snapshot.js_scripts = Arc::new(js_valid);
                snapshot.invalid_js_scripts = Arc::new(js_invalid);
                snapshot.key_mouse_scripts =
                    Arc::new(crate::script_group::list_key_mouse_scripts(&user_dir));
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
            snapshot.js_scripts = Arc::new(js_valid);
            snapshot.invalid_js_scripts = Arc::new(js_invalid);
            snapshot.key_mouse_scripts =
                Arc::new(crate::script_group::list_key_mouse_scripts(&user_dir));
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
                    snapshot.js_scripts = Arc::new(js_valid);
                    snapshot.invalid_js_scripts = Arc::new(js_invalid);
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
            snapshot.js_scripts = Arc::new(js_valid);
            snapshot.invalid_js_scripts = Arc::new(js_invalid);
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
                    snapshot.paths = Arc::new(scanned);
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
        _ => Ok(()),
    }
}
