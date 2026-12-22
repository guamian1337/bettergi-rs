use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{
    AutoPickListMode, AutoSkipOptionMode, CoreCommand, HtmlMaskConfig, MapMaskConfig,
    SkillCdConfig,
};
use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, UiState, TriggersStore};
use super::{parse_f32, parse_u64};


pub(super) fn wire_triggers(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // --- Triggers ---
    {
        let st = state.clone();
        window.global::<TriggersStore>().on_toggle_auto_pick(move |v| {
            let mut st = super::try_borrow_state!(st, "triggers.toggle_auto_pick");
            st
                .send_cmd_silent("自动拾取开关", CoreCommand::SetPathingAutoPick(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_auto_pick_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mode = auto_pick_mode_from_idx(w.global::<TriggersStore>().get_auto_pick_mode_idx());
                let mut st = super::try_borrow_state!(st, "triggers.save_auto_pick_options");
                st.send_cmd_silent("保存拾取选项",
                    CoreCommand::SetAutoPickOptions {
                        mode,
                        fuzzy: w.global::<TriggersStore>().get_auto_pick_fuzzy(),
                        key: w.global::<TriggersStore>().get_auto_pick_key().to_string(),
                        custom_words: w.global::<TriggersStore>().get_auto_pick_custom_words().to_string(),
                        rec_only: w.global::<TriggersStore>().get_auto_pick_rec_only(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TriggersStore>().on_toggle_auto_skip(move |v| {
            let mut st = super::try_borrow_state!(st, "triggers.toggle_auto_skip");
            st
                .send_cmd_silent("自动剧情开关", CoreCommand::SetAutoSkipEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_auto_skip_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let option_mode =
                    auto_skip_option_mode_from_idx(w.global::<TriggersStore>().get_auto_skip_option_mode_idx());
                let mut st = super::try_borrow_state!(st, "triggers.save_auto_skip_options");
                st.send_cmd_silent("保存剧情选项",
                    CoreCommand::SetAutoSkipOptions {
                        quick_advance: w.global::<TriggersStore>().get_auto_skip_quick_advance(),
                        interval_ms: parse_u64(&w.global::<TriggersStore>().get_auto_skip_interval_ms(), 200),
                        option_mode,
                        option_delay_ms: parse_u64(&w.global::<TriggersStore>().get_auto_skip_option_delay_ms(), 300),
                        custom_options: w.global::<TriggersStore>().get_auto_skip_custom_options().to_string(),
                        submit_goods: w.global::<TriggersStore>().get_auto_skip_submit_goods(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TriggersStore>().on_toggle_auto_eat(move |v| {
            let mut st = super::try_borrow_state!(st, "triggers.toggle_auto_eat");
            st
                .send_cmd_silent("自动吃药开关", CoreCommand::SetAutoEatEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_auto_eat_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "triggers.save_auto_eat_options");
                st.send_cmd_silent("保存自动吃药选项",
                    CoreCommand::SetAutoEatOptions {
                        recover_cooldown_ms: parse_u64(&w.global::<TriggersStore>().get_auto_eat_recover_ms(), 1000),
                        revive_cooldown_ms: parse_u64(&w.global::<TriggersStore>().get_auto_eat_revive_ms(), 2000),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TriggersStore>().on_toggle_quick_tp(move |v| {
            let mut st = super::try_borrow_state!(st, "triggers.toggle_quick_tp");
            st
                .send_cmd_silent("快速传送开关", CoreCommand::SetQuickTeleportEnabled(v));
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_quick_tp_options(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "triggers.save_quick_tp_options");
                st.send_cmd_silent("保存快速传送选项",
                    CoreCommand::SetQuickTeleportOptions {
                        list_click_delay_ms: parse_u64(&w.global::<TriggersStore>().get_quick_tp_list_delay_ms(), 150),
                        wait_panel_delay_ms: parse_u64(&w.global::<TriggersStore>().get_quick_tp_panel_delay_ms(), 120),
                        require_alt: w.global::<TriggersStore>().get_quick_tp_require_alt(),
                    },
                );
            }
        });
    }
    {
        let st = state.clone();
        window.on_toggle_auto_fishing_trigger(move |v| {
            let mut st = super::try_borrow_state!(st, "triggers.toggle_auto_fishing_trigger");
            st.send_cmd_silent("自动钓鱼触发开关",
                CoreCommand::SetAutoFishingTriggerEnabled(v),
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_skill_cd_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = SkillCdConfig {
                    enabled: w.global::<TriggersStore>().get_skill_cd_enabled(),
                    trigger_on_skill_use: w.global::<TriggersStore>().get_skill_cd_trigger_on_use(),
                    hide_when_zero: w.global::<TriggersStore>().get_skill_cd_hide_zero(),
                    px: parse_f32(&w.global::<TriggersStore>().get_skill_cd_px(), 1520.0),
                    py: parse_f32(&w.global::<TriggersStore>().get_skill_cd_py(), 245.0),
                    gap: parse_f32(&w.global::<TriggersStore>().get_skill_cd_gap(), 91.2),
                    scale: parse_f32(&w.global::<TriggersStore>().get_skill_cd_scale(), 1.0),
                    custom_cd_rules: w.global::<TriggersStore>().get_skill_cd_rules().to_string(),
                };
                let mut st = super::try_borrow_state!(st, "triggers.save_skill_cd_config");
                st
                    .send_cmd_silent("保存技能 CD 配置", CoreCommand::SetSkillCdConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_map_mask_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let raw_json = w.global::<TriggersStore>().get_map_mask_custom_json().to_string();
                if let Err(msg) = validate_map_markers_json(&raw_json) {
                    w.global::<TriggersStore>().set_map_markers_json_error(SharedString::from(msg.as_str()));
                    return;
                }
                w.global::<TriggersStore>().set_map_markers_json_error(SharedString::new());
                let cfg = MapMaskConfig {
                    enabled: w.global::<TriggersStore>().get_map_mask_enabled(),
                    show_waypoints: w.global::<TriggersStore>().get_map_mask_waypoints(),
                    show_domains: w.global::<TriggersStore>().get_map_mask_domains(),
                    custom_markers_json: raw_json,
                };
                let mut st = super::try_borrow_state!(st, "triggers.save_map_mask_config");
                st
                    .send_cmd_silent("保存地图遮罩配置", CoreCommand::SetMapMaskConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TriggersStore>().on_save_html_mask_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = HtmlMaskConfig {
                    enabled: w.global::<TriggersStore>().get_html_mask_enabled(),
                    click_through: w.global::<TriggersStore>().get_html_mask_click_through(),
                    template_text: w.global::<TriggersStore>().get_html_mask_template().to_string(),
                };
                let mut st = super::try_borrow_state!(st, "triggers.save_html_mask_config");
                st
                    .send_cmd_silent("保存 HTML 遮罩配置", CoreCommand::SetHtmlMaskConfig(cfg));
            }
        });
    }


}

fn auto_pick_mode_from_idx(idx: i32) -> AutoPickListMode {
    if idx == 1 {
        AutoPickListMode::Blacklist
    } else {
        AutoPickListMode::Whitelist
    }
}

fn auto_skip_option_mode_from_idx(idx: i32) -> AutoSkipOptionMode {
    match idx {
        0 => AutoSkipOptionMode::Disabled,
        2 => AutoSkipOptionMode::Last,
        _ => AutoSkipOptionMode::First,
    }
}

fn validate_map_markers_json(raw_json: &str) -> Result<(), String> {
    let trimmed = raw_json.trim();
    if !trimmed.is_empty()
        && let Err(err) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        return Err(format!("自定义点位 JSON 格式无效: {err}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        auto_pick_mode_from_idx, auto_skip_option_mode_from_idx, validate_map_markers_json,
    };
    use bgi_control::{AutoPickListMode, AutoSkipOptionMode};

    #[test]
    fn auto_pick_mode_from_idx_maps_blacklist_and_default_whitelist() {
        assert!(matches!(
            auto_pick_mode_from_idx(1),
            AutoPickListMode::Blacklist
        ));
        assert!(matches!(
            auto_pick_mode_from_idx(0),
            AutoPickListMode::Whitelist
        ));
        assert!(matches!(
            auto_pick_mode_from_idx(99),
            AutoPickListMode::Whitelist
        ));
    }

    #[test]
    fn auto_skip_option_mode_from_idx_maps_all_modes() {
        assert!(matches!(
            auto_skip_option_mode_from_idx(0),
            AutoSkipOptionMode::Disabled
        ));
        assert!(matches!(
            auto_skip_option_mode_from_idx(2),
            AutoSkipOptionMode::Last
        ));
        assert!(matches!(
            auto_skip_option_mode_from_idx(1),
            AutoSkipOptionMode::First
        ));
        assert!(matches!(
            auto_skip_option_mode_from_idx(-1),
            AutoSkipOptionMode::First
        ));
    }

    #[test]
    fn validate_map_markers_json_accepts_blank_and_valid_and_rejects_invalid() {
        assert!(validate_map_markers_json("").is_ok());
        assert!(validate_map_markers_json("   \n\t ").is_ok());
        assert!(validate_map_markers_json(r#"[{"x":1,"y":2}]"#).is_ok());
        let err = validate_map_markers_json("{invalid").expect_err("invalid json should fail");
        assert!(err.contains("自定义点位 JSON 格式无效"));
    }
}


