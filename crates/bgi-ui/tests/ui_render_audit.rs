//! 全界面 + 遮罩真实数据离屏渲染审计测试。
//!
//! 从本机真实 `User/`、`Repos/`、`log/` 目录加载数据，使用 Slint `MinimalSoftwareWindow`
//! 与 `bgi_mask::software::SoftwareMaskRenderer` 渲染所有页面、子标签、弹窗与遮罩覆盖层，
//! 输出 PNG 截图到 `BGI_AUDIT_DIR`（默认 `target/ui_audit/before`）。

use std::cell::{Cell, RefCell};
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bgi_control::{
    CoreConfig, CoreEvent, DomainCatalogEntry, DomainCategory, JsScriptSummary,
    JsSettingControlSummary, LogEntry, LogLevel, PathSummary, RepoCatalogSnapshot,
    RepoEntrySummary, ScriptGroupProjectSummary, ScriptGroupSummary, TaskOutcome, TaskReport,
    TaskState, UiSnapshot, WindowCandidate, create_control_bus,
};
use bgi_mask::software::SoftwareMaskRenderer;
use bgi_mask::{
    MaskDrawingBoard, MaskGroup, MaskShape, MaskSink, Pt, PxSize, RectPx, Rgba, Stroke, TextStyle,
};
use bgi_ui::{
    AppWindow, BgiSlintController, ModalStore, NavTab, ShellStore, ThemeMode,
};
use image::{RgbImage, RgbaImage};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

struct SoftwareAuditPlatform;

