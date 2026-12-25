//! Headless regression tests for screenshot text annotation commit, copy export rasterization,
//! Snipaste-style active text box dragging, and committed text drag/double-click re-edit flows.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cbx_model::{
    AnnotationColor, AnnotationKind, AnnotationTool, CapturedDisplayFrame, ScreenWindowRect,
    ScreenshotAction, SelectionRect,
};
use gpui_kit::{AppContext, Modifiers, MouseButton, TestAppContext, point, px, size};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};
use crate::shell::screenshot::actions::crop_and_encode_selection;
use crate::shell::screenshot::{ScreenshotOutcome, ScreenshotOverlayView};

fn make_uniform_frame(width: u32, height: u32) -> Arc<CapturedDisplayFrame> {
    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    for px_chunk in pixels {
        *px_chunk = [240, 240, 240, 255];
    }
    Arc::new(CapturedDisplayFrame {
        display_id: 1,
        bounds: (0, 0, width as i32, height as i32),
        logical_x: 0.0,
        logical_y: 0.0,
        logical_width: width as f32,
        logical_height: height as f32,
        scale_factor: 1.0,
        width_px: width,
        height_px: height,
        bgra_bytes: bgra,
    })
}

fn click_selector(vcx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
    let bounds = vcx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("missing selector `{selector}`"));
    let center = point(
        bounds.origin.x + bounds.size.width * 0.5,
        bounds.origin.y + bounds.size.height * 0.5,
    );
    vcx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
}

