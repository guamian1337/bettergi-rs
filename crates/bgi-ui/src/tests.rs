use super::*;

#[test]
fn splits_pathing_folder_and_name_cleanly() {
    assert_eq!(
        split_pathing_folder_and_name(r"璃月\采集\101.json"),
        ("璃月/采集".to_string(), "101.json".to_string())
    );
    assert_eq!(
        split_pathing_folder_and_name("single.json"),
        (String::new(), "single.json".to_string())
    );
    assert_eq!(
        relative_pathing_path(
            r"D:\bgiprro\bettergi-scripts-list\repo\pathing\其他\木材伐木点\[枫丹] 椴木x9.json",
            r"d:\bgiprro\bettergi-scripts-list\repo\pathing\"
        ),
        "其他/木材伐木点/[枫丹] 椴木x9.json"
    );
}

#[test]
fn builds_default_values_for_js_controls() {
    let controls = vec![
        JsSettingControlSummary {
            name: "mode".into(),
            control_type: "select".into(),
            label: "模式".into(),
            default: Some(serde_json::json!("fast")),
            options: vec!["safe".into(), "fast".into()],
        },
        JsSettingControlSummary {
            name: "enabled".into(),
            control_type: "checkbox".into(),
            label: "开启".into(),
            default: None,
            options: vec![],
        },
    ];
    let defaults = default_values_from_controls(&controls);
    assert_eq!(defaults["mode"], "fast");
    assert_eq!(defaults["enabled"], false);
}

#[test]
fn folder_tree_groups_hierarchy_and_matches_prefixes() {
    let snapshot = Arc::new(UiSnapshot {
        paths: vec![
            PathSummary {
                name: "路线1".into(),
                file_path: r"矿物\紫晶块\鸣神岛.json".into(),
                waypoint_count: 5,
                supported_count: 5,
                skipped_actions: vec![],
            },
            PathSummary {
                name: "路线2".into(),
                file_path: r"矿物\魔晶矿\蒙德.json".into(),
                waypoint_count: 4,
                supported_count: 4,
                skipped_actions: vec![],
            },
            PathSummary {
                name: "根路线".into(),
                file_path: "root.json".into(),
                waypoint_count: 2,
                supported_count: 2,
                skipped_actions: vec![],
            },
        ],
        ..Default::default()
    });
    let mut cache = PathingUiCache::default();
    cache.sync(&snapshot);
    assert_eq!(cache.root_direct_count, 1);
    assert_eq!(cache.tree_roots.len(), 1);
    assert_eq!(cache.tree_roots[0].name, "矿物");
    assert_eq!(cache.tree_roots[0].total_count, 2);
    assert_eq!(cache.tree_roots[0].children.len(), 2);

    cache.ensure_main_filtered("", "矿物", false);
    assert_eq!(cache.main_filtered, vec![0, 1]);

    cache.ensure_main_filtered("", "矿物", true);
    assert!(cache.main_filtered.is_empty());

    cache.ensure_main_filtered("", "__ROOT__", false);
    assert_eq!(cache.main_filtered, vec![2]);

    assert!(folder_matches_filter("蒙德/收集", "蒙德", false));
    assert!(!folder_matches_filter("蒙德2/收集", "蒙德", false));
}
