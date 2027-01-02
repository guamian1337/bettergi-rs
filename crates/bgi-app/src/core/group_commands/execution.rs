//! 脚本、键鼠宏、一条龙与配置组启停控制命令。

#[allow(unused_imports)]
use super::super::*;
use super::GroupCommandCtx;

pub(super) async fn handle_execution(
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
        CoreCommand::RenameKeyMouseScript { old_name, new_name } => {
            let final_name =
                crate::script_group::rename_key_mouse_script(user_dir, old_name, new_name)?;
            snapshot.key_mouse_scripts = Arc::new(crate::script_group::list_key_mouse_scripts(user_dir));
            core.emit_log(
                LogLevel::Info,
                "KeyMouseRecord",
                format!("已重命名键鼠脚本「{old_name}」->「{final_name}」"),
            );
            Ok(())
        }
        CoreCommand::DeleteKeyMouseScript { name } => {
            crate::script_group::delete_key_mouse_script(user_dir, name)?;
            snapshot.key_mouse_scripts = Arc::new(crate::script_group::list_key_mouse_scripts(user_dir));
            core.emit_log(
                LogLevel::Info,
                "KeyMouseRecord",
                format!("已删除键鼠脚本「{name}」"),
            );
            Ok(())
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
                            Arc::new(crate::script_group::list_key_mouse_scripts(&user_dir));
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
            if cfg.profile_name.trim() == snapshot.config.one_dragon.profile_name.trim() {
                snapshot.config.one_dragon = cfg.clone();
            }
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
            clear_script_task_state(snapshot);
            trigger_runtime.set_task_mode(false);
            crate::overlay_features::clear_script_recognition_masks();
            crate::overlay_features::js_mask_clear_all();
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
            clear_script_task_state(snapshot);
            crate::overlay_features::clear_script_recognition_masks();
            crate::overlay_features::js_mask_clear_all();
            crate::combat_vision::clear_combat_vision_masks();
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
            clear_script_task_state(snapshot);
            group_runner.stop();
            trigger_runtime.set_task_mode(false);
            crate::overlay_features::clear_script_recognition_masks();
            crate::overlay_features::js_mask_clear_all();
            crate::combat_vision::clear_combat_vision_masks();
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
        _ => Ok(()),
    }
}
