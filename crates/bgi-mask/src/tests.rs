use super::*;

#[test]
fn null_sink_is_noop() {
    let s = NullMaskSink;
    s.set(
        MaskGroup::recognition("x"),
        vec![MaskShape::Line {
            from: Pt::new(0.0, 0.0),
            to: Pt::new(1.0, 1.0),
            stroke: None,
        }],
    );
    s.clear_all();
}

#[test]
fn board_set_clear_version_noop_copy_and_scope() {
    let b = MaskDrawingBoard::new();
    assert_eq!(b.version(), 0);
    assert!(b.snapshot().is_empty());

    let g = MaskGroup::recognition("combat");
    let shape = MaskShape::Rect {
        bounds: RectPx::new(1.0, 2.0, 3.0, 4.0),
        stroke: Some(Stroke::DEFAULT),
    };

    b.set(g.clone(), vec![shape.clone()]);
    assert_eq!(b.version(), 1);
    assert_eq!(b.snapshot().entries.len(), 1);
    assert_eq!(b.snapshot().entries[0].shapes, vec![shape.clone()]);

    // 内容相同 no-op：version 不变
    b.set(g.clone(), vec![shape.clone()]);
    assert_eq!(b.version(), 1);

    // Set 拷贝一份：调用方后续修改原 list 不影响已存内容
    let mut list = vec![MaskShape::Line {
        from: Pt::new(0.0, 0.0),
        to: Pt::new(9.0, 9.0),
        stroke: None,
    }];
    b.set(g.clone(), list.clone());
    list.clear();
    assert_eq!(b.snapshot().entries[0].shapes.len(), 1);

    // 空 = clear
    b.set(g.clone(), vec![]);
    assert!(b.snapshot().is_empty());
    assert_eq!(b.version(), 3);

    // clear 不存在 no-op
    let v = b.version();
    b.clear(&g);
    assert_eq!(b.version(), v);

    // Scope：drop 清除该分组
    {
        let _sc = b.scope(MaskGroup::feature("hud"));
        b.set(
            MaskGroup::feature("hud"),
            vec![MaskShape::Text {
                text: "CD".into(),
                origin: Pt::new(0.0, 0.0),
                style: None,
            }],
        );
        assert_eq!(b.snapshot().entries.len(), 1);
    }
    assert!(b.snapshot().is_empty());

    b.clear_all();
    assert!(b.snapshot().is_empty());
}

#[test]
fn recognition_vs_feature_and_serde_roundtrip() {
    let snap = MaskSnapshot {
        version: 7,
        entries: vec![
            MaskEntry {
                group: MaskGroup::recognition("idx"),
                shapes: vec![MaskShape::Rect {
                    bounds: RectPx::new(0.0, 0.0, 10.0, 10.0),
                    stroke: None,
                }],
            },
            MaskEntry {
                group: MaskGroup::feature("hud"),
                shapes: vec![MaskShape::Text {
                    text: "钟离".into(),
                    origin: Pt::new(5.0, 5.0),
                    style: Some(TextStyle {
                        numeric: true,
                        ..Default::default()
                    }),
                }],
            },
        ],
        style: MaskStyle {
            override_recognition_stroke: true,
            ..Default::default()
        },
        show_recognition: true,
        metrics: MaskMetrics {
            pixel_to_unit_x: 0.5,
            pixel_to_unit_y: 0.5,
            pixels_per_point: 1.25,
            asset_scale: 1.0,
        },
        target: PxSize::new(1920, 1080),
    };
    let json = serde_json::to_string(&snap).unwrap();
    let back: MaskSnapshot = serde_json::from_str(&json).unwrap();
    assert_eq!(snap, back);
    assert_eq!(back.entries[0].group.kind, MaskKind::Recognition);
    assert_eq!(back.entries[1].group.kind, MaskKind::Feature);
}

