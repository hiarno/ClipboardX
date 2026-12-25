//! Table-driven headless GPUI "interrupt & out-of-order" verification matrix.
//!
//! Runs completely inside GPUI's in-memory virtual platform (`VisualTestContext`) with zero real
//! OS windows, zero cursor movement, and zero focus takeover.

use std::rc::Rc;

use cbx_model::{
    AnnotationPoint, AnnotationTool, ClipItem, ClipItemId, ClipKind, ClipSummary, SmartSubtype,
};
use gpui_kit::{AppContext, Entity, TestAppContext, VisualTestContext, WindowHandle, px, size};

use super::PendingStickerClipQueue;
use crate::daemon::state::should_suppress_duplicate_start_screenshot;
use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};
use crate::history::preview::PreparedPreview;
use crate::image_registry::CachedGpuImage;
use crate::shell::pin_sticker::{PinStickerMode, PinStickerPayload, PinStickerView};
use crate::shell::screenshot::vector_canvas::{map_point_local, sanitize_vector_scale};

#[derive(Clone, Copy)]
struct StickerMatrixRow {
    label: &'static str,
    item_id: i64,
    mode: PinStickerMode,
    rot_turns: u8,
    flip_h: bool,
    scale: f32,
    opacity: f32,
}

const STICKER_MATRIX_ROWS: &[StickerMatrixRow] = &[
    StickerMatrixRow {
        label: "instant_frameless_1x",
        item_id: 0,
        mode: PinStickerMode::FramelessCapture,
        rot_turns: 0,
        flip_h: false,
        scale: 1.0,
        opacity: 1.0,
    },
    StickerMatrixRow {
        label: "instant_frameless_rot90_flip_5x_40pct",
        item_id: 0,
        mode: PinStickerMode::FramelessCapture,
        rot_turns: 1,
        flip_h: true,
        scale: 5.0,
        opacity: 0.4,
    },
    StickerMatrixRow {
        label: "persisted_card_1x",
        item_id: 42,
        mode: PinStickerMode::Card,
        rot_turns: 0,
        flip_h: false,
        scale: 1.0,
        opacity: 1.0,
    },
    StickerMatrixRow {
        label: "persisted_card_rot90_4x_60pct",
        item_id: 42,
        mode: PinStickerMode::Card,
        rot_turns: 1,
        flip_h: false,
        scale: 4.0,
        opacity: 0.6,
    },
];

fn make_image_item(id: i64) -> ClipItem {
    ClipItem {
        summary: ClipSummary {
            id: ClipItemId(id),
            content_hash: String::new(),
            kind: ClipKind::Image,
            subtype: SmartSubtype::Plain,
            detected_lang: None,
            preview_text: "400x200".to_owned(),
            alias: String::new(),
            ocr_text: String::new(),
            thumb_ref: None,
            source_app_name: Some("ClipboardX".to_owned()),
            is_favorite: false,
            pin_order: None,
            group_id: None,
            use_count: 0,
            byte_size: (400 * 200 * 4) as u64,
            meta_json: "{}".to_owned(),
            created_at_ms: 0,
            updated_at_ms: 0,
            sync_uuid: String::new(),
            derived_text: None,
            has_native_formats: false,
            tags: Vec::new(),
            match_snippet: None,
        },
        full_text: String::new(),
        formats: Vec::new(),
    }
}

