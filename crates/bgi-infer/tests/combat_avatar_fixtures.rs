#![cfg(feature = "combat")]

use std::path::PathBuf;

use bgi_cv::CvImage;
use bgi_cv::combat_templates::{
    CombatTemplateMatcher, asset_scale, combat_rois_pixel,
};
use bgi_infer::combat_classifier::CombatClassifier;

#[test]
#[ignore = "requires BGI_COMBAT_MODEL_DIR and BGI_AVATAR_FIXTURE_DIR"]
fn csharp_coop_screenshots_match_expected_avatar_order() {
    let model_dir = PathBuf::from(
        std::env::var("BGI_COMBAT_MODEL_DIR").expect("BGI_COMBAT_MODEL_DIR is required"),
    );
    let fixture_dir = PathBuf::from(
        std::env::var("BGI_AVATAR_FIXTURE_DIR").expect("BGI_AVATAR_FIXTURE_DIR is required"),
    );
    let mut classifier = CombatClassifier::load(model_dir, false).unwrap();
    let matcher = CombatTemplateMatcher::new().unwrap();
    let cases = [
        ("别人进我世界_2人.png", vec!["Arlecchino", "Zhongli"]),
        ("别人进我世界_3人.png", vec!["Arlecchino", "Zhongli"]),
        ("别人进我世界_4人.png", vec!["Arlecchino"]),
        ("别人进我世界_4人_2.png", vec!["Arlecchino"]),
        ("我进别人世界_2人.png", vec!["Arlecchino", "Zhongli"]),
        ("我进别人世界_3人.png", vec!["Arlecchino"]),
        ("我进别人世界_4人.png", vec!["Arlecchino"]),
    ];

    for (file, expected) in cases {
        let path = fixture_dir.join(file);
        let image = CvImage::imread_color(&path).unwrap();
        assert!(!image.is_empty(), "empty fixture: {path:?}");
        let view = image.as_image_view().unwrap();
        let multiplayer = matcher.detect_multiplayer_view(view).unwrap();
        let scale = asset_scale(image.cols(), image.rows());
        let layout = matcher
            .discover_layout_or_fixed_view(view, multiplayer.status, scale)
            .unwrap();
        assert_eq!(
            layout.index_pixel_rects().len(),
            expected.len(),
            "slot count mismatch: {file}, layout={:?}",
            layout.source
        );
        let actual: Vec<String> = layout
            .avatar_pixel_rois()
            .into_iter()
            .enumerate()
            .map(|(idx, roi)| {
                let roi =
                    roi.unwrap_or_else(|| panic!("invalid avatar ROI at slot {idx}: {file}"));
                let crop = view.subview(roi).unwrap();
                classifier.classify_avatar_view(crop).unwrap().label
            })
            .collect();
        assert_eq!(actual, expected, "avatar order mismatch: {file}");
    }
}

#[test]
#[ignore = "requires BGI_COMBAT_MODEL_DIR and BGI_AVATAR_FIXTURE_DIR"]
fn csharp_e_classifier_screenshots_match_expected_labels() {
    let model_dir = PathBuf::from(
        std::env::var("BGI_COMBAT_MODEL_DIR").expect("BGI_COMBAT_MODEL_DIR is required"),
    );
    let fixture_dir = PathBuf::from(
        std::env::var("BGI_AVATAR_FIXTURE_DIR").expect("BGI_AVATAR_FIXTURE_DIR is required"),
    );
    let mut classifier = CombatClassifier::load(model_dir, true).unwrap();
    let cases = [
        ("别人进我世界_2人.png", "S Arlecchino 01 nocd"),
        ("别人进我世界_3人.png", "S Arlecchino 01 nocd"),
        ("别人进我世界_4人.png", "S Arlecchino 01 nocd"),
        ("别人进我世界_4人_2.png", "S Arlecchino 01 cd"),
    ];

    for (file, expected) in cases {
        let path = fixture_dir.join(file);
        let image = CvImage::imread_color(&path).unwrap();
        let view = image.as_image_view().unwrap();
        let rois = combat_rois_pixel(
            image.cols(),
            image.rows(),
            asset_scale(image.cols(), image.rows()),
        )
        .unwrap();
        let crop = view.subview(rois.e_classify).unwrap();
        let result = classifier.classify_e_view(crop).unwrap();
        assert_eq!(result.label, expected, "E label mismatch: {file}");
        assert!(result.confidence > 0.7, "low E confidence: {file}");
    }
}
