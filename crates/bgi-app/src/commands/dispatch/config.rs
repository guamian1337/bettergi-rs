#[allow(unused_imports)]
use crate::commands::*;
use super::DispatchCtx;

/// 开启自动辅助开关时尝试在后台自动启用抓帧（绝不触发联动启动游戏，无窗口时不报错）。
async fn try_auto_enable_capturer_for_trigger(snapshot: &mut UiSnapshot, core: &CoreEndpoint) {
    if snapshot.capturer_active {
        return;
    }
    if snapshot.selected_window.is_none() {
        let pref = snapshot.config.preferred_process.clone();
        let list = match tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref)).await
        {
            Ok(wins) => wins,
            Err(err) => {
                core.emit_log(
                    LogLevel::Warn,
                    "Capture",
                    format!("辅助已保存，探测游戏窗口失败: {err}"),
                );
                return;
            }
        };
        snapshot.selected_window = list
            .iter()
            .find(|w| {
                w.process_name
                    .eq_ignore_ascii_case(&snapshot.config.preferred_process)
                    || w.process_name.eq_ignore_ascii_case("YuanShen.exe")
                    || w.process_name.eq_ignore_ascii_case("GenshinImpact.exe")
            })
            .cloned();
        snapshot.available_windows = list;
    }
    if let Some(win) = &snapshot.selected_window {
        snapshot.capturer_active = true;
        core.emit_log(
            LogLevel::Info,
            "Capture",
            format!(
                "已随自动辅助后台开启抓帧 -> {} ({}x{})",
                win.title, win.width, win.height
            ),
        );
    } else {
        core.emit_log(
            LogLevel::Info,
            "Capture",
            "辅助已保存，打开原神后将自动生效",
        );
    }
}

