//! 全量离屏渲染快照（仅测试）。
//!
//! 把「每个页面 × 每个子标签 × 深/浅主题」逐一渲染成 PNG，并对每张图做最小校验
//! （非纯色、非全黑、有效颜色数），避免出现「截图成功但其实是空帧」的假绿。
//!
//! 运行方式：
//! ```text
//! BGI_UI_SHOTS_DIR=./target/ui-shots \
//!   cargo test -p bgi-app --bin bettergi render_all_pages_offscreen -- --ignored --nocapture
//! ```
//! 该测试不依赖窗口句柄，使用 Slint `MinimalSoftwareWindow` 软件光栅，可在无头环境跑。

use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;

use bgi_control::{
    LogLevel, PathSummary, RepoCatalogSnapshot, RepoEntrySummary, ScriptGroupProjectSummary,
    ScriptGroupSummary, TaskOutcome, TaskReport, TaskState, UiSnapshot, WindowCandidate,
    create_control_bus,
};
use bgi_ui::{AppWindow, BgiSlintController, NavTab, ThemeMode};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter, WindowEvent};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

struct OffscreenPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for OffscreenPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

thread_local! {
    static OFFSCREEN_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

fn ensure_offscreen_window() -> Result<Rc<MinimalSoftwareWindow>, String> {
    OFFSCREEN_WINDOW.with(|slot| {
        if let Some(win) = slot.borrow().as_ref() {
            return Ok(win.clone());
        }
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(OffscreenPlatform {
            window: win.clone(),
        }))
        .map_err(|e| format!("初始化 Slint 软件离屏平台失败: {e}"))?;
        *slot.borrow_mut() = Some(win.clone());
        Ok(win)
    })
}

/// 页面路由：(文件名前缀, 页面, 子标签下标)
fn routes() -> Vec<(&'static str, NavTab, usize)> {
    vec![
        ("01-home", NavTab::Home, 0),
        ("03-triggers-basic", NavTab::Triggers, 0),
        ("04-triggers-overlay", NavTab::Triggers, 1),
        ("05-triggers-leases", NavTab::Triggers, 2),
        ("06-tasks-combat", NavTab::Tasks, 0),
        ("07-tasks-daily", NavTab::Tasks, 1),
        ("08-tasks-life-macro", NavTab::Tasks, 2),
        ("09-tasks-growth", NavTab::Tasks, 3),
        ("10-tasks-results", NavTab::Tasks, 4),
        ("11-repo", NavTab::Repo, 0),
        ("12-script-group", NavTab::ScriptGroup, 0),
        ("13-scripts-js", NavTab::Scripts, 0),
        ("14-scripts-keymouse", NavTab::Scripts, 1),
        ("15-pathing", NavTab::Pathing, 0),
        ("16-capture-preview", NavTab::Capture, 0),
        ("17-capture-cvdebug", NavTab::Capture, 1),
        ("18-input", NavTab::Input, 0),
        ("19-logs", NavTab::Logs, 0),
        ("20-settings-general", NavTab::Settings, 0),
        ("21-settings-performance", NavTab::Settings, 1),
        ("22-settings-notify", NavTab::Settings, 2),
        ("23-settings-about", NavTab::Settings, 3),
    ]
}

