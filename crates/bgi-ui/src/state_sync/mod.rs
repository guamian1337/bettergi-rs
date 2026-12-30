macro_rules! set_if_changed {
    ($w:expr, $getter:ident, $setter:ident, $val:expr) => {{
        let v = $val;
        if $w.$getter() != v {
            $w.$setter(v);
        }
    }};
}

macro_rules! set_str_if_changed {
    ($w:expr, $getter:ident, $setter:ident, $val:expr) => {{
        let v = $val;
        let s: &str = v.as_ref();
        if $w.$getter().as_str() != s {
            $w.$setter(SharedString::from(s));
        }
    }};
}

mod config_drafts;
mod lists;
mod logs;
mod repo_model;
mod snapshot;

use bgi_control::{HotkeyAction, LogEntry, RepoEntrySummary, TaskState, UiSnapshot};
use slint::{Color, SharedString};

use crate::LogItem;

pub(crate) use lists::{
    split_relative_pathing_folder_and_name, strip_pathing_root, sync_group_task_overrides_to_store,
    sync_js_scripts_to_window, sync_paths_to_window, sync_script_groups_to_window, JsFilterKey,
    PathsFilterKey, ScriptGroupsKey,
};
pub(crate) use logs::{sync_logs_to_window, LogFilterKey, LogsFilterKey};
pub(crate) use repo_model::{
    repo_entry_matches_dir_key, sync_repo_entries_to_window, RepoEntriesMeta, RepoFilterKey,
    RepoFilteredModel, RepoSubMeta,
};

pub(crate) const BUILTIN_DAILY_ITEMS: &[(&str, &str)] = &[
    ("ClaimMail", "领取邮件"),
    ("CraftCondensedResin", "合成浓缩树脂"),
    ("Expedition", "探索派遣"),
    ("AutoDomain", "自动秘境"),
    ("AutoBoss", "自动首领讨伐"),
    ("AutoStygian", "幽境危战"),
    ("AutoLeyLine", "自动地脉花"),
    ("ClaimDailyRewards", "领取每日奖励"),
    ("SereniteaPot", "尘歌壶领宝钱"),
];
#[cfg(test)]
pub(crate) use snapshot::build_add_project_candidate_items;
pub(crate) use snapshot::{
    apply_snapshot, select_all_visible_add_projects_in_selection, sync_add_project_modal_items,
    toggle_add_project_dir_selection, TargetGroupIndex, WindowTitleKey,
};
pub(self) use config_drafts::hydrate_config_drafts;

/// 强类型脚本项目分类，收口散落的字符串匹配。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProjectKind {
    Pathing,
    Javascript,
    KeyMouse,
    Combat,
    Tcg,
    OneDragon,
    Builtin,
    Other,
}

impl ProjectKind {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pathing" => Self::Pathing,
            "javascript" | "js" => Self::Javascript,
            "keymouse" | "km" => Self::KeyMouse,
            "combat" => Self::Combat,
            "tcg" => Self::Tcg,
            "onedragon" | "one_dragon" => Self::OneDragon,
            "builtin" => Self::Builtin,
            _ => Self::Other,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pathing => "Pathing",
            Self::Javascript => "Javascript",
            Self::KeyMouse => "KeyMouse",
            Self::Combat => "Combat",
            Self::Tcg => "Tcg",
            Self::OneDragon => "OneDragon",
            Self::Builtin => "Builtin",
            Self::Other => "Other",
        }
    }

    pub(crate) fn repo_category_label(self) -> Option<&'static str> {
        match self {
            Self::Pathing => Some("地图追踪"),
            Self::Javascript => Some("自动化脚本"),
            Self::Combat => Some("战斗策略"),
            Self::Tcg => Some("七圣召唤"),
            Self::OneDragon => Some("一条龙"),
            Self::Builtin => Some("内置日常"),
            Self::KeyMouse | Self::Other => None,
        }
    }
}

/// 强类型地图追踪跳过动作标签。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PathingSkipKind {
    Combat,
    Mining,
    Pick,
    HydroCollect,
    ElectroCollect,
    AnemoCollect,
    Other,
}

