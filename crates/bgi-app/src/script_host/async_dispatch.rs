#[allow(unused_imports)]
use super::*;

impl CoreHostKernel {
    pub(super) fn async_call_impl(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        let name = canonical_method(method);
        if self.cancel.load(Ordering::Acquire) {
            return Box::pin(async { Err(HostError::Cancelled) });
        }
        if let Some(routed) = self.router.dispatch_async(&name, args.clone()) {
            return routed;
        }
        let method_owned = method.to_string();
        let cancel = self.cancel.clone();
        let cts_tokens = self.cts_tokens.clone();
        let project_dir = self.project_dir.clone();
        let runtime = self.runtime.clone();
        let log_pub = self.log_pub.clone();
        let next_task_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let notification_cfg = self.notification_cfg.lock().unwrap().clone();
        let allowed_urls = self.http_allowed_urls.clone();
        Box::pin(async move {
            if cancel.load(Ordering::Acquire) {
                return Err(HostError::Cancelled);
            }
            let res: Result<HostValue, HostError> = match name.as_str() {
                "sleep" => {
                    let ms = Self::arg_u64(args.as_slice(), 0)?;
                    let started = tokio::time::Instant::now();
                    let total = Duration::from_millis(ms);
                    // C# TaskControl.Sleep/Delay 边界的"当前焦点不是原神"检查：
                    // 失焦时软暂停等用户切回（或按配置自动激活），不把输入打进别的窗口。
                    if let Some(runtime) = runtime.as_ref() {
                        Self::ensure_game_focus(runtime, &log_pub, &cancel).await?;
                    }
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Err(HostError::Cancelled);
                        }
                        let remaining = total.saturating_sub(started.elapsed());
                        if remaining.is_zero() {
                            return Ok(Value::Null);
                        }
                        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
                    }
                }
                "file.readText" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let text = tokio::fs::read_to_string(&path)
                        .await
                        .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                    Ok(Value::String(text))
                }
                "file.writeText" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let text = Self::arg_str(args.as_slice(), 1)?;
                    if let Some(parent) = path.parent() {
                        tokio::fs::create_dir_all(parent)
                            .await
                            .map_err(|e| HostError::Io(e.to_string()))?;
                    }
                    tokio::fs::write(&path, text)
                        .await
                        .map_err(|e| HostError::Io(format!("写入失败 {}: {e}", path.display())))?;
                    Ok(Value::Bool(true))
                }
                "genshin.uid" => {
                    let runtime = required_runtime(runtime)?;
                    let uid = run_blocking(move || Self::read_uid(runtime, cancel)).await?;
                    Ok(json!(uid))
                }
                "genshin.setBigMapZoomLevel" => {
                    let level = Self::arg_f64(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::set_big_map_zoom_level(runtime, cancel, level))
                        .await?;
                    Ok(Value::Null)
                }
                "genshin.clickMapPoint" => {
                    let x = Self::arg_f64(args.as_slice(), 0)?;
                    let y = Self::arg_f64(args.as_slice(), 1)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::click_map_point(runtime, cancel, x, y)).await?;
                    Ok(Value::Null)
                }
                "genshin.claimEncounterPointsRewards" => {
                    log_pub.emit(
                        LogLevel::Info,
                        "Script",
                        "genshin.claimEncounterPointsRewards: 当前版本跳过历练点领奖并继续",
                    );
                    Ok(Value::Null)
                }
                "genshin.returnMainUi" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::return_main_ui(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.tpToStatueOfTheSeven" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::tp_to_statue(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.tp" | "genshin.tpDryRun" => {
                    let dry_run = name == "genshin.tpDryRun";
                    let x = Self::arg_f64(args.as_slice(), 0)?;
                    let y = Self::arg_f64(args.as_slice(), 1)?;
                    let map_name = args
                        .get(3)
                        .and_then(Value::as_str)
                        .or_else(|| args.get(2).and_then(Value::as_str))
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Teyvat")
                        .to_string();
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        let mut host = runtime.pathing_host(next_task_id, cancel);
                        bgi_pathing::PathingHost::set_active_map(&mut host, &map_name);
                        let result = if dry_run {
                            TpTask::teleport_dry_run(&mut host, x, y)
                        } else {
                            TpTask::teleport(&mut host, x, y)
                        };
                        bgi_pathing::PathingHost::set_active_map(&mut host, "Teyvat");
                        bgi_input::release_all_keys();
                        let label = if dry_run {
                            "genshin.tpDryRun"
                        } else {
                            "genshin.tp"
                        };
                        result.map_err(|e| HostError::Runtime(label.into(), e))
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "genshin.switchParty" => {
                    let party = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    let switched =
                        run_blocking(move || Self::switch_party(runtime, cancel, party)).await?;
                    Ok(Value::Bool(switched))
                }
                "genshin.relogin" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::relogin(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.wonderlandCycle" => {
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || Self::wonderland_cycle(runtime, cancel)).await?;
                    Ok(Value::Null)
                }
                "genshin.switchCharacter" => {
                    let index = Self::arg_u64(args.as_slice(), 0)?;
                    if !(1..=4).contains(&index) {
                        return Err(HostError::InvalidArgs(
                            "index".into(),
                            "角色序号必须为 1..4".into(),
                        ));
                    }
                    bgi_input::key_tap(0x30 + index as u16, 25);
                    Ok(Value::Null)
                }
                "keyMouseScript.run" => {
                    let json = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || run_key_mouse_task(runtime, cancel, json)).await?;
                    Ok(Value::Null)
                }
                "keyMouseScript.runFile" => {
                    let path = resolve_under(&project_dir, &Self::arg_str(args.as_slice(), 0)?)?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        let json = std::fs::read_to_string(&path)
                            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                        run_key_mouse_task(runtime, cancel, json)
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "dispatcher.runAutoFightTask" => {
                    let param = args.first().cloned().unwrap_or(Value::Null);
                    let strategy = param
                        .get("strategyPath")
                        .or_else(|| param.get("StrategyPath"))
                        .or_else(|| param.get("CombatStrategyPath"))
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let timeout_secs = param
                        .get("timeout")
                        .or_else(|| param.get("Timeout"))
                        .and_then(Value::as_u64)
                        .unwrap_or(120);
                    let cts_flag = args
                        .get(1)
                        .and_then(|v| v.get("$ctsId"))
                        .and_then(Value::as_u64)
                        .and_then(|id| cts_tokens.lock().unwrap().get(&id).cloned());
                    let (effective_cancel, watcher_done) = link_cts_cancel(cancel, cts_flag);
                    let runtime = required_runtime(runtime)?;
                    let fight_res = run_blocking(move || {
                        bgi_input::focus_window(runtime.hwnd);
                        let mut host = runtime.pathing_host(next_task_id, effective_cancel);
                        let res = crate::fight_host::run_standalone_fight(
                            &mut host,
                            &strategy,
                            timeout_secs,
                        )
                        .map_err(|e| HostError::Runtime("dispatcher.runAutoFightTask".into(), e));
                        bgi_input::release_all_keys();
                        res
                    })
                    .await;
                    watcher_done.store(true, Ordering::Release);
                    fight_res?;
                    Ok(Value::Null)
                }
                "dispatcher.runCombatScript" => {
                    let script = Self::arg_str(args.as_slice(), 0)?;
                    let avatar = args
                        .get(1)
                        .and_then(Value::as_str)
                        .filter(|name| !name.is_empty())
                        .map(str::to_string);
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        run_combat_task(runtime, cancel, next_task_id, script, avatar)
                    })
                    .await?;
                    Ok(Value::Null)
                }
                "dispatcher.runTask" => {
                    if args.is_empty() || args[0].is_null() {
                        // C# 无参 Dispatcher.RunTask() 为兼容空操作
                        return Ok(Value::Null);
                    }
                    let task_obj = &args[0];
                    let task_name = task_obj
                        .get("name")
                        .or_else(|| task_obj.get("Name"))
                        .and_then(Value::as_str)
                        .or_else(|| task_obj.as_str())
                        .unwrap_or("")
                        .to_string();
                    let cfg_val = task_obj
                        .get("config")
                        .or_else(|| task_obj.get("Config"))
                        .or_else(|| args.get(1))
                        .cloned()
                        .unwrap_or(Value::Null);
                    let runtime = required_runtime(runtime)?;
                    let log_pub_clone = log_pub.clone();
                    match task_name.as_str() {
                        "AutoDomain" => {
                            let cfg = bgi_control::AutoDomainConfig {
                                domain_name: cfg_val
                                    .get("DomainName")
                                    .or_else(|| cfg_val.get("domainName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("DomainRoundNum")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                party_name: cfg_val
                                    .get("PartyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("CombatStrategyPath")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                prefer_condensed: cfg_val
                                    .get("SpecifyResinUse")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                                auto_salvage: cfg_val
                                    .get("AutoArtifactSalvage")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                salvage_max_star: cfg_val
                                    .get("MaxArtifactStar")
                                    .and_then(Value::as_str)
                                    .and_then(|s| s.parse::<u8>().ok())
                                    .unwrap_or(4),
                                sunday_selected_value: cfg_val
                                    .get("SundaySelectedValue")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                ..Default::default()
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::domain_leyline::run_auto_domain(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| HostError::Runtime("SoloTask.AutoDomain".into(), e))?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoLeyLineOutcrop" => {
                            let cfg = bgi_control::AutoLeyLineConfig {
                                country: cfg_val
                                    .get("Country")
                                    .or_else(|| cfg_val.get("country"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("蒙德")
                                    .to_string(),
                                ley_line_type: cfg_val
                                    .get("LeyLineOutcropType")
                                    .or_else(|| cfg_val.get("type"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("启示之花")
                                    .to_string(),
                                count: cfg_val
                                    .get("Count")
                                    .or_else(|| cfg_val.get("count"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                strategy: cfg_val
                                    .get("StrategyName")
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                timeout_secs: 120,
                                prefer_condensed: true,
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::domain_leyline::run_auto_ley_line(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.AutoLeyLineOutcrop".into(), e)
                                })?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoBoss" => {
                            let cfg = bgi_control::AutoBossConfig {
                                boss_name: cfg_val
                                    .get("BossName")
                                    .or_else(|| cfg_val.get("bossName"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("急冻树")
                                    .to_string(),
                                strategy: cfg_val
                                    .get("StrategyName")
                                    .or_else(|| cfg_val.get("CombatStrategyPath"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("RunCount")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                specify_run_count: cfg_val
                                    .get("SpecifyRunCount")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                                return_to_statue_after_each: cfg_val
                                    .get("ReturnToStatueAfterEachRound")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(false),
                                ..Default::default()
                            };
                            run_blocking(move || {
                                let assets_dir = runtime.assets_dir.clone();
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done = crate::daily_suite::run_auto_boss(
                                    &mut host,
                                    &assets_dir,
                                    &cfg,
                                )
                                .map_err(|e| HostError::Runtime("SoloTask.AutoBoss".into(), e))?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoStygianOnslaught" => {
                            let cfg = bgi_control::AutoStygianConfig {
                                strategy: cfg_val
                                    .get("CombatStrategyPath")
                                    .or_else(|| cfg_val.get("strategy"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                rounds: cfg_val
                                    .get("Rounds")
                                    .or_else(|| cfg_val.get("rounds"))
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1) as u32,
                                prefer_condensed: cfg_val
                                    .get("PreferCondensed")
                                    .and_then(Value::as_bool)
                                    .unwrap_or(true),
                            };
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done =
                                    crate::daily_suite::run_auto_stygian(&mut host, &cfg).map_err(
                                        |e| HostError::Runtime("SoloTask.AutoStygian".into(), e),
                                    )?;
                                bgi_input::release_all_keys();
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoMusicGame" => {
                            let cfg = bgi_control::AutoMusicGameConfig::default();
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                crate::daily_suite::run_auto_music_game(&mut host, &cfg).map_err(
                                    |e| HostError::Runtime("SoloTask.AutoMusicGame".into(), e),
                                )?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        "UseRedemptionCode" => {
                            let codes_text = if let Some(s) = cfg_val.as_str() {
                                s.to_string()
                            } else if let Some(arr) = cfg_val.as_array() {
                                arr.iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join("\n")
                            } else {
                                cfg_val
                                    .get("Codes")
                                    .or_else(|| cfg_val.get("codes"))
                                    .and_then(Value::as_str)
                                    .unwrap_or("")
                                    .to_string()
                            };
                            let cfg = bgi_control::UseRedeemCodeConfig { codes_text };
                            run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, cancel);
                                let done =
                                    crate::daily_suite::run_use_redeem_code(&mut host, &cfg)
                                        .map_err(|e| {
                                            HostError::Runtime("SoloTask.UseRedeemCode".into(), e)
                                        })?;
                                Ok(json!(done))
                            })
                            .await
                        }
                        "AutoFight" => {
                            let strategy = cfg_val
                                .get("CombatStrategyPath")
                                .or_else(|| cfg_val.get("strategy"))
                                .and_then(Value::as_str)
                                .map(str::to_string);
                            let cts_flag = args
                                .get(1)
                                .and_then(|v| v.get("$ctsId"))
                                .and_then(Value::as_u64)
                                .and_then(|id| cts_tokens.lock().unwrap().get(&id).cloned());
                            let (effective_cancel, watcher_done) =
                                link_cts_cancel(cancel, cts_flag);
                            let res = run_blocking(move || {
                                let mut host = runtime.pathing_host(next_task_id, effective_cancel);
                                crate::fight_host::run_fight_action(&mut host, strategy.as_deref())
                                    .map_err(|e| {
                                        HostError::Runtime("SoloTask.AutoFight".into(), e)
                                    })?;
                                bgi_input::release_all_keys();
                                Ok(Value::Null)
                            })
                            .await;
                            watcher_done.store(true, Ordering::Release);
                            res
                        }
                        "AutoArtifactSalvage" => {
                            let max_star = cfg_val
                                .get("Star")
                                .or_else(|| cfg_val.get("star"))
                                .and_then(Value::as_u64)
                                .unwrap_or(4)
                                .clamp(1, 4) as u8;
                            run_blocking(move || {
                                crate::quick_tasks::run_artifact_salvage_execute(
                                    runtime.hwnd,
                                    runtime.mode,
                                    &runtime.capturer,
                                    &runtime.pool,
                                    &runtime.cv_ocr,
                                    &cancel,
                                    max_star,
                                    &log_pub_clone,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.AutoArtifactSalvage".into(), e)
                                })?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        "QuickSereniteaPot" => {
                            run_blocking(move || {
                                crate::quick_tasks::run_quick_serenitea_pot(
                                    runtime.hwnd,
                                    runtime.mode,
                                    &runtime.capturer,
                                    &runtime.pool,
                                    &runtime.cv_ocr,
                                    &cancel,
                                    &log_pub_clone,
                                )
                                .map_err(|e| {
                                    HostError::Runtime("SoloTask.QuickSereniteaPot".into(), e)
                                })?;
                                Ok(Value::Null)
                            })
                            .await
                        }
                        other => Err(HostError::Unimplemented(format!("SoloTask.{other}"))),
                    }
                }
                "pathingScript.run" => {
                    let text = Self::arg_str(args.as_slice(), 0)?;
                    let task: PathingTaskFile = serde_json::from_str(&text)
                        .map_err(|e| HostError::InvalidArgs("json".into(), e.to_string()))?;
                    let runtime = required_runtime(runtime)?;
                    run_blocking(move || {
                        Self::run_pathing(
                            runtime,
                            cancel,
                            next_task_id,
                            "JS pathingScript.run".into(),
                            task,
                        )
                    })
                    .await
                }
                "pathingScript.runFile" | "pathingScript.runFileFromUser" => {
                    let raw = Self::arg_str(args.as_slice(), 0)?;
                    let runtime = required_runtime(runtime)?;
                    let path = if name == "pathingScript.runFile" {
                        resolve_under(&project_dir, &raw)?
                    } else {
                        resolve_under(&runtime.pathing_dir, &raw)?
                    };
                    run_blocking(move || {
                        let (_, task) = bgi_pathing::load_path_file(&path)
                            .map_err(|e| HostError::Io(format!("{}: {e}", path.display())))?;
                        let task_name = path.display().to_string();
                        Self::run_pathing(runtime, cancel, next_task_id, task_name, task)
                    })
                    .await
                }
                "dispatcher.waitCancelled" => {
                    while !cancel.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    Ok(Value::Null)
                }
                "htmlMask.receive" => {
                    let id = Self::arg_str(args.as_slice(), 0)?;
                    let timeout_ms = args.get(1).and_then(Value::as_u64).unwrap_or(0);
                    let msg = crate::html_mask_host::receive_from_html(&id, timeout_ms, &cancel).await;
                    Ok(match msg {
                        Some(s) => Value::String(s),
                        None => Value::Null,
                    })
                }
                "htmlMask.request" => {
                    let id = Self::arg_str(args.as_slice(), 0)?;
                    let url = Self::arg_str(args.as_slice(), 1)?;
                    let data = args
                        .get(2)
                        .and_then(Value::as_str)
                        .unwrap_or("{}")
                        .to_string();
                    let timeout_ms = args.get(3).and_then(Value::as_u64).unwrap_or(30_000);
                    let res = crate::html_mask_host::request_html(
                        &id,
                        &url,
                        &data,
                        timeout_ms,
                        &cancel,
                    )
                    .await
                    .map_err(|e| HostError::Runtime("htmlMask.request".into(), e))?;
                    Ok(match res {
                        Some(s) => Value::String(s),
                        None => Value::Null,
                    })
                }
                "keyMouseHook.waitKey" => {
                    const POLL_KEYS: &[(i32, &str)] = &[
                        (0xC0, "Oem3"),
                        (0x1B, "Escape"),
                        (0x0D, "Return"),
                        (0x70, "F1"),
                        (0x71, "F2"),
                        (0x72, "F3"),
                        (0x73, "F4"),
                        (0x74, "F5"),
                        (0x75, "F6"),
                        (0x76, "F7"),
                        (0x77, "F8"),
                        (0x78, "F9"),
                        (0x79, "F10"),
                        (0x7A, "F11"),
                        (0x7B, "F12"),
                    ];
                    let prev_mask = args.get(0).and_then(Value::as_u64).unwrap_or(0) as u32;
                    loop {
                        if cancel.load(Ordering::Acquire) {
                            return Ok(Value::Null);
                        }
                        let mut cur_mask = 0u32;
                        let mut down = Vec::new();
                        let mut up = Vec::new();
                        for (idx, &(vk, name)) in POLL_KEYS.iter().enumerate() {
                            let bit = 1u32 << idx;
                            let is_down = unsafe {
                                windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(vk)
                            } < 0;
                            if is_down {
                                cur_mask |= bit;
                            }
                            let was_down = (prev_mask & bit) != 0;
                            if is_down && !was_down {
                                down.push(name);
                            } else if !is_down && was_down {
                                up.push(name);
                            }
                        }
                        if !down.is_empty() || !up.is_empty() {
                            return Ok(json!({
                                "mask": cur_mask,
                                "down": down,
                                "up": up,
                            }));
                        }
                        tokio::time::sleep(Duration::from_millis(40)).await;
                    }
                }
                "http.request" => {
                    let method = Self::arg_str(args.as_slice(), 0)?;
                    let url = Self::arg_str(args.as_slice(), 1)?;
                    check_js_http_permission(&url, &notification_cfg, &allowed_urls)?;
                    let body = args.get(2).and_then(Value::as_str).map(str::to_string);
                    let headers_json = args.get(3).and_then(Value::as_str).map(str::to_string);
                    let mut headers = BTreeMap::new();
                    if let Some(raw) = headers_json.as_deref()
                        && !raw.trim().is_empty()
                    {
                        let parsed: BTreeMap<String, Value> = serde_json::from_str(raw)
                            .map_err(|_| HostError::InvalidArgs("headersJson".into(), "Headers JSON 格式错误".into()))?;
                        for (k, v) in parsed {
                            let val = v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string());
                            headers.insert(k, val);
                        }
                    }
                    let resp = tokio::task::spawn_blocking(move || {
                        crate::http_client::send_request(&method, &url, body.as_deref(), &headers, 20_000)
                    })
                    .await
                    .map_err(|e| HostError::Runtime("http".into(), e.to_string()))?
                    .map_err(|e| HostError::Runtime("http".into(), e))?;
                    Ok(json!({
                        "status_code": resp.status_code,
                        "headers": resp.headers,
                        "body": resp.body,
                    }))
                }
                _ => Err(HostError::Unimplemented(method_owned)),
            };
            // 无论 JS 是否 try/catch 吞掉异常，宿主层失败（非取消）均保留原始原因到日志。
            if let Err(ref err) = res
                && !matches!(err, HostError::Cancelled)
            {
                log_pub.emit(
                    LogLevel::Warn,
                    "ScriptHost",
                    format!("宿主调用 {name} 失败: {err}"),
                );
            }
            res
        })
    }
}