thread_local! {
    static LAST_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

impl Platform for SoftwareAuditPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn ensure_platform() {
    thread_local! {
        static INIT: Cell<bool> = const { Cell::new(false) };
    }
    INIT.with(|init| {
        if !init.get() {
            let _ = slint::platform::set_platform(Box::new(SoftwareAuditPlatform));
            init.set(true);
        }
    });
}

fn walk_json_files(root: &Path, dir: &Path, out: &mut Vec<PathSummary>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_json_files(root, &p, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("json") {
            let rel = p
                .strip_prefix(root)
                .unwrap_or(&p)
                .to_string_lossy()
                .replace('\\', "/");
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown")
                .to_string();
            let wp_count = fs::read_to_string(&p)
                .ok()
                .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                .and_then(|v| v.get("positions")?.as_array().map(|a| a.len()))
                .unwrap_or(12);
            out.push(PathSummary {
                name: stem,
                file_path: rel,
                waypoint_count: wp_count,
                supported_count: wp_count,
                skipped_actions: Vec::new(),
            });
        }
    }
}

fn load_real_script_groups(dir: &Path) -> Vec<ScriptGroupSummary> {
    let mut out = Vec::new();
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    paths.sort();
    for p in paths {
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        let Ok(raw) = fs::read_to_string(&p) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let name = v
            .get("name")
            .and_then(|x| x.as_str())
            .unwrap_or("未命名")
            .to_string();
        let index = v.get("index").and_then(|x| x.as_i64()).unwrap_or(out.len() as i64) as i32;
        let mut projects = Vec::new();
        if let Some(arr) = v.get("projects").and_then(|x| x.as_array()) {
            for (i, item) in arr.iter().enumerate() {
                let enabled = item
                    .get("status")
                    .and_then(|x| x.as_str())
                    .map(|s| !s.eq_ignore_ascii_case("Disabled"))
                    .unwrap_or(true);
                projects.push(ScriptGroupProjectSummary {
                    index: item.get("index").and_then(|x| x.as_i64()).unwrap_or(i as i64) as i32,
                    name: item
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    project_type: item
                        .get("type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Pathing")
                        .to_string(),
                    folder_name: item
                        .get("folderName")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .to_string(),
                    enabled,
                    run_num: item.get("runNum").and_then(|x| x.as_i64()).unwrap_or(1) as i32,
                    js_script_settings: item.get("jsScriptSettingsObject").cloned(),
                });
            }
        }
        let enabled_count = projects.iter().filter(|pr| pr.enabled).count();
        out.push(ScriptGroupSummary {
            name,
            index,
            project_count: projects.len(),
            enabled_count,
            notify_on_complete: false,
            task_overrides: Default::default(),
            projects,
        });
    }
    if out.is_empty() {
        let mut custom_ov = bgi_control::GroupTaskOverrides {
            use_custom_tasks: true,
            guild_country: "枫丹".into(),
            ..Default::default()
        };
        let mut dom = bgi_control::AutoDomainConfig::default();
        dom.domain_name = "罪祸的终末".into();
        dom.rounds = 4;
        custom_ov.auto_domain = Some(dom);
        out.push(ScriptGroupSummary {
            name: "默认日常（大号）".into(),
            index: 1,
            project_count: 5,
            enabled_count: 4,
            notify_on_complete: true,
            task_overrides: custom_ov,
            projects: vec![
                ScriptGroupProjectSummary { index: 1, name: "领取邮件".into(), project_type: "Builtin".into(), folder_name: "ClaimMail".into(), enabled: true, run_num: 1, js_script_settings: None },
                ScriptGroupProjectSummary { index: 2, name: "合成浓缩树脂".into(), project_type: "Builtin".into(), folder_name: "CraftCondensedResin".into(), enabled: true, run_num: 1, js_script_settings: None },
                ScriptGroupProjectSummary { index: 3, name: "自动秘境".into(), project_type: "Builtin".into(), folder_name: "AutoDomain".into(), enabled: true, run_num: 1, js_script_settings: None },
                ScriptGroupProjectSummary { index: 4, name: "01-松珀香-皮拉米达城-14个".into(), project_type: "Pathing".into(), folder_name: "地方特产/挪德卡莱/松珀香".into(), enabled: true, run_num: 1, js_script_settings: None },
                ScriptGroupProjectSummary { index: 5, name: "尘歌壶领宝钱".into(), project_type: "Builtin".into(), folder_name: "SereniteaPot".into(), enabled: false, run_num: 1, js_script_settings: None },
            ],
        });
        out.push(ScriptGroupSummary {
            name: "每日采集路线".into(),
            index: 2,
            project_count: 2,
            enabled_count: 2,
            notify_on_complete: false,
            task_overrides: Default::default(),
            projects: vec![
                ScriptGroupProjectSummary { index: 1, name: "探索派遣".into(), project_type: "Builtin".into(), folder_name: "Expedition".into(), enabled: true, run_num: 1, js_script_settings: None },
                ScriptGroupProjectSummary { index: 2, name: "领取每日奖励".into(), project_type: "Builtin".into(), folder_name: "ClaimDailyRewards".into(), enabled: true, run_num: 1, js_script_settings: None },
            ],
        });
    }
    out
}

fn load_real_js_scripts(dir: &Path) -> Vec<JsScriptSummary> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    for p in paths {
        if !p.is_dir() {
            continue;
        }
        let folder_name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_string();
        let manifest_path = p.join("manifest.json");
        let Ok(raw) = fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(m) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let settings_path = p.join("settings.json");
        let mut controls = Vec::new();
        if let Ok(sraw) = fs::read_to_string(&settings_path) {
            if let Ok(serde_json::Value::Array(arr)) = serde_json::from_str(&sraw) {
                for c in arr {
                    let name = c.get("name").and_then(|x| x.as_str()).unwrap_or("").to_string();
                    if name.is_empty() {
                        continue;
                    }
                    let control_type = c
                        .get("type")
                        .and_then(|x| x.as_str())
                        .unwrap_or("input-text")
                        .to_string();
                    let label = c
                        .get("label")
                        .and_then(|x| x.as_str())
                        .unwrap_or(&name)
                        .to_string();
                    let default = c.get("default").cloned();
                    let options = c
                        .get("options")
                        .and_then(|x| x.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    controls.push(JsSettingControlSummary {
                        name,
                        control_type,
                        label,
                        default,
                        options,
                    });
                }
            }
        }
        out.push(JsScriptSummary {
            folder_name,
            name: m
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("JS 脚本")
                .to_string(),
            version: m
                .get("version")
                .and_then(|x| x.as_str())
                .unwrap_or("1.0")
                .to_string(),
            description: m
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            has_settings: !controls.is_empty(),
            controls,
            ..Default::default()
        });
    }
    out
}

fn flatten_repo_node(
    node: &serde_json::Value,
    category: &str,
    prefix: &str,
    out: &mut Vec<RepoEntrySummary>,
    limit: usize,
) {
    if out.len() >= limit {
        return;
    }
    let name = node.get("name").and_then(|x| x.as_str()).unwrap_or("");
    let typ = node.get("type").and_then(|x| x.as_str()).unwrap_or("file");
    let rel_path = if prefix.is_empty() {
        name.to_string()
    } else {
        format!("{prefix}/{name}")
    };
    let is_dir = typ == "directory";
    if !prefix.is_empty() {
        let tags = node
            .get("tags")
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        out.push(RepoEntrySummary {
            rel_path: rel_path.clone(),
            category: category.to_string(),
            parent_folder: prefix.to_string(),
            name: name.to_string(),
            is_dir,
            version: node
                .get("version")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            author: node
                .get("author")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            description: node
                .get("description")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string(),
            tags,
            last_updated: node
                .get("lastUpdated")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            has_update: out.len() % 11 == 0,
            subscribed: out.len() % 7 == 0,
        });
    }
    if is_dir {
        if let Some(children) = node.get("children").and_then(|x| x.as_array()) {
            for ch in children {
                if out.len() >= limit {
                    break;
                }
                flatten_repo_node(ch, category, &rel_path, out, limit);
            }
        }
    }
}

fn load_real_repo(repo_json_path: &Path) -> RepoCatalogSnapshot {
    let Ok(raw) = fs::read_to_string(repo_json_path) else {
        return RepoCatalogSnapshot::default();
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return RepoCatalogSnapshot::default();
    };
    let time = v
        .get("time")
        .and_then(|x| x.as_str())
        .unwrap_or("20261226")
        .to_string();
    let mut entries = Vec::new();
    if let Some(indexes) = v.get("indexes").and_then(|x| x.as_array()) {
        for idx in indexes {
            let cat = idx
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("pathing");
            let cap = entries.len() + 120;
            flatten_repo_node(idx, cat, "", &mut entries, cap);
        }
    }
    let subscribed_paths: Vec<String> = entries
        .iter()
        .filter(|e| e.subscribed)
        .map(|e| e.rel_path.clone())
        .collect();
    let updatable_count = entries.iter().filter(|e| e.has_update).count();
    RepoCatalogSnapshot {
        repo_ready: true,
        repo_folder_name: "bettergi-scripts-list".to_string(),
        repo_time: time,
        updating: false,
        progress_text: String::new(),
        entries: Arc::new(entries),
        subscribed_paths: Arc::new(subscribed_paths),
        updatable_count,
        entries_rev: 1,
        sub_rev: 1,
    }
}

fn load_real_logs(log_path: &Path) -> Vec<LogEntry> {
    let Ok(raw) = fs::read_to_string(log_path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (i, line) in raw.lines().take(60).enumerate() {
        let level = if line.contains("[ERR]") {
            LogLevel::Error
        } else if line.contains("[WRN]") {
            LogLevel::Warn
        } else if line.contains("[DBG]") {
            LogLevel::Debug
        } else {
            LogLevel::Info
        };
        let ts = line
            .strip_prefix('[')
            .and_then(|s| s.split(']').next())
            .unwrap_or("2026-12-27 04:26:48")
            .to_string();
        let msg = line
            .rsplit_once(']')
            .map(|(_, r)| r.trim())
            .unwrap_or(line)
            .to_string();
        out.push(LogEntry {
            seq: (i + 1) as u64,
            elapsed_ms: (i as u64) * 120,
            timestamp: ts,
            level,
            target: "bettergi".to_string(),
            message: msg,
            task_id: None,
            trace_id: None,
            unix_ms: 1798316808000 + (i as u64) * 120,
        });
    }
    out
}

fn build_real_snapshot() -> UiSnapshot {
    let repo_root = Path::new(r"D:\bgiprro\bettergi-rs");
    let user_dir = repo_root.join("User");
    let dist_dir = Path::new(r"C:\Users\guami\Downloads\bettergi-rs-v0.67.0-alpha.1-windows-x64");

    let mut snap = UiSnapshot::default();
    if let Ok(cfg_raw) = fs::read_to_string(user_dir.join("core_config.json")) {
        if let Ok(cfg) = serde_json::from_str::<CoreConfig>(&cfg_raw) {
            snap.config = cfg;
        }
    }

    snap.selected_window = Some(WindowCandidate {
        hwnd: 0x001A2B3C,
        title: "原神".to_string(),
        process_name: "YuanShen.exe".to_string(),
        width: 2560,
        height: 1440,
    });
    snap.available_windows = std::sync::Arc::new(vec![snap.selected_window.clone().unwrap()]);
    snap.capturer_active = true;
    snap.triggers_active = true;
    snap.raw_input_active = true;

    let mut paths = Vec::new();
    walk_json_files(&user_dir.join("AutoPathing"), &user_dir.join("AutoPathing"), &mut paths);
    paths.sort_by(|a, b| a.file_path.cmp(&b.file_path));
    snap.paths = std::sync::Arc::new(paths);
    snap.active_path_file = snap.paths.first().map(|p| p.file_path.clone());

    snap.script_groups = std::sync::Arc::new(load_real_script_groups(&user_dir.join("ScriptGroup")));
    snap.js_scripts = std::sync::Arc::new(load_real_js_scripts(&user_dir.join("JsScript")));

    let mut fight_strategies = Vec::new();
    if let Ok(entries) = fs::read_dir(user_dir.join("AutoFight")) {
        for e in entries.flatten() {
            if let Some(name) = e.file_name().to_str() {
                fight_strategies.push(name.to_string());
            }
        }
    }
    snap.fight_strategies = std::sync::Arc::new(fight_strategies);

    snap.domain_names = std::sync::Arc::new(vec![
        "椛染之庭".to_string(),
        "罪祸的终末".to_string(),
        "褪色的剧场".to_string(),
        "深潮的余响".to_string(),
        "祝圣秘境：虹灵的净土".to_string(),
    ]);
    snap.domain_catalog = std::sync::Arc::new(vec![
        DomainCatalogEntry {
            name: "椛染之庭".to_string(),
            category: DomainCategory::Bless,
            country: "稻妻".to_string(),
            rewards: vec!["绝缘之旗印".to_string(), "追忆之注连".to_string()],
        },
        DomainCatalogEntry {
            name: "罪祸的终末".to_string(),
            category: DomainCategory::Bless,
            country: "枫丹".to_string(),
            rewards: vec!["逐影猎人".to_string(), "黄金剧团".to_string()],
        },
        DomainCatalogEntry {
            name: "褪色的剧场".to_string(),
            category: DomainCategory::Bless,
            country: "枫丹".to_string(),
            rewards: vec!["谐律异想断章".to_string(), "未竟的遐思".to_string()],
        },
    ]);

    snap.repo_catalog = load_real_repo(
        &dist_dir.join("Repos").join("bettergi-scripts-list").join("repo.json"),
    );

    snap.task_state = TaskState::Pathing {
        task_id: 42,
        task_name: snap
            .paths
            .first()
            .map(|p| p.name.clone())
            .unwrap_or_else(|| "01-松珀香-皮拉米达城-14个".to_string()),
        current_index: 7,
        total_points: snap.paths.first().map(|p| p.waypoint_count).unwrap_or(26),
    };
    if let Some(first_group) = snap.script_groups.first() {
        snap.script_group_progress = Some(bgi_control::ScriptGroupProgress {
            group_name: first_group.name.clone(),
            project_name: "01-松珀香-皮拉米达城-14个".to_string(),
            project_index: 4,
            project_total: first_group.projects.len().max(1),
            run_num: 1,
        });
    }
    snap.last_task_report = Some(TaskReport {
        task_id: 41,
        task_name: "自动秘境-椛染之庭".to_string(),
        outcome: TaskOutcome::Success,
        runs_completed: 3,
        runs_requested: 3,
        current_index: None,
        total_points: 0,
        failure: None,
        stage: "完成".to_string(),
        elapsed_ms: 486_000,
    });

    snap
}

fn save_rgb_png(path: &Path, w: u32, h: u32, buf: &[Rgb8Pixel]) {
    let mut img = RgbImage::new(w, h);
    for (i, px) in buf.iter().enumerate() {
        let x = (i as u32) % w;
        let y = (i as u32) / w;
        img.put_pixel(x, y, image::Rgb([px.r, px.g, px.b]));
    }
    img.save(path).expect("save png");
}

fn render_and_save(
    _app: &AppWindow,
    sw_win: &MinimalSoftwareWindow,
    w: u32,
    h: u32,
    out_dir: &Path,
    filename: &str,
) {
    sw_win.set_size(PhysicalSize::new(w, h));
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    let mut rendered_any = false;
    for _ in 0..2 {
        slint::platform::update_timers_and_animations();
        sw_win.request_redraw();
        let drew = sw_win.draw_if_needed(|renderer| {
            renderer.render(&mut buf, w as usize);
        });
        if drew {
            rendered_any = true;
        }
    }
    if rendered_any {
        save_rgb_png(&out_dir.join(filename), w, h, &buf);
    }
    println!("rendered: {}", filename);
}

fn composite_mask_on_bg(
    mask_rgba: &[u8],
    w: u32,
    h: u32,
    bright: bool,
) -> RgbaImage {
    let mut img = RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            // Simulated game background (dark night vs bright snow/sky)
            let (br, bg, bb) = if bright {
                let t = y as f32 / h as f32;
                let r = (210.0 + 35.0 * (1.0 - t)) as u8;
                let g = (224.0 + 25.0 * (1.0 - t)) as u8;
                let b = (238.0 + 14.0 * (1.0 - t)) as u8;
                (r, g, b)
            } else {
                let t = y as f32 / h as f32;
                let r = (28.0 + 22.0 * t) as u8;
                let g = (38.0 + 28.0 * t) as u8;
                let b = (56.0 + 24.0 * t) as u8;
                (r, g, b)
            };
            let idx = ((y * w + x) * 4) as usize;
            // mask_rgba from tiny-skia Pixmap is premultiplied RGBA8
            let sr = mask_rgba[idx] as f32;
            let sg = mask_rgba[idx + 1] as f32;
            let sb = mask_rgba[idx + 2] as f32;
            let sa = mask_rgba[idx + 3] as f32 / 255.0;
            let inv = 1.0 - sa;
            let r = (sr + br as f32 * inv).clamp(0.0, 255.0) as u8;
            let g = (sg + bg as f32 * inv).clamp(0.0, 255.0) as u8;
            let b = (sb + bb as f32 * inv).clamp(0.0, 255.0) as u8;
            img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }
    img
}

fn render_mask_hud_audit(out_dir: &Path, logs: &[LogEntry]) {
    let renderer = SoftwareMaskRenderer::new();
    let w = 1920u32;
    let h = 1080u32;

    // Mirror exact current HUD layout from crates/bgi-app/src/main.rs
    let build_hud = |title: &str, subtitle: Option<&str>, dot_color: Rgba, dot_halo: Rgba| -> Vec<MaskShape> {
        let scale = bgi_mask::asset_scale(w as i32, h as i32).max(0.72);
        let x = (20.0 * w as f32 / 1920.0).max(16.0);
        let bottom_pad = (72.0 * h as f32 / 1080.0).max(20.0);
        let card_w = (460.0 * scale).min((w as f32 - x * 2.0).max(260.0));
        let pad_x = 14.0 * scale;
        let pad_y = 11.0 * scale;

        let recent_logs: Vec<&LogEntry> = logs.iter().rev().take(5).collect::<Vec<_>>().into_iter().rev().collect();
        let header_h = if subtitle.is_some() { 42.0 * scale } else { 22.0 * scale };
        let divider_gap = 8.0 * scale;
        let line_h = 19.5 * scale;
        let logs_h = if recent_logs.is_empty() { 0.0 } else { divider_gap * 2.0 + recent_logs.len() as f32 * line_h };
        let card_h = pad_y * 2.0 + header_h + logs_h;
        let card_y = (h as f32 - bottom_pad - card_h).max(16.0);

        let mut shapes = Vec::new();
        shapes.push(MaskShape::FilledRect {
            bounds: RectPx::new(x, card_y, card_w, card_h),
            fill: Some(Rgba::new(13, 19, 31, 216)),
            stroke: Some(Stroke::new(Rgba::new(255, 255, 255, 54), 1.0)),
            corner_radius_dip: 10.0,
        });
        shapes.push(MaskShape::FilledRect {
            bounds: RectPx::new(
                x + 2.0 * scale,
                card_y + 8.0 * scale,
                3.0 * scale,
                (card_h - 16.0 * scale).max(12.0),
            ),
            fill: Some(dot_color),
            stroke: None,
            corner_radius_dip: 1.5,
        });
        let dot_center = Pt::new(x + pad_x + 5.0 * scale, card_y + pad_y + 10.5 * scale);
        shapes.push(MaskShape::Circle { center: dot_center, radius_px: 6.5 * scale, fill: Some(dot_halo), stroke: None });
        shapes.push(MaskShape::Circle { center: dot_center, radius_px: 3.5 * scale, fill: Some(dot_color), stroke: None });
        let text_x = x + pad_x + 17.0 * scale;
        shapes.push(MaskShape::Text {
            text: title.to_string(),
            origin: Pt::new(text_x, card_y + pad_y + 1.0 * scale),
            style: Some(TextStyle { fg: Some(Rgba::new(248, 250, 252, 250)), font_size_px: Some(16.5 * scale), bg: None, numeric: false }),
        });
        if let Some(sub) = subtitle {
            shapes.push(MaskShape::Text {
                text: sub.to_string(),
                origin: Pt::new(text_x, card_y + pad_y + 22.5 * scale),
                style: Some(TextStyle { fg: Some(Rgba::new(125, 211, 252, 245)), font_size_px: Some(13.0 * scale), bg: None, numeric: false }),
            });
        }
        if !recent_logs.is_empty() {
            let div_y = card_y + pad_y + header_h + divider_gap;
            shapes.push(MaskShape::Line {
                from: Pt::new(x + pad_x, div_y),
                to: Pt::new(x + card_w - pad_x, div_y),
                stroke: Some(Stroke::new(Rgba::new(255, 255, 255, 34), 1.0)),
            });
            let log_start_y = div_y + divider_gap;
            for (i, entry) in recent_logs.iter().enumerate() {
                let color = match entry.level {
                    LogLevel::Error => Rgba::new(248, 113, 113, 250),
                    LogLevel::Warn => Rgba::new(251, 191, 36, 250),
                    _ => Rgba::new(226, 232, 240, 245),
                };
                let text: String = entry.message.chars().take(36).collect();
                shapes.push(MaskShape::Text {
                    text,
                    origin: Pt::new(x + pad_x, log_start_y + i as f32 * line_h),
                    style: Some(TextStyle { fg: Some(color), font_size_px: Some(13.5 * scale), bg: None, numeric: false }),
                });
            }
        }
        shapes
    };

    // 1. HUD on dark & bright game background (cropped to bottom-left 620x340)
    let board = MaskDrawingBoard::new();
    board.set(
        MaskGroup::feature("hud.overlay"),
        build_hud(
            "配置组 · 日常一条龙 [2/5]",
            Some("01-松珀香-皮拉米达城-14个 · 寻路「01-松珀香」[7/26]"),
            Rgba::new(74, 222, 128, 255),
            Rgba::new(74, 222, 128, 64),
        ),
    );
    let snap = board.snapshot();
    let pix = renderer.render_to_pixmap(&snap, PxSize::new(w, h)).expect("render mask");
    let dark_full = composite_mask_on_bg(pix.data(), w, h, false);
    let bright_full = composite_mask_on_bg(pix.data(), w, h, true);
    image::imageops::crop_imm(&dark_full, 0, h - 340, 620, 340)
        .to_image()
        .save(out_dir.join("13_mask_hud_pathing_darkbg.png"))
        .expect("save mask dark");
    image::imageops::crop_imm(&bright_full, 0, h - 340, 620, 340)
        .to_image()
        .save(out_dir.join("13_mask_hud_pathing_brightbg.png"))
        .expect("save mask bright");

    // 2. Combat recognition + HUD full 1080p view
    board.set(
        MaskGroup::recognition("combat.layout"),
        vec![
            MaskShape::Rect { bounds: RectPx::new(1660.0, 240.0, 210.0, 72.0), stroke: Some(Stroke::new(Rgba::LIME_GREEN, 2.0)) },
            MaskShape::Rect { bounds: RectPx::new(1660.0, 336.0, 210.0, 72.0), stroke: Some(Stroke::new(Rgba::RED, 2.0)) },
            MaskShape::Rect { bounds: RectPx::new(1660.0, 432.0, 210.0, 72.0), stroke: Some(Stroke::new(Rgba::RED, 2.0)) },
            MaskShape::Rect { bounds: RectPx::new(1660.0, 528.0, 210.0, 72.0), stroke: Some(Stroke::new(Rgba::RED, 2.0)) },
        ],
    );
    board.set(
        MaskGroup::recognition("combat.team"),
        vec![
            MaskShape::Text { text: "[1] 那维莱特 (当前)".into(), origin: Pt::new(8.0, 8.0), style: Some(TextStyle { fg: Some(Rgba::LIME_GREEN), font_size_px: Some(18.0), bg: Some(Rgba::new(0, 0, 0, 160)), numeric: false }) },
            MaskShape::Text { text: "[2] 芙宁娜 CD:4.2s".into(), origin: Pt::new(8.0, 36.0), style: Some(TextStyle { fg: Some(Rgba::WHITE), font_size_px: Some(18.0), bg: Some(Rgba::new(0, 0, 0, 160)), numeric: false }) },
            MaskShape::Text { text: "[3] 枫原万叶 就绪".into(), origin: Pt::new(8.0, 64.0), style: Some(TextStyle { fg: Some(Rgba::WHITE), font_size_px: Some(18.0), bg: Some(Rgba::new(0, 0, 0, 160)), numeric: false }) },
            MaskShape::Text { text: "[4] 希诺宁 就绪".into(), origin: Pt::new(8.0, 92.0), style: Some(TextStyle { fg: Some(Rgba::WHITE), font_size_px: Some(18.0), bg: Some(Rgba::new(0, 0, 0, 160)), numeric: false }) },
        ],
    );
    let snap2 = board.snapshot();
    let pix2 = renderer.render_to_pixmap(&snap2, PxSize::new(w, h)).expect("render mask combat");
    let combat_full = composite_mask_on_bg(pix2.data(), w, h, false);
    combat_full
        .save(out_dir.join("13_mask_combat_vision_1080p.png"))
        .expect("save mask combat");
    println!("rendered: mask overlays");
}

#[test]
#[ignore]
fn render_all_screens_with_real_data() {
    ensure_platform();
    let out_dir = std::env::var("BGI_AUDIT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(r"D:\bgiprro\bettergi-rs\target\ui_audit\before"));
    fs::create_dir_all(&out_dir).expect("create audit dir");

    let snap = build_real_snapshot();
    let real_logs = load_real_logs(Path::new(
        r"C:\Users\guami\Downloads\bettergi-rs-v0.67.0-alpha.1-windows-x64\log\bettergi-2026-12-27-p9900.log",
    ));
    let (client, _dispatcher, core) = create_control_bus(snap);
    for entry in &real_logs {
        core.emit_event(CoreEvent::Log(entry.clone()));
    }

    let app = AppWindow::new().expect("create Slint AppWindow");
    let sw_win = LAST_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("MinimalSoftwareWindow created");
    let (w, h) = (1200u32, 780u32);
    sw_win.set_size(PhysicalSize::new(w, h));

    let controller = BgiSlintController::attach(&app, client, Box::new(|| {}));
    controller.set_theme(&app, ThemeMode::Dark);
    controller.sync_from_core(&app, true);
    app.show().expect("show AppWindow");

    // 1. Home (Dark, Light, Compact 900x680)
    controller.set_tab(&app, NavTab::Home, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "01_home_dark.png");
    controller.set_theme(&app, ThemeMode::Light);
    render_and_save(&app, &sw_win, w, h, &out_dir, "01_home_light.png");
    controller.set_theme(&app, ThemeMode::Dark);
    render_and_save(&app, &sw_win, 900, 680, &out_dir, "01_home_compact_dark.png");

    // 2. Triggers (all 3 subtabs)
    for (sub, name) in [
        (0, "02_triggers_0_common_dark.png"),
        (1, "02_triggers_1_overlay_dark.png"),
        (2, "02_triggers_2_takeover_dark.png"),
    ] {
        controller.set_tab(&app, NavTab::Triggers, sub);
        render_and_save(&app, &sw_win, w, h, &out_dir, name);
    }

    // 3. Tasks (all 3 subtabs + light one-dragon)
    for (sub, name) in [
        (0, "03_tasks_0_combat_dark.png"),
        (1, "03_tasks_1_onedragon_dark.png"),
        (2, "03_tasks_2_life_dark.png"),
    ] {
        controller.set_tab(&app, NavTab::Tasks, sub);
        render_and_save(&app, &sw_win, w, h, &out_dir, name);
    }
    controller.set_tab(&app, NavTab::Tasks, 1);
    controller.set_theme(&app, ThemeMode::Light);
    render_and_save(&app, &sw_win, w, h, &out_dir, "03_tasks_1_onedragon_light.png");
    controller.set_theme(&app, ThemeMode::Dark);

    // 4. Repo (Dark + Light)
    controller.set_tab(&app, NavTab::Repo, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "04_repo_dark.png");
    controller.set_theme(&app, ThemeMode::Light);
    render_and_save(&app, &sw_win, w, h, &out_dir, "04_repo_light.png");
    controller.set_theme(&app, ThemeMode::Dark);

    // 5. ScriptGroup (Dark + Light, both Steps & Per-Group Task Settings views)
    controller.set_tab(&app, NavTab::ScriptGroup, 0);
    app.global::<bgi_ui::ScriptGroupStore>().set_group_detail_view(0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "05_script_group_dark.png");
    controller.set_theme(&app, ThemeMode::Light);
    render_and_save(&app, &sw_win, w, h, &out_dir, "05_script_group_light.png");
    app.global::<bgi_ui::ScriptGroupStore>().set_group_detail_view(1);
    render_and_save(&app, &sw_win, w, h, &out_dir, "05_script_group_settings_light.png");
    controller.set_theme(&app, ThemeMode::Dark);
    render_and_save(&app, &sw_win, w, h, &out_dir, "05_script_group_settings_dark.png");
    app.global::<bgi_ui::ScriptGroupStore>().set_group_detail_view(0);

    // 6. Scripts
    controller.set_tab(&app, NavTab::Scripts, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "06_scripts_dark.png");

    // 7. Pathing
    controller.set_tab(&app, NavTab::Pathing, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "07_pathing_dark.png");

    // 8. Capture
    controller.set_tab(&app, NavTab::Capture, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "08_capture_0_preview_dark.png");

    // 9. Input
    controller.set_tab(&app, NavTab::Input, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "09_input_dark.png");

    // 10. Logs
    controller.set_tab(&app, NavTab::Logs, 0);
    render_and_save(&app, &sw_win, w, h, &out_dir, "10_logs_dark.png");

    // 11. Settings (all 3 subtabs + light general)
    for (sub, name) in [
        (0, "11_settings_0_general_dark.png"),
        (1, "11_settings_1_notify_dark.png"),
        (2, "11_settings_2_about_dark.png"),
    ] {
        controller.set_tab(&app, NavTab::Settings, sub);
        render_and_save(&app, &sw_win, w, h, &out_dir, name);
    }
    controller.set_tab(&app, NavTab::Settings, 0);
    controller.set_theme(&app, ThemeMode::Light);
    render_and_save(&app, &sw_win, w, h, &out_dir, "11_settings_0_general_light.png");
    controller.set_theme(&app, ThemeMode::Dark);

    // 12. Key Modals
    controller.set_tab(&app, NavTab::ScriptGroup, 0);
    app.global::<ModalStore>().set_add_project_modal_open(true);
    render_and_save(&app, &sw_win, w, h, &out_dir, "12_modal_add_project_dark.png");
    app.global::<ModalStore>().set_add_project_modal_open(false);

    app.global::<ModalStore>().set_confirm_dialog_open(true);
    app.global::<ModalStore>().set_confirm_dialog_title("确认删除配置组".into());
    app.global::<ModalStore>().set_confirm_dialog_message("将永久删除配置组「1」及其 12 个项目配置，此操作不可撤销。".into());
    app.global::<ModalStore>().set_confirm_dialog_confirm_label("确认删除".into());
    app.global::<ModalStore>().set_confirm_dialog_danger(true);
    render_and_save(&app, &sw_win, w, h, &out_dir, "12_modal_confirm_dark.png");
    app.global::<ModalStore>().set_confirm_dialog_open(false);

    app.global::<ShellStore>().set_toast_text("已将 3 条路线加入配置组「1」".into());
    render_and_save(&app, &sw_win, w, h, &out_dir, "12_toast_dark.png");
    app.global::<ShellStore>().set_toast_text("".into());

    // 13. Mask overlays
    render_mask_hud_audit(&out_dir, &real_logs);
}
