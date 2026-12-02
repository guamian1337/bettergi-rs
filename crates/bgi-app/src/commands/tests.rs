use super::*;
use bgi_task::MiningObservation;

fn hit(text: &str, x: i32, y: i32) -> bgi_pathing::OcrHit {
    bgi_pathing::OcrHit {
        text: text.into(),
        center_x: x,
        center_y: y,
        confidence: 0.9,
    }
}

#[test]
fn weapon_probe_reports_only_stable_complete_results() {
    let details = bgi_task::WeaponDetails::try_new("西风剑".into(), 20, 90).unwrap();
    let ready =
        weapon_probe_result(7, 3, WeaponRecognitionState::Ready(details.clone()), 321.0);
    assert_eq!(ready.updated_seq, 7);
    assert_eq!(ready.source_label, "武器详情（三次稳定识别）");
    assert_eq!(
        ready.ocr_text.as_deref(),
        Some("名称：西风剑\n当前等级：20\n等级上限：90\n采样次数：3")
    );
    assert_eq!(ready.elapsed_ms, Some(321.0));

    let failed = weapon_probe_result(8, 10, WeaponRecognitionState::Failed, 2000.0);
    assert_eq!(failed.updated_seq, 8);
    assert!(failed.source_label.contains("10 次采样未稳定"));
    let text = failed.ocr_text.unwrap();
    assert!(text.contains("未获得稳定结果"));
    assert!(!text.contains("西风剑"));
    assert!(text.contains("不点击、不升级、不分解"));
}

#[test]
fn weapon_probe_rejects_active_and_stopping_tasks() {
    for task_state in [
        TaskState::ClaimingRewards {
            task_id: 1,
            task_name: "领取".into(),
        },
        TaskState::AutoWood {
            task_id: 1,
            task_name: "砍树".into(),
        },
        TaskState::OneKeyExpedition {
            task_id: 1,
            task_name: "派遣".into(),
        },
        TaskState::Stopping {
            task_id: 2,
            task_name: "停止中".into(),
            current_index: 0,
            total_points: 1,
        },
    ] {
        let snapshot = UiSnapshot {
            task_state,
            ..Default::default()
        };
        assert!(ensure_task_inactive(&snapshot).is_err());
    }
}

#[test]
fn talent_probe_reports_only_stable_complete_results() {
    let details =
        bgi_task::TalentDetails::try_new(bgi_task::TalentType::Skill, 10, true).unwrap();
    let ready = talent_probe_result(9, 3, TalentRecognitionState::Ready(details), 456.0);
    assert_eq!(ready.updated_seq, 9);
    assert_eq!(ready.source_label, "天赋详情（三次稳定识别）");
    assert_eq!(
        ready.ocr_text.as_deref(),
        Some("天赋类型：元素战技\n显示等级：10\n天赋等级+3：是\n采样次数：3")
    );
    assert_eq!(ready.elapsed_ms, Some(456.0));

    let failed = talent_probe_result(10, 10, TalentRecognitionState::Failed, 2000.0);
    assert!(failed.source_label.contains("10 次采样未稳定"));
    let text = failed.ocr_text.unwrap();
    assert!(text.contains("未获得稳定结果"));
    assert!(text.contains("异常非空文本会拒绝结果"));
    assert!(!text.contains("元素战技"));
    assert!(text.contains("不点击、不切换天赋、不升级"));
}

#[test]
fn character_attribute_probe_reports_only_stable_complete_results() {
    let details = bgi_task::CharacterAttributeDetails::try_new(90, 90).unwrap();
    let ready = character_attribute_probe_result(
        11,
        3,
        CharacterAttributeRecognitionState::Ready(details),
        500.0,
    );
    assert_eq!(ready.updated_seq, 11);
    assert_eq!(ready.source_label, "角色属性（三次稳定识别）");
    assert_eq!(
        ready.ocr_text.as_deref(),
        Some("当前等级：90\n等级上限：90\n采样次数：3")
    );
    assert_eq!(ready.elapsed_ms, Some(500.0));

    let failed = character_attribute_probe_result(
        12,
        10,
        CharacterAttributeRecognitionState::Failed,
        2000.0,
    );
    assert!(failed.source_label.contains("10 次采样未稳定"));
    let text = failed.ocr_text.unwrap();
    assert!(text.contains("未获得稳定结果"));
    assert!(text.contains("连续 3 次"));
    assert!(!text.contains("当前等级：90"));
    assert!(text.contains("不点击、不切换角色、不升级"));
}

#[test]
fn reward_result_probe_displays_unknown_counts_without_guessing() {
    let page = bgi_task::RewardPageObservation(vec![bgi_task::RewardCardObservation {
        rect: bgi_task::RewardCardRect {
            x: 220,
            y: 444,
            width: 125,
            height: 153,
        },
        identity: Some(bgi_task::RewardIdentity {
            name: "材料".into(),
            quality_level: None,
        }),
        count: None,
    }]);
    let ready =
        reward_result_probe_result(13, 3, RewardResultRecognitionState::Ready(page), 600.0);
    assert_eq!(
        ready.ocr_text.as_deref(),
        Some("卡片数量：1\n采样次数：3\n#1：材料 × 未知")
    );
    let failed =
        reward_result_probe_result(14, 10, RewardResultRecognitionState::Failed, 2000.0);
    let text = failed.ocr_text.unwrap();
    assert!(text.contains("绝不默认按 1 累计"));
    assert!(text.contains("不点击、不翻页、不领取、不按 ESC"));
}

