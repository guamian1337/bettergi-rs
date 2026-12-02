#[allow(unused_imports)]
use super::*;

pub(crate) async fn handle_command(
    cmd: CoreCommand,
    snapshot: &mut UiSnapshot,
    raw_hub: &Option<RawInputHub>,
    capturer: &Arc<Mutex<ActiveCapturer>>,
    pool: &Arc<FrameBufferPool>,
    frame_seq: &mut u64,
    dbg_seq: &mut u64,
    pace: &mut CapturePaceState,
    cv_ocr: &Arc<Mutex<CvOcrServices>>,
    trigger_runtime: &mut crate::trigger_runtime::TriggerRuntime,
    active_pathing: &mut Option<ActiveTask>,
    next_task_id: &mut u64,
    pathing_tx: &mpsc::UnboundedSender<PathingEvent>,
    core: &CoreEndpoint,
) -> Result<(), String> {
    match cmd {
        CoreCommand::RefreshWindows => {
            ensure_task_inactive(snapshot)?;
            let pref = snapshot.config.preferred_process.clone();
            let list = tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref))
                .await
                .map_err(|e| e.to_string())?;
            if let Some(sel) = &snapshot.selected_window {
                snapshot.selected_window = list.iter().find(|w| w.hwnd == sel.hwnd).cloned();
            }
            if snapshot.selected_window.is_none() {
                snapshot.selected_window = list
                    .iter()
                    .find(|w| {
                        w.process_name
                            .eq_ignore_ascii_case(&snapshot.config.preferred_process)
                    })
                    .cloned();
            }
            snapshot.available_windows = list;
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("已刷新桌面候选窗口 {} 个", snapshot.available_windows.len()),
            );
            Ok(())
        }
        CoreCommand::SelectWindow { hwnd } => {
            ensure_task_inactive(snapshot)?;
            {
                let mut cap_guard = capturer.lock().unwrap();
                close_capturer(&mut cap_guard, core);
            }
            snapshot.selected_window = hwnd.and_then(|id| {
                snapshot
                    .available_windows
                    .iter()
                    .find(|w| w.hwnd == id)
                    .cloned()
            });
            if let Some(w) = &snapshot.selected_window {
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    format!("已绑定窗口: {} ({}x{})", w.title, w.width, w.height),
                );
            } else {
                snapshot.capturer_active = false;
            }
            Ok(())
        }
        CoreCommand::SetCapturerActive(enabled) => {
            if enabled {
                if snapshot.selected_window.is_none() {
                    let pref = snapshot.config.preferred_process.clone();
                    let list =
                        tokio::task::spawn_blocking(move || enumerate_candidate_windows(&pref))
                            .await
                            .map_err(|e| e.to_string())?;
                    snapshot.selected_window = list
                        .iter()
                        .find(|w| {
                            w.process_name
                                .eq_ignore_ascii_case(&snapshot.config.preferred_process)
                        })
                        .cloned();
                    snapshot.available_windows = list;
                }
                let Some(win) = &snapshot.selected_window else {
                    return Err("未找到目标游戏窗口，请先启动游戏或手动选择窗口".to_string());
                };
                snapshot.capturer_active = true;
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    format!("截图器已启动 -> {} ({}x{})", win.title, win.width, win.height),
                );
            } else {
                snapshot.capturer_active = false;
                let mut cap_guard = capturer.lock().unwrap();
                release_idle_capturer(snapshot, &mut cap_guard, core);
                core.emit_log(LogLevel::Info, "Capture", "截图器已停止");
            }
            Ok(())
        }
        CoreCommand::SetCaptureMode(mode) => {
            ensure_task_inactive(snapshot)?;
            {
                let mut cap_guard = capturer.lock().unwrap();
                close_capturer(&mut cap_guard, core);
            }
            snapshot.config.capture_mode = mode;
            core.emit_log(
                LogLevel::Info,
                "Capture",
                format!("切换截图后端 -> {}", mode.label()),
            );
            Ok(())
        }
        CoreCommand::SetPreviewEnabled(enabled) => {
            if enabled && snapshot.selected_window.is_none() {
                return Err("请先在「抓图预览」中选择一个目标窗口".to_string());
            }
            snapshot.preview_enabled = enabled;
            if !enabled {
                let mut cap_guard = capturer.lock().unwrap();
                release_idle_capturer(snapshot, &mut cap_guard, core);
            }
            if !snapshot.task_state.is_task_active() {
                snapshot.task_state = if enabled {
                    TaskState::Previewing
                } else {
                    TaskState::Idle
                };
            }
            Ok(())
        }
        CoreCommand::SetCaptureNoRender(enabled) => {
            snapshot.config.capture_only_no_render = enabled;
            if enabled {
                core.clear_preview();
                core.emit_log(
                    LogLevel::Info,
                    "Capture",
                    "已开启「只捕获不渲染」：跳过 BGRA->RGBA 缩放、纹理上传与预览绘制",
                );
            } else {
                core.emit_log(LogLevel::Info, "Capture", "已恢复实时预览画面渲染");
            }
            Ok(())
        }
        CoreCommand::SetPreviewFps(fps) => {
            snapshot.config.preview_fps = fps.clamp(1, 60);
            let mut cap_guard = capturer.lock().unwrap();
            crate::capture_host::sync_capturer_interval(snapshot, &mut cap_guard, core);
            Ok(())
        }
        CoreCommand::CaptureSingleFrame => {
            ensure_task_inactive(snapshot)?;
            let mut cap_guard = capturer.lock().unwrap();
            let res = capture_once(snapshot, &mut cap_guard, pool, frame_seq, pace, core);
            release_idle_capturer(snapshot, &mut cap_guard, core);
            res
        }
        CoreCommand::StartFrameRecording(path) => {
            ensure_task_inactive(snapshot)?;
            trigger_runtime.start_recording(path)
        }
        CoreCommand::StopFrameRecording => {
            ensure_task_inactive(snapshot)?;
            trigger_runtime.stop_recording()
        }
        CoreCommand::StartFrameReplay(path) => {
            ensure_task_inactive(snapshot)?;
            trigger_runtime.set_replay(path)
        }
        CoreCommand::StopFrameReplay => {
            trigger_runtime.clear_replay();
            Ok(())
        }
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
        CoreCommand::ProbeMiniMapCv => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_minimap,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[小地图测试] pos=({:?}, {:?}) cam={:?} char={:?}",
                    res.game_x, res.game_y, res.camera_angle, res.character_angle
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeBigMapSift => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_bigmap_sift,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[大地图 SIFT 测试] pos=({:?}, {:?}) {} elapsed={:.1}ms",
                    res.game_x,
                    res.game_y,
                    res.source_label,
                    res.elapsed_ms.unwrap_or(0.0)
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeOcrScreen => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_ocr,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "OCR",
                format!(
                    "[PaddleOCR] {} 耗时 {:.1}ms",
                    res.source_label,
                    res.elapsed_ms.unwrap_or(0.0)
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeWeaponDetails => {
            let res = run_weapon_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[武器详情只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeTalentDetails => {
            let res = run_talent_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[天赋详情只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeCharacterAttributes => {
            let res =
                run_character_attribute_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core)
                    .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[角色属性只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeRewardResultCards => {
            let res =
                run_reward_result_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[奖励结果页只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeExpeditionStatus => {
            let res = run_expedition_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[派遣页面只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeMining => {
            let res = run_mining_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[自动采矿只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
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
        CoreCommand::StartBasicPathing => start_basic_pathing_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartAutoCook => start_auto_cook_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::ClaimCurrentPageRewards => start_reward_claim_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            RewardClaimMode::CurrentPage,
        ),
        CoreCommand::ClaimVisiblePageRewards => start_reward_claim_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            RewardClaimMode::VisiblePageContinuous,
        ),
        CoreCommand::StartOneKeyExpedition => start_one_key_expedition_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::OpenCurrentChest => start_open_current_chest_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartAutoWood { verify_gain } => start_auto_wood_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            verify_gain,
        ),
        CoreCommand::StartArtifactSalvagePreview => start_artifact_salvage_preview_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
        CoreCommand::StartFishing { dry_run } => start_fishing_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            dry_run,
        ),
        CoreCommand::StartContinuousFishing { dry_run } => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            snapshot.config.task_limits.validate()?;
            let task_config = FishingConfig {
                total_timeout_ms: snapshot.config.task_limits.fishing_total_timeout_ms,
            };
            task_config.validate().map_err(|error| error.to_string())?;
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let mut host_args = FishingHost {
                task_id,
                hwnd: win.hwnd,
                mode: snapshot.config.capture_mode,
                cancel: cancel.clone(),
                capturer: capturer.clone(),
                pool: pool.clone(),
                cv_ocr: cv_ocr.clone(),
                events_tx: pathing_tx.clone(),
                pauses: trigger_runtime.task_pauses(),
            };
            trigger_runtime.set_task_mode(true);
            let tx = pathing_tx.clone();
            let join = std::thread::Builder::new()
                .name("bgi-continuous-fishing".into())
                .spawn(move || {
                    let result = host_args.run_continuous_fishing(dry_run, task_config, 20);
                    let _ = tx.send(PathingEvent::Finished { task_id, result });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, !dry_run,
            ));
            snapshot.task_state = TaskState::Fishing {
                task_id,
                task_name: "连续自动钓鱼".to_string(),
            };
            core.emit_log(LogLevel::Info, "AutoFishing", "已启动连续自动钓鱼循环（上限 20 竿）");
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
        CoreCommand::StartAutoDomain(cfg) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            snapshot.config.auto_domain = cfg.clone();
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let mut host = CorePathingHost {
                task_id,
                hwnd: win.hwnd,
                process_name: win.process_name.clone(),
                restore_focus_on_lost: snapshot.config.restore_focus_on_lost,
                mode: snapshot.config.capture_mode,
                cancel: cancel.clone(),
                capturer: capturer.clone(),
                pool: pool.clone(),
                cv_ocr: cv_ocr.clone(),
                events_tx: pathing_tx.clone(),
                current_index: None,
                pauses: trigger_runtime.task_pauses(),
                held_keys: Default::default(),
                right_mouse_held: false,
                mining_limits: crate::mining_host::MiningActionLimits::from(
                    &snapshot.config.task_limits,
                ),
                combat_vision: crate::combat_vision::CombatVisionState::new(
                    snapshot.config.enable_e_skill_classify,
                ),
            };
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let tx = pathing_tx.clone();
            trigger_runtime.set_task_mode(true);
            let task_cfg = cfg.clone();
            let fight_cfg = snapshot.config.auto_fight.clone();
            let join = std::thread::Builder::new()
                .name("bgi-auto-domain".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = crate::domain_leyline::run_auto_domain_with_fight_cfg(
                        &mut host,
                        &assets_dir,
                        &task_cfg,
                        &fight_cfg,
                    );
                    bgi_input::release_all_keys();
                    let (outcome, runs_completed, failure) = match res {
                        Ok(n) => (TaskOutcome::Success, n, None),
                        Err(e) if e.contains("取消") => (TaskOutcome::Cancelled, 0, Some(e)),
                        Err(e) => (TaskOutcome::Failed, 0, Some(e)),
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: "自动秘境".into(),
                        outcome,
                        runs_completed,
                        runs_requested: task_cfg.rounds.max(1),
                        current_index: None,
                        total_points: task_cfg.rounds.max(1) as usize,
                        failure,
                        stage: "auto_domain".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: format!(
                    "自动秘境：{}",
                    if cfg.domain_name.is_empty() {
                        "当前秘境"
                    } else {
                        &cfg.domain_name
                    }
                ),
            };
            Ok(())
        }
        CoreCommand::StartAutoLeyLineOutcrop(cfg) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            snapshot.config.auto_ley_line = cfg.clone();
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let mut host = CorePathingHost {
                task_id,
                hwnd: win.hwnd,
                process_name: win.process_name.clone(),
                restore_focus_on_lost: snapshot.config.restore_focus_on_lost,
                mode: snapshot.config.capture_mode,
                cancel: cancel.clone(),
                capturer: capturer.clone(),
                pool: pool.clone(),
                cv_ocr: cv_ocr.clone(),
                events_tx: pathing_tx.clone(),
                current_index: None,
                pauses: trigger_runtime.task_pauses(),
                held_keys: Default::default(),
                right_mouse_held: false,
                mining_limits: crate::mining_host::MiningActionLimits::from(
                    &snapshot.config.task_limits,
                ),
                combat_vision: crate::combat_vision::CombatVisionState::new(
                    snapshot.config.enable_e_skill_classify,
                ),
            };
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let tx = pathing_tx.clone();
            trigger_runtime.set_task_mode(true);
            let task_cfg = cfg.clone();
            let join = std::thread::Builder::new()
                .name("bgi-ley-line".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = crate::domain_leyline::run_auto_ley_line(&mut host, &assets_dir, &task_cfg);
                    bgi_input::release_all_keys();
                    let (outcome, runs_completed, failure) = match res {
                        Ok(n) => (TaskOutcome::Success, n, None),
                        Err(e) if e.contains("取消") => (TaskOutcome::Cancelled, 0, Some(e)),
                        Err(e) => (TaskOutcome::Failed, 0, Some(e)),
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: "自动地脉花".into(),
                        outcome,
                        runs_completed,
                        runs_requested: task_cfg.count.max(1),
                        current_index: None,
                        total_points: task_cfg.count.max(1) as usize,
                        failure,
                        stage: "auto_ley_line".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: format!("自动地脉花：{} ({})", cfg.country, cfg.ley_line_type),
            };
            Ok(())
        }
        CoreCommand::RunQuickEnhanceArtifact => {
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let hwnd = win.hwnd;
            let delay = snapshot.config.macro_cfg.enhance_wait_delay_ms;
            let log_pub = core.log_publisher();
            tokio::task::spawn_blocking(move || {
                crate::quick_tasks::run_quick_enhance_artifact(hwnd, delay, &log_pub)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        CoreCommand::RunTurnAroundMacro => {
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let hwnd = win.hwnd;
            let dx = snapshot.config.macro_cfg.turn_around_mouse_dx;
            tokio::task::spawn_blocking(move || {
                crate::quick_tasks::run_turn_around_macro(hwnd, dx)
            })
            .await
            .map_err(|e| e.to_string())?
        }
        cmd @ (CoreCommand::StartQuickSereniteaPot
        | CoreCommand::StartQuickBuy
        | CoreCommand::StartQuickForge
        | CoreCommand::StartArtifactSalvageExecute { .. }) => {
            if active_pathing.is_some() || snapshot.task_state.is_task_active() {
                return Err("已有任务正在执行或停止".into());
            }
            let Some(win) = &snapshot.selected_window else {
                return Err("请先选择目标游戏窗口".into());
            };
            let task_id = allocate_task_id(next_task_id);
            let cancel = Arc::new(AtomicBool::new(false));
            let hwnd = win.hwnd;
            let mode = snapshot.config.capture_mode;
            let cap = capturer.clone();
            let p = pool.clone();
            let cv = cv_ocr.clone();
            let tx = pathing_tx.clone();
            let log_pub = core.log_publisher();
            let cancel_worker = cancel.clone();
            let task_name = match &cmd {
                CoreCommand::StartQuickSereniteaPot => "一键进出尘歌壶",
                CoreCommand::StartQuickBuy => "快速购买/兑换",
                CoreCommand::StartQuickForge => "铁匠台快速领取/锻造",
                CoreCommand::StartArtifactSalvageExecute { .. } => "圣遗物快速自动分解",
                _ => "快捷任务",
            }
            .to_string();
            let task_name_worker = task_name.clone();
            trigger_runtime.set_task_mode(true);
            let join = std::thread::Builder::new()
                .name("bgi-quick-task".into())
                .spawn(move || {
                    let started = Instant::now();
                    let res = match cmd {
                        CoreCommand::StartQuickSereniteaPot => {
                            crate::quick_tasks::run_quick_serenitea_pot(
                                hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                            )
                        }
                        CoreCommand::StartQuickBuy => crate::quick_tasks::run_quick_buy(
                            hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                        ),
                        CoreCommand::StartQuickForge => crate::quick_tasks::run_quick_forge(
                            hwnd, mode, &cap, &p, &cv, &cancel_worker, &log_pub,
                        ),
                        CoreCommand::StartArtifactSalvageExecute { max_star } => {
                            crate::quick_tasks::run_artifact_salvage_execute(
                                hwnd,
                                mode,
                                &cap,
                                &p,
                                &cv,
                                &cancel_worker,
                                max_star,
                                &log_pub,
                            )
                        }
                        _ => Ok(()),
                    };
                    let outcome = match &res {
                        Ok(()) => TaskOutcome::Success,
                        Err(e) if e.contains("取消") => TaskOutcome::Cancelled,
                        Err(_) => TaskOutcome::Failed,
                    };
                    let report = TaskReport {
                        task_id,
                        task_name: task_name_worker,
                        outcome,
                        runs_completed: if res.is_ok() { 1 } else { 0 },
                        runs_requested: 1,
                        current_index: None,
                        total_points: 1,
                        failure: res.err(),
                        stage: "quick_task".into(),
                        elapsed_ms: started.elapsed().as_millis() as u64,
                    };
                    let _ = tx.send(PathingEvent::Finished {
                        task_id,
                        result: Ok(report),
                    });
                })
                .map_err(|e| e.to_string())?;
            *active_pathing = Some(ActiveTask::with_input_policy(
                task_id, cancel, join, true,
            ));
            snapshot.task_state = TaskState::Fighting {
                task_id,
                task_name: task_name.clone(),
            };
            core.emit_log(LogLevel::Info, "QuickTask", format!("已启动：{task_name}"));
            Ok(())
        }
        CoreCommand::StartMining => start_mining_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
        ),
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
        CoreCommand::StartAutoFight {
            strategy,
            timeout_secs,
        } => start_auto_fight_task(
            snapshot,
            capturer,
            pool,
            cv_ocr,
            trigger_runtime,
            active_pathing,
            next_task_id,
            pathing_tx,
            core,
            strategy,
            timeout_secs,
        ),
        CoreCommand::StopPathing => {
            stop_and_join_active_pathing(snapshot, active_pathing, core, "已请求停止当前任务")
                .await?;
            trigger_runtime.set_task_mode(false);
            let mut cap_guard = capturer.lock().unwrap();
            release_idle_capturer(snapshot, &mut cap_guard, core);
            Ok(())
        }
        CoreCommand::EmergencyStop => {
            snapshot.preview_enabled = false;
            snapshot.capturer_active = false;
            stop_and_join_active_pathing(
                snapshot,
                active_pathing,
                core,
                "急停中断正在执行的寻路任务",
            )
            .await?;
            trigger_runtime.set_task_mode(false);
            {
                let mut cap_guard = capturer.lock().unwrap();
                close_capturer(&mut cap_guard, core);
            }
            tokio::task::spawn_blocking(bgi_input::release_all_keys)
                .await
                .map_err(|e| e.to_string())?;
            core.emit_log(LogLevel::Warn, "Core", "已执行急停并释放所有键盘/鼠标按键");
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
        CoreCommand::StartAutoMusicGame(cfg) => {
            snapshot.config.auto_music = cfg.clone();
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-music",
                "自动音游",
                "auto_music",
                1,
                move |host| {
                    crate::daily_suite::run_auto_music_game(host, &cfg)?;
                    Ok(1)
                },
            )
        }
        CoreCommand::SetAutoBossConfig(cfg) => {
            snapshot.config.auto_boss = cfg;
            core.emit_log(LogLevel::Info, "AutoBoss", "已保存自动首领讨伐配置");
            Ok(())
        }
        CoreCommand::StartAutoBoss(cfg) => {
            snapshot.config.auto_boss = cfg.clone();
            let assets_dir = PathBuf::from(&snapshot.config.assets_dir);
            let rounds = if cfg.specify_run_count {
                cfg.rounds.max(1)
            } else {
                20
            };
            let title = format!("首领讨伐：{}", cfg.boss_name);
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-boss",
                &title,
                "auto_boss",
                rounds,
                move |host| crate::daily_suite::run_auto_boss(host, &assets_dir, &cfg),
            )
        }
        CoreCommand::SetAutoStygianConfig(cfg) => {
            snapshot.config.auto_stygian = cfg;
            core.emit_log(LogLevel::Info, "AutoStygian", "已保存幽境危战配置");
            Ok(())
        }
        CoreCommand::StartAutoStygian(cfg) => {
            snapshot.config.auto_stygian = cfg.clone();
            let rounds = cfg.rounds.max(1);
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-auto-stygian",
                "幽境危战",
                "auto_stygian",
                rounds,
                move |host| crate::daily_suite::run_auto_stygian(host, &cfg),
            )
        }
        CoreCommand::SetUseRedeemCodeConfig(cfg) => {
            snapshot.config.redeem_codes = cfg;
            core.emit_log(LogLevel::Info, "UseRedeemCode", "已保存兑换码列表");
            Ok(())
        }
        CoreCommand::StartUseRedeemCode(cfg) => {
            snapshot.config.redeem_codes = cfg.clone();
            let total = crate::daily_suite::parse_redeem_codes(&cfg.codes_text)
                .len()
                .max(1) as u32;
            spawn_host_task(
                snapshot,
                capturer,
                pool,
                cv_ocr,
                trigger_runtime,
                active_pathing,
                next_task_id,
                pathing_tx,
                "bgi-redeem-code",
                "批量使用兑换码",
                "use_redeem_code",
                total,
                move |host| crate::daily_suite::run_use_redeem_code(host, &cfg),
            )
        }
        CoreCommand::SetOneDragonConfig(cfg) => {
            snapshot.config.one_dragon = cfg;
            core.emit_log(LogLevel::Info, "OneDragon", "已保存一条龙编排配置");
            Ok(())
        }
        CoreCommand::ProbeCharacterProfile => {
            let mut details = Vec::new();
            if let Ok(attr) =
                run_character_attribute_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = attr.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("属性: {txt}"));
            }
            if let Ok(wep) =
                run_weapon_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = wep.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("武器: {txt}"));
            }
            if let Ok(tal) =
                run_talent_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = tal.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("天赋: {txt}"));
            }
            let summary = if details.is_empty() {
                "当前画面未识别到角色属性/武器/天赋信息（请打开角色界面后重试）".to_string()
            } else {
                details.join(" | ")
            };
            snapshot.last_character_profile = Some(bgi_control::CharacterProfileSnapshot {
                captured_at: format!("{:?}", std::time::SystemTime::now()),
                summary: summary.clone(),
                details,
            });
            core.emit_log(LogLevel::Info, "CharacterDev", summary);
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
        // 配置组 / JS / KeyMouse 命令由 core 主循环在调用本函数前拦截处理。
        CoreCommand::RefreshScriptGroups
        | CoreCommand::StartScriptGroup { .. }
        | CoreCommand::StopScriptGroup
        | CoreCommand::CreateScriptGroup { .. }
        | CoreCommand::DeleteScriptGroup { .. }
        | CoreCommand::RenameScriptGroup { .. }
        | CoreCommand::DuplicateScriptGroup { .. }
        | CoreCommand::AddScriptGroupProject { .. }
        | CoreCommand::BatchAddScriptGroupProjects { .. }
        | CoreCommand::ToggleScriptGroupProject { .. }
        | CoreCommand::MoveScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupProject { .. }
        | CoreCommand::UpdateScriptGroupOptions { .. }
        | CoreCommand::RemoveScriptGroupProject { .. }
        | CoreCommand::BrowsePathingDir
        | CoreCommand::OpenPathingDir
        | CoreCommand::BrowseImportPathingFiles
        | CoreCommand::ImportPathingFiles { .. }
        | CoreCommand::RefreshJsScripts
        | CoreCommand::OpenJsScriptDir
        | CoreCommand::BrowseImportJsScriptDir
        | CoreCommand::ImportJsScriptDirs { .. }
        | CoreCommand::SaveJsStandaloneSettings { .. }
        | CoreCommand::StartJsScript { .. }
        | CoreCommand::StopActiveScript
        | CoreCommand::StartKeyMouseScript { .. }
        | CoreCommand::StartKeyMouseRecording
        | CoreCommand::StopKeyMouseRecording { .. }
        | CoreCommand::StartOneDragon(_)
        | CoreCommand::SetScriptRepoConfig(_)
        | CoreCommand::UpdateScriptRepo
        | CoreCommand::BrowseImportRepoZip
        | CoreCommand::ImportRepoZip { .. }
        | CoreCommand::ResetScriptRepo
        | CoreCommand::SubscribeRepoPaths { .. }
        | CoreCommand::UnsubscribeRepoPaths { .. }
        | CoreCommand::UpdateAllSubscribedScripts
        | CoreCommand::ImportSubscriptionUri { .. }
        | CoreCommand::OpenReposDir => Ok(()),
    }
}
