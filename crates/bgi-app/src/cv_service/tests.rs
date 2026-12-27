use super::ocr_ui::*;
use super::tasks::*;
use super::*;
use bgi_control::{UiSnapshot, create_control_bus};
use bgi_cv::ui_templates::UiScreens;

#[test]
fn reward_count_ocr_rejects_low_confidence_and_preserves_structural_corrections() {
    let preparation = |width: i32, components: usize| RewardCountPreparationView {
        normalized: bgi_cv::CvImage::empty(),
        component_count: components,
        foreground_bounds: Some(bgi_task::RewardCardRect {
            x: 0,
            y: 0,
            width,
            height: 20,
        }),
    };
    let ocr = |text: &str, confidence: f32| OcrResult {
        text: text.into(),
        regions: vec![bgi_infer::OcrRegion {
            text: text.into(),
            score: confidence,
            x: 0.0,
            y: 0.0,
            width: 20.0,
            height: 20.0,
        }],
    };
    assert_eq!(
        reward_count_from_ocr(&ocr("１２", 0.9), &preparation(20, 2)),
        Some(12)
    );
    assert_eq!(
        reward_count_from_ocr(&ocr("12", 0.89), &preparation(20, 2)),
        None
    );
    assert_eq!(
        reward_count_from_ocr(&ocr("x1", 0.99), &preparation(8, 1)),
        Some(1)
    );
    assert_eq!(
        reward_count_from_ocr(&ocr("1", 0.99), &preparation(14, 1)),
        Some(7)
    );
    assert_eq!(
        reward_count_from_ocr(&ocr("1个", 0.99), &preparation(20, 2)),
        None
    );
    assert_eq!(
        reward_count_from_ocr(&ocr("", 0.99), &preparation(20, 2)),
        None
    );
}

#[test]
fn weapon_name_catalog_resets_with_assets() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = CvOcrServices::new(PathBuf::from("."), core.log_publisher());
    services.infer.lock().unwrap().weapon_name_catalog = Some(
        WeaponNameCatalog::from_csv("item_name,item_class_id\n西风剑,weapon:sword\n").unwrap(),
    );
    services.set_assets_dir(PathBuf::from("."));
    assert!(services.infer.lock().unwrap().weapon_name_catalog.is_none());
}

#[test]
fn fishing_matcher_is_lazy_builtin_and_resets_with_assets() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = CvOcrServices::new(PathBuf::from("."), core.log_publisher());
    assert!(services.templates.lock().unwrap().fishing_matcher.is_none());

    {
        let mut tpl = services.templates.lock().unwrap();
        services.ensure_fishing_matcher_locked(&mut tpl).unwrap();
        assert!(tpl.fishing_matcher.is_some());
    }

    services.set_assets_dir(PathBuf::from("."));
    assert!(services.templates.lock().unwrap().fishing_matcher.is_none());
}

#[test]
fn expedition_matcher_is_lazy_builtin_and_never_invents_completion() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = CvOcrServices::new(PathBuf::from("."), core.log_publisher());
    assert!(services.templates.lock().unwrap().expedition_matcher.is_none());

    let blank = vec![0_u8; 1920 * 1080 * 3].into_boxed_slice();
    assert!(
        services
            .detect_expedition_step(&blank, 1920, 1080, true)
            .unwrap()
            .is_none()
    );
    services.set_assets_dir(PathBuf::from("."));
    assert!(services.templates.lock().unwrap().expedition_matcher.is_none());
}

#[test]
fn weapon_ocr_requires_complete_confident_and_unambiguous_fields() {
    let catalog =
        WeaponNameCatalog::from_csv("item_name,item_class_id\n西风剑,weapon:sword\n").unwrap();
    let hit = |text: &str, confidence: f32| OcrHit {
        text: text.into(),
        center_x: 0,
        center_y: 0,
        confidence,
    };
    let name = [hit("西风剑", 0.9)];
    let level = [hit("Lv.20", 0.95), hit("90", 0.99)];
    let details = weapon_details_from_hits(&name, &level, &catalog).unwrap();
    assert_eq!(details.name, "西风剑");
    assert_eq!((details.level, details.level_limit), (20, 90));
    assert_eq!(
        weapon_details_from_hits(&[hit("西风创", 0.99)], &level, &catalog)
            .unwrap()
            .name,
        "西风剑"
    );

    for invalid_name in [
        vec![],
        vec![hit("西风剑", 0.89)],
        vec![hit("西风剑", f32::NAN)],
        vec![hit("赤凰剑", 0.99)],
        vec![hit("完全不相关的名字", 0.99)],
    ] {
        assert!(weapon_details_from_hits(&invalid_name, &level, &catalog).is_none());
    }
    let ambiguous = WeaponNameCatalog::from_csv(
        "item_name,item_class_id\n西风剑,weapon:sword\n西风创,weapon:sword\n",
    )
    .unwrap();
    assert!(weapon_details_from_hits(&[hit("西风锻", 0.99)], &level, &ambiguous).is_none());
    for invalid_level in [
        vec![],
        vec![hit("20", 0.99)],
        vec![hit("90/20", 0.99)],
        vec![hit("20", 0.99), hit("90", 0.89)],
    ] {
        assert!(weapon_details_from_hits(&name, &invalid_level, &catalog).is_none());
    }
}

