use super::*;

fn make_checker_bgra(w: u32, h: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            let hi = (x + y) % 2 == 0;
            buf[idx] = if hi { 240 } else { 20 };
            buf[idx + 1] = if hi { 180 } else { 60 };
            buf[idx + 2] = if hi { 100 } else { 220 };
            buf[idx + 3] = 255;
        }
    }
    buf
}

#[test]
fn empty_annotations_returns_original_buffer() {
    let src = make_checker_bgra(16, 16);
    let out = composite_annotations_onto_bgra(16, 16, &src, &[]);
    assert_eq!(out, src);
}

#[test]
fn mosaic_irreversibly_destroys_source_pixels() {
    let src = make_checker_bgra(16, 16);
    let item = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Mosaic {
            rect: AnnotationRect {
                x: 0.0,
                y: 0.0,
                width: 16.0,
                height: 16.0,
            },
            block_size: 8,
        },
    };
    let out = composite_annotations_onto_bgra(16, 16, &src, &[item]);
    assert_ne!(out, src);
    // Every pixel inside the first 8x8 block must now be identical (source detail destroyed).
    let first = &out[0..4];
    for y in 0..8 {
        for x in 0..8 {
            let idx = ((y * 16 + x) * 4) as usize;
            assert_eq!(&out[idx..idx + 4], first);
        }
    }
}

#[test]
fn out_of_bounds_marks_do_not_panic() {
    let src = make_checker_bgra(12, 12);
    let marks = vec![
        AnnotationItem {
            id: 1,
            kind: AnnotationKind::Spotlight {
                rect: AnnotationRect {
                    x: -50.0,
                    y: -50.0,
                    width: 200.0,
                    height: 200.0,
                },
                dim_alpha: 140,
            },
        },
        AnnotationItem {
            id: 2,
            kind: AnnotationKind::Mosaic {
                rect: AnnotationRect {
                    x: 100.0,
                    y: 100.0,
                    width: 50.0,
                    height: 50.0,
                },
                block_size: 8,
            },
        },
        AnnotationItem {
            id: 3,
            kind: AnnotationKind::Blur {
                rect: AnnotationRect {
                    x: -10.0,
                    y: 5.0,
                    width: 30.0,
                    height: 30.0,
                },
                radius: 4,
            },
        },
        AnnotationItem {
            id: 4,
            kind: AnnotationKind::Arrow {
                start: AnnotationPoint::new(-20.0, -20.0),
                end: AnnotationPoint::new(50.0, 50.0),
                color: AnnotationColor::RED,
                stroke_width: 4.0,
                tapered: false,
                glow_color: None,
            },
        },
        AnnotationItem {
            id: 5,
            kind: AnnotationKind::Text {
                pos: AnnotationPoint::new(-5.0, 2.0),
                text: "Clip".to_owned(),
                color: AnnotationColor::BLUE,
                font_size: 16.0,
                max_width: None,
            },
        },
    ];
    let out = composite_annotations_onto_bgra(12, 12, &src, &marks);
    assert_eq!(out.len(), src.len());
}

#[test]
fn spotlight_dims_outside_and_preserves_inside() {
    let src = vec![200u8; 16 * 16 * 4];
    let item = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Spotlight {
            rect: AnnotationRect {
                x: 4.0,
                y: 4.0,
                width: 8.0,
                height: 8.0,
            },
            dim_alpha: 128,
        },
    };
    let out = composite_annotations_onto_bgra(16, 16, &src, &[item]);
    // Inside (6,6) preserved
    let inside_idx = ((6 * 16 + 6) * 4) as usize;
    assert_eq!(out[inside_idx], 200);
    // Outside (0,0) dimmed
    assert!(out[0] < 120);
}

#[test]
fn numbered_arrow_renders_badge_and_shaft_safely() {
    let src = vec![240u8; 120 * 80 * 4];
    let marks = vec![
        AnnotationItem {
            id: 1,
            kind: AnnotationKind::NumberedArrow {
                start: AnnotationPoint::new(48.0, 40.0),
                end: AnnotationPoint::new(112.0, 40.0),
                number: 1,
                color: AnnotationColor::RED,
                stroke_width: 3.0,
                badge_radius: 15.0,
                tapered: true,
                glow_color: None,
            },
        },
        AnnotationItem {
            id: 2,
            kind: AnnotationKind::NumberedArrow {
                start: AnnotationPoint::new(20.0, 20.0),
                end: AnnotationPoint::new(28.0, 20.0),
                number: 12,
                color: AnnotationColor::WHITE,
                stroke_width: 3.0,
                badge_radius: 15.0,
                tapered: false,
                glow_color: None,
            },
        },
    ];
    let out = composite_annotations_onto_bgra(120, 80, &src, &marks);
    assert_eq!(out.len(), src.len());
    // Offset badge center (25, 40) alters source pixels cleanly behind start (48, 40).
    let badge_idx = (40 * 120 + 25) * 4;
    assert_ne!(
        &out[badge_idx..badge_idx + 3],
        &src[badge_idx..badge_idx + 3]
    );
    // Arrow shaft alters source pixels near (80, 40).
    let shaft_idx = (40 * 120 + 80) * 4;
    assert_ne!(
        &out[shaft_idx..shaft_idx + 3],
        &src[shaft_idx..shaft_idx + 3]
    );
    // Selected start-endpoint handle at (48, 40) does not obscure badge center (25, 40).
    let preview = composite_annotations_for_preview(120, 80, &src, &marks, Some(1));
    assert_eq!(
        &preview[badge_idx..badge_idx + 4],
        &out[badge_idx..badge_idx + 4]
    );
}

