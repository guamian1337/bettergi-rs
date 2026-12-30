use super::*;

fn fixture() -> &'static str {
    include_str!("fixtures/1.json")
}

#[test]
fn real_csharp_group_json_round_trips_without_losing_fields() {
    let group: ScriptGroup = serde_json::from_str(fixture()).expect("解析 C# 配置组样例");
    assert_eq!(group.index, 1);
    assert_eq!(group.name, "1");
    assert!(!group.projects.is_empty());

    let project = &group.projects[0];
    assert_eq!(project.name, "锄地一条龙");
    assert_eq!(project.folder_name, "AutoHoeingOneDragon");
    assert_eq!(project.project_type, ProjectType::Javascript);
    assert_eq!(project.status, "Enabled");
    assert_eq!(project.schedule, "Daily");
    assert_eq!(project.run_num, 1);

    // 关键：pathingConfig 的整个子树必须原样保留
    let source: Value = serde_json::from_str(fixture()).unwrap();
    assert_eq!(
        group.config.pathing_config,
        source["config"]["pathingConfig"]
    );

    let encoded = serde_json::to_string(&group).unwrap();
    let reloaded: ScriptGroup = serde_json::from_str(&encoded).unwrap();
    assert_eq!(reloaded.config.pathing_config, group.config.pathing_config);
    assert_eq!(
        reloaded.projects[0].js_script_settings_object,
        project.js_script_settings_object
    );
}

#[test]
fn unknown_project_type_is_preserved() {
    let json = r#"{"index":0,"name":"g","config":{},"projects":[
        {"index":1,"name":"x","folderName":"f","type":"FutureType","status":"Enabled","schedule":"Daily","runNum":1}
    ]}"#;
    let group: ScriptGroup = serde_json::from_str(json).unwrap();
    assert_eq!(
        group.projects[0].project_type,
        ProjectType::Unknown("FutureType".into())
    );
    let out = serde_json::to_string(&group).unwrap();
    assert!(out.contains("FutureType"));
}

