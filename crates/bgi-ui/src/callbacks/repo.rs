use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, ScriptRepoConfig};
use slint::{ComponentHandle, SharedString};

use crate::state_sync::sync_repo_entries_to_window;
use crate::{AppWindow, PathingStore, PendingConfirmAction, RepoStore, UiState};
use super::{open_confirm_dialog, resolve_target_group};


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
                let next_channel =
                    repo_channel_from_idx(w.global::<RepoStore>().get_repo_channel_idx())
                        .to_string();
                let next_url = w.global::<RepoStore>().get_repo_custom_url().to_string();
                let channel_changed = cfg.selected_channel != next_channel
                    || (next_channel == "自定义" && cfg.custom_repo_url != next_url);
                cfg.selected_channel = next_channel;
                cfg.custom_repo_url = next_url;
                st.send_cmd_silent("保存仓库配置", CoreCommand::SetScriptRepoConfig(cfg));
                if channel_changed {
                    st.set_toast("仓库线路已保存，请点击检查更新", false);
                }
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
        window.global::<RepoStore>().on_cancel_update_repo(move || {
            let mut st = super::try_borrow_state!(st, "repo.cancel_update_repo");
            st.send_cmd("取消仓库更新", CoreCommand::CancelUpdateCenterRepo);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_toggle_repo_dir(move |path_key| {
            let key = path_key.to_string();
            let mut st = super::try_borrow_state!(st, "repo.toggle_repo_dir");
            if !st.expanded_repo_dirs.remove(&key) {
                st.expanded_repo_dirs.insert(key);
            }
            st.repo_expand_version = st.repo_expand_version.wrapping_add(1);
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_subscribe_repo_dir(move |path_key| {
            let key = path_key.to_string();
            let prefix_label = repo_dir_display_label(&key);
            let mut st = super::try_borrow_state!(st, "repo.subscribe_repo_dir");
            let cat = w_weak
                .upgrade()
                .map(|w| w.global::<RepoStore>().get_repo_category_filter())
                .unwrap_or(0);
            let matched: Vec<String> = st
                .last_snapshot
                .repo_catalog
                .entries
                .iter()
                .filter(|e| {
                    !e.subscribed
                        && crate::state_sync::repo_entry_matches_dir_key(e, cat, &key)
                })
                .map(|e| e.rel_path.clone())
                .collect();
            let paths: Vec<String> = matched
                .into_iter()
                .filter(|p| st.pending_repo_paths.insert(p.clone()))
                .collect();
            if paths.is_empty() {
                st.set_toast(format!("目录「{prefix_label}」下无未订阅条目"), false);
                return;
            }
            let count = paths.len();
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd_silent(
                "订阅",
                CoreCommand::SubscribeRepoPaths {
                    paths,
                    add_to_group: None,
                },
            );
            st.set_toast(format!("正在订阅目录「{prefix_label}」下的 {count} 项..."), false);
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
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
                let status = w.global::<RepoStore>().get_repo_status_filter();
                let search_cleared = w.global::<RepoStore>().get_repo_search_text().is_empty();
                let filter_changed = st
                    .last_repo_key
                    .as_ref()
                    .is_none_or(|k| k.category != cat || k.status != status);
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
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_repo_delete_local_toggled(move |delete_local| {
            if let Some(w) = w_weak.upgrade() {
                w.global::<RepoStore>().set_repo_delete_local_on_unsub(delete_local);
            }
            let mut st = super::try_borrow_state!(st, "repo.repo_delete_local_toggled");
            st.send_cmd_silent(
                "保存取消订阅策略",
                CoreCommand::SetRepoDeleteLocalOnUnsub(delete_local),
            );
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
            let group = resolve_target_group(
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
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_toggle_repo_item_selected(move |rel_path, checked| {
            let path = rel_path.to_string();
            let mut st = super::try_borrow_state!(st, "repo.toggle_repo_item_selected");
            let changed = if checked {
                st.selected_repo_paths.insert(path)
            } else {
                st.selected_repo_paths.remove(&path)
            };
            if changed {
                st.repo_selection_version = st.repo_selection_version.wrapping_add(1);
                if let Some(w) = w_weak.upgrade() {
                    let snap = st.last_snapshot.clone();
                    sync_repo_entries_to_window(&w, &mut st, &snap, false);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_clear_repo_selection(move || {
            let mut st = super::try_borrow_state!(st, "repo.clear_repo_selection");
            if !st.selected_repo_paths.is_empty() {
                st.selected_repo_paths.clear();
                st.repo_selection_version = st.repo_selection_version.wrapping_add(1);
                if let Some(w) = w_weak.upgrade() {
                    let snap = st.last_snapshot.clone();
                    sync_repo_entries_to_window(&w, &mut st, &snap, false);
                }
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_batch_subscribe_selected(move |add_to_group| {
            let mut st = super::try_borrow_state!(st, "repo.batch_subscribe_selected");
            let drained: Vec<String> = st.selected_repo_paths.drain().collect();
            let paths: Vec<String> = drained
                .into_iter()
                .filter(|p| st.pending_repo_paths.insert(p.clone()))
                .collect();
            st.repo_selection_version = st.repo_selection_version.wrapping_add(1);
            if paths.is_empty() {
                return;
            }
            let target_group = if add_to_group {
                let ui_target = w_weak
                    .upgrade()
                    .map(|w| w.global::<PathingStore>().get_path_target_group().trim().to_string())
                    .unwrap_or_default();
                let group = resolve_target_group(
                    &ui_target,
                    &st.selected_group_name,
                    st.last_snapshot.script_groups.first().map(|g| g.name.as_str()),
                );
                let exists = st.last_snapshot.script_groups.iter().any(|g| g.name == group);
                if !exists {
                    st.send_cmd_silent(
                        "新建任务合集",
                        CoreCommand::CreateScriptGroup {
                            name: group.clone(),
                        },
                    );
                }
                Some(group)
            } else {
                None
            };
            let count = paths.len();
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd_silent(
                "批量订阅",
                CoreCommand::SubscribeRepoPaths {
                    paths,
                    add_to_group: target_group.clone(),
                },
            );
            if let Some(group) = target_group {
                st.set_toast(format!("正在批量订阅 {count} 项并加入合集「{group}」..."), false);
            } else {
                st.set_toast(format!("正在批量订阅 {count} 项..."), false);
            }
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }
    {
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_request_unsubscribe(move |rel_path, display_name| {
            if let Some(w) = w_weak.upgrade() {
                let delete_local = w.global::<RepoStore>().get_repo_delete_local_on_unsub();
                let modal = w.global::<crate::ModalStore>();
                modal.set_unsub_modal_rel_path(rel_path);
                modal.set_unsub_modal_name(display_name);
                modal.set_unsub_modal_delete_local(delete_local);
                modal.set_unsub_modal_open(true);
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_confirm_unsubscribe(move |rel_path, delete_local| {
            let path = rel_path.to_string();
            let mut st = super::try_borrow_state!(st, "repo.confirm_unsubscribe");
            if let Some(w) = w_weak.upgrade() {
                w.global::<crate::ModalStore>().set_unsub_modal_open(false);
                w.global::<RepoStore>().set_repo_delete_local_on_unsub(delete_local);
            }
            if st.last_snapshot.config.repo_delete_local_on_unsub != delete_local {
                st.send_cmd_silent(
                    "保存取消订阅策略",
                    CoreCommand::SetRepoDeleteLocalOnUnsub(delete_local),
                );
            }
            if !st.pending_repo_paths.insert(path.clone()) {
                return;
            }
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd(
                "取消订阅",
                CoreCommand::UnsubscribeRepoPaths {
                    paths: vec![path],
                    delete_local,
                },
            );
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }


}

fn repo_dir_display_label(key: &str) -> String {
    if let Some(rest) = key.strip_prefix("cat:") {
        let (slug, sub) = match rest.split_once('/') {
            Some((c, s)) => (c, Some(s)),
            None => (rest, None),
        };
        let cat_name = match slug {
            "pathing" => "地图追踪",
            "js" => "自动化脚本",
            "combat" => "战斗策略",
            "tcg" => "七圣召唤",
            other => other,
        };
        match sub {
            Some(s) => format!("{cat_name}/{s}"),
            None => cat_name.to_string(),
        }
    } else {
        key.to_string()
    }
}

fn repo_channel_from_idx(idx: i32) -> &'static str {
    match idx {
        0 => "CNB",
        1 => "GitHub",
        _ => "自定义",
    }
}

fn normalize_repo_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn format_unsubscribe_delete_msg(path: &str) -> String {
    format!("将取消订阅「{path}」并删除对应的本地文件，确定继续吗？")
}

#[cfg(test)]
mod tests {
    use super::{
        format_unsubscribe_delete_msg, normalize_repo_uri, repo_channel_from_idx,
    };

    #[test]
    fn repo_channel_from_idx_maps_known_and_fallback_channels() {
        assert_eq!(repo_channel_from_idx(0), "CNB");
        assert_eq!(repo_channel_from_idx(1), "GitHub");
        assert_eq!(repo_channel_from_idx(2), "自定义");
        assert_eq!(repo_channel_from_idx(3), "自定义");
        assert_eq!(repo_channel_from_idx(-1), "自定义");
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
    fn format_unsubscribe_delete_msg_contains_path() {
        assert!(format_unsubscribe_delete_msg("pathing/a.json").contains("pathing/a.json"));
    }
}


