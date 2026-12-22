use std::path::PathBuf;

use bgi_control::ScriptRepoConfig;

use super::checkout::{subscribe_and_checkout, unsubscribe_paths};
use super::index::{
    add_update_markers, build_repo_catalog_snapshot, calculate_repo_overlap_ratio,
    clear_has_update_for_paths, parse_subscription_uri,
};

fn temp_dir(tag: &str) -> PathBuf {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("bgi_repo_{tag}_{nonce}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn parses_bettergi_import_uri_and_json_array() {
    let paths = parse_subscription_uri(r#"["pathing/矿物/水晶块"]"#).unwrap();
    assert_eq!(paths, vec!["pathing/矿物/水晶块"]);

    // Base64 of `["js/AutoWood","pathing/矿物"]` -> WyJqcy9BdXRvV29vZCIsInBhdGhpbmcv55+L54mpIl0=
    let uri = "bettergi://script?import=WyJqcy9BdXRvV29vZCIsInBhdGhpbmcv55%2BL54mpIl0%3D";
    // Test URL-encoded JSON inside Base64:
    let raw_json = r#"["js/AutoWood","combat/01.txt"]"#;
    let b64 = "WyJqcy9BdXRvV29vZCIsImNvbWJhdC8wMS50eHQiXQ==";
    let uri2 = format!("bettergi://script?import={b64}");
    let parsed = parse_subscription_uri(&uri2).unwrap();
    assert_eq!(parsed, vec!["js/AutoWood", "combat/01.txt"]);
    let _ = (uri, raw_json);
}

#[test]
fn calculates_overlap_and_marks_and_clears_updates() {
    let old_json = r#"{
        "time": "20260101",
        "indexes": [
            {
                "name": "pathing",
                "type": "directory",
                "children": [
                    {
                        "name": "矿物",
                        "type": "directory",
                        "children": [
                            { "name": "a.json", "type": "file", "lastUpdated": "2026-01-01 00:00:00" }
                        ]
                    }
                ]
            }
        ]
    }"#;
    let new_json = r#"{
        "time": "20260201",
        "indexes": [
            {
                "name": "pathing",
                "type": "directory",
                "children": [
                    {
                        "name": "矿物",
                        "type": "directory",
                        "children": [
                            { "name": "a.json", "type": "file", "lastUpdated": "2026-02-01 00:00:00" },
                            { "name": "b.json", "type": "file", "lastUpdated": "2026-02-01 00:00:00" }
                        ]
                    }
                ]
            }
        ]
    }"#;

    let ratio = calculate_repo_overlap_ratio(old_json, new_json);
    assert!((ratio - 1.0).abs() < 1e-6);

    let marked = add_update_markers(old_json, new_json);
    let root = temp_dir("markers");
    std::fs::write(root.join("repo_updated.json"), &marked).unwrap();
    let user_dir = root.join("User");
    let repos_dir = root.join("Repos");
    std::fs::create_dir_all(&user_dir).unwrap();
    std::fs::create_dir_all(repos_dir.join("bettergi-scripts-list")).unwrap();
    std::fs::write(repos_dir.join("bettergi-scripts-list/repo_updated.json"), &marked).unwrap();

    let cfg = ScriptRepoConfig::default();
    let snap = build_repo_catalog_snapshot(&repos_dir, &user_dir, &cfg, false, String::new());
    assert!(snap.repo_ready);
    assert_eq!(snap.entries.len(), 2);
    assert!(snap.entries.iter().all(|e| e.has_update));

    clear_has_update_for_paths(
        &repos_dir.join("bettergi-scripts-list"),
        &["pathing/矿物/a.json".to_string()],
    );
    let snap2 = build_repo_catalog_snapshot(&repos_dir, &user_dir, &cfg, false, String::new());
    let a = snap2.entries.iter().find(|e| e.name == "a.json").unwrap();
    let b = snap2.entries.iter().find(|e| e.name == "b.json").unwrap();
    assert!(!a.has_update);
    assert!(b.has_update);

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn checkout_preserves_js_saved_files_and_resolves_packages() {
    let root = temp_dir("checkout");
    let repos_dir = root.join("Repos");
    let repo_dir = repos_dir.join("bettergi-scripts-list");
    let user_dir = root.join("User");

    let js_src = repo_dir.join("repo/js/MyTool");
    let pkg_src = repo_dir.join("packages/utils");
    std::fs::create_dir_all(&js_src).unwrap();
    std::fs::create_dir_all(&pkg_src).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();

    std::fs::write(
        repo_dir.join("repo.json"),
        r#"{"time":"2026","indexes":[{"name":"js","type":"directory","children":[{"name":"MyTool","type":"directory"}]}]}"#,
    )
    .unwrap();
    std::fs::write(
        js_src.join("manifest.json"),
        r#"{"manifest_version":1,"name":"MyTool","version":"1.0","main":"main.js","saved_files":["user_data.json"]}"#,
    )
    .unwrap();
    std::fs::write(
        js_src.join("main.js"),
        r#"import { helper } from "packages/utils/helper.js"; helper();"#,
    )
    .unwrap();
    std::fs::write(pkg_src.join("helper.js"), "export function helper() {}").unwrap();

    // 预置用户存档文件
    let dest_js = user_dir.join("JsScript/MyTool");
    std::fs::create_dir_all(&dest_js).unwrap();
    std::fs::write(dest_js.join("user_data.json"), r#"{"count":42}"#).unwrap();

    let cfg = ScriptRepoConfig::default();
    let (ok, fail) = subscribe_and_checkout(
        &repos_dir,
        &user_dir,
        &cfg,
        &["js/MyTool".to_string()],
    )
    .unwrap();
    assert_eq!((ok, fail), (1, 0));
    assert_eq!(
        std::fs::read_to_string(dest_js.join("user_data.json")).unwrap(),
        r#"{"count":42}"#
    );
    assert!(dest_js.join("packages/utils/helper.js").is_file());

    let removed = unsubscribe_paths(
        &repos_dir,
        &user_dir,
        &cfg,
        &["js/MyTool".to_string()],
        true,
    )
    .unwrap();
    assert_eq!(removed, 1);
    assert!(!dest_js.exists());

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn parses_repo_json_with_explicit_null_fields() {
    let root = temp_dir("null_fields");
    let repos_dir = root.join("Repos");
    let repo_dir = repos_dir.join("bettergi-scripts-list");
    let user_dir = root.join("User");
    std::fs::create_dir_all(&repo_dir).unwrap();
    std::fs::create_dir_all(&user_dir).unwrap();

    std::fs::write(
        repo_dir.join("repo.json"),
        r#"{
            "time": null,
            "indexes": [
                {
                    "name": "js",
                    "type": "directory",
                    "children": [
                        {
                            "name": "食材加工极速版",
                            "type": "directory",
                            "version": null,
                            "author": null,
                            "authors": null,
                            "description": null,
                            "tags": null,
                            "lastUpdated": null,
                            "children": null
                        }
                    ]
                },
                {
                    "name": "combat",
                    "type": "directory",
                    "children": [
                        {
                            "name": "0命火神净土副本.txt",
                            "type": "file",
                            "version": "20260211014952",
                            "author": "",
                            "authors": null,
                            "description": "test",
                            "tags": ["玛薇卡"],
                            "lastUpdated": "2026-02-11 01:49:52"
                        }
                    ]
                }
            ]
        }"#,
    )
    .unwrap();

    let cfg = ScriptRepoConfig::default();
    let snap = build_repo_catalog_snapshot(&repos_dir, &user_dir, &cfg, false, String::new());
    assert!(snap.repo_ready);
    assert_eq!(snap.entries.len(), 2);
    assert!(snap.entries.iter().any(|e| e.rel_path == "js/食材加工极速版"));
    assert!(snap.entries.iter().any(|e| e.rel_path == "combat/0命火神净土副本.txt"));

    let _ = std::fs::remove_dir_all(&root);
}