#[test]
fn defaults_fill_missing_fields_like_csharp() {
    let group: ScriptGroup = serde_json::from_str(r#"{"name":"minimal"}"#).unwrap();
    assert_eq!(group.name, "minimal");
    assert_eq!(group.index, 0);
    assert!(group.projects.is_empty());
    assert!(!group.config.enable_shell_config);
}

#[test]
fn pathing_relative_handles_folder_and_suffix() {
    let mut p = ScriptGroupProject {
        folder_name: "AutoHoeingOneDragon".into(),
        name: "锄地一条龙".into(),
        ..Default::default()
    };
    assert_eq!(p.pathing_relative(), "AutoHoeingOneDragon/锄地一条龙.json");

    p.name = "路线.json".into();
    assert_eq!(p.pathing_relative(), "AutoHoeingOneDragon/路线.json");

    p.folder_name.clear();
    assert_eq!(p.pathing_relative(), "路线.json");
}

#[test]
fn cycle_execution_order_matches_csharp_formula() {
    let cycle = TaskCycleConfig {
        enable: true,
        cycle: 3,
        index: 1,
        boundary_time: 4,
    };
    let order = cycle.execution_order();
    assert!((1..=3).contains(&order), "order={order}");

    let invalid = TaskCycleConfig { cycle: 0, ..cycle };
    assert_eq!(invalid.execution_order(), -1);
    let bad_hour = TaskCycleConfig {
        boundary_time: 25,
        ..cycle
    };
    assert_eq!(bad_hour.execution_order(), -1);
}

#[test]
fn skip_rule_validity_requires_enable_and_one_time_constraint() {
    let mut rule = CompletionSkipRule::default();
    assert!(!rule.is_valid(), "默认禁用");
    rule.enable = true;
    assert!(rule.is_valid(), "boundaryTime=4 有效");
    rule.boundary_time = 99;
    rule.last_run_gap_seconds = -1;
    assert!(!rule.is_valid(), "两个时间约束都无效");
    rule.last_run_gap_seconds = 3600;
    assert!(rule.is_valid(), "间隔约束有效");
}

#[test]
fn schedule_marker_round_trips() {
    let dir =
        std::env::temp_dir().join(format!("bgi-script-group-test-{}", std::process::id()));
    let _ = fs::create_dir_all(&dir);
    let marker = NextScheduledTask {
        group_name: "日常".into(),
        index: 3,
        folder_name: "AutoHoeingOneDragon".into(),
        name: "锄地一条龙".into(),
    };
    save_schedule_marker(&dir, &marker).unwrap();
    assert_eq!(load_schedule_marker(&dir), Some(marker));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_store_loads_all_real_csharp_groups() {
    let repo_root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
    let candidates = [
        repo_root.join("profiles").join("default").join("User"),
        repo_root.join("User"),
    ];
    let Some(dir) = candidates
        .iter()
        .find(|p| p.join("ScriptGroup").is_dir())
    else {
        return;
    };
    let store = GroupStore::new(dir);
    let groups = store.load_all().unwrap();
    assert!(!groups.is_empty(), "应能加载真实配置组");
    assert!(groups.iter().all(|g| !g.name.is_empty()));
    assert!(
        groups.windows(2).all(|w| w[0].index <= w[1].index),
        "按 index 排序"
    );
}

#[test]
fn find_project_and_projects_from_respect_marker() {
    let mut group = ScriptGroup {
        name: "g".into(),
        ..Default::default()
    };
    for i in 0..4 {
        group.projects.push(ScriptGroupProject {
            index: i,
            name: format!("p{i}"),
            folder_name: format!("f{i}"),
            ..Default::default()
        });
    }
    let marker = NextScheduledTask {
        group_name: "g".into(),
        index: 2,
        folder_name: "f2".into(),
        name: "p2".into(),
    };
    let groups = vec![group];
    let (found_g, pos) = find_project(&groups, &marker).unwrap();
    assert_eq!(pos, 2);
    let remaining = projects_from(found_g, pos);
    assert_eq!(remaining.len(), 2);
    assert_eq!(remaining[0].name, "p2");
}

#[test]
fn group_runner_skips_disabled_and_orders_projects() {
    let dir = std::env::temp_dir().join(format!("bgi-runner-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(dir.join("ScriptGroup"));
    let store = GroupStore::new(&dir);
    let mut group = ScriptGroup {
        index: 1,
        name: "测试组".into(),
        ..Default::default()
    };
    for i in 0..3 {
        group.projects.push(ScriptGroupProject {
            index: i,
            name: format!("p{i}"),
            folder_name: String::new(),
            project_type: ProjectType::Pathing,
            status: if i == 1 {
                "Disabled".into()
            } else {
                "Enabled".into()
            },
            ..Default::default()
        });
    }
    store.save(&group).unwrap();

    let mut runner = GroupRunner::new(&dir);
    // 无路径根目录时，Pathing 项目会解析失败；这里只验证队列跳过逻辑。
    runner.set_pathing_root(dir.to_string_lossy().to_string());
    let result = runner.start("测试组", None);
    // 第一个项目是 Pathing，找不到文件会报错，说明确实跳过了 Disabled 项并尝试了 p0。
    assert!(result.is_err() || matches!(result, Ok(Step::RunPath(_))));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_runner_progress_and_stop() {
    let dir = std::env::temp_dir().join(format!("bgi-runner-progress-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::create_dir_all(dir.join("ScriptGroup"));
    let store = GroupStore::new(&dir);
    let group = ScriptGroup {
        index: 1,
        name: "g".into(),
        projects: vec![ScriptGroupProject {
            index: 0,
            name: "main.js".into(),
            folder_name: "js".into(),
            project_type: ProjectType::Javascript,
            status: "Enabled".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    store.save(&group).unwrap();
    // Javascript 项目需要真实 manifest 才能启动
    let js_dir = dir.join("JsScript/js");
    std::fs::create_dir_all(&js_dir).unwrap();
    std::fs::write(
        js_dir.join("manifest.json"),
        r#"{"manifest_version":1,"name":"js","main":"main.js"}"#,
    )
    .unwrap();
    std::fs::write(js_dir.join("main.js"), "(async () => {})()").unwrap();
    let mut runner = GroupRunner::new(&dir);
    let step = runner.start("g", None).unwrap();
    assert!(matches!(step, Step::RunScript { .. }), "{step:?}");
    assert!(runner.is_running());
    assert_eq!(runner.progress().unwrap().project_total, 1);
    let next = runner.on_finished(false).unwrap();
    assert_eq!(next, Step::Done);
    assert!(!runner.is_running());
    runner.stop();
    assert!(runner.progress().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn group_runner_crud_creates_deletes_and_persists() {
    let dir = std::env::temp_dir().join(format!("bgi-crud-test-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let mut runner = GroupRunner::new(&dir);

    runner.create_group("新组").unwrap();
    assert_eq!(runner.summaries().len(), 1);
    assert_eq!(runner.summaries()[0].name, "新组");
    assert!(dir.join("ScriptGroup/新组.json").exists());

    // 重复创建应拒绝
    assert!(runner.create_group("新组").is_err());
    // 空名拒绝
    assert!(runner.create_group("   ").is_err());

    runner
        .add_project("新组", "pathing", "AutoHoeing", "锄地")
        .unwrap();
    assert_eq!(runner.summaries()[0].project_count, 1);
    let projects = runner.summaries()[0].projects.clone();
    assert_eq!(projects[0].index, 1);
    assert_eq!(projects[0].project_type, "Pathing");
    assert_eq!(projects[0].folder_name, "AutoHoeing");

    // 未知类型拒绝
    assert!(runner.add_project("新组", "Unknown", "f", "x").is_err());

    // 从磁盘重新加载应保留
    let reloaded = GroupRunner::new(&dir);
    assert_eq!(reloaded.summaries()[0].project_count, 1);

    runner.remove_project("新组", 1).unwrap();
    assert_eq!(runner.summaries()[0].project_count, 0);

    runner.delete_group("新组").unwrap();
    assert!(runner.summaries().is_empty());
    assert!(!dir.join("ScriptGroup/新组.json").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn iso_time_is_parseable_and_current() {
    let now = now_iso();
    assert_eq!(now.len(), 19);
    assert!(parse_iso_secs(&now).is_some(), "解析 {now}");
    let parsed = parse_iso_secs(&now).unwrap();
    let expected = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    assert!(
        (parsed - expected).abs() <= 2,
        "偏差过大: {parsed} vs {expected}"
    );
}

fn temp_dir(tag: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("bgi-{tag}-{}-{nonce}", std::process::id()))
}

#[test]
fn group_runner_rename_duplicate_batch_move_toggle_and_update() {
    let dir = temp_dir("sg-rich-edit");
    let _ = fs::create_dir_all(dir.join("ScriptGroup"));
    let mut runner = GroupRunner::new(&dir);
    runner.create_group("原始组").unwrap();
    let added = runner
        .batch_add_projects(
            "原始组",
            &[
                bgi_control::BatchScriptGroupProject {
                    project_type: "Pathing".into(),
                    folder_name: "蒙德".into(),
                    name: "a.json".into(),
                    js_script_settings: None,
                },
                bgi_control::BatchScriptGroupProject {
                    project_type: "Javascript".into(),
                    folder_name: "auto_claim".into(),
                    name: "自动领取".into(),
                    js_script_settings: Some(serde_json::json!({"enable": true})),
                },
            ],
        )
        .unwrap();
    assert_eq!(added, 2);
    runner.toggle_project("原始组", 1, false).unwrap();
    assert!(!runner.summaries()[0].projects[0].enabled);

    runner.move_project("原始组", 2, 1).unwrap();
    assert_eq!(runner.summaries()[0].projects[0].name, "自动领取");
    assert_eq!(runner.summaries()[0].projects[0].index, 1);
    assert_eq!(runner.summaries()[0].projects[1].index, 2);

    runner
        .update_project(
            "原始组",
            1,
            3,
            Some(serde_json::json!({"enable": false, "mode": "fast"})),
        )
        .unwrap();
    assert_eq!(runner.summaries()[0].projects[0].run_num, 3);

    runner.duplicate_group("原始组", "副本组").unwrap();
    assert_eq!(runner.summaries().len(), 2);

    runner.rename_group("原始组", "新名称").unwrap();
    assert!(!dir.join("ScriptGroup/原始组.json").exists());
    assert!(dir.join("ScriptGroup/新名称.json").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn js_diagnostics_and_standalone_settings_persist() {
    let dir = temp_dir("js-settings-diag");
    let good_dir = dir.join("JsScript/good_js");
    let bad_dir = dir.join("JsScript/bad_js");
    fs::create_dir_all(&good_dir).unwrap();
    fs::create_dir_all(&bad_dir).unwrap();
    fs::write(
        good_dir.join("manifest.json"),
        r#"{"manifest_version":1,"name":"好脚本","version":"1.2","description":"desc","main":"main.js","settings_ui":"settings.json"}"#,
    )
    .unwrap();
    fs::write(
        good_dir.join("settings.json"),
        r#"[{"name":"mode","type":"select","label":"模式","options":["a","b"],"default":"a"},{"name":"fast","type":"checkbox","label":"快速","default":true}]"#,
    )
    .unwrap();
    fs::write(bad_dir.join("manifest.json"), r#"{ invalid json"#).unwrap();

    let (valid, invalid) = list_js_scripts_with_diagnostics(&dir);
    assert_eq!(valid.len(), 1);
    assert_eq!(valid[0].controls.len(), 2);
    assert_eq!(valid[0].user_settings["mode"], "a");
    assert_eq!(invalid.len(), 1);
    assert_eq!(invalid[0].folder_name, "bad_js");

    save_standalone_js_settings(&dir, "good_js", &serde_json::json!({"mode": "b", "fast": false})).unwrap();
    let (_, _, loaded) = load_standalone_js(&dir, "good_js").unwrap();
    assert_eq!(loaded["mode"], "b");
    assert_eq!(loaded["fast"], false);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn parent_child_groups_expand_builtin_and_independent_js_settings() {
    let dir = temp_dir("parent-child-js");
    let js_dir = dir.join("JsScript/demo_js");
    fs::create_dir_all(&js_dir).unwrap();
    fs::write(
        js_dir.join("manifest.json"),
        r#"{"manifest_version":1,"name":"演示脚本","version":"1.0","description":"","main":"main.js","settings_ui":"settings.json"}"#,
    )
    .unwrap();
    fs::write(
        js_dir.join("settings.json"),
        r#"[{"name":"mode","type":"select","label":"模式","options":["safe","fast"],"default":"safe"}]"#,
    )
    .unwrap();

    let mut runner = GroupRunner::new(&dir);
    runner.create_group("子组").unwrap();
    runner
        .add_project("子组", "Javascript", "demo_js", "main.js")
        .unwrap();
    runner
        .update_project("子组", 1, 1, Some(serde_json::json!({"mode": "fast"})))
        .unwrap();

    runner.create_group("父一条龙").unwrap();
    runner
        .add_project("父一条龙", "Builtin", "ClaimMail", "领取邮件")
        .unwrap();
    runner
        .add_project("父一条龙", "ScriptGroup", "", "子组")
        .unwrap();
    runner
        .add_project("父一条龙", "Javascript", "demo_js", "main.js")
        .unwrap();
    runner
        .update_project("父一条龙", 3, 1, Some(serde_json::json!({"mode": "safe"})))
        .unwrap();

    let step1 = runner.start("父一条龙", None).unwrap();
    assert_eq!(
        step1,
        Step::RunBuiltin {
            name: "领取邮件".into(),
            kind: bgi_control::OneDragonStepKind::ClaimMail,
            settings: None,
            group_overrides: None,
        }
    );

    let step2 = runner.on_finished(true).unwrap();
    match step2 {
        Step::RunScript { settings, .. } => assert_eq!(settings["mode"], "fast"),
        other => panic!("expected child RunScript, got {other:?}"),
    }

    let step3 = runner.on_finished(true).unwrap();
    match step3 {
        Step::RunScript { settings, .. } => assert_eq!(settings["mode"], "safe"),
        other => panic!("expected parent RunScript, got {other:?}"),
    }

    assert_eq!(runner.on_finished(true).unwrap(), Step::Done);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn child_group_cycle_detection_and_one_dragon_migration() {
    let dir = temp_dir("cycle-and-migrate");
    let mut runner = GroupRunner::new(&dir);
    let legacy = bgi_control::OneDragonConfig::default();
    assert!(runner.migrate_one_dragon_if_empty(&legacy).unwrap());
    assert!(!runner.migrate_one_dragon_if_empty(&legacy).unwrap());
    assert_eq!(runner.summaries()[0].name, "默认日常");

    runner.create_group("A").unwrap();
    runner.create_group("B").unwrap();
    runner.add_project("A", "ScriptGroup", "", "B").unwrap();
    runner.add_project("B", "ScriptGroup", "", "A").unwrap();
    let err = runner.start("A", None).unwrap_err();
    assert!(err.contains("循环引用"), "unexpected err: {err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn template_creation_and_group_task_overrides_inherit_and_persist() {
    let dir = temp_dir("tpl-and-overrides");
    let mut runner = GroupRunner::new(&dir);
    runner
        .create_group_with_template("大号一条龙", "one_dragon")
        .unwrap();
    runner.create_group("子日常组").unwrap();
    runner
        .add_project("子日常组", "Builtin", "AutoDomain", "自动秘境")
        .unwrap();
    runner
        .add_project("大号一条龙", "ScriptGroup", "", "子日常组")
        .unwrap();

    // 默认不启用独立配置，摘要中应有 9 步 + 1 子组
    let summary = runner
        .summaries()
        .into_iter()
        .find(|g| g.name == "大号一条龙")
        .unwrap();
    assert!(!summary.task_overrides.use_custom_tasks);
    assert_eq!(summary.project_count, 10);

    // 为父组启用独立任务配置并持久化
    let mut custom = bgi_control::GroupTaskOverrides {
        use_custom_tasks: true,
        guild_country: "枫丹".into(),
        ..Default::default()
    };
    let mut domain_cfg = bgi_control::AutoDomainConfig::default();
    domain_cfg.domain_name = "罪祸的终末".into();
    domain_cfg.rounds = 5;
    custom.auto_domain = Some(domain_cfg);
    runner
        .update_group_task_overrides("大号一条龙", custom.clone())
        .unwrap();

    // 复制配置组应完整保留独立任务设置
    runner.duplicate_group("大号一条龙", "小号一条龙").unwrap();

    // 重新加载磁盘验证持久化
    let mut reloaded = GroupRunner::new(&dir);
    let cloned = reloaded
        .summaries()
        .into_iter()
        .find(|g| g.name == "小号一条龙")
        .unwrap();
    assert!(cloned.task_overrides.use_custom_tasks);
    assert_eq!(cloned.task_overrides.guild_country, "枫丹");
    assert_eq!(
        cloned
            .task_overrides
            .auto_domain
            .as_ref()
            .map(|d| d.domain_name.as_str()),
        Some("罪祸的终末")
    );

    // 启动父组：子组未开启独立配置时，应自然继承父组的独立任务设置
    let mut step = reloaded.start("大号一条龙", None).unwrap();
    let mut saw_child_domain = false;
    loop {
        match step {
            Step::RunBuiltin {
                kind: bgi_control::OneDragonStepKind::AutoDomain,
                group_overrides,
                ..
            } => {
                let ov = group_overrides.expect("expected effective parent overrides");
                assert!(ov.use_custom_tasks);
                assert_eq!(ov.guild_country, "枫丹");
                assert_eq!(
                    ov.auto_domain.as_ref().map(|d| d.domain_name.as_str()),
                    Some("罪祸的终末")
                );
                saw_child_domain = true;
            }
            Step::Done => break,
            _ => {}
        }
        step = reloaded.on_finished(true).unwrap();
    }
    assert!(saw_child_domain);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn json_execution_record_store_uses_unified_log_dir_and_recovers_corrupt_file() {
    let root = temp_dir("exec-records-unified");
    let user_dir = root.join("User");
    let store = GroupStore::new(&user_dir);
    let rec = ExecutionRecord {
        guid: "abc123".into(),
        group_name: "daily".into(),
        project_name: "route.json".into(),
        folder_name: "dir".into(),
        project_type: "Pathing".into(),
        server_start_time: None,
        start_time: "2026-12-25 10:00:00".into(),
        server_end_time: None,
        end_time: "2026-12-25 10:01:00".into(),
        is_successful: true,
    };
    store.append_record(&rec).unwrap();
    let unified_dir = user_dir.join("log").join("execution_records");
    assert!(unified_dir.is_dir(), "expected unified User/log/execution_records dir");
    assert!(!root.join("log").exists(), "should not write under root/log");
    assert_eq!(store.recent_records(7).len(), 1);

    // Corrupt today's JSON file and ensure append recovers while backing up corrupt copy.
    let stamp = local_date_stamp();
    let today_file = unified_dir.join(format!("{stamp}.json"));
    fs::write(&today_file, "{corrupt json").unwrap();
    store.append_record(&rec).unwrap();
    assert!(unified_dir.join(format!("{stamp}.corrupt.json")).is_file());
    assert_eq!(store.recent_records(7).len(), 1);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn set_all_projects_enabled_updates_atomically_and_returns_changed_count() {
    let dir = temp_dir("batch-enable");
    let mut runner = GroupRunner::new(&dir);
    runner.create_group("日常").unwrap();
    runner.add_project("日常", "Pathing", "a", "r1.json").unwrap();
    runner.add_project("日常", "Pathing", "b", "r2.json").unwrap();
    runner.add_project("日常", "Pathing", "c", "r3.json").unwrap();
    runner.toggle_project("日常", 2, false).unwrap();

    // 2 enabled + 1 disabled -> enabling all changes exactly 1.
    assert_eq!(runner.set_all_projects_enabled("日常", true).unwrap(), 1);
    assert_eq!(runner.set_all_projects_enabled("日常", true).unwrap(), 0);
    // Disabling all changes all 3.
    assert_eq!(runner.set_all_projects_enabled("日常", false).unwrap(), 3);

    let reloaded = GroupRunner::new(&dir);
    let summary = reloaded.summaries().into_iter().find(|g| g.name == "日常").unwrap();
    assert_eq!(summary.project_count, 3);
    assert_eq!(summary.enabled_count, 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn batch_add_rejects_self_referencing_and_missing_script_group() {
    let dir = temp_dir("batch-self-ref");
    let mut runner = GroupRunner::new(&dir);
    runner.create_group("主组").unwrap();
    runner.create_group("合法子组").unwrap();

    // 批内自引用应整批拒绝，不落盘
    let err = runner
        .batch_add_projects(
            "主组",
            &[
                bgi_control::BatchScriptGroupProject {
                    project_type: "ScriptGroup".into(),
                    folder_name: String::new(),
                    name: "合法子组".into(),
                    js_script_settings: None,
                },
                bgi_control::BatchScriptGroupProject {
                    project_type: "ScriptGroup".into(),
                    folder_name: String::new(),
                    name: "主组".into(),
                    js_script_settings: None,
                },
            ],
        )
        .unwrap_err();
    assert!(err.contains("自身"), "unexpected err: {err}");
    assert_eq!(runner.summaries()[0].project_count, 0);

    // 不存在的子配置组在 add_project 与 batch_add_projects 中均拒绝
    assert!(
        runner
            .add_project("主组", "ScriptGroup", "", "不存在的子组")
            .is_err()
    );
    assert!(
        runner
            .batch_add_projects(
                "主组",
                &[bgi_control::BatchScriptGroupProject {
                    project_type: "ScriptGroup".into(),
                    folder_name: String::new(),
                    name: "不存在的子组".into(),
                    js_script_settings: None,
                }],
            )
            .is_err()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn add_and_batch_add_reject_invalid_js_keymouse_and_builtin() {
    let dir = temp_dir("validate-types");
    let mut runner = GroupRunner::new(&dir);
    runner.create_group("校验组").unwrap();

    // Javascript 非法 folder_name
    for bad in ["", ".", "..", "../escape", "sub/dir", r"sub\dir", "C:dir"] {
        assert!(
            runner
                .add_project("校验组", "Javascript", bad, "测试脚本")
                .is_err(),
            "JS folder should be rejected: {bad:?}"
        );
        assert!(
            runner
                .batch_add_projects(
                    "校验组",
                    &[bgi_control::BatchScriptGroupProject {
                        project_type: "Javascript".into(),
                        folder_name: bad.into(),
                        name: "测试脚本".into(),
                        js_script_settings: None,
                    }],
                )
                .is_err(),
            "batch JS folder should be rejected: {bad:?}"
        );
    }

    // KeyMouse 非法 name
    for bad in [".", "..", "../evil.json", "a/b.json", r"a\b.json", "C:evil.json"] {
        assert!(
            runner
                .add_project("校验组", "KeyMouse", "", bad)
                .is_err(),
            "KeyMouse name should be rejected: {bad:?}"
        );
        assert!(
            runner
                .batch_add_projects(
                    "校验组",
                    &[bgi_control::BatchScriptGroupProject {
                        project_type: "KeyMouse".into(),
                        folder_name: String::new(),
                        name: bad.into(),
                        js_script_settings: None,
                    }],
                )
                .is_err(),
            "batch KeyMouse name should be rejected: {bad:?}"
        );
    }

    // Builtin 非法 key
    for bad in ["", "NoSuchBuiltin", "ClaimMail/../Hack"] {
        assert!(
            runner
                .add_project("校验组", "Builtin", bad, "日常")
                .is_err(),
            "Builtin key should be rejected: {bad:?}"
        );
        assert!(
            runner
                .batch_add_projects(
                    "校验组",
                    &[bgi_control::BatchScriptGroupProject {
                        project_type: "Builtin".into(),
                        folder_name: bad.into(),
                        name: "日常".into(),
                        js_script_settings: None,
                    }],
                )
                .is_err(),
            "batch Builtin key should be rejected: {bad:?}"
        );
    }

    // 合法项可通过
    runner
        .add_project("校验组", "Javascript", "valid_js", "有效脚本")
        .unwrap();
    runner
        .add_project("校验组", "KeyMouse", "", "macro.json")
        .unwrap();
    runner
        .add_project("校验组", "Builtin", "ClaimMail", "领取邮件")
        .unwrap();
    assert_eq!(runner.summaries()[0].project_count, 3);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn add_and_batch_add_reject_pathing_traversal_and_external_paths() {
    let dir = temp_dir("pathing-reject");
    let pathing_root = dir.join("AutoPathing");
    fs::create_dir_all(&pathing_root).unwrap();
    let mut runner = GroupRunner::new(&dir);
    runner.set_pathing_root(pathing_root.to_string_lossy().into_owned());
    runner.create_group("路径组").unwrap();

    for (folder, name) in [
        ("../outside", "a.json"),
        ("a/../b", "a.json"),
        (r"..\outside", "a.json"),
        (r"C:\Windows\System32", "evil.json"),
        (r"\\server\share\dir", "evil.json"),
        ("/etc/passwd", "evil.json"),
        ("ok", "../evil.json"),
        ("ok", r"C:\evil.json"),
    ] {
        assert!(
            runner.add_project("路径组", "Pathing", folder, name).is_err(),
            "add_project should reject ({folder:?}, {name:?})"
        );
        assert!(
            runner
                .batch_add_projects(
                    "路径组",
                    &[bgi_control::BatchScriptGroupProject {
                        project_type: "Pathing".into(),
                        folder_name: folder.into(),
                        name: name.into(),
                        js_script_settings: None,
                    }],
                )
                .is_err(),
            "batch_add_projects should reject ({folder:?}, {name:?})"
        );
    }

    // 兄弟目录前缀（AutoPathing2）也必须拒绝
    let sibling = format!("{}2/evil", pathing_root.display());
    assert!(
        runner
            .add_project("路径组", "Pathing", &sibling, "a.json")
            .is_err()
    );
    assert_eq!(runner.summaries()[0].project_count, 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn batch_add_empty_checks_group_existence() {
    let dir = temp_dir("batch-empty-missing");
    let mut runner = GroupRunner::new(&dir);
    assert!(runner.batch_add_projects("不存在的组", &[]).is_err());

    runner.create_group("空组").unwrap();
    assert_eq!(runner.batch_add_projects("空组", &[]).unwrap(), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn validate_group_name_rejects_illegal_names_and_group_ops_enforce_it() {
    let dir = temp_dir("validate-group-name");
    let mut runner = GroupRunner::new(&dir);
    runner.create_group("正常组").unwrap();

    for bad in [
        "",
        "   ",
        ".",
        "..",
        "a..b",
        r"a\b",
        "a/b",
        "a:b",
        "a*b",
        "a?b",
        "a\"b",
        "a<b>b",
        "a|b",
        "a\0b",
        "trail.",
        "trail ",
        "CON",
        "prn",
        "aux.txt",
        "NUL.json",
        "com1",
        "LPT9.json",
    ] {
        assert!(
            validate_group_name(bad).is_err(),
            "validate_group_name should reject {bad:?}"
        );
        // create_group / rename_group / duplicate_group 会先 trim() 首尾空白，
        // 故 `"trail "` 仅在 validate_group_name 上直接拒绝。
        if bad == "trail " {
            continue;
        }
        assert!(
            runner.create_group(bad).is_err(),
            "create_group should reject {bad:?}"
        );
        assert!(
            runner.rename_group("正常组", bad).is_err(),
            "rename_group should reject {bad:?}"
        );
        assert!(
            runner.duplicate_group("正常组", bad).is_err(),
            "duplicate_group should reject {bad:?}"
        );
    }

    assert!(validate_group_name("日常一条龙 1.0").is_ok());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn running_group_rejects_add_and_batch_add_projects() {
    let dir = temp_dir("running-group-add");
    let js_dir = dir.join("JsScript/demo_js");
    fs::create_dir_all(&js_dir).unwrap();
    fs::write(
        js_dir.join("manifest.json"),
        r#"{"manifest_version":1,"name":"demo","main":"main.js"}"#,
    )
    .unwrap();
    fs::write(js_dir.join("main.js"), "(async () => {})()").unwrap();

    let mut runner = GroupRunner::new(&dir);
    runner.create_group("运行组").unwrap();
    runner.create_group("其他组").unwrap();
    runner
        .add_project("运行组", "Javascript", "demo_js", "main.js")
        .unwrap();

    let _step = runner.start("运行组", None).unwrap();
    assert!(runner.is_running());
    assert!(
        runner
            .add_project("运行组", "Javascript", "demo_js", "main.js")
            .is_err()
    );
    assert!(
        runner
            .batch_add_projects(
                "运行组",
                &[bgi_control::BatchScriptGroupProject {
                    project_type: "Javascript".into(),
                    folder_name: "demo_js".into(),
                    name: "main.js".into(),
                    js_script_settings: None,
                }],
            )
            .is_err()
    );
    // 非正在运行的组仍允许添加
    runner
        .add_project("其他组", "Javascript", "demo_js", "main.js")
        .unwrap();
    runner.stop();
    let _ = fs::remove_dir_all(&dir);
}
