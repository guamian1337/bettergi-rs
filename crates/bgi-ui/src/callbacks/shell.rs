use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, GenshinStartConfig};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::state_sync::{sync_logs_to_window, sync_repo_entries_to_window};
use crate::{AppWindow, CommandPaletteItem, HomeStore, LogsStore, ModalStore, NavTab, ShellStore, PendingConfirmAction, Theme, UiState};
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
            let next = !st.last_snapshot.capturer_active;
            if next {
                st.capturer_starting = true;
                st.set_toast("正在连接原神窗口（若未启动将自动拉起）...", false);
            } else {
                st.capturer_starting = false;
            }
            st.send_cmd(
                if next { "开始监听" } else { "停止监听" },
                CoreCommand::SetCapturerActive(next),
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_emergency_stop(move || {
            let mut st = super::try_borrow_state!(st, "shell.emergency_stop");
            st
                .send_cmd("全局急停", CoreCommand::EmergencyStop);
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_toggle_pip(move || {
            let mut st = super::try_borrow_state!(st, "shell.toggle_pip");
            let next = !st.last_snapshot.pip_active;
            st.send_cmd("切换画中画", CoreCommand::SetPictureInPictureEnabled(next));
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
                        "当前有任务正在运行中，退出将会中断任务。确定仍要退出吗？",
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
                w.global::<ShellStore>().set_toast_text(SharedString::new());
                w.global::<ShellStore>().set_toast_is_error(false);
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
                .send_cmd("单帧抓图", CoreCommand::CaptureSingleFrame);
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
                .send_cmd("探测原神路径", CoreCommand::DetectGenshinInstallPath);
        });
    }
    {
        let st = state.clone();
        window.global::<HomeStore>().on_browse_genshin_path(move || {
            let mut st = super::try_borrow_state!(st, "shell.browse_genshin_path");
            st
                .send_cmd("浏览原神路径", CoreCommand::BrowseGenshinInstallPath);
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
                    install_path: home.get_genshin_install_path().to_string(),
                    start_args: home.get_genshin_start_args().to_string(),
                    auto_disable_hdr: home.get_auto_disable_hdr(),
                };
                let mut st = super::try_borrow_state!(st, "shell.save_genshin_start_config");
                st
                    .send_cmd_silent("保存启动配置", CoreCommand::SetGenshinStartConfig(cfg));
            }
        });
    }
}

