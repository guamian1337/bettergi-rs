#[allow(unused_imports)]
use super::*;
use super::domain_entry::{adjust_camera_toward_east, wait_for_loading_to_clear, walk_until_interact_prompt_mode};

/// 对齐 C# `AutoDomainTask.FindPetrifiedTree` + `WalkToPressF`：
/// 1. 中键回正视角；
/// 2. 借助小地图相机朝向将视角锁定到正东方向（360°/0°）；
/// 3. 借助 `bgi_tree.onnx` 检测石化古树，持续保持正东视角并左右移动使树居中；
/// 4. 径直前进直至出现石化古树 `[F]` 交互提示。
pub(super) fn walk_to_petrified_tree(
    host: &mut CorePathingHost,
    cfg: &AutoDomainConfig,
) -> Result<bool, String> {
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.find_tree",
        fsm = "domain",
        short_movement = cfg.short_movement,
        found = tracing::field::Empty
    );
    let _g = span.enter();
    let tree_kw = ["石化古树", "接触", "领取", "古树"];

    // 1. 中键回正视角
    host.mouse_middle_click();
    host.sleep_ms(900);

    // 2. 先将相机朝向锁定到正东方向（对齐 C# LockCameraToEastTask）
    let mut continuous_east = 0u32;
    let east_deadline = Instant::now() + Duration::from_secs(6);
    while Instant::now() < east_deadline {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        if let Ok(Some(frame)) = host.capture_raw_frame() {
            let angle_opt = {
                let mut guard = host.cv_ocr.lock().unwrap();
                guard
                    .detect_camera_orientation_step(
                        frame.data.as_slice(),
                        frame.width,
                        frame.height,
                        frame.format.is_bgr24(),
                    )
                    .ok()
                    .flatten()
            };
            if let Some(angle) = angle_opt {
                if adjust_camera_toward_east(host, angle) {
                    continuous_east += 1;
                    if continuous_east >= 4 {
                        host.on_log(
                            LogLevel::Info,
                            format!("AutoDomain: 已锁定东方向视角 (angle={angle:.1}°)"),
                        );
                        break;
                    }
                } else {
                    continuous_east = 0;
                }
            }
        }
        host.sleep_ms(80);
    }

    // 3. YOLO 检测石化古树并横向对齐到屏幕中心（对齐 C# MoveAvatarHorizontallyTask）
    let mut left_down = false;
    let mut right_down = false;
    let mut no_detect_count = 0u32;
    let mut prev_key = VK_A;
    let mut oscillate_count = 0u32;
    let target_oscillate = u32::from(cfg.left_right_move_times.clamp(2, 8));
    let align_deadline = Instant::now() + Duration::from_secs(24);
    let mut aligned = false;
    let mut yolo_failed = false;

    while Instant::now() < align_deadline {
        if host.is_cancelled() {
            if left_down {
                host.key_up(VK_A);
            }
            if right_down {
                host.key_up(VK_D);
            }
            return Err("已取消".into());
        }
        let Some(frame) = host.capture_raw_frame()? else {
            host.sleep_ms(60);
            continue;
        };
        let middle_x = (frame.width as f32) * 0.5;
        let detect_res = {
            let mut guard = host.cv_ocr.lock().unwrap();
            guard.detect_petrified_tree_and_camera_step(
                frame.data.as_slice(),
                frame.width,
                frame.height,
                frame.format.is_bgr24(),
            )
        };
        let (tree_box, cam_angle) = match detect_res {
            Ok(v) => v,
            Err(err) => {
                host.on_log(
                    LogLevel::Warn,
                    format!("AutoDomain: 石化古树视觉模型不可用，回退直走试探: {err}"),
                );
                yolo_failed = true;
                break;
            }
        };

        // 持续保持正东视角
        let east_aligned = cam_angle
            .map(|angle| adjust_camera_toward_east(host, angle))
            .unwrap_or(true);

        if let Some((tx, _ty, tw, _th, conf)) = tree_box {
            no_detect_count = 0;
            let tree_mid_x = tx + tw * 0.5;
            if tx + tw < middle_x && !cfg.short_movement {
                oscillate_count = 0;
                if right_down {
                    host.key_up(VK_D);
                    right_down = false;
                }
                if !left_down {
                    host.key_down(VK_A);
                    left_down = true;
                }
            } else if tx > middle_x && !cfg.short_movement {
                oscillate_count = 0;
                if left_down {
                    host.key_up(VK_A);
                    left_down = false;
                }
                if !right_down {
                    host.key_down(VK_D);
                    right_down = true;
                }
            } else {
                // 古树已覆盖屏幕中线：松开长按，小碎步精确居中（对齐 C# MoveAvatarHorizontallyTask）
                if right_down {
                    host.key_up(VK_D);
                    prev_key = VK_D;
                    right_down = false;
                }
                if left_down {
                    host.key_up(VK_A);
                    prev_key = VK_A;
                    left_down = false;
                }
                if (tree_mid_x - middle_x).abs() <= 3.0 && east_aligned {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "AutoDomain: 已精准对准石化古树中心 (tree_x={tree_mid_x:.0}, mid={middle_x:.0}, conf={conf:.2})"
                        ),
                    );
                    aligned = true;
                    break;
                } else if tree_mid_x < middle_x {
                    if prev_key == VK_D {
                        oscillate_count += 1;
                    }
                    host.key_down(VK_A);
                    host.sleep_ms(60);
                    host.key_up(VK_A);
                    prev_key = VK_A;
                } else {
                    if prev_key == VK_A {
                        oscillate_count += 1;
                    }
                    host.key_down(VK_D);
                    host.sleep_ms(60);
                    host.key_up(VK_D);
                    prev_key = VK_D;
                }
                if oscillate_count >= target_oscillate && east_aligned {
                    host.on_log(
                        LogLevel::Info,
                        format!(
                            "AutoDomain: 石化古树小碎步居中完成 (tree_x={tree_mid_x:.0}, mid={middle_x:.0}, oscillate={oscillate_count}, conf={conf:.2})"
                        ),
                    );
                    aligned = true;
                    break;
                }
            }
        } else {
            oscillate_count = 0;
            no_detect_count += 1;
            // 视野未看到古树：先向左巡逻，再向右巡逻
            let patrol_right = (no_detect_count / 30) % 2 == 1;
            if patrol_right {
                if left_down {
                    host.key_up(VK_A);
                    left_down = false;
                }
                if !right_down {
                    host.key_down(VK_D);
                    right_down = true;
                }
            } else {
                if right_down {
                    host.key_up(VK_D);
                    right_down = false;
                }
                if !left_down {
                    host.key_down(VK_A);
                    left_down = true;
                }
            }
        }
        host.sleep_ms(60);
    }

    if left_down {
        host.key_up(VK_A);
    }
    if right_down {
        host.key_up(VK_D);
    }

    if aligned {
        host.key_down(VK_W);
        host.sleep_ms(60);
        host.key_up(VK_W);
        host.sleep_ms(400);
    } else if !yolo_failed {
        host.on_log(
            LogLevel::Warn,
            "AutoDomain: 寻树居中超时，尝试直接向前接近石化古树".into(),
        );
    }

    // 4. 走到石化古树前直到出现 [F] 交互提示（对齐 C# WalkToPressF）
    if walk_until_interact_prompt_mode(host, 14, &tree_kw, cfg.short_movement)? {
        span.record("found", true);
        return Ok(true);
    }
    span.record("found", false);
    Ok(false)
}

