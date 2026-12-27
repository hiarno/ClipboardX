use super::*;
use std::cell::RefCell;

use cbx_shell_fsm::ScreenshotState;

use cbx_model::{AnnotationKind, ClipboardPayload, ScreenWindowRect};
use gpui_kit::{
    AppContext, KeyDownEvent, Keystroke, Modifiers, MouseButton, TestAppContext, VisualTestContext,
    point, size,
};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};

use crate::shell::screenshot::actions::{
    ScreenshotFrameSource, crop_and_preprocess_for_ocr, encode_screenshot_payload,
};
use crate::shell::screenshot::tests::make_synthetic_frame;

#[gpui_kit::test]
fn headless_screenshot_pin_commit_preserves_text_annotation(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_pin_preserves_text");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = Arc::new(CapturedDisplayFrame {
        display_id: 1,
        bounds: (0, 0, 640, 400),
        logical_x: 0.0,
        logical_y: 0.0,
        logical_width: 640.0,
        logical_height: 400.0,
        scale_factor: 1.0,
        width_px: 640,
        height_px: 400,
        bgra_bytes: vec![0xFF; 640 * 400 * 4],
    });
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&outcomes);
    let win = cx.open_window(size(px(640.0), px(400.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            Vec::new(),
            Rc::new(move |out| sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        return;
    };
    vcx.run_until_parked();

    vcx.simulate_mouse_down(
        point(px(60.0), px(60.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(360.0), px(260.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(360.0), px(260.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.toggle_tool(AnnotationTool::Text, window, cx);
            ov.annotations
                .pointer_down(AnnotationPoint { x: 40.0, y: 40.0 });
            if let Some(id) = ov.annotations.selected_id {
                ov.begin_text_editing(id, "PinText", window, cx);
            }
            ov.trigger_commit(ScreenshotAction::Pin, window, cx);
            assert_eq!(
                ov.pending_preview,
                Some(SelectionRect::new(60, 60, 300, 200))
            );
            assert!(!ov.annotations.items.is_empty());
        });
    });
    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            assert!(ov.restore_failed_commit(cx));
            assert_eq!(
                ov.fsm.active_selection(),
                Some(SelectionRect::new(60, 60, 300, 200))
            );
            assert!(ov.pending_preview.is_none());
            assert!(!ov.emitted);
            assert!(!ov.annotations.items.is_empty());
            ov.trigger_commit(ScreenshotAction::Copy, window, cx);
        });
    });
    let Ok(keystroke) = Keystroke::parse("escape") else {
        panic!("Escape must parse");
    };
    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.handle_key_down(
                &KeyDownEvent {
                    keystroke,
                    is_held: false,
                    prefer_character_input: false,
                },
                window,
                cx,
            );
        });
    });

    let captured = outcomes.borrow();
    assert_eq!(
        captured.len(),
        3,
        "expected pin commit, retried copy, then cancellation"
    );
    assert!(matches!(
        captured.as_slice(),
        [ScreenshotOutcome::Commit {
            action: ScreenshotAction::Pin,
            annotations,
            ..
        }, ScreenshotOutcome::Commit { action: ScreenshotAction::Copy, annotations: retried, .. }, ScreenshotOutcome::Cancelled] if annotations == retried && annotations.iter().any(|it| matches!(
            &it.kind,
            AnnotationKind::Text { text, .. } if text == "PinText"
        ))
    ));
}

#[test]
fn screenshot_write_preserves_a_newer_clipboard_owner() -> Result<(), cbx_model::PlatformError> {
    let platform = crate::platform_bridge::resolve_headless_test_platform_bundle();
    let text = |plain: &str| ClipboardPayload::Text {
        plain: plain.to_owned(),
    };
    platform.write_clipboard(&text("original"))?;
    let before_screenshot = platform.clipboard.sequence_number();
    assert!(before_screenshot.is_some());
    platform.write_clipboard(&text("newer copy"))?;
    let screenshot = ClipboardPayload::Image {
        png_bytes: vec![1],
        width: 1,
        height: 1,
    };
    assert!(
        platform
            .write_clipboard_if_current(&screenshot, before_screenshot)
            .is_err()
    );
    assert_eq!(
        platform.clipboard.read_snapshot()?,
        Some(text("newer copy"))
    );
    platform.write_clipboard_if_current(&screenshot, platform.clipboard.sequence_number())?;
    assert_eq!(platform.clipboard.read_snapshot()?, Some(screenshot));
    Ok(())
}