#[test]
fn preview_composite_draws_handles_for_selected_arrow_only() {
    let src = vec![200u8; 100 * 60 * 4];
    let arrow = AnnotationItem {
        id: 7,
        kind: AnnotationKind::Arrow {
            start: AnnotationPoint::new(20.0, 30.0),
            end: AnnotationPoint::new(80.0, 30.0),
            color: AnnotationColor::RED,
            stroke_width: 3.0,
            tapered: false,
            glow_color: None,
        },
    };
    let exported = composite_annotations_onto_bgra(100, 60, &src, std::slice::from_ref(&arrow));
    let preview_none =
        composite_annotations_for_preview(100, 60, &src, std::slice::from_ref(&arrow), None);
    assert_eq!(exported, preview_none);

    let preview_sel = composite_annotations_for_preview(100, 60, &src, &[arrow], Some(7));
    assert_ne!(exported, preview_sel);
}

#[test]
fn preview_composite_draws_eight_handles_for_selected_rect_only() {
    let src = vec![200u8; 120 * 80 * 4];
    let rect_item = AnnotationItem {
        id: 11,
        kind: AnnotationKind::Rect {
            rect: AnnotationRect {
                x: 20.0,
                y: 20.0,
                width: 60.0,
                height: 40.0,
            },
            color: AnnotationColor::RED,
            stroke_width: 3.0,
            glow_color: None,
        },
    };
    let exported = composite_annotations_onto_bgra(120, 80, &src, std::slice::from_ref(&rect_item));
    let preview_none =
        composite_annotations_for_preview(120, 80, &src, std::slice::from_ref(&rect_item), None);
    assert_eq!(exported, preview_none);

    let preview_sel = composite_annotations_for_preview(120, 80, &src, &[rect_item], Some(11));
    assert_ne!(exported, preview_sel);
    // Mid-top handle at (50, 20) renders white center over the red stroke.
    let top_mid_idx = (20 * 120 + 50) * 4;
    assert_eq!(
        &preview_sel[top_mid_idx..top_mid_idx + 3],
        &[
            AnnotationColor::WHITE.b,
            AnnotationColor::WHITE.g,
            AnnotationColor::WHITE.r
        ]
    );
}

#[test]
fn tapered_arrow_is_narrow_at_start_and_wide_near_the_head() {
    let src = vec![240u8; 160 * 40 * 4];
    let arrow = AnnotationItem {
        id: 9,
        kind: AnnotationKind::Arrow {
            start: AnnotationPoint::new(12.0, 20.0),
            end: AnnotationPoint::new(148.0, 20.0),
            color: AnnotationColor::RED,
            stroke_width: 6.0,
            tapered: true,
            glow_color: None,
        },
    };
    let out = composite_annotations_onto_bgra(160, 40, &src, &[arrow]);
    let painted_span = |x: usize| -> usize {
        (0..40)
            .filter(|&y| {
                let idx = (y * 160 + x) * 4;
                out[idx..idx + 3] != src[idx..idx + 3]
            })
            .count()
    };
    let start_span = painted_span(28);
    let end_span = painted_span(118);
    assert!(start_span >= 1, "tapered shaft must paint near the start");
    assert!(
        end_span > start_span,
        "tapered arrow must be wider near the head than at the start ({end_span} vs {start_span})"
    );
}

#[test]
fn partial_eraser_stroke_restores_middle_of_arrow_while_keeping_ends() {
    let src = vec![240u8; 160 * 60 * 4];
    let marks = vec![
        AnnotationItem {
            id: 1,
            kind: AnnotationKind::Arrow {
                start: AnnotationPoint::new(10.0, 30.0),
                end: AnnotationPoint::new(140.0, 30.0),
                color: AnnotationColor::RED,
                stroke_width: 6.0,
                tapered: false,
                glow_color: None,
            },
        },
        AnnotationItem {
            id: 2,
            kind: AnnotationKind::EraserStroke {
                points: vec![
                    AnnotationPoint::new(70.0, 15.0),
                    AnnotationPoint::new(70.0, 45.0),
                ],
                stroke_width: 20.0,
            },
        },
    ];
    let out = composite_annotations_onto_bgra(160, 60, &src, &marks);
    // Middle of shaft at (70, 30) is restored to original background.
    let mid_idx = (30 * 160 + 70) * 4;
    assert_eq!(&out[mid_idx..mid_idx + 4], &src[mid_idx..mid_idx + 4]);
    // Left part of shaft at (25, 30) and arrowhead near (132, 30) remain drawn.
    let left_idx = (30 * 160 + 25) * 4;
    let tip_idx = (30 * 160 + 132) * 4;
    assert_ne!(&out[left_idx..left_idx + 3], &src[left_idx..left_idx + 3]);
    assert_ne!(&out[tip_idx..tip_idx + 3], &src[tip_idx..tip_idx + 3]);
}