fn handle_confirm_dialog_accept(
    st: &Rc<RefCell<UiState>>,
    w_weak: &slint::Weak<AppWindow>,
    on_quit_cb: &Rc<dyn Fn()>,
    action: PendingConfirmAction,
) {
    match action {
        PendingConfirmAction::DeleteGroup { name } => {
            let mut st =
                super::try_borrow_state!(st, "shell.confirm_dialog_accept.delete_group");
            st.send_cmd(
                "删除任务合集",
                CoreCommand::DeleteScriptGroup { name },
            );
        }
        PendingConfirmAction::ResetRepo => {
            let mut st =
                super::try_borrow_state!(st, "shell.confirm_dialog_accept.reset_repo");
            st
                .send_cmd("重置脚本仓库", CoreCommand::ResetScriptRepo);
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
                    "新建任务合集",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            st.send_cmd_silent(
                "批量加入采集路线",
                CoreCommand::BatchAddScriptGroupProjects {
                    group: group.clone(),
                    items,
                },
            );
            st.set_toast(format!("已将 {count} 条路线批量加入合集「{group}」"), false);
        }
        PendingConfirmAction::UnsubscribeDeleteLocal { rel_path } => {
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.unsubscribe_delete_local"
            );
            if st.pending_repo_paths.insert(rel_path.clone()) {
                st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
                st.send_cmd(
                    "取消订阅",
                    CoreCommand::UnsubscribeRepoPaths {
                        paths: vec![rel_path],
                        delete_local: true,
                    },
                );
                if let Some(w) = w_weak.upgrade() {
                    let snap = st.last_snapshot.clone();
                    sync_repo_entries_to_window(&w, &mut st, &snap, false);
                }
            }
        }
        PendingConfirmAction::DeleteKeyMouseScript { name } => {
            let mut st =
                super::try_borrow_state!(st, "shell.confirm_dialog_accept.delete_km");
            st.send_cmd("删除键鼠宏", CoreCommand::DeleteKeyMouseScript { name });
        }
        PendingConfirmAction::ResetAllHotkeys => {
            let mut st = super::try_borrow_state!(
                st,
                "shell.confirm_dialog_accept.reset_all_hotkeys"
            );
            st
                .send_cmd("全部恢复默认热键", CoreCommand::ResetAllHotkeys);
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


fn build_command_palette_items(st: &UiState, query: &str) -> Vec<CommandPaletteItem> {
    let mut entries: Vec<(&str, String, String, &str)> = vec![
        ("nav:home", "前往：主页".into(), "窗口绑定、开始监听与原神启动".into(), "导航"),
        ("nav:triggers", "前往：实时辅助".into(), "自动拾取/实时触发器/自动剧情/技能 CD/悬浮遮罩".into(), "导航"),
        ("nav:tasks", "前往：任务中心".into(), "刷本日常/独立任务/战斗/秘境/首领/一条龙/音游/宏".into(), "导航"),
        ("nav:repo", "前往：资源仓库".into(), "脚本仓库/拉取索引与在线订阅".into(), "导航"),
        ("nav:script_group", "前往：任务合集".into(), "配置组/批量调度与任务编排".into(), "导航"),
        ("nav:scripts", "前往：脚本管理".into(), "JS 脚本列表与键鼠录制宏".into(), "导航"),
        ("nav:pathing", "前往：采集路线".into(), "地图追踪/路线筛选与寻路".into(), "导航"),
        ("nav:capture", "前往：画面调试".into(), "抓图模式/实时预览/CV 探测".into(), "导航"),
        ("nav:input", "前往：快捷键".into(), "热键与输入/全局热键与急停键".into(), "导航"),
        ("nav:logs", "前往：运行日志".into(), "日志筛选与诊断包导出".into(), "导航"),
        ("nav:settings", "前往：设置".into(), "系统设置/性能超时/消息通知".into(), "导航"),
        ("act:toggle_capturer", "开始 / 停止监听".into(), "一键开关截图与自动拾取/剧情".into(), "操作"),
        ("act:toggle_pip", "切换画中画模式".into(), "缩小为置顶小窗或还原主窗口".into(), "操作"),
        ("act:emergency_stop", "全局急停".into(), "立即停止当前运行的任务".into(), "操作"),
        ("act:refresh_windows", "刷新目标窗口".into(), "重新扫描原神游戏窗口".into(), "操作"),
        ("act:export_diag", "导出诊断包".into(), "打包日志与配置用于问题排查".into(), "操作"),
        ("act:toggle_theme", "切换深浅主题".into(), "在深色与浅色主题间切换".into(), "操作"),
        ("act:start_one_dragon", "启动一条龙".into(), "执行日常一条龙流程".into(), "快捷任务"),
        ("act:start_auto_domain", "启动自动秘境".into(), "按当前配置刷取目标秘境".into(), "快捷任务"),
        ("act:start_auto_fight", "启动自动战斗".into(), "按当前战斗策略自动战斗".into(), "快捷任务"),
    ];

    for g in &st.last_snapshot.script_groups {
        entries.push((
            "group_start",
            format!("启动任务合集：{}", g.name),
            format!("共 {} 个项目", g.projects.len()),
            "任务合集",
        ));
    }

    for s in &st.last_snapshot.js_scripts {
        let (display_name, _) =
            crate::state_sync::format_js_display_and_desc(s.name.as_str(), s.description.as_str());
        entries.push((
            "js_start",
            format!("运行脚本：{}", display_name),
            s.folder_name.clone(),
            "自动化脚本",
        ));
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
    entries: Vec<(&str, String, String, &str)>,
    query: &str,
) -> Vec<(String, String, String, String)> {
    let q = query.trim().to_lowercase();
    entries
        .into_iter()
        .filter(|(_, title, subtitle, category)| {
            if q.is_empty() {
                return true;
            }
            crate::state_sync::matches_all_tokens(
                &format!("{title} {subtitle} {category}"),
                &q,
            )
        })
        .take(30)
        .map(|(id, title, subtitle, category)| {
            let item_id = if id == "group_start" {
                let name = title.strip_prefix("启动任务合集：").unwrap_or(&title);
                format!("group:{name}")
            } else if id == "js_start" {
                format!("js:{subtitle}")
            } else {
                id.to_string()
            };
            (item_id, title, subtitle, category.to_string())
        })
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
            "启动任务合集",
            CoreCommand::StartScriptGroup {
                name: group_name.to_string(),
                from_index: None,
            },
        );
    } else if let Some(folder) = id.strip_prefix("js:") {
        st.send_cmd(
            "运行 JS 脚本",
            CoreCommand::StartJsScript {
                folder_name: folder.to_string(),
            },
        );
    } else {
        match id {
            "act:toggle_capturer" => {
                let next = !st.last_snapshot.capturer_active;
                if next {
                    st.capturer_starting = true;
                    st.set_toast("正在连接原神窗口（若未启动将自动拉起）...", false);
                } else {
                    st.capturer_starting = false;
                }
                st.send_cmd(
                    if next { "开始监听" } else { "停止监听" },
                    CoreCommand::SetCapturerActive(next),
                );
            }
            "act:toggle_pip" => {
                let next = !st.last_snapshot.pip_active;
                st.send_cmd("切换画中画", CoreCommand::SetPictureInPictureEnabled(next));
            }
            "act:emergency_stop" => st.send_cmd("全局急停", CoreCommand::EmergencyStop),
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
                let cfg = build_one_dragon_config(w, st);
                st.send_cmd("启动一条龙", CoreCommand::StartOneDragon(cfg));
            }
            "act:start_auto_domain" => {
                let cfg = build_auto_domain_config(w, st);
                if cfg.domain_name.trim().is_empty() {
                    w.set_active_tab(NavTab::Tasks.index());
                    w.set_tasks_sub_tab(0);
                    st.set_toast("请先在「任务中心 → 战斗与秘境」选择目标秘境", true);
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
    use super::filter_command_palette_entries;

    #[test]
    fn command_palette_filter_respects_empty_query_and_limit() {
        let entries: Vec<(&str, String, String, &str)> = (0..40)
            .map(|i| ("nav:item", format!("条目 {i}"), format!("sub {i}"), "导航"))
            .collect();
        let filtered = filter_command_palette_entries(entries, "   ");
        assert_eq!(filtered.len(), 30);
        assert_eq!(filtered[0].0, "nav:item");
    }

    #[test]
    fn command_palette_filter_matches_multi_token_case_insensitively() {
        let entries = vec![
            ("nav:logs", "前往：运行日志".into(), "日志筛选与诊断包导出".into(), "导航"),
            ("nav:settings", "前往：设置".into(), "System Config".into(), "导航"),
            ("act:toggle_theme", "切换深浅主题".into(), "Dark Light Theme".into(), "操作"),
        ];
        let hit_cn = filter_command_palette_entries(entries.clone(), "日志 诊断包");
        assert_eq!(hit_cn.len(), 1);
        assert_eq!(hit_cn[0].0, "nav:logs");

        let hit_en = filter_command_palette_entries(entries, "dark theme");
        assert_eq!(hit_en.len(), 1);
        assert_eq!(hit_en[0].0, "act:toggle_theme");
    }

    #[test]
    fn command_palette_filter_rewrites_group_and_js_item_ids() {
        let entries = vec![
            ("group_start", "启动任务合集：每日一条龙".into(), "共 5 个项目".into(), "任务合集"),
            ("js_start", "运行脚本：自动采集".into(), "auto_gather_js".into(), "自动化脚本"),
            ("act:emergency_stop", "全局急停".into(), "立即停止当前任务".into(), "操作"),
        ];
        let filtered = filter_command_palette_entries(entries, "");
        assert_eq!(filtered.len(), 3);
        assert_eq!(filtered[0].0, "group:每日一条龙");
        assert_eq!(filtered[1].0, "js:auto_gather_js");
        assert_eq!(filtered[2].0, "act:emergency_stop");
    }
}