#[gpui_kit::test]
fn headless_screenshot_overlay_start_snap_nudge_esc_release_and_enter_copy(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_stage3");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(320, 240);
    let snap_rect = SelectionRect::new(40, 30, 140, 120);
    let window_rects = vec![ScreenWindowRect {
        window_id: 42,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];

    // --- Pass 1: Start -> Hover Snap -> Click Select -> Arrow Nudge -> Esc releases GPU image ---
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt1 = Rc::clone(&runtime);
    let frame1 = Arc::clone(&frame);
    let rects1 = window_rects.clone();

    let win1 = cx.open_window(size(px(320.0), px(240.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt1,
            frame1,
            rects1,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx1 = gpui_kit::VisualTestContext::from_window(win1.into(), cx);
    let Ok(view1) = win1.root(&mut vcx1) else {
        panic!("headless screenshot overlay root view should exist");
    };

    assert!(
        vcx1.read_entity(&view1, |v, _| v.has_gpu_image()),
        "overlay should hold a CachedGpuImage after start"
    );

    // Hover over the target window -> FSM snaps to snap_rect.
    vcx1.simulate_mouse_move(point(px(100.0), px(80.0)), None, Modifiers::none());
    assert_eq!(
        vcx1.read_entity(&view1, |v, _| v.fsm_state()),
        ScreenshotState::HoverSnap {
            snapped_rect: Some(snap_rect),
        }
    );

    // Click to lock the snapped window as selection.
    vcx1.simulate_mouse_down(
        point(px(100.0), px(80.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx1.simulate_mouse_up(
        point(px(100.0), px(80.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    assert!(matches!(
        vcx1.read_entity(&view1, |v, _| v.fsm_state()),
        ScreenshotState::Selected { selection, .. } if selection == snap_rect
    ));

    // Nudge right by 1px with Right arrow key.
    vcx1.simulate_keystrokes("right");
    let expected_nudged = SelectionRect::new(
        snap_rect.x + 1,
        snap_rect.y,
        snap_rect.width,
        snap_rect.height,
    );
    assert!(matches!(
        vcx1.read_entity(&view1, |v, _| v.fsm_state()),
        ScreenshotState::Selected { selection, .. } if selection == expected_nudged
    ));

    // First Escape steps back from Selected -> HoverSnap; second Escape dismisses and releases GPU texture.
    vcx1.simulate_keystrokes("escape");
    assert!(matches!(
        vcx1.read_entity(&view1, |v, _| v.fsm_state()),
        ScreenshotState::HoverSnap { .. }
    ));
    assert_eq!(outcomes.borrow().len(), 0);
    vcx1.simulate_keystrokes("escape");
    assert_eq!(outcomes.borrow().len(), 1);
    assert!(matches!(
        outcomes.borrow().first(),
        Some(ScreenshotOutcome::Cancelled)
    ));
    let _ = vcx1.update_window(win1.into(), |_, window, cx| {
        view1.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
    assert!(
        !vcx1.read_entity(&view1, |v, _| v.has_gpu_image()),
        "Esc close must release_gpu_image and clear cached GPU texture"
    );

    // --- Pass 2: Start -> Snap -> Select -> Enter commits Copy -> off-thread PNG encode & clipboard ---
    let outcomes2: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes2_sink = Rc::clone(&outcomes2);
    let rt2 = Rc::clone(&runtime);
    let mut frame2 = (*frame).clone();
    let pixels = std::mem::take(&mut frame2.bgra_bytes);
    let image = CachedGpuImage::from_bgra_image(frame2.width_px, frame2.height_px, pixels)
        .expect("valid synthetic screenshot framebuffer");
    let retained_image = image.clone();
    let frame2 = Arc::new(frame2);
    let retained_frame = Arc::clone(&frame2);
    let rects2 = window_rects;

    let win2 = cx.open_window(size(px(320.0), px(240.0)), move |window, cx| {
        ScreenshotOverlayView::new_with_gpu_image(
            rt2,
            frame2,
            Some(image),
            rects2,
            None,
            Rc::new(move |out| outcomes2_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx2 = gpui_kit::VisualTestContext::from_window(win2.into(), cx);
    let Ok(view2) = win2.root(&mut vcx2) else {
        panic!("second headless screenshot overlay root view should exist");
    };

    vcx2.simulate_mouse_move(point(px(100.0), px(80.0)), None, Modifiers::none());
    vcx2.simulate_mouse_down(
        point(px(100.0), px(80.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(100.0), px(80.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_keystrokes("enter");

    let committed = outcomes2.borrow().first().cloned();
    let Some(ScreenshotOutcome::Commit {
        action: ScreenshotAction::Copy,
        selection,
        frame: committed_frame,
        annotations,
    }) = committed
    else {
        panic!("Enter should emit Commit(Copy) for the active selection");
    };
    assert_eq!(selection, snap_rect);
    assert!(Arc::ptr_eq(&committed_frame.frame, &retained_frame));
    assert!(
        committed_frame
            .image
            .as_ref()
            .is_some_and(|image| image.ptr_eq(&retained_image))
    );
    drop(retained_frame);
    drop(retained_image);

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });

    let payload = encode_screenshot_payload(&committed_frame, selection, &annotations)
        .unwrap_or_else(|err| panic!("encode screenshot: {err}"));
    runtime
        .write_clipboard_payload_checked(&payload)
        .unwrap_or_else(|err| panic!("write screenshot: {err}"));
    let copied_payload = runtime.platform.clipboard.read_snapshot().ok().flatten();

    let Some(ClipboardPayload::Image {
        png_bytes,
        width,
        height,
    }) = copied_payload
    else {
        panic!("off-thread screenshot Copy must write PNG image to clipboard");
    };
    assert_eq!(width, snap_rect.width);
    assert_eq!(height, snap_rect.height);
    let decoded = image::load_from_memory(&png_bytes)
        .expect("valid copied PNG")
        .into_rgba8();
    assert_eq!(decoded.get_pixel(0, 0).0, [0xCC, 30, 40, 0xFF]);
}

#[test]
fn render_backed_capture_preserves_retina_selection_origin_and_ocr_dimensions() {
    let mut frame = (*make_synthetic_frame(40, 30)).clone();
    frame.bounds = (-120, -80, -80, -50);
    frame.scale_factor = 2.0;
    let pixels = std::mem::take(&mut frame.bgra_bytes);
    let source = ScreenshotFrameSource {
        frame: Arc::new(frame),
        image: CachedGpuImage::from_bgra_image(40, 30, pixels),
    };
    let selection = SelectionRect::new(-113, -76, 20, 12);
    let clipboard = encode_screenshot_payload(&source, selection, &[]).expect("valid crop");
    let ClipboardPayload::Image {
        png_bytes,
        width,
        height,
    } = clipboard
    else {
        panic!("expected screenshot image");
    };
    assert_eq!((width, height), (20, 12));
    let image = image::load_from_memory(&png_bytes)
        .expect("valid PNG")
        .into_rgba8();
    assert_eq!(image.get_pixel(0, 0).0, [0xCC, 4, 7, 0xFF]);
    assert_eq!(image.get_pixel(19, 11).0, [0xCC, 15, 26, 0xFF]);
    let ocr = crop_and_preprocess_for_ocr(&source, selection, &[]).expect("valid OCR crop");
    assert_eq!((ocr.transform.orig_w, ocr.transform.orig_h), (20, 12));
}
