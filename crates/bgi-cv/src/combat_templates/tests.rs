use super::*;
use super::matcher::resize_template;
use opencv::core::{self, CV_8UC1, CV_8UC3, Mat, MatTraitConst, Rect, Scalar, Vec3b};
use opencv::imgproc::{THRESH_BINARY, threshold};
use opencv::prelude::{MatExprTraitConst, MatTrait};

fn gray_mat(width: i32, height: i32, value: u8) -> Mat {
    let mut mat = Mat::zeros(height, width, CV_8UC1)
        .unwrap()
        .to_mat()
        .unwrap();
    mat.set_to(&Scalar::all(f64::from(value)), &core::no_array())
        .unwrap();
    mat
}

fn paste(target: &mut Mat, source: &Mat, x: i32, y: i32) {
    let mut roi = Mat::roi_mut(target, Rect::new(x, y, source.cols(), source.rows())).unwrap();
    source.copy_to(&mut roi).unwrap();
}

fn index_rects(count: usize) -> Vec<Rect> {
    (0..count)
        .map(|slot| Rect::new(100, 100 + slot as i32 * 96, 28, 24))
        .collect()
}

#[test]
fn scale_and_rect_geometry_use_csharp_truncation() {
    assert_eq!(csharp_scale(91.0, 0.7), 63);
    assert_eq!(csharp_scale(47.0, 0.7), 32);
    assert_eq!(csharp_scale(82.0, 0.7), 57);
    assert_eq!(csharp_trunc(-194.0 * 0.7), -135);
    assert_eq!(asset_scale(3840, 2160), 1.0);
    assert_eq!(asset_scale(1280, 720), 2.0 / 3.0);
    let known = Rect::new(1200, 200, 18, 16);
    assert_eq!(
        index_rect_from_known_index_rect(2, known, 4, 0.7).unwrap(),
        Rect::new(1200, 334, 18, 16)
    );
    assert_eq!(
        avatar_side_icon_rect(known, 0.7).unwrap(),
        Rect::new(1137, 168, 57, 57)
    );
    assert_eq!(
        avatar_ocr_rect(known, 0.7).unwrap(),
        Rect::new(1032, 184, 168, 48)
    );
    let rois = combat_rois(1280, 720, 2.0 / 3.0).unwrap();
    assert_eq!(rois.index_search, Rect::new(1237, 103, 23, 400));
    assert_eq!(rois.e_classify, Rect::new(1106, 634, 54, 54));
    assert_eq!(rois.player_marker.width, 102);
    assert!(scaled_rect(0.0, 0.0, 1.0, 1.0, 0.0).is_err());
}

#[test]
fn multiplayer_control_table_matches_csharp() {
    let cases = [
        (false, false, 1, 4),
        (true, true, 1, 4),
        (true, true, 2, 2),
        (true, true, 3, 2),
        (true, true, 4, 1),
        (true, false, 2, 2),
        (true, false, 3, 1),
        (true, false, 4, 1),
    ];
    for (multi, host, players, expected) in cases {
        let status = MultiGameStatus {
            is_in_multi_game: multi,
            is_host: host,
            player_count: players,
        };
        assert_eq!(status.max_control_avatar_count().unwrap(), expected);
    }
    assert!(
        MultiGameStatus {
            is_in_multi_game: true,
            is_host: false,
            player_count: 1,
        }
        .max_control_avatar_count()
        .is_err()
    );
    assert!(MultiGameStatus::from_player_markers(4, false).is_err());
    assert_eq!(
        MultiGameStatus::from_player_markers(0, false).unwrap(),
        MultiGameStatus::default()
    );
    assert_eq!(
        MultiGameStatus::from_player_markers(0, true)
            .unwrap()
            .player_count,
        1
    );
}

#[test]
fn reconstruction_validates_continuous_tail_and_arrow_intersection() {
    let rect = Rect::new(100, 200, 28, 24);
    let arrow = Rect::new(226, 394, 14, 17);
    let complete = reconstruct_index_rects(
        &[Some(rect), Some(Rect::new(100, 296, 28, 24)), None, None],
        Some(arrow),
        1.0,
        2,
    )
    .unwrap();
    assert_eq!(complete.source, LayoutSource::DynamicComplete);
    assert_eq!(complete.index_rects.len(), 2);

    let matches = [Some(rect), None, Some(Rect::new(100, 392, 28, 24)), None];
    let arrow = Rect::new(226, 300, 14, 17);
    let result = reconstruct_index_rects(&matches, Some(arrow), 1.0, 4).unwrap();
    assert_eq!(result.index_rects.len(), 3);
    assert_eq!(result.reconstructed, vec![false, true, false]);
    assert_eq!(result.source, LayoutSource::DynamicArrowReconstruction);
    assert!(reconstruct_index_rects(&matches, None, 1.0, 4).is_err());
    assert!(reconstruct_index_rects(&matches, Some(arrow), 1.0, 2).is_err());

    let single = reconstruct_index_rects(&[None; 4], Some(arrow), 1.0, 4).unwrap();
    assert_eq!(
        single.index_rects,
        vec![index_rect_from_current_avatar_flag(arrow, 1.0).unwrap()]
    );
    assert_eq!(single.source, LayoutSource::DynamicSingleAvatar);
    assert!(has_continuous_tail(&[Some(rect), Some(rect), None, None]));
    assert!(!has_continuous_tail(&[Some(rect), None, Some(rect), None]));
}

