use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{CoreCommand, RepoEntrySummary, ScriptRepoConfig};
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
                let next_url = w.global::<RepoStore>().get_repo_custom_url().trim().to_string();
                let prev_channel = cfg.selected_channel.clone();
                let channel_changed = prev_channel != next_channel;
                let url_changed = cfg.custom_repo_url != next_url;
                if !channel_changed && !url_changed {
                    return;
                }
                let is_custom = next_channel == "自定义";
                cfg.selected_channel = next_channel;
                cfg.custom_repo_url = next_url.clone();
                if channel_changed {
                    let ok_msg = if is_custom && next_url.is_empty() {
                        "已切换为自定义线路，请填写仓库地址后点击「检查更新」"
                    } else {
                        "仓库线路已保存，请点击「检查更新」"
                    };
                    st.send_cmd_with_ok_toast(
                        "保存仓库线路",
                        CoreCommand::SetScriptRepoConfig(cfg),
                        ok_msg,
                    );
                } else {
                    st.send_cmd_silent("保存自定义仓库地址", CoreCommand::SetScriptRepoConfig(cfg));
                }
            }
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_update_repo(move || {
            let mut st = super::try_borrow_state!(st, "repo.update_repo");
            st
                .send_cmd("检查仓库更新", CoreCommand::UpdateScriptRepo);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_cancel_update_repo(move || {
            let mut st = super::try_borrow_state!(st, "repo.cancel_update_repo");
            st.send_cmd("取消更新", CoreCommand::CancelUpdateCenterRepo);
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
            st.send_cmd_with_ok_toast(
                "订阅目录资源",
                CoreCommand::SubscribeRepoPaths {
                    paths,
                    add_to_group: None,
                },
                format!("已订阅目录「{prefix_label}」下的 {count} 项资源"),
            );
            st.set_toast(format!("正在订阅目录「{prefix_label}」下的 {count} 项…"), false);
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
                .send_cmd("更新已订阅资源", CoreCommand::UpdateAllSubscribedScripts);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_browse_import_zip(move || {
            let mut st = super::try_borrow_state!(st, "repo.browse_import_zip");
            st
                .send_cmd("导入本地资源包", CoreCommand::BrowseImportRepoZip);
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_import_repo_uri(move |uri| {
            let mut st = super::try_borrow_state!(st, "repo.import_repo_uri");
            let Some(trimmed) = normalize_repo_uri(&uri) else {
                st.set_toast("请输入有效的分享链接（不能为空）", true);
                return;
            };
            st.send_cmd(
                "导入分享链接",
                CoreCommand::ImportSubscriptionUri { uri: trimmed },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<RepoStore>().on_open_repos_dir(move || {
            let mut st = super::try_borrow_state!(st, "repo.open_repos_dir");
            st
                .send_cmd("打开本地仓库目录", CoreCommand::OpenReposDir);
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
                    "将清空本地在线仓库索引缓存并重新拉取列表，已订阅的路线和脚本文件不会被删除。确定继续吗？",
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
                "订阅资源",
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
                    "新建自由清单",
                    CoreCommand::CreateScriptGroup {
                        name: group.clone(),
                    },
                );
            }
            st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
            st.send_cmd_silent(
                "订阅并加入自由清单",
                CoreCommand::SubscribeRepoPaths {
                    paths: vec![path],
                    add_to_group: Some(group.clone()),
                },
            );
            st.set_toast(format!("正在下载并加入自由清单「{group}」…"), false);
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
                        "新建自由清单",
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
            if let Some(group) = target_group {
                st.send_cmd_silent(
                    "订阅并加入自由清单",
                    CoreCommand::SubscribeRepoPaths {
                        paths,
                        add_to_group: Some(group.clone()),
                    },
                );
                st.set_toast(format!("正在下载并加入自由清单「{group}」…"), false);
            } else {
                st.send_cmd_with_ok_toast(
                    "批量订阅资源",
                    CoreCommand::SubscribeRepoPaths {
                        paths,
                        add_to_group: None,
                    },
                    format!("已批量订阅 {count} 项资源"),
                );
                st.set_toast(format!("正在批量订阅 {count} 项…"), false);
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
        window.global::<RepoStore>().on_request_unsubscribe_dir(move |path_key, display_name| {
            let Some(w) = w_weak.upgrade() else { return };
            let key = path_key.to_string();
            let cat = w.global::<RepoStore>().get_repo_category_filter();
            let count = {
                let mut st = super::try_borrow_state!(st, "repo.request_unsubscribe_dir");
                let paths = collect_subscribed_paths_in_dir(
                    &st.last_snapshot.repo_catalog.entries,
                    cat,
                    &key,
                );
                if paths.is_empty() {
                    st.set_toast(
                        format!("目录「{}」下无已订阅条目", repo_dir_display_label(&key)),
                        false,
                    );
                    return;
                }
                paths.len()
            };
            let delete_local = w.global::<RepoStore>().get_repo_delete_local_on_unsub();
            let modal = w.global::<crate::ModalStore>();
            modal.set_unsub_modal_rel_path(SharedString::from(format!("dir:{key}")));
            modal.set_unsub_modal_name(SharedString::from(format!(
                "{display_name}（共 {count} 项已订阅）"
            )));
            modal.set_unsub_modal_delete_local(delete_local);
            modal.set_unsub_modal_open(true);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<RepoStore>().on_confirm_unsubscribe(move |rel_path_or_dir, delete_local| {
            let raw = rel_path_or_dir.to_string();
            let mut st = super::try_borrow_state!(st, "repo.confirm_unsubscribe");
            let cat = if let Some(w) = w_weak.upgrade() {
                w.global::<crate::ModalStore>().set_unsub_modal_open(false);
                w.global::<RepoStore>().set_repo_delete_local_on_unsub(delete_local);
                w.global::<RepoStore>().get_repo_category_filter()
            } else {
                0
            };
            if st.last_snapshot.config.repo_delete_local_on_unsub != delete_local {
                st.send_cmd_silent(
                    "保存取消订阅策略",
                    CoreCommand::SetRepoDeleteLocalOnUnsub(delete_local),
                );
            }
            if let Some(dir_key) = raw.strip_prefix("dir:") {
                let matched = collect_subscribed_paths_in_dir(
                    &st.last_snapshot.repo_catalog.entries,
                    cat,
                    dir_key,
                );
                let paths: Vec<String> = matched
                    .into_iter()
                    .filter(|p| st.pending_repo_paths.insert(p.clone()))
                    .collect();
                if paths.is_empty() {
                    return;
                }
                let count = paths.len();
                let label = repo_dir_display_label(dir_key);
                st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
                st.send_cmd_with_ok_toast(
                    "取消订阅目录",
                    CoreCommand::UnsubscribeRepoPaths {
                        paths,
                        delete_local,
                    },
                    format!("已取消订阅目录「{label}」下的 {count} 项资源"),
                );
                st.set_toast(format!("正在取消订阅目录「{label}」下的 {count} 项…"), false);
            } else {
                if !st.pending_repo_paths.insert(raw.clone()) {
                    return;
                }
                st.repo_pending_version = st.repo_pending_version.wrapping_add(1);
                st.send_cmd(
                    "取消订阅",
                    CoreCommand::UnsubscribeRepoPaths {
                        paths: vec![raw],
                        delete_local,
                    },
                );
            }
            if let Some(w) = w_weak.upgrade() {
                let snap = st.last_snapshot.clone();
                sync_repo_entries_to_window(&w, &mut st, &snap, false);
            }
        });
    }


}

fn collect_subscribed_paths_in_dir(
    entries: &[RepoEntrySummary],
    cat: i32,
    dir_key: &str,
) -> Vec<String> {
    entries
        .iter()
        .filter(|e| e.subscribed && crate::state_sync::repo_entry_matches_dir_key(e, cat, dir_key))
        .map(|e| e.rel_path.clone())
        .collect()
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

#[cfg(test)]
mod tests {
    use super::{
        collect_subscribed_paths_in_dir, normalize_repo_uri, repo_channel_from_idx,
        repo_dir_display_label,
    };
    use bgi_control::RepoEntrySummary;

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
    fn collect_subscribed_paths_in_dir_scopes_only_subscribed_entries() {
        let mk = |rel: &str, cat: &str, folder: &str, sub: bool| RepoEntrySummary {
            rel_path: rel.to_string(),
            category: cat.to_string(),
            parent_folder: folder.to_string(),
            name: rel.to_string(),
            is_dir: false,
            version: String::new(),
            author: String::new(),
            description: String::new(),
            tags: Vec::new(),
            last_updated: String::new(),
            has_update: false,
            subscribed: sub,
        };
        let entries = vec![
            mk("pathing/蒙德/a.json", "Pathing", "蒙德", true),
            mk("pathing/蒙德/b.json", "Pathing", "蒙德", false),
            mk("pathing/蒙德/子夹/c.json", "Pathing", "蒙德/子夹", true),
            mk("pathing/璃月/d.json", "Pathing", "璃月", true),
            mk("js/AutoDaily", "JS", "", true),
        ];

        assert_eq!(
            collect_subscribed_paths_in_dir(&entries, 0, "cat:pathing/蒙德"),
            vec![
                "pathing/蒙德/a.json".to_string(),
                "pathing/蒙德/子夹/c.json".to_string(),
            ]
        );
        assert_eq!(
            collect_subscribed_paths_in_dir(&entries, 0, "cat:js"),
            vec!["js/AutoDaily".to_string()]
        );
        assert_eq!(
            collect_subscribed_paths_in_dir(&entries, 1, "蒙德"),
            vec![
                "pathing/蒙德/a.json".to_string(),
                "pathing/蒙德/子夹/c.json".to_string(),
            ]
        );
        assert!(collect_subscribed_paths_in_dir(&entries, 0, "cat:combat").is_empty());
        assert_eq!(repo_dir_display_label("cat:pathing/蒙德"), "地图追踪/蒙德");
        assert_eq!(repo_dir_display_label("cat:js"), "自动化脚本");
        assert_eq!(repo_dir_display_label("蒙德"), "蒙德");
    }
}