fn open_matrix_sticker(
    cx: &mut TestAppContext,
    runtime: Rc<crate::runtime::AppRuntime>,
    sticker_id: u64,
    row: StickerMatrixRow,
) -> (
    WindowHandle<PinStickerView>,
    Entity<PinStickerView>,
    VisualTestContext,
) {
    cx.update(gpui_kit::init);
    let item = make_image_item(row.item_id);
    let prepared = PreparedPreview::from_item(&item);
    let img = CachedGpuImage::from_bgra_image(400, 200, vec![210u8; 400 * 200 * 4]);
    let payload = PinStickerPayload {
        sticker_id,
        item: Rc::new(item),
        prepared: Rc::new(prepared),
        image: img,
        source_dims: Some((400, 200)),
        edited_png: None,
        mode: row.mode,
        native_handle: None,
        base_w: 200.0,
        base_h: 100.0,
    };
    let win = cx.open_window(size(px(260.0), px(180.0)), move |window, cx| {
        PinStickerView::new(
            runtime,
            payload,
            Rc::new(|_, _| {}),
            Rc::new(|_| {}),
            window,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("pin sticker root view should exist");
    };
    vcx.run_until_parked();
    (win, view, vcx)
}

fn draw_sample_rect(v: &mut PinStickerView) {
    v.annotations.set_tool(AnnotationTool::Rect);
    v.annotations.pointer_down(AnnotationPoint::new(12.0, 12.0));
    v.annotations.pointer_move(AnnotationPoint::new(96.0, 68.0));
    v.annotations.pointer_up();
}

#[gpui_kit::test]
fn interrupt_matrix_sticker_preconditions_x_edit_guards(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("interrupt_matrix_sticker_guards");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    for (idx, &row) in STICKER_MATRIX_ROWS.iter().enumerate() {
        let (win, view, mut vcx) =
            open_matrix_sticker(cx, Rc::clone(&runtime), 100 + idx as u64, row);
        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                // Seed precondition state before entering annotation edit mode.
                for _ in 0..(row.rot_turns % 4) {
                    v.rotate_90_cw(window, cx);
                }
                if row.flip_h {
                    v.toggle_flip_h(window, cx);
                }
                v.scale = row.scale;
                v.opacity = row.opacity;
                v.pre_ghost_opacity = row.opacity;
                v.card_hovered = true;
                v.apply_window_size(window);

                v.enter_or_toggle_annotation_editor(window, cx);
                draw_sample_rect(v);
                assert!(
                    v.editing_annotations,
                    "[{}] should enter edit mode",
                    row.label
                );
                assert!(
                    !v.is_image_toolbar_visible(),
                    "[{}] hover toolbar must stay hidden while editing",
                    row.label
                );

                // Guard: reset_view, click-through, frameless toggle must be no-ops while editing.
                let pre_rot = v.rotation_quarter_turns;
                let pre_flip = v.flip_h;
                let pre_scale = v.scale;
                let pre_mode = v.payload.mode;
                v.reset_view(window, cx);
                v.set_click_through(true, cx);
                v.toggle_frameless_mode(window, cx);
                assert_eq!(v.rotation_quarter_turns, pre_rot, "[{}] rot", row.label);
                assert_eq!(v.flip_h, pre_flip, "[{}] flip_h", row.label);
                assert!((v.scale - pre_scale).abs() < 0.001, "[{}] scale", row.label);
                assert!(!v.click_through, "[{}] click_through", row.label);
                assert_eq!(v.payload.mode, pre_mode, "[{}] mode", row.label);

                // Guard: OCR toggle must not discard uncommitted annotations.
                v.toggle_sticker_ocr_overlay(window, cx);
                assert!(
                    v.editing_annotations,
                    "[{}] OCR must keep editing active when marks exist",
                    row.label
                );
                assert!(
                    !v.ocr_overlay.active,
                    "[{}] OCR must not activate over uncommitted marks",
                    row.label
                );

                // Zoom while editing must keep display_scale synchronized.
                v.adjust_scale(-1.0, window, cx);
                let expected_scale = if let Some((img_w, _)) = v.effective_source_dims() {
                    let (_, _, draw_w, _) = v.image_viewport_in_sticker();
                    (img_w as f32 / draw_w.max(1.0)).clamp(1.0, 4.0)
                } else {
                    1.0
                };
                assert!(
                    (v.annotations.display_scale - expected_scale).abs() < 0.01,
                    "[{}] display_scale mismatch: got {}, expected {}",
                    row.label,
                    v.annotations.display_scale,
                    expected_scale
                );

                // Discarding edit mode must bump commit generation, keep rotation, and preserve
                // clean unpersisted raw source bytes for `id == 0`.
                let pre_commit_gen = v.annotation_commit_gen;
                v.exit_annotation_editor_discarding(window, cx);
                assert!(!v.editing_annotations, "[{}] exited edit", row.label);
                assert!(
                    v.annotation_commit_gen > pre_commit_gen,
                    "[{}] commit_gen must advance on discard",
                    row.label
                );
                assert_eq!(
                    v.rotation_quarter_turns, pre_rot,
                    "[{}] discard keeps rotation",
                    row.label
                );
                if row.item_id == 0 {
                    assert!(
                        v.editing_raw_source_bgra.is_some(),
                        "[{}] id==0 must retain clean raw source after discard",
                        row.label
                    );
                }

                // When annotation list is empty, OCR toggle cleanly exits edit and opens OCR.
                v.enter_or_toggle_annotation_editor(window, cx);
                assert!(v.annotations.items.is_empty());
                v.toggle_sticker_ocr_overlay(window, cx);
                assert!(
                    !v.editing_annotations,
                    "[{}] OCR exits empty edit mode",
                    row.label
                );
                assert!(
                    v.ocr_overlay.active,
                    "[{}] OCR activates from empty edit mode",
                    row.label
                );
            });
        });
    }
}

