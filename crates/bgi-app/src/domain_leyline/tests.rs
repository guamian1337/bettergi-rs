use super::*;

#[test]
fn load_domains_parses_official_tp_assets_if_present() {
    let assets = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets");
    let list = load_domains(&assets);
    if resolve_game_task_dir(&assets).join("AutoTrackPath/Assets/tp.json").exists() {
        assert!(!list.is_empty(), "tp.json 存在时应能加载秘境列表");
    }
    assert!(list.iter().all(|d| !d.name.trim().is_empty()));
}

#[test]
fn effective_resin_priority_respects_flags_and_fallback() {
    let mut cfg = AutoDomainConfig {
        prefer_condensed: false,
        resin_priority_list: Vec::new(),
        use_transient_resin: true,
        use_fragile_resin: true,
        ..Default::default()
    };
    assert_eq!(
        effective_resin_priority(&cfg),
        vec!["原粹树脂", "浓缩树脂", "须臾树脂", "脆弱树脂"]
    );

    cfg.resin_priority_list = vec!["浓缩树脂".into(), "原粹树脂".into()];
    cfg.use_fragile_resin = false;
    assert_eq!(
        effective_resin_priority(&cfg),
        vec!["浓缩树脂", "原粹树脂", "须臾树脂"]
    );
}

#[test]
fn auto_fight_config_maps_all_finish_and_guardian_fields() {
    let cfg = AutoFightConfig {
        timeout_secs: 240,
        team_names: "纳西妲, 久岐忍，行秋, 夜兰".into(),
        fast_check_enabled: true,
        fast_check_params: "4.5;白术;钟离".into(),
        rotate_find_enemy_enabled: true,
        skip_when_enemy_visible: true, // 互斥，应被旋转寻敌压制
        rotary_factor: 10,
        check_end_delay: "0.5;钟离,1.6;".into(),
        before_detect_delay_ms: 550,
        guardian_slot: 2,
        guardian_hold: true,
        guardian_combat_skip: true,
        burst_enabled: true,
        kazuha_pickup_enabled: false,
        pick_drops_after_fight_enabled: true,
        pick_drops_after_fight_secs: 20,
        battle_threshold_for_loot: 3,
        ..Default::default()
    };
    let param = crate::fight_host::build_fight_param(&cfg);
    assert_eq!(param.timeout_seconds, 240);
    assert_eq!(param.forced_team_names, vec!["纳西妲", "久岐忍", "行秋", "夜兰"]);
    assert!(param.finish.fast_check_enabled);
    assert!((param.finish.check_time_seconds - 4.5).abs() < 1e-6);
    assert_eq!(param.finish.check_names, vec!["白术", "钟离"]);
    assert!(param.finish.rotate_find_enemy_enabled);
    assert!(!param.finish.skip_when_enemy_visible);
    assert_eq!(param.finish.rotary_factor, 10);
    assert_eq!(param.finish.delay_time_ms, 500);
    assert_eq!(param.finish.delay_times.get("钟离"), Some(&1600));
    assert_eq!(param.finish.detect_delay_time_ms, 550);
    assert_eq!(param.guardian_slot, Some(2));
    assert!(param.guardian_hold);
    assert!(param.guardian_combat_skip);
    assert!(param.burst_enabled);
    assert!(!param.kazuha_pickup_enabled);
    assert_eq!(param.pick_drops_after_fight_seconds, 20);
    assert_eq!(param.battle_threshold_for_loot, 3);
}