#[test]
fn weapon_normalized_rois_preserve_scaled_pixel_bounds() {
    for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
        let rois = weapon_rois(width, height).unwrap();
        for pixel in [rois.name, rois.level] {
            let normalized = weapon_roi_to_normalized(pixel, width, height);
            assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
            assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
            assert_eq!(
                (normalized.x1 * width as f32).ceil() as u32,
                pixel.x + pixel.width
            );
            assert_eq!(
                (normalized.y1 * height as f32).ceil() as u32,
                pixel.y + pixel.height
            );
        }
    }
}

#[test]
fn talent_ocr_requires_page_gate_and_complete_confident_fields() {
    let hit = |text: &str, confidence: f32| OcrHit {
        text: text.into(),
        center_x: 0,
        center_y: 0,
        confidence,
    };
    let page = [hit("天赋介绍", 0.95)];
    let talent_type = [hit("元素战技", 0.99)];
    let level = [hit("Lv.10", 0.99)];
    let details = talent_details_from_hits(&page, &talent_type, &level, &[]).unwrap();
    assert_eq!(details.talent_type, bgi_task::TalentType::Skill);
    assert_eq!(details.level, 10);
    assert!(!details.has_bonus);
    let bonus =
        talent_details_from_hits(&page, &talent_type, &level, &[hit("天赋等级+3", 0.9)])
            .unwrap();
    assert!(bonus.has_bonus);

    for invalid_page in [
        vec![],
        vec![hit("普通攻击", 0.99)],
        vec![hit("天赋介绍", 0.89)],
        vec![hit("天赋介绍", f32::INFINITY)],
    ] {
        assert!(talent_details_from_hits(&invalid_page, &talent_type, &level, &[]).is_none());
    }
    for invalid_type in [
        vec![],
        vec![hit("普通攻击 元素战技", 0.99)],
        vec![hit("元素战技", 0.89)],
    ] {
        assert!(talent_details_from_hits(&page, &invalid_type, &level, &[]).is_none());
    }
    for invalid_level in [
        vec![],
        vec![hit("Lv.", 0.99)],
        vec![hit("0", 0.99)],
        vec![hit("10", 0.89)],
    ] {
        assert!(talent_details_from_hits(&page, &talent_type, &invalid_level, &[]).is_none());
    }
    for invalid_bonus in [
        vec![hit("命之座", 0.99)],
        vec![hit("天赋等级+2", 0.99)],
        vec![hit("天赋等级+3", 0.89)],
        vec![hit("天赋等级+3", f32::NAN)],
    ] {
        assert!(
            talent_details_from_hits(&page, &talent_type, &level, &invalid_bonus).is_none()
        );
    }
}

#[test]
fn talent_normalized_rois_preserve_scaled_pixel_bounds() {
    for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
        let rois = talent_rois(width, height).unwrap();
        for pixel in [rois.page_gate, rois.talent_type, rois.level, rois.bonus] {
            let normalized = talent_roi_to_normalized(pixel, width, height);
            assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
            assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
            assert_eq!(
                (normalized.x1 * width as f32).ceil() as u32,
                pixel.x + pixel.width
            );
            assert_eq!(
                (normalized.y1 * height as f32).ceil() as u32,
                pixel.y + pixel.height
            );
        }
    }
}

