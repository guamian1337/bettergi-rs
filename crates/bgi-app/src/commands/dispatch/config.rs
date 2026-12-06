#[allow(unused_imports)]
use crate::commands::*;
use super::DispatchCtx;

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
            Ok(())
        }
        CoreCommand::SetSkillCdConfig(cfg) => {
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
            Ok(())
        }
        CoreCommand::SetAssetsDir(dir) => {
            ensure_task_inactive(snapshot)?;
            snapshot.config.assets_dir = dir.clone();
            cv_ocr.lock().unwrap().set_assets_dir(PathBuf::from(&dir));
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
        CoreCommand::SetMapGrayMode(mode) => {
            let normalized = mode.trim().to_ascii_lowercase();
            if normalized != "lazy" && normalized != "resident" {
                return Err(format!(
                    "无效的小地图灰度缓存模式: {mode}（仅支持 lazy 或 resident）"
                ));
            }
            snapshot.config.map_gray_mode = normalized.clone();
            core.emit_log(
                LogLevel::Info,
                "Config",
                format!("小地图灰度缓存模式已设为: {normalized}（下次加载地图或重启后生效）"),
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
            core.emit_log(LogLevel::Info, "Notifier", "已保存外部通知与网络/时区配置");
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
            snapshot.config.one_dragon = cfg;
            core.emit_log(LogLevel::Info, "OneDragon", "已保存一条龙编排配置");
            Ok(())
        }
        CoreCommand::SetMapMaskConfig(cfg) => {
            if !cfg.enabled {
                crate::overlay_features::clear_map_mask();
            }
            snapshot.config.map_mask = cfg;
            core.emit_log(LogLevel::Info, "MapMask", "已更新地图点位遮罩配置");
            Ok(())
        }
        CoreCommand::SetHtmlMaskConfig(cfg) => {
            let size = snapshot
                .selected_window
                .as_ref()
                .map(|w| (w.width.max(1), w.height.max(1)))
                .unwrap_or((1920, 1080));
            crate::overlay_features::sync_custom_html_mask(&cfg, size);
            snapshot.config.html_mask = cfg;
            core.emit_log(LogLevel::Info, "HtmlMask", "已更新自定义 HUD 遮罩配置");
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
            core.emit_log(LogLevel::Info, "Notifier", msg);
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
