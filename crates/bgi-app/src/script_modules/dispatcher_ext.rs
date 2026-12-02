//! `dispatcher` 扩展宿主模块：桥接自动秘境、自动讨伐首领、自动地脉花、幽境危战与拾取记录查询。
//!
//! 严格对齐 C# `Dependence/Dispatcher.cs`，底层复用 `domain_leyline` 与 `daily_suite` 真实执行器。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bgi_control::{AutoBossConfig, AutoDomainConfig, AutoLeyLineConfig, AutoStygianConfig};
use bgi_script::{HostError, HostFuture, HostModule, HostValue, MethodSpec};
use serde_json::{Value, json};

use crate::script_host::ScriptHostRuntime;

pub(crate) struct DispatcherExtModule {
    runtime: Option<Arc<ScriptHostRuntime>>,
    cancel: Arc<AtomicBool>,
    next_handle: Arc<AtomicU64>,
    cts_tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
}

impl DispatcherExtModule {
    pub(crate) fn new(
        runtime: Option<Arc<ScriptHostRuntime>>,
        cancel: Arc<AtomicBool>,
        next_handle: Arc<AtomicU64>,
        cts_tokens: Arc<Mutex<HashMap<u64, Arc<AtomicBool>>>>,
    ) -> Self {
        Self {
            runtime,
            cancel,
            next_handle,
            cts_tokens,
        }
    }
}

const METHODS: &[MethodSpec] = &[
    MethodSpec::sync("getPickRecords"),
    MethodSpec::async_("runAutoDomainTask"),
    MethodSpec::async_("runAutoBossTask"),
    MethodSpec::async_("runAutoLeyLineOutcropTask"),
    MethodSpec::async_("runAutoStygianOnslaughtTask"),
    MethodSpec::async_("runCountInventoryItemTask"),
];

impl HostModule for DispatcherExtModule {
    fn namespace(&self) -> &'static str {
        "dispatcher"
    }

    fn methods(&self) -> &'static [MethodSpec] {
        METHODS
    }

    fn call_sync(&self, method: &str, _args: Vec<HostValue>) -> Result<HostValue, HostError> {
        match method {
            // 返回近期拾取记录列表（尚无跨任务全局拾取日志表时返回空数组，避免脚本抛未实现异常）。
            "getPickRecords" => Ok(Value::Array(Vec::new())),
            _ => Err(HostError::Unimplemented(format!("dispatcher.{method}"))),
        }
    }

    fn call_async(&self, method: &str, args: Vec<HostValue>) -> HostFuture {
        let runtime = self.runtime.clone();
        let cancel = self.cancel.clone();
        let cts_tokens = self.cts_tokens.clone();
        let task_id = self.next_handle.fetch_add(1, Ordering::Relaxed);
        let method = method.to_string();
        Box::pin(async move {
            let Some(runtime) = runtime else {
                return Err(HostError::Runtime(
                    format!("dispatcher.{method}"),
                    "未绑定游戏运行环境".into(),
                ));
            };
            let param = args.first().cloned().unwrap_or(Value::Null);
            let cts_flag = args
                .get(1)
                .and_then(|v| v.get("$ctsId"))
                .and_then(Value::as_u64)
                .and_then(|id| cts_tokens.lock().unwrap().get(&id).cloned());
            let (effective_cancel, watcher_done) = link_cancel(cancel, cts_flag);

            let res = match method.as_str() {
                "runAutoDomainTask" => {
                    let mut cfg = crate::config_store::load_config(&crate::config_store::config_path())
                        .map(|c| c.auto_domain)
                        .unwrap_or_default();
                    apply_domain_param(&mut cfg, &param);
                    tokio::task::spawn_blocking(move || {
                        let mut host = runtime.pathing_host(task_id, effective_cancel);
                        let done = crate::domain_leyline::run_auto_domain(
                            &mut host,
                            &runtime.assets_dir,
                            &cfg,
                        )
                        .map_err(|e| HostError::Runtime("dispatcher.runAutoDomainTask".into(), e))?;
                        bgi_input::release_all_keys();
                        Ok(json!({ "completedRounds": done }))
                    })
                    .await
                    .map_err(|e| HostError::Runtime("dispatcher.runAutoDomainTask".into(), e.to_string()))?
                }
                "runAutoBossTask" => {
                    let mut cfg = crate::config_store::load_config(&crate::config_store::config_path())
                        .map(|c| c.auto_boss)
                        .unwrap_or_default();
                    apply_boss_param(&mut cfg, &param);
                    tokio::task::spawn_blocking(move || {
                        let mut host = runtime.pathing_host(task_id, effective_cancel);
                        let done = crate::daily_suite::run_auto_boss(
                            &mut host,
                            &runtime.assets_dir,
                            &cfg,
                        )
                        .map_err(|e| HostError::Runtime("dispatcher.runAutoBossTask".into(), e))?;
                        bgi_input::release_all_keys();
                        Ok(json!({ "completedRounds": done }))
                    })
                    .await
                    .map_err(|e| HostError::Runtime("dispatcher.runAutoBossTask".into(), e.to_string()))?
                }
                "runAutoLeyLineOutcropTask" => {
                    let mut cfg = crate::config_store::load_config(&crate::config_store::config_path())
                        .map(|c| c.auto_ley_line)
                        .unwrap_or_default();
                    apply_ley_line_param(&mut cfg, &param);
                    tokio::task::spawn_blocking(move || {
                        let mut host = runtime.pathing_host(task_id, effective_cancel);
                        let done = crate::domain_leyline::run_auto_ley_line(
                            &mut host,
                            &runtime.assets_dir,
                            &cfg,
                        )
                        .map_err(|e| {
                            HostError::Runtime("dispatcher.runAutoLeyLineOutcropTask".into(), e)
                        })?;
                        bgi_input::release_all_keys();
                        Ok(json!({ "completedRounds": done }))
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime(
                            "dispatcher.runAutoLeyLineOutcropTask".into(),
                            e.to_string(),
                        )
                    })?
                }
                "runAutoStygianOnslaughtTask" => {
                    let mut cfg = crate::config_store::load_config(&crate::config_store::config_path())
                        .map(|c| c.auto_stygian)
                        .unwrap_or_default();
                    apply_stygian_param(&mut cfg, &param);
                    tokio::task::spawn_blocking(move || {
                        let mut host = runtime.pathing_host(task_id, effective_cancel);
                        let done = crate::daily_suite::run_auto_stygian(&mut host, &cfg).map_err(
                            |e| {
                                HostError::Runtime(
                                    "dispatcher.runAutoStygianOnslaughtTask".into(),
                                    e,
                                )
                            },
                        )?;
                        bgi_input::release_all_keys();
                        Ok(json!({ "completedRounds": done }))
                    })
                    .await
                    .map_err(|e| {
                        HostError::Runtime(
                            "dispatcher.runAutoStygianOnslaughtTask".into(),
                            e.to_string(),
                        )
                    })?
                }
                "runCountInventoryItemTask" => Err(HostError::Unimplemented(
                    "dispatcher.runCountInventoryItemTask".into(),
                )),
                _ => Err(HostError::Unimplemented(format!("dispatcher.{method}"))),
            };
            watcher_done.store(true, Ordering::Release);
            res
        })
    }
}