#[test]
fn mosaic_stroke_pixelates_only_along_brush_path() {
    let src = make_checker_bgra(64, 64);
    let mark = AnnotationItem {
        id: 1,
        kind: AnnotationKind::MosaicStroke {
            points: vec![
                AnnotationPoint::new(8.0, 32.0),
                AnnotationPoint::new(56.0, 32.0),
            ],
            stroke_width: 18.0,
            block_size: 8,
        },
    };
    let out = composite_annotations_onto_bgra(64, 64, &src, &[mark]);
    // Far corner untouched.
    assert_eq!(&out[0..4], &src[0..4]);
    // Pixels along the middle stroke path are pixelated (altered from checkerboard).
    let mid_idx = (32 * 64 + 32) * 4;
    assert_ne!(&out[mid_idx..mid_idx + 3], &src[mid_idx..mid_idx + 3]);
}

#[test]
fn outer_glow_paints_soft_same_hue_halo_around_vector_stroke() {
    let src = [20u8, 20, 20, 255].repeat(100 * 60);
    let plain = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Arrow {
            start: AnnotationPoint::new(20.0, 30.0),
            end: AnnotationPoint::new(80.0, 30.0),
            color: AnnotationColor::RED,
            stroke_width: 4.0,
            tapered: false,
            glow_color: None,
        },
    };
    let glowing = AnnotationItem {
        id: 2,
        kind: AnnotationKind::Arrow {
            start: AnnotationPoint::new(20.0, 30.0),
            end: AnnotationPoint::new(80.0, 30.0),
            color: AnnotationColor::RED,
            stroke_width: 4.0,
            tapered: false,
            glow_color: Some(AnnotationColor::RED.default_glow_color()),
        },
    };
    let out_plain = composite_annotations_onto_bgra(100, 60, &src, &[plain]);
    let out_glow = composite_annotations_onto_bgra(100, 60, &src, &[glowing]);
    // At y = 24 (6px outside the 4px shaft), plain is untouched while soft rose glow gently
    // lifts the red channel without oversaturating into a harsh neon band.
    let halo_idx = (24 * 100 + 45) * 4;
    assert_eq!(
        &out_plain[halo_idx..halo_idx + 3],
        &src[halo_idx..halo_idx + 3]
    );
    assert!(out_glow[halo_idx + 2] > src[halo_idx + 2] + 20); // R channel softly lifted by rose glow
    assert!(out_glow[halo_idx + 2] < 120); // Restrained alpha avoids muddy neon wall
}

#[test]
fn preview_excluding_omits_active_text_mark_to_avoid_double_rendering() {
    let src = vec![240u8; 100 * 60 * 4];
    let mark = AnnotationItem {
        id: 42,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(10.0, 10.0),
            text: "Hello".to_owned(),
            color: AnnotationColor::RED,
            font_size: 20.0,
            max_width: None,
        },
    };
    let with_text = composite_annotations_for_preview_excluding(
        100,
        60,
        &src,
        std::slice::from_ref(&mark),
        Some(42),
        None,
    );
    assert_ne!(with_text, src);
    let without_text =
        composite_annotations_for_preview_excluding(100, 60, &src, &[mark], Some(42), Some(42));
    assert_eq!(without_text, src);
}

#[test]
fn multiline_text_annotation_renders_second_line_below_first_line() {
    let w = 140u32;
    let h = 100u32;
    let src = vec![240u8; (w * h * 4) as usize];
    let single = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(10.0, 10.0),
            text: "Hello".to_owned(),
            color: AnnotationColor::RED,
            font_size: 20.0,
            max_width: None,
        },
    };
    let multi = AnnotationItem {
        id: 2,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(10.0, 10.0),
            text: "Hello\nWorld".to_owned(),
            color: AnnotationColor::RED,
            font_size: 20.0,
            max_width: None,
        },
    };
    let out_single = composite_annotations_onto_bgra(w, h, &src, &[single]);
    let out_multi = composite_annotations_onto_bgra(w, h, &src, &[multi]);

    // Second line starts at y = 10 + 27 = 37; rows 38..62 must stay untouched in single-line
    // output and contain painted pixels in multi-line output.
    let mut second_line_diff = 0usize;
    for y in 38..62 {
        for x in 10..100 {
            let idx = (y * w as usize + x) * 4;
            assert_eq!(
                &out_single[idx..idx + 3],
                &src[idx..idx + 3],
                "single-line text must not paint second-line band"
            );
            if out_multi[idx..idx + 3] != src[idx..idx + 3] {
                second_line_diff += 1;
            }
        }
    }
    assert!(
        second_line_diff > 20,
        "multi-line text must paint glyphs on the second line, diff={second_line_diff}"
    );
}