#[gpui_kit::test]
fn interrupt_matrix_sticker_hide_restore_commit_and_menu_races(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("interrupt_matrix_sticker_races");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };
    let row = STICKER_MATRIX_ROWS[0];
    let (win, view, mut vcx) = open_matrix_sticker(cx, runtime, 200, row);
    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |v, cx| {
            // 1. Hide + restore while editing must never leave a blank texture.
            v.enter_or_toggle_annotation_editor(window, cx);
            draw_sample_rect(v);
            v.release_gpu_resources_for_hide(Some(window), cx);
            v.restore_gpu_resources(window, cx);
            assert!(
                v.payload.image.is_some(),
                "restore while editing must rebuild preview image"
            );

            // 2. While committing, new draw input is ignored and discard advances commit_gen.
            v.annotation_committing = true;
            let items_before = v.annotations.items.len();
            let gen_before = v.annotation_commit_gen;
            let ev = gpui_kit::MouseDownEvent {
                button: gpui_kit::MouseButton::Left,
                position: gpui_kit::point(px(40.0), px(40.0)),
                modifiers: gpui_kit::Modifiers::default(),
                click_count: 1,
                first_mouse: false,
            };
            v.handle_card_mouse_down(&ev, window, cx);
            assert_eq!(v.annotations.items.len(), items_before);
            v.exit_annotation_editor_discarding(window, cx);
            assert!(v.annotation_commit_gen > gen_before);
            assert!(!v.annotation_committing);

            // 3. Repeated close_context_menu monotonically increments context_menu_gen.
            let g0 = v.context_menu_gen;
            v.close_context_menu(cx);
            let g1 = v.context_menu_gen;
            v.close_context_menu(cx);
            let g2 = v.context_menu_gen;
            assert!(g1 > g0 && g2 > g1);

            // 4. Ghost-mode opacity persistence snapshot preserves pre_ghost_opacity.
            v.opacity = 0.85;
            v.set_click_through(true, cx);
            let persisted_opacity = if v.click_through {
                v.pre_ghost_opacity
            } else {
                v.opacity
            };
            assert!((persisted_opacity - 0.85).abs() < 0.001);
        });
    });
}

#[test]
fn interrupt_matrix_queue_daemon_and_vector_scale_tables() {
    // 1. All 5 PendingStickerClipQueue interleavings.
    let mut q = PendingStickerClipQueue::default();
    q.register_opening(1);
    assert!(q.record_ingested_for_opening(1, ClipItemId(11)));
    assert_eq!(q.take_on_registered(1), Some(ClipItemId(11)));
    assert_eq!(q.len(), 0);

    q.register_opening(2);
    assert_eq!(q.take_on_registered(2), None);
    assert!(!q.record_ingested_for_opening(2, ClipItemId(12)));
    assert_eq!(q.len(), 0);

    q.register_opening(3);
    q.cancel(3);
    assert!(!q.is_opening(3));
    assert!(!q.record_ingested_for_opening(3, ClipItemId(13)));
    assert_eq!(q.take_on_registered(3), None);

    q.register_opening(4);
    assert!(q.is_opening(4));
    q.cancel(4);
    assert!(!q.is_opening(4));

    q.register_opening(5);
    q.register_opening(6);
    q.clear();
    assert_eq!(q.len(), 0);

    // 2. Exhaustive 8-cell truth table for daemon cold-start StartScreenshot suppression.
    for started in [false, true] {
        for ready in [false, true] {
            for is_ss in [false, true] {
                let expected = started && !ready && is_ss;
                assert_eq!(
                    should_suppress_duplicate_start_screenshot(started, ready, is_ss),
                    expected,
                    "started={started}, ready={ready}, is_ss={is_ss}"
                );
            }
        }
    }

    // 3. Vector scale zoom table (including 4x/5x sticker zoom and degenerate inputs).
    let cases = [
        (0.20_f32, 0.20_f32),
        (0.25, 0.25),
        (0.5, 0.5),
        (1.0, 1.0),
        (2.0, 2.0),
        (4.0, 4.0),
        (0.0, 1.0),
        (-0.5, 1.0),
        (f32::NAN, 1.0),
        (f32::INFINITY, 1.0),
    ];
    for (input, expected) in cases {
        let got = sanitize_vector_scale(input);
        assert!(
            (got - expected).abs() < 0.0001,
            "sanitize_vector_scale({input}) = {got}, expected {expected}"
        );
    }
    let (mx, my) = map_point_local(10.0, 20.0, 0.25, 0.20, AnnotationPoint::new(5.0, 4.0));
    assert!((mx - 30.0).abs() < 0.001);
    assert!((my - 40.0).abs() < 0.001);
}
