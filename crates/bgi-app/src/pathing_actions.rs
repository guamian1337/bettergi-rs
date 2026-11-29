//! 路径动作实现（C# `AutoPathing/Handler` 全量移植，挂在 `CorePathingHost` 上）。
//!
//! 与 [`crate::fight_host`] 的分工：fight_host 提供 FightIo 原语与战斗入口，
//! 本文件实现 bgi-pathing `PathingHost` 的动作方法（挖矿/设时/拾取/四叶印/
//! 钓鱼/重登/千星奇域等）。

use std::time::Duration;

use opencv::core::{MatTraitConst, Vec3b};

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::circular_motion::CircularMotionCalculator;
use bgi_task::fight::avatar::CombatAvatarTable;
use bgi_task::fight::engine::{execute_once, try_switch, use_skill, wait_skill_cd};
use bgi_task::fight::io::{FightIo, FightLogLevel, fight_vk};
use bgi_task::fight::mining::{MINING_ACTIONS, PICK_UP_ACTIONS, pick_up_character_names};
use bgi_task::fight::parser::parse_context;

use crate::combat_vision::avatars_from_team;
use crate::fight_host::{recognize_team_with_retry, run_combat_script_action, run_fight_action};
use crate::fishing_host::FishingHost;
use crate::pathing_host::CorePathingHost;
use bgi_task::FishingConfig;

/// 1080p 逻辑坐标 → 客户区像素缩放。
fn scale_1080p(host: &CorePathingHost, x: i32, y: i32) -> (i32, i32) {
    let (w, h) = input::window_client_size(host.hwnd).unwrap_or((1920, 1080));
    let scale = (w as f32 / 1920.0).min(h as f32 / 1080.0);
    (
        (x as f32 * scale).round() as i32,
        (y as f32 * scale).round() as i32,
    )
}

/// `GameCaptureRegion.GameRegion1080PPosClick`。
fn click_1080p(host: &mut CorePathingHost, x: i32, y: i32) {
    let (cx, cy) = scale_1080p(host, x, y);
    host.mouse_left_click_client(cx, cy);
}

fn move_1080p(host: &mut CorePathingHost, x: i32, y: i32) {
    let (cx, cy) = scale_1080p(host, x, y);
    input::mouse_move_to_client(host.hwnd, cx, cy);
}

fn log(host: &mut CorePathingHost, level: FightLogLevel, message: String) {
    FightIo::log(host, level, message);
}

fn cancelled(host: &CorePathingHost) -> bool {
    FightIo::is_cancelled(host)
}

/// 通用模板探测（assets/index.json `ui.*` 模板，灰度匹配 0.8 阈值）。
fn find_template(
    host: &mut CorePathingHost,
    frame: &opencv::core::Mat,
    template_id: &str,
) -> Result<Option<(i32, i32, f64)>, String> {
    let mut guard = host.cv_ocr.lock().unwrap();
    guard.find_template_step(frame, template_id, 0.8)
}

fn frame_or_none(host: &mut CorePathingHost) -> Option<opencv::core::Mat> {
    host.capture_bgr_frame().ok()
}

pub(crate) fn mouse_middle_click(_host: &mut CorePathingHost) {
    input::mouse_middle_down();
    std::thread::sleep(Duration::from_millis(40));
    input::mouse_middle_up();
}

pub(crate) fn run_combat_script(host: &mut CorePathingHost, script: &str) -> Result<(), String> {
    run_combat_script_action(host, script, None)
}

pub(crate) fn run_fight(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    run_fight_action(host, params)
}

pub(crate) fn run_mining(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    // C# MiningHandler：按队伍命中执行第一条挖矿动作串
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => Vec::new(),
    };
    if team.is_empty() {
        log(
            host,
            FightLogLevel::Warn,
            "挖矿：队伍识别失败，跳过挖矿动作".to_string(),
        );
    } else {
        let mut executed = false;
        for action in MINING_ACTIONS {
            let Ok(script) = parse_context(action, true, None) else {
                continue;
            };
            if script
                .avatar_names
                .iter()
                .any(|name| team.iter().any(|a| &a.name == name))
            {
                let _ = execute_once(host, &script, Some(&mut team.as_mut_slice()));
                executed = true;
                break;
            }
        }
        if !executed {
            log(
                host,
                FightLogLevel::Warn,
                "挖矿：队伍中没有预置挖矿角色".to_string(),
            );
        }
    }
    // C#：参数含 disablePickupAround 时额外执行掉落扫描（行为与命名相反，忠实移植）
    if params.is_some_and(|p| p.to_lowercase().contains("disablepickuparound")) {
        PathingHost::sleep_ms(host, 1000);
        FightIo::pick_drops(host, 15);
    }
    Ok(())
}

