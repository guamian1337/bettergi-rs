mod crud;
mod execution;
mod import_dir;
mod repo;

#[allow(unused_imports)]
use super::*;

pub(crate) fn is_group_command(cmd: &CoreCommand) -> bool {
    group_command_action(cmd).is_some()
}

pub(crate) fn group_command_action(cmd: &CoreCommand) -> Option<String> {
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
                    CoreCommand::RenameKeyMouseScript { old_name, new_name } => {
                        Some(format!("rename_km:{old_name}->{new_name}"))
                    }
                    CoreCommand::DeleteKeyMouseScript { name } => {
                        Some(format!("delete_km:{name}"))
                    }
                    CoreCommand::StartKeyMouseRecording => Some("start_km_rec".to_string()),
                    CoreCommand::StopKeyMouseRecording { .. } => Some("stop_km_rec".to_string()),
                    CoreCommand::StartOneDragon(_) => Some("start_one_dragon".to_string()),
                    CoreCommand::StartScriptGroup { name, from_index } => {
                        Some(format!("start:{name}:{}", from_index.unwrap_or(-1)))
                    }
                    CoreCommand::StopScriptGroup => Some("stop".to_string()),
                    CoreCommand::CreateScriptGroup { name } => Some(format!("create:{name}")),
                    CoreCommand::CreateScriptGroupWithTemplate { name, template } => {
                        Some(format!("create_tpl:{name}:{template}"))
                    }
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
                    CoreCommand::SetAllScriptGroupProjectsEnabled { group, enabled } => {
                        Some(format!("toggle_all:{group}:{enabled}"))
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
                    CoreCommand::UpdateScriptGroupTaskOverrides { group, .. } => {
                        Some(format!("update_task_overrides:{group}"))
                    }
                    CoreCommand::RemoveScriptGroupProject { group, index } => {
                        Some(format!("remove:{group}/{index}"))
                    }
                    CoreCommand::SetScriptRepoConfig(_) => Some("set_repo_cfg".to_string()),
                    CoreCommand::SetRepoDeleteLocalOnUnsub(_) => {
                        Some("set_repo_delete_local".to_string())
                    }
                    CoreCommand::UpdateScriptRepo => Some("update_repo".to_string()),
                    CoreCommand::CancelUpdateCenterRepo => Some("cancel_update_repo".to_string()),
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


pub(super) struct GroupCommandCtx<'a> {
    pub(super) snapshot: &'a mut UiSnapshot,
    pub(super) raw_hub: &'a Option<RawInputHub>,
    pub(super) capturer: &'a CaptureService,
    pub(super) pool: &'a Arc<FrameBufferPool>,
    pub(super) frame_seq: &'a mut u64,
    pub(super) dbg_seq: &'a mut u64,
    pub(super) pace: &'a mut CapturePaceState,
    pub(super) cv_ocr: &'a Arc<CvOcrServices>,
    pub(super) trigger_runtime: &'a mut TriggerRuntime,
    pub(super) active_pathing: &'a mut Option<ActiveTask>,
    pub(super) active_script: &'a mut Option<ActiveScript>,
    pub(super) next_task_id: &'a mut u64,
    pub(super) group_task_id: &'a mut Option<u64>,
    pub(super) pathing_tx: &'a mpsc::UnboundedSender<PathingEvent>,
    pub(super) script_tx: &'a mpsc::UnboundedSender<ScriptFinished>,
    pub(super) dialog_tx: &'a mpsc::UnboundedSender<CoreCommand>,
    pub(super) core: &'a CoreEndpoint,
    pub(super) user_dir: &'a PathBuf,
    pub(super) repos_dir: &'a PathBuf,
    pub(super) repo_tx: &'a mpsc::UnboundedSender<RepoAsyncResult>,
    pub(super) repo_progress_tx: &'a mpsc::UnboundedSender<String>,
    pub(super) repo_cancel: &'a Arc<std::sync::atomic::AtomicBool>,
    pub(super) group_runner: &'a mut GroupRunner,
    pub(super) km_recorder: &'a mut crate::quick_tasks::KeyMouseRecorder,
    pub(super) persisted_config_path: &'a PathBuf,
    pub(super) previous_config: &'a bgi_control::CoreConfig,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_group_command(
    cmd: &CoreCommand,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &CaptureService,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<CvOcrServices>,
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
    repo_progress_tx: &mpsc::UnboundedSender<String>,
    repo_cancel: &Arc<std::sync::atomic::AtomicBool>,
    group_runner: &mut GroupRunner,
    km_recorder: &mut crate::quick_tasks::KeyMouseRecorder,
    persisted_config_path: &PathBuf,
    previous_config: &bgi_control::CoreConfig,
) -> Result<(), String> {
    let ctx = GroupCommandCtx {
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
    };
    match cmd {
        CoreCommand::RefreshScriptGroups
        | CoreCommand::RefreshJsScripts
        | CoreCommand::OpenJsScriptDir
        | CoreCommand::BrowseImportJsScriptDir
        | CoreCommand::ImportJsScriptDirs { .. }
        | CoreCommand::SaveJsStandaloneSettings { .. }
        | CoreCommand::BrowsePathingDir
        | CoreCommand::OpenPathingDir
        | CoreCommand::BrowseImportPathingFiles
        | CoreCommand::ImportPathingFiles { .. } => {
            import_dir::handle_import_dir(cmd, ctx).await
        }
        CoreCommand::StartJsScript { .. }
        | CoreCommand::StartKeyMouseScript { .. }
        | CoreCommand::RenameKeyMouseScript { .. }
        | CoreCommand::DeleteKeyMouseScript { .. }
        | CoreCommand::StartKeyMouseRecording
        | CoreCommand::StopKeyMouseRecording { .. }
        | CoreCommand::StartOneDragon(_)
        | CoreCommand::StopActiveScript
        | CoreCommand::EmergencyStop
        | CoreCommand::StopScriptGroup
        | CoreCommand::StartScriptGroup { .. } => {
            execution::handle_execution(cmd, ctx).await
        }
        CoreCommand::CreateScriptGroup { .. }
        | CoreCommand::CreateScriptGroupWithTemplate { .. }
        | CoreCommand::DeleteScriptGroup { .. }
        | CoreCommand::RenameScriptGroup { .. }
        | CoreCommand::DuplicateScriptGroup { .. }
        | CoreCommand::AddScriptGroupProject { .. }
        | CoreCommand::BatchAddScriptGroupProjects { .. }
        | CoreCommand::ToggleScriptGroupProject { .. }
        | CoreCommand::SetAllScriptGroupProjectsEnabled { .. }
        | CoreCommand::MoveScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupOptions { .. }
        | CoreCommand::UpdateScriptGroupTaskOverrides { .. }
        | CoreCommand::RemoveScriptGroupProject { .. } => crud::handle_crud(cmd, ctx),
        CoreCommand::OpenReposDir
        | CoreCommand::SetScriptRepoConfig(_)
        | CoreCommand::UpdateScriptRepo
        | CoreCommand::CancelUpdateCenterRepo
        | CoreCommand::BrowseImportRepoZip
        | CoreCommand::ImportRepoZip { .. }
        | CoreCommand::ResetScriptRepo
        | CoreCommand::SubscribeRepoPaths { .. }
        | CoreCommand::UnsubscribeRepoPaths { .. }
        | CoreCommand::UpdateAllSubscribedScripts
        | CoreCommand::ImportSubscriptionUri { .. } => repo::handle_repo(cmd, ctx).await,
        other => Err(format!("分组命令未在子路由器中处理: {:?}", other)),
    }
}