#[test]
fn character_attribute_ocr_accepts_page_gate_and_level_pair() {
    let hit = |text: &str, confidence: f32| OcrHit {
        text: text.into(),
        center_x: 0,
        center_y: 0,
        confidence,
    };
    assert!(attribute_page_from_hits(&[hit("属性", 0.55)]));
    assert!(attribute_page_from_hits(&[
        hit("武器", 0.1),
        hit("属性", 0.99),
    ]));
    for invalid_gate in [
        vec![],
        vec![hit("武器", 0.99)],
        vec![hit("属性", 0.49)],
        vec![hit("属性", f32::NAN)],
    ] {
        assert!(!attribute_page_from_hits(&invalid_gate));
    }

    let details =
        character_attribute_details_from_hits(&[hit("Lv.90", 0.95), hit("90", 0.99)]).unwrap();
    assert_eq!((details.level, details.level_limit), (90, 90));
    // A glyph scoring below the old 0.90 floor must not void the sample.
    let loose =
        character_attribute_details_from_hits(&[hit("90", 0.88), hit("90", 0.91)]).unwrap();
    assert_eq!((loose.level, loose.level_limit), (90, 90));
    // Trailing digits are ignored, as in C# `NumberRegex.Matches[0..2]`.
    let extra = character_attribute_details_from_hits(&[hit("90/90/90", 0.99)]).unwrap();
    assert_eq!((extra.level, extra.level_limit), (90, 90));
    for invalid_level in [
        vec![],
        vec![hit("90", 0.99)],
        vec![hit("90/89", 0.99)],
        vec![hit("90", 0.99), hit("90", 0.49)],
        vec![hit("90/90", f32::INFINITY)],
    ] {
        assert!(character_attribute_details_from_hits(&invalid_level).is_none());
    }
}

#[test]
fn character_attribute_normalized_roi_preserves_scaled_pixel_bounds() {
    for (width, height) in [(1920, 1080), (1280, 720), (2560, 1440)] {
        let pixel = character_attribute_roi(width, height).unwrap();
        let normalized = character_attribute_roi_to_normalized(pixel, width, height);
        assert_eq!((normalized.x0 * width as f32).floor() as u32, pixel.x);
        assert_eq!((normalized.y0 * height as f32).floor() as u32, pixel.y);
        assert_eq!(
            (normalized.x1 * width as f32).ceil() as u32,
            pixel.x + pixel.width
        );
        assert_eq!(
            (normalized.y1 * height as f32).ceil() as u32,
            pixel.y + pixel.height
        );
    }
}

#[test]
fn fishing_ocr_roi_is_exact_top_center_third() {
    for (width, height, expected) in [
        (1_920, 1_080, (640, 0, 1_280, 540)),
        (1_919, 1_079, (639, 0, 1_278, 539)),
        (1_280, 720, (426, 0, 852, 360)),
        (3, 3, (1, 0, 2, 1)),
    ] {
        let roi = fishing_bite_roi(width, height);
        // Match recognize_frame_roi's floor/ceil conversion to pixels.
        let actual = [
            (roi.x0 * width as f32).floor() as u32,
            (roi.y0 * height as f32).floor() as u32,
            (roi.x1 * width as f32).ceil() as u32,
            (roi.y1 * height as f32).ceil() as u32,
        ];
        let expected = [expected.0, expected.1, expected.2, expected.3];
        assert_eq!(actual, expected);
    }
}

#[test]
fn screen_classification_uses_specific_ui_precedence() {
    assert_eq!(classify_screens(&UiScreens::default()), UiCategory::Unknown);
    assert_eq!(
        classify_screens(&UiScreens {
            talk: true,
            paimon_menu: true,
            ..Default::default()
        }),
        UiCategory::Talk
    );
    assert_eq!(
        classify_screens(&UiScreens {
            paimon_menu: true,
            ..Default::default()
        }),
        UiCategory::Gameplay
    );
    assert_eq!(
        classify_screens(&UiScreens {
            inventory: true,
            ..Default::default()
        }),
        UiCategory::Inventory
    );
    assert_eq!(
        classify_screens(&UiScreens {
            paimon_menu: true,
            inventory: true,
            ..Default::default()
        }),
        UiCategory::Gameplay
    );
    assert_eq!(
        classify_screens(&UiScreens {
            paimon_menu: true,
            inventory: true,
            in_domain: true,
            ..Default::default()
        }),
        UiCategory::Domain
    );
}

