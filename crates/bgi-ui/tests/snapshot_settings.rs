//! egui_kittest 快照测试（spike）。
//!
//! 和 `bgi-app` 里手写的离屏渲染相比，这里由 kittest 负责：
//! - `run()` 步进到 UI 不再请求重绘（不再靠「跑 3 帧」的经验值）；
//! - `snapshot()` 与 `tests/snapshots/*.png` 做像素比对（默认 YIQ 容差 0.6、0 个像素可失败）；
//! - 失败时输出 `.diff.png` / `.new.png`，`UPDATE_SNAPSHOTS=true` 重新生成基线。
//!
//! 目前只覆盖设置页深/浅两态，验证接线；铺开前需要先解决自绘控件的可访问名。

use bgi_control::{
    PathSummary, ScriptGroupProjectSummary, ScriptGroupSummary, TaskOutcome, TaskReport, TaskState,
    UiSnapshot, WindowCandidate, create_control_bus,
};
use bgi_ui::{BgiAppUi, NavTab};
use egui_kittest::Harness;

struct PreviewState {
    app: BgiAppUi,
    client: bgi_control::ControlClient,
}

fn sample_snapshot() -> UiSnapshot {
    let mut snap = UiSnapshot::default();
    snap.selected_window = Some(WindowCandidate {
        hwnd: 0x1A2B3C,
        title: "原神".to_string(),
        process_name: "YuanShen.exe".to_string(),
        width: 2560,
        height: 1440,
    });
    snap.available_windows = vec![snap.selected_window.clone().unwrap()];
    snap.capturer_active = true;
    snap.triggers_active = true;
    snap.raw_input_active = true;
    snap.config.auto_skip = true;
    snap.config.auto_eat = true;
    snap.config.quick_teleport = true;
    snap.config.pathing_auto_pick = true;
    snap.paths = vec![PathSummary {
        name: "202璃月-渌华池3".to_string(),
        file_path: "璃月/渌华池/202璃月-渌华池3.json".to_string(),
        waypoint_count: 26,
        supported_count: 24,
        skipped_actions: vec!["Combat".to_string()],
    }];
    snap.script_groups = vec![ScriptGroupSummary {
        index: 0,
        name: "日常一条龙".to_string(),
        project_count: 2,
        enabled_count: 2,
        notify_on_complete: false,
        projects: vec![ScriptGroupProjectSummary {
            index: 0,
            name: "202璃月-渌华池3.json".to_string(),
            project_type: "Pathing".to_string(),
            folder_name: "璃月".to_string(),
            enabled: true,
            run_num: 1,
            js_script_settings: None,
        }],
    }];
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
    snap
}

fn render_snapshot(name: &str, tab: NavTab, sub: usize, dark: bool) {
    let (client, _dispatcher, _core) = create_control_bus(sample_snapshot());
    let mut app = BgiAppUi::new();
    app.set_preview_route(tab, sub);

    let mut harness = Harness::builder()
        .with_size(egui::vec2(1120.0, 740.0))
        .with_max_steps(64)
        .with_context_setup(|ctx| BgiAppUi::configure_context(ctx))
        // 默认关掉「无名字控件就 panic」的检查：现有很多自绘控件还没挂 widget_info。
        // 想看清单就跑 `BGI_A11Y_CHECK=1 cargo test -p bgi-ui --test snapshot_settings`。
        .with_accessibility_check(std::env::var("BGI_A11Y_CHECK").is_ok())
        .wgpu()
        .build_ui_state(
            move |ui, state: &mut PreviewState| {
                let _ = state.app.render(ui, &mut state.client);
            },
            PreviewState { app, client },
        );

    let ctx = harness.ctx.clone();
    harness
        .state_mut()
        .app
        .set_preview_theme(&ctx, dark);
    harness.run();
    // 多跑两帧：`Area` 定位依赖当帧的 `content_rect`，首帧可能还没稳定
    harness.run_steps(2);
    harness.snapshot(name);
}

#[test]
fn settings_general_dark_snapshot() {
    render_snapshot("settings-general-dark", NavTab::Settings, 0, true);
}

#[test]
fn settings_general_light_snapshot() {
    render_snapshot("settings-general-light", NavTab::Settings, 0, false);
}