#[test]
fn fixed_layouts_preserve_every_csharp_table_entry() {
    let single = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
    assert_eq!(single.index_rects[0], Rect::new(1859, 256, 28, 24));
    assert_eq!(single.avatar_rois[3], Rect::new(1765, 500, 76, 76));
    for (host, players, index_y, avatar_y, count) in [
        (true, 2, 412, 375, 2),
        (true, 3, 459, 375, 2),
        (true, 4, 552, 515, 1),
        (false, 2, 412, 375, 2),
        (false, 3, 412, 475, 1),
        (false, 4, 507, 515, 1),
    ] {
        let status = MultiGameStatus {
            is_in_multi_game: true,
            is_host: host,
            player_count: players,
        };
        let layout = fixed_combat_layout(status, BASE_WIDTH, 1.0).unwrap();
        assert_eq!(layout.index_rects.len(), count);
        assert_eq!(layout.index_rects[0].y, index_y);
        assert_eq!(layout.avatar_rois[0].y, avatar_y);
    }
}

#[test]
fn grass_dew_requires_three_exact_white_points_and_shifts_fourteen_pixels() {
    let mut image = Mat::zeros(700, 500, CV_8UC3).unwrap().to_mat().unwrap();
    let mut indexes = (0..3)
        .map(|slot| Rect::new(100, 100 + slot * 100, 28, 24))
        .collect::<Vec<_>>();
    let mut avatars = (0..3)
        .map(|slot| Rect::new(50, 80 + slot * 100, 76, 76))
        .collect::<Vec<_>>();
    for rect in indexes.iter().take(2) {
        *image.at_2d_mut::<Vec3b>(rect.y - 5, rect.x + 2).unwrap() = Vec3b::all(255);
    }
    assert!(!apply_grass_dew_offset(&image, &mut indexes, &mut avatars).unwrap());
    *image
        .at_2d_mut::<Vec3b>(indexes[2].y - 5, indexes[2].x + 2)
        .unwrap() = Vec3b::all(255);
    assert!(apply_grass_dew_offset(&image, &mut indexes, &mut avatars).unwrap());
    assert_eq!(indexes[0].y, 86);
    assert_eq!(avatars[0].y, 66);
    assert_eq!(
        grass_dew_white_point_count(&image, &[Rect::new(-3, 0, 28, 24)]).unwrap(),
        0
    );
}

#[test]
fn active_single_white_box_and_edge_methods_are_deterministic() {
    let mut gray = gray_mat(400, 500, 100);
    let mut rects = index_rects(1);
    assert_eq!(
        find_active_index_by_color(&gray, &rects).unwrap().method,
        ActiveMethod::SingleSlot
    );

    rects = index_rects(3);
    for rect in &rects {
        let mut roi = Mat::roi_mut(&mut gray, *rect).unwrap();
        roi.set_to(&Scalar::all(255.0), &core::no_array()).unwrap();
    }
    Mat::roi_mut(&mut gray, rects[1])
        .unwrap()
        .set_to(&Scalar::all(100.0), &core::no_array())
        .unwrap();
    let result = find_active_index_by_color(&gray, &rects).unwrap();
    assert_eq!(result.index, Some(2));
    assert_eq!(result.method, ActiveMethod::WhiteBox);

    let mut edge_images: Vec<Mat> = (0..3).map(|_| gray_mat(28, 24, 100)).collect();
    for image in &mut edge_images[..2] {
        for x in 0..28 {
            *image.at_2d_mut::<u8>(0, x).unwrap() = 255;
            *image.at_2d_mut::<u8>(23, x).unwrap() = 255;
        }
        for y in 0..24 {
            *image.at_2d_mut::<u8>(y, 0).unwrap() = 255;
            *image.at_2d_mut::<u8>(y, 27).unwrap() = 255;
        }
    }
    let result = find_active_index_by_edge_color(&edge_images).unwrap();
    assert_eq!(result.index, Some(3));
    assert_eq!(result.method, ActiveMethod::Edge);
    assert!(is_white_rect(&gray_mat(28, 24, 255)).unwrap());
    assert!(!is_white_rect(&gray_mat(28, 24, 100)).unwrap());
}

