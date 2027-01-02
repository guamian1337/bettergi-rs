pub mod bus;
pub mod command;
pub mod config;
pub mod hotkey;
pub mod snapshot;
pub mod task;

pub use bus::*;
pub use command::*;
pub use config::*;
pub use hotkey::*;
pub use snapshot::*;
pub use task::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_and_bounded_log_do_not_block() {
        let (mut client, dispatcher, core) = create_control_bus(UiSnapshot::default());

        // Overfill bounded event channel (>512) without reading; must not panic or block.
        for i in 0..600 {
            core.emit_log(LogLevel::Info, "test", format!("msg {i}"));
        }

        let mut received = 0;
        while client.try_recv_event().is_some() {
            received += 1;
        }
        assert_eq!(received, 512);

        // History retains all 600 entries even after channel overflow, and caps at MAX_LOG_HISTORY.
        assert_eq!(client.dropped_event_count(), 88);
        let recent = client.recent_logs();
        assert_eq!(recent.len(), 600);
        assert_eq!(recent.last().map(|e| e.seq), Some(600));
        let delta = client.recent_logs_since(597);
        assert_eq!(delta.iter().map(|e| e.seq).collect::<Vec<_>>(), vec![598, 599, 600]);
        assert!(delta.iter().all(|e| e.unix_ms > 0));

        // Verify LogSink dispatch and context propagation.
        struct RecordingSink(std::sync::Arc<std::sync::Mutex<Vec<LogEntry>>>);
        impl LogSink for RecordingSink {
            fn write(&self, entry: &LogEntry) {
                self.0.lock().unwrap().push(entry.clone());
            }
        }
        let sink_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        core.log_publisher().add_sink(std::sync::Arc::new(RecordingSink(sink_buf.clone())));
        core.emit_log_with_context(LogLevel::Warn, "Pathing", "ctx test", Some(42), Some(99));
        let captured = sink_buf.lock().unwrap();
        assert_eq!(captured.len(), 1);
        assert_eq!(captured[0].task_id, Some(42));
        assert_eq!(captured[0].trace_id, Some(99));
        drop(captured);

        for i in 600..1200 {
            core.emit_log(LogLevel::Debug, "test", format!("msg {i}"));
        }
        let capped = client.recent_logs();
        assert_eq!(capped.len(), MAX_LOG_HISTORY);
        assert_eq!(capped.first().map(|e| e.seq), Some(202));
        assert_eq!(capped.last().map(|e| e.seq), Some(1201));

        let rx = dispatcher.try_send(CoreCommand::RefreshWindows).unwrap();
        drop(rx);
    }

    #[test]
    fn legacy_capture_mode_dwm_shared_surface_falls_back_to_wgc() {
        assert_eq!(
            serde_json::from_str::<CaptureMode>("\"DwmSharedSurface\"").unwrap(),
            CaptureMode::Wgc
        );
        assert_eq!(
            serde_json::from_str::<CaptureMode>("\"LegacyUnknownMode\"").unwrap(),
            CaptureMode::Wgc
        );
        assert_eq!(
            serde_json::from_str::<CaptureMode>("\"Wgc\"").unwrap(),
            CaptureMode::Wgc
        );
        assert_eq!(
            serde_json::from_str::<CaptureMode>("\"BitBlt\"").unwrap(),
            CaptureMode::BitBlt
        );
        assert_eq!(serde_json::to_string(&CaptureMode::Wgc).unwrap(), "\"Wgc\"");
        assert_eq!(
            serde_json::to_string(&CaptureMode::BitBlt).unwrap(),
            "\"BitBlt\""
        );
    }

    #[test]
    fn legacy_config_defaults_auto_cook_bounds() {
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        for key in [
            "auto_cook_interval_ms",
            "auto_cook_stop_on_recover",
            "auto_cook_timeout_ms",
        ] {
            value.as_object_mut().unwrap().remove(key);
        }
        value.as_object_mut().unwrap().remove("task_limits");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert_eq!(config.task_limits, TaskLimitsConfig::default());
        assert_eq!(config.auto_cook_interval_ms, 10);
        assert!(config.auto_cook_stop_on_recover);
        assert_eq!(config.auto_cook_timeout_ms, 120_000);
    }

    #[test]
    fn legacy_config_defaults_fishing_to_dry_run() {
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("fishing_dry_run");
        value["task_limits"]
            .as_object_mut()
            .unwrap()
            .remove("fishing_total_timeout_ms");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(config.fishing_dry_run);
        assert_eq!(config.task_limits.fishing_total_timeout_ms, 300_000);
    }

    #[test]
    fn config_defaults_auto_pick_to_on_like_csharp() {
        assert!(CoreConfig::default().pathing_auto_pick);
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("pathing_auto_pick");
        let config: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(config.pathing_auto_pick);
    }

    #[test]
    fn task_limits_round_trip_and_reject_out_of_range_values() {
        let config = TaskLimitsConfig {
            reward_claim_max_clicks: 17,
            reward_claim_timeout_ms: 45_000,
            ..TaskLimitsConfig::default()
        };
        let restored: TaskLimitsConfig =
            serde_json::from_value(serde_json::to_value(&config).unwrap()).unwrap();
        assert_eq!(restored, config);

        for invalid in [
            TaskLimitsConfig {
                reward_claim_max_clicks: 0,
                ..Default::default()
            },
            TaskLimitsConfig {
                reward_claim_max_clicks: 101,
                ..Default::default()
            },
            TaskLimitsConfig {
                reward_claim_timeout_ms: 999,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_open_chest_target_lost_timeout_ms: 499,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_open_chest_verify_timeout_ms: 30_001,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_menu_timeout_ms: 60_001,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_empty_ocr_limit: 0,
                ..Default::default()
            },
            TaskLimitsConfig {
                auto_wood_empty_ocr_limit: 11,
                ..Default::default()
            },
            TaskLimitsConfig {
                fishing_total_timeout_ms: 999,
                ..Default::default()
            },
            TaskLimitsConfig {
                fishing_total_timeout_ms: 3_600_001,
                ..Default::default()
            },
        ] {
            assert!(invalid.validate().is_err());
        }
    }

    #[test]
    fn trigger_lease_status_round_trips_and_legacy_snapshots_default_empty() {
        let snapshot = UiSnapshot {
            trigger_leases: vec![TriggerLeaseStatus {
                id: 7,
                name: "PathRequest".into(),
                options: serde_json::json!({"task_name": "Daily route", "request_every_n": 3}),
            }],
            ..Default::default()
        };
        let restored: UiSnapshot =
            serde_json::from_value(serde_json::to_value(&snapshot).unwrap()).unwrap();
        assert_eq!(restored.trigger_leases, snapshot.trigger_leases);

        let mut legacy = serde_json::to_value(snapshot).unwrap();
        legacy.as_object_mut().unwrap().remove("trigger_leases");
        let restored: UiSnapshot = serde_json::from_value(legacy).unwrap();
        assert!(restored.trigger_leases.is_empty());
    }

    #[test]
    fn running_and_stopping_states_keep_the_task_lease() {
        let running = TaskState::Pathing {
            task_id: 1,
            task_name: "route".into(),
            current_index: 1,
            total_points: 2,
        };
        let stopping = TaskState::Stopping {
            task_id: 1,
            task_name: "route".into(),
            current_index: 1,
            total_points: 2,
        };
        assert!(running.is_task_active());
        assert!(stopping.is_task_active());
        assert!(
            TaskState::OpeningChest {
                task_id: 2,
                task_name: "自动开箱当前目标".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::AutoWood {
                task_id: 3,
                task_name: "自动砍树（王树瑞佑）".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::AutoWood {
                task_id: 1,
                task_name: "wood".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::OneKeyExpedition {
                task_id: 1,
                task_name: "expedition".into(),
            }
            .is_task_active()
        );
        assert!(
            TaskState::Fishing {
                task_id: 4,
                task_name: "自动钓鱼".into(),
            }
            .is_task_active()
        );
        assert!(!TaskState::Idle.is_task_active());
        assert!(!TaskState::Error("failed".into()).is_task_active());
    }

    #[test]
    fn hotkey_formatting_matches_expected_labels() {
        let combo = format_hotkey(
            ModifierMask {
                ctrl: true,
                shift: true,
                alt: false,
                win: false,
            },
            0x77,
        );
        assert_eq!(combo, "Ctrl+Shift+F8");
    }

    #[test]
    fn auto_pick_rec_only_defaults_to_true_even_when_missing_in_json() {
        assert!(CoreConfig::default().auto_pick_rec_only);
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("auto_pick_rec_only");
        let parsed: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(parsed.auto_pick_rec_only);
    }

    #[test]
    fn legacy_config_migrates_one_dragon_profiles_and_normalize_is_idempotent() {
        let mut value = serde_json::to_value(CoreConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("one_dragon_profiles");
        value["one_dragon"]["profile_name"] = serde_json::json!("  日常A  ");
        let mut cfg: CoreConfig = serde_json::from_value(value).unwrap();
        assert!(cfg.one_dragon_profiles.is_empty());

        cfg.normalize_one_dragon_profiles();
        assert_eq!(cfg.one_dragon.profile_name, "日常A");
        assert_eq!(cfg.one_dragon_profiles.len(), 1);
        assert_eq!(cfg.one_dragon_profiles[0].profile_name, "日常A");

        // 注入重复项与空白项，验证去重与同步幂等
        let mut dup = cfg.one_dragon.clone();
        dup.notify_on_complete = !dup.notify_on_complete;
        let mut other = OneDragonConfig::default();
        other.profile_name = "  周常B ".into();
        let mut blank = OneDragonConfig::default();
        blank.profile_name = "   ".into();
        cfg.one_dragon_profiles = vec![dup, other, blank];
        cfg.normalize_one_dragon_profiles();
        let names: Vec<_> = cfg
            .one_dragon_profiles
            .iter()
            .map(|p| p.profile_name.as_str())
            .collect();
        assert_eq!(names, vec!["日常A", "周常B", "默认日常"]);
        assert_eq!(
            cfg.one_dragon_profiles[0].notify_on_complete,
            cfg.one_dragon.notify_on_complete
        );

        let snapshot = cfg.one_dragon_profiles.clone();
        cfg.normalize_one_dragon_profiles();
        assert_eq!(cfg.one_dragon_profiles, snapshot);
    }

    #[test]
    fn find_one_dragon_profile_matches_trimmed_name_and_falls_back_to_active() {
        let mut cfg = CoreConfig::default();
        let mut second = OneDragonConfig::default();
        second.profile_name = "小号一条龙".into();
        second.notify_on_complete = false;
        cfg.one_dragon_profiles.push(second);

        let found = cfg.find_one_dragon_profile("  小号一条龙  ").unwrap();
        assert_eq!(found.profile_name, "小号一条龙");
        assert!(!found.notify_on_complete);
        assert!(cfg.find_one_dragon_profile("   ").is_none());
        assert!(cfg.find_one_dragon_profile("不存在").is_none());

        // 列表清空时仍能回退匹配当前激活方案
        cfg.one_dragon_profiles.clear();
        let fallback = cfg.find_one_dragon_profile("默认日常").unwrap();
        assert_eq!(fallback.profile_name, "默认日常");
    }

    #[test]
    fn overlay_reader_tail_logs_filters_debug_and_tracks_latest_seq() {
        let (client, _disp, core) = create_control_bus(UiSnapshot::default());
        let reader = client.overlay_reader();

        assert_eq!(reader.latest_log_seq(), 0);
        assert_eq!(reader.recent_non_debug_logs(5), (0, Vec::new()));

        core.emit_log(LogLevel::Debug, "test", "d1");
        core.emit_log(LogLevel::Info, "test", "i1");
        core.emit_log(LogLevel::Warn, "test", "w1");
        core.emit_log(LogLevel::Debug, "test", "d2");
        core.emit_log(LogLevel::Error, "test", "e1");
        core.emit_log(LogLevel::Info, "test", "i2");
        core.emit_log(LogLevel::Debug, "test", "d3");

        assert_eq!(reader.latest_log_seq(), 7);
        assert_eq!(client.latest_log_seq(), 7);

        // Tail is Debug (seq 7), so latest_seq must still be 7 to match latest_log_seq().
        let (latest_seq, tail) = reader.recent_non_debug_logs(3);
        assert_eq!(latest_seq, 7);
        assert_eq!(
            tail.iter().map(|e| (e.seq, e.message.as_str())).collect::<Vec<_>>(),
            vec![(3, "w1"), (5, "e1"), (6, "i2")]
        );

        let (latest_seq_all, all_non_debug) = reader.recent_non_debug_logs(10);
        assert_eq!(latest_seq_all, 7);
        assert_eq!(
            all_non_debug.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![2, 3, 5, 6]
        );

        assert_eq!(reader.recent_non_debug_logs(0), (7, Vec::new()));

        // Overflow MAX_LOG_HISTORY and verify tail filtering still works accurately.
        for i in 0..(MAX_LOG_HISTORY + 20) {
            let level = if i % 10 == 0 {
                LogLevel::Info
            } else {
                LogLevel::Debug
            };
            core.emit_log(level, "burst", format!("m{i}"));
        }
        let expected_latest = 7 + (MAX_LOG_HISTORY + 20) as u64;
        assert_eq!(reader.latest_log_seq(), expected_latest);
        let (seq_after, last5) = reader.recent_non_debug_logs(5);
        assert_eq!(seq_after, expected_latest);
        assert_eq!(last5.len(), 5);
        assert!(last5.iter().all(|e| e.level != LogLevel::Debug));
        assert!(last5.windows(2).all(|w| w[0].seq < w[1].seq));
    }

    #[test]
    fn ui_waker_slot_coalesces_and_never_loses_concurrent_wakeups() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;

        let slot = UiWakerSlot::default();
        // Waking before a callback is installed must not poison pending.
        slot.wake();
        assert!(!slot.is_pending());

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_cb = calls.clone();
        slot.set(Some(Arc::new(move || {
            calls_cb.fetch_add(1, Ordering::Relaxed);
        })));

        for _ in 0..100 {
            slot.wake();
        }
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert!(slot.is_pending());

        slot.clear_pending();
        assert!(!slot.is_pending());
        slot.wake();
        slot.wake();
        assert_eq!(calls.load(Ordering::Relaxed), 2);

        // Concurrent producer/consumer stress test: clear_pending BEFORE draining value.
        let slot = UiWakerSlot::default();
        let value = Arc::new(AtomicUsize::new(0));
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        slot.set(Some(Arc::new(move || {
            let _ = tx.send(());
        })));

        const TARGET: usize = 5_000;
        let prod_slot = slot.clone();
        let prod_val = value.clone();
        let producer = std::thread::spawn(move || {
            for i in 1..=TARGET {
                prod_val.store(i, Ordering::Release);
                prod_slot.wake();
            }
        });

        let mut observed = 0usize;
        while observed < TARGET {
            rx.recv_timeout(std::time::Duration::from_secs(5))
                .expect("lost wakeup detected in UiWakerSlot");
            slot.clear_pending();
            observed = value.load(Ordering::Acquire);
        }
        producer.join().unwrap();
        assert_eq!(observed, TARGET);
    }

    #[test]
    fn ui_snapshot_arc_vecs_share_on_clone_and_serde_round_trip() {
        use std::sync::Arc;

        let mut snap = UiSnapshot::default();
        snap.available_windows = Arc::new(vec![WindowCandidate {
            hwnd: 0x1234,
            title: "原神".into(),
            process_name: "YuanShen.exe".into(),
            width: 1920,
            height: 1080,
        }]);
        snap.paths = Arc::new(vec![PathSummary {
            name: "route".into(),
            file_path: "a/route.json".into(),
            waypoint_count: 3,
            supported_count: 3,
            skipped_actions: vec![],
        }]);
        snap.script_groups = Arc::new(vec![ScriptGroupSummary {
            name: "日常".into(),
            index: 0,
            project_count: 1,
            enabled_count: 1,
            ..Default::default()
        }]);
        snap.fight_strategies = Arc::new(vec!["万达.txt".into()]);
        snap.js_scripts = Arc::new(vec![JsScriptSummary {
            folder_name: "Demo".into(),
            name: "Demo".into(),
            ..Default::default()
        }]);
        snap.invalid_js_scripts = Arc::new(vec![InvalidJsScriptSummary {
            folder_name: "Bad".into(),
            error: "broken".into(),
        }]);
        snap.key_mouse_scripts = Arc::new(vec!["km.json".into()]);
        snap.domain_names = Arc::new(vec!["椛染之庭".into()]);
        snap.domain_catalog = Arc::new(vec![DomainCatalogEntry {
            name: "椛染之庭".into(),
            category: DomainCategory::Bless,
            country: "稻妻".into(),
            rewards: vec!["绝缘".into()],
        }]);

        let cloned = snap.clone();
        assert!(Arc::ptr_eq(&snap.available_windows, &cloned.available_windows));
        assert!(Arc::ptr_eq(&snap.paths, &cloned.paths));
        assert!(Arc::ptr_eq(&snap.script_groups, &cloned.script_groups));
        assert!(Arc::ptr_eq(&snap.fight_strategies, &cloned.fight_strategies));
        assert!(Arc::ptr_eq(&snap.js_scripts, &cloned.js_scripts));
        assert!(Arc::ptr_eq(&snap.invalid_js_scripts, &cloned.invalid_js_scripts));
        assert!(Arc::ptr_eq(&snap.key_mouse_scripts, &cloned.key_mouse_scripts));
        assert!(Arc::ptr_eq(&snap.domain_names, &cloned.domain_names));
        assert!(Arc::ptr_eq(&snap.domain_catalog, &cloned.domain_catalog));

        let json = serde_json::to_value(&snap).unwrap();
        let restored: UiSnapshot = serde_json::from_value(json.clone()).unwrap();
        assert_eq!(restored, snap);

        // Missing Arc<Vec> fields in legacy JSON deserialize to empty Arc<Vec>.
        let mut legacy = json;
        for key in [
            "available_windows",
            "paths",
            "script_groups",
            "fight_strategies",
            "js_scripts",
            "invalid_js_scripts",
            "key_mouse_scripts",
            "domain_names",
            "domain_catalog",
        ] {
            legacy.as_object_mut().unwrap().remove(key);
        }
        let legacy_restored: UiSnapshot = serde_json::from_value(legacy).unwrap();
        assert!(legacy_restored.paths.is_empty());
        assert!(legacy_restored.available_windows.is_empty());
        assert!(legacy_restored.script_groups.is_empty());
    }
}
