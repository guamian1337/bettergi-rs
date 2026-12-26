use std::collections::VecDeque;
use std::rc::Rc;

use bgi_control::{LogEntry, LogLevel};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{AppWindow, HomeStore, LogItem, LogsStore, UiState, CaptureStore};
use super::{matches_all_tokens, to_log_item};

pub(super) fn should_sync_raw_keys(force: bool, last_ver: u64, current_ver: u64) -> bool {
    force || last_ver != current_ver
}

pub(super) fn can_append_logs(
    force: bool,
    filter_matches: bool,
    last_log_seq: u64,
    filtered_last_seq: u64,
    first_buf_seq: Option<u64>,
) -> bool {
    !force
        && filter_matches
        && last_log_seq >= filtered_last_seq
        && first_buf_seq.is_some_and(|first| first <= filtered_last_seq.saturating_add(1))
}

pub(super) fn matches_log_filter(entry: &LogEntry, min_rank: u8, query_lower: &str) -> bool {
    if entry.level.rank() < min_rank {
        return false;
    }
    if query_lower.is_empty() {
        return true;
    }
    let task_str = entry.task_id.map(|id| id.to_string()).unwrap_or_default();
    let trace_str = entry.trace_id.map(|id| id.to_string()).unwrap_or_default();
    matches_all_tokens(
        &format!(
            "{} {} {} {} {} {} {}",
            entry.seq,
            entry.timestamp,
            entry.level.tag(),
            entry.target,
            entry.message,
            task_str,
            trace_str
        ),
        query_lower,
    )
}

pub(super) fn format_log_count_text(shown: usize, total: usize, dropped: u64) -> String {
    if dropped > 0 {
        format!("显示 {shown} / {total} 条 · 丢弃 {dropped} 条")
    } else {
        format!("显示 {shown} / {total} 条")
    }
}