pub(crate) fn run_normal_attack(host: &mut CorePathingHost) -> Result<(), String> {
    PathingHost::mouse_left_click(host);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

pub(crate) fn run_elemental_skill(host: &mut CorePathingHost) -> Result<(), String> {
    PathingHost::key_tap(host, fight_vk::ELEMENTAL_SKILL, 40);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

pub(crate) fn run_set_time(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    let Some(params) = params.map(str::trim).filter(|p| !p.is_empty()) else {
        return Ok(());
    };
    let parts: Vec<&str> = params.split(':').collect();
    if parts.len() < 2 {
        return Err(format!(
            "set_time 参数格式错误：{params}（期望 HH:MM[:skip]）"
        ));
    }
    let hour: i32 = parts[0]
        .trim()
        .parse()
        .map_err(|_| format!("set_time 小时解析失败: {}", parts[0]))?;
    let minute: i32 = parts[1]
        .trim()
        .parse()
        .map_err(|_| format!("set_time 分钟解析失败: {}", parts[1]))?;
    let skip_animation = parts.len() < 3 || parts[2].trim().parse::<bool>().unwrap_or(true);
    set_time_dial(host, hour, minute, skip_animation)
}

pub(crate) fn run_pick_around(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    // C# PickAroundHandler：speed 1.1，圈数来自参数（默认 1）
    let turns = params
        .and_then(|p| p.trim().split([',', ';']).next())
        .and_then(|s| s.trim().parse::<i32>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(1);
    let calculator = CircularMotionCalculator::new(1.1);
    let mut old_radius_t: f64 = 0.0;
    let mut angle: f64 = 0.0;
    for i in 0..turns {
        if cancelled(host) {
            return Ok(());
        }
        let info = calculator.get_circle_info(i);
        // MoveToNextStartPoint：x = 新半径 - 旧半径*cos(角)，y = 旧半径*sin(角)
        let move_x: f64 = info.radius_t - old_radius_t * angle.cos();
        let move_y: f64 = old_radius_t * angle.sin();
        PathingHost::mouse_middle_click(host);
        PathingHost::sleep_ms(host, 500);
        move_after_turn(host, fight_vk::MOVE_BACKWARD, (move_y.round() as i32) + 200);
        move_after_turn(host, fight_vk::MOVE_LEFT, move_x.round() as i32);
        move_circle(host, (info.edge_t.round() as u64).max(1));
        old_radius_t = info.radius_t;
        angle = info.end_angle;
    }
    Ok(())
}

pub(crate) fn run_up_down_grab_leaf(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    up_down_grab_leaf(host, params)
}

pub(crate) fn run_fishing(host: &mut CorePathingHost, _params: Option<&str>) -> Result<(), String> {
    let mut fishing_host = FishingHost {
        task_id: host.task_id,
        hwnd: host.hwnd,
        mode: host.mode,
        cancel: host.cancel.clone(),
        capturer: host.capturer.clone(),
        pool: host.pool.clone(),
        cv_ocr: host.cv_ocr.clone(),
        events_tx: host.events_tx.clone(),
        pauses: host.pauses.clone(),
    };
    let report = fishing_host.run_fishing_attempt(false, FishingConfig::default())?;
    log(
        host,
        FightLogLevel::Info,
        format!(
            "钓鱼结束：{:?}（{}/{}，{}ms）",
            report.outcome, report.runs_completed, report.runs_requested, report.elapsed_ms
        ),
    );
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

pub(crate) fn run_pick_up_collect(
    host: &mut CorePathingHost,
    params: Option<&str>,
) -> Result<(), String> {
    pick_up_collect(host, params)
}

pub(crate) fn run_nahida_collect(
    host: &mut CorePathingHost,
    _params: Option<&str>,
) -> Result<(), String> {
    nahida_collect(host)
}

pub(crate) fn run_element_collect(host: &mut CorePathingHost, element: &str) -> Result<(), String> {
    element_collect(host, element)
}

pub(crate) fn run_exit_and_relogin(host: &mut CorePathingHost) -> Result<(), String> {
    exit_and_relogin(host)
}

pub(crate) fn run_wonderland_cycle(host: &mut CorePathingHost) -> Result<(), String> {
    let _ = host;
    wonderland_cycle(host)
}

// ---------------------------------------------------------------------------
// pick_around
// ---------------------------------------------------------------------------

/// `MoveAfterTurn`：点按方向键 → 中键回正 →（可选）前进 ms 毫秒。
fn move_after_turn(host: &mut CorePathingHost, vk: u16, forward_ms: i32) {
    PathingHost::key_tap(host, vk, 40);
    PathingHost::sleep_ms(host, 200);
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 500);
    if forward_ms > 0 {
        PathingHost::key_down(host, fight_vk::MOVE_FORWARD);
        PathingHost::sleep_ms(host, forward_ms as u64);
        PathingHost::key_up(host, fight_vk::MOVE_FORWARD);
        PathingHost::sleep_ms(host, 200);
    }
}

/// `MoveCircle`：按住 A 绕圈，6 次中键回正。
fn move_circle(host: &mut CorePathingHost, edge_t_ms: u64) {
    PathingHost::key_down(host, fight_vk::MOVE_LEFT);
    PathingHost::sleep_ms(host, 30);
    for _ in 0..6 {
        if cancelled(host) {
            break;
        }
        PathingHost::mouse_middle_click(host);
        PathingHost::sleep_ms(host, edge_t_ms);
    }
    PathingHost::key_up(host, fight_vk::MOVE_LEFT);
    PathingHost::sleep_ms(host, 200);
}

// ---------------------------------------------------------------------------
// set_time
// ---------------------------------------------------------------------------

/// `SetTimeTask.DoOnce`：Esc → 时间菜单 → 拨盘 → 确认 →（可选跳过动画）→ 等待完成。
fn set_time_dial(
    host: &mut CorePathingHost,
    hour: i32,
    minute: i32,
    skip_animation: bool,
) -> Result<(), String> {
    const CENTER_X: f64 = 1441.0;
    const CENTER_Y: f64 = 501.6;
    const R1: f64 = 30.0;
    const R2: f64 = 150.0;
    const R3: f64 = 300.0;
    const STEP_DURATION: u64 = 50;

    let h_hours = (hour as f64 + minute as f64 / 60.0).floor() as i32;
    let h = h_hours.rem_euclid(24);
    let m = hour * 60 + minute - h_hours * 60;
    log(
        host,
        FightLogLevel::Info,
        format!("设置时间到 {h} 点 {m} 分"),
    );

    let position = |r: f64, index: f64| -> (f64, f64) {
        let angle = index * std::f64::consts::PI / 720.0;
        (CENTER_X + r * angle.cos(), CENTER_Y + r * angle.sin())
    };

    // Esc → 点击时间入口
    PathingHost::key_tap(host, 0x1B, 40);
    PathingHost::sleep_ms(host, 800);
    click_1080p(host, 50, 700);
    PathingHost::sleep_ms(host, 900);

    // 拨盘：近圈三连点 + 远圈拖拽
    let end = (h + 6) * 60 + m - 20;
    let n = 3;
    for i in (-n + 1)..1 {
        let (x, y) = position(R1, end as f64 + i as f64 * 1440.0 / n as f64);
        move_1080p(host, x.round() as i32, y.round() as i32);
        PathingHost::sleep_ms(host, 50);
        input::mouse_left_down();
        PathingHost::sleep_ms(host, 50);
        input::mouse_left_up();
        PathingHost::sleep_ms(host, STEP_DURATION);
    }
    let (x1, y1) = position(R2, (end + 5) as f64);
    let (x2, y2) = position(R3, (end + 20) as f64 + 0.5);
    move_1080p(host, x1.round() as i32, y1.round() as i32);
    PathingHost::sleep_ms(host, 50);
    input::mouse_left_down();
    PathingHost::sleep_ms(host, 50);
    move_1080p(host, x2.round() as i32, y2.round() as i32);
    PathingHost::sleep_ms(host, 50);
    input::mouse_left_up();
    PathingHost::sleep_ms(host, STEP_DURATION);

    PathingHost::sleep_ms(host, 100);
    move_1080p(host, 1500, 1000);
    PathingHost::sleep_ms(host, 300);
    PathingHost::mouse_left_click(host);

    if skip_animation {
        // 取消调整动画：空白处瞬时点击
        move_1080p(host, 200, 200);
        input::mouse_left_down();
        PathingHost::sleep_ms(host, 10);
        input::mouse_left_up();
        PathingHost::sleep_ms(host, 1010);
        click_1080p(host, 45, 715);
        PathingHost::sleep_ms(host, 100);
        click_1080p(host, 45, 715);
        PathingHost::sleep_ms(host, 200);
        // 跳过动画不总能成功：主界面已出现即完成
        if wait_paimon(host, 10, 1000)? {
            return Ok(());
        }
    }
    PathingHost::sleep_ms(host, 3000);
    // 等待时间切换完成（C# 等 X 关闭按钮出现，这里用主界面可见近似）
    wait_paimon(host, 25, 1000)?;
    return_to_main_ui(host)
}

/// `ReturnMainUiTask` 简化：Esc 直到派蒙图标可见。
fn return_to_main_ui(host: &mut CorePathingHost) -> Result<(), String> {
    for _ in 0..10 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if FightIo::is_in_main_ui(host) {
            return Ok(());
        }
        PathingHost::key_tap(host, 0x1B, 40);
        PathingHost::sleep_ms(host, 1000);
    }
    Ok(())
}

/// 等待主界面（派蒙图标）出现。
fn wait_paimon(host: &mut CorePathingHost, retries: u32, interval_ms: u64) -> Result<bool, String> {
    for _ in 0..retries {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if FightIo::is_in_main_ui(host) {
            return Ok(true);
        }
        PathingHost::sleep_ms(host, interval_ms);
    }
    Ok(false)
}

// ---------------------------------------------------------------------------
// up_down_grab_leaf
// ---------------------------------------------------------------------------

/// `UpDownGrabLeafHandler`：上下搜索四叶印并交互。
fn up_down_grab_leaf(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    const INITIAL_VERTICAL_MOVEMENT: i32 = 1000;
    const MOVEMENT_DIRECTION_CHANGE_INTERVAL: usize = 10;
    const TOTAL_CYCLES: usize = 40;
    const DELAY_BETWEEN_CYCLES: u64 = 100;
    const CONSECUTIVE_DETECTIONS_REQUIRED: usize = 2;
    const DETECTION_DELAY_MS: u64 = 150;

    log(host, FightLogLevel::Info, "尝试寻找四叶印".to_string());
    let mut direction = 1;
    if let Some(p) = params.map(str::trim).filter(|p| !p.is_empty()) {
        direction = if p == "up" { 1 } else { -1 };
    }
    let mut vertical_movement = direction * INITIAL_VERTICAL_MOVEMENT;
    let mut remaining_cycles = TOTAL_CYCLES;
    let mut consecutive = 0usize;

    while remaining_cycles > 0 && !cancelled(host) {
        if remaining_cycles % MOVEMENT_DIRECTION_CHANGE_INTERVAL == 0 {
            vertical_movement = -vertical_movement;
        }
        if detect_leaf(host) {
            consecutive += 1;
            log(
                host,
                FightLogLevel::Info,
                format!("检测到四叶印 ({consecutive}/{CONSECUTIVE_DETECTIONS_REQUIRED})"),
            );
            if consecutive >= CONSECUTIVE_DETECTIONS_REQUIRED {
                interact_with_leaf(host)?;
                return Ok(());
            }
            PathingHost::sleep_ms(host, DETECTION_DELAY_MS);
        } else {
            consecutive = 0;
            PathingHost::mouse_move_rel(host, 0, vertical_movement);
            PathingHost::sleep_ms(host, DELAY_BETWEEN_CYCLES);
            remaining_cycles -= 1;
        }
    }
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 300);
    Err("没有找到四叶印".to_string())
}

/// `DetectLeaf`：三组检测点（原位/右移120/左移104）全部白色（≥245）即命中。
fn detect_leaf(host: &mut CorePathingHost) -> bool {
    let Some(frame) = frame_or_none(host) else {
        return false;
    };
    let scale = (frame.cols() as f32 / 1920.0).min(frame.rows() as f32 / 1080.0);
    let s = |v: i32| (v as f32 * scale).round() as i32;
    let groups: [[(i32, i32); 4]; 3] = [
        [(1500, 1000), (1508, 1041), (1500, 987), (1500, 1010)],
        [(1620, 1000), (1628, 1041), (1620, 987), (1620, 1010)],
        [(1396, 1000), (1404, 1041), (1396, 987), (1396, 1010)],
    ];
    for group in &groups {
        let all_white = group.iter().all(|&(x, y)| {
            let px_x = s(x);
            let px_y = s(y);
            if px_x < 0 || px_y < 0 || px_x >= frame.cols() || px_y >= frame.rows() {
                return false;
            }
            match frame.at_2d::<Vec3b>(px_y, px_x) {
                Ok(px) => px[0] >= 245 && px[1] >= 245 && px[2] >= 245,
                Err(_) => false,
            }
        });
        if all_white {
            return true;
        }
    }
    false
}

/// `InteractWithLeaf`：F 交互 → 中键 → 等待非飞行状态（到终点时空格起飞）。
fn interact_with_leaf(host: &mut CorePathingHost) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "连续检测到四叶印，开始交互".to_string(),
    );
    PathingHost::key_tap(host, 0x46, 40); // InteractionInSomeMode（默认 F）
    PathingHost::sleep_ms(host, 200);
    PathingHost::mouse_middle_click(host);
    for _ in 0..20 {
        if cancelled(host) {
            return Ok(());
        }
        let flying = matches!(
            host.detect_motion_status(),
            Ok(bgi_pathing::MotionStatus::Fly)
        );
        if !flying {
            PathingHost::key_tap(host, fight_vk::JUMP, 40);
            PathingHost::sleep_ms(host, 500);
        } else {
            break;
        }
    }
    PathingHost::sleep_ms(host, 200);
    Ok(())
}

