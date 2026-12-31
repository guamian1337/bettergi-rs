#[allow(unused_imports)]
use super::*;

/// 接近秘境入口并按 F 触发秘境菜单（对齐 C# `ApproachDomainEntrance` + `EnterDomain`）。
pub(super) fn approach_and_open_domain_entrance(
    host: &mut CorePathingHost,
    domain_name: &str,
    short_movement: bool,
) -> Result<(), String> {
    let found = if host.has_interact_f_prompt().unwrap_or(false) {
        true
    } else if domain_name == "芬德尼尔之顶" {
        wait_for_f_prompt_while_moving(host, Some(VK_S), 10, short_movement)?
    } else if domain_name == "无妄引咎密宫" {
        host.key_down(VK_W);
        host.sleep_ms(500);
        host.key_up(VK_W);
        wait_for_f_prompt_while_moving(host, Some(VK_A), 10, short_movement)?
    } else if domain_name == "太山府" {
        wait_for_f_prompt_while_moving(host, None, 10, false)?
    } else {
        wait_for_f_prompt_while_moving(host, Some(VK_W), 10, short_movement)?
    };

    if !found {
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 未检测到秘境「{domain_name}」门口的 [F] 交互图标，尝试直接按 F"),
        );
    }

    // 按 F 直到交互图标消失（确认已打开秘境菜单）
    for _ in 0..8 {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        host.key_tap(VK_F, 50);
        host.sleep_ms(350);
        if !host.has_interact_f_prompt().unwrap_or(false) {
            break;
        }
    }
    Ok(())
}

/// 关闭进本后的「地脉异常 / 点击任意位置关闭」弹窗（对齐 C# `AutoDomainTask.CloseDomainTip`）。
/// 每次仅点击一次，确认弹窗消失后立刻返回，避免多余左键触发角色普攻位移。
pub(super) fn dismiss_leyline_disorder_popup(host: &mut CorePathingHost) -> Result<(), String> {
    let popup_kw = ["地脉异常", "点击任意位置", "点击任意处"];
    let mut clicked_any = false;
    // 秘境刚加载完时弹窗可能延迟 2~4 秒弹出，持续检测最多 20 次 × 400ms
    for attempt in 0..20 {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        if let Some((text, x, y)) = ocr_find_text(host, [0.0, 0.20, 1.0, 0.82], &popup_kw)? {
            host.on_log(LogLevel::Info, format!("AutoDomain: 点击关闭秘境提示「{text}」"));
            // 仅点击一次，不无条件补点第二下，避免弹窗关闭后第二下左键触发普攻位移
            host.mouse_left_click_client(x, y);
            host.sleep_ms(500);
            clicked_any = true;
            if ocr_find_text(host, [0.0, 0.20, 1.0, 0.82], &popup_kw)?.is_none() {
                return Ok(());
            }
            continue;
        }
        if clicked_any {
            return Ok(());
        }
        // 已可看到钥匙 [F] 交互提示说明无弹窗，直接早退
        if attempt >= 4 && host.has_interact_f_prompt().unwrap_or(false) {
            return Ok(());
        }
        host.sleep_ms(400);
    }
    if !clicked_any {
        // 兜底最多点击一次右下角安全点（对齐 C# AutoDomainTask.cs:808）
        host.click_1080p(1515, 892);
        host.sleep_ms(400);
    }
    Ok(())
}

fn has_start_challenge_prompt(host: &mut CorePathingHost) -> Result<bool, String> {
    if host.has_interact_f_prompt().unwrap_or(false) {
        return Ok(true);
    }
    Ok(ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], &["开启", "挑战", "启动"])?.is_some())
}

/// 秘境开启钥匙（第 2 轮及以后「继续挑战」重生几乎贴脸钥匙，禁止直接长按 W 冲过头）：
/// 1. 先原地检测 `[F]` /「启动」；
/// 2. `round > 1` 时用小碎步 `W` 逼近（未命中再小步 `S` 回退防冲过头）；
/// 3. `round == 1` 正常前进找钥匙；
/// 4. 按 `F` 启动并在提示未消失时补按一次。
pub(super) fn approach_and_start_domain_challenge(
    host: &mut CorePathingHost,
    round: u32,
    short_movement: bool,
) -> Result<bool, String> {
    host.sleep_ms(250);
    let mut found = has_start_challenge_prompt(host)?;

    if !found && round > 1 {
        // 第 2 轮及以后重生几乎贴脸钥匙：先小碎步 W 试探，防长按冲过头
        for _ in 0..14 {
            if host.is_cancelled() {
                return Err("已取消".into());
            }
            host.key_down(VK_W);
            host.sleep_ms(180);
            host.key_up(VK_W);
            host.sleep_ms(100);
            if host.has_interact_f_prompt().unwrap_or(false) {
                found = true;
                break;
            }
        }
        if !found && has_start_challenge_prompt(host)? {
            found = true;
        }
        // 万一冲过钥匙，小碎步 S 往回找
        if !found {
            for _ in 0..12 {
                if host.is_cancelled() {
                    return Err("已取消".into());
                }
                host.key_down(VK_S);
                host.sleep_ms(180);
                host.key_up(VK_S);
                host.sleep_ms(100);
                if host.has_interact_f_prompt().unwrap_or(false) {
                    found = true;
                    break;
                }
            }
            if !found && has_start_challenge_prompt(host)? {
                found = true;
            }
        }
    } else if !found {
        found = walk_until_interact_prompt_mode(
            host,
            12,
            &["开启", "挑战", "启动"],
            short_movement,
        )?;
        if !found {
            // 首轮万一冲过钥匙，回退几步兜底
            for _ in 0..10 {
                if host.is_cancelled() {
                    return Err("已取消".into());
                }
                host.key_down(VK_S);
                host.sleep_ms(200);
                host.key_up(VK_S);
                host.sleep_ms(100);
                if host.has_interact_f_prompt().unwrap_or(false) {
                    found = true;
                    break;
                }
            }
        }
    }

    if found {
        host.key_tap(VK_F, 50);
        host.sleep_ms(600);
        if host.has_interact_f_prompt().unwrap_or(false) {
            host.key_tap(VK_F, 50);
            host.sleep_ms(500);
        }
        host.on_log(
            LogLevel::Info,
            format!("AutoDomain: 已按 F 启动第 {round} 轮秘境挑战"),
        );
    } else {
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 第 {round} 轮未检测到钥匙交互提示，尝试原地按 F"),
        );
        host.key_tap(VK_F, 50);
        host.sleep_ms(500);
    }
    Ok(found)
}