#[test]
fn lock_domains_are_independent_and_do_not_block_each_other() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = Arc::new(CvOcrServices::new(PathBuf::from("."), core.log_publisher()));

    // Holding `ocr` must NOT block `map`, `infer`, `templates`, or `assets_root`.
    {
        let _ocr_guard = services.ocr.lock().unwrap();
        let s = services.clone();
        let h = std::thread::spawn(move || {
            s.set_last_minimap_pos(Some((12.0, 34.0)));
            let _ = s.active_map_kind();
            s.reset_cooking_ui_cache();
            let _ = s.assets_root();
            drop(s.infer.try_lock().expect("infer lock must stay free while ocr is held"));
            drop(s.templates.try_lock().expect("templates lock must stay free while ocr is held"));
        });
        h.join().expect("other domains must not block while ocr lock is held");
    }

    // Holding `map` must NOT block `ocr`, `infer`, or `templates`.
    {
        let _map_guard = services.map.lock().unwrap();
        let s = services.clone();
        let h = std::thread::spawn(move || {
            drop(s.ocr.try_lock().expect("ocr lock must stay free while map is held"));
            drop(s.infer.try_lock().expect("infer lock must stay free while map is held"));
            drop(s.templates.try_lock().expect("templates lock must stay free while map is held"));
        });
        h.join().expect("other domains must not block while map lock is held");
    }

    // Holding `templates` must NOT block `reset_cooking_ui_cache` (non-blocking try_lock).
    {
        let _tpl_guard = services.templates.lock().unwrap();
        let s = services.clone();
        let h = std::thread::spawn(move || {
            s.reset_cooking_ui_cache();
        });
        h.join().expect("reset_cooking_ui_cache must not block when templates is busy");
    }
}

#[test]
fn unload_idle_models_is_non_blocking_when_ocr_is_busy_and_keeps_idle_ttl() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = Arc::new(CvOcrServices::new(PathBuf::from("."), core.log_publisher()));

    // Set an expired last_used timestamp while OCR lock is held by another thread:
    // `unload_idle_models` must return promptly via try_lock instead of blocking.
    {
        let mut ocr = services.ocr.lock().unwrap();
        ocr.last_used = Some(Instant::now() - Duration::from_secs(600));
        let s = services.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            s.unload_idle_models(Duration::from_secs(120));
        })
        .join()
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "unload_idle_models should not block while ocr lock is held"
        );
    }

    // Once free, unload_idle_models executes cleanly even with no loaded engine.
    services.unload_idle_models(Duration::from_secs(120));
}

#[test]
fn ocr_lock_poisoning_does_not_poison_other_domains() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = Arc::new(CvOcrServices::new(PathBuf::from("."), core.log_publisher()));

    let s = services.clone();
    let res = std::thread::spawn(move || {
        let _guard = s.ocr.lock().unwrap();
        panic!("simulated OCR panic");
    })
    .join();
    assert!(res.is_err());
    assert!(services.ocr.is_poisoned());
    assert!(!services.map.is_poisoned());
    assert!(!services.infer.is_poisoned());
    assert!(!services.templates.is_poisoned());

    // Other domains continue operating normally.
    services.set_last_minimap_pos(Some((1.0, 2.0)));
    assert_eq!(services.map.lock().unwrap().last_minimap_pos, Some((1.0, 2.0)));
    services.reset_cooking_ui_cache();
}

#[test]
fn set_assets_dir_resets_all_domains_without_deadlock() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = CvOcrServices::new(PathBuf::from("."), core.log_publisher());

    services.set_last_minimap_pos(Some((100.0, 200.0)));
    services.ocr.lock().unwrap().last_used = Some(Instant::now());
    services.templates.lock().unwrap().cooking_page = true;
    services.infer.lock().unwrap().combat_load_e = Some(true);
    let prev_gen = services.map.lock().unwrap().map_assets_gen;

    services.set_assets_dir(PathBuf::from("."));

    assert_eq!(services.map.lock().unwrap().last_minimap_pos, None);
    assert_eq!(
        services.map.lock().unwrap().map_assets_gen,
        prev_gen.wrapping_add(1)
    );
    assert!(services.ocr.lock().unwrap().last_used.is_none());
    assert!(!services.templates.lock().unwrap().cooking_page);
    assert!(services.infer.lock().unwrap().combat_load_e.is_none());
}

#[test]
fn try_ocr_roi_returns_none_immediately_when_ocr_is_busy() {
    let (_, _, core) = create_control_bus(UiSnapshot::default());
    let services = Arc::new(CvOcrServices::new(PathBuf::from("."), core.log_publisher()));
    let _ocr_guard = services.ocr.lock().unwrap();
    let blank = vec![0u8; 64 * 64 * 3];
    let out = services.try_ocr_roi_step_with_level(
        &blank,
        64,
        64,
        true,
        0.0,
        0.0,
        1.0,
        1.0,
        LogLevel::Debug,
    );
    assert!(out.is_none(), "expected None when OCR domain lock is busy");
}