#[test]
fn all_white_edges_require_a_unique_slot_without_black_text() {
    let mut images: Vec<Mat> = (0..3).map(|_| gray_mat(20, 20, 100)).collect();
    for image in &mut images {
        for x in 0..20 {
            *image.at_2d_mut::<u8>(0, x).unwrap() = 255;
            *image.at_2d_mut::<u8>(19, x).unwrap() = 255;
        }
        for y in 0..20 {
            *image.at_2d_mut::<u8>(y, 0).unwrap() = 255;
            *image.at_2d_mut::<u8>(y, 19).unwrap() = 255;
        }
    }
    *images[0].at_2d_mut::<u8>(5, 5).unwrap() = 50;
    *images[1].at_2d_mut::<u8>(5, 5).unwrap() = 50;
    assert_eq!(
        find_active_index_by_edge_color(&images).unwrap().index,
        Some(3)
    );
    *images[2].at_2d_mut::<u8>(5, 5).unwrap() = 50;
    assert_eq!(
        find_active_index_by_edge_color(&images).unwrap().index,
        None
    );
}

#[test]
fn four_image_difference_uses_votes_and_rejects_ties() {
    let mut images = vec![gray_mat(20, 20, 100); 4];
    images[2]
        .set_to(&Scalar::all(110.0), &core::no_array())
        .unwrap();
    assert_eq!(find_most_different_image(&images).unwrap(), Some(2));
    let mut gray = gray_mat(400, 500, 100);
    for (slot, image) in images.iter().enumerate() {
        paste(&mut gray, image, 100, 100 + slot as i32 * 96);
    }
    assert_eq!(
        find_active_index_by_color(&gray, &index_rects(4))
            .unwrap()
            .index,
        Some(3)
    );
    let identical = vec![gray_mat(20, 20, 100); 4];
    assert_eq!(find_most_different_image(&identical).unwrap(), None);
    assert!(find_most_different_image(&identical[..3]).is_err());
}

#[test]
fn arrow_two_hit_is_cumulative_and_preserves_retry_sentinel() {
    let gray = gray_mat(400, 500, 100);
    let rects = index_rects(3);
    let arrow = CombatTemplateMatch {
        rect: Rect::new(150, 196, 14, 17),
        score: 0.99,
    };
    let mut context = AvatarActiveCheckContext::default();
    let first =
        check_active_avatar_with_arrow(&gray, &rects, Some(arrow), &mut context).unwrap();
    assert_eq!(first.code, -2);
    assert_eq!(first.detection.method, ActiveMethod::ArrowPending);
    let unknown = check_active_avatar_with_arrow(&gray, &rects, None, &mut context).unwrap();
    assert_eq!(unknown.code, -1);
    assert_eq!(context.total_check_failed_count, 1);
    let second =
        check_active_avatar_with_arrow(&gray, &rects, Some(arrow), &mut context).unwrap();
    assert_eq!(second.code, 2);
    assert_eq!(second.detection.method, ActiveMethod::ArrowTwoHit);
    assert_eq!(second.detection.arrow.unwrap().score, 0.99);
    assert_eq!(context.total_check_failed_count, 0);
    assert_eq!(context.active_index_by_arrow_count[1], 2);
    assert_eq!(
        active_index_from_arrow_rect(Rect::new(0, 0, 10, 500), &rects),
        None
    );
}

#[test]
fn refresh_eligibility_and_refresh_are_fail_closed() {
    for count in [3, 6, 9] {
        assert!(index_rect_refresh_eligible(count, 4, 4));
    }
    for count in [0, 1, 2, 4, 10, 12] {
        assert!(!index_rect_refresh_eligible(count, 4, 4));
    }
    assert!(!index_rect_refresh_eligible(3, 3, 4));
    assert!(!index_rect_refresh_eligible(3, 0, 0));
    let mut current = index_rects(4);
    let mut layout = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
    assert!(!refresh_index_rects(&mut current, &layout).unwrap().accepted);
    layout.source = LayoutSource::DynamicArrowReconstruction;
    layout.index_rects[0].y -= 14;
    assert!(refresh_index_rects(&mut current, &layout).unwrap().accepted);
    assert_eq!(current[0].y, layout.index_rects[0].y);
    layout.index_rects.pop();
    assert!(!refresh_index_rects(&mut current, &layout).unwrap().accepted);
}