/// 构造一份「有数据」的快照：空白快照只能验证骨架，验证不了列表/文字折行/滚动。
fn sample_snapshot() -> UiSnapshot {
    let mut snap = UiSnapshot::default();
    snap.selected_window = Some(WindowCandidate {
        hwnd: 0x1A2B3C,
        title: "原神".to_string(),
        process_name: "YuanShen.exe".to_string(),
        width: 2560,
        height: 1440,
    });
    snap.available_windows = std::sync::Arc::new(vec![
        snap.selected_window.clone().unwrap(),
        WindowCandidate {
            hwnd: 0x1A2B3D,
            title: "云·原神".to_string(),
            process_name: "GenshinImpactCloud.exe".to_string(),
            width: 1920,
            height: 1080,
        },
    ]);
    snap.capturer_active = true;
    snap.triggers_active = true;
    snap.raw_input_active = true;
    snap.preview_enabled = true;
    snap.active_path_file = Some("璃月/202璃月-渌华池3.json".to_string());
    snap.config.auto_skip = true;
    snap.config.auto_eat = true;
    snap.config.quick_teleport = true;
    snap.config.pathing_auto_pick = true;

    snap.fight_strategies = std::sync::Arc::new(vec![
        "万达国际.txt".to_string(),
        "那芙万白.txt".to_string(),
        "雷九万班.json".to_string(),
    ]);
    snap.paths = std::sync::Arc::new(vec![
        PathSummary {
            name: "202璃月-渌华池3".to_string(),
            file_path: "璃月/渌华池/202璃月-渌华池3.json".to_string(),
            waypoint_count: 26,
            supported_count: 24,
            skipped_actions: vec!["Combat".to_string()],
        },
        PathSummary {
            name: "椴木速刷".to_string(),
            file_path: "枫丹/木材/[枫丹] 椴木x9.json".to_string(),
            waypoint_count: 9,
            supported_count: 9,
            skipped_actions: vec![],
        },
        PathSummary {
            name: "紫晶块".to_string(),
            file_path: "矿物/紫晶块/鸣神岛.json".to_string(),
            waypoint_count: 14,
            supported_count: 14,
            skipped_actions: vec![],
        },
        PathSummary {
            name: "根目录路线".to_string(),
            file_path: "root-route.json".to_string(),
            waypoint_count: 3,
            supported_count: 3,
            skipped_actions: vec![],
        },
    ]);

    snap.script_groups = std::sync::Arc::new(vec![
        ScriptGroupSummary {
            index: 0,
            name: "日常一条龙".to_string(),
            project_count: 3,
            enabled_count: 2,
            notify_on_complete: false,
            task_overrides: Default::default(),
            projects: vec![
                ScriptGroupProjectSummary {
                    index: 0,
                    name: "202璃月-渌华池3.json".to_string(),
                    project_type: "Pathing".to_string(),
                    folder_name: "璃月".to_string(),
                    enabled: true,
                    run_num: 1,
                    js_script_settings: None,
                },
                ScriptGroupProjectSummary {
                    index: 1,
                    name: "自动领取邮件".to_string(),
                    project_type: "Javascript".to_string(),
                    folder_name: "AutoClaimMail".to_string(),
                    enabled: true,
                    run_num: 1,
                    js_script_settings: None,
                },
                ScriptGroupProjectSummary {
                    index: 2,
                    name: "战斗策略-万达国际".to_string(),
                    project_type: "Combat".to_string(),
                    folder_name: String::new(),
                    enabled: false,
                    run_num: 2,
                    js_script_settings: None,
                },
            ],
        },
        ScriptGroupSummary {
            index: 1,
            name: "周本".to_string(),
            project_count: 1,
            enabled_count: 1,
            notify_on_complete: false,
            task_overrides: Default::default(),
            projects: vec![ScriptGroupProjectSummary {
                index: 0,
                name: "周本-散兵.json".to_string(),
                project_type: "Pathing".to_string(),
                folder_name: "周本".to_string(),
                enabled: true,
                run_num: 1,
                js_script_settings: None,
            }],
        },
    ]);
    snap.script_group_progress = Some(bgi_control::ScriptGroupProgress {
        group_name: "日常一条龙".to_string(),
        project_name: "202璃月-渌华池3.json".to_string(),
        project_index: 0,
        project_total: 3,
        run_num: 1,
    });

    snap.repo_catalog = RepoCatalogSnapshot {
        repo_ready: true,
        repo_folder_name: "bettergi-scripts-list".to_string(),
        repo_time: "2026-12-01 22:10".to_string(),
        updating: false,
        progress_text: String::new(),
        updatable_count: 2,
        entries_rev: 1,
        sub_rev: 1,
        subscribed_paths: std::sync::Arc::new(vec![
            "pathing/璃月/渌华池/202璃月-渌华池3.json".to_string(),
            "js/AutoClaimMail".to_string(),
        ]),
        entries: std::sync::Arc::new(vec![
            RepoEntrySummary {
                rel_path: "pathing/璃月/渌华池/202璃月-渌华池3.json".to_string(),
                category: "Pathing".to_string(),
                parent_folder: "璃月/渌华池".to_string(),
                name: "202璃月-渌华池3".to_string(),
                is_dir: false,
                version: "1.4.2".to_string(),
                author: "社区作者".to_string(),
                description: "沿渌华池顺时针一圈，含 3 处战斗点与 2 处采集点".to_string(),
                tags: vec!["璃月".to_string(), "采集".to_string()],
                last_updated: "2026-11-28".to_string(),
                has_update: true,
                subscribed: true,
            },
            RepoEntrySummary {
                rel_path: "js/AutoClaimMail".to_string(),
                category: "Javascript".to_string(),
                parent_folder: "js".to_string(),
                name: "自动领取邮件".to_string(),
                is_dir: true,
                version: "2.0.1".to_string(),
                author: "社区作者".to_string(),
                description: "登录后自动领取邮件附件并清理已读邮件".to_string(),
                tags: vec!["日常".to_string()],
                last_updated: "2026-11-20".to_string(),
                has_update: false,
                subscribed: true,
            },
        ]),
    };

    let js_scripts = vec![
        bgi_control::JsScriptSummary {
            folder_name: "AutoClaimMail".to_string(),
            name: "自动领取邮件".to_string(),
            version: "2.0.1".to_string(),
            description: "登录后自动领取邮件附件".to_string(),
            has_settings: true,
            controls: vec![bgi_control::JsSettingControlSummary {
                name: "mode".to_string(),
                control_type: "select".to_string(),
                label: "领取模式".to_string(),
                default: Some(serde_json::json!("all")),
                options: vec!["all".to_string(), "unread".to_string()],
            }],
            user_settings: serde_json::json!({ "mode": "all" }),
        },
        // 多几条数据才能看出列表的列对齐与行距（只有一行时任何布局都"看着没问题"）。
        bgi_control::JsScriptSummary {
            folder_name: "AutoDomain".to_string(),
            name: "自动秘境".to_string(),
            version: "1.4.0".to_string(),
            description: "按配置的顺序循环刷取秘境，支持原粹树脂不足时自动停止".to_string(),
            has_settings: true,
            controls: vec![],
            user_settings: serde_json::Value::Null,
        },
        bgi_control::JsScriptSummary {
            folder_name: "AutoLeyLine".to_string(),
            name: "自动地脉花".to_string(),
            version: "0.9.2".to_string(),
            description: "自动寻路到地脉花并领取奖励".to_string(),
            has_settings: false,
            controls: vec![],
            user_settings: serde_json::Value::Null,
        },
        bgi_control::JsScriptSummary {
            folder_name: "WoodGather".to_string(),
            name: "自动砍树".to_string(),
            version: "3.11.0".to_string(),
            description: "沿路线采集木材与食材，背包满时自动清理".to_string(),
            has_settings: true,
            controls: vec![],
            user_settings: serde_json::Value::Null,
        },
        bgi_control::JsScriptSummary {
            folder_name: "FishSteady".to_string(),
            name: "稳定钓鱼".to_string(),
            version: "1.0.0".to_string(),
            description: "按张力条节奏提竿".to_string(),
            has_settings: false,
            controls: vec![],
            user_settings: serde_json::Value::Null,
        },
    ];
    snap.js_scripts = std::sync::Arc::new(js_scripts);
    snap.key_mouse_scripts = std::sync::Arc::new(vec![
        "每日委托连点".to_string(),
        "钓鱼循环".to_string(),
        "尘歌壶收菜".to_string(),
    ]);

    snap.task_state = TaskState::Pathing {
        task_id: 42,
        task_name: "202璃月-渌华池3".to_string(),
        current_index: 7,
        total_points: 26,
    };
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
    snap.domain_names = std::sync::Arc::new(vec!["椛染之庭".to_string(), "铭记之谷".to_string()]);
    snap.capture_stats = bgi_control::CaptureStats {
        captured_frames: 18_442,
        source_width: 2560,
        source_height: 1440,
        last_capture_ms: 6.8,
        measured_fps: 30.0,
    };
    snap.runtime_metrics = bgi_control::RuntimeMetricsSnapshot {
        submitted: 18_442,
        completed: 18_430,
        dropped: 3,
        deadline_hit_rate: 0.997,
        average_queue_delay_us: 1_240,
        ..Default::default()
    };
    snap.runtime_metrics.recognition = bgi_control::StageMetricsSnapshot {
        samples: 18_430,
        total_ms: 41_500.0,
        max_ms: 88.0,
    };
    snap
}

