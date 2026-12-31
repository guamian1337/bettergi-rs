use std::path::{Path, PathBuf};
use std::time::Instant;

use opencv::core::{self, Mat, MatTraitConst, MatTraitConstManual, Size};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread, imwrite};
use opencv::imgproc::{self, INTER_AREA};
use opencv::prelude::{MatExprTraitConst, MatTraitManual};

use super::*;

fn teyvat_map_dir_for_tests() -> PathBuf {
    crate::assets::teyvat_map_dir_override().unwrap_or_else(|| {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets")
            .join("Map")
            .join("Teyvat")
    })
}

#[test]
fn loads_real_teyvat_256_sift_features_if_present() {
    let owned_dir = teyvat_map_dir_for_tests();
    let dir = owned_dir.as_path();
    if !dir.join("Teyvat_0_256_SIFT.kp.bin").exists() {
        return;
    }
    let mut matcher = BigMapSiftMatcher::load_teyvat_256(dir).unwrap();
    assert!(matcher.keypoint_count() > 1000);
    assert_eq!(matcher.train_desc.rows() as usize, matcher.keypoint_count());
    assert_eq!(matcher.train_desc.cols(), 128);

    // Self-localization regression test against Mondstadt region of Teyvat_0_256.png.
    // Verifies SIFT matching and UpRows origin alignment. NuGet BetterGI.Assets.Map 1.0.28
    // uses a 19-row 5632x4864 Teyvat_0_256.png (UpRows=11); older bgi_publish_new used
    // 15-row 5632x3840 (UpRows=7). Choose a crop that exists in both maps' SIFT kp.bin.
    let map_256_path = dir.join("Teyvat_0_256.png");
    if map_256_path.exists() {
        let full_256 = imread(&*map_256_path.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        let (crop_rect, expected_x, expected_y) = if full_256.rows() >= 4864 {
            // NuGet 1.0.28 / 19-row Teyvat: kp.bin has a dense Mondstadt cluster here.
            // image_to_game(2519.6877*8, 656.6989*8) with origin=(32768,24576), scale=2.
            (core::Rect::new(2309, 526, 420, 260), 6305.0, 9661.0)
        } else {
            // Older 15-row Teyvat: verify not +4096 off.
            (core::Rect::new(4105, 1348, 420, 260), -876.0, 2278.0)
        };
        let crop = Mat::roi(&full_256, crop_rect).unwrap().clone_pointee();
        // Upscale 4x to mimic 1080p game screenshot before locate_big_map's 0.25x resize
        let mut upscaled = Mat::default();
        imgproc::resize(
            &crop,
            &mut upscaled,
            Size::new(1680, 1040),
            0.0,
            0.0,
            imgproc::INTER_LINEAR,
        )
        .unwrap();

        let (gx, gy, inliers) = matcher.locate_big_map(&upscaled).unwrap();
        assert!(inliers >= 20, "expected >=20 RANSAC inliers, got {inliers}");
        // True geometric center of Rect(2309, 526, 420, 260) is (2518.5..2519.0, 655.5..656.0)
        // -> (6308.0..6310.0, 9664.0..9666.0). Baseline SIFT had a ~3-4u bias to (6305, 9661).
        let true_center_x = if full_256.rows() >= 4864 { 6308.5 } else { expected_x };
        let true_center_y = if full_256.rows() >= 4864 { 9664.5 } else { expected_y };
        assert!(
            (gx - true_center_x).abs() < 4.0 && (gy - true_center_y).abs() < 4.0,
            "expected near ({true_center_x}, {true_center_y}), got ({gx}, {gy})"
        );
        matcher.reset_tracking();
        let base_view = crate::ImageView {
            data: upscaled.data_bytes().unwrap(),
            width: upscaled.cols() as u32,
            height: upscaled.rows() as u32,
            stride: upscaled.step1(0).unwrap(),
            format: crate::ImageFormat::Gray8,
        };
        let base_rect = matcher.locate_big_map_rect_baseline_view(base_view).unwrap();
        assert!(
            (base_rect.game_center_x - expected_x).abs() < 4.0
                && (base_rect.game_center_y - expected_y).abs() < 4.0,
            "baseline expected ({expected_x}, {expected_y}), got ({}, {})",
            base_rect.game_center_x,
            base_rect.game_center_y
        );
    }
}

#[test]
fn loads_real_teyvat_2048_minimap_sift_and_blocks() {
    let owned_dir = teyvat_map_dir_for_tests();
    let dir = owned_dir.as_path();
    if !dir.join("Teyvat_0_2048_SIFT.kp.bin").exists() {
        return;
    }
    let started = Instant::now();
    let mut localizer = MiniMapSiftLocalizer::new(dir).unwrap();
    localizer.ensure_loaded().unwrap();
    let load_ms = started.elapsed().as_millis();
    let layer_count = localizer.loaded_layer_count();
    assert!(layer_count >= 1);

    // 验证至冬目标坐标 (6940.2, 8730.3) 附近在 2048 分块特征库中具备足够特征点。
    let (img_x, img_y) = localizer.coord.game_to_image(6940.2, 8730.3);
    let block_kps = localizer.layers[0].block_keypoint_count_for_image_pos(img_x, img_y);
    eprintln!(
        "[2048 SIFT] loaded {} layers in {}ms, block around Snezhnaya (6940.2, 8730.3) has {} kps",
        layer_count,
        load_ms,
        block_kps,
    );
    assert!(block_kps > 100, "expected SIFT keypoints near Snezhnaya, got {}", block_kps);

    let mapback1 = dir.join("MapBack_1_gray.webp");
    if mapback1.is_file() {
        let full_gray = imread(&*mapback1.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        let crop_x = 2000.min((full_gray.cols() - 300).max(0));
        let crop_y = 3000.min((full_gray.rows() - 300).max(0));
        let scale_x = full_gray.cols() as f32 / 1024.0;
        let world_per_px = 5.0 / scale_x;
        let expected_x = 7168.0 - (crop_x as f32 + 130.0) * world_per_px;
        let expected_y = 6144.0 - (crop_y as f32 + 130.0) * world_per_px;
        let roi = Mat::roi(&full_gray, core::Rect::new(crop_x, crop_y, 260, 260)).unwrap();
        let mut roi_bgr = Mat::default();
        imgproc::cvt_color(
            &roi,
            &mut roi_bgr,
            imgproc::COLOR_GRAY2BGR,
            0,
            core::AlgorithmHint::ALGO_HINT_DEFAULT,
        )
        .unwrap();
        let mut mini_156 = Mat::default();
        imgproc::resize(
            &roi_bgr,
            &mut mini_156,
            Size::new(156, 156),
            0.0,
            0.0,
            INTER_AREA,
        )
        .unwrap();
        let mut canvas_212 = Mat::zeros(212, 212, core::CV_8UC3)
            .unwrap()
            .to_mat()
            .unwrap();
        let mut center_roi =
            Mat::roi_mut(&mut canvas_212, core::Rect::new(28, 28, 156, 156)).unwrap();
        mini_156.copy_to(&mut center_roi).unwrap();

        let local_hit = localizer
            .locate(&canvas_212, Some((expected_x + 25.0, expected_y - 25.0)))
            .unwrap()
            .expect("expected local SIFT match on MapBack_1_gray crop");
        assert!(
            (local_hit.game_x - expected_x).abs() < 4.0
                && (local_hit.game_y - expected_y).abs() < 4.0,
            "local mismatch: expected ({expected_x}, {expected_y}), got ({}, {})",
            local_hit.game_x,
            local_hit.game_y
        );
    }
}

#[test]
fn parses_all_scene_map_kinds_and_roundtrips_coords() {
    assert_eq!(SceneMapKind::from_name(""), Some(SceneMapKind::Teyvat));
    assert_eq!(SceneMapKind::from_name("Teyvat"), Some(SceneMapKind::Teyvat));
    assert_eq!(SceneMapKind::from_name("渊下宫"), Some(SceneMapKind::Enkanomiya));
    assert_eq!(SceneMapKind::from_name("enkanomiya"), Some(SceneMapKind::Enkanomiya));
    assert_eq!(SceneMapKind::from_name("TheChasm"), Some(SceneMapKind::TheChasm));
    assert_eq!(SceneMapKind::from_name("层岩巨渊·地下矿区"), Some(SceneMapKind::TheChasm));
    assert_eq!(
        SceneMapKind::from_name("SeaOfBygoneEras"),
        Some(SceneMapKind::SeaOfBygoneEras)
    );
    assert_eq!(
        SceneMapKind::from_name("AncientSacredMountain"),
        Some(SceneMapKind::AncientSacredMountain)
    );
    assert_eq!(
        SceneMapKind::from_name("TempleOfSpace"),
        Some(SceneMapKind::TempleOfSpace)
    );
    assert_eq!(SceneMapKind::from_name("MoonCanon"), Some(SceneMapKind::MoonCanon));
    assert_eq!(SceneMapKind::from_name("霜月"), Some(SceneMapKind::MoonCanon));

    for &kind in SceneMapKind::all() {
        let ct = kind.coord_transform();
        let (ix, iy) = ct.game_to_image(123.5, -456.25);
        let (gx, gy) = ct.image_to_game(ix, iy);
        assert!((gx - 123.5).abs() < 1e-3 && (gy + 456.25).abs() < 1e-3);
    }
}

#[test]
fn loads_real_submap_sift_if_present() {
    let map_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("Map");
    let moon_dir = map_root.join("MoonCanon");
    if moon_dir.join("MoonCanon_0_1024_SIFT.kp.bin").is_file() {
        let mut matcher =
            SubMapSiftMatcher::new(SceneMapKind::MoonCanon, &moon_dir)
                .unwrap();
        matcher.ensure_loaded().unwrap();
        assert_eq!(matcher.loaded_layer_count(), 1);
    }
}

fn mat_as_gray_view(m: &Mat) -> crate::ImageView<'_> {
    crate::ImageView {
        data: m.data_bytes().unwrap(),
        width: m.cols() as u32,
        height: m.rows() as u32,
        stride: m.step1(0).unwrap(),
        format: crate::ImageFormat::Gray8,
    }
}

fn mat_as_bgr_view(m: &Mat) -> crate::ImageView<'_> {
    crate::ImageView {
        data: m.data_bytes().unwrap(),
        width: m.cols() as u32,
        height: m.rows() as u32,
        stride: m.step1(0).unwrap(),
        format: crate::ImageFormat::Bgr24,
    }
}

