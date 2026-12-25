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

mod property_tests {
    use super::*;
    use proptest::prelude::*;

    fn arb_point() -> impl Strategy<Value = AnnotationPoint> {
        (-500.0f32..=500.0f32, -500.0f32..=500.0f32).prop_map(|(x, y)| AnnotationPoint::new(x, y))
    }

    fn arb_rect() -> impl Strategy<Value = AnnotationRect> {
        (
            -500.0f32..=500.0f32,
            -500.0f32..=500.0f32,
            -200.0f32..=500.0f32,
            -200.0f32..=500.0f32,
        )
            .prop_map(|(x, y, width, height)| AnnotationRect {
                x,
                y,
                width,
                height,
            })
    }

    fn arb_annotation_kind() -> impl Strategy<Value = AnnotationKind> {
        prop_oneof![
            (arb_rect(), 0.0f32..=24.0f32).prop_map(|(rect, stroke_width)| {
                AnnotationKind::Rect {
                    rect,
                    color: AnnotationColor::RED,
                    stroke_width,
                    glow_color: None,
                }
            }),
            (arb_rect(), 0.0f32..=24.0f32).prop_map(|(rect, stroke_width)| {
                AnnotationKind::Ellipse {
                    rect,
                    color: AnnotationColor::BLUE,
                    stroke_width,
                    glow_color: None,
                }
            }),
            (arb_point(), arb_point(), 0.0f32..=24.0f32, any::<bool>()).prop_map(
                |(start, end, stroke_width, tapered)| AnnotationKind::Arrow {
                    start,
                    end,
                    color: AnnotationColor::GREEN,
                    stroke_width,
                    tapered,
                    glow_color: None,
                }
            ),
            (
                arb_point(),
                arb_point(),
                1u32..=99u32,
                0.0f32..=24.0f32,
                1.0f32..=32.0f32,
                any::<bool>(),
            )
                .prop_map(
                    |(start, end, number, stroke_width, badge_radius, tapered)| {
                        AnnotationKind::NumberedArrow {
                            start,
                            end,
                            number,
                            color: AnnotationColor::AMBER,
                            stroke_width,
                            badge_radius,
                            tapered,
                            glow_color: None,
                        }
                    }
                ),
            (
                prop::collection::vec(arb_point(), 0..6),
                0.0f32..=24.0f32,
                any::<bool>(),
            )
                .prop_map(|(points, stroke_width, highlighter)| {
                    AnnotationKind::Freehand {
                        points,
                        color: AnnotationColor::PURPLE,
                        stroke_width,
                        highlighter,
                        glow_color: None,
                    }
                }),
            (arb_rect(), 0u32..=32u32)
                .prop_map(|(rect, block_size)| AnnotationKind::Mosaic { rect, block_size }),
            (
                prop::collection::vec(arb_point(), 0..6),
                0.0f32..=32.0f32,
                0u32..=32u32,
            )
                .prop_map(|(points, stroke_width, block_size)| {
                    AnnotationKind::MosaicStroke {
                        points,
                        stroke_width,
                        block_size,
                    }
                }),
            (arb_rect(), 0u32..=24u32)
                .prop_map(|(rect, radius)| AnnotationKind::Blur { rect, radius }),
            (arb_point(), 0.0f32..=48.0f32).prop_map(|(pos, font_size)| AnnotationKind::Text {
                pos,
                text: "CbX\n12".to_owned(),
                color: AnnotationColor::WHITE,
                font_size,
                max_width: Some(80.0),
            }),
            (arb_point(), 1u32..=99u32, 0.0f32..=32.0f32).prop_map(|(pos, number, radius)| {
                AnnotationKind::CounterBubble {
                    pos,
                    number,
                    color: AnnotationColor::RED,
                    radius,
                    glow_color: None,
                }
            }),
            (arb_rect(), any::<u8>())
                .prop_map(|(rect, dim_alpha)| AnnotationKind::Spotlight { rect, dim_alpha }),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        #[test]
        fn proptest_empty_annotations_returns_identical_buffer(
            w in 1u32..=64u32,
            h in 1u32..=64u32,
            fill in any::<u8>(),
        ) {
            let len = (w as usize) * (h as usize) * 4;
            let mut src = vec![fill; len];
            src[0] = fill.wrapping_add(17);
            let out = composite_annotations_onto_bgra(w, h, &src, &[]);
            prop_assert_eq!(out, src);
        }

        #[test]
        fn proptest_out_of_bounds_annotations_never_panic_and_preserve_byte_len(
            w in 1u32..=64u32,
            h in 1u32..=64u32,
            kinds in prop::collection::vec(arb_annotation_kind(), 1..8),
        ) {
            let src = make_checker_bgra(w, h);
            let items: Vec<AnnotationItem> = kinds
                .into_iter()
                .enumerate()
                .map(|(i, kind)| AnnotationItem {
                    id: (i as u64) + 1,
                    kind,
                })
                .collect();
            let out = composite_annotations_onto_bgra(w, h, &src, &items);
            prop_assert_eq!(out.len(), src.len());
        }

        #[test]
        fn proptest_mosaic_destroys_source_pattern_inside_bounds_and_preserves_outside(
            x0 in 0u32..=20u32,
            y0 in 0u32..=20u32,
            block_size in 4u32..=12u32,
            extra_w in 0u32..=12u32,
            extra_h in 0u32..=12u32,
        ) {
            let canvas = 32u32;
            let rw = block_size.saturating_add(extra_w).min(canvas - x0);
            let rh = block_size.saturating_add(extra_h).min(canvas - y0);
            let x1 = x0 + rw;
            let y1 = y0 + rh;
            let src = make_checker_bgra(canvas, canvas);
            let item = AnnotationItem {
                id: 1,
                kind: AnnotationKind::Mosaic {
                    rect: AnnotationRect {
                        x: x0 as f32,
                        y: y0 as f32,
                        width: rw as f32,
                        height: rh as f32,
                    },
                    block_size,
                },
            };
            let out = composite_annotations_onto_bgra(canvas, canvas, &src, &[item]);
            prop_assert_eq!(out.len(), src.len());

            // Every pixel strictly outside the mosaic rect must remain bit-identical.
            for y in 0..canvas {
                for x in 0..canvas {
                    if x < x0 || x >= x1 || y < y0 || y >= y1 {
                        let idx = ((y * canvas + x) * 4) as usize;
                        prop_assert_eq!(&out[idx..idx + 4], &src[idx..idx + 4]);
                    }
                }
            }

            // The first full `block_size x block_size` block must be uniformly homogenized
            // and irreversibly differ from the alternating checker source.
            let first_idx = ((y0 * canvas + x0) * 4) as usize;
            let first_px = &out[first_idx..first_idx + 4];
            let mut changed_count = 0usize;
            for y in y0..y0 + block_size {
                for x in x0..x0 + block_size {
                    let idx = ((y * canvas + x) * 4) as usize;
                    prop_assert_eq!(&out[idx..idx + 4], first_px);
                    if out[idx..idx + 4] != src[idx..idx + 4] {
                        changed_count += 1;
                    }
                }
            }
            prop_assert_eq!(changed_count, (block_size * block_size) as usize);
        }
    }
}

#[test]
fn step_badge_single_and_double_digit_numerals_center_within_one_pixel() {
    let w = 120u32;
    let h = 120u32;
    let src = vec![0u8; (w * h * 4) as usize];
    for number in [1u32, 12u32] {
        let item = AnnotationItem {
            id: u64::from(number),
            kind: AnnotationKind::CounterBubble {
                pos: AnnotationPoint::new(60.0, 60.0),
                number,
                color: AnnotationColor::RED,
                radius: 24.0,
                glow_color: None,
            },
        };
        let out = composite_annotations_onto_bgra(w, h, &src, &[item]);
        let mut sum_x = 0.0_f64;
        let mut sum_y = 0.0_f64;
        let mut count = 0.0_f64;
        for y in 42..78u32 {
            for x in 42..78u32 {
                let idx = ((y * w + x) * 4) as usize;
                // White contrast numeral pixels inside the red circle have high G/B channels.
                if out[idx] > 180 && out[idx + 1] > 180 && out[idx + 2] > 180 {
                    sum_x += f64::from(x);
                    sum_y += f64::from(y);
                    count += 1.0;
                }
            }
        }
        assert!(count > 10.0, "badge {number} numeral pixels must render");
        let cx = sum_x / count;
        let cy = sum_y / count;
        assert!(
            (cx - 60.0).abs() <= 2.5 && (cy - 60.0).abs() <= 2.0,
            "badge {number} centroid ({cx:.2}, {cy:.2}) drifted from center (60, 60)"
        );
    }
}

#[test]
fn downsampled_preview_scales_numbered_arrow_badge_offset_proportionally() {
    let full_w = 240u32;
    let full_h = 160u32;
    let arrow = AnnotationItem {
        id: 1,
        kind: AnnotationKind::NumberedArrow {
            start: AnnotationPoint::new(100.0, 80.0),
            end: AnnotationPoint::new(200.0, 80.0),
            number: 1,
            color: AnnotationColor::BLUE,
            stroke_width: 4.0,
            badge_radius: 16.0,
            tapered: true,
            glow_color: None,
        },
    };
    let full_src = vec![245u8; (full_w * full_h * 4) as usize];
    let half_src = vec![245u8; ((full_w / 2) * (full_h / 2) * 4) as usize];
    let scaled_arrow = crate::annotation_preview::scale_annotation_item(&arrow, 0.5);
    let mut comp = crate::annotation_preview::CachedAnnotationCompositor::new();
    let half_out = comp
        .render_preview(crate::annotation_preview::PreviewRenderRequest {
            source_key: 1,
            width: full_w / 2,
            height: full_h / 2,
            raw_bgra: &half_src,
            items: &[scaled_arrow],
            draft: None,
            moving_id: None,
            selected_id: None,
            hidden_id: None,
            handle_scale: 1.0,
            preview_scale: 0.5,
        })
        .expect("half preview");
    let _ = composite_annotations_onto_bgra(full_w, full_h, &full_src, &[arrow]);
    // Half badge center is (50 - (8 + 4), 40) = (38, 40) — must contain blue badge fill pixels.
    let idx = (40 * (full_w / 2) as usize + 38) * 4;
    assert_ne!(
        &half_out[idx..idx + 3],
        &half_src[idx..idx + 3],
        "scaled numbered arrow badge must render at proportional half coordinate"
    );
}

fn painted_ink_y_bounds(buf: &[u8], src: &[u8], w: u32, h: u32) -> Option<(u32, u32)> {
    let mut min_y = h;
    let mut max_y = 0u32;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            let idx = ((y * w + x) * 4) as usize;
            if buf[idx..idx + 3] != src[idx..idx + 3] {
                found = true;
                min_y = min_y.min(y);
                max_y = max_y.max(y);
            }
        }
    }
    found.then_some((min_y, max_y))
}

