//! Slint 离屏渲染冒烟测试（设置页深/浅双主题）。
//!
//! 使用 Slint 内置 `MinimalSoftwareWindow` 在无头环境下渲染设置页，
//! 校验帧缓冲非全黑、非纯色且浅色主题亮度高于深色主题。

use std::cell::RefCell;
use bgi_ui::ShellStore;
use std::collections::HashSet;
use std::rc::Rc;
use std::cell::Cell;

use bgi_control::{
    PathSummary, ScriptGroupProjectSummary, ScriptGroupSummary, TaskOutcome, TaskReport, TaskState,
    UiSnapshot, WindowCandidate, create_control_bus,
};
use bgi_ui::{AppWindow, BgiSlintController, NavTab, ThemeMode};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{ComponentHandle, PhysicalSize, Rgb8Pixel};

struct SoftwareTestPlatform;

thread_local! {
    static LAST_WINDOW: RefCell<Option<Rc<MinimalSoftwareWindow>>> = const { RefCell::new(None) };
}

impl Platform for SoftwareTestPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        let win = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        LAST_WINDOW.with(|slot| *slot.borrow_mut() = Some(win.clone()));
        Ok(win)
    }
}

fn ensure_software_platform() {
    thread_local! {
        static INIT: Cell<bool> = const { Cell::new(false) };
    }
    INIT.with(|init| {
        if !init.get() {
            let _ = slint::platform::set_platform(Box::new(SoftwareTestPlatform));
            init.set(true);
        }
    });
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
    snap.available_windows = std::sync::Arc::new(vec![snap.selected_window.clone().unwrap()]);
    snap.capturer_active = true;
    snap.triggers_active = true;
    snap.raw_input_active = true;
    snap.config.auto_skip = true;
    snap.config.auto_eat = true;
    snap.config.quick_teleport = true;
    snap.config.pathing_auto_pick = true;
    snap.paths = std::sync::Arc::new(vec![PathSummary {
        name: "202璃月-渌华池3".to_string(),
        file_path: "璃月/渌华池/202璃月-渌华池3.json".to_string(),
        waypoint_count: 26,
        supported_count: 24,
        skipped_actions: vec!["Combat".to_string()],
    }]);
    snap.script_groups = std::sync::Arc::new(vec![ScriptGroupSummary {
        index: 0,
        name: "日常一条龙".to_string(),
        project_count: 2,
        enabled_count: 2,
        notify_on_complete: false,
        task_overrides: Default::default(),
        projects: vec![ScriptGroupProjectSummary {
            index: 0,
            name: "202璃月-渌华池3.json".to_string(),
            project_type: "Pathing".to_string(),
            folder_name: "璃月".to_string(),
            enabled: true,
            run_num: 1,
            js_script_settings: None,
        }],
    }]);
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

fn render_stats(tab: NavTab, sub: usize, dark: bool) -> (f32, usize) {
    ensure_software_platform();
    let (client, _dispatcher, _core) = create_control_bus(sample_snapshot());

    let app = AppWindow::new().expect("create Slint AppWindow");
    let sw_win = LAST_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("MinimalSoftwareWindow created");
    let (w, h) = (1120u32, 740u32);
    sw_win.set_size(PhysicalSize::new(w, h));

    let controller = BgiSlintController::attach(&app, client, Box::new(|| {}));
    controller.set_tab(&app, tab, sub);
    controller.set_theme(&app, if dark { ThemeMode::Dark } else { ThemeMode::Light });
    controller.sync_from_core(&app, true);
    app.show().expect("show AppWindow");

    slint::platform::update_timers_and_animations();
    let mut buf = vec![Rgb8Pixel::default(); (w * h) as usize];
    sw_win.draw_if_needed(|renderer| {
        renderer.render(&mut buf, w as usize);
    });

    let mut sum = 0u64;
    let mut colors = HashSet::new();
    for px in &buf {
        sum += (px.r as u64 + px.g as u64 + px.b as u64) / 3;
        if colors.len() < 4096 {
            colors.insert((px.r, px.g, px.b));
        }
    }
    let luma = sum as f32 / buf.len().max(1) as f32;
    (luma, colors.len())
}

#[test]
fn settings_general_dark_and_light_render() {
    let (dark_luma, dark_colors) = render_stats(NavTab::Settings, 0, true);
    assert!(dark_luma > 3.0, "深色设置页近乎全黑: luma={dark_luma}");
    assert!(dark_colors > 16, "深色设置页颜色过少: colors={dark_colors}");

    let (light_luma, light_colors) = render_stats(NavTab::Settings, 0, false);
    assert!(light_luma > dark_luma, "浅色主题应比深色主题更亮: light={light_luma}, dark={dark_luma}");
    assert!(light_colors > 16, "浅色设置页颜色过少: colors={light_colors}");
}

#[test]
fn toast_renders_compactly_and_clears() {
    ensure_software_platform();
    let (client, _dispatcher, _core) = create_control_bus(sample_snapshot());

    let app = AppWindow::new().expect("create Slint AppWindow");
    let sw_win = LAST_WINDOW
        .with(|slot| slot.borrow().clone())
        .expect("MinimalSoftwareWindow created");
    let (w, h) = (1120u32, 740u32);
    sw_win.set_size(PhysicalSize::new(w, h));

    let controller = BgiSlintController::attach(&app, client, Box::new(|| {}));
    controller.set_tab(&app, NavTab::Settings, 0);
    controller.set_theme(&app, ThemeMode::Dark);
    controller.sync_from_core(&app, true);
    app.show().expect("show AppWindow");

    let render_frame = |buf: &mut [Rgb8Pixel]| {
        slint::platform::update_timers_and_animations();
        sw_win.draw_if_needed(|renderer| {
            renderer.render(buf, w as usize);
        });
    };

    let mut base = vec![Rgb8Pixel::default(); (w * h) as usize];
    render_frame(&mut base);

    app.global::<ShellStore>().set_toast_text("测试紧凑通知".into());
    app.global::<ShellStore>().set_toast_is_error(false);
    let mut with_toast = vec![Rgb8Pixel::default(); (w * h) as usize];
    render_frame(&mut with_toast);

    let changed_pixels = base
        .iter()
        .zip(with_toast.iter())
        .filter(|(a, b)| a != b)
        .count();
    let total_pixels = (w * h) as usize;
    assert!(changed_pixels > 200, "Toast 未渲染到帧缓冲: changed={changed_pixels}");
    assert!(
        changed_pixels * 100 < total_pixels * 12,
        "Toast 占用面积过大（疑似高度未约束）: changed={changed_pixels}/{total_pixels}"
    );

    app.global::<ShellStore>().set_toast_text("".into());
    let mut cleared = vec![Rgb8Pixel::default(); (w * h) as usize];
    render_frame(&mut cleared);
    assert_eq!(base, cleared, "Toast 清除后画面应恢复原样");
}
