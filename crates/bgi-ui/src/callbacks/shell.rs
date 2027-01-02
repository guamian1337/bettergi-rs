use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, GenshinStartConfig};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::state_sync::{sync_logs_to_window, sync_script_groups_to_window};
use crate::{
    AppWindow, CommandPaletteItem, HomeStore, LogsStore, ModalStore, NavTab, PathingStore,
    PendingConfirmAction, ShellStore, Theme, ToastAction, UiState,
};
use super::{
    build_auto_domain_config, build_auto_fight_config, build_one_dragon_config,
    open_confirm_dialog,
};


pub(super) fn wire_shell_and_home(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
    on_quit: Rc<dyn Fn()>,
) {
    // Window & capture
    {
        let st = state.clone();
        window.global::<ShellStore>().on_refresh_windows(move || {
            let mut st = super::try_borrow_state!(st, "shell.refresh_windows");
            st
                .send_cmd("刷新窗口列表", CoreCommand::RefreshWindows);
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_select_window(move |idx| {
            let Ok(idx) = usize::try_from(idx) else {
                return;
            };
            let mut st = super::try_borrow_state!(st, "shell.select_window");
            let hwnd = st.window_hwnds.get(idx).copied().flatten();
            st.send_cmd("选择目标窗口", CoreCommand::SelectWindow { hwnd });
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_toggle_capturer(move || {
            let mut st = super::try_borrow_state!(st, "shell.toggle_capturer");
            dispatch_toggle_capturer(&mut st);
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_emergency_stop(move || {
            let mut st = super::try_borrow_state!(st, "shell.emergency_stop");
            st
                .send_cmd("急停", CoreCommand::EmergencyStop);
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_toggle_pip(move || {
            let mut st = super::try_borrow_state!(st, "shell.toggle_pip");
            let next = !st.last_snapshot.pip_active;
            st.send_cmd("切换悬浮小窗", CoreCommand::SetPictureInPictureEnabled(next));
        });
    }

    // Shell chrome
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        let on_quit_cb = on_quit.clone();
        window.global::<ShellStore>().on_quit_app(move || {
            let busy = {
                let guard = match st.try_borrow() {
                    Ok(guard) => guard,
                    Err(_) => {
                        super::warn_reentrant_borrow("shell.quit_app.check_busy");
                        return;
                    }
                };
                let snap = &guard.last_snapshot;
                snap.task_state.is_task_active()
                    || snap.script_group_progress.is_some()
                    || snap.active_script_name.is_some()
            };
            if busy {
                if let Some(w) = w_weak.upgrade() {
                    let mut st = super::try_borrow_state!(st, "shell.quit_app");
                    open_confirm_dialog(
                        &w,
                        &mut st,
                        PendingConfirmAction::QuitApp,
                        "确认退出应用",
                        "当前有任务正在运行，退出将立即中断该任务。确定仍要退出吗？",
                        "强制退出",
                        true,
                    );
                }
            } else {
                on_quit_cb();
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ShellStore>().on_toggle_theme(move |dark| {
            let mut st = super::try_borrow_state!(st, "shell.toggle_theme");
            if let Some(w) = w_weak.upgrade() {
                w.global::<Theme>().set_dark(dark);
                w.set_dark_theme(dark);
            }
            st.send_cmd_silent("切换深浅主题", CoreCommand::SetDarkTheme { dark });
            let hook = match st.on_theme_changed.try_borrow() {
                Ok(h) => h.clone(),
                Err(_) => {
                    super::warn_reentrant_borrow("shell.toggle_theme.hook");
                    None
                }
            };
            drop(st);
            if let Some(hook) = hook {
                hook(dark);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ShellStore>().on_dismiss_toast(move || {
            { let mut st = super::try_borrow_state!(st, "shell.dismiss_toast"); st.dismiss_toast(); }
            if let Some(w) = w_weak.upgrade() {
                let shell = w.global::<ShellStore>();
                shell.set_toast_text(SharedString::new());
                shell.set_toast_is_error(false);
                shell.set_toast_action_label(SharedString::new());
                shell.set_toast_secondary_label(SharedString::new());
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ShellStore>().on_trigger_toast_action(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "shell.trigger_toast_action");
                let Some(action) = st.status_toast.as_ref().and_then(|t| t.action.clone()) else {
                    return;
                };
                match action {
                    ToastAction::RepoAddedToGroup { group } => {
                        st.selected_group_name = group.clone();
                        w.global::<PathingStore>()
                            .set_path_target_group(SharedString::from(group.as_str()));
                        let snap = st.last_snapshot.clone();
                        sync_script_groups_to_window(&w, &mut st, &snap);
                        w.set_active_tab(NavTab::ScriptGroup.index());
                    }
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window
            .global::<ShellStore>()
            .on_trigger_toast_secondary_action(move || {
                if let Some(w) = w_weak.upgrade() {
                    let mut st =
                        super::try_borrow_state!(st, "shell.trigger_toast_secondary_action");
                    let Some(action) = st.status_toast.as_ref().and_then(|t| t.action.clone())
                    else {
                        return;
                    };
                    match action {
                        ToastAction::RepoAddedToGroup { group } => {
                            st.selected_group_name = group.clone();
                            w.global::<PathingStore>()
                                .set_path_target_group(SharedString::from(group.as_str()));
                            let snap = st.last_snapshot.clone();
                            sync_script_groups_to_window(&w, &mut st, &snap);
                            st.send_cmd(
                                format!("运行自由清单「{group}」"),
                                CoreCommand::StartScriptGroup {
                                    name: group,
                                    from_index: None,
                                },
                            );
                        }
                    }
                }
            });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ShellStore>().on_open_error_logs(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "shell.open_error_logs");
                w.set_active_tab(NavTab::Logs.index());
                let logs = w.global::<LogsStore>();
                logs.set_log_min_level_idx(3);
                logs.set_log_filter_text(SharedString::new());
                st.log_filter_due_at = None;
                sync_logs_to_window(&w, &mut st, true);
            }
        });
    }

    // Confirm dialog
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        let on_quit_cb = on_quit.clone();
        window.global::<ModalStore>().on_confirm_dialog_accept(move || {
            let action = {
                let mut st = super::try_borrow_state!(st, "shell.confirm_dialog_accept");
                st.pending_confirm.take()
            };
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>().set_confirm_dialog_open(false);
            }
            let Some(action) = action else {
                return;
            };
            handle_confirm_dialog_accept(&st, &w_weak, &on_quit_cb, action);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_confirm_dialog_cancel(move || {
            { let mut st = super::try_borrow_state!(st, "shell.confirm_dialog_cancel"); st.pending_confirm = None; }
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>().set_confirm_dialog_open(false);
            }
        });
    }

    // Command palette
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_command_palette_filter_changed(move |query| {
            if let Some(w) = w_weak.upgrade() {
                let st = match st.try_borrow() { Ok(guard) => guard, Err(_) => { super::warn_reentrant_borrow("shell.command_palette_filter_changed"); return; } };
                let items = build_command_palette_items(&st, &query);
                w.global::<ModalStore>().set_command_palette_items(ModelRc::from(Rc::new(VecModel::from(items))));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<ModalStore>().on_command_palette_execute(move |id| {
            if let Some(w) = w_weak.upgrade() {
                w.global::<ModalStore>().set_command_palette_open(false);
                let mut st = super::try_borrow_state!(st, "shell.command_palette_execute");
                let theme_hook = execute_command_palette(&w, &mut st, &id);
                drop(st);
                if let Some((hook, dark)) = theme_hook {
                    hook(dark);
                }
            }
        });
    }

    // Home actions
    {
        let st = state.clone();
        window.global::<ShellStore>().on_capture_single_frame(move || {
            let mut st = super::try_borrow_state!(st, "shell.capture_single_frame");
            st
                .send_cmd("截取单帧画面", CoreCommand::CaptureSingleFrame);
        });
    }
    {
        let st = state.clone();
        window.global::<HomeStore>().on_launch_genshin(move || {
            let mut st = super::try_borrow_state!(st, "shell.launch_genshin");
            st
                .send_cmd("启动原神", CoreCommand::LaunchGenshinGame);
        });
    }
    {
        let st = state.clone();
        window.global::<HomeStore>().on_detect_genshin_path(move || {
            let mut st = super::try_borrow_state!(st, "shell.detect_genshin_path");
            st
                .send_cmd("自动查找游戏路径", CoreCommand::DetectGenshinInstallPath);
        });
    }
    {
        let st = state.clone();
        window.global::<HomeStore>().on_browse_genshin_path(move || {
            let mut st = super::try_borrow_state!(st, "shell.browse_genshin_path");
            st
                .send_cmd("选择游戏路径", CoreCommand::BrowseGenshinInstallPath);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<HomeStore>().on_save_genshin_start_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let home = w.global::<HomeStore>();
                let cfg = GenshinStartConfig {
                    linked_start_enabled: home.get_linked_start_enabled(),
                    auto_enter_game_enabled: home.get_auto_enter_game_enabled(),
                    install_path: home.get_genshin_install_path().trim().to_string(),
                    start_args: home.get_genshin_start_args().trim().to_string(),
                    auto_disable_hdr: home.get_auto_disable_hdr(),
                };
                let mut st = super::try_borrow_state!(st, "shell.save_genshin_start_config");
                st
                    .send_cmd_silent("保存启动配置", CoreCommand::SetGenshinStartConfig(cfg));
            }
        });
    }
}

fn dispatch_toggle_capturer(st: &mut UiState) {
    let next = !st.last_snapshot.capturer_active;
    if next {
        st.capturer_starting = true;
        let msg = if st.last_snapshot.config.genshin_start.linked_start_enabled {
            "正在连接原神窗口，若未启动将自动拉起…"
        } else {
            "正在连接原神窗口…"
        };
        st.set_toast(msg, false);
    } else {
        st.capturer_starting = false;
    }
    st.send_cmd(
        if next { "开启辅助" } else { "停止辅助" },
        CoreCommand::SetCapturerActive(next),
    );
}

fn handle_confirm_dialog_accept(
    st: &Rc<RefCell<UiState>>,
    _w_weak: &slint::Weak<AppWindow>,
    on_quit_cb: &Rc<dyn Fn()>,
    action: PendingConfirmAction,
) {
    match action {
        PendingConfirmAction::DeleteGroup { name } => {
            let mut st =
                super::try_borrow_state!(st, "shell.confirm_dialog_accept.delete_group");
            st.send_cmd(
                "删除自由清单",
                CoreCommand::DeleteScriptGroup { name },
            );
        }
        PendingConfirmAction::DeleteOneDragonProfile { name } => {
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.delete_one_dragon_profile"
            );
            match super::tasks::delete_one_dragon_profile_plan(&st.last_snapshot.config, &name) {
                Ok((profiles, active_name)) => {
                    st.send_cmd(
                        "删除一条龙方案",
                        CoreCommand::SetOneDragonProfiles {
                            profiles,
                            active_name,
                        },
                    );
                }
                Err(msg) => st.set_toast(msg, true),
            }
        }
        PendingConfirmAction::ResetRepo => {
            let mut st =
                super::try_borrow_state!(st, "shell.confirm_dialog_accept.reset_repo");
            st
                .send_cmd("重置仓库索引缓存", CoreCommand::ResetScriptRepo);
        }
        PendingConfirmAction::BatchAddPathsToGroup { group, items } => {
            let count = items.len();
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.batch_add_paths"
            );
            let exists = st
                .last_snapshot
                .script_groups
                .iter()
                .any(|g| g.name == group);
            if !exists {
                st.send_cmd_silent(
                    "新建自由清单",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            st.send_cmd_with_ok_toast(
                "批量加入采集路线",
                CoreCommand::BatchAddScriptGroupProjects {
                    group: group.clone(),
                    items,
                },
                format!("已将 {count} 条路线加入自由清单「{group}」"),
            );
        }
        PendingConfirmAction::ResetAllHotkeys => {
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.reset_all_hotkeys"
            );
            st
                .send_cmd("恢复默认快捷键", CoreCommand::ResetAllHotkeys);
        }
        PendingConfirmAction::ArtifactSalvageExecute { max_star } => {
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.salvage_execute"
            );
            st.send_cmd(
                "执行圣遗物分解",
                CoreCommand::StartArtifactSalvageExecute { max_star },
            );
        }
        PendingConfirmAction::QuitApp => {
            on_quit_cb();
        }
    }
}


struct PaletteEntrySpec {
    id: String,
    title: String,
    subtitle: String,
    category: &'static str,
    keywords: &'static str,
}

fn build_command_palette_items(st: &UiState, query: &str) -> Vec<CommandPaletteItem> {
    let mut entries: Vec<PaletteEntrySpec> = vec![
        PaletteEntrySpec { id: "nav:home".into(), title: "前往：开始".into(), subtitle: "窗口绑定、开启辅助与启动原神".into(), category: "导航", keywords: "首页 主页 home start 监听" },
        PaletteEntrySpec { id: "nav:triggers".into(), title: "前往：自动辅助".into(), subtitle: "自动拾取、自动剧情、自动吃药与悬浮提示".into(), category: "导航", keywords: "触发器 实时辅助 技能冷却 cd 遮罩 快速传送 triggers" },
        PaletteEntrySpec { id: "nav:tasks".into(), title: "前往：独立任务".into(), subtitle: "自动战斗、秘境、首领、地脉花、钓鱼与全局默认配置".into(), category: "导航", keywords: "单项任务 独立任务 任务中心 圣遗物 音游 伐木 采矿 tasks" },
        PaletteEntrySpec { id: "nav:repo".into(), title: "前往：下载资源 · 在线仓库".into(), subtitle: "检查索引更新与在线订阅资源".into(), category: "导航", keywords: "资源仓库 订阅仓库 分享链接 repo" },
        PaletteEntrySpec { id: "nav:script_group".into(), title: "前往：任务清单".into(), subtitle: "融合一条龙与自由清单，支持每组独立任务配置".into(), category: "导航", keywords: "任务合集 一条龙 自由清单 配置组 调度 group onedragon" },
        PaletteEntrySpec { id: "nav:scripts".into(), title: "前往：下载资源 · 自动化脚本".into(), subtitle: "本地脚本管理与参数配置".into(), category: "导航", keywords: "脚本管理 js javascript scripts" },
        PaletteEntrySpec { id: "nav:pathing".into(), title: "前往：下载资源 · 采集路线".into(), subtitle: "地图追踪路线筛选与单独运行".into(), category: "导航", keywords: "寻路 地图追踪 pathing" },
        PaletteEntrySpec { id: "nav:capture".into(), title: "前往：设置与工具 · 画面调试".into(), subtitle: "抓屏模式与实时预览".into(), category: "导航", keywords: "抓图 截图 预览 capture" },
        PaletteEntrySpec { id: "nav:input".into(), title: "前往：设置与工具 · 快捷键".into(), subtitle: "全局快捷键与急停键设置".into(), category: "导航", keywords: "热键 输入 hotkey input" },
        PaletteEntrySpec { id: "nav:logs".into(), title: "前往：设置与工具 · 运行日志".into(), subtitle: "日志筛选与诊断包导出".into(), category: "导航", keywords: "日志 报错 排查 诊断 logs" },
        PaletteEntrySpec { id: "nav:settings".into(), title: "前往：设置与工具 · 常用设置".into(), subtitle: "外观、传送、引擎与通知".into(), category: "导航", keywords: "系统设置 偏好 通知 传送 settings" },
        PaletteEntrySpec { id: "act:toggle_capturer".into(), title: "开启 / 停止辅助".into(), subtitle: "一键开关抓屏与实时自动辅助".into(), category: "操作", keywords: "开始监听 停止监听 启动辅助" },
        PaletteEntrySpec { id: "act:toggle_pip".into(), title: "切换悬浮小窗".into(), subtitle: "缩小为置顶小窗或还原主窗口".into(), category: "操作", keywords: "画中画 pip 置顶" },
        PaletteEntrySpec { id: "act:emergency_stop".into(), title: "急停".into(), subtitle: "立即停止当前运行的任务并释放按键".into(), category: "操作", keywords: "全局急停 停止 stop" },
        PaletteEntrySpec { id: "act:refresh_windows".into(), title: "刷新目标窗口".into(), subtitle: "重新扫描原神游戏窗口".into(), category: "操作", keywords: "窗口 绑定 refresh" },
        PaletteEntrySpec { id: "act:export_diag".into(), title: "导出诊断包".into(), subtitle: "打包日志与配置用于问题排查".into(), category: "操作", keywords: "排查 反馈 诊断 diag" },
        PaletteEntrySpec { id: "act:toggle_theme".into(), title: "切换深浅主题".into(), subtitle: "在深色与浅色外观间切换".into(), category: "操作", keywords: "深色 浅色 暗黑 明亮 theme dark light" },
        PaletteEntrySpec { id: "act:start_one_dragon".into(), title: "启动每日一条龙".into(), subtitle: "按当前方案执行日常一条龙流程".into(), category: "快捷任务", keywords: "日常 一条龙 onedragon" },
        PaletteEntrySpec { id: "act:start_auto_domain".into(), title: "启动自动秘境".into(), subtitle: "按当前配置刷取目标秘境".into(), category: "快捷任务", keywords: "刷本 副本 秘境 domain" },
        PaletteEntrySpec { id: "act:start_auto_fight".into(), title: "启动自动战斗".into(), subtitle: "按当前战斗策略自动战斗".into(), category: "快捷任务", keywords: "战斗 fight" },
    ];

    for g in st.last_snapshot.script_groups.iter() {
        entries.push(PaletteEntrySpec {
            id: format!("group:{}", g.name),
            title: format!("运行自由清单：{}", g.name),
            subtitle: format!("共 {} 个项目", g.projects.len()),
            category: "自由清单",
            keywords: "任务合集 配置组 运行 启动",
        });
    }

    for s in st.last_snapshot.js_scripts.iter() {
        let (display_name, _) =
            crate::state_sync::format_js_display_and_desc(s.name.as_str(), s.description.as_str());
        entries.push(PaletteEntrySpec {
            id: format!("js:{}", s.folder_name),
            title: format!("运行脚本：{display_name}"),
            subtitle: s.folder_name.clone(),
            category: "自动化脚本",
            keywords: "js 脚本 运行 启动",
        });
    }

    filter_command_palette_entries(entries, query)
        .into_iter()
        .map(|(item_id, title, subtitle, category)| CommandPaletteItem {
            id: SharedString::from(item_id),
            title: SharedString::from(title),
            subtitle: SharedString::from(subtitle),
            category: SharedString::from(category),
        })
        .collect()
}

fn filter_command_palette_entries(
    entries: Vec<PaletteEntrySpec>,
    query: &str,
) -> Vec<(String, String, String, String)> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(u8, usize, PaletteEntrySpec)> = entries
        .into_iter()
        .enumerate()
        .filter_map(|(idx, e)| {
            if q.is_empty() {
                return Some((0, idx, e));
            }
            let hay = format!("{} {} {} {}", e.title, e.subtitle, e.category, e.keywords);
            if !crate::state_sync::matches_all_tokens(&hay, &q) {
                return None;
            }
            let title_lower = e.title.to_lowercase();
            let score = if title_lower.contains(&q) {
                0
            } else if e.subtitle.to_lowercase().contains(&q) {
                1
            } else {
                2
            };
            Some((score, idx, e))
        })
        .collect();
    if !q.is_empty() {
        scored.sort_by_key(|(score, idx, _)| (*score, *idx));
    }
    scored
        .into_iter()
        .take(30)
        .map(|(_, _, e)| (e.id, e.title, e.subtitle, e.category.to_string()))
        .collect()
}

fn execute_command_palette(
    w: &AppWindow,
    st: &mut UiState,
    id: &str,
) -> Option<(Rc<dyn Fn(bool)>, bool)> {
    if let Some(tab) = id.strip_prefix("nav:") {
        let nav = match tab {
            "home" => NavTab::Home,
            "triggers" => NavTab::Triggers,
            "tasks" => NavTab::Tasks,
            "repo" => NavTab::Repo,
            "script_group" => NavTab::ScriptGroup,
            "scripts" => NavTab::Scripts,
            "pathing" => NavTab::Pathing,
            "capture" => NavTab::Capture,
            "input" => NavTab::Input,
            "logs" => NavTab::Logs,
            "settings" => NavTab::Settings,
            _ => return None,
        };
        w.set_active_tab(nav.index());
    } else if let Some(group_name) = id.strip_prefix("group:") {
        st.send_cmd(
            "运行自由清单",
            CoreCommand::StartScriptGroup {
                name: group_name.to_string(),
                from_index: None,
            },
        );
    } else if let Some(folder) = id.strip_prefix("js:") {
        st.send_cmd(
            "运行脚本",
            CoreCommand::StartJsScript {
                folder_name: folder.to_string(),
            },
        );
    } else {
        match id {
            "act:toggle_capturer" => dispatch_toggle_capturer(st),
            "act:toggle_pip" => {
                let next = !st.last_snapshot.pip_active;
                st.send_cmd("切换悬浮小窗", CoreCommand::SetPictureInPictureEnabled(next));
            }
            "act:emergency_stop" => st.send_cmd("急停", CoreCommand::EmergencyStop),
            "act:refresh_windows" => st.send_cmd("刷新窗口列表", CoreCommand::RefreshWindows),
            "act:export_diag" => st.send_cmd("导出诊断包", CoreCommand::ExportDiagnosticBundle),
            "act:toggle_theme" => {
                let dark = !w.global::<Theme>().get_dark();
                w.global::<Theme>().set_dark(dark);
                w.set_dark_theme(dark);
                st.send_cmd_silent("切换深浅主题", CoreCommand::SetDarkTheme { dark });
                return match st.on_theme_changed.try_borrow() {
                    Ok(h) => h.clone().map(|hook| (hook, dark)),
                    Err(_) => {
                        super::warn_reentrant_borrow("shell.command_palette_execute.theme_hook");
                        None
                    }
                };
            }
            "act:start_one_dragon" => {
                if let Some(daily) = st
                    .last_snapshot
                    .script_groups
                    .iter()
                    .find(|g| g.name == "默认日常")
                    .or_else(|| st.last_snapshot.script_groups.first())
                {
                    let name = daily.name.clone();
                    st.send_cmd(
                        format!("运行任务清单「{name}」"),
                        CoreCommand::StartScriptGroup {
                            name,
                            from_index: None,
                        },
                    );
                } else {
                    let cfg = build_one_dragon_config(w, st);
                    st.send_cmd("启动每日一条龙", CoreCommand::StartOneDragon(cfg));
                }
            }
            "act:start_auto_domain" => {
                let cfg = build_auto_domain_config(w, st);
                if cfg.domain_name.trim().is_empty() {
                    w.set_active_tab(NavTab::Tasks.index());
                    w.set_tasks_sub_tab(0);
                    st.set_toast("请先在「独立任务 → 战斗与秘境」选择目标秘境", true);
                } else {
                    st.send_cmd("启动自动秘境", CoreCommand::StartAutoDomain(cfg));
                }
            }
            "act:start_auto_fight" => {
                let cfg = build_auto_fight_config(w, st);
                st.send_cmd(
                    "启动自动战斗",
                    CoreCommand::StartAutoFight {
                        strategy: cfg.strategy_name,
                        timeout_secs: cfg.timeout_secs,
                    },
                );
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{filter_command_palette_entries, PaletteEntrySpec};

    fn mk_entry(id: &str, title: &str, subtitle: &str, category: &'static str, keywords: &'static str) -> PaletteEntrySpec {
        PaletteEntrySpec {
            id: id.to_string(),
            title: title.to_string(),
            subtitle: subtitle.to_string(),
            category,
            keywords,
        }
    }

    #[test]
    fn command_palette_filter_respects_empty_query_and_limit() {
        let entries: Vec<PaletteEntrySpec> = (0..40)
            .map(|i| mk_entry(&format!("nav:{i}"), &format!("条目 {i}"), &format!("sub {i}"), "导航", ""))
            .collect();
        let filtered = filter_command_palette_entries(entries, "   ");
        assert_eq!(filtered.len(), 30);
        assert_eq!(filtered[0].0, "nav:0");
    }

    #[test]
    fn command_palette_filter_matches_multi_token_aliases_and_ranks_title_first() {
        let entries = vec![
            mk_entry("nav:logs", "前往：运行日志", "日志筛选与诊断包导出", "导航", "诊断"),
            mk_entry("nav:settings", "前往：常用设置", "System Config", "导航", "系统设置"),
            mk_entry("act:toggle_theme", "切换深浅主题", "Dark Light Theme", "操作", "暗黑 明亮"),
            mk_entry("nav:script_group", "前往：自由清单", "批量编排任务", "导航", "任务合集 配置组"),
        ];
        let hit_cn = filter_command_palette_entries(
            vec![
                mk_entry("nav:logs", "前往：运行日志", "日志筛选与诊断包导出", "导航", "诊断"),
                mk_entry("nav:settings", "前往：常用设置", "System Config", "导航", "系统设置"),
                mk_entry("act:toggle_theme", "切换深浅主题", "Dark Light Theme", "操作", "暗黑 明亮"),
                mk_entry("nav:script_group", "前往：自由清单", "批量编排任务", "导航", "任务合集 配置组"),
            ],
            "日志 诊断包",
        );
        assert_eq!(hit_cn.len(), 1);
        assert_eq!(hit_cn[0].0, "nav:logs");

        let hit_alias = filter_command_palette_entries(
            vec![
                mk_entry("nav:logs", "前往：运行日志", "日志筛选与诊断包导出", "导航", "诊断"),
                mk_entry("nav:script_group", "前往：自由清单", "批量编排任务", "导航", "任务合集 配置组"),
            ],
            "任务合集",
        );
        assert_eq!(hit_alias.len(), 1);
        assert_eq!(hit_alias[0].0, "nav:script_group");

        let hit_en = filter_command_palette_entries(entries, "dark theme");
        assert_eq!(hit_en.len(), 1);
        assert_eq!(hit_en[0].0, "act:toggle_theme");

        // Title match ranks above keyword match
        let ranked = filter_command_palette_entries(
            vec![
                mk_entry("nav:capture", "前往：画面调试", "实时预览", "导航", "截图 抓屏"),
                mk_entry("act:shot", "截取抓屏", "保存单帧", "操作", ""),
            ],
            "抓屏",
        );
        assert_eq!(ranked[0].0, "act:shot");
        assert_eq!(ranked[1].0, "nav:capture");
    }

    #[test]
    fn command_palette_filter_preserves_explicit_group_and_js_ids() {
        let entries = vec![
            mk_entry("group:每日一条龙", "运行自由清单：每日一条龙", "共 5 个项目", "自由清单", ""),
            mk_entry("js:auto_gather_js", "运行脚本：自动采集", "auto_gather_js", "自动化脚本", ""),
            mk_entry("act:emergency_stop", "急停", "立即停止当前任务", "操作", ""),
        ];
        let filtered = filter_command_palette_entries(entries, "");
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0].0, "group:每日一条龙");
        assert_eq!(filtered[1].0, "js:auto_gather_js");
        assert_eq!(filtered[2].0, "act:emergency_stop");
    }
}


