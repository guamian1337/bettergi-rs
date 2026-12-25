//! 配置组与组内项目增删改排命令。

#[allow(unused_imports)]
use super::super::*;
use super::GroupCommandCtx;

pub(super) fn handle_crud(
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
        } => {
            group_runner.set_pathing_root(resolve_pathing_root(snapshot));
            group_runner
                .add_project(group, project_type, folder_name, name)
                .map(|_| {
                    snapshot.script_groups = group_runner.summaries();
                    core.emit_log(
                        LogLevel::Info,
                        "ScriptGroup",
                        format!("已往「{group}」添加项目「{name}」（{project_type}）"),
                    );
                })
                .map_err(|e| e.to_string())
        }
        CoreCommand::BatchAddScriptGroupProjects { group, items } => {
            group_runner.set_pathing_root(resolve_pathing_root(snapshot));
            group_runner
                .batch_add_projects(group, items)
                .map(|count| {
                    snapshot.script_groups = group_runner.summaries();
                    core.emit_log(
                        LogLevel::Info,
                        "ScriptGroup",
                        format!("已批量往「{group}」添加 {count} 个项目"),
                    );
                })
        }
        CoreCommand::ToggleScriptGroupProject {
            group,
            index,
            enabled,
        } => group_runner
            .toggle_project(group, *index, *enabled)
            .map(|_| {
                snapshot.script_groups = group_runner.summaries();
            }),
        CoreCommand::SetAllScriptGroupProjectsEnabled { group, enabled } => group_runner
            .set_all_projects_enabled(group, *enabled)
            .map(|changed| {
                snapshot.script_groups = group_runner.summaries();
                let verb = if *enabled { "启用" } else { "禁用" };
                let msg = if changed > 0 {
                    format!("已全部{verb}配置组「{group}」的 {changed} 个项目")
                } else {
                    format!("配置组「{group}」所有项目均已{verb}")
                };
                core.emit_log(LogLevel::Info, "ScriptGroup", msg);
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
        _ => Ok(()),
    }
}