// ---------------------------------------------------------------------------
// pick_up_collect / nahida_collect / element_collect
// ---------------------------------------------------------------------------

/// `PickUpCollectHandler`：万叶/琴聚怪拾取。
/// 参数：空 → 队内第一个万叶/琴；"琴" → 该角色第一条动作；"琴-短E" → 指定动作。
fn pick_up_collect(host: &mut CorePathingHost, params: Option<&str>) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "简易策略：执行聚集材料动作".to_string(),
    );
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };

    let table = CombatAvatarTable::global();
    let mut pickers: Vec<String> = Vec::new();
    if let Some(p) = params.map(str::trim).filter(|p| !p.is_empty()) {
        for command in p.split(',') {
            let trimmed = command.trim();
            if trimmed.is_empty() {
                continue;
            }
            pickers.push(
                table
                    .standardize_name(trimmed)
                    .unwrap_or(trimmed)
                    .to_string(),
            );
        }
    } else {
        for name in pick_up_character_names() {
            if team.iter().any(|a| a.name == name) {
                pickers.push(name.to_string());
                break;
            }
        }
    }

    for picker in pickers {
        // "琴-短E" 形式：基础角色名 + 指定动作
        let (base_name, action_name) = match picker.split_once('-') {
            Some((base, action)) => (base.to_string(), Some(action.to_string())),
            None => (picker.clone(), None),
        };
        let Some(index) = team.iter().position(|a| a.name == base_name) else {
            continue;
        };
        if !try_switch(host, &mut team[index], 4, false).unwrap_or_else(|error| {
            log(host, FightLogLevel::Error, format!("切人失败: {error}"));
            false
        }) {
            continue;
        }
        wait_skill_cd(host, &mut team[index]);

        let mut found = false;
        for action in PICK_UP_ACTIONS {
            let first = action.split(' ').next().unwrap_or("");
            let (action_base, action_suffix) = match first.split_once('-') {
                Some((b, s)) => (b.to_string(), Some(s.to_string())),
                None => (first.to_string(), None),
            };
            let matched = if let Some(wanted) = &action_name {
                action_base == base_name && action_suffix.as_deref() == Some(wanted.as_str())
            } else {
                action_base == base_name
            };
            if !matched {
                continue;
            }
            let Ok(script) = parse_context(action, true, None) else {
                continue;
            };
            let _ = execute_once(host, &script, Some(&mut team.as_mut_slice()));
            found = true;
            break;
        }
        if found {
            PathingHost::sleep_ms(host, 200);
            // 记录 E CD（AfterUseSkill 等价）
            if let Some(cfg) = team[index].config().cloned() {
                let _ = FightIo::read_skill_cd(host, &cfg);
            }
        }
    }
    Ok(())
}