#[gpui_kit::test]
fn headless_screenshot_copy_button_while_typing_text_preserves_and_rasterizes_text(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_copy_commit");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 21,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    // Lock selection and activate Text tool.
    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");

    // Click inside selection and type text, then directly click Copy WITHOUT pressing Enter first.
    vcx.simulate_mouse_down(
        point(px(200.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(200.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_keystrokes("S n i p");
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()));

    click_selector(&mut vcx, "ss-btn-copy");

    let recorded = outcomes.borrow();
    assert_eq!(
        recorded.len(),
        1,
        "clicking Copy must emit one Commit outcome"
    );
    let ScreenshotOutcome::Commit {
        action,
        selection,
        frame,
        annotations,
    } = &recorded[0]
    else {
        panic!("expected ScreenshotOutcome::Commit");
    };
    assert_eq!(*action, ScreenshotAction::Copy);
    assert_eq!(
        annotations.len(),
        1,
        "Commit outcome must preserve typed text annotation instead of clearing it"
    );
    match &annotations[0].kind {
        AnnotationKind::Text { text, .. } => assert_eq!(text, "Snip"),
        other => panic!("expected Text annotation, got {other:?}"),
    }

    let plain =
        crop_and_encode_selection(frame, *selection, &[]).expect("unannotated export must succeed");
    let annotated = crop_and_encode_selection(frame, *selection, annotations)
        .expect("annotated export must succeed");
    assert_ne!(
        plain.png_bytes, annotated.png_bytes,
        "exported PNG bytes must include rasterized text pixels"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_text_box_drag_handle_moves_without_losing_text_or_focus(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_drag_move");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 22,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");
    vcx.simulate_mouse_down(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_keystrokes("M o v e");
    vcx.run_until_parked();

    let initial_pos = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::Text { pos, .. } => Some(pos),
                _ => None,
            })
            .expect("active text item must exist")
    });

    let handle_bounds = vcx
        .debug_bounds("screenshot-text-drag-handle")
        .expect("Snipaste-style drag handle must render on active text box");
    let handle_center = point(
        handle_bounds.origin.x + handle_bounds.size.width * 0.5,
        handle_bounds.origin.y + handle_bounds.size.height * 0.5,
    );
    let dragged_to = point(handle_center.x + px(95.0), handle_center.y + px(55.0));

    vcx.simulate_mouse_down(handle_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(dragged_to, Some(MouseButton::Left), Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.current_canvas_cursor()),
        gpui_kit::CursorStyle::ClosedHand,
        "dragging the text box handle must display ClosedHand cursor"
    );
    vcx.simulate_mouse_up(dragged_to, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    assert!(
        vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()),
        "dragging the text input box must keep text editing active"
    );
    let focused_after_drag = vcx
        .update_window(win.into(), |_, window, cx| {
            view.read(cx).is_text_input_focused(window, cx)
        })
        .expect("window must be readable");
    assert!(
        focused_after_drag,
        "releasing the text box drag handle must restore textarea caret focus"
    );

    // Continue typing seamlessly after moving the box, then click Copy.
    vcx.simulate_keystrokes("d");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.text_input_value(cx)),
        "Moved"
    );

    let moved_pos = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::Text { pos, .. } => Some(pos),
                _ => None,
            })
            .expect("moved text item must exist")
    });
    assert!(
        (moved_pos.x - (initial_pos.x + 95.0)).abs() < 1.5
            && (moved_pos.y - (initial_pos.y + 55.0)).abs() < 1.5,
        "text position must follow drag delta: initial={initial_pos:?}, moved={moved_pos:?}"
    );

    click_selector(&mut vcx, "ss-btn-copy");
    let recorded = outcomes.borrow();
    assert_eq!(recorded.len(), 1);
    let ScreenshotOutcome::Commit { annotations, .. } = &recorded[0] else {
        panic!("expected Commit outcome");
    };
    match &annotations[0].kind {
        AnnotationKind::Text { pos, text, .. } => {
            assert_eq!(text, "Moved");
            assert!((pos.x - moved_pos.x).abs() < 0.5 && (pos.y - moved_pos.y).abs() < 0.5);
        }
        other => panic!("expected moved Text annotation, got {other:?}"),
    }

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_select_mode_double_click_reedits_committed_text_and_recolors(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_reedit");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 23,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    // Lock selection, create and commit a text annotation.
    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");
    let text_pt = point(px(220.0), px(170.0));
    vcx.simulate_mouse_down(text_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(text_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    vcx.simulate_keystrokes("H i");
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_none()));

    // Toggle Text tool off -> returns to Select tool.
    click_selector(&mut vcx, "ss-tool-text");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Select
    );

    // Single-click + drag committed text in Select mode -> translates its position cleanly.
    let hit_pt = point(px(230.0), px(178.0));
    let dragged_pt = point(px(270.0), px(198.0));
    vcx.simulate_mouse_down(hit_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(dragged_pt, Some(MouseButton::Left), Modifiers::none());
    vcx.simulate_mouse_up(dragged_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    // Double-click the moved committed text in Select mode -> re-opens text input box (never commits copy).
    let moved_hit_pt = point(px(270.0), px(198.0));
    vcx.simulate_event(gpui_kit::MouseDownEvent {
        button: MouseButton::Left,
        position: moved_hit_pt,
        modifiers: Modifiers::none(),
        click_count: 2,
        first_mouse: false,
    });
    vcx.simulate_mouse_up(moved_hit_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    assert!(
        outcomes.borrow().is_empty(),
        "double-clicking committed text must re-edit instead of closing the screenshot"
    );
    assert!(
        vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()),
        "double-clicking committed text in Select mode must reopen the virtual text box"
    );
    assert_eq!(vcx.read_entity(&view, |v, cx| v.text_input_value(cx)), "Hi");

    // Change color on the active text via the palette and copy.
    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.select_annotation_color(AnnotationColor::BLUE, window, cx);
        });
    });
    vcx.run_until_parked();
    click_selector(&mut vcx, "ss-btn-copy");

    let recorded = outcomes.borrow();
    assert_eq!(recorded.len(), 1);
    let ScreenshotOutcome::Commit { annotations, .. } = &recorded[0] else {
        panic!("expected Commit outcome");
    };
    match &annotations[0].kind {
        AnnotationKind::Text { text, color, .. } => {
            assert_eq!(text, "Hi");
            assert_eq!(*color, AnnotationColor::BLUE);
        }
        other => panic!("expected re-edited blue Text annotation, got {other:?}"),
    }

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_virtual_text_box_tracks_small_in_bounds_drag_increments(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_smooth_drag");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 24,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let view = win.root(cx).expect("root view");
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    vcx.run_until_parked();

    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_click(point(px(220.0), px(160.0)), Modifiers::none());
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");
    vcx.simulate_click(point(px(200.0), px(160.0)), Modifiers::none());
    vcx.run_until_parked();

    let initial_pos = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::Text { pos, .. } => Some(pos),
                _ => None,
            })
            .expect("initial text item must exist")
    });

    let handle_bounds = vcx
        .debug_bounds("screenshot-text-drag-handle")
        .expect("virtual text box drag handle must render");
    let start = handle_bounds.center();
    vcx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    // Small 6px/3px increments remain strictly inside the occluded text box bounds and must still
    // deliver every single pointer update smoothly without hitching.
    for step in 1..=5 {
        let dx = step as f32 * 6.0;
        let dy = step as f32 * 3.0;
        let next_pt = point(start.x + px(dx), start.y + px(dy));
        vcx.simulate_mouse_move(next_pt, Some(MouseButton::Left), Modifiers::none());
        vcx.run_until_parked();
        let cur_pos = vcx.read_entity(&view, |v, _| {
            v.annotation_items()
                .iter()
                .find_map(|it| match it.kind {
                    AnnotationKind::Text { pos, .. } => Some(pos),
                    _ => None,
                })
                .expect("text item during drag must exist")
        });
        assert!(
            (cur_pos.x - (initial_pos.x + dx)).abs() < 1.5
                && (cur_pos.y - (initial_pos.y + dy)).abs() < 1.5,
            "step {step}: occluded text box dropped small drag move (expected +({dx},{dy}), initial={initial_pos:?}, cur={cur_pos:?})"
        );
    }

    let end = point(start.x + px(30.0), start.y + px(15.0));
    vcx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_text_box_resize_handles_change_width_and_font_size(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_resize");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 23,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");
    vcx.simulate_mouse_down(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_keystrokes("R e s i z e");
    vcx.run_until_parked();

    let initial = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::Text {
                    font_size,
                    max_width,
                    ..
                } => Some((font_size, max_width)),
                _ => None,
            })
            .expect("active text item must exist")
    });

    let right = vcx
        .debug_bounds("screenshot-text-resize-right")
        .expect("right resize handle must render");
    let right_center = right.center();
    vcx.simulate_mouse_down(right_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(right_center.x + px(48.0), right_center.y),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(right_center.x + px(48.0), right_center.y),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let after_width = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::Text { max_width, .. } => max_width,
                _ => None,
            })
            .expect("text max_width after right-edge drag")
    });
    assert!(
        initial.1.is_none_or(|w| after_width > w + 8.0) || after_width > 40.0,
        "dragging screenshot-text-resize-right must widen max_width"
    );

    let se = vcx
        .debug_bounds("screenshot-text-resize-se")
        .expect("SE resize handle must render");
    let se_center = se.center();
    vcx.simulate_mouse_down(se_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_move(
        point(se_center.x + px(36.0), se_center.y + px(36.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(se_center.x + px(36.0), se_center.y + px(36.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    let committed = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match &it.kind {
                AnnotationKind::Text {
                    text,
                    font_size,
                    max_width,
                    ..
                } => Some((text.clone(), *font_size, *max_width)),
                _ => None,
            })
            .expect("committed text item must exist")
    });
    assert_eq!(committed.0, "Resize");
    assert!(
        committed.1 > initial.0 + 0.5,
        "dragging screenshot-text-resize-se must increase font_size"
    );
    assert!(committed.2.is_some_and(|w| w > 0.0));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_editing_font_matches_committed_gpu_text_and_export(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_font_parity");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 24,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| outcomes_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-text");
    vcx.simulate_mouse_down(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(180.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_keystrokes("H i");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let default_pt = vcx.read_entity(&view, |v, _| v.font_size_pt());
    assert!(
        (default_pt - 20.0).abs() < 0.01,
        "default screenshot text size must be 20pt, got {default_pt}"
    );
    let default_line_px = (default_pt * 1.35).max(default_pt + 4.0);
    let default_input_line = vcx.read_entity(&view, |v, cx| v.text_input.read(cx).line_height());
    let default_got = default_input_line.map(f32::from).unwrap_or(0.0);
    assert!(
        (default_got - default_line_px).abs() < 1.0,
        "editing textarea line height must match logical screenshot font metrics, not Size::Medium 14px (got {default_got}, expected {default_line_px})"
    );

    let box_bounds = vcx
        .debug_bounds("screenshot-text-input-box")
        .expect("missing active text input box");
    let box_center = point(
        box_bounds.origin.x + box_bounds.size.width * 0.5,
        box_bounds.origin.y + box_bounds.size.height * 0.5,
    );
    vcx.simulate_event(gpui_kit::ScrollEvent {
        position: box_center,
        delta: gpui_kit::ScrollDelta::Lines(point(0.0, 2.0)),
        modifiers: Modifiers::none(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: Default::default(),
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let larger_pt = vcx.read_entity(&view, |v, _| v.font_size_pt());
    assert!(
        larger_pt > default_pt + 0.5,
        "wheel-up must increase editing font size ({default_pt} -> {larger_pt})"
    );
    let larger_line_px = (larger_pt * 1.35).max(larger_pt + 4.0);
    let larger_input_line = vcx.read_entity(&view, |v, cx| v.text_input.read(cx).line_height());
    let larger_got = larger_input_line.map(f32::from).unwrap_or(0.0);
    assert!(
        (larger_got - larger_line_px).abs() < 1.0,
        "editing textarea line height must track the enlarged logical font size (got {larger_got}, expected {larger_line_px})"
    );
    assert!(
        larger_got > default_got + 0.5,
        "editing textarea must not stay locked at Size::Medium 14px"
    );

    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    vcx.update(|window, cx| {
        let _ = window.draw(cx);
    });
    vcx.run_until_parked();

    let committed_id = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find(|it| matches!(it.kind, AnnotationKind::Text { .. }))
            .map(|it| it.id)
            .expect("committed text item must exist")
    });
    let selector: &'static str =
        Box::leak(format!("screenshot-committed-text-{committed_id}").into_boxed_str());
    assert!(
        vcx.debug_bounds(selector).is_some(),
        "committed text must render GPU element `{selector}`"
    );

    click_selector(&mut vcx, "ss-btn-copy");
    let recorded = outcomes.borrow();
    assert_eq!(recorded.len(), 1, "copy must emit one Commit outcome");
    let ScreenshotOutcome::Commit {
        selection,
        frame,
        annotations,
        ..
    } = &recorded[0]
    else {
        panic!("expected ScreenshotOutcome::Commit");
    };
    let plain =
        crop_and_encode_selection(frame, *selection, &[]).expect("unannotated export must succeed");
    let annotated = crop_and_encode_selection(frame, *selection, annotations)
        .expect("annotated export must succeed");
    assert_ne!(
        plain.png_bytes, annotated.png_bytes,
        "exported PNG bytes must include rasterized text pixels"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}