#[allow(unused_variables)]
pub(super) async fn try_handle(
    cmd: CoreCommand,
    ctx: &mut DispatchCtx<'_>,
) -> Result<Option<CoreCommand>, String> {
    let DispatchCtx {
        snapshot,
        raw_hub,
        capturer,
        pool,
        frame_seq,
        dbg_seq,
        pace,
        cv_ocr,
        trigger_runtime,
        active_pathing,
        next_task_id,
        pathing_tx,
        core,
    } = ctx;
    let res: Result<(), String> = match cmd {
        CoreCommand::SetPathingDir(dir) => {
            snapshot.config.pathing_dir = dir.clone();
            let paths = tokio::task::spawn_blocking(move || {
                bgi_pathing::scan_path_directory(dir, usize::MAX)
            })
            .await
            .map_err(|e| e.to_string())?;
            snapshot.paths = paths;
            snapshot.active_path_file = snapshot.paths.first().map(|p| p.file_path.clone());
            core.emit_log(
                LogLevel::Info,
                "Pathing",
                format!("已扫描 {} 条 .json 路径", snapshot.paths.len()),
            );
            Ok(())
        }
        CoreCommand::SetPathingRuns(runs) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.pathing_runs = runs;
            Ok(())
        }
        CoreCommand::SetPathingLoopDelayMs(delay_ms) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.pathing_loop_delay_ms = delay_ms;
            Ok(())
        }
        CoreCommand::SetPathingWaitForLoading(enabled) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.pathing_wait_for_loading = enabled;
            Ok(())
        }
        CoreCommand::SetPathingAutoPick(enabled) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.pathing_auto_pick = enabled;
            sync_standalone_auto_pick(snapshot, trigger_runtime, core);
            if enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetAutoPickOptions {
            mode,
            fuzzy,
            key,
            custom_words,
            rec_only,
        } => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.auto_pick_mode = mode;
            snapshot.config.auto_pick_fuzzy = fuzzy;
            snapshot.config.auto_pick_key = match key.trim().to_ascii_uppercase().as_str() {
                "E" => "E".to_string(),
                "G" => "G".to_string(),
                _ => "F".to_string(),
            };
            snapshot.config.auto_pick_custom_words = custom_words;
            snapshot.config.auto_pick_rec_only = rec_only;
            sync_standalone_auto_pick(snapshot, trigger_runtime, core);
            Ok(())
        }
        CoreCommand::SetAutoSkipEnabled(enabled) => {
            snapshot.config.auto_skip = enabled;
            trigger_runtime.set_builtin_config(snapshot.config.auto_skip, snapshot.config.auto_eat);
            if enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetAutoSkipOptions {
            quick_advance,
            interval_ms,
            option_mode,
            option_delay_ms,
            custom_options,
            submit_goods,
        } => {
            snapshot.config.auto_skip_quick_advance = quick_advance;
            snapshot.config.auto_skip_interval_ms = interval_ms.clamp(50, 5000);
            snapshot.config.auto_skip_option_mode = option_mode;
            snapshot.config.auto_skip_option_delay_ms = option_delay_ms.clamp(0, 5000);
            snapshot.config.auto_skip_custom_options = custom_options;
            snapshot.config.auto_skip_submit_goods = submit_goods;
            trigger_runtime.set_auto_skip_options(
                snapshot.config.auto_skip_quick_advance,
                snapshot.config.auto_skip_interval_ms,
            );
            Ok(())
        }
        CoreCommand::SetAutoEatEnabled(enabled) => {
            snapshot.config.auto_eat = enabled;
            trigger_runtime.set_builtin_config(snapshot.config.auto_skip, snapshot.config.auto_eat);
            if enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetAutoEatOptions {
            recover_cooldown_ms,
            revive_cooldown_ms,
        } => {
            snapshot.config.auto_eat_recover_cooldown_ms = recover_cooldown_ms.clamp(200, 30_000);
            snapshot.config.auto_eat_revive_cooldown_ms = revive_cooldown_ms.clamp(200, 30_000);
            trigger_runtime.set_auto_eat_options(
                snapshot.config.auto_eat_recover_cooldown_ms,
                snapshot.config.auto_eat_revive_cooldown_ms,
            );
            Ok(())
        }
        CoreCommand::SetQuickTeleportEnabled(enabled) => {
            snapshot.config.quick_teleport = enabled;
            trigger_runtime.set_quick_teleport_enabled(enabled);
            if enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetQuickTeleportOptions {
            list_click_delay_ms,
            wait_panel_delay_ms,
            require_alt,
        } => {
            snapshot.config.quick_teleport_list_click_delay_ms =
                list_click_delay_ms.clamp(0, 2000);
            snapshot.config.quick_teleport_wait_panel_delay_ms =
                wait_panel_delay_ms.clamp(40, 2000);
            snapshot.config.quick_teleport_require_alt = require_alt;
            Ok(())
        }
        CoreCommand::RefreshFightStrategies => {
            snapshot.fight_strategies = crate::fight_host::list_fight_strategies();
            Ok(())
        }
        CoreCommand::SetAutoCookIntervalMs(interval_ms) => {
            ensure_task_inactive(snapshot)?;
            let config = AutoCookTaskConfig {
                check_interval_ms: interval_ms,
                ..auto_cook_task_config(snapshot)
            };
            config.validate().map_err(|error| error.to_string())?;
            snapshot.config.auto_cook_interval_ms = interval_ms;
            Ok(())
        }
        CoreCommand::SetAutoCookStopOnRecover(enabled) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.auto_cook_stop_on_recover = enabled;
            Ok(())
        }
        CoreCommand::SetAutoCookTimeoutMs(timeout_ms) => {
            ensure_task_inactive(snapshot)?;
            let config = AutoCookTaskConfig {
                total_timeout_ms: timeout_ms,
                ..auto_cook_task_config(snapshot)
            };
            config.validate().map_err(|error| error.to_string())?;
            snapshot.config.auto_cook_timeout_ms = timeout_ms;
            Ok(())
        }
        CoreCommand::SetTaskLimits(limits) => {
            ensure_task_inactive(snapshot)?;
            limits.validate()?;
            snapshot.config.task_limits = limits;
            Ok(())
        }
        CoreCommand::SetFishingDryRun(enabled) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.fishing_dry_run = enabled;
            Ok(())
        }
        CoreCommand::SetAutoFishingTriggerEnabled(enabled) => {
            snapshot.config.auto_fishing_trigger = enabled;
            trigger_runtime.set_auto_fishing_trigger(enabled);
            core.emit_log(
                LogLevel::Info,
                "AutoFishing",
                format!("自动钓鱼实时触发器: {}", if enabled { "开启" } else { "关闭" }),
            );
            if enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetSkillCdConfig(cfg) => {
            let newly_enabled = !snapshot.config.skill_cd.enabled && cfg.enabled;
            snapshot.config.skill_cd = cfg;
            core.emit_log(
                LogLevel::Info,
                "SkillCd",
                format!(
                    "技能 CD 悬浮提示: {} (PX={:.0}, PY={:.0}, Gap={:.1})",
                    if snapshot.config.skill_cd.enabled { "开启" } else { "关闭" },
                    snapshot.config.skill_cd.px,
                    snapshot.config.skill_cd.py,
                    snapshot.config.skill_cd.gap,
                ),
            );
            if newly_enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetAssetsDir(dir) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.assets_dir = dir.clone();
            cv_ocr.set_assets_dir(PathBuf::from(&dir));
            core.emit_log(
                LogLevel::Info,
                "CV/OCR",
                format!("Assets 目录已切换至: {dir}"),
            );
            Ok(())
        }
        CoreCommand::SetPreferredProcess(proc_name) => {
            let trimmed = proc_name.trim().to_string();
            if trimmed.is_empty() {
                return Err("优先进程名不能为空".to_string());
            }
            snapshot.config.preferred_process = trimmed.clone();
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!("优先匹配进程名已设为: {trimmed}"),
            );
            Ok(())
        }
        CoreCommand::SetRestoreFocusOnLost(enabled) => {
            snapshot.config.restore_focus_on_lost = enabled;
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!(
                    "失去焦点自动激活游戏窗口: {}",
                    if enabled { "开启" } else { "关闭" }
                ),
            );
            Ok(())
        }
        CoreCommand::SetRepoDeleteLocalOnUnsub(enabled) => {
            snapshot.config.repo_delete_local_on_unsub = enabled;
            core.emit_log(
                LogLevel::Info,
                "ScriptRepo",
                format!(
                    "取消订阅时同时删除本地文件: {}",
                    if enabled { "开启" } else { "关闭" }
                ),
            );
            Ok(())
        }
        CoreCommand::SetUiRenderMode(mode) => {
            let normalized = mode.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "auto" | "cpu") {
                return Err(format!(
                    "无效的界面渲染模式: {mode}（仅支持 auto 或 cpu）"
                ));
            }
            snapshot.config.ui_render_mode = normalized.clone();
            let env_note = if let Some(val) = std::env::var_os("SLINT_BACKEND") {
                format!(
                    "；注意：当前环境变量 SLINT_BACKEND={} 优先于此配置",
                    val.to_string_lossy()
                )
            } else {
                String::new()
            };
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!("界面渲染模式已设为: {normalized}（重启生效{env_note}）"),
            );
            Ok(())
        }
        CoreCommand::SetWgcReadbackMode(mode) => {
            let normalized = mode.trim().to_ascii_lowercase();
            if !matches!(normalized.as_str(), "auto" | "sync" | "pingpong") {
                return Err(format!(
                    "无效的 WGC 回读策略: {mode}（仅支持 auto、sync 或 pingpong）"
                ));
            }
            snapshot.config.wgc_readback_mode = normalized.clone();
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("WGC 回读策略已设为: {normalized}（即时生效）"),
            );
            Ok(())
        }
        CoreCommand::SetOcrBackend(mode) => {
            let backend = bgi_infer::paddle_ocr::OcrBackend::from_config_str(&mode);
            let normalized = backend.as_config_str().to_string();
            snapshot.config.ocr_backend = normalized.clone();
            cv_ocr.set_ocr_backend(backend);
            core.emit_log(
                LogLevel::Info,
                "OCR",
                format!("OCR 推理后端已设为: {normalized}（即时生效）"),
            );
            Ok(())
        }
        CoreCommand::SetMapZoomWheelIntervalMs(interval_ms) => {
            let clamped = crate::pathing_host::normalize_map_zoom_wheel_interval_ms(interval_ms);
            snapshot.config.map_zoom_wheel_interval_ms = clamped;
            crate::pathing_host::set_live_map_zoom_wheel_interval_ms(clamped);
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!("大地图滚轮缩放间隔已设为: {clamped}ms/格（即时生效）"),
            );
            Ok(())
        }
        CoreCommand::SetOpenCvThreads(threads) => {
            let normalized = crate::normalize_opencv_threads(threads);
            snapshot.config.opencv_threads = normalized;
            let label = if normalized == 0 {
                "auto（系统默认）".to_string()
            } else {
                format!("{normalized} 线程")
            };
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!("OpenCV 并行线程数已设为: {label}（重启生效）"),
            );
            Ok(())
        }
        CoreCommand::SetEnableESkillClassify(enabled) => {
            snapshot.config.enable_e_skill_classify = enabled;
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!(
                    "E 技能图标分类识别: {}",
                    if enabled { "开启" } else { "关闭" }
                ),
            );
            Ok(())
        }
        CoreCommand::RefreshPaths => {
            let dir = snapshot.config.pathing_dir.clone();
            if dir.trim().is_empty() {
                return Err("请先选择或填写路径目录".to_string());
            }
            let paths = tokio::task::spawn_blocking(move || {
                bgi_pathing::scan_path_directory(dir, usize::MAX)
            })
            .await
            .map_err(|e| e.to_string())?;
            snapshot.paths = paths;
            Ok(())
        }
        CoreCommand::SelectPath { file_path } => {
            snapshot.active_path_file = Some(file_path);
            Ok(())
        }
        CoreCommand::BeginHotkeyCapture(action) => {
            snapshot.capturing_hotkey_for = action;
            if let Some(hub) = raw_hub {
                hub.begin_capture(action);
            }
            Ok(())
        }
        CoreCommand::UpdateHotkey(binding) => {
            if let Some(slot) = snapshot
                .config
                .hotkeys
                .iter_mut()
                .find(|b| b.action == binding.action)
            {
                *slot = binding;
            } else {
                snapshot.config.hotkeys.push(binding);
            }
            if let Some(hub) = raw_hub {
                hub.set_bindings(snapshot.config.hotkeys.clone());
            }
            Ok(())
        }
        CoreCommand::ResetHotkey { action } => {
            let Some(default_binding) = bgi_control::CoreConfig::default_hotkey_for(action) else {
                return Err(format!("未找到热键默认绑定: {}", action.label()));
            };
            if let Some(slot) = snapshot
                .config
                .hotkeys
                .iter_mut()
                .find(|b| b.action == action)
            {
                *slot = default_binding.clone();
            } else {
                snapshot.config.hotkeys.push(default_binding.clone());
            }
            if let Some(hub) = raw_hub {
                hub.set_bindings(snapshot.config.hotkeys.clone());
            }
            core.emit_log(
                LogLevel::Info,
                "Hotkey",
                format!(
                    "已恢复热键默认绑定: {} -> {}",
                    action.label(),
                    default_binding.display_combo()
                ),
            );
            Ok(())
        }
        CoreCommand::ClearHotkey { action } => {
            let cleared = bgi_control::HotkeyBinding {
                action,
                vk: 0,
                modifiers: bgi_control::ModifierMask::default(),
            };
            if let Some(slot) = snapshot
                .config
                .hotkeys
                .iter_mut()
                .find(|b| b.action == action)
            {
                *slot = cleared;
            } else {
                snapshot.config.hotkeys.push(cleared);
            }
            if let Some(hub) = raw_hub {
                hub.set_bindings(snapshot.config.hotkeys.clone());
            }
            core.emit_log(
                LogLevel::Info,
                "Hotkey",
                format!("已清空热键绑定: {}", action.label()),
            );
            Ok(())
        }
        CoreCommand::ResetAllHotkeys => {
            snapshot.config.hotkeys = bgi_control::CoreConfig::default_hotkeys();
            if let Some(hub) = raw_hub {
                hub.set_bindings(snapshot.config.hotkeys.clone());
            }
            core.emit_log(LogLevel::Info, "Hotkey", "已恢复全部热键默认绑定");
            Ok(())
        }
        CoreCommand::TestInputKey { vk } => {
            ensure_task_inactive(snapshot)?;
            tokio::task::spawn_blocking(move || bgi_input::key_tap(vk, 25))
                .await
                .map_err(|e| e.to_string())?;
            core.emit_log(
                LogLevel::Info,
                "Input",
                format!("已通过 SendInput 发送测试按键 {}", bgi_control::vk_name(vk)),
            );
            Ok(())
        }
        CoreCommand::SetMacroConfig(cfg) => {
            snapshot.config.macro_cfg = cfg;
            core.emit_log(LogLevel::Info, "QuickMacro", "已保存宏与分解配置");
            Ok(())
        }
        CoreCommand::SetAutoDomainConfig(cfg) => {
            snapshot.config.auto_domain = cfg;
            core.emit_log(LogLevel::Info, "AutoDomain", "已保存自动秘境配置");
            Ok(())
        }
        CoreCommand::SetAutoLeyLineConfig(cfg) => {
            snapshot.config.auto_ley_line = cfg;
            core.emit_log(LogLevel::Info, "AutoLeyLine", "已保存自动地脉花配置");
            Ok(())
        }
        CoreCommand::SetAutoFightConfig(cfg) => {
            snapshot.config.auto_fight_strategy = cfg.strategy_name.clone();
            snapshot.config.auto_fight_timeout_secs = cfg.timeout_secs.clamp(5, 3600);
            snapshot.config.auto_fight = cfg;
            core.emit_log(LogLevel::Info, "AutoFight", "已保存自动战斗配置");
            Ok(())
        }
        CoreCommand::SetTelemetryJsonlEnabled(enabled) => {
            snapshot.config.telemetry_jsonl_enabled = enabled;
            if let Some(store) = crate::telemetry::global_store() {
                store.set_jsonl_enabled(enabled);
            }
            core.emit_log(
                LogLevel::Info,
                "Telemetry",
                if enabled {
                    "已开启全量结构化因果遥测 JSONL 录制（log/traces/trace-*.jsonl）"
                } else {
                    "已关闭全量 JSONL 录制（保留失败因果树黑匣子自动导出）"
                },
            );
            Ok(())
        }
        CoreCommand::SetDebugSaveWaypointScreenshots(enabled) => {
            snapshot.config.debug_save_waypoint_screenshots = enabled;
            crate::pathing_host::set_debug_save_waypoint_screenshots(enabled);
            core.emit_log(
                LogLevel::Info,
                "Pathing",
                if enabled {
                    "已开启到达点位保存全屏截图（log/waypoints/）"
                } else {
                    "已关闭到达点位保存全屏截图"
                },
            );
            Ok(())
        }
        CoreCommand::OpenTracesDir => {
            let dir = crate::telemetry::open_traces_dir()?;
            core.emit_log(
                LogLevel::Info,
                "Telemetry",
                format!("已打开因果遥测目录: {}", dir.display()),
            );
            Ok(())
        }
        CoreCommand::SetNotificationConfig(cfg) => {
            snapshot.config.notification = cfg;
            core.emit_log(LogLevel::Info, "Notification", "已保存外部通知与网络/时区配置");
            Ok(())
        }
        CoreCommand::SetAutoMusicGameConfig(cfg) => {
            snapshot.config.auto_music = cfg;
            core.emit_log(LogLevel::Info, "AutoMusic", "已保存自动音游配置");
            Ok(())
        }
        CoreCommand::SetAutoBossConfig(cfg) => {
            snapshot.config.auto_boss = cfg;
            core.emit_log(LogLevel::Info, "AutoBoss", "已保存自动首领讨伐配置");
            Ok(())
        }
        CoreCommand::SetAutoStygianConfig(cfg) => {
            snapshot.config.auto_stygian = cfg;
            core.emit_log(LogLevel::Info, "AutoStygian", "已保存幽境危战配置");
            Ok(())
        }
        CoreCommand::SetUseRedeemCodeConfig(cfg) => {
            snapshot.config.redeem_codes = cfg;
            core.emit_log(LogLevel::Info, "UseRedeemCode", "已保存兑换码列表");
            Ok(())
        }
        CoreCommand::SetOneDragonConfig(cfg) => {
            apply_one_dragon_config(&mut snapshot.config, cfg);
            core.emit_log(LogLevel::Info, "OneDragon", "已保存一条龙编排配置");
            Ok(())
        }
        CoreCommand::SetOneDragonProfiles {
            profiles,
            active_name,
        } => {
            apply_one_dragon_profiles(&mut snapshot.config, profiles, &active_name)?;
            core.emit_log(
                LogLevel::Info,
                "OneDragon",
                format!(
                    "已更新一条龙方案（共 {} 份，当前：{}）",
                    snapshot.config.one_dragon_profiles.len(),
                    snapshot.config.one_dragon.profile_name
                ),
            );
            Ok(())
        }
        CoreCommand::SetMapMaskConfig(cfg) => {
            let newly_enabled = !snapshot.config.map_mask.enabled && cfg.enabled;
            if !cfg.enabled {
                crate::overlay_features::clear_map_mask();
            }
            snapshot.config.map_mask = cfg;
            core.emit_log(LogLevel::Info, "MapMask", "已更新地图点位遮罩配置");
            if newly_enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetHtmlMaskConfig(cfg) => {
            let newly_enabled = !snapshot.config.html_mask.enabled && cfg.enabled;
            let size = snapshot
                .selected_window
                .as_ref()
                .map(|w| (w.width.max(1), w.height.max(1)))
                .unwrap_or((1920, 1080));
            crate::overlay_features::sync_custom_html_mask(&cfg, size);
            snapshot.config.html_mask = cfg;
            core.emit_log(LogLevel::Info, "HtmlMask", "已更新自定义 HUD 遮罩配置");
            if newly_enabled {
                try_auto_enable_capturer_for_trigger(snapshot, core).await;
            }
            Ok(())
        }
        CoreCommand::SetPictureInPictureEnabled(enabled) => {
            snapshot.config.pip_enabled = enabled;
            snapshot.pip_active = enabled;
            core.emit_log(
                LogLevel::Info,
                "PiP",
                if enabled {
                    "已开启画中画紧凑悬浮预览模式"
                } else {
                    "已关闭画中画模式"
                },
            );
            Ok(())
        }
        CoreCommand::TestNotification { channel } => {
            let msg = crate::notifier::send_test(snapshot.config.notification.clone(), channel).await?;
            core.emit_log(LogLevel::Info, "Notification", msg);
            Ok(())
        }
        CoreCommand::SetGenshinStartConfig(cfg) => {
            snapshot.config.genshin_start = cfg;
            core.emit_log(LogLevel::Info, "GameLoading", "已保存原神启动与自动开门配置");
            Ok(())
        }
        CoreCommand::DetectGenshinInstallPath => {
            let detected = tokio::task::spawn_blocking(crate::game_loading::detect_genshin_install_path)
                .await
                .map_err(|e| e.to_string())?;
            if let Some(exe) = detected {
                let s = exe.to_string_lossy().into_owned();
                snapshot.config.genshin_start.install_path = s.clone();
                core.emit_log(
                    LogLevel::Info,
                    "GameLoading",
                    format!("已自动探测到原神路径: {s}"),
                );
                Ok(())
            } else {
                Err("未能在注册表或常见磁盘目录探测到原神安装路径，请手动浏览选择".to_string())
            }
        }
        CoreCommand::BrowseGenshinInstallPath => {
            let initial = PathBuf::from(snapshot.config.genshin_start.install_path.trim())
                .parent()
                .map(std::path::Path::to_path_buf);
            let picked = tokio::task::spawn_blocking(move || {
                crate::shell_dialogs::pick_exe_file("选择原神可执行文件", initial.as_deref())
            })
            .await
            .map_err(|e| e.to_string())??;
            if let Some(exe) = picked {
                let s = exe.to_string_lossy().into_owned();
                snapshot.config.genshin_start.install_path = s.clone();
                core.emit_log(LogLevel::Info, "GameLoading", format!("已选择原神路径: {s}"));
            }
            Ok(())
        }
        CoreCommand::LaunchGenshinGame => {
            let start_cfg = snapshot.config.genshin_start.clone();
            let log_pub = core.log_publisher();
            let pref = snapshot.config.preferred_process.clone();
            let (exe_path, found_win, list) = tokio::task::spawn_blocking(move || {
                let exe = crate::game_loading::launch_genshin_process(&start_cfg, &log_pub)?;
                let mut last_list = Vec::new();
                let mut matched = None;
                for _ in 0..45 {
                    std::thread::sleep(Duration::from_secs(1));
                    let wins = enumerate_candidate_windows(&pref);
                    if let Some(w) = wins.iter().find(|w| {
                        w.process_name.eq_ignore_ascii_case(&pref)
                            || w.process_name.eq_ignore_ascii_case("YuanShen.exe")
                            || w.process_name.eq_ignore_ascii_case("GenshinImpact.exe")
                    }) {
                        matched = Some(w.clone());
                        last_list = wins;
                        break;
                    }
                    last_list = wins;
                }
                Ok::<_, String>((exe, matched, last_list))
            })
            .await
            .map_err(|e| e.to_string())??;
            if snapshot.config.genshin_start.install_path.trim().is_empty() {
                snapshot.config.genshin_start.install_path =
                    exe_path.to_string_lossy().into_owned();
            }
            snapshot.available_windows = list;
            if let Some(win) = found_win {
                snapshot.selected_window = Some(win.clone());
                snapshot.capturer_active = true;
                core.emit_log(
                    LogLevel::Info,
                    "GameLoading",
                    format!(
                        "已绑定原神窗口并启动截图器 -> {} ({}x{})",
                        win.title, win.width, win.height
                    ),
                );
            } else {
                core.emit_log(
                    LogLevel::Warn,
                    "GameLoading",
                    "已拉起原神进程，但 45 秒内尚未检测到游戏窗口，请待窗口出现后刷新绑定",
                );
            }
            Ok(())
        }
        CoreCommand::SetDarkTheme { dark } => {
            snapshot.config.dark_theme = dark;
            core.emit_log(
                LogLevel::Info,
                "Theme",
                if dark {
                    "已切换为深色主题"
                } else {
                    "已切换为浅色主题"
                },
            );
            Ok(())
        }
        CoreCommand::SetWindowGeometry {
            x,
            y,
            width,
            height,
        } => {
            snapshot.config.window_x = x;
            snapshot.config.window_y = y;
            snapshot.config.window_width = width;
            snapshot.config.window_height = height;
            Ok(())
        }
        CoreCommand::ExportDiagnosticBundle => {
            let path = export_diagnostic_bundle(snapshot, core)?;
            core.emit_log(
                LogLevel::Info,
                "Diagnostics",
                format!("已导出脱敏诊断文件: {}", path.display()),
            );
            Ok(())
        }
        CoreCommand::OpenLogDir => {
            let dir = crate::logging::open_log_dir()?;
            core.emit_log(
                LogLevel::Info,
                "Core",
                format!("已打开日志目录: {}", dir.display()),
            );
            Ok(())
        }
        CoreCommand::ShutdownCore => {
            snapshot.preview_enabled = false;
            snapshot.capturer_active = false;
            stop_and_join_active_pathing(snapshot, active_pathing, core, "核心退出，终止寻路任务")
                .await?;
            trigger_runtime.set_task_mode(false);
            core.emit_log(LogLevel::Info, "Core", "正在关闭后台核心...");
            Ok(())
        }
        other => return Ok(Some(other)),
    };
    res.map(|()| None)
}

