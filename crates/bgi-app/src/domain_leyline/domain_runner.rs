#[allow(unused_imports)]
use super::*;
use bgi_pathing::TpTask;
use super::domain_entry::{
    approach_and_open_domain_entrance, approach_and_start_domain_challenge,
    dismiss_leyline_disorder_popup, try_select_sunday_reward, try_switch_party_in_domain_lobby,
    wait_for_loading_to_clear,
};
use super::domain_reward::{exit_domain_cleanly, try_claim_domain_reward, walk_to_petrified_tree};

pub(crate) fn run_auto_domain(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
) -> Result<u32, String> {
    run_auto_domain_with_fight_cfg(host, assets_dir, cfg, &AutoFightConfig::default())
}

pub(crate) fn run_auto_domain_with_fight_cfg(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
    fight_cfg: &AutoFightConfig,
) -> Result<u32, String> {
    let task_span = tracing::info_span!(
        target: "bgi::task",
        "domain.run",
        task_kind = "auto_domain",
        task_name = %if cfg.domain_name.trim().is_empty() {
            "current_domain"
        } else {
            cfg.domain_name.trim()
        },
        rounds = cfg.rounds as u64,
        party_name = %cfg.party_name,
        completed = tracing::field::Empty,
        ok = tracing::field::Empty,
        error = tracing::field::Empty
    );
    let _task_guard = task_span.enter();
    let res = run_auto_domain_inner(host, assets_dir, cfg, fight_cfg);
    match &res {
        Ok(completed) => {
            task_span.record("completed", *completed as u64);
            task_span.record("ok", true);
        }
        Err(err) => {
            task_span.record("ok", false);
            task_span.record("error", err.as_str());
        }
    }
    res
}