#[test]
fn expedition_probe_reports_only_explicit_stable_icons() {
    let ready = expedition_probe_result(
        15,
        3,
        ExpeditionRecognitionState::Ready(bgi_task::ExpeditionPageState::CollectAvailable),
        600.0,
    );
    assert_eq!(
        ready.ocr_text.as_deref(),
        Some("检测到全部领取图标\n采样次数：3")
    );
    let failed = expedition_probe_result(16, 10, ExpeditionRecognitionState::Failed, 2000.0);
    let text = failed.ocr_text.unwrap();
    assert!(text.contains("不等于“无奖励”或“零完成”"));
    assert!(text.contains("不点击、不领取、不翻页、不按 ESC"));
}

#[test]
fn mining_probe_distinguishes_stable_target_empty_frame_and_unknown() {
    let target = bgi_task::MiningTarget {
        rect: bgi_task::MiningRect {
            x: 900,
            y: 400,
            width: 40,
            height: 30,
        },
        center_x: 920.0,
        center_y: 415.0,
    };
    let ready = mining_probe_result(
        17,
        3,
        MiningRecognitionState::Ready(MiningObservation {
            frame_width: 1920,
            frame_height: 1080,
            cluster_count: 1,
            target: Some(target),
        }),
        750.0,
    );
    assert_eq!(ready.source_label, "自动采矿（三次稳定识别）");
    let text = ready.ocr_text.unwrap();
    assert!(text.contains("检测到矿石目标（仅识别）"));
    assert!(text.contains("目标框：x=900, y=400, 40×30"));
    assert!(text.contains("目标中心：(920.0, 415.0)"));

    let empty = mining_probe_result(
        18,
        3,
        MiningRecognitionState::Ready(MiningObservation {
            frame_width: 1920,
            frame_height: 1080,
            cluster_count: 0,
            target: None,
        }),
        700.0,
    );
    let text = empty.ocr_text.unwrap();
    assert!(text.contains("连续 3 帧未检测到"));
    assert!(text.contains("不保证镜头外没有矿石"));

    let unknown = mining_probe_result(
        19,
        1,
        MiningRecognitionState::Unknown("模型加载或推理失败，结果未知"),
        20.0,
    );
    let text = unknown.ocr_text.unwrap();
    assert!(text.contains("未知不等于无矿"));
    assert!(text.contains("bgi_mine.onnx"));
    assert!(text.contains("不聚焦、不移动鼠标、不点击、不切换角色、不发送按键"));
}

#[test]
fn expedition_automation_never_converts_ambiguous_icons_to_a_click() {
    let collect = bgi_cv::MatchPoint {
        x: 120.4,
        y: 800.6,
        score: 0.95,
    };
    let redispatch = bgi_cv::MatchPoint {
        x: 1200.4,
        y: 930.6,
        score: 0.95,
    };
    let observation = bgi_cv::expedition::ExpeditionObservation {
        width: 1920,
        height: 1080,
        collect: Some(collect),
        redispatch: None,
    };
    assert_eq!(
        expedition_automation_target(observation),
        Some(OneKeyExpeditionTarget {
            state: bgi_task::ExpeditionPageState::CollectAvailable,
            x: 120,
            y: 801,
        })
    );
    let ambiguous = bgi_cv::expedition::ExpeditionObservation {
        collect: Some(collect),
        redispatch: Some(redispatch),
        ..observation
    };
    assert_eq!(expedition_automation_target(ambiguous), None);
    let unknown = bgi_cv::expedition::ExpeditionObservation {
        collect: None,
        redispatch: None,
        ..observation
    };
    assert_eq!(expedition_automation_target(unknown), None);
}

#[test]
fn wood_ocr_roi_matches_csharp_scaling_and_clamps_to_frame() {
    let (x0, y0, x1, y1) = wood_ocr_roi(1920, 1080);
    assert!((x0 - 100.0 / 1920.0).abs() < f32::EPSILON);
    assert!((y0 - 450.0 / 1080.0).abs() < f32::EPSILON);
    assert!((x1 - 400.0 / 1920.0).abs() < f32::EPSILON);
    assert!((y1 - 700.0 / 1080.0).abs() < f32::EPSILON);
    let (x0, y0, x1, y1) = wood_ocr_roi(960, 540);
    assert!((x0 - 50.0 / 960.0).abs() < f32::EPSILON);
    assert!((y0 - 225.0 / 540.0).abs() < f32::EPSILON);
    assert!((x1 - 200.0 / 960.0).abs() < f32::EPSILON);
    assert!((y1 - 350.0 / 540.0).abs() < f32::EPSILON);
    let (x0, y0, x1, y1) = wood_ocr_roi(2560, 1440);
    assert!((x0 - 100.0 / 2560.0).abs() < f32::EPSILON);
    assert!((y0 - 450.0 / 1440.0).abs() < f32::EPSILON);
    assert!((x1 - 400.0 / 2560.0).abs() < f32::EPSILON);
    assert!((y1 - 700.0 / 1440.0).abs() < f32::EPSILON);
}

#[test]
fn wood_ocr_text_is_reading_order_and_whitelist_parser_rejects_other_items() {
    let hits = vec![
        hit("木材x2", 120, 510),
        hit("获得", 120, 480),
        hit("铁矿×9", 120, 550),
    ];
    let text = wood_ocr_text(&hits);
    assert_eq!(text, "获得\n木材x2\n铁矿×9");
    assert_eq!(parse_wood_gain(&text), Some(2));
    assert_eq!(parse_wood_gain("铁矿×9"), None);
}