fn redact_secret(value: &str) -> String {
    if value.trim().is_empty() {
        String::new()
    } else {
        "<REDACTED>".to_string()
    }
}

fn newest_files(dir: &std::path::Path, ext: &str, limit: usize) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.ends_with(ext) {
                Some((name, e.path()))
            } else {
                None
            }
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files
        .into_iter()
        .take(limit)
        .map(|(_, p)| p.display().to_string())
        .collect()
}

fn export_diagnostic_bundle(snapshot: &UiSnapshot, core: &CoreEndpoint) -> Result<PathBuf, String> {
    let dir = crate::logging::log_dir_path();
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("创建诊断输出目录失败 ({}): {e}", dir.display()))?;
    let (date, time) = crate::logging::local_date_and_time();
    let stamp = format!(
        "{}-{}",
        date.replace('-', ""),
        time.replace(':', "").replace('.', "_")
    );
    let path = dir.join(format!("diag-{stamp}.txt"));

    let mut cfg = snapshot.config.clone();
    let n = &mut cfg.notification;
    n.webhook_endpoint = redact_secret(&n.webhook_endpoint);
    n.webhook_send_to = redact_secret(&n.webhook_send_to);
    n.discord_webhook_url = redact_secret(&n.discord_webhook_url);
    n.telegram_bot_token = redact_secret(&n.telegram_bot_token);
    n.telegram_chat_id = redact_secret(&n.telegram_chat_id);
    n.feishu_webhook_url = redact_secret(&n.feishu_webhook_url);
    n.workweixin_webhook_url = redact_secret(&n.workweixin_webhook_url);
    n.dingding_webhook_url = redact_secret(&n.dingding_webhook_url);
    n.dingding_secret = redact_secret(&n.dingding_secret);
    n.serverchan_send_key = redact_secret(&n.serverchan_send_key);
    n.bark_api_endpoint = redact_secret(&n.bark_api_endpoint);
    n.bark_device_keys = redact_secret(&n.bark_device_keys);
    n.telegram_api_base_url = redact_secret(&n.telegram_api_base_url);
    n.onebot_endpoint = redact_secret(&n.onebot_endpoint);
    n.onebot_user_id = redact_secret(&n.onebot_user_id);
    n.onebot_group_id = redact_secret(&n.onebot_group_id);
    n.onebot_token = redact_secret(&n.onebot_token);
    n.gotify_url = redact_secret(&n.gotify_url);
    n.gotify_app_token = redact_secret(&n.gotify_app_token);
    n.meow_nickname = redact_secret(&n.meow_nickname);
    n.xxtui_api_key = redact_secret(&n.xxtui_api_key);

    let cfg_json =
        serde_json::to_string_pretty(&cfg).unwrap_or_else(|e| format!("<serialize error: {e}>"));

    let mut report = String::new();
    report.push_str(&format!("BetterGI-RS Diagnostic Bundle\n"));
    report.push_str(&format!("Timestamp: {date} {time}\n"));
    report.push_str(&format!("Version: {}\n", env!("CARGO_PKG_VERSION")));
    report.push_str(&format!("PID: {}\n", std::process::id()));
    report.push_str(&format!(
        "DataDir: {}\n",
        crate::config_store::data_root().display()
    ));
    report.push_str(&format!("LogDir: {}\n", dir.display()));
    report.push_str(&format!(
        "SLINT_BACKEND: {}\n",
        std::env::var("SLINT_BACKEND").unwrap_or_else(|_| "<unset>".to_string())
    ));
    report.push_str(&format!("TaskState: {:?}\n", snapshot.task_state));
    report.push_str(&format!(
        "CaptureMode: {:?} | CapturerActive: {} | PreviewEnabled: {}\n",
        snapshot.config.capture_mode, snapshot.capturer_active, snapshot.preview_enabled
    ));
    if let Some(win) = snapshot.selected_window.as_ref() {
        report.push_str(&format!(
            "BoundWindow: hwnd={} process={} title={} size={}x{}\n",
            win.hwnd, win.process_name, win.title, win.width, win.height
        ));
    } else {
        report.push_str("BoundWindow: <none>\n");
    }
    report.push_str("\n--- Hotkeys ---\n");
    for hk in &snapshot.config.hotkeys {
        report.push_str(&format!(
            "- {}: {}\n",
            hk.action.label(),
            hk.display_combo()
        ));
    }
    report.push_str("\n--- Redacted CoreConfig ---\n");
    report.push_str(&cfg_json);
    report.push('\n');

    let publisher = core.log_publisher();
    let recent_logs = publisher.recent_logs();
    let panic_count = recent_logs.iter().filter(|e| e.target == "panic").count();
    let tel_failed = crate::telemetry::global_store()
        .map_or(0, |s| s.failed_write_count());
    report.push_str("\n--- Diagnostics Summary ---\n");
    report.push_str(&format!(
        "DroppedLogEvents: {}\n",
        publisher.dropped_event_count()
    ));
    report.push_str(&format!(
        "LogWriteFailedCount: {}\n",
        publisher.failed_write_count()
    ));
    report.push_str(&format!("TelemetryWriteFailedCount: {tel_failed}\n"));
    report.push_str(&format!("PanicEntryCount: {panic_count}\n"));

    report.push_str("\n--- Latest Failure Traces (up to 10) ---\n");
    for p in newest_files(&crate::telemetry::traces_dir_path().join("failures"), ".json", 10) {
        report.push_str(&format!("- {p}\n"));
    }
    report.push_str("\n--- Latest Failed Images (up to 10) ---\n");
    for p in newest_files(&crate::logging::failed_dir_path(), ".png", 10) {
        report.push_str(&format!("- {p}\n"));
    }

    report.push_str("\n--- Recent Logs (up to 200) ---\n");
    let skip = recent_logs.len().saturating_sub(200);
    for entry in recent_logs.into_iter().skip(skip) {
        let mut ctx = String::new();
        if let Some(tid) = entry.task_id {
            ctx.push_str(&format!("[task={tid}]"));
        }
        if let Some(tr) = entry.trace_id {
            ctx.push_str(&format!("[trace={tr}]"));
        }
        report.push_str(&format!(
            "[{}][{}][{}]{ctx} {}\n",
            entry.timestamp,
            entry.level.tag(),
            entry.target,
            entry.message
        ));
    }

    std::fs::write(&path, report)
        .map_err(|e| format!("写入诊断文件失败 ({}): {e}", path.display()))?;
    Ok(path)
}