pub(super) fn try_claim_domain_reward(
    host: &mut CorePathingHost,
    cfg: &AutoDomainConfig,
) -> Result<bool, String> {
    let span = tracing::debug_span!(
        target: "bgi::fsm",
        "domain.claim_reward",
        fsm = "domain",
        resin_used = tracing::field::Empty,
        out_of_resin = tracing::field::Empty
    );
    let _g = span.enter();

    // 检查是否直接弹出体力不足/补充弹窗
    if ocr_find_text(host, [0.22, 0.18, 0.78, 0.82], &["补充原粹树脂", "补充", "树脂不足"])?
        .is_some()
    {
        let refill_prefs: Vec<&str> = [
            cfg.use_transient_resin.then_some("须臾树脂"),
            cfg.use_fragile_resin.then_some("脆弱树脂"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut refilled = false;
        for kw in refill_prefs {
            if let Some((_, rx, ry)) = ocr_find_text(host, [0.20, 0.22, 0.80, 0.78], &[kw])? {
                host.mouse_left_click_client(rx, ry);
                host.sleep_ms(400);
                if let Some((_, cx, cy)) =
                    ocr_find_text(host, [0.45, 0.65, 0.82, 0.88], &["使用", "确认"])?
                {
                    host.mouse_left_click_client(cx, cy);
                    host.sleep_ms(900);
                    span.record("resin_used", kw);
                    refilled = true;
                    break;
                }
            }
        }
        if !refilled {
            span.record("out_of_resin", true);
            host.key_tap(VK_ESCAPE, 40);
            host.sleep_ms(400);
            return Ok(false);
        }
    }

    let resin_pref = effective_resin_priority(cfg);
    let hits = host.capture_ocr_roi(0.18, 0.22, 0.84, 0.82).unwrap_or_default();
    let find_right_use_button = |resin_hit: &bgi_pathing::OcrHit| -> Option<&bgi_pathing::OcrHit> {
        hits.iter()
            .filter(|h| {
                h.center_x > resin_hit.center_x + 120
                    && (h.center_y - resin_hit.center_y).abs() < 60
                    && h.text.contains("使用")
            })
            .min_by_key(|h| (h.center_y - resin_hit.center_y).abs())
    };

    for target_resin in &resin_pref {
        if let Some(resin_hit) = hits
            .iter()
            .find(|h| h.text.contains(target_resin.as_str()) && !h.text.contains("原石"))
        {
            // 优先匹配同行右侧独立「使用」按钮（对齐 C# PressUseResin，避免误点左侧说明文字）
            if let Some(use_btn) = find_right_use_button(resin_hit) {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "AutoDomain: 使用「{target_resin}」，点击右侧「使用」按钮 ({}, {})",
                        use_btn.center_x, use_btn.center_y
                    ),
                );
                host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                host.sleep_ms(60);
                host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
                span.record("resin_used", target_resin.as_str());
                span.record("out_of_resin", false);
                return Ok(true);
            }
            // 兼容无独立右侧按钮的旧版样式（短按钮文案本身为“使用浓缩树脂 / 使用原粹树脂”）
            if resin_hit.text.contains("使用") && resin_hit.text.chars().count() <= 8 {
                host.on_log(
                    LogLevel::Info,
                    format!(
                        "AutoDomain: 点击「{}」({}, {})",
                        resin_hit.text, resin_hit.center_x, resin_hit.center_y
                    ),
                );
                host.mouse_left_click_client(resin_hit.center_x, resin_hit.center_y);
                host.sleep_ms(60);
                host.mouse_left_click_client(resin_hit.center_x, resin_hit.center_y);
                span.record("resin_used", target_resin.as_str());
                span.record("out_of_resin", false);
                return Ok(true);
            }
        }
    }

    // 安全兜底：仅在存在含「树脂」（且非原石）的行时点击其右侧「使用」按钮，绝不误花原石
    if let Some(resin_hit) = hits
        .iter()
        .find(|h| h.text.contains("树脂") && !h.text.contains("原石"))
        && let Some(use_btn) = find_right_use_button(resin_hit)
    {
        host.on_log(
            LogLevel::Info,
            format!(
                "AutoDomain: 兜底使用「{}」，点击右侧「使用」按钮 ({}, {})",
                resin_hit.text, use_btn.center_x, use_btn.center_y
            ),
        );
        host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
        host.sleep_ms(60);
        host.mouse_left_click_client(use_btn.center_x, use_btn.center_y);
        span.record("resin_used", "fallback");
        span.record("out_of_resin", false);
        return Ok(true);
    }

    span.record("out_of_resin", true);
    host.key_tap(VK_ESCAPE, 40);
    host.sleep_ms(400);
    Ok(false)
}