/// `NahidaCollectHandler`：纳西妲长按 E 360° 扫码收集。
fn nahida_collect(host: &mut CorePathingHost) -> Result<(), String> {
    log(
        host,
        FightLogLevel::Info,
        "执行纳西妲长按E转圈拾取".to_string(),
    );
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };
    let Some(nahida_index) = team.iter().position(|a| a.name == "纳西妲") else {
        log(
            host,
            FightLogLevel::Error,
            "队伍中未找到纳西妲角色！".to_string(),
        );
        return Ok(());
    };
    if !try_switch(host, &mut team[nahida_index], 4, false).unwrap_or_else(|error| {
        log(
            host,
            FightLogLevel::Error,
            format!("切人到纳西妲失败: {error}"),
        );
        false
    }) {
        log(host, FightLogLevel::Error, "切人到纳西妲失败".to_string());
        return Ok(());
    }
    wait_skill_cd(host, &mut team[nahida_index]);

    let dpi = PathingHost::dpi_scale(host);
    let x = (400.0 * dpi) as i32;
    let mut y: i32 = -30;
    let mut i = 60;
    // 视角拉到最下面
    PathingHost::mouse_move_rel(host, 0, 10000);
    PathingHost::sleep_ms(host, 200);

    // 按住 E 无死角扫码
    PathingHost::key_down(host, fight_vk::ELEMENTAL_SKILL);
    PathingHost::sleep_ms(host, 200);
    for _ in 0..15 {
        PathingHost::mouse_move_rel(host, x, 500);
        PathingHost::sleep_ms(host, 30);
    }
    while !cancelled(host) && i > 0 {
        i -= 1;
        if i == 40 {
            y -= (20.0 * dpi) as i32;
        }
        PathingHost::mouse_move_rel(host, x, y);
        PathingHost::sleep_ms(host, 30);
    }
    // 按键弹回（finally）
    PathingHost::key_up(host, fight_vk::ELEMENTAL_SKILL);
    if !cancelled(host) {
        PathingHost::sleep_ms(host, 200);
        if let Some(cfg) = team[nahida_index].config().cloned() {
            let _ = FightIo::read_skill_cd(host, &cfg);
        }
    }
    PathingHost::sleep_ms(host, 800);
    PathingHost::mouse_middle_click(host);
    PathingHost::sleep_ms(host, 1000);
    Ok(())
}

