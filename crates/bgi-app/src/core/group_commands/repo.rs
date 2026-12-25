//! 脚本仓库与订阅管理命令。

#[allow(unused_imports)]
use super::super::*;
use super::GroupCommandCtx;

pub(super) async fn handle_repo(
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
        CoreCommand::CancelUpdateCenterRepo => {
            repo_cancel.store(true, std::sync::atomic::Ordering::Release);
            if snapshot.repo_catalog.updating {
                snapshot.repo_catalog.progress_text = "正在取消仓库更新...".to_string();
                core.emit_log(LogLevel::Info, "ScriptRepo", "已请求取消脚本仓库更新");
            }
            Ok(())
        }
        CoreCommand::UpdateScriptRepo => {
            if snapshot.repo_catalog.updating {
                return Err("仓库正在更新中，请稍候".to_string());
            }
            let url = crate::script_repo::resolve_repo_url(&snapshot.config.script_repo)
                .ok_or_else(|| "请先在脚本仓库页面填写有效的自定义仓库 URL".to_string())?;
            repo_cancel.store(false, std::sync::atomic::Ordering::Release);
            snapshot.repo_catalog.updating = true;
            snapshot.repo_catalog.progress_text = "正在连接脚本仓库...".to_string();
            let rdir = repos_dir.clone();
            let udir = user_dir.clone();
            let cfg = snapshot.config.script_repo.clone();
            let rtx = repo_tx.clone();
            let ptx = repo_progress_tx.clone();
            let cancel_flag = Arc::clone(repo_cancel);
            tokio::spawn(async move {
                let res = tokio::task::spawn_blocking(move || {
                    let on_progress = |msg: &str| {
                        let _ = ptx.send(msg.to_string());
                    };
                    let upd = crate::script_repo::updater::update_center_repo_with_progress(
                        &rdir,
                        &url,
                        &cancel_flag,
                        &on_progress,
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
                    Ok((Ok((_, changed)), cat)) => {
                        if !cat.repo_ready {
                            let _ = rtx.send(RepoAsyncResult {
                                catalog: cat,
                                rescan_local: false,
                                toast_log: Some((
                                    LogLevel::Error,
                                    "脚本仓库已拉取，但 repo.json 缺失或解析失败".to_string(),
                                )),
                                updated_config_time: None,
                                add_to_group: None,
                            });
                        } else {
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
    }
}