/// 一个测试视口：像素尺寸 + 缩放（points = pixels / ppp）。
#[derive(Debug, Clone, Copy)]
struct Viewport {
    w: u32,
    h: u32,
    ppp: f32,
}

impl Viewport {
    const fn new(w: u32, h: u32, ppp: f32) -> Self {
        Self { w, h, ppp }
    }

    fn label(self) -> String {
        format!("{}x{}@{:.2}", self.w, self.h, self.ppp)
    }
}

/// 离屏渲染一帧 Slint UI，返回 RGBA8 像素。
fn render_route(
    snap: &UiSnapshot,
    tab: NavTab,
    sub: usize,
    dark: bool,
    vp: Viewport,
) -> Result<(Vec<u8>, u32, u32), String> {
    let (w, h, ppp) = (vp.w, vp.h, vp.ppp);
    let sw_win = ensure_offscreen_window()?;
    sw_win.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: ppp });
    sw_win.set_size(PhysicalSize::new(w, h));

    let (client, _dispatcher, core) = create_control_bus(snap.clone());
    for (level, target, msg) in [
        (LogLevel::Info, "Capture", "已绑定窗口 原神 (2560x1440)，WGC 会话建立"),
        (LogLevel::Info, "Trigger", "实时触发已启用：自动拾取 / 自动剧情 / 自动吃药"),
        (LogLevel::Warn, "Pathing", "前方坡度较大，尝试绕行或攀爬"),
        (LogLevel::Info, "Pathing", "寻路「202璃月-渌华池3」第 7/26 点"),
        (
            LogLevel::Error,
            "Cv",
            "SIFT 地图定位失败：inliers=6 < 15，退化为圆形范围估计",
        ),
        (LogLevel::Debug, "Input", "按键 F 按下 42ms 后释放"),
    ] {
        core.emit_log(level, target, msg);
    }

    let app = AppWindow::new().map_err(|e| format!("AppWindow::new: {e}"))?;
    let controller = BgiSlintController::attach(&app, client, Box::new(|| {}));
    controller.set_tab(&app, tab, sub);
    controller.set_theme(&app, if dark { ThemeMode::Dark } else { ThemeMode::Light });
    controller.sync_from_core(&app, true);
    app.show().map_err(|e| format!("app.show: {e}"))?;

    slint::platform::update_timers_and_animations();
    let mut rgb_buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    sw_win.draw_if_needed(|renderer| {
        renderer.render(&mut rgb_buf, w as usize);
    });

    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for px in rgb_buf {
        rgba.extend_from_slice(&[px.r, px.g, px.b, 255]);
    }
    Ok((rgba, w, h))
}