/// `ElementalCollectHandler`：按元素配置切人采集（普通攻击或战技）。
fn element_collect(host: &mut CorePathingHost, element: &str) -> Result<(), String> {
    let mut team = match recognize_team_with_retry(host) {
        Ok(recognition) => avatars_from_team(&recognition),
        Err(_) => {
            log(
                host,
                FightLogLevel::Error,
                "队伍识别未初始化成功！".to_string(),
            );
            return Ok(());
        }
    };
    for avatar in team.iter_mut() {
        let Some(cfg) = avatar.config() else {
            continue;
        };
        if cfg.elemental_type.as_deref() != Some(element)
            || (!cfg.normal_attack && !cfg.elemental_skill)
        {
            continue;
        }
        if try_switch(host, avatar, 4, false).unwrap_or_else(|error| {
            log(host, FightLogLevel::Error, format!("切人失败: {error}"));
            false
        }) {
            if cfg.normal_attack {
                // Attack(100)：一次点击 + 200ms
                PathingHost::mouse_left_click(host);
                PathingHost::sleep_ms(host, 200);
            } else if cfg.elemental_skill {
                wait_skill_cd(host, avatar);
                use_skill(host, avatar, false);
            }
        } else {
            log(
                host,
                FightLogLevel::Error,
                format!("切人失败,无法进行{element}元素采集"),
            );
        }
        break;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// exit_and_relogin / wonderland_cycle
// ---------------------------------------------------------------------------

/// auto_wood 探针：菜单/确认/进入游戏模板可见性（复用砍树检测模板组）。
fn auto_wood_observation(
    host: &mut CorePathingHost,
) -> Result<Option<bgi_cv::auto_wood_templates::AutoWoodObservation>, String> {
    host.detect_auto_wood().map(|opt| opt.map(|(obs, _)| obs))
}

fn auto_wood_menu_visible(host: &mut CorePathingHost) -> Result<bool, String> {
    Ok(auto_wood_observation(host)?.is_some_and(|obs| obs.menu.is_some()))
}

fn auto_wood_confirm_visible(host: &mut CorePathingHost) -> Result<bool, String> {
    Ok(auto_wood_observation(host)?.is_some_and(|obs| obs.confirm.is_some()))
}

fn auto_wood_confirm_pos(host: &mut CorePathingHost) -> Result<Option<(i32, i32, f64)>, String> {
    Ok(auto_wood_observation(host)?.and_then(|obs| obs.confirm))
}

fn auto_wood_enter_visible(host: &mut CorePathingHost) -> Result<bool, String> {
    Ok(auto_wood_observation(host)?.is_some_and(|obs| obs.enter_game.is_some()))
}

/// `ExitAndReloginJob`：退出至登录页并重新进入游戏。
fn exit_and_relogin(host: &mut CorePathingHost) -> Result<(), String> {
    log(host, FightLogLevel::Info, "退出至登录页面".to_string());

    // Esc 直到菜单（背包图标）出现
    let mut menu_ok = false;
    for _ in 0..10 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if auto_wood_menu_visible(host)? {
            menu_ok = true;
            break;
        }
        PathingHost::key_tap(host, 0x1B, 40);
        PathingHost::sleep_ms(host, 1200);
    }
    if !menu_ok {
        return Err("退出重登：未检测到菜单界面".to_string());
    }

    // 点击退出按钮（左下角 50, H-50）直到确认弹窗出现
    let mut confirm_ok = false;
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if auto_wood_confirm_visible(host)? {
            confirm_ok = true;
            break;
        }
        let (w, h) = input::window_client_size(host.hwnd).unwrap_or((1920, 1080));
        host.mouse_left_click_client(
            (50.0 * w as f32 / 1920.0) as i32,
            h as i32 - (50.0 * h as f32 / 1080.0) as i32,
        );
        PathingHost::sleep_ms(host, 800);
    }
    if !confirm_ok {
        return Err("退出重登：未检测到退出确认弹窗".to_string());
    }

    // 点击确认直到弹窗消失
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some((x, y, _)) = auto_wood_confirm_pos(host)? else {
            break;
        };
        host.mouse_left_click_client(x, y);
        PathingHost::sleep_ms(host, 1000);
    }
    PathingHost::sleep_ms(host, 1000);

    // 等待进入游戏按钮（最长 120s）
    log(host, FightLogLevel::Info, "点击登录".to_string());
    let mut enter_ok = false;
    for _ in 0..120 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if auto_wood_enter_visible(host)? {
            enter_ok = true;
            break;
        }
        PathingHost::sleep_ms(host, 1000);
    }
    if !enter_ok {
        return Err("未检测进入游戏界面".to_string());
    }

    // 点击进入游戏直到按钮消失
    for _ in 0..120 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        if !auto_wood_enter_visible(host)? {
            break;
        }
        click_1080p(host, 955, 666);
        PathingHost::sleep_ms(host, 1000);
    }

    // 等待主界面
    if wait_paimon(host, 120, 1000)? {
        log(host, FightLogLevel::Info, "退出重新登录结束！".to_string());
    } else {
        log(
            host,
            FightLogLevel::Warn,
            "未检测到主界面，登录可能未完成".to_string(),
        );
    }
    PathingHost::sleep_ms(host, 500);
    Ok(())
}

