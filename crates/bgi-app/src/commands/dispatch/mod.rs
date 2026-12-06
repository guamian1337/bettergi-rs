mod capture;
mod config;
mod probe_cmds;
mod tasks;

#[allow(unused_imports)]
use super::*;

pub(super) struct DispatchCtx<'a> {
    pub snapshot: &'a mut UiSnapshot,
    pub raw_hub: &'a Option<RawInputHub>,
    pub capturer: &'a Arc<Mutex<ActiveCapturer>>,
    pub pool: &'a Arc<FrameBufferPool>,
    pub frame_seq: &'a mut u64,
    pub dbg_seq: &'a mut u64,
    pub pace: &'a mut CapturePaceState,
    pub cv_ocr: &'a Arc<Mutex<CvOcrServices>>,
    pub trigger_runtime: &'a mut crate::trigger_runtime::TriggerRuntime,
    pub active_pathing: &'a mut Option<ActiveTask>,
    pub next_task_id: &'a mut u64,
    pub pathing_tx: &'a mpsc::UnboundedSender<PathingEvent>,
    pub core: &'a CoreEndpoint,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_command(
    cmd: CoreCommand,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
) -> Result<(), String> {
    let mut ctx = DispatchCtx {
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
    };

    let Some(cmd) = capture::try_handle(cmd, &mut ctx).await? else {
        return Ok(());
    };
    let Some(cmd) = config::try_handle(cmd, &mut ctx).await? else {
        return Ok(());
    };
    let Some(cmd) = probe_cmds::try_handle(cmd, &mut ctx).await? else {
        return Ok(());
    };
    let Some(cmd) = tasks::try_handle(cmd, &mut ctx).await? else {
        return Ok(());
    };

    match cmd {
        // 配置组 / JS / KeyMouse 命令由 core 主循环在调用本函数前拦截处理。
        CoreCommand::RefreshScriptGroups
        | CoreCommand::StartScriptGroup { .. }
        | CoreCommand::StopScriptGroup
        | CoreCommand::CreateScriptGroup { .. }
        | CoreCommand::DeleteScriptGroup { .. }
        | CoreCommand::RenameScriptGroup { .. }
        | CoreCommand::DuplicateScriptGroup { .. }
        | CoreCommand::AddScriptGroupProject { .. }
        | CoreCommand::BatchAddScriptGroupProjects { .. }
        | CoreCommand::ToggleScriptGroupProject { .. }
        | CoreCommand::MoveScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupOptions { .. }
        | CoreCommand::RemoveScriptGroupProject { .. }
        | CoreCommand::BrowsePathingDir
        | CoreCommand::OpenPathingDir
        | CoreCommand::BrowseImportPathingFiles
        | CoreCommand::ImportPathingFiles { .. }
        | CoreCommand::RefreshJsScripts
        | CoreCommand::OpenJsScriptDir
        | CoreCommand::BrowseImportJsScriptDir
        | CoreCommand::ImportJsScriptDirs { .. }
        | CoreCommand::SaveJsStandaloneSettings { .. }
        | CoreCommand::StartJsScript { .. }
        | CoreCommand::StopActiveScript
        | CoreCommand::StartKeyMouseScript { .. }
        | CoreCommand::StartKeyMouseRecording
        | CoreCommand::StopKeyMouseRecording { .. }
        | CoreCommand::StartOneDragon(_)
        | CoreCommand::SetScriptRepoConfig(_)
        | CoreCommand::UpdateScriptRepo
        | CoreCommand::BrowseImportRepoZip
        | CoreCommand::ImportRepoZip { .. }
        | CoreCommand::ResetScriptRepo
        | CoreCommand::SubscribeRepoPaths { .. }
        | CoreCommand::UnsubscribeRepoPaths { .. }
        | CoreCommand::UpdateAllSubscribedScripts
        | CoreCommand::ImportSubscriptionUri { .. }
        | CoreCommand::OpenReposDir => Ok(()),
        other => Err(format!("未处理的 CoreCommand: {:?}", other)),
    }
}
