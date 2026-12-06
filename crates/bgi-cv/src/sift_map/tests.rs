use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use opencv::core::{self, Mat, MatTraitConst, Size};
use opencv::imgcodecs::{IMREAD_GRAYSCALE, imread};
use opencv::imgproc::{self, INTER_AREA};
use opencv::prelude::MatExprTraitConst;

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
        assert!(
            (gx - expected_x).abs() < 4.0 && (gy - expected_y).abs() < 4.0,
            "expected ({expected_x}, {expected_y}), got ({gx}, {gy})"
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
    let mut localizer = MiniMapSiftLocalizer::new(dir, Duration::from_secs(60)).unwrap();
    localizer.ensure_loaded().unwrap();
    let load_ms = started.elapsed().as_millis();
    let layer_count = localizer.loaded_layer_count();
    assert!(layer_count >= 1);

    // 验证至冬目标坐标 (6940.2, 8730.3) 附近在 2048 分块特征库中具备足够特征点。
    let (img_x, img_y) = localizer.coord.game_to_image(6940.2, 8730.3);
    let (pts, desc) = localizer.layers[0].block_for_image_pos(img_x, img_y).unwrap();
    eprintln!(
        "[2048 SIFT] loaded {} layers in {}ms, block around Snezhnaya (6940.2, 8730.3) has {} kps, desc={}x{}",
        layer_count,
        load_ms,
        pts.len(),
        desc.rows(),
        desc.cols(),
    );
    assert!(pts.len() > 100, "expected SIFT keypoints near Snezhnaya, got {}", pts.len());
    assert_eq!(pts.len(), desc.rows() as usize);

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
            SubMapSiftMatcher::new(SceneMapKind::MoonCanon, &moon_dir, Duration::from_secs(30))
                .unwrap();
        matcher.ensure_loaded().unwrap();
        assert_eq!(matcher.loaded_layer_count(), 1);
    }
}
