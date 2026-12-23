use cbx_model::{AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint};
use cbx_platform_shared::annotation_raster::{
    composite_annotations_for_preview_excluding, composite_annotations_onto_bgra,
};

#[test]
fn cjk_and_mixed_text_annotations_render_visible_pixels_on_host() {
    let w = 320u32;
    let h = 100u32;
    let src = vec![240u8; (w * h * 4) as usize];
    let mark = AnnotationItem {
        id: 1,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(16.0, 16.0),
            text: "你好世界 Snipaste 标注 123".to_owned(),
            color: AnnotationColor::RED,
            font_size: 28.0,
            max_width: None,
        },
    };
    let out = composite_annotations_onto_bgra(w, h, &src, &[mark]);
    let changed = (0..(w * h) as usize)
        .filter(|&i| {
            let idx = i * 4;
            out[idx..idx + 3] != src[idx..idx + 3]
        })
        .count();
    assert!(
        changed > 200,
        "mixed CJK+ASCII text annotation must paint visible glyph pixels, changed={changed}"
    );
}

#[test]
fn preview_draws_dashed_selection_frame_for_selected_text_but_export_omits_it() {
    let w = 220u32;
    let h = 90u32;
    let src = vec![240u8; (w * h * 4) as usize];
    let mark = AnnotationItem {
        id: 7,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(24.0, 20.0),
            text: "测试选中框".to_owned(),
            color: AnnotationColor::RED,
            font_size: 24.0,
            max_width: None,
        },
    };
    let exported = composite_annotations_onto_bgra(w, h, &src, std::slice::from_ref(&mark));
    let preview_selected = composite_annotations_for_preview_excluding(
        w,
        h,
        &src,
        std::slice::from_ref(&mark),
        Some(7),
        None,
    );
    assert_ne!(
        exported, preview_selected,
        "live preview must draw a selection border around selected text annotations"
    );
    let preview_unselected =
        composite_annotations_for_preview_excluding(w, h, &src, &[mark], None, None);
    assert_eq!(
        exported, preview_unselected,
        "final export must omit selection chrome"
    );
}

#[test]
fn text_annotation_soft_wraps_when_max_width_is_specified() {
    let w = 220u32;
    let h = 140u32;
    let src = vec![240u8; (w * h * 4) as usize];
    let wrapped = AnnotationItem {
        id: 9,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(10.0, 10.0),
            text: "Hello world this line should wrap cleanly".to_owned(),
            color: AnnotationColor::BLACK,
            font_size: 20.0,
            max_width: Some(120.0),
        },
    };
    let unwrapped = AnnotationItem {
        id: 10,
        kind: AnnotationKind::Text {
            pos: AnnotationPoint::new(10.0, 10.0),
            text: "Hello world this line should wrap cleanly".to_owned(),
            color: AnnotationColor::BLACK,
            font_size: 20.0,
            max_width: None,
        },
    };
    let out_wrap = composite_annotations_onto_bgra(w, h, &src, &[wrapped]);
    let out_nowrap = composite_annotations_onto_bgra(w, h, &src, &[unwrapped]);

    // Soft-wrapped output must paint pixels on the second visual line (y in 38..62).
    let row_diff = |buf: &[u8]| {
        (38..62usize)
            .flat_map(|y| (10..150usize).map(move |x| (y * w as usize + x) * 4))
            .filter(|&idx| buf[idx..idx + 3] != src[idx..idx + 3])
            .count()
    };
    assert_eq!(row_diff(&out_nowrap), 0);
    assert!(row_diff(&out_wrap) > 40);
}