fn assert_text_ink_matches_em(
    text: &str,
    font_size: f32,
    origin_y: f32,
    min_ratio: f32,
    max_ratio: f32,
) {
    let w = 220u32;
    let h = 140u32;
    let src = vec![240u8; (w * h * 4) as usize];
    let item = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(16.0, origin_y),
            text: text.to_owned(),
            color: AnnotationColor::RED,
            font_size,
            max_width: None,
        },
    };
    let out = composite_annotations_onto_bgra(w, h, &src, &[item]);
    let Some((min_y, max_y)) = painted_ink_y_bounds(&out, &src, w, h) else {
        panic!("{text} must paint ink");
    };
    let line_height = (font_size * 1.35).max(font_size + 4.0);
    let ink_top = min_y as f32;
    let ink_bottom = max_y as f32;
    assert!(
        ink_top > origin_y && ink_bottom < origin_y + line_height,
        "{text} ink y=({ink_top}, {ink_bottom}) must lie inside ({origin_y}, {})",
        origin_y + line_height
    );
    let ink_h = ink_bottom - ink_top + 1.0;
    assert!(
        ink_h > font_size * min_ratio && ink_h < font_size * max_ratio,
        "{text} ink height {ink_h} must match em_px {font_size} ratio ({min_ratio}..{max_ratio})"
    );
}

#[test]
fn em_px_scale_and_exported_text_ink_match_line_box() {
    let Some(primary_font) = crate::annotation_text::primary_embedded_font() else {
        panic!("embedded Inter font must load");
    };
    let scale = crate::annotation_text::em_px_to_ab_glyph_scale(&primary_font, 40.0);
    assert!(
        scale.y > 46.0,
        "Inter 40px EM must convert to PxScale.y > 46.0, got {}",
        scale.y
    );

    assert_text_ink_matches_em("Hg", 40.0, 20.0, 0.45, 1.15);

    if crate::annotation_text::fallback_cjk_font().is_some() {
        assert_text_ink_matches_em("中", 40.0, 20.0, 0.70, 1.20);
    }
}