#[test]
fn embedded_templates_match_synthetic_gray_frames_and_count_players() {
    let matcher = CombatTemplateMatcher::new().unwrap();
    let mut gray = gray_mat(1920, 1080, 0);
    paste(&mut gray, &matcher.index[0], 1859, 256);
    paste(&mut gray, &matcher.index[1], 1859, 352);
    paste(&mut gray, &matcher.arrow, 1740, 340);
    let matches = matcher.find_index_matches(&gray, 1.0).unwrap();
    assert_eq!(
        matches[0].unwrap().rect,
        Rect::new(1859, 256, matcher.index[0].cols(), matcher.index[0].rows())
    );
    assert_eq!(matches[1].unwrap().rect.y, 352);
    assert!(matcher.find_active_arrow(&gray, 1.0).unwrap().is_some());
    let layout = matcher
        .discover_dynamic_layout(&gray, MultiGameStatus::default(), 1.0)
        .unwrap();
    assert_eq!(layout.index_rects.len(), 2);
    assert_eq!(
        layout.avatar_rois[0],
        avatar_side_icon_rect(layout.index_rects[0], 1.0).unwrap()
    );

    let mut multiplayer = gray_mat(1920, 1080, 0);
    paste(&mut multiplayer, &matcher.p, 1800, 300);
    paste(&mut multiplayer, &matcher.p, 1800, 400);
    paste(&mut multiplayer, &matcher.one_p, 20, 20);
    let detected = matcher.detect_multiplayer(&multiplayer).unwrap();
    assert_eq!(detected.p_matches.len(), 2);
    assert_eq!(detected.status.player_count, 3);
    assert!(detected.status.is_host);
}

#[test]
fn dynamic_reconstruction_and_fixed_grass_fallback_work_end_to_end() {
    let matcher = CombatTemplateMatcher::new().unwrap();
    let mut gray = gray_mat(1920, 1080, 0);
    paste(&mut gray, &matcher.index[0], 1859, 256);
    paste(&mut gray, &matcher.index[2], 1859, 448);
    // The arrow vertically intersects the missing slot's index box.
    paste(&mut gray, &matcher.arrow, 1733, 352);
    let layout = matcher
        .discover_dynamic_layout(&gray, MultiGameStatus::default(), 1.0)
        .unwrap();
    assert_eq!(layout.source, LayoutSource::DynamicArrowReconstruction);
    assert_eq!(layout.index_rects.len(), 3);
    assert_eq!(layout.reconstructed, vec![false, true, false]);
    assert_eq!(layout.index_rects[1].y, 352);

    let mut fallback_frame = gray_mat(1920, 1080, 0);
    let fixed = fixed_combat_layout(MultiGameStatus::default(), BASE_WIDTH, 1.0).unwrap();
    for rect in fixed.index_rects.iter().take(3) {
        *fallback_frame
            .at_2d_mut::<u8>(rect.y - 5, rect.x + 2)
            .unwrap() = 255;
    }
    let fallback = matcher
        .discover_layout_or_fixed(&fallback_frame, MultiGameStatus::default(), 1.0)
        .unwrap();
    assert_eq!(fallback.source, LayoutSource::FixedFallback);
    assert!(fallback.grass_dew_offset_applied);
    assert!(fallback.fallback_reason.is_some());
    assert_eq!(fallback.index_rects[0].y, 242);
    assert_eq!(fallback.avatar_rois[0].y, 211);
    assert_eq!(
        fallback.ocr_rois[0],
        avatar_ocr_rect(fallback.index_rects[0], 1.0).unwrap()
    );
}

#[test]
fn embedded_templates_match_at_scaled_resolution() {
    let matcher = CombatTemplateMatcher::new().unwrap();
    let scale = asset_scale(1280, 720);
    let template = resize_template(&matcher.index[0], scale).unwrap();
    let mut gray = gray_mat(1280, 720, 0);
    paste(
        &mut gray,
        &template,
        csharp_scale(1859.0, scale),
        csharp_scale(256.0, scale),
    );
    let matches = matcher.find_index_matches(&gray, scale).unwrap();
    assert_eq!(matches[0].unwrap().rect.x, csharp_scale(1859.0, scale));
    assert_eq!(matches[0].unwrap().rect.y, csharp_scale(256.0, scale));
    assert_eq!(matches[0].unwrap().rect.width, template.cols());
}

#[test]
fn arrow_binary_threshold_is_exact_and_invalid_mats_are_rejected() {
    let mut binary = Mat::default();
    let image = gray_mat(2, 1, 199);
    threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
    assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 0);
    let image = gray_mat(2, 1, 200);
    threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
    // OpenCV THRESH_BINARY uses `value > threshold`, including at 200.
    assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 0);
    let image = gray_mat(2, 1, 201);
    threshold(&image, &mut binary, 200.0, 255.0, THRESH_BINARY).unwrap();
    assert_eq!(*binary.at_2d::<u8>(0, 0).unwrap(), 255);
    assert!(calculate_white_edge_pixels_ratio(&Mat::default()).is_err());
    assert!(find_active_index_by_color(&gray_mat(10, 10, 0), &[]).is_err());
    assert_eq!(
        calculate_white_edge_pixels_ratio(&gray_mat(1, 1, 255)).unwrap(),
        0.0
    );
}