/// `EnterAndExitWonderlandJob`：进入千星奇域并返回提瓦特。
fn wonderland_cycle(host: &mut CorePathingHost) -> Result<(), String> {
    log(host, FightLogLevel::Info, "进入千星奇域".to_string());

    // F6 直到千星奇域界面出现
    let mut opened = false;
    for _ in 0..10 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 1000);
            continue;
        };
        if find_template(host, &frame, "ui.wonderland.close")?.is_some() {
            opened = true;
            break;
        }
        PathingHost::key_tap(host, 0x75, 40); // F6
        PathingHost::sleep_ms(host, 1000);
    }
    if !opened {
        return Err("千星奇域：未检测到千星奇域界面".to_string());
    }

    // 点击一个奇域（680,310）直到黑确认按钮出现
    let mut confirmed = false;
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 800);
            continue;
        };
        if find_template(host, &frame, "ui.artifact_salvage.black_confirm")?.is_some() {
            confirmed = true;
            break;
        }
        click_1080p(host, 680, 310);
        PathingHost::sleep_ms(host, 800);
    }
    if !confirmed {
        return Err("千星奇域：未检测到确认弹窗".to_string());
    }

    // 点击黑确认直到弹窗消失
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 1000);
            continue;
        };
        let Some((x, y, _)) = find_template(host, &frame, "ui.artifact_salvage.black_confirm")?
        else {
            break;
        };
        host.mouse_left_click_client(x, y);
        PathingHost::sleep_ms(host, 1000);
    }
    PathingHost::sleep_ms(host, 1000);

    // 等待千星奇域大厅主界面
    if wait_paimon(host, 120, 1000)? {
        log(
            host,
            FightLogLevel::Error,
            "已进入千星奇域大厅，准备返回提瓦特".to_string(),
        );
    } else {
        log(
            host,
            FightLogLevel::Warn,
            "未检测到主界面，可能未处于千星奇域".to_string(),
        );
    }
    PathingHost::sleep_ms(host, 500);

    // Esc 直到返回提瓦特按钮出现
    let mut back_ok = false;
    for _ in 0..20 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 800);
            continue;
        };
        if find_template(host, &frame, "ui.back_teyvat")?.is_some() {
            back_ok = true;
            break;
        }
        PathingHost::key_tap(host, 0x1B, 40);
        PathingHost::sleep_ms(host, 800);
    }
    if !back_ok {
        return Err("千星奇域：未检测到返回提瓦特按钮".to_string());
    }

    // 点击返回提瓦特直到黑确认出现
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 800);
            continue;
        };
        if find_template(host, &frame, "ui.artifact_salvage.black_confirm")?.is_some() {
            break;
        }
        if let Some((x, y, _)) = find_template(host, &frame, "ui.back_teyvat")? {
            host.mouse_left_click_client(x, y);
        }
        PathingHost::sleep_ms(host, 800);
    }
    // 点击确认直到消失
    for _ in 0..5 {
        if cancelled(host) {
            return Err("已取消".to_string());
        }
        let Some(frame) = frame_or_none(host) else {
            PathingHost::sleep_ms(host, 1000);
            continue;
        };
        let Some((x, y, _)) = find_template(host, &frame, "ui.artifact_salvage.black_confirm")?
        else {
            break;
        };
        host.mouse_left_click_client(x, y);
        PathingHost::sleep_ms(host, 1000);
    }
    PathingHost::sleep_ms(host, 1000);

    if wait_paimon(host, 120, 1000)? {
        log(host, FightLogLevel::Info, "已返回提瓦特".to_string());
    } else {
        log(
            host,
            FightLogLevel::Warn,
            "未检测到主界面，可能未处于提瓦特".to_string(),
        );
    }
    PathingHost::sleep_ms(host, 500);
    Ok(())
}