fn apply_one_dragon_config(config: &mut bgi_control::CoreConfig, mut cfg: bgi_control::OneDragonConfig) {
    let trimmed = cfg.profile_name.trim();
    cfg.profile_name = if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        let fallback = config.one_dragon.profile_name.trim();
        if fallback.is_empty() {
            "默认日常".to_string()
        } else {
            fallback.to_string()
        }
    };
    config.one_dragon = cfg;
    config.normalize_one_dragon_profiles();
}

fn apply_one_dragon_profiles(
    config: &mut bgi_control::CoreConfig,
    profiles: Vec<bgi_control::OneDragonConfig>,
    active_name: &str,
) -> Result<(), String> {
    if profiles.is_empty() {
        return Err("至少需要保留一个一条龙方案".to_string());
    }
    let mut seen = std::collections::HashSet::with_capacity(profiles.len());
    let mut normalized = Vec::with_capacity(profiles.len());
    for mut profile in profiles {
        let trimmed = profile.profile_name.trim().to_string();
        if trimmed.is_empty() {
            return Err("一条龙方案名称不能为空".to_string());
        }
        if !seen.insert(trimmed.clone()) {
            return Err(format!("一条龙方案「{trimmed}」已存在"));
        }
        profile.profile_name = trimmed;
        normalized.push(profile);
    }
    let active_trimmed = active_name.trim();
    let Some(active) = normalized
        .iter()
        .find(|p| p.profile_name == active_trimmed)
        .cloned()
    else {
        return Err(format!("找不到要激活的一条龙方案「{active_trimmed}」"));
    };
    config.one_dragon = active;
    config.one_dragon_profiles = normalized;
    Ok(())
}