/// 画面统计：均值亮度 + 不同颜色数（用于「空帧/纯色帧」检测）。
fn frame_stats(rgba: &[u8]) -> (f32, usize) {
    use std::collections::HashSet;
    let mut sum = 0u64;
    let mut colors = HashSet::new();
    for px in rgba.chunks_exact(4) {
        sum += (px[0] as u64 + px[1] as u64 + px[2] as u64) / 3;
        if colors.len() < 4096 {
            colors.insert((px[0], px[1], px[2]));
        }
    }
    let luma = sum as f32 / (rgba.len() / 4).max(1) as f32;
    (luma, colors.len())
}

#[derive(Debug, Clone, Copy)]
struct Shot {
    luma: f32,
    colors: usize,
}

/// 渲染 + 断言「不是空帧」+ 落盘。
fn render_and_save(
    snap: &UiSnapshot,
    tab: NavTab,
    sub: usize,
    dark: bool,
    vp: Viewport,
    file: &Path,
) -> Shot {
    let (rgba, w, h) = render_route(snap, tab, sub, dark, vp)
        .unwrap_or_else(|e| panic!("render {} failed: {e}", file.display()));
    let (luma, colors) = frame_stats(&rgba);
    assert!(
        luma > 3.0,
        "{} 画面接近全黑: luma={luma}",
        file.display()
    );
    assert!(
        colors > 24,
        "{} 画面近乎纯色（渲染很可能没生效）: colors={colors}",
        file.display()
    );
    let img = image::RgbaImage::from_raw(w, h, rgba).expect("rgba buffer size");
    img.save(file).expect("save png");
    Shot {
        luma,
        colors,
    }
}