pub(super) fn collect_recent_info_logs(logs: &VecDeque<LogEntry>, limit: usize) -> Vec<LogEntry> {
    logs.iter()
        .rev()
        .filter(|e| e.level.rank() >= LogLevel::Info.rank())
        .take(limit)
        .cloned()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LogFilterKey {
    pub(crate) min_rank: u8,
    pub(crate) query: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LogsFilterKey {
    pub last_log_seq: u64,
    pub total_logs: usize,
    pub min_rank: i32,
    pub query: String,
    pub dropped_count: u64,
}

pub(crate) fn sync_logs_to_window(w: &AppWindow, st: &mut UiState, force: bool) {
    let min_rank = w.global::<LogsStore>().get_log_min_level_idx().clamp(0, 3) as u8;
    let query = if !force && st.log_filter_due_at.is_some() {
        st.last_logs_key
            .as_ref()
            .map(|k| k.query.clone())
            .unwrap_or_default()
    } else {
        w.global::<LogsStore>().get_log_filter_text().to_lowercase()
    };
    let dropped = st.dropped_log_events;
    let key = LogsFilterKey {
        last_log_seq: st.last_log_seq,
        total_logs: st.logs.len(),
        min_rank: min_rank as i32,
        query: query.clone(),
        dropped_count: dropped,
    };
    if !force && st.last_logs_key.as_ref() == Some(&key) {
        return;
    }
    st.last_logs_key = Some(key);

    // Recent 8 logs for Home (only rebuild when newest Info+ log changes or logs cleared)
    let newest_info_seq = st
        .logs
        .iter()
        .rev()
        .find(|e| e.level.rank() >= LogLevel::Info.rank())
        .map(|e| e.seq)
        .unwrap_or(0);
    if force || newest_info_seq != st.last_recent_log_seq {
        st.last_recent_log_seq = newest_info_seq;
        let recent: Vec<LogItem> = collect_recent_info_logs(&st.logs, 8)
            .into_iter()
            .map(to_log_item)
            .collect();
        w.global::<HomeStore>().set_recent_logs(ModelRc::from(Rc::new(VecModel::from(recent))));
    }

    // Incremental update for virtualized LogsPage ListView
    let filter_key = LogFilterKey { min_rank, query: query.clone() };
    let can_append = can_append_logs(
        force,
        st.filtered_logs_filter.as_ref() == Some(&filter_key),
        st.last_log_seq,
        st.filtered_logs_last_seq,
        st.logs.front().map(|first| first.seq),
    );
    if can_append {
        for e in st.logs.iter().filter(|e| e.seq > st.filtered_logs_last_seq) {
            if matches_log_filter(e, min_rank, &query) {
                st.filtered_logs_model.push(to_log_item(e.clone()));
            }
        }
        if let Some(first_seq) = st.logs.front().map(|e| e.seq.min(i32::MAX as u64) as i32) {
            while slint::Model::row_count(st.filtered_logs_model.as_ref()) > 0 {
                if let Some(head) = slint::Model::row_data(st.filtered_logs_model.as_ref(), 0)
                    && head.seq < first_seq
                {
                    st.filtered_logs_model.remove(0);
                } else {
                    break;
                }
            }
        }
        st.filtered_logs_last_seq = st.last_log_seq;
    } else {
        let filtered: Vec<LogItem> = st
            .logs
            .iter()
            .filter(|e| matches_log_filter(e, min_rank, &query))
            .cloned()
            .map(to_log_item)
            .collect();
        st.filtered_logs_model.set_vec(filtered);
        st.filtered_logs_filter = Some(filter_key);
        st.filtered_logs_last_seq = st.last_log_seq;
        w.global::<LogsStore>().set_filtered_logs(ModelRc::from(st.filtered_logs_model.clone()));
    }

    let shown = slint::Model::row_count(st.filtered_logs_model.as_ref());
    let logs_store = w.global::<LogsStore>();
    set_if_changed!(
        logs_store,
        get_log_total_count,
        set_log_total_count,
        i32::try_from(st.logs.len()).unwrap_or(i32::MAX)
    );
    set_if_changed!(
        logs_store,
        get_log_dropped_count,
        set_log_dropped_count,
        i32::try_from(dropped).unwrap_or(i32::MAX)
    );
    set_str_if_changed!(
        logs_store,
        get_log_count_text,
        set_log_count_text,
        format_log_count_text(shown, st.logs.len(), dropped)
    );
}

pub(crate) fn sync_raw_keys_to_window(w: &AppWindow, st: &mut UiState, force: bool) {
    if !should_sync_raw_keys(force, st.last_raw_keys_ver, st.raw_keys_ver) {
        return;
    }
    st.last_raw_keys_ver = st.raw_keys_ver;
    let keys: Vec<SharedString> = st
        .raw_keys
        .iter()
        .rev()
        .map(|s| SharedString::from(s.as_str()))
        .collect();
    w.global::<CaptureStore>().set_raw_key_history(ModelRc::from(Rc::new(VecModel::from(keys))));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_log(seq: u64, level: LogLevel, target: &str, message: &str) -> LogEntry {
        LogEntry {
            seq,
            elapsed_ms: seq * 10,
            unix_ms: 0,
            timestamp: "12:00:00.000".to_string(),
            level,
            target: target.to_string(),
            message: message.to_string(),
            task_id: None,
            trace_id: None,
        }
    }

    #[test]
    fn raw_keys_dirty_check_skips_unchanged_and_triggers_on_bump_or_force() {
        assert!(!should_sync_raw_keys(false, 5, 5));
        assert!(should_sync_raw_keys(false, 5, 6));
        assert!(should_sync_raw_keys(false, 6, 5));
        assert!(should_sync_raw_keys(true, 5, 5));
    }

    #[test]
    fn can_append_logs_handles_normal_append_truncation_and_filter_change() {
        assert!(can_append_logs(false, true, 12, 10, Some(1)));
        assert!(can_append_logs(false, true, 12, 10, Some(11)));
        // 缓冲区头部已超过 filtered_last_seq + 1，说明发生截断/跳号，需全量重建
        assert!(!can_append_logs(false, true, 20, 10, Some(12)));
        // 强制刷新、过滤条件变更、seq 回退、空缓冲均不走增量追加
        assert!(!can_append_logs(true, true, 12, 10, Some(1)));
        assert!(!can_append_logs(false, false, 12, 10, Some(1)));
        assert!(!can_append_logs(false, true, 9, 10, Some(1)));
        assert!(!can_append_logs(false, true, 12, 10, None));
    }

    #[test]
    fn matches_log_filter_checks_level_rank_and_tokens() {
        let mut info = mk_log(42, LogLevel::Info, "bgi::pathing", "Start Mondstadt Route");
        info.task_id = Some(1007);
        info.trace_id = Some(9001);
        let debug = mk_log(2, LogLevel::Debug, "bgi::pathing", "tick detail");
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), ""));
        assert!(!matches_log_filter(&debug, LogLevel::Info.rank(), ""));
        assert!(matches_log_filter(&debug, LogLevel::Debug.rank(), "tick"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "pathing mondstadt"));
        assert!(!matches_log_filter(&info, LogLevel::Info.rank(), "pathing liyue"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "42"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "12:00:00.000"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "inf"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "1007"));
        assert!(matches_log_filter(&info, LogLevel::Info.rank(), "9001"));
    }

    #[test]
    fn format_log_count_text_includes_dropped_only_when_nonzero() {
        assert_eq!(format_log_count_text(12, 100, 0), "显示 12 / 100 条");
        assert_eq!(
            format_log_count_text(12, 100, 7),
            "显示 12 / 100 条 · 丢弃 7 条"
        );
    }

    #[test]
    fn collect_recent_info_logs_filters_debug_and_preserves_order() {
        let mut logs = VecDeque::new();
        for seq in 1..=10 {
            let level = if seq % 3 == 0 {
                LogLevel::Debug
            } else {
                LogLevel::Info
            };
            logs.push_back(mk_log(seq, level, "app", &format!("msg-{seq}")));
        }
        let recent = collect_recent_info_logs(&logs, 4);
        let seqs: Vec<u64> = recent.into_iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![5, 7, 8, 10]);
    }
}

