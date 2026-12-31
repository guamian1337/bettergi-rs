//! 退出重登与千星奇域循环动作。

use bgi_input as input;
use bgi_pathing::PathingHost;
use bgi_task::fight::io::FightLogLevel;

use crate::pathing_host::CorePathingHost;

use super::time_ui::wait_paimon;
use super::{cancelled, click_1080p, find_template, frame_or_none, log};

pub(crate) fn run_exit_and_relogin(host: &mut CorePathingHost) -> Result<(), String> {
    exit_and_relogin(host)
}

pub(crate) fn run_wonderland_cycle(host: &mut CorePathingHost) -> Result<(), String> {
    let _ = host;
    wonderland_cycle(host)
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
    host.cv_ocr.clear_team_cache();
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
    host.cv_ocr.clear_team_cache();
    Ok(())
}