fn shots_dir() -> std::path::PathBuf {
    let dir = std::env::var("BGI_UI_SHOTS_DIR").unwrap_or_else(|_| "target/ui-shots".to_string());
    let dir = std::path::PathBuf::from(dir);
    std::fs::create_dir_all(&dir).expect("create shots dir");
    dir
}

#[test]
#[ignore = "renders every UI page offscreen to PNG"]
fn render_all_pages_offscreen() {
    let out_dir = shots_dir();
    let snap = sample_snapshot();
    let mut manifest = String::from("file\ttheme\tsize\tluma\tcolors\n");
    let mut rendered = 0usize;
    let vp = Viewport::new(1120, 740, 1.0);

    for dark in [true, false] {
        let theme = if dark { "dark" } else { "light" };
        for (slug, tab, sub) in routes() {
            let file = out_dir.join(format!("{theme}-{slug}.png"));
            let s = render_and_save(&snap, tab, sub, dark, vp, &file);
            manifest.push_str(&format!(
                "{}\t{theme}\t{}\t{:.2}\t{}\n",
                file.display(),
                vp.label(),
                s.luma,
                s.colors
            ));
            rendered += 1;
        }
    }

    // 窄窗口（< 1120px）回归：主栏 + 侧栏挤压是最容易出裁切的地方
    for (slug, tab, sub) in [
        ("01-home", NavTab::Home, 0),
        ("06-tasks-combat", NavTab::Tasks, 0),
        ("15-pathing", NavTab::Pathing, 0),
        ("20-settings-general", NavTab::Settings, 0),
        ("03-triggers-basic", NavTab::Triggers, 0),
    ] {
        let narrow = Viewport::new(860, 620, 1.0);
        let file = out_dir.join(format!("narrow-{slug}.png"));
        let s = render_and_save(&snap, tab, sub, true, narrow, &file);
        manifest.push_str(&format!(
            "{}\tnarrow\t{}\t{:.2}\t{}\n",
            file.display(),
            narrow.label(),
            s.luma,
            s.colors
        ));
        rendered += 1;
    }

    std::fs::write(out_dir.join("manifest.tsv"), manifest).expect("write manifest");
    println!(
        "rendered {rendered} offscreen frames into {}",
        out_dir.display()
    );
}

