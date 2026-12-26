mod capture_logs;
mod modal;
mod pathing;
mod repo;
mod script_group;
mod scripts;
mod settings;
#[cfg(test)]
pub(crate) use settings::{map_zoom_wheel_interval_from_idx, opencv_threads_from_idx};
mod shell;
mod tasks;
mod triggers;

use std::cell::RefCell;
use std::rc::Rc;

use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, ModalStore, PendingConfirmAction, UiState};

pub(self) use modal::{open_group_project_modal, open_standalone_js_modal};
pub(self) use tasks::{build_auto_domain_config, build_auto_fight_config, build_one_dragon_config};

pub(crate) fn warn_reentrant_borrow(site: &'static str) {
    tracing::warn!(site, "reentrant borrow skipped");
}

macro_rules! try_borrow_state {
    ($state:expr, $site:expr) => {
        match $state.try_borrow_mut() {
            Ok(guard) => guard,
            Err(_) => {
                $crate::callbacks::warn_reentrant_borrow($site);
                return;
            }
        }
    };
}
pub(super) use try_borrow_state;

pub(crate) fn wire_callbacks(
    window: &AppWindow,
    state: Rc<RefCell<UiState>>,
    on_quit: Box<dyn Fn()>,
) {
    let on_quit: Rc<dyn Fn()> = Rc::from(on_quit);
    shell::wire_shell_and_home(window, &state, on_quit);
    triggers::wire_triggers(window, &state);
    tasks::wire_tasks(window, &state);
    repo::wire_repo(window, &state);
    script_group::wire_script_group(window, &state);
    scripts::wire_scripts(window, &state);
    pathing::wire_pathing(window, &state);
    capture_logs::wire_capture_logs(window, &state);
    settings::wire_settings(window, &state);
    modal::wire_modal(window, &state);
}

pub(super) fn parse_u64(s: &str, default: u64) -> u64 {
    s.trim().parse().unwrap_or(default)
}
pub(super) fn parse_u32(s: &str, default: u32) -> u32 {
    s.trim().parse().unwrap_or(default)
}
pub(super) fn parse_u8(s: &str, default: u8) -> u8 {
    s.trim().parse().unwrap_or(default)
}
pub(super) fn parse_i32(s: &str, default: i32) -> i32 {
    s.trim().parse().unwrap_or(default)
}
pub(super) fn parse_usize(s: &str, default: usize) -> usize {
    s.trim().parse().unwrap_or(default)
}
pub(super) fn parse_f32(s: &str, default: f32) -> f32 {
    s.trim()
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(default)
}

pub(super) fn parse_salvage_max_star(s: &str) -> Result<u8, &'static str> {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return Err("请输入 1 到 4 的整数星级");
    }
    match trimmed.parse::<u8>() {
        Ok(v) if (1..=4).contains(&v) => Ok(v),
        _ => Err("分解最高星级必须是 1 到 4 的整数（不包含 5 星）"),
    }
}

pub(super) fn resolve_target_group(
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
        "默认清单".to_string()
    }
}

