use crate::ShellStore;
use std::cell::RefCell;
use std::rc::Rc;

use bgi_control::{
    AutoBossConfig, AutoDomainConfig, AutoFightConfig, AutoLeyLineConfig, AutoMusicGameConfig,
    AutoStygianConfig, CoreCommand, CoreConfig, MacroConfig, OneDragonConfig, UseRedeemCodeConfig,
};
use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, NavTab, PendingConfirmAction, UiState, TasksStore};
use super::{open_confirm_dialog, parse_i32, parse_salvage_max_star, parse_u32, parse_u64, parse_u8};


pub(super) fn wire_tasks(
    window: &AppWindow,
    state: &Rc<RefCell<UiState>>,
) {
    // AutoFight
    {
        let st = state.clone();
        window.global::<TasksStore>().on_refresh_fight_strategies(move || {
            let mut st = super::try_borrow_state!(st, "tasks.refresh_fight_strategies");
            st
                .send_cmd("刷新战斗策略", CoreCommand::RefreshFightStrategies);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_fight(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_fight");
                let cfg = build_auto_fight_config(&w, &st);
                st.send_cmd_silent("保存自动战斗设置", CoreCommand::SetAutoFightConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_auto_fight(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_auto_fight");
                let cfg = build_auto_fight_config(&w, &st);
                let strategy = cfg.strategy_name.clone();
                let timeout_secs = cfg.timeout_secs;
                st.send_cmd(
                    "启动自动战斗",
                    CoreCommand::StartAutoFight {
                        strategy,
                        timeout_secs,
                    },
                );
            }
        });
    }

    // AutoDomain
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_domain(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_domain");
                let cfg = build_auto_domain_config(&w, &st);
                st.send_cmd_silent("保存自动秘境设置", CoreCommand::SetAutoDomainConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_auto_domain(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_auto_domain");
                let cfg = build_auto_domain_config(&w, &st);
                if !can_start_auto_domain(&cfg.domain_name) {
                    w.set_active_tab(NavTab::Tasks.index());
                    w.set_tasks_sub_tab(0);
                    st.set_toast("请先在「任务清单 → 单项任务 → 战斗与秘境」选择目标秘境", true);
                    return;
                }
                st.send_cmd("启动自动秘境", CoreCommand::StartAutoDomain(cfg));
            }
        });
    }

    // Boss & Stygian
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_boss(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_boss");
                let cfg = build_auto_boss_config(&w, &st);
                st.send_cmd_silent("保存首领讨伐设置", CoreCommand::SetAutoBossConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_auto_boss(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_auto_boss");
                let cfg = build_auto_boss_config(&w, &st);
                st.send_cmd("启动首领讨伐", CoreCommand::StartAutoBoss(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_stygian(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_stygian");
                let cfg = build_auto_stygian_config(&w, &st);
                st.send_cmd_silent("保存幽境危战设置", CoreCommand::SetAutoStygianConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_auto_stygian(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_auto_stygian");
                let cfg = build_auto_stygian_config(&w, &st);
                st.send_cmd("启动幽境危战", CoreCommand::StartAutoStygian(cfg));
            }
        });
    }

    // OneDragon
    {
        let st = state.clone();
        window.global::<TasksStore>().on_select_one_dragon_profile(move |idx| {
            let mut st = super::try_borrow_state!(st, "tasks.select_one_dragon_profile");
            let Some((profiles, active_name)) =
                select_one_dragon_profile_plan(&st.last_snapshot.config, idx)
            else {
                return;
            };
            if active_name == st.last_snapshot.config.one_dragon.profile_name {
                return;
            }
            st.send_cmd(
                format!("切换一条龙方案「{active_name}」"),
                CoreCommand::SetOneDragonProfiles {
                    profiles,
                    active_name,
                },
            );
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_create_one_dragon_profile(move |name| {
            let mut st = super::try_borrow_state!(st, "tasks.create_one_dragon_profile");
            match create_one_dragon_profile_plan(&st.last_snapshot.config, name.as_str()) {
                Ok((profiles, active_name)) => {
                    st.send_cmd(
                        format!("新建一条龙方案「{active_name}」"),
                        CoreCommand::SetOneDragonProfiles {
                            profiles,
                            active_name,
                        },
                    );
                }
                Err(msg) => st.set_toast(msg, true),
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_duplicate_one_dragon_profile(move |name| {
            let mut st = super::try_borrow_state!(st, "tasks.duplicate_one_dragon_profile");
            match duplicate_one_dragon_profile_plan(&st.last_snapshot.config, name.as_str()) {
                Ok((profiles, active_name)) => {
                    st.send_cmd(
                        format!("复制一条龙方案「{active_name}」"),
                        CoreCommand::SetOneDragonProfiles {
                            profiles,
                            active_name,
                        },
                    );
                }
                Err(msg) => st.set_toast(msg, true),
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_rename_one_dragon_profile(move |name| {
            let mut st = super::try_borrow_state!(st, "tasks.rename_one_dragon_profile");
            if name.trim() == st.last_snapshot.config.one_dragon.profile_name.trim() {
                return;
            }
            match rename_one_dragon_profile_plan(&st.last_snapshot.config, name.as_str()) {
                Ok((profiles, active_name)) => {
                    st.send_cmd(
                        format!("重命名一条龙方案「{active_name}」"),
                        CoreCommand::SetOneDragonProfiles {
                            profiles,
                            active_name,
                        },
                    );
                }
                Err(msg) => st.set_toast(msg, true),
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_delete_one_dragon_profile(move || {
            let Some(w) = w_weak.upgrade() else { return };
            let mut st = super::try_borrow_state!(st, "tasks.delete_one_dragon_profile");
            if effective_one_dragon_profiles(&st.last_snapshot.config).len() <= 1 {
                st.set_toast("至少需要保留一个一条龙方案", true);
                return;
            }
            let name = st.last_snapshot.config.one_dragon.profile_name.clone();
            open_confirm_dialog(
                &w,
                &mut st,
                PendingConfirmAction::DeleteOneDragonProfile { name: name.clone() },
                "确认删除一条龙方案",
                &format!("确定要删除一条龙方案「{name}」吗？删除后将自动切换到其他方案，且无法恢复。"),
                "确认删除",
                true,
            );
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_toggle_one_dragon_step(move |id, enabled| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.toggle_one_dragon_step");
                let mut cfg = build_one_dragon_config(&w, &st);
                for s in &mut cfg.steps {
                    if s.id == id.as_str() {
                        s.enabled = enabled;
                    }
                }
                st.send_cmd_silent("更新一条龙步骤", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_move_one_dragon_step(move |from, to| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.move_one_dragon_step");
                let mut cfg = build_one_dragon_config(&w, &st);
                if !reorder_steps(&mut cfg.steps, from, to) {
                    return;
                }
                st.send_cmd_silent("调整一条龙顺序", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_add_one_dragon_step(move |key| {
            if let Some(w) = w_weak.upgrade() {
                let Some(kind) = bgi_control::OneDragonStepKind::from_builtin_key(&key) else {
                    return;
                };
                let mut st = super::try_borrow_state!(st, "tasks.add_one_dragon_step");
                let mut cfg = build_one_dragon_config(&w, &st);
                let next_n = cfg.steps.len() + 1;
                let mut id = format!("{key}_{next_n}");
                let mut suffix = next_n;
                while cfg.steps.iter().any(|s| s.id == id) {
                    suffix += 1;
                    id = format!("{key}_{suffix}");
                }
                cfg.steps.push(bgi_control::OneDragonStepItem {
                    id,
                    name: kind.default_name(),
                    kind,
                    enabled: true,
                });
                st.send_cmd_silent("添加一条龙步骤", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_remove_one_dragon_step(move |id| {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.remove_one_dragon_step");
                let mut cfg = build_one_dragon_config(&w, &st);
                let before = cfg.steps.len();
                cfg.steps.retain(|s| s.id != id.as_str());
                if cfg.steps.len() == before {
                    return;
                }
                st.send_cmd_silent("移除一条龙步骤", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_one_dragon(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_one_dragon");
                let cfg = build_one_dragon_config(&w, &st);
                st.send_cmd_silent("保存一条龙设置", CoreCommand::SetOneDragonConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_one_dragon(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_one_dragon");
                let cfg = build_one_dragon_config(&w, &st);
                st.send_cmd("启动每日一条龙", CoreCommand::StartOneDragon(cfg));
            }
        });
    }

    // Leyline & Daily
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_leyline(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_leyline");
                let cfg = build_leyline_config(&w, &st);
                st.send_cmd_silent("保存自动地脉花设置", CoreCommand::SetAutoLeyLineConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_leyline(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.start_leyline");
                let cfg = build_leyline_config(&w, &st);
                st.send_cmd("启动自动地脉花", CoreCommand::StartAutoLeyLineOutcrop(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_one_key_expedition(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_one_key_expedition");
            st
                .send_cmd("一键探索派遣", CoreCommand::StartOneKeyExpedition);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_claim_current_rewards(move || {
            let mut st = super::try_borrow_state!(st, "tasks.claim_current_rewards");
            st
                .send_cmd("领取当前页奖励", CoreCommand::ClaimCurrentPageRewards);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_claim_visible_rewards(move || {
            let mut st = super::try_borrow_state!(st, "tasks.claim_visible_rewards");
            st
                .send_cmd("领取可见奖励", CoreCommand::ClaimVisiblePageRewards);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_serenitea_pot(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_serenitea_pot");
            st
                .send_cmd("尘歌壶领宝钱", CoreCommand::StartQuickSereniteaPot);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_quick_buy(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_quick_buy");
            st
                .send_cmd("快捷购买", CoreCommand::StartQuickBuy);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_quick_forge(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_quick_forge");
            st
                .send_cmd("快捷锻造", CoreCommand::StartQuickForge);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_redeem_codes(move || {
            if let Some(w) = w_weak.upgrade() {
                let codes_text = w.global::<TasksStore>().get_redeem_codes_text().trim().to_string();
                let mut st = super::try_borrow_state!(st, "tasks.start_redeem_codes");
                if codes_text.is_empty() {
                    st.set_toast("请先输入至少一个兑换码", true);
                    return;
                }
                let cfg = UseRedeemCodeConfig { codes_text };
                st
                    .send_cmd("批量使用兑换码", CoreCommand::StartUseRedeemCode(cfg));
            }
        });
    }

    // Life & Gathering
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_auto_cook(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_auto_cook");
            st
                .send_cmd("启动自动烹饪", CoreCommand::StartAutoCook);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_cook(move || {
            if let Some(w) = w_weak.upgrade() {
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_cook");
                st.send_cmd_silent("设置烹饪间隔",
                    CoreCommand::SetAutoCookIntervalMs(parse_u64(
                        &w.global::<TasksStore>().get_auto_cook_interval_ms(),
                        10,
                    )),
                );
                st.send_cmd_silent("设置烹饪超时",
                    CoreCommand::SetAutoCookTimeoutMs(parse_u64(
                        &w.global::<TasksStore>().get_auto_cook_timeout_ms(),
                        120_000,
                    )),
                );
                st.send_cmd_silent("设置烹饪停止策略",
                    CoreCommand::SetAutoCookStopOnRecover(w.global::<TasksStore>().get_auto_cook_stop_on_recover()),
                );
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_auto_wood(move |verify_gain| {
            let mut st = super::try_borrow_state!(st, "tasks.start_auto_wood");
            st
                .send_cmd("启动自动伐木", CoreCommand::StartAutoWood { verify_gain });
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_fishing(move || {
            let dry_run = w_weak.upgrade().map(|w| w.get_fishing_dry_run()).unwrap_or(true);
            let mut st = super::try_borrow_state!(st, "tasks.start_fishing");
            st
                .send_cmd("单次自动钓鱼", CoreCommand::StartFishing { dry_run });
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_continuous_fishing(move || {
            let dry_run = w_weak.upgrade().map(|w| w.get_fishing_dry_run()).unwrap_or(true);
            let mut st = super::try_borrow_state!(st, "tasks.start_continuous_fishing");
            st.send_cmd(
                "连续自动钓鱼",
                CoreCommand::StartContinuousFishing { dry_run },
            );
        });
    }
    {
        let st = state.clone();
        window.on_toggle_fishing_dry_run(move |v| {
            let mut st = super::try_borrow_state!(st, "tasks.toggle_fishing_dry_run");
            st
                .send_cmd_silent("切换钓鱼演练模式", CoreCommand::SetFishingDryRun(v));
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_start_mining(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_mining");
            st
                .send_cmd("启动自动采矿", CoreCommand::StartMining);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_open_current_chest(move || {
            let mut st = super::try_borrow_state!(st, "tasks.open_current_chest");
            st
                .send_cmd("自动开箱", CoreCommand::OpenCurrentChest);
        });
    }

    // Music & Macro
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_auto_music(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = AutoMusicGameConfig {
                    use_capture_pipeline: w.global::<TasksStore>().get_music_use_capture(),
                    hold_min_ms: parse_u64(&w.global::<TasksStore>().get_music_hold_min_ms(), 80),
                };
                let mut st = super::try_borrow_state!(st, "tasks.save_auto_music");
                st.send_cmd_silent(
                    "保存自动音游设置",
                    CoreCommand::SetAutoMusicGameConfig(cfg),
                );
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_start_auto_music(move || {
            if let Some(w) = w_weak.upgrade() {
                let cfg = AutoMusicGameConfig {
                    use_capture_pipeline: w.global::<TasksStore>().get_music_use_capture(),
                    hold_min_ms: parse_u64(&w.global::<TasksStore>().get_music_hold_min_ms(), 80),
                };
                let mut st = super::try_borrow_state!(st, "tasks.start_auto_music");
                st
                    .send_cmd("启动自动音游", CoreCommand::StartAutoMusicGame(cfg));
            }
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.global::<TasksStore>().on_save_macro_config(move || {
            if let Some(w) = w_weak.upgrade() {
                let raw_star = w.get_macro_salvage_max_star().to_string();
                let (prev_star, has_preview) = match st.try_borrow() {
                    Ok(guard) => (
                        guard.last_snapshot.config.macro_cfg.salvage_max_star,
                        guard.last_snapshot.last_salvage_preview_report.is_some(),
                    ),
                    Err(_) => {
                        super::warn_reentrant_borrow("tasks.save_macro_config");
                        return;
                    }
                };
                let max_star = match parse_salvage_max_star(&raw_star) {
                    Ok(v) => {
                        w.set_salvage_validation_error(SharedString::new());
                        // Changing star limit invalidates any prior preview; require preview before execute.
                        w.set_salvage_can_execute(has_preview && v == prev_star);
                        v
                    }
                    Err(msg) => {
                        w.set_salvage_validation_error(SharedString::from(msg));
                        w.set_salvage_can_execute(false);
                        match st.try_borrow_mut() { Ok(mut _st) => { _st.set_toast(msg, true); }, Err(_) => super::warn_reentrant_borrow("tasks.save_macro_config") }
                        return;
                    }
                };
                let cfg = MacroConfig {
                    enhance_wait_delay_ms: parse_u64(&w.global::<TasksStore>().get_macro_enhance_delay_ms(), 100),
                    turn_around_mouse_dx: parse_i32(&w.global::<TasksStore>().get_macro_turn_dx(), 200),
                    salvage_max_star: max_star,
                };
                let mut st = super::try_borrow_state!(st, "tasks.save_macro_config");
                st
                    .send_cmd_silent("保存常用宏设置", CoreCommand::SetMacroConfig(cfg));
            }
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_run_enhance_artifact(move || {
            let mut st = super::try_borrow_state!(st, "tasks.run_enhance_artifact");
            st
                .send_cmd("快捷强化圣遗物", CoreCommand::RunQuickEnhanceArtifact);
        });
    }
    {
        let st = state.clone();
        window.global::<TasksStore>().on_run_turn_around(move || {
            let mut st = super::try_borrow_state!(st, "tasks.run_turn_around");
            st
                .send_cmd("快速转身", CoreCommand::RunTurnAroundMacro);
        });
    }

    // Misc tasks
    {
        let st = state.clone();
        window.on_start_salvage_preview(move || {
            let mut st = super::try_borrow_state!(st, "tasks.start_salvage_preview");
            st
                .send_cmd("圣遗物分解预览", CoreCommand::StartArtifactSalvagePreview);
        });
    }
    {
        let st = state.clone();
        let w_weak = window.as_weak();
        window.on_start_salvage_execute(move || {
            let Some(w) = w_weak.upgrade() else {
                return;
            };
            let raw_star = w.get_macro_salvage_max_star().to_string();
            let mut st = super::try_borrow_state!(st, "tasks.start_salvage_execute");
            let max_star = match parse_salvage_max_star(&raw_star) {
                Ok(v) => v,
                Err(msg) => {
                    w.set_salvage_validation_error(SharedString::from(msg));
                    w.set_salvage_can_execute(false);
                    st.set_toast(msg, true);
                    return;
                }
            };
            let prev_star = st.last_snapshot.config.macro_cfg.salvage_max_star;
            let has_preview = st.last_snapshot.last_salvage_preview_report.is_some();
            if !has_preview || max_star != prev_star {
                let msg = "星级已变更或尚未预览，请先执行「分解预览」确认候选列表";
                w.set_salvage_validation_error(SharedString::from(msg));
                w.set_salvage_can_execute(false);
                st.set_toast(msg, true);
                return;
            }
            w.set_salvage_validation_error(SharedString::new());
            w.set_salvage_can_execute(true);
            open_confirm_dialog(
                &w,
                &mut st,
                PendingConfirmAction::ArtifactSalvageExecute { max_star },
                "确认执行圣遗物分解",
                &format!("即将执行圣遗物自动分解，最高分解星级为 {max_star} 星（不包含 5 星），分解后无法撤销。确定继续吗？"),
                "确认分解",
                true,
            );
        });
    }
    {
        let st = state.clone();
        window.global::<ShellStore>().on_show_info_toast(move |msg| {
            let mut st = super::try_borrow_state!(st, "tasks.show_info_toast");
            st.set_toast(msg.to_string(), false);
        });
    }
}

pub(super) fn build_auto_fight_config(w: &AppWindow, st: &UiState) -> AutoFightConfig {
    let mut cfg = st.last_snapshot.config.auto_fight.clone();
    let idx = w.global::<TasksStore>().get_fight_strategy_idx();
    cfg.strategy_name = resolve_fight_strategy_name(idx, &st.last_snapshot.fight_strategies);
    cfg.team_names = w.global::<TasksStore>().get_fight_team_names().trim().to_string();
    cfg.timeout_secs = parse_u64(&w.global::<TasksStore>().get_fight_timeout_secs(), 120);
    cfg.finish_detect_enabled = w.global::<TasksStore>().get_fight_finish_detect();
    cfg.fast_check_enabled = w.global::<TasksStore>().get_fight_fast_check();
    cfg.kazuha_pickup_enabled = w.global::<TasksStore>().get_fight_kazuha_pickup();
    cfg.pick_drops_after_fight_enabled = w.global::<TasksStore>().get_fight_pick_drops();
    cfg.guardian_slot = parse_guardian_slot(&w.global::<TasksStore>().get_fight_guardian_slot());
    cfg
}

pub(super) fn build_auto_domain_config(w: &AppWindow, st: &UiState) -> AutoDomainConfig {
    let mut cfg = st.last_snapshot.config.auto_domain.clone();
    if let Ok(idx) = usize::try_from(w.global::<TasksStore>().get_domain_idx())
        && let Some(name) = st.last_snapshot.domain_names.get(idx)
    {
        cfg.domain_name = name.clone();
    }
    cfg.rounds = parse_u32(&w.global::<TasksStore>().get_domain_rounds(), 0);
    cfg.party_name = w.global::<TasksStore>().get_domain_party_name().trim().to_string();
    cfg.prefer_condensed = w.global::<TasksStore>().get_domain_prefer_condensed();
    cfg.use_transient_resin = w.global::<TasksStore>().get_domain_use_transient();
    cfg.use_fragile_resin = w.global::<TasksStore>().get_domain_use_fragile();
    cfg.auto_salvage = w.get_domain_auto_salvage();
    cfg
}

pub(super) fn build_auto_boss_config(w: &AppWindow, st: &UiState) -> AutoBossConfig {
    let mut cfg = st.last_snapshot.config.auto_boss.clone();
    cfg.country = w.global::<TasksStore>().get_boss_country().trim().to_string();
    cfg.boss_name = w.global::<TasksStore>().get_boss_name().trim().to_string();
    cfg.rounds = parse_u32(&w.global::<TasksStore>().get_boss_rounds(), 2);
    cfg.return_to_statue_after_each = w.global::<TasksStore>().get_boss_return_statue();
    cfg
}

pub(super) fn build_auto_stygian_config(w: &AppWindow, st: &UiState) -> AutoStygianConfig {
    let mut cfg = st.last_snapshot.config.auto_stygian.clone();
    cfg.rounds = parse_u32(&w.global::<TasksStore>().get_stygian_rounds(), 3);
    cfg.prefer_condensed = w.global::<TasksStore>().get_stygian_prefer_condensed();
    cfg
}

pub(super) fn build_one_dragon_config(w: &AppWindow, st: &UiState) -> OneDragonConfig {
    let mut cfg = st.last_snapshot.config.one_dragon.clone();
    cfg.notify_on_complete = w.global::<TasksStore>().get_one_dragon_notify();
    cfg
}

fn effective_one_dragon_profiles(cfg: &CoreConfig) -> Vec<OneDragonConfig> {
    if cfg.one_dragon_profiles.is_empty() {
        vec![cfg.one_dragon.clone()]
    } else {
        cfg.one_dragon_profiles.clone()
    }
}

fn validate_one_dragon_profile_name(
    profiles: &[OneDragonConfig],
    raw_name: &str,
    allow_same_as: Option<&str>,
) -> Result<String, String> {
    let name = raw_name.trim();
    if name.is_empty() {
        return Err("方案名称不能为空".to_string());
    }
    if profiles
        .iter()
        .any(|p| p.profile_name.trim() == name && allow_same_as != Some(p.profile_name.trim()))
    {
        return Err(format!("已存在名为「{name}」的方案"));
    }
    Ok(name.to_string())
}

pub(super) fn select_one_dragon_profile_plan(
    cfg: &CoreConfig,
    idx: i32,
) -> Option<(Vec<OneDragonConfig>, String)> {
    let profiles = effective_one_dragon_profiles(cfg);
    let i = usize::try_from(idx).ok()?;
    let active_name = profiles.get(i)?.profile_name.clone();
    Some((profiles, active_name))
}

pub(super) fn create_one_dragon_profile_plan(
    cfg: &CoreConfig,
    raw_name: &str,
) -> Result<(Vec<OneDragonConfig>, String), String> {
    let mut profiles = effective_one_dragon_profiles(cfg);
    let name = validate_one_dragon_profile_name(&profiles, raw_name, None)?;
    let mut created = OneDragonConfig::default();
    created.profile_name = name.clone();
    profiles.push(created);
    Ok((profiles, name))
}

pub(super) fn duplicate_one_dragon_profile_plan(
    cfg: &CoreConfig,
    raw_name: &str,
) -> Result<(Vec<OneDragonConfig>, String), String> {
    let mut profiles = effective_one_dragon_profiles(cfg);
    let name = validate_one_dragon_profile_name(&profiles, raw_name, None)?;
    let mut cloned = cfg.one_dragon.clone();
    cloned.profile_name = name.clone();
    cloned.resume_from_id.clear();
    profiles.push(cloned);
    Ok((profiles, name))
}

pub(super) fn rename_one_dragon_profile_plan(
    cfg: &CoreConfig,
    raw_name: &str,
) -> Result<(Vec<OneDragonConfig>, String), String> {
    let mut profiles = effective_one_dragon_profiles(cfg);
    let current = cfg.one_dragon.profile_name.trim();
    let name = validate_one_dragon_profile_name(&profiles, raw_name, Some(current))?;
    let Some(entry) = profiles.iter_mut().find(|p| p.profile_name.trim() == current) else {
        return Err(format!("未找到当前方案「{current}」"));
    };
    entry.profile_name = name.clone();
    Ok((profiles, name))
}

pub(super) fn delete_one_dragon_profile_plan(
    cfg: &CoreConfig,
    target_name: &str,
) -> Result<(Vec<OneDragonConfig>, String), String> {
    let mut profiles = effective_one_dragon_profiles(cfg);
    if profiles.len() <= 1 {
        return Err("至少需要保留一个一条龙方案".to_string());
    }
    let before = profiles.len();
    let target = target_name.trim();
    profiles.retain(|p| p.profile_name.trim() != target);
    if profiles.len() == before {
        return Err(format!("未找到方案「{target}」"));
    }
    let active_name = profiles[0].profile_name.clone();
    Ok((profiles, active_name))
}

pub(super) fn build_leyline_config(w: &AppWindow, st: &UiState) -> AutoLeyLineConfig {
    let mut cfg = st.last_snapshot.config.auto_ley_line.clone();
    cfg.country = w.global::<TasksStore>().get_leyline_country().trim().to_string();
    cfg.ley_line_type = w.global::<TasksStore>().get_leyline_type().trim().to_string();
    cfg.count = parse_u32(&w.global::<TasksStore>().get_leyline_count(), 4);
    cfg.prefer_condensed = w.global::<TasksStore>().get_leyline_prefer_condensed();
    cfg
}

fn resolve_fight_strategy_name(idx: i32, strategies: &[String]) -> String {
    if idx > 0 {
        usize::try_from(idx - 1)
            .ok()
            .and_then(|i| strategies.get(i))
            .cloned()
            .unwrap_or_default()
    } else {
        String::new()
    }
}

fn parse_guardian_slot(raw: &str) -> u8 {
    parse_u8(raw, 0).min(4)
}

fn can_start_auto_domain(domain_name: &str) -> bool {
    !domain_name.trim().is_empty()
}

fn reorder_steps<T>(steps: &mut Vec<T>, from: i32, to: i32) -> bool {
    let Ok(f) = usize::try_from(from) else { return false };
    let Ok(t) = usize::try_from(to) else { return false };
    if f >= steps.len() || t >= steps.len() || f == t {
        return false;
    }
    let item = steps.remove(f);
    steps.insert(t, item);
    true
}

#[cfg(test)]
mod tests {
    use super::{
        can_start_auto_domain, create_one_dragon_profile_plan, delete_one_dragon_profile_plan,
        duplicate_one_dragon_profile_plan, parse_guardian_slot, rename_one_dragon_profile_plan,
        reorder_steps, resolve_fight_strategy_name, select_one_dragon_profile_plan,
    };
    use bgi_control::{CoreConfig, OneDragonConfig};

    fn sample_cfg_with_two_profiles() -> CoreConfig {
        let mut cfg = CoreConfig::default();
        let mut p1 = OneDragonConfig::default();
        p1.profile_name = "默认日常".to_string();
        p1.notify_on_complete = false;
        let mut p2 = OneDragonConfig::default();
        p2.profile_name = "周本清体力".to_string();
        p2.steps.truncate(2);
        cfg.one_dragon = p1.clone();
        cfg.one_dragon_profiles = vec![p1, p2];
        cfg
    }

    #[test]
    fn resolve_fight_strategy_name_handles_zero_valid_and_out_of_bounds() {
        let strategies = vec!["雷国".to_string(), "神鹤万心".to_string()];
        assert_eq!(resolve_fight_strategy_name(0, &strategies), "");
        assert_eq!(resolve_fight_strategy_name(-1, &strategies), "");
        assert_eq!(resolve_fight_strategy_name(1, &strategies), "雷国");
        assert_eq!(resolve_fight_strategy_name(2, &strategies), "神鹤万心");
        assert_eq!(resolve_fight_strategy_name(3, &strategies), "");
    }

    #[test]
    fn parse_guardian_slot_defaults_and_clamps_to_four() {
        assert_eq!(parse_guardian_slot("abc"), 0);
        assert_eq!(parse_guardian_slot("2"), 2);
        assert_eq!(parse_guardian_slot(" 4 "), 4);
        assert_eq!(parse_guardian_slot("9"), 4);
    }

    #[test]
    fn reorder_steps_uses_remove_insert_and_domain_guard_validates_inputs() {
        let mut items = vec!["A", "B", "C", "D"];
        assert!(!reorder_steps(&mut items, -1, 1));
        assert!(!reorder_steps(&mut items, 0, 4));
        assert!(!reorder_steps(&mut items, 2, 2));
        assert!(reorder_steps(&mut items, 0, 2));
        assert_eq!(items, vec!["B", "C", "A", "D"]);
        assert!(reorder_steps(&mut items, 3, 1));
        assert_eq!(items, vec!["B", "D", "C", "A"]);
        assert!(!can_start_auto_domain(""));
        assert!(!can_start_auto_domain("   "));
        assert!(can_start_auto_domain("华池岩岫"));
    }

    #[test]
    fn one_dragon_profile_select_create_and_duplicate() {
        let cfg = sample_cfg_with_two_profiles();

        let (sel_profiles, active) = select_one_dragon_profile_plan(&cfg, 1).expect("valid index");
        assert_eq!(sel_profiles.len(), 2);
        assert_eq!(active, "周本清体力");
        assert!(select_one_dragon_profile_plan(&cfg, -1).is_none());
        assert!(select_one_dragon_profile_plan(&cfg, 5).is_none());

        let (created, new_name) =
            create_one_dragon_profile_plan(&cfg, "  周末方案  ").expect("create succeeds");
        assert_eq!(new_name, "周末方案");
        assert_eq!(created.len(), 3);
        assert!(created[2].notify_on_complete); // default OneDragonConfig
        assert!(create_one_dragon_profile_plan(&cfg, "   ").is_err());
        assert!(create_one_dragon_profile_plan(&cfg, "默认日常").is_err());

        let mut dup_src = cfg.clone();
        dup_src.one_dragon.resume_from_id = "mail".to_string();
        let (duped, dup_name) =
            duplicate_one_dragon_profile_plan(&dup_src, "默认日常 副本").expect("duplicate succeeds");
        assert_eq!(dup_name, "默认日常 副本");
        assert_eq!(duped.len(), 3);
        assert!(!duped[2].notify_on_complete); // cloned from active profile
        assert!(duped[2].resume_from_id.is_empty());
        assert!(duplicate_one_dragon_profile_plan(&cfg, "周本清体力").is_err());
    }

    #[test]
    fn one_dragon_profile_rename_and_delete_validations() {
        let cfg = sample_cfg_with_two_profiles();

        let (renamed, active) =
            rename_one_dragon_profile_plan(&cfg, "  工作日日常  ").expect("rename succeeds");
        assert_eq!(active, "工作日日常");
        assert_eq!(renamed[0].profile_name, "工作日日常");
        assert_eq!(renamed[1].profile_name, "周本清体力");
        // Renaming to its own current name is allowed
        assert!(rename_one_dragon_profile_plan(&cfg, "默认日常").is_ok());
        // Blank or colliding name rejected
        assert!(rename_one_dragon_profile_plan(&cfg, "").is_err());
        assert!(rename_one_dragon_profile_plan(&cfg, "周本清体力").is_err());

        let (after_del, next_active) =
            delete_one_dragon_profile_plan(&cfg, "默认日常").expect("delete succeeds");
        assert_eq!(after_del.len(), 1);
        assert_eq!(next_active, "周本清体力");
        assert!(delete_one_dragon_profile_plan(&cfg, "不存在").is_err());

        // Cannot delete last remaining profile
        let mut single = CoreConfig::default();
        single.one_dragon_profiles = vec![after_del[0].clone()];
        single.one_dragon = after_del[0].clone();
        assert!(delete_one_dragon_profile_plan(&single, "周本清体力").is_err());
    }
}



