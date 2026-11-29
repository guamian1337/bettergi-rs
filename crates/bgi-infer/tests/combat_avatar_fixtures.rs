#![cfg(feature = "combat")]

use std::path::PathBuf;

use bgi_cv::combat_templates::{CombatTemplateMatcher, asset_scale, combat_rois};
use bgi_infer::combat_classifier::CombatClassifier;
use opencv::{
    core::{Mat, Vector},
    imgcodecs,
    prelude::MatTraitConst,
};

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
        let bytes = std::fs::read(&path).unwrap();
        let mut encoded = Vector::<u8>::new();
        encoded.extend(bytes);
        let image = imgcodecs::imdecode(&encoded, imgcodecs::IMREAD_COLOR).unwrap();
        assert!(!image.empty(), "empty fixture: {path:?}");
        let multiplayer = matcher.detect_multiplayer(&image).unwrap();
        let scale = asset_scale(image.cols(), image.rows());
        let layout = matcher
            .discover_layout_or_fixed(&image, multiplayer.status, scale)
            .unwrap();
        assert_eq!(
            layout.index_rects.len(),
            expected.len(),
            "slot count mismatch: {file}, layout={:?}",
            layout.source
        );
        let actual: Vec<String> = layout
            .avatar_rois
            .iter()
            .map(|roi| {
                let crop = Mat::roi(&image, *roi).unwrap().try_clone().unwrap();
                classifier.classify_avatar(&crop).unwrap().label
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
        let bytes = std::fs::read(&path).unwrap();
        let mut encoded = Vector::<u8>::new();
        encoded.extend(bytes);
        let image = imgcodecs::imdecode(&encoded, imgcodecs::IMREAD_COLOR).unwrap();
        let rois = combat_rois(
            image.cols(),
            image.rows(),
            asset_scale(image.cols(), image.rows()),
        )
        .unwrap();
        let crop = Mat::roi(&image, rois.e_classify)
            .unwrap()
            .try_clone()
            .unwrap();
        let result = classifier.classify_e(&crop).unwrap();
        assert_eq!(result.label, expected, "E label mismatch: {file}");
        assert!(result.confidence > 0.7, "low E confidence: {file}");
    }
}