/// 分辨率 / DPI 矩阵：同一组页面在不同窗口尺寸与缩放下的表现。
///
/// 覆盖：画中画 360×260、最小窗 860×620、默认 1120×740、1440×900、
/// 以及 1080p@150% / 1440p@200%（points 相同、像素不同）。
#[test]
#[ignore = "renders UI across a resolution/DPR matrix"]
fn render_resolution_matrix_offscreen() {
    let out_dir = shots_dir().join("matrix");
    std::fs::create_dir_all(&out_dir).expect("create matrix dir");
    let snap = sample_snapshot();

    let viewports = [
        Viewport::new(360, 260, 1.0),   // 画中画（与 ui_host.rs PIP_WIDTH/PIP_HEIGHT_WITH_PREVIEW 一致）
        Viewport::new(860, 620, 1.0),   // 最小窗
        Viewport::new(1120, 740, 1.0),  // 默认窗
        Viewport::new(1440, 900, 1.0),  // 大窗
        Viewport::new(1920, 1080, 1.5), // 1080p @150%
        Viewport::new(2560, 1440, 2.0), // 1440p @200%
    ];

    // PiP 走独立分支，单独渲染
    let mut pip_snap = snap.clone();
    pip_snap.pip_active = true;

    let pages = [
        ("home", NavTab::Home, 0),
        ("tasks", NavTab::Tasks, 0),
        ("pathing", NavTab::Pathing, 0),
        ("settings", NavTab::Settings, 0),
        ("logs", NavTab::Logs, 0),
        ("triggers", NavTab::Triggers, 0),
        ("script-group", NavTab::ScriptGroup, 0),
        ("repo", NavTab::Repo, 0),
    ];

    let mut manifest = String::from("file\tviewport\tpage\tluma\tcolors\n");
    let mut rendered = 0usize;
    for vp in viewports {
        for (slug, tab, sub) in pages {
            let file = out_dir.join(format!("{}-{slug}.png", vp.label().replace('@', "ppp")));
            let s = render_and_save(&snap, tab, sub, true, vp, &file);
            manifest.push_str(&format!(
                "{}\t{}\t{slug}\t{:.2}\t{}\n",
                file.display(),
                vp.label(),
                s.luma,
                s.colors
            ));
            rendered += 1;
        }
        let file = out_dir.join(format!("{}-pip.png", vp.label().replace('@', "ppp")));
        let s = render_and_save(&pip_snap, NavTab::Home, 0, true, vp, &file);
        manifest.push_str(&format!(
            "{}\t{}\tpip\t{:.2}\t{}\n",
            file.display(),
            vp.label(),
            s.luma,
            s.colors
        ));
        rendered += 1;
    }

    std::fs::write(out_dir.join("manifest.tsv"), manifest).expect("write manifest");
    println!(
        "rendered {rendered} resolution-matrix frames into {}",
        out_dir.display()
    );
}

/// 单页快速渲染：改一个控件就跑这张，避免每次都渲 50 帧。
///
/// 环境变量：`BGI_SHOT_TAB`（home|one-dragon|triggers|tasks|repo|script-group|scripts|
/// pathing|capture|input|logs|settings）、`BGI_SHOT_SUB`、`BGI_SHOT_SIZE`（如 `1120x740`）、
/// `BGI_SHOT_PPP`、`BGI_SHOT_OUT`、`BGI_SHOT_LIGHT=1`、`BGI_SHOT_PIP=1`。
#[test]
#[ignore = "renders one UI page offscreen (fast iteration)"]
fn render_single_page_offscreen() {
    let tab = match std::env::var("BGI_SHOT_TAB").unwrap_or_else(|_| "home".into()).as_str() {
        "one-dragon" => NavTab::ScriptGroup,
        "triggers" => NavTab::Triggers,
        "tasks" => NavTab::Tasks,
        "repo" => NavTab::Repo,
        "script-group" => NavTab::ScriptGroup,
        "scripts" => NavTab::Scripts,
        "pathing" => NavTab::Pathing,
        "capture" => NavTab::Capture,
        "input" => NavTab::Input,
        "logs" => NavTab::Logs,
        "settings" => NavTab::Settings,
        _ => NavTab::Home,
    };
    let sub: usize = std::env::var("BGI_SHOT_SUB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let size = std::env::var("BGI_SHOT_SIZE").unwrap_or_else(|_| "1120x740".into());
    let (w, h) = size
        .split_once('x')
        .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
        .expect("BGI_SHOT_SIZE like 1120x740");
    let ppp: f32 = std::env::var("BGI_SHOT_PPP")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);
    let dark = std::env::var("BGI_SHOT_LIGHT").is_err();
    let out = std::env::var("BGI_SHOT_OUT")
        .unwrap_or_else(|_| "target/ui-shots/_single.png".to_string());

    let mut snap = sample_snapshot();
    if std::env::var("BGI_SHOT_PIP").is_ok() {
        snap.pip_active = true;
    }
    let vp = Viewport::new(w, h, ppp);
    let shot = render_and_save(&snap, tab, sub, dark, vp, Path::new(&out));
    println!(
        "{} {} -> {out} (luma {:.1}, colors {})",
        vp.label(),
        if dark { "dark" } else { "light" },
        shot.luma,
        shot.colors
    );
}