#[cfg(test)]
mod one_dragon_profile_tests {
    use super::*;

    fn profile(name: &str, notify: bool) -> bgi_control::OneDragonConfig {
        bgi_control::OneDragonConfig {
            profile_name: name.to_string(),
            notify_on_complete: notify,
            ..bgi_control::OneDragonConfig::default()
        }
    }

    #[test]
    fn set_one_dragon_profiles_validates_atomically() {
        let mut cfg = bgi_control::CoreConfig::default();
        let original = cfg.clone();

        // 空列表拒绝
        assert!(apply_one_dragon_profiles(&mut cfg, vec![], "默认日常").is_err());
        // 空名拒绝
        assert!(apply_one_dragon_profiles(&mut cfg, vec![profile("   ", true)], "默认日常").is_err());
        // 重名拒绝
        assert!(
            apply_one_dragon_profiles(
                &mut cfg,
                vec![profile("日常", true), profile(" 日常 ", false)],
                "日常",
            )
            .is_err()
        );
        // active_name 未命中拒绝
        assert!(
            apply_one_dragon_profiles(&mut cfg, vec![profile("日常", true)], "不存在").is_err()
        );
        // 全部失败都不污染原状态
        assert_eq!(cfg.one_dragon, original.one_dragon);
        assert_eq!(cfg.one_dragon_profiles, original.one_dragon_profiles);

        // 合法集合原子更新并激活指定方案
        apply_one_dragon_profiles(
            &mut cfg,
            vec![profile(" 主号 ", true), profile("小号", false)],
            " 小号 ",
        )
        .unwrap();
        assert_eq!(cfg.one_dragon.profile_name, "小号");
        assert!(!cfg.one_dragon.notify_on_complete);
        assert_eq!(cfg.one_dragon_profiles.len(), 2);
        assert_eq!(cfg.one_dragon_profiles[0].profile_name, "主号");
    }

    #[test]
    fn set_one_dragon_config_upserts_into_profiles_and_handles_empty_name() {
        let mut cfg = bgi_control::CoreConfig::default();
        apply_one_dragon_config(&mut cfg, profile("新方案", false));
        assert_eq!(cfg.one_dragon.profile_name, "新方案");
        assert_eq!(cfg.one_dragon_profiles.len(), 2);
        assert_eq!(cfg.find_one_dragon_profile("新方案").unwrap().notify_on_complete, false);

        // 空白名回退当前激活方案名并原地覆盖
        apply_one_dragon_config(&mut cfg, profile("   ", true));
        assert_eq!(cfg.one_dragon.profile_name, "新方案");
        assert!(cfg.find_one_dragon_profile("新方案").unwrap().notify_on_complete);
        assert_eq!(cfg.one_dragon_profiles.len(), 2);
    }
}
