use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, ScriptRepoConfig};
use slint::{ComponentHandle, SharedString};

use crate::state_sync::sync_repo_entries_to_window;
use crate::{AppWindow, PathingStore, PendingConfirmAction, RepoStore, UiState};
use super::open_confirm_dialog;


pub(super) fn wire_repo(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Repo ---
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_save_repo_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "repo.save_repo_config");
                let mut cfg: ScriptRepoConfig = st.last_snapshot.config.script_repo.clone();
                cfg.selected_channel =
                    repo_channel_from_idx(w.global::<RepoStore>().get_repo_channel_idx())
                        .to_string();
                cfg.custom_repo_url = w.global::<RepoStore>().get_repo_custom_url().to_string();
                st.send_cmd_silent("保存仓库配置", CoreCommand::SetScriptRepoConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_update_repo(move || {
            let mut st = super::try_borrow_state!(st, "repo.update_repo");
            st
                .send_cmd("更新仓库索引", CoreCommand::UpdateScriptRepo);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_update_all_subscribed(move || {
            let mut st = super::try_borrow_state!(st, "repo.update_all_subscribed");
            st
                .send_cmd("更新已订阅脚本", CoreCommand::UpdateAllSubscribedScripts);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_browse_import_zip(move || {
            let mut st = super::try_borrow_state!(st, "repo.browse_import_zip");
            st
                .send_cmd("导入仓库 ZIP", CoreCommand::BrowseImportRepoZip);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_import_repo_uri(move |uri| {
            let mut st = super::try_borrow_state!(st, "repo.import_repo_uri");
            let Some(trimmed) = normalize_repo_uri(&uri) else {
                st.set_toast("请输入有效的分享链接", true);
                return;
            };
            st.send_cmd(
                "导入订阅链接",
                CoreCommand::ImportSubscriptionUri { uri: trimmed },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_open_repos_dir(move || {
            let mut st = super::try_borrow_state!(st, "repo.open_repos_dir");
            st
                .send_cmd("打开仓库目录", CoreCommand::OpenReposDir);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_reset_repo(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "repo.reset_repo");
                open_confirm_dialog(
                    &w,
                    &mut st,
                    PendingConfirmAction::ResetRepo,
                    "确认重置索引缓存",
                    "将重置本地仓库索引与缓存并重新拉取列表，已订阅的路线和脚本文件不会被删除。确定继续吗？",
                    "确认重置",
                    true,
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_repo_filter_changed(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "repo.repo_filter_changed");
                let cat = w.global::<RepoStore>().get_repo_category_filter();
                let group_idx = w.global::<RepoStore>().get_repo_group_idx();
                let folder_idx = w.global::<RepoStore>().get_repo_folder_idx();
                let search_cleared = w.global::<RepoStore>().get_repo_search_text().is_empty();
                let filter_changed = st
                    .last_repo_key
                    .as_ref()
                    .is_none_or(|k| k.category != cat || k.group_idx != group_idx || k.folder_idx != folder_idx);
                if filter_changed || search_cleared {
                    st.repo_filter_due_at = None;
                    let snap = st.last_snapshot.clone();
                    sync_repo_entries_to_window(&w, &mut st, &snap, false);
                } else {
                    st.repo_filter_due_at =
                        Some(std::time::Instant::now() + std::time::Duration::from_millis(120));
                }
            }
        });
    }
    {
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_repo_delete_local_toggled(move |delete_local| {
            if let Some(w) = w_weak.upgrade() {
                w.global::<RepoStore>().set_repo_delete_local_on_unsub(delete_local);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_subscribe_entry(move |rel_path| {
            let path = rel_path.to_string();
            let mut st = super::try_borrow_state!(st, "repo.subscribe_entry");
            if !st.pending_repo_paths.insert(path.clone()) {
                return;
            }
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd(
                "订阅仓库条目",
                CoreCommand::SubscribeRepoPaths {
                    paths: vec![path],
                    add_to_group: None,
                },
            );
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_subscribe_entry_to_group(move |rel_path, target_group| {
            let path = rel_path.to_string();
            let mut st = super::try_borrow_state!(st, "repo.subscribe_entry_to_group");
            if !st.pending_repo_paths.insert(path.clone()) {
                return;
            }
            let ui_target = target_group.trim().to_string();
            let group = resolve_subscribe_target_group(
                &ui_target,
                &st.selected_group_name,
                st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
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
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd_silent(
                "订阅并加入合集",
                CoreCommand::SubscribeRepoPaths {
                    paths: vec![path],
                    add_to_group: Some(group.clone()),
                },
            );
            st.set_toast(format!("正在订阅并加入合集「{group}」..."), false);
            if let Some(w) = w_weak.upgrade() {
                if w.global::<PathingStore>().get_path_target_group().is_empty() {
                    w.global::<PathingStore>().set_path_target_group(SharedString::from(group.as_str()));
                }
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_unsubscribe_entry(move |rel_path| {
            let path = rel_path.to_string();
            let delete_local = w_weak
                .upgrade()
                .map(|w| w.global::<RepoStore>().get_repo_delete_local_on_unsub())
                .unwrap_or(false);
            if delete_local {
                if let Some(w) = w_weak.upgrade() {
                    let mut st = super::try_borrow_state!(st, "repo.unsubscribe_entry");
                    open_confirm_dialog(
                        &w,
                        &mut st,
                        PendingConfirmAction::UnsubscribeDeleteLocal {
                            rel_path: path.clone(),
                        },
                        "确认取消订阅并删除本地文件",
                        &format_unsubscribe_delete_msg(&path),
                        "确认删除",
                        true,
                    );
                }
                return;
            }
            let mut st = super::try_borrow_state!(st, "repo.unsubscribe_entry");
            if !st.pending_repo_paths.insert(path.clone()) {
                return;
            }
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd(
                "取消订阅",
                CoreCommand::UnsubscribeRepoPaths {
                    paths: vec![path],
                    delete_local: false,
                },
            );
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }


}

fn repo_channel_from_idx(idx: i32) -> &'static str {
    match idx {
        0 => "CNB",
        1 => "GitHub",
        2 => "Gitee",
        _ => "Custom",
    }
}

fn normalize_repo_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn resolve_subscribe_target_group(
    ui_target: &str,
    selected_group: &str,
    first_existing_group: Option<&str>,
) -> String {
    if !ui_target.is_empty() {
        ui_target.to_string()
    } else if !selected_group.is_empty() {
        selected_group.to_string()
    } else if let Some(first) = first_existing_group {
        first.to_string()
    } else {
        "默认合集".to_string()
    }
}

fn format_unsubscribe_delete_msg(path: &str) -> String {
    format!("将取消订阅「{path}」并删除对应的本地文件，确定继续吗？")
}

#[cfg(test)]
mod tests {
    use super::{
        format_unsubscribe_delete_msg, normalize_repo_uri, repo_channel_from_idx,
        resolve_subscribe_target_group,
    };

    #[test]
    fn repo_channel_from_idx_maps_known_and_fallback_channels() {
        assert_eq!(repo_channel_from_idx(0), "CNB");
        assert_eq!(repo_channel_from_idx(1), "GitHub");
        assert_eq!(repo_channel_from_idx(2), "Gitee");
        assert_eq!(repo_channel_from_idx(3), "Custom");
        assert_eq!(repo_channel_from_idx(-1), "Custom");
    }

    #[test]
    fn normalize_repo_uri_trims_and_rejects_blank() {
        assert_eq!(normalize_repo_uri(""), None);
        assert_eq!(normalize_repo_uri("   \n\t "), None);
        assert_eq!(
            normalize_repo_uri("  https://example.com/repo.git  "),
            Some("https://example.com/repo.git".to_string())
        );
    }

    #[test]
    fn resolve_subscribe_target_group_respects_priority_chain() {
        assert_eq!(
            resolve_subscribe_target_group("目标", "已选", Some("首个")),
            "目标"
        );
        assert_eq!(
            resolve_subscribe_target_group("", "已选", Some("首个")),
            "已选"
        );
        assert_eq!(resolve_subscribe_target_group("", "", Some("首个")), "首个");
        assert_eq!(resolve_subscribe_target_group("", "", None), "默认合集");
        assert!(format_unsubscribe_delete_msg("pathing/a.json").contains("pathing/a.json"));
    }
}