pub(super) fn open_confirm_dialog(
    w: &AppWindow,
    st: &mut UiState,
    action: PendingConfirmAction,
    title: &str,
    message: &str,
    confirm_label: &str,
    danger: bool,
) {
    st.pending_confirm = Some(action);
    let modals = w.global::<ModalStore>();
    modals.set_confirm_dialog_title(SharedString::from(title));
    modals.set_confirm_dialog_message(SharedString::from(message));
    modals.set_confirm_dialog_confirm_label(SharedString::from(confirm_label));
    modals.set_confirm_dialog_danger(danger);
    modals.set_confirm_dialog_open(true);
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use bgi_control::{CoreCommand, UiSnapshot, create_control_bus};

    use super::resolve_target_group;
    use crate::UiState;

    #[test]
    fn resolve_target_group_follows_priority_and_default() {
        assert_eq!(
            resolve_target_group("UI目标", "当前合集", Some("首个合集")),
            "UI目标"
        );
        assert_eq!(
            resolve_target_group("", "当前合集", Some("首个合集")),
            "当前合集"
        );
        assert_eq!(
            resolve_target_group("", "", Some("首个合集")),
            "首个合集"
        );
        assert_eq!(resolve_target_group("", "", None), "默认清单");
    }

    #[test]
    fn numeric_parse_helpers_trim_and_fallback_to_default() {
        assert_eq!(super::parse_u64(" 120 ", 30), 120);
        assert_eq!(super::parse_u64("invalid", 30), 30);
        assert_eq!(super::parse_u32(" 4 ", 1), 4);
        assert_eq!(super::parse_u32("-1", 1), 1);
        assert_eq!(super::parse_u8(" 2 ", 0), 2);
        assert_eq!(super::parse_u8("999", 0), 0);
        assert_eq!(super::parse_i32(" -5 ", 1), -5);
        assert_eq!(super::parse_i32("", 1), 1);
        assert_eq!(super::parse_usize(" 7 ", 0), 7);
        assert_eq!(super::parse_usize("x", 9), 9);
        assert!((super::parse_f32(" 1.5 ", 0.0) - 1.5).abs() < f32::EPSILON);
        assert!((super::parse_f32("bad", 2.5) - 2.5).abs() < f32::EPSILON);
        assert!((super::parse_f32("NaN", 2.5) - 2.5).abs() < f32::EPSILON);
        assert!((super::parse_f32("inf", 2.5) - 2.5).abs() < f32::EPSILON);
    }

    #[test]
    fn try_borrow_state_skips_reentrant_callback_and_resumes_after_drop() {
        let (client, _dispatcher, mut core) = create_control_bus(UiSnapshot::default());
        let state = Rc::new(RefCell::new(UiState::new(client)));
        let invoked = Rc::new(Cell::new(false));

        let callback = {
            let st_rc = state.clone();
            let invoked = invoked.clone();
            move || {
                let mut st = try_borrow_state!(st_rc, "test.reentrant_skip");
                invoked.set(true);
                st.send_cmd("刷新窗口", CoreCommand::RefreshWindows);
            }
        };

        // Hold an active mutable borrow to simulate reentrant UI callback dispatch.
        {
            let _guard = state.try_borrow_mut().expect("outer borrow must succeed");
            callback();
        }
        assert!(!invoked.get());
        assert!(core.cmd_rx.try_recv().is_err());

        // Once the outer borrow is released, the callback executes and dispatches normally.
        callback();
        assert!(invoked.get());
        let env = core.cmd_rx.try_recv().expect("command should be dispatched");
        assert!(matches!(env.cmd, CoreCommand::RefreshWindows));
    }

    #[test]
    fn try_borrow_state_send_cmd_reaches_core_endpoint_and_tracks_reply() {
        let (client, _dispatcher, mut core) = create_control_bus(UiSnapshot::default());
        let state = Rc::new(RefCell::new(UiState::new(client)));

        let dispatch = {
            let st_rc = state.clone();
            move || {
                let mut st = try_borrow_state!(st_rc, "test.dispatch_bus");
                st.send_cmd("测试刷新", CoreCommand::RefreshWindows);
            }
        };

        dispatch();

        let env = core
            .cmd_rx
            .try_recv()
            .expect("CoreEndpoint must receive command");
        assert!(matches!(env.cmd, CoreCommand::RefreshWindows));
        assert!(env.reply.send(Ok(())).is_ok());

        let mut st = state.try_borrow_mut().expect("state borrow must succeed");
        assert_eq!(st.pending_replies.len(), 1);
        let mut pending = st.pending_replies.remove(0);
        assert_eq!(pending.label, "测试刷新");
        assert!(!pending.silent_on_ok);
        assert_eq!(pending.rx.try_recv(), Ok(Ok(())));
    }
}