pub(super) fn exit_domain_cleanly(host: &mut CorePathingHost) -> Result<(), String> {
    // 1. 若当前在奖励结算页，优先点击底部「退出秘境 / 离开秘境 / 退出挑战」按钮
    //    注意排除底部倒计时提示「xxx秒后自动退出」，避免误点倒计时条后直接返回。
    for _ in 0..4 {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        let hits = host.capture_ocr_roi(0.12, 0.70, 0.88, 0.96).unwrap_or_default();
        if let Some(btn) = hits.iter().find(|h| {
            !h.text.contains("自动")
                && !h.text.contains("秒")
                && ["退出秘境", "离开秘境", "退出挑战"]
                    .iter()
                    .any(|kw| h.text.contains(kw))
        }) {
            host.on_log(
                LogLevel::Info,
                format!("AutoDomain: 点击结算页「{}」({}, {})", btn.text, btn.center_x, btn.center_y),
            );
            host.mouse_left_click_client(btn.center_x, btn.center_y);
            host.sleep_ms(400);
            if let Some((_, cx, cy)) =
                ocr_find_text(host, [0.35, 0.50, 0.80, 0.85], &["确认", "确定", "离开"])?
            {
                host.mouse_left_click_client(cx, cy);
            }
            let _ = wait_for_loading_to_clear(host, 18);
            return Ok(());
        }
        host.sleep_ms(300);
    }

    // 2. 兜底：不在结算页时逐次按 ESC（避免连按两次把刚弹出的确认框关掉）
    host.on_log(
        LogLevel::Info,
        "AutoDomain: 未检测到结算页退出按钮，尝试 ESC 呼出退出确认".into(),
    );
    for _ in 0..3 {
        if host.is_cancelled() {
            return Err("已取消".into());
        }
        host.key_tap(VK_ESCAPE, 50);
        host.sleep_ms(700);
        let hits = host.capture_ocr_roi(0.35, 0.50, 0.80, 0.85).unwrap_or_default();
        if let Some(btn) = hits.iter().find(|h| {
            !h.text.contains("自动")
                && !h.text.contains("秒")
                && ["确认", "确定", "离开秘境", "退出秘境"]
                    .iter()
                    .any(|kw| h.text.contains(kw))
        }) {
            host.on_log(
                LogLevel::Info,
                format!("AutoDomain: 点击退出确认「{}」({}, {})", btn.text, btn.center_x, btn.center_y),
            );
            host.mouse_left_click_client(btn.center_x, btn.center_y);
            let _ = wait_for_loading_to_clear(host, 18);
            return Ok(());
        }
    }
    host.on_log(
        LogLevel::Warn,
        "AutoDomain: 未能确认点击退出秘境弹窗".into(),
    );
    Ok(())
}