#[test]
fn rgba_premultiplied_and_asset_scale() {
    assert_eq!(Rgba::new(255, 0, 0, 128).premultiplied(), [128, 0, 0, 128]);
    assert!((asset_scale(1920, 1080) - 1.0).abs() < 1e-6);
    assert!((asset_scale(3840, 2160) - 1.0).abs() < 1e-6); // min(...,1.0)
    assert!((asset_scale(1280, 720) - (1280.0 / 1920.0)).abs() < 1e-6);
    assert_eq!(asset_scale(0, 0), 0.0);
    assert_eq!(csharp_scale(91.0, 1.5), 136); // (int)(91*1.5)
    assert_eq!(csharp_trunc(-1.7), -1);
}

#[cfg(feature = "software")]
#[test]
fn offscreen_render_rect_produces_png_and_transparent_clear() {
    // 离屏软件渲染（tiny-skia + ab_glyph），零 GPU/窗口依赖 -> RGBA8 + PNG。
    let snap = MaskSnapshot {
        version: 1,
        entries: vec![MaskEntry {
            group: MaskGroup::recognition("combat.layout"),
            shapes: vec![MaskShape::Rect {
                bounds: RectPx::new(10.0, 10.0, 40.0, 30.0),
                stroke: Some(Stroke::DEFAULT),
            }],
        }],
        style: MaskStyle::default(),
        show_recognition: true,
        metrics: MaskMetrics::default(),
        target: PxSize::new(64, 64),
    };
    let img = crate::software::render_offscreen(&snap, PxSize::new(64, 64), crate::PxFormat::Rgba8)
        .expect("offscreen render");
    assert_eq!(img.width, 64);
    assert_eq!(img.height, 64);
    assert_eq!(img.rgba.len(), 64 * 64 * 4);
    assert_eq!(
        &img.png[..8],
        &[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]
    ); // PNG magic
    let corner = &img.rgba[0..4];
    assert_eq!(corner, &[0, 0, 0, 0], "transparent clear"); // LoadOp::Clear(TRANSPARENT)
    let dir = std::env::temp_dir();
    let p = dir.join("bgi_mask_offscreen_test.png");
    img.save_png(&p).unwrap();
    assert!(p.exists());
}

#[test]
fn mask_board_isolates_kind_sorts_by_z_index_and_clears_prefix() {
    let b = MaskDrawingBoard::new();
    let r = MaskShape::Rect {
        bounds: RectPx::new(0.0, 0.0, 10.0, 10.0),
        stroke: None,
    };
    b.set(MaskGroup::feature("shared").with_z_index(30), vec![r.clone()]);
    b.set(MaskGroup::recognition("shared").with_z_index(10), vec![r.clone()]);
    b.set(MaskGroup::feature("map").with_z_index(-10), vec![r.clone()]);

    let snap = b.snapshot();
    assert_eq!(snap.entries.len(), 3);
    assert_eq!(snap.entries[0].group.name, "map");
    assert_eq!(snap.entries[1].group.kind, MaskKind::Recognition);
    assert_eq!(snap.entries[2].group.kind, MaskKind::Feature);

    // Clearing recognition("shared") must not remove feature("shared")
    b.clear(&MaskGroup::recognition("shared"));
    let snap2 = b.snapshot();
    assert_eq!(snap2.entries.len(), 2);
    assert!(snap2
        .entries
        .iter()
        .any(|e| e.group.kind == MaskKind::Feature && e.group.name == "shared"));

    // clear_prefix only removes matching kind + prefix
    b.set(MaskGroup::recognition("script.a"), vec![r.clone()]);
    b.set(MaskGroup::recognition("script.b"), vec![r.clone()]);
    b.set(MaskGroup::feature("script.keep"), vec![r]);
    assert!(b.clear_prefix(MaskKind::Recognition, "script."));
    let snap3 = b.snapshot();
    assert!(!snap3
        .entries
        .iter()
        .any(|e| e.group.kind == MaskKind::Recognition && e.group.name.starts_with("script.")));
    assert!(snap3
        .entries
        .iter()
        .any(|e| e.group.kind == MaskKind::Feature && e.group.name == "script.keep"));
}