impl PathingSkipKind {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "combat" | "fight" => Self::Combat,
            "mining" | "mine" => Self::Mining,
            "pick" | "pick_around" | "collect" => Self::Pick,
            "hydrocollect" => Self::HydroCollect,
            "electrocollect" => Self::ElectroCollect,
            "anemocollect" => Self::AnemoCollect,
            _ => Self::Other,
        }
    }

    pub(crate) fn zh_label(self) -> Option<&'static str> {
        match self {
            Self::Combat => Some("战斗"),
            Self::Mining => Some("采矿"),
            Self::Pick => Some("拾取"),
            Self::HydroCollect => Some("水元素采集"),
            Self::ElectroCollect => Some("雷元素采集"),
            Self::AnemoCollect => Some("风元素采集"),
            Self::Other => None,
        }
    }
}





pub(crate) fn path_parent_dir(file_path: &str) -> &str {
    file_path
        .rsplit_once('/')
        .or_else(|| file_path.rsplit_once('\\'))
        .map(|(dir, _)| dir)
        .unwrap_or("")
}

pub(super) fn repo_category_label(raw: &str) -> &str {
    ProjectKind::parse(raw)
        .repo_category_label()
        .unwrap_or(raw)
}

pub(crate) fn format_repo_display_name(raw: &str) -> &str {
    let bytes = raw.as_bytes();
    if bytes.len() > 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b".json") {
        &raw[..raw.len() - 5]
    } else if bytes.len() > 4 && bytes[bytes.len() - 4..].eq_ignore_ascii_case(b".txt") {
        &raw[..raw.len() - 4]
    } else {
        raw
    }
}

pub(crate) fn matches_all_tokens(hay: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    let hay_lower = hay.to_lowercase();
    query_lower
        .split_whitespace()
        .all(|tok| hay_lower.contains(tok))
}

pub(super) fn matches_all_tokens_lower(hay_lower: &str, query_lower: &str) -> bool {
    if query_lower.is_empty() {
        return true;
    }
    query_lower
        .split_whitespace()
        .all(|tok| hay_lower.contains(tok))
}

pub(super) fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

pub(super) fn format_repo_description(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((head, tail)) = trimmed.split_once("~|~") {
        let head = head.trim();
        let tail_clean = tail
            .replace("~|~", " — ")
            .replace("&&&", " · ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        if head.is_empty() {
            return tail_clean;
        }
        if tail_clean.is_empty() {
            return head.to_string();
        }
        // 避免形如 "Foo~|~Foo&&&说明" 拼出 "Foo — Foo · 说明"
        if tail_clean.starts_with(head) {
            let after = tail_clean[head.len()..].trim_start_matches([' ', '·', '—', '-', ':', '：']);
            if after.is_empty() {
                return head.to_string();
            }
            return format!("{head} — {after}");
        }
        return format!("{head} — {tail_clean}");
    }
    let normalized = trimmed.replace("&&&", " · ");
    normalized.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 从 JS 脚本名称与简介中提取更适合中文玩家阅读的主标题与精简简介：
/// 当 `raw_name` 为纯英文目录名且 `raw_desc` 以 `<中文名>~|~<正文>` 开头时，
/// 将中文名提升为主标题，正文作为简介，避免主标题全是英文且简介重复标题。
pub(crate) fn format_js_display_and_desc(raw_name: &str, raw_desc: &str) -> (String, String) {
    let name = raw_name.trim();
    let desc = raw_desc.trim();
    if let Some((head, tail)) = desc.split_once("~|~") {
        let head = head.trim();
        let tail_clean = tail
            .replace("~|~", " — ")
            .replace("&&&", " · ")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let dedup_tail = if !head.is_empty() && tail_clean.starts_with(head) {
            tail_clean[head.len()..]
                .trim_start_matches([' ', '·', '—', '-', ':', '：'])
                .to_string()
        } else {
            tail_clean
        };
        if !head.is_empty() {
            // 英文目录名 + 中文前缀 -> 提升中文前缀为主标题
            if !contains_cjk(name) && contains_cjk(head) {
                return (head.to_string(), dedup_tail);
            }
            // 前缀与名称相同，或名称已含中文且前缀仅为英文别名（且正文不为空）-> 不把英文别名塞进简介开头
            if head.eq_ignore_ascii_case(name)
                || (contains_cjk(name) && !contains_cjk(head) && !dedup_tail.is_empty())
            {
                return (name.to_string(), dedup_tail);
            }
        }
    }
    (name.to_string(), format_repo_description(desc))
}

pub(super) fn format_compact_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 14 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        format!(
            "{}-{}-{} {}:{}",
            &trimmed[0..4],
            &trimmed[4..6],
            &trimmed[6..8],
            &trimmed[8..10],
            &trimmed[10..12]
        )
    } else if trimmed.len() == 19
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && trimmed.as_bytes()[10] == b' '
        && trimmed.as_bytes()[13] == b':'
        && trimmed.as_bytes()[16] == b':'
    {
        trimmed[..16].to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn format_repo_version(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        String::new()
    } else if trimmed.len() == 14 && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        format!("{}-{}-{}", &trimmed[0..4], &trimmed[4..6], &trimmed[6..8])
    } else if trimmed.starts_with('v')
        || trimmed.starts_with('V')
        || contains_cjk(trimmed)
        || trimmed.to_ascii_lowercase().contains("version")
    {
        trimmed.to_string()
    } else {
        format!("v{trimmed}")
    }
}