fn warp_bigmap_1080p_gray(
    map_gray: &Mat,
    cx: f64,
    cy: f64,
    scale_map_per_quarter_px: f64,
    rot_deg: f64,
) -> Mat {
    let mut dst = Mat::default();
    let rad = rot_deg.to_radians();
    let (sin_t, cos_t) = rad.sin_cos();
    let qcx = 959.5f64;
    let qcy = 539.5f64;
    let s = scale_map_per_quarter_px * 0.25;
    let a = s * cos_t;
    let b = s * sin_t;
    let tx = cx - (a * qcx - b * qcy);
    let ty = cy - (b * qcx + a * qcy);
    let m_arr = [a, -b, tx, b, a, ty];
    let m_base = Mat::from_slice(&m_arr).unwrap();
    let m = m_base.reshape(1, 2).unwrap();
    imgproc::warp_affine(
        map_gray,
        &mut dst,
        &m,
        Size::new(1920, 1080),
        imgproc::INTER_LINEAR | imgproc::WARP_INVERSE_MAP,
        core::BORDER_CONSTANT,
        core::Scalar::all(0.0),
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .unwrap();
    dst
}

#[test]
fn bigmap_pose_output_stateless_reset_and_rotation_if_present() {
    let dir = teyvat_map_dir_for_tests();
    let map_256_path = dir.join("Teyvat_0_256.png");
    if !dir.join("Teyvat_0_256_SIFT.kp.bin").is_file() || !map_256_path.is_file() {
        return;
    }
    let full_256 = imread(&*map_256_path.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
    if full_256.rows() < 4864 {
        return;
    }

    let mut matcher = BigMapSiftMatcher::load_teyvat_256(&dir).unwrap();
    assert!(matcher.ensure_fast_index_loaded().unwrap());

    // 1. Canonical global BigMapPoseOutput verification
    let f0 = warp_bigmap_1080p_gray(&full_256, 2520.0, 660.0, 1.0, 0.0);
    let pose0 = matcher.locate_big_map_pose_view(mat_as_gray_view(&f0)).unwrap();
    let (gt_x, gt_y) = matcher
        .coord_transform()
        .image_to_game(2520.0 * 8.0, 660.0 * 8.0);
    assert!(
        (pose0.rect.game_center_x - gt_x).abs() < 4.0
            && (pose0.rect.game_center_y - gt_y).abs() < 4.0,
        "pose0 center mismatch: got ({}, {}), expected ({gt_x}, {gt_y})",
        pose0.rect.game_center_x,
        pose0.rect.game_center_y
    );
    assert!(
        (pose0.scale * pose0.zoom - 2.361).abs() < 1e-3,
        "scale*zoom invariant broken: {} * {}",
        pose0.scale,
        pose0.zoom
    );
    assert!((pose0.zoom - 2.361).abs() < 0.08, "zoom={}", pose0.zoom);
    assert!(pose0.rotation_deg.abs() < 1.0, "rot={}", pose0.rotation_deg);
    assert!(pose0.rect.inliers >= 16, "inliers={}", pose0.rect.inliers);
    assert_ne!(pose0.match_source, BigMapMatchSource::DenseTracking);

    // 2. Stateless parity: does NOT read or mutate tracking state
    matcher.reset_tracking();
    let pose_stateless = matcher
        .locate_big_map_pose_stateless_view(mat_as_gray_view(&f0))
        .unwrap();
    let rect_stateless = matcher
        .locate_big_map_rect_stateless_view(mat_as_gray_view(&f0))
        .unwrap();
    assert_eq!(pose_stateless.rect, rect_stateless);
    assert_ne!(pose_stateless.match_source, BigMapMatchSource::DenseTracking);
    assert!((pose_stateless.rect.game_center_x - pose0.rect.game_center_x).abs() < 1e-3);
    assert!((pose_stateless.rect.game_center_y - pose0.rect.game_center_y).abs() < 1e-3);

    // Since stateless did not populate tracking, calling locate_big_map_pose_view must still run global (not DenseTracking).
    let pose_after_stateless = matcher.locate_big_map_pose_view(mat_as_gray_view(&f0)).unwrap();
    assert_ne!(pose_after_stateless.match_source, BigMapMatchSource::DenseTracking);

    // Subsequent call on shifted frame triggers DenseTracking, and reset_tracking clears it.
    let f_near = warp_bigmap_1080p_gray(&full_256, 2532.0, 670.0, 1.0, 0.0);
    let pose_tracked = matcher
        .locate_big_map_pose_view(mat_as_gray_view(&f_near))
        .unwrap();
    assert_eq!(pose_tracked.match_source, BigMapMatchSource::DenseTracking);

    matcher.reset_tracking();
    let pose_after_reset = matcher
        .locate_big_map_pose_view(mat_as_gray_view(&f_near))
        .unwrap();
    assert_ne!(pose_after_reset.match_source, BigMapMatchSource::DenseTracking);

    // 4. Rotated bigmap views across multiple angles (stateless, preserves tracking)
    for &deg in &[-25.0f64, 18.0, 30.0] {
        let f_rot = warp_bigmap_1080p_gray(&full_256, 2520.0, 660.0, 1.15, deg);
        let p_rot = matcher
            .locate_big_map_pose_stateless_view(mat_as_gray_view(&f_rot))
            .unwrap();
        assert_ne!(p_rot.match_source, BigMapMatchSource::DenseTracking);
        let ang_err = crate::math_loc::shortest_angle_diff_deg(p_rot.rotation_deg, deg as f32).abs();
        let expected_zoom = 2.361 * 1.15f32;
        assert!(
            (p_rot.rect.game_center_x - gt_x).abs() < 6.0
                && (p_rot.rect.game_center_y - gt_y).abs() < 6.0,
            "rot={deg} center mismatch: got ({}, {}) expected ({gt_x}, {gt_y})",
            p_rot.rect.game_center_x,
            p_rot.rect.game_center_y
        );
        assert!(ang_err < 1.5, "rot={deg} est={} err={ang_err}", p_rot.rotation_deg);
        assert!(
            (p_rot.zoom - expected_zoom).abs() < 0.12,
            "rot={deg} zoom={} expected={expected_zoom}",
            p_rot.zoom
        );
        assert!((p_rot.scale * p_rot.zoom - 2.361).abs() < 1e-3);
    }

    // 5. Degenerate uniform frame returns Err and resets tracking
    let _ = matcher.locate_big_map_pose_view(mat_as_gray_view(&f0)).unwrap();
    let flat = Mat::new_rows_cols_with_default(1080, 1920, core::CV_8UC1, core::Scalar::all(90.0))
        .unwrap();
    assert!(matcher.locate_big_map_pose_view(mat_as_gray_view(&flat)).is_err());
    let pose_after_err = matcher.locate_big_map_pose_view(mat_as_gray_view(&f0)).unwrap();
    assert_ne!(pose_after_err.match_source, BigMapMatchSource::DenseTracking);
}

#[test]
fn submap_pose_bigmap_and_minimap_if_present() {
    let map_root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("assets")
        .join("Map");
    let cases = [
        (SceneMapKind::Enkanomiya, "Enkanomiya_0_1024.png"),
        (SceneMapKind::TheChasm, "TheChasm_0_1024.png"),
        (SceneMapKind::SeaOfBygoneEras, "SeaOfBygoneEras_0_1024.png"),
        (SceneMapKind::AncientSacredMountain, "AncientSacredMountain_0_1024.png"),
        (SceneMapKind::TempleOfSpace, "TempleOfSpace_0_1024.png"),
    ];
    let mut tested = 0usize;
    for (kind, filename) in cases {
        let dir = map_root.join(kind.as_str());
        let img_path = dir.join(filename);
        if !img_path.is_file() {
            continue;
        }
        tested += 1;
        let full = imread(&*img_path.to_string_lossy(), IMREAD_GRAYSCALE).unwrap();
        let mut matcher = SubMapSiftMatcher::new(kind, &dir).unwrap();
        matcher.ensure_loaded().unwrap();

        let cx = full.cols() as f64 * 0.5;
        let cy = full.rows() as f64 * 0.5;
        let (gt_x, gt_y) = matcher.coord_transform().image_to_game(cx as f32, cy as f32);

        // Bigmap rotated + scaled (s_l0 = 1.0 -> 1080/4 = 270px span -> zoom = 270 * 2.361 / 1080)
        // Use scale_map_per_quarter_px = 4.0 so 1px@1080p = 1px@1024map (span_y = 1080u -> zoom = 2.361).
        let f_rot = warp_bigmap_1080p_gray(&full, cx, cy, 4.0, 20.0);
        let pose = matcher
            .locate_big_map_pose_view(mat_as_gray_view(&f_rot))
            .unwrap();
        assert!(
            (pose.rect.game_center_x - gt_x).abs() < 6.0
                && (pose.rect.game_center_y - gt_y).abs() < 6.0,
            "{kind:?} center mismatch: got ({}, {}), expected ({gt_x}, {gt_y})",
            pose.rect.game_center_x,
            pose.rect.game_center_y
        );
        assert!(
            crate::math_loc::shortest_angle_diff_deg(pose.rotation_deg, 20.0).abs() < 1.5,
            "{kind:?} rot={}",
            pose.rotation_deg
        );
        assert!((pose.zoom - 2.361).abs() < 0.12, "{kind:?} zoom={}", pose.zoom);
        assert!((pose.scale * pose.zoom - 2.361).abs() < 1e-3);

        // Tracked second frame -> DenseTracking, then reset_tracking -> stateless
        let f_track = warp_bigmap_1080p_gray(&full, cx + 25.0, cy - 18.0, 4.0, 20.0);
        let p_track = matcher
            .locate_big_map_pose_view(mat_as_gray_view(&f_track))
            .unwrap();
        assert_eq!(p_track.match_source, BigMapMatchSource::DenseTracking);
        assert!(p_track.rect.inliers >= 16);

        matcher.reset_tracking();
        let p_stateless = matcher
            .locate_big_map_pose_stateless_view(mat_as_gray_view(&f_rot))
            .unwrap();
        assert_ne!(p_stateless.match_source, BigMapMatchSource::DenseTracking);

        // Minimap pose estimation on 1024 submap (156px <-> 260u -> 260px crop on 1024 map).
        // Pick the highest-contrast 260x260 region near center so void/sea margins aren't sampled.
        let mut best_roi: Option<(i32, i32, f64)> = None;
        for dy in [-512i32, -256, 0, 256, 512] {
            for dx in [-512i32, -256, 0, 256, 512] {
                let x0 = cx as i32 + dx - 130;
                let y0 = cy as i32 + dy - 130;
                if x0 < 0 || y0 < 0 || x0 + 260 > full.cols() || y0 + 260 > full.rows() {
                    continue;
                }
                let roi = Mat::roi(&full, core::Rect::new(x0, y0, 260, 260)).unwrap();
                let mut m_sc = core::Scalar::default();
                let mut s_sc = core::Scalar::default();
                core::mean_std_dev(&roi, &mut m_sc, &mut s_sc, &core::no_array()).unwrap();
                if s_sc[0] >= 18.0 && best_roi.is_none_or(|(_, _, bs)| s_sc[0] > bs) {
                    best_roi = Some((x0, y0, s_sc[0]));
                }
            }
        }
        if let Some((x0, y0, _)) = best_roi {
            let (m_gt_x, m_gt_y) = matcher
                .coord_transform()
                .image_to_game((x0 + 130) as f32, (y0 + 130) as f32);
            let roi = Mat::roi(&full, core::Rect::new(x0, y0, 260, 260)).unwrap();
            let mut roi_bgr = Mat::default();
            imgproc::cvt_color(
                &roi,
                &mut roi_bgr,
                imgproc::COLOR_GRAY2BGR,
                0,
                core::AlgorithmHint::ALGO_HINT_DEFAULT,
            )
            .unwrap();
            let mut mini_156 = Mat::default();
            imgproc::resize(
                &roi_bgr,
                &mut mini_156,
                Size::new(156, 156),
                0.0,
                0.0,
                INTER_AREA,
            )
            .unwrap();
            {
                let d = mini_156.data_bytes_mut().unwrap();
                for py in 0..156usize {
                    for px in 0..156usize {
                        let dx = px as f32 - 78.0;
                        let dy = py as f32 - 78.0;
                        let r = dx.hypot(dy);
                        let ang = dy.atan2(dx).to_degrees().rem_euclid(360.0);
                        let diff = ((ang - 0.0 + 540.0).rem_euclid(360.0) - 180.0).abs();
                        if diff <= 45.5 {
                            let a2 = ((137.0 + 1.43 * r).min(255.0)) / 255.0;
                            let p = (py * 156 + px) * 3;
                            for c in 0..3 {
                                let v = (d[p + c] as f32) * a2 + 255.0 * (1.0 - a2);
                                d[p + c] = v.clamp(0.0, 255.0) as u8;
                            }
                        }
                    }
                }
            }
            let mut canvas_212 =
                Mat::zeros(212, 212, core::CV_8UC3).unwrap().to_mat().unwrap();
            let mut center_roi =
                Mat::roi_mut(&mut canvas_212, core::Rect::new(28, 28, 156, 156)).unwrap();
            mini_156.copy_to(&mut center_roi).unwrap();
            let m_pose = matcher
                .locate_minimap_pose_view(mat_as_bgr_view(&canvas_212), Some((m_gt_x + 8.0, m_gt_y - 8.0)))
                .unwrap()
                .unwrap_or_else(|| panic!("{kind:?} minimap pose failed at ({x0},{y0})"));
            assert!(
                (m_pose.base.game_x - m_gt_x).abs() < 6.0
                    && (m_pose.base.game_y - m_gt_y).abs() < 6.0,
                "{kind:?} minimap pos mismatch: got ({}, {}), expected ({m_gt_x}, {m_gt_y})",
                m_pose.base.game_x,
                m_pose.base.game_y
            );
            assert!((m_pose.map_scale - 1.0).abs() < 0.08, "{kind:?} map_scale={}", m_pose.map_scale);
            assert!(m_pose.map_rotation_deg.abs() < 3.0, "{kind:?} map_rot={}", m_pose.map_rotation_deg);
        }
    }
    if tested > 0 {
        eprintln!("[submap_pose] verified {tested} real submap directories");
    }
}

#[test]
fn synthetic_submap_pose_tracking_stateless_and_rotation_always_runs() {
    // Zero-external-file synthetic SubMap test ensuring CI always exercises SubMapSiftMatcher
    // BigMapPoseOutput, rotated bigmap, stateless parity, reset_tracking, and minimap pose.
    let (w, h) = (2048i32, 2048i32);
    let mut map_gray =
        Mat::new_rows_cols_with_default(h, w, core::CV_8UC1, core::Scalar::all(120.0)).unwrap();
    {
        let data = map_gray.data_bytes_mut().unwrap();
        let mut rng = 0xB61_2026_0001u64;
        let mut blobs = Vec::with_capacity(220);
        for _ in 0..220 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let bx = 120.0 + ((rng & 0xFFFF) as f32 / 65535.0) * 1808.0;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let by = 120.0 + ((rng & 0xFFFF) as f32 / 65535.0) * 1808.0;
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let amp = if (rng & 1) == 0 { 72.0 } else { -65.0 };
            let r2 = 160.0 + ((rng & 0xFF) as f32) * 5.0;
            blobs.push((bx, by, amp, r2));
        }
        for y in 0..h as usize {
            let fy = y as f32;
            for x in 0..w as usize {
                let fx = x as f32;
                let mut acc = 120.0f32;
                for &(bx, by, amp, r2) in &blobs {
                    let d2 = (fx - bx) * (fx - bx) + (fy - by) * (fy - by);
                    if d2 < r2 * 4.0 {
                        acc += amp * (-d2 / r2).exp();
                    }
                }
                // Non-periodic ridges & corners for crisp FAST/SIFT features
                let grid = if ((x / 64 + y / 64) & 1) == 0 { 12.0 } else { -12.0 };
                let ring = ((fx * 0.085).sin() * (fy * 0.075).cos()) * 16.0;
                data[y * w as usize + x] = (acc + grid + ring).clamp(15.0, 240.0) as u8;
            }
        }
    }

    let tmp_dir = std::env::temp_dir().join(format!("bgi_cv_synth_submap_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir).unwrap();
    let params = opencv::core::Vector::<i32>::new();
    imwrite(
        tmp_dir.join("Enkanomiya_0_1024.png").as_os_str(),
        &map_gray,
        &params,
    )
    .unwrap();

    let mut matcher = SubMapSiftMatcher::new(SceneMapKind::Enkanomiya, &tmp_dir).unwrap();
    matcher.ensure_loaded().unwrap();
    assert_eq!(matcher.loaded_layer_count(), 1);

    let cx = 1024.0f64;
    let cy = 1024.0f64;
    let (gt_x, gt_y) = matcher.coord_transform().image_to_game(cx as f32, cy as f32);

    // 1. Global + rotated (-24 deg) bigmap pose
    let f_rot = warp_bigmap_1080p_gray(&map_gray, cx, cy, 4.0, -24.0);
    let pose = matcher
        .locate_big_map_pose_view(mat_as_gray_view(&f_rot))
        .unwrap();
    assert!((pose.rect.game_center_x - gt_x).abs() < 4.0);
    assert!((pose.rect.game_center_y - gt_y).abs() < 4.0);
    assert!(crate::math_loc::shortest_angle_diff_deg(pose.rotation_deg, -24.0).abs() < 1.2);
    assert!((pose.zoom - 2.361).abs() < 0.08);
    assert!((pose.scale * pose.zoom - 2.361).abs() < 1e-3);

    // 2. Tracked second step
    let f_step = warp_bigmap_1080p_gray(&map_gray, cx + 18.0, cy - 14.0, 4.0, -24.0);
    let p_track = matcher
        .locate_big_map_pose_view(mat_as_gray_view(&f_step))
        .unwrap();
    assert_eq!(p_track.match_source, BigMapMatchSource::DenseTracking);
    assert!(p_track.rect.inliers >= 16);

    // 3. reset_tracking + stateless parity
    matcher.reset_tracking();
    let p_stateless = matcher
        .locate_big_map_pose_stateless_view(mat_as_gray_view(&f_rot))
        .unwrap();
    assert_ne!(p_stateless.match_source, BigMapMatchSource::DenseTracking);
    assert!((p_stateless.rect.game_center_x - gt_x).abs() < 4.0);

    // 4. Minimap pose estimation
    let roi = Mat::roi(&map_gray, core::Rect::new(1024 - 130, 1024 - 130, 260, 260)).unwrap();
    let mut roi_bgr = Mat::default();
    imgproc::cvt_color(
        &roi,
        &mut roi_bgr,
        imgproc::COLOR_GRAY2BGR,
        0,
        core::AlgorithmHint::ALGO_HINT_DEFAULT,
    )
    .unwrap();
    let mut mini_156 = Mat::default();
    imgproc::resize(
        &roi_bgr,
        &mut mini_156,
        Size::new(156, 156),
        0.0,
        0.0,
        INTER_AREA,
    )
    .unwrap();
    let mut canvas_212 = Mat::zeros(212, 212, core::CV_8UC3).unwrap().to_mat().unwrap();
    let mut center_roi =
        Mat::roi_mut(&mut canvas_212, core::Rect::new(28, 28, 156, 156)).unwrap();
    mini_156.copy_to(&mut center_roi).unwrap();
    let m_pose = matcher
        .locate_minimap_pose_view(mat_as_bgr_view(&canvas_212), Some((gt_x + 6.0, gt_y - 6.0)))
        .unwrap()
        .expect("expected synthetic submap minimap pose");
    assert!((m_pose.base.game_x - gt_x).abs() < 4.0);
    assert!((m_pose.base.game_y - gt_y).abs() < 4.0);
    assert!((m_pose.map_scale - 1.0).abs() < 0.06);
    assert!(m_pose.map_rotation_deg.abs() < 2.0);

    let _ = std::fs::remove_dir_all(&tmp_dir);
}