fn run_auto_domain_inner(
    host: &mut CorePathingHost,
    assets_dir: &Path,
    cfg: &AutoDomainConfig,
    fight_cfg: &AutoFightConfig,
) -> Result<u32, String> {
    let unlimited = cfg.rounds == 0;
    let max_rounds = if unlimited { u32::MAX } else { cfg.rounds };
    host.focus_game_window();
    host.on_log(
        LogLevel::Info,
        format!(
            "AutoDomain: 启动自动秘境（秘境={}，轮数={}，队伍={}，树脂优先级={}）",
            if cfg.domain_name.trim().is_empty() {
                "当前位置直接进入"
            } else {
                cfg.domain_name.trim()
            },
            if unlimited {
                "刷到树脂耗尽".to_string()
            } else {
                cfg.rounds.to_string()
            },
            if cfg.party_name.trim().is_empty() {
                "当前队伍"
            } else {
                cfg.party_name.trim()
            },
            effective_resin_priority(cfg).join(" > ")
        ),
    );

    if !cfg.domain_name.trim().is_empty() {
        let enter_span = tracing::debug_span!(
            target: "bgi::fsm",
            "domain.teleport_and_enter",
            fsm = "domain",
            domain_name = %cfg.domain_name.trim()
        );
        let _eg = enter_span.enter();
        let domains = load_domains(assets_dir);
        let domain = domains
            .iter()
            .find(|d| d.name == cfg.domain_name.trim() || d.name.contains(cfg.domain_name.trim()))
            .ok_or_else(|| format!("未在 tp.json 中找到秘境: {}", cfg.domain_name))?;
        TpTask::teleport(host, domain.x, domain.y)?;
        host.sleep_ms(900);

        approach_and_open_domain_entrance(host, &domain.name, cfg.short_movement)?;
        host.sleep_ms(900);

        // 等待秘境界面加载后，若配置了周日奖励序号则先选中
        let mut entered = false;
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["单人挑战"])? {
                try_select_sunday_reward(host, &cfg.sunday_selected_value);
                host.mouse_left_click_client(x, y);
                host.sleep_ms(1000);
                entered = true;
                break;
            }
            host.sleep_ms(400);
        }
        if !entered {
            host.on_log(
                LogLevel::Warn,
                "AutoDomain: 未检测到单人挑战按钮，尝试直接确认开始挑战".into(),
            );
        }

        // 编队确认页：按配置切换队伍 -> 点击开始挑战
        for _ in 0..12 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, x, y)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["开始挑战"])? {
                try_switch_party_in_domain_lobby(host, &cfg.party_name)?;
                host.mouse_left_click_client(x, y);
                wait_for_loading_to_clear(host, 20)?;
                break;
            }
            host.sleep_ms(400);
        }
    }

    let mut completed = 0u32;
    let mut revive_retries = 0u8;
    let mut round = 1u32;
    while round <= max_rounds {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        let round_span = tracing::info_span!(
            target: "bgi::fsm",
            "domain.round",
            fsm = "domain",
            round = round as u64,
            branch = tracing::field::Empty
        );
        let _rg = round_span.enter();
        host.on_log(
            LogLevel::Info,
            if unlimited {
                format!("AutoDomain: 第 {round} 轮开始（刷到树脂耗尽）")
            } else {
                format!("AutoDomain: 第 {round}/{max_rounds} 轮开始")
            },
        );

        // 关闭地脉异常提示（宽区域多轮检测 + 右下角安全点兜底）
        dismiss_leyline_disorder_popup(host)?;

        // 前进至秘境钥匙并按 F 开启（第 2 轮及以后贴脸钥匙：先原地检 F + 小碎步防冲过）
        let _ = approach_and_start_domain_challenge(host, round, cfg.short_movement)?;

        // 执行秘境战斗（关闭大世界 L 键结束检测，改由「挑战达成 / 自动退出」OCR 判定）
        let strategy_override = (!cfg.strategy.trim().is_empty()).then_some(cfg.strategy.as_str());
        let fight_res =
            crate::fight_host::run_domain_fight_with_config(host, fight_cfg, strategy_override);

        // 检查是否挑战失败/角色全灭
        let failed_screen = ocr_find_text(
            host,
            [0.20, 0.15, 0.80, 0.88],
            &["挑战失败", "重新挑战", "复苏"],
        )?;
        if failed_screen.is_some() {
            if revive_retries < cfg.revive_retry_count {
                revive_retries += 1;
                round_span.record("branch", "revive_retry");
                host.on_log(
                    LogLevel::Warn,
                    format!(
                        "AutoDomain: 检测到挑战失败，尝试第 {revive_retries}/{} 次重新挑战",
                        cfg.revive_retry_count
                    ),
                );
                if let Some((_, rx, ry)) =
                    ocr_find_text(host, [0.20, 0.68, 0.85, 0.96], &["重新挑战", "再次挑战"])?
                {
                    host.mouse_left_click_client(rx, ry);
                    wait_for_loading_to_clear(host, 18)?;
                    continue;
                }
            }
            round_span.record("branch", "challenge_failed");
            let _ = exit_domain_cleanly(host);
            return Err("自动秘境挑战失败且已达到重试上限".into());
        }
        fight_res?;
        revive_retries = 0;

        // 战后延时后再寻找石化古树
        host.sleep_ms(cfg.fight_end_delay_ms.clamp(500, 15_000));
        if walk_to_petrified_tree(host, cfg)? {
            host.key_tap(VK_F, 50);
            host.sleep_ms(900);
        } else {
            round_span.record("branch", "tree_not_found");
            let _ = exit_domain_cleanly(host);
            return Err("自动秘境战斗结束后未能找到石化古树".into());
        }

        // 领奖（按树脂优先级消费；树脂耗尽则优雅退出）
        if !try_claim_domain_reward(host, cfg)? {
            round_span.record("branch", "out_of_resin");
            host.on_log(LogLevel::Info, "AutoDomain: 树脂不足，退出秘境".into());
            exit_domain_cleanly(host)?;
            break;
        }

        completed += 1;
        round_span.record("branch", "claimed");
        host.sleep_ms(1600);
        // 轻点空白处跳过可能的圣遗物获得结算遮挡
        host.click_1080p(960, 200);
        host.sleep_ms(400);

        let want_continue = unlimited || round < max_rounds;
        if !want_continue {
            exit_domain_cleanly(host)?;
            break;
        }

        let mut continued = false;
        for _ in 0..10 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            if let Some((_, bx, by)) =
                ocr_find_text(host, [0.20, 0.75, 0.85, 0.96], &["再次挑战", "继续挑战"])?
            {
                host.mouse_left_click_client(bx, by);
                host.sleep_ms(700);
                // 点击再次挑战后若弹出树脂不足弹窗，则关闭并退出秘境
                if ocr_find_text(host, [0.22, 0.18, 0.78, 0.82], &["补充原粹树脂", "补充", "树脂不足"])?
                    .is_some()
                {
                    host.on_log(LogLevel::Info, "AutoDomain: 树脂耗尽，结束秘境循环".into());
                    host.key_tap(VK_ESCAPE, 40);
                    host.sleep_ms(400);
                    exit_domain_cleanly(host)?;
                    break;
                }
                wait_for_loading_to_clear(host, 20)?;
                continued = true;
                break;
            }
            host.sleep_ms(400);
        }
        if !continued {
            let _ = exit_domain_cleanly(host);
            break;
        }
        round += 1;
    }

    if cfg.auto_salvage && completed > 0 && !host.is_cancelled() {
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoDomain: 秘境完成 {completed} 轮，开始战后自动分解 {}★及以下圣遗物",
                cfg.salvage_max_star
            ),
        );
        let salvage_log = host
            .cv_ocr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .log_publisher();
        if let Err(err) = crate::quick_tasks::run_artifact_salvage_execute(
            host.hwnd,
            host.mode,
            &host.capturer,
            &host.pool,
            &host.cv_ocr,
            &host.cancel,
            cfg.salvage_max_star,
            &salvage_log,
        ) {
            host.on_log(LogLevel::Warn, format!("AutoDomain: 战后圣遗物分解未完成: {err}"));
        }
    }

    Ok(completed)
}