pub(crate) fn repo_matches_category(e: &RepoEntrySummary, cat: i32) -> bool {
    match cat {
        1 => ProjectKind::parse(&e.category) == ProjectKind::Pathing,
        2 => ProjectKind::parse(&e.category) == ProjectKind::Javascript,
        3 => ProjectKind::parse(&e.category) == ProjectKind::Combat,
        4 => ProjectKind::parse(&e.category) == ProjectKind::Tcg,
        5 => e.subscribed,
        6 => e.has_update,
        7 => !e.subscribed,
        _ => true,
    }
}

pub(super) fn to_log_item(e: LogEntry) -> LogItem {
    LogItem {
        seq: e.seq.min(i32::MAX as u64) as i32,
        timestamp: SharedString::from(e.timestamp),
        level: SharedString::from(e.level.tag()),
        level_rank: e.level.rank() as i32,
        target: SharedString::from(e.target),
        message: SharedString::from(e.message),
        task_id: e
            .task_id
            .map(|id| SharedString::from(id.to_string()))
            .unwrap_or_default(),
        trace_id: e
            .trace_id
            .map(|id| SharedString::from(id.to_string()))
            .unwrap_or_default(),
    }
}

pub(super) fn compute_task_progress(snap: &UiSnapshot) -> (f32, String) {
    if let Some(prog) = &snap.script_group_progress {
        let total = prog.project_total.max(1);
        let completed_before = prog.project_index.saturating_sub(1);
        let ratio = (completed_before as f32 / total as f32).clamp(0.0, 1.0);
        return (
            ratio,
            format!(
                "自由清单「{}」 {}/{} · {}（第 {} 次）",
                prog.group_name,
                prog.project_index,
                prog.project_total,
                prog.project_name,
                prog.run_num
            ),
        );
    }
    match &snap.task_state {
        TaskState::Pathing {
            task_name,
            current_index,
            total_points,
            ..
        }
        | TaskState::Stopping {
            task_name,
            current_index,
            total_points,
            ..
        } => {
            let ratio = if *total_points > 0 {
                (*current_index as f32 / *total_points as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            (ratio, format!("{task_name}（{current_index}/{total_points}）"))
        }
        TaskState::Idle | TaskState::Previewing | TaskState::Error(_) => (0.0, String::new()),
        other => (0.0, format_task_label_inner(other)),
    }
}

pub(super) fn format_topbar_run_badge(snap: &UiSnapshot) -> String {
    if let Some(prog) = &snap.script_group_progress {
        if prog.project_total > 0 {
            return format!("运行中 · {}/{}", prog.project_index, prog.project_total);
        }
        return "运行中".to_string();
    }
    match &snap.task_state {
        TaskState::Pathing {
            current_index,
            total_points,
            ..
        }
        | TaskState::Stopping {
            current_index,
            total_points,
            ..
        } if *total_points > 0 => format!("运行中 · {current_index}/{total_points}"),
        _ => "运行中".to_string(),
    }
}

pub(super) fn format_current_step_progress(snap: &UiSnapshot) -> String {
    match &snap.task_state {
        TaskState::Pathing {
            current_index,
            total_points,
            ..
        }
        | TaskState::Stopping {
            current_index,
            total_points,
            ..
        } if *total_points > 0 => format!("{current_index}/{total_points}"),
        _ => String::new(),
    }
}

pub(super) fn format_mask_overlay_status(snap: &UiSnapshot) -> String {
    let cfg = &snap.config;
    let mut parts = Vec::new();
    if cfg.skill_cd.enabled {
        parts.push("技能冷却提示");
    }
    if cfg.map_mask.enabled {
        parts.push("地图点位提示");
    }
    if cfg.html_mask.enabled {
        parts.push("自定义悬浮提示");
    }
    if parts.is_empty() {
        if snap.capturer_active {
            "辅助运行中 · 未开启任何悬浮提示".to_string()
        } else {
            "未开启任何悬浮提示".to_string()
        }
    } else if snap.capturer_active {
        format!("生效中（辅助运行中）：{}", parts.join("、"))
    } else {
        format!("已开启（开启辅助后生效）：{}", parts.join("、"))
    }
}

pub(super) fn format_status_summary(snap: &UiSnapshot) -> (String, Color) {
    if let Some(prog) = &snap.script_group_progress {
        return (
            format!(
                "自由清单 · {} [{}/{}]",
                prog.group_name,
                prog.project_index,
                prog.project_total
            ),
            Color::from_rgb_u8(56, 189, 248),
        );
    }
    if let Some(script) = &snap.active_script_name {
        return (
            format!("脚本 · {script}"),
            Color::from_rgb_u8(34, 197, 94),
        );
    }
    match &snap.task_state {
        TaskState::Idle => {
            if snap.capturer_active {
                ("辅助运行中".to_string(), Color::from_rgb_u8(34, 197, 94))
            } else {
                ("空闲".to_string(), Color::from_rgb_u8(100, 116, 139))
            }
        }
        TaskState::Previewing => ("实时预览中".to_string(), Color::from_rgb_u8(56, 189, 248)),
        TaskState::Error(e) => (format!("异常：{e}"), Color::from_rgb_u8(220, 56, 56)),
        other => (format_task_label_inner(other), Color::from_rgb_u8(245, 158, 11)),
    }
}

pub(super) fn format_task_label(snap: &UiSnapshot) -> String {
    if let Some(prog) = &snap.script_group_progress {
        return format!(
            "{}（{}/{}）",
            prog.project_name,
            prog.project_index,
            prog.project_total
        );
    }
    if let Some(script) = &snap.active_script_name {
        return format!("脚本：{script}");
    }
    format_task_label_inner(&snap.task_state)
}

pub(super) fn format_task_label_inner(ts: &TaskState) -> String {
    match ts {
        TaskState::Idle => "空闲".to_string(),
        TaskState::Previewing => "预览中".to_string(),
        TaskState::Pathing {
            task_name,
            current_index,
            total_points,
            ..
        } => format!("采集路线「{task_name}」[{current_index}/{total_points}]"),
        TaskState::Stopping {
            task_name,
            current_index,
            total_points,
            ..
        } => format!("正在停止「{task_name}」[{current_index}/{total_points}]"),
        TaskState::Cooking { task_name, .. }
        | TaskState::ClaimingRewards { task_name, .. }
        | TaskState::OpeningChest { task_name, .. }
        | TaskState::AutoWood { task_name, .. }
        | TaskState::OneKeyExpedition { task_name, .. }
        | TaskState::SalvagePreview { task_name, .. }
        | TaskState::Fishing { task_name, .. }
        | TaskState::Mining { task_name, .. }
        | TaskState::Fighting { task_name, .. }
        | TaskState::Script { task_name, .. } => task_name.clone(),
        TaskState::Error(e) => format!("异常：{e}"),
    }
}

pub(crate) fn hotkey_action_id(a: HotkeyAction) -> &'static str {
    match a {
        HotkeyAction::StartStopPathing => "StartStopPathing",
        HotkeyAction::EmergencyStop => "EmergencyStop",
        HotkeyAction::TogglePreview => "TogglePreview",
        HotkeyAction::TestPing => "TestPing",
    }
}

pub(crate) fn parse_hotkey_action(id: &str) -> Option<HotkeyAction> {
    match id {
        "StartStopPathing" => Some(HotkeyAction::StartStopPathing),
        "EmergencyStop" => Some(HotkeyAction::EmergencyStop),
        "TogglePreview" => Some(HotkeyAction::TogglePreview),
        "TestPing" => Some(HotkeyAction::TestPing),
        _ => None,
    }
}

#[cfg(test)]
mod js_format_tests {
    use super::*;

    #[test]
    fn promotes_chinese_title_from_desc_prefix() {
        let (title, desc) = format_js_display_and_desc(
            "1Remote_RDP_Autoreconnection",
            "1Remote RDP 自动重连~|~用于自动重连远程桌面连接的脚本。\n在连接断开时自动尝试重新连接。",
        );
        assert_eq!(title, "1Remote RDP 自动重连");
        assert_eq!(
            desc,
            "用于自动重连远程桌面连接的脚本。 在连接断开时自动尝试重新连接。"
        );
    }

    #[test]
    fn deduplicates_repeated_prefix_in_desc() {
        let (title, desc) = format_js_display_and_desc(
            "AIPC珍贵宝箱无限刷",
            "AutoInfinitePreciousChest~|~AutoInfinitePreciousChest&&&默认按键检测",
        );
        assert_eq!(title, "AIPC珍贵宝箱无限刷");
        assert_eq!(desc, "默认按键检测");

        let (t2, d2) = format_js_display_and_desc(
            "AutoInfinitePreciousChest",
            "AutoInfinitePreciousChest~|~AutoInfinitePreciousChest&&&默认按键检测",
        );
        assert_eq!(t2, "AutoInfinitePreciousChest");
        assert_eq!(d2, "默认按键检测");
    }

    #[test]
    fn typed_protocol_enums_parse_aliases() {
        assert_eq!(ProjectKind::parse("Pathing"), ProjectKind::Pathing);
        assert_eq!(ProjectKind::parse(" pathing "), ProjectKind::Pathing);
        assert_eq!(ProjectKind::parse("Javascript"), ProjectKind::Javascript);
        assert_eq!(ProjectKind::parse("js"), ProjectKind::Javascript);
        assert_eq!(ProjectKind::parse("KeyMouse"), ProjectKind::KeyMouse);
        assert_eq!(ProjectKind::parse("km"), ProjectKind::KeyMouse);
        assert_eq!(ProjectKind::parse("Combat"), ProjectKind::Combat);
        assert_eq!(ProjectKind::parse("Tcg"), ProjectKind::Tcg);
        assert_eq!(ProjectKind::parse("one_dragon"), ProjectKind::OneDragon);
        assert_eq!(ProjectKind::parse("OneDragon"), ProjectKind::OneDragon);
        assert_eq!(ProjectKind::parse("unknown"), ProjectKind::Other);

        assert_eq!(ProjectKind::parse("JS").as_str(), "Javascript");
        assert_eq!(ProjectKind::Pathing.repo_category_label(), Some("地图追踪"));
        assert_eq!(ProjectKind::Javascript.repo_category_label(), Some("自动化脚本"));
        assert_eq!(ProjectKind::Combat.repo_category_label(), Some("战斗策略"));
        assert_eq!(ProjectKind::Tcg.repo_category_label(), Some("七圣召唤"));
        assert_eq!(ProjectKind::OneDragon.repo_category_label(), Some("一条龙"));
        assert_eq!(ProjectKind::KeyMouse.repo_category_label(), None);
        assert_eq!(ProjectKind::Other.repo_category_label(), None);

        assert_eq!(PathingSkipKind::parse("Mine").zh_label(), Some("采矿"));
        assert_eq!(PathingSkipKind::parse("fight").zh_label(), Some("战斗"));
        assert_eq!(PathingSkipKind::parse("pick_around").zh_label(), Some("拾取"));
        assert_eq!(PathingSkipKind::parse("collect").zh_label(), Some("拾取"));
        assert_eq!(PathingSkipKind::parse("HydroCollect").zh_label(), Some("水元素采集"));
        assert_eq!(PathingSkipKind::parse(" ElectroCollect ").zh_label(), Some("雷元素采集"));
        assert_eq!(PathingSkipKind::parse("anemocollect").zh_label(), Some("风元素采集"));
        assert_eq!(PathingSkipKind::parse("unknown_action").zh_label(), None);
    }

    #[test]
    fn repo_category_helpers_preserve_display_labels_and_matching() {
        assert_eq!(repo_category_label("Pathing"), "地图追踪");
        assert_eq!(repo_category_label("js"), "自动化脚本");
        assert_eq!(repo_category_label("Combat"), "战斗策略");
        assert_eq!(repo_category_label("Tcg"), "七圣召唤");
        assert_eq!(repo_category_label("one_dragon"), "一条龙");
        assert_eq!(repo_category_label("KeyMouse"), "KeyMouse");
        assert_eq!(repo_category_label("CustomCat"), "CustomCat");

        let e = RepoEntrySummary {
            rel_path: "js/demo".to_string(),
            category: "JS".to_string(),
            parent_folder: "效率/日常".to_string(),
            name: "demo.json".to_string(),
            is_dir: true,
            version: "1.2.3".to_string(),
            author: "tester".to_string(),
            description: "Foo~|~Foo&&&说明".to_string(),
            tags: vec!["日常".to_string()],
            last_updated: "20261222180000".to_string(),
            has_update: true,
            subscribed: true,
        };
        assert!(repo_matches_category(&e, 0));
        assert!(!repo_matches_category(&e, 1));
        assert!(repo_matches_category(&e, 2));
        assert!(!repo_matches_category(&e, 3));
        assert!(!repo_matches_category(&e, 4));
        assert!(repo_matches_category(&e, 5));
        assert!(repo_matches_category(&e, 6));
        assert!(!repo_matches_category(&e, 7));
    }

    #[test]
    fn repo_formatting_and_hotkey_helpers() {
        assert_eq!(format_repo_display_name("route.json"), "route");
        assert_eq!(format_repo_display_name("notes.TXT"), "notes");
        assert_eq!(format_repo_display_name("plain"), "plain");
        assert_eq!(format_repo_description("Foo~|~Foo&&&说明"), "Foo — 说明");
        assert_eq!(format_compact_timestamp("20261222180500"), "2026-12-22 18:05");
        assert_eq!(format_compact_timestamp("2026-12-22 18:05:59"), "2026-12-22 18:05");
        assert_eq!(format_repo_version("1.2.3"), "v1.2.3");
        assert_eq!(format_repo_version("v2.0"), "v2.0");
        assert_eq!(format_repo_version("20261222180500"), "2026-12-22");
        assert_eq!(path_parent_dir("a/b/c.json"), "a/b");
        assert_eq!(path_parent_dir(r"a\b\c.json"), r"a\b");

        for action in [
            HotkeyAction::StartStopPathing,
            HotkeyAction::EmergencyStop,
            HotkeyAction::TogglePreview,
            HotkeyAction::TestPing,
        ] {
            assert_eq!(parse_hotkey_action(hotkey_action_id(action)), Some(action));
        }
        assert_eq!(parse_hotkey_action("Unknown"), None);
    }
}