pub(super) fn walk_until_interact_prompt_mode(
    host: &mut CorePathingHost,
    timeout_secs: u64,
    keywords: &[&str],
    short_movement: bool,
) -> Result<bool, String> {
    // 优先使用毫秒级 `[F]` 交互图标模板检测；若模板命中直接返回，告别 OCR 慢检测撞墙！
    if wait_for_f_prompt_while_moving(host, Some(VK_W), timeout_secs, short_movement)? {
        return Ok(true);
    }
    // 兜底：若 [F] 模板未命中，再用 OCR 复查一次交互文字
    Ok(ocr_find_text(host, [0.54, 0.35, 0.84, 0.72], keywords)?.is_some())
}

pub(crate) fn wait_for_loading_to_clear(host: &mut CorePathingHost, max_wait_secs: u64) -> Result<(), String> {
    let started = Instant::now();
    let deadline = Duration::from_secs(max_wait_secs);
    // 先给一点时间让黑屏/白屏加载开始出现
    host.sleep_ms(900);
    while started.elapsed() < deadline {
        if host.is_cancelled() {
            return Err("已取消".to_string());
        }
        if !host.detect_loading().unwrap_or(false) {
            host.sleep_ms(400);
            if !host.detect_loading().unwrap_or(false) {
                return Ok(());
            }
        }
        host.sleep_ms(300);
    }
    Ok(())
}

pub(super) fn try_select_sunday_reward(host: &mut CorePathingHost, selected: &str) {
    let idx: usize = match selected.trim() {
        "1" => 0,
        "2" => 1,
        "3" => 2,
        _ => return,
    };
    // 1080p 秘境奖励列表左侧条目 Y 坐标（周日/全开放日 3 行材料）
    let row_y = [295, 385, 475][idx];
    host.on_log(
        LogLevel::Info,
        format!("AutoDomain: 选择周日/全开放奖励序号 {}", idx + 1),
    );
    host.click_1080p(320, row_y);
    host.sleep_ms(500);
}

pub(super) fn try_switch_party_in_domain_lobby(host: &mut CorePathingHost, party_name: &str) -> Result<(), String> {
    let target = party_name.trim();
    if target.is_empty() {
        return Ok(());
    }
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.switch_party",
        fsm = "domain",
        party_name = target,
        matched = tracing::field::Empty
    );
    let _g = span.enter();
    host.on_log(LogLevel::Info, format!("AutoDomain: 尝试切换队伍「{target}」"));

    // 若当前顶部已显示该队伍名，直接跳过切换
    if ocr_find_text(host, [0.05, 0.01, 0.40, 0.12], &[target])?.is_some() {
        span.record("matched", true);
        return Ok(());
    }
    // 点击顶部队伍选择按钮（1080p 左上区域），展开队伍列表后通过 OCR 匹配点击
    host.click_1080p(200, 56);
    host.sleep_ms(600);
    if let Some((_, x, y)) = ocr_find_text(host, [0.04, 0.10, 0.42, 0.88], &[target])? {
        host.mouse_left_click_client(x, y);
        host.sleep_ms(500);
        if let Some((_, cx, cy)) = ocr_find_text(host, [0.55, 0.80, 1.0, 1.0], &["确认", "出战"])? {
            host.mouse_left_click_client(cx, cy);
            host.sleep_ms(600);
        }
        span.record("matched", true);
        host.cv_ocr.clear_team_cache();
        host.on_log(LogLevel::Info, format!("AutoDomain: 已切换队伍为「{target}」"));
    } else {
        span.record("matched", false);
        host.on_log(
            LogLevel::Warn,
            format!("AutoDomain: 未在编队列表找到队伍「{target}」，继续使用当前队伍"),
        );
        host.key_tap(VK_ESCAPE, 40);
        host.sleep_ms(400);
    }
    Ok(())
}

pub(super) fn adjust_camera_toward_east(host: &mut CorePathingHost, angle: f32) -> bool {
    if !(0.0..=360.0).contains(&angle) {
        return false;
    }
    // 收紧到正东 ±2° 以内，避免远距离直走时角度偏差放大导致擦肩而过
    if angle >= 358.0 || angle <= 2.0 {
        return true;
    }
    if angle <= 180.0 {
        let mut move_angle = angle.round() as i32;
        if move_angle > 2 {
            move_angle *= 2;
        }
        host.mouse_move_rel(-move_angle.clamp(1, 360), 0);
    } else {
        let mut move_angle = (360.0 - angle).round() as i32;
        if move_angle > 2 {
            move_angle *= 2;
        }
        host.mouse_move_rel(move_angle.clamp(1, 360), 0);
    }
    false
}