fn str_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(Value::as_str)
            && !s.trim().is_empty()
        {
            return Some(s.trim());
        }
    }
    None
}

fn u32_field(v: &Value, keys: &[&str]) -> Option<u32> {
    for k in keys {
        if let Some(n) = v.get(*k).and_then(Value::as_u64) {
            return Some(n as u32);
        }
    }
    None
}

fn apply_domain_param(cfg: &mut AutoDomainConfig, p: &Value) {
    if let Some(name) = str_field(p, &["DomainName", "domainName"]) {
        cfg.domain_name = name.to_string();
    }
    if let Some(rounds) = u32_field(p, &["DomainRoundNum", "domainRoundNum", "rounds"]) {
        cfg.rounds = rounds;
    }
    if let Some(party) = str_field(p, &["PartyName", "partyName"]) {
        cfg.party_name = party.to_string();
    }
    if let Some(strategy) = str_field(p, &["CombatStrategyPath", "strategy", "StrategyName"]) {
        cfg.strategy = strategy.to_string();
    }
}

fn apply_boss_param(cfg: &mut AutoBossConfig, p: &Value) {
    if let Some(boss) = str_field(p, &["BossName", "bossName"]) {
        cfg.boss_name = boss.to_string();
    }
    if let Some(rounds) = u32_field(p, &["RoundNum", "roundNum", "rounds"]) {
        cfg.rounds = rounds;
    }
    if let Some(strategy) = str_field(p, &["CombatStrategyPath", "strategy", "StrategyName"]) {
        cfg.strategy = strategy.to_string();
    }
}

fn apply_ley_line_param(cfg: &mut AutoLeyLineConfig, p: &Value) {
    if let Some(country) = str_field(p, &["Country", "country"]) {
        cfg.country = country.to_string();
    }
    if let Some(kind) = str_field(p, &["LeyLineOutcropType", "leyLineOutcropType", "leyLineType"]) {
        cfg.ley_line_type = kind.to_string();
    }
    if let Some(count) = u32_field(p, &["Count", "count", "rounds"]) {
        cfg.count = count;
    }
    if let Some(strategy) = str_field(p, &["CombatStrategyPath", "strategy", "StrategyName"]) {
        cfg.strategy = strategy.to_string();
    }
}

fn apply_stygian_param(cfg: &mut AutoStygianConfig, p: &Value) {
    if let Some(rounds) = u32_field(p, &["RoundNum", "roundNum", "rounds"]) {
        cfg.rounds = rounds;
    }
    if let Some(strategy) = str_field(p, &["CombatStrategyPath", "strategy", "StrategyName"]) {
        cfg.strategy = strategy.to_string();
    }
}

fn link_cancel(
    global_cancel: Arc<AtomicBool>,
    cts_flag: Option<Arc<AtomicBool>>,
) -> (Arc<AtomicBool>, Arc<AtomicBool>) {
    let done = Arc::new(AtomicBool::new(false));
    let Some(cts) = cts_flag else {
        return (global_cancel, done);
    };
    let combined = Arc::new(AtomicBool::new(
        global_cancel.load(Ordering::Acquire) || cts.load(Ordering::Acquire),
    ));
    let combined_bg = combined.clone();
    let done_bg = done.clone();
    tokio::spawn(async move {
        while !done_bg.load(Ordering::Acquire) {
            if global_cancel.load(Ordering::Acquire) || cts.load(Ordering::Acquire) {
                combined_bg.store(true, Ordering::Release);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    });
    (combined, done)
}
