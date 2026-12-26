//! Deterministic headless GPUI tests for the Stage 3 screenshot overlay:
//! start -> hover window snap -> click select -> arrow nudge -> Esc releases GPU texture ->
//! Enter copies cropped BGRA->PNG off-thread to clipboard & history.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cbx_model::{
    AnnotationKind, AnnotationTool, CapturedDisplayFrame, ClipboardPayload, ScreenWindowRect,
    ScreenshotAction, SelectionRect,
};
use cbx_shell_fsm::ScreenshotState;
use gpui_kit::{AppContext, Modifiers, MouseButton, TestAppContext, point, px, size};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};
use crate::shell::screenshot::actions::execute_copy_action;
use crate::shell::screenshot::toolbar::ORDERED_TOOLBAR_SELECTORS;
use crate::shell::screenshot::{ScreenshotOutcome, ScreenshotOverlayView};

#[test]
fn portal_canvas_fits_wide_capture_without_resampling_pixels() {
    let mut frame = (*make_synthetic_frame(384, 108)).clone();
    super::fit_capture_to_display(&mut frame, 128.0, 80.0);
    assert_eq!((frame.logical_width, frame.logical_height), (128.0, 36.0));
    assert_eq!(frame.scale_factor, 3.0);
    assert_eq!(frame.bounds, (0, 0, 384, 108));
    assert_eq!(frame.bgra_bytes.len(), 384 * 108 * 4);
}

fn make_synthetic_frame(width: u32, height: u32) -> Arc<CapturedDisplayFrame> {
    let mut bgra = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height as usize {
        for x in 0..width as usize {
            let idx = (y * width as usize + x) * 4;
            bgra[idx] = (x % 256) as u8;
            bgra[idx + 1] = (y % 256) as u8;
            bgra[idx + 2] = 0xCC;
            bgra[idx + 3] = 0xFF;
        }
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
    let frame2 = Arc::clone(&frame);
    let rects2 = window_rects;

    let win2 = cx.open_window(size(px(320.0), px(240.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt2,
            frame2,
            rects2,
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

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });

    execute_copy_action(&runtime, committed_frame, selection, annotations);

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut copied_payload = None;
    while Instant::now() < deadline {
        if let Ok(Some(payload)) = runtime.platform.clipboard.read_snapshot() {
            copied_payload = Some(payload);
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }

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
    assert!(
        png_bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "copied bytes must be a valid PNG stream"
    );
}

#[gpui_kit::test]
fn headless_screenshot_toolbar_single_row_order_and_subtool_switches(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_toolbar_order");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(960, 600);
    let snap_rect = SelectionRect::new(120, 80, 640, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 7,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    // Select snapped window so the floating toolbar appears.
    vcx.simulate_mouse_move(point(px(260.0), px(180.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_mouse_move(point(px(760.0), px(240.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.current_canvas_cursor()),
        gpui_kit::CursorStyle::ResizeLeftRight,
        "hovering the right resize handle must show the horizontal resize cursor"
    );
    vcx.simulate_mouse_move(point(px(260.0), px(180.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.current_canvas_cursor()),
        gpui_kit::CursorStyle::OpenHand,
        "hovering inside a finished selection must show the open-hand cursor"
    );

    // Verify all 15 toolbar elements render in one horizontal row in exact left-to-right order.
    let mut prev_right: Option<f32> = None;
    let mut baseline_center_y: Option<f32> = None;
    for selector in ORDERED_TOOLBAR_SELECTORS {
        let bounds = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing screenshot toolbar element `{selector}`"));
        let left = f32::from(bounds.origin.x);
        let right = left + f32::from(bounds.size.width);
        let center_y = f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.5;
        if let Some(prev) = prev_right {
            assert!(
                left >= prev - 0.5,
                "toolbar element `{selector}` must sit strictly to the right of previous item (left={left}, prev_right={prev})"
            );
        }
        if let Some(base_y) = baseline_center_y {
            assert!(
                (center_y - base_y).abs() <= 2.0,
                "toolbar element `{selector}` must align on the same single horizontal row (y={center_y}, base_y={base_y})"
            );
        } else {
            baseline_center_y = Some(center_y);
        }
        prev_right = Some(right);
    }

    let click_selector = |vcx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
        let b = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing selector `{selector}`"));
        let center = point(
            b.origin.x + b.size.width * 0.5,
            b.origin.y + b.size.height * 0.5,
        );
        vcx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    };

    // Shape tool toggles Rect <-> Ellipse via sub-bar.
    click_selector(&mut vcx, "ss-tool-shape");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Rect
    );
    click_selector(&mut vcx, "ss-sub-ellipse");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Ellipse
    );

    // Arrow tool defaults to tapered numbered steps, then switches Regular / Tapered.
    click_selector(&mut vcx, "ss-tool-arrow");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::NumberedArrow
    );
    vcx.simulate_mouse_down(
        point(px(160.0), px(110.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(250.0), px(150.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(250.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    vcx.simulate_mouse_down(
        point(px(170.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(270.0), px(210.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(270.0), px(210.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let numbered: Vec<(u32, bool)> = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .filter_map(|it| match it.kind {
                AnnotationKind::NumberedArrow {
                    number, tapered, ..
                } => Some((number, tapered)),
                _ => None,
            })
            .collect()
    });
    assert_eq!(
        numbered,
        vec![(1, true), (2, true)],
        "default arrow mode must commit tapered numbered arrows 1 then 2"
    );

    click_selector(&mut vcx, "ss-sub-arrow-tapered");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Arrow
    );
    vcx.simulate_mouse_down(
        point(px(200.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(320.0), px(220.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(320.0), px(220.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(
        vcx.read_entity(&view, |v, _| {
            v.annotation_items()
                .iter()
                .any(|it| matches!(it.kind, AnnotationKind::Arrow { tapered: true, .. }))
        }),
        "dragging in tapered arrow mode must commit a tapered Arrow annotation"
    );

    // Mosaic tool defaults to pencil/brush mode and switches Brush <-> Box <-> Gaussian Blur.
    click_selector(&mut vcx, "ss-tool-mosaic");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::MosaicBrush
    );
    vcx.simulate_mouse_down(
        point(px(180.0), px(120.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(230.0), px(140.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(230.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(
        vcx.read_entity(&view, |v, _| {
            v.annotation_items()
                .iter()
                .any(|it| matches!(it.kind, AnnotationKind::MosaicStroke { .. }))
        }),
        "dragging in MosaicBrush mode must commit a MosaicStroke annotation"
    );
    click_selector(&mut vcx, "ss-sub-mosaic-pixel");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Mosaic
    );
    click_selector(&mut vcx, "ss-sub-mosaic-blur");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Blur
    );

    // Eraser paints a partial-erase EraserStroke over existing annotations rather than deleting whole items.
    let count_before_erase = vcx.read_entity(&view, |v, _| v.annotation_items().len());
    click_selector(&mut vcx, "ss-tool-eraser");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Eraser
    );
    vcx.simulate_mouse_down(
        point(px(250.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(280.0), px(165.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(280.0), px(165.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items().len()),
        count_before_erase + 1
    );
    assert!(vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .last()
            .is_some_and(|it| matches!(it.kind, AnnotationKind::EraserStroke { .. }))
    }));

    click_selector(&mut vcx, "ss-btn-undo");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items().len()),
        count_before_erase
    );
    click_selector(&mut vcx, "ss-btn-redo");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items().len()),
        count_before_erase + 1
    );

    // Extract Text (OCR) button opens the inline side panel instead of closing the overlay.
    click_selector(&mut vcx, "ss-btn-ocr");
    assert!(
        vcx.read_entity(&view, |v, _| v.is_ocr_panel_open()),
        "clicking ss-btn-ocr must open the inline OCR result panel"
    );
    assert!(
        vcx.debug_bounds("screenshot-ocr-panel").is_some(),
        "inline OCR panel must be rendered beside the selection"
    );
    assert!(
        vcx.debug_bounds("ss-ocr-copy-btn").is_some(),
        "inline OCR panel must expose a dedicated copy button in the bottom-right corner"
    );
    let _ = vcx.read_entity(&view, |v, cx| v.ocr_panel_text(cx));
    assert!(
        outcomes.borrow().is_empty(),
        "inline OCR must not immediately exit the screenshot session"
    );

    // Escape closes the inline OCR panel first without cancelling the screenshot.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!vcx.read_entity(&view, |v, _| v.is_ocr_panel_open()));
    assert!(outcomes.borrow().is_empty());

    // Right-clicking INSIDE the highlight selection must NOT cancel the screenshot.
    vcx.simulate_mouse_down(
        point(px(260.0), px(180.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(180.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(
        outcomes.borrow().is_empty(),
        "right-clicking inside the selection must not cancel the screenshot"
    );

    // Right-clicking OUTSIDE the highlight selection cancels the screenshot immediately.
    vcx.simulate_mouse_down(
        point(px(20.0), px(20.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(20.0), px(20.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(matches!(
        outcomes.borrow().first(),
        Some(ScreenshotOutcome::Cancelled)
    ));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_text_tool_uses_empty_virtual_input_box_and_commits_cleanly(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_virtual_box");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(800, 500);
    let snap_rect = SelectionRect::new(100, 60, 560, 300);
    let window_rects = vec![ScreenWindowRect {
        window_id: 9,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    // Lock snapped selection.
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

    // Activate Text tool via toolbar button.
    let text_btn = vcx
        .debug_bounds("ss-tool-text")
        .expect("missing ss-tool-text button");
    let text_btn_center = point(
        text_btn.origin.x + text_btn.size.width * 0.5,
        text_btn.origin.y + text_btn.size.height * 0.5,
    );
    vcx.simulate_mouse_down(text_btn_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(text_btn_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Text
    );

    // Click inside selection -> virtual text box opens with EMPTY initial value (never "Text").
    vcx.simulate_mouse_down(
        point(px(240.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(240.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()));
    assert!(
        vcx.debug_bounds("screenshot-text-input-box").is_some(),
        "clicking canvas with Text tool must render the virtual text input box"
    );
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.text_input_value(cx)),
        "",
        "virtual text input box must start empty instead of pre-filling 'Text'"
    );

    // Pressing Escape while empty dismisses the virtual box and removes the empty annotation.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_none()));
    assert!(vcx.debug_bounds("screenshot-text-input-box").is_none());
    assert!(
        vcx.read_entity(&view, |v, _| v.annotation_items().is_empty()),
        "abandoning an empty text box must not leave a blank annotation behind"
    );

    // Click again -> caret is ALREADY focused inside the virtual text box so real keystrokes land directly.
    vcx.simulate_mouse_down(
        point(px(260.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let focused_immediately = vcx
        .update_window(win.into(), |_, window, cx| {
            view.read(cx).is_text_input_focused(window, cx)
        })
        .expect("window must be readable");
    assert!(
        focused_immediately,
        "clicking with the Text tool must immediately focus the text box caret"
    );
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.current_canvas_cursor()),
        gpui_kit::CursorStyle::IBeam,
        "text editing must show the I-beam cursor"
    );
    vcx.simulate_keystrokes("H e l l o");
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.text_input_value(cx)),
        "Hello",
        "typing immediately after clicking with the Text tool must appear in the text box"
    );
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();

    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_none()));
    let saved_text = vcx.read_entity(&view, |v, _| {
        v.annotation_items().iter().find_map(|it| match &it.kind {
            AnnotationKind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
    });
    assert_eq!(saved_text.as_deref(), Some("Hello"));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_wheel_scales_last_stroke_and_glow_controls_work(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_wheel_scale_glow");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(800, 500);
    let snap_rect = SelectionRect::new(80, 50, 620, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 11,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    // Lock selection.
    vcx.simulate_mouse_move(point(px(200.0), px(150.0)), None, Modifiers::none());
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

    let click_selector = |vcx: &mut gpui_kit::VisualTestContext, selector: &'static str| {
        let b = vcx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("missing selector `{selector}`"));
        let center = point(
            b.origin.x + b.size.width * 0.5,
            b.origin.y + b.size.height * 0.5,
        );
        vcx.simulate_mouse_down(center, MouseButton::Left, Modifiers::none());
        vcx.simulate_mouse_up(center, MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
    };

    // Select highlighter tool, pick glow color #1 (apricot), draw a stroke.
    click_selector(&mut vcx, "ss-tool-highlighter");
    click_selector(&mut vcx, "ss-glow-color-1");
    vcx.simulate_mouse_down(
        point(px(160.0), px(120.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(260.0), px(180.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let freehand_span = |items: &[cbx_model::AnnotationItem]| -> f32 {
        let Some(item) = items.last() else {
            return 0.0;
        };
        let AnnotationKind::Freehand { points, .. } = &item.kind else {
            return 0.0;
        };
        let (mut min_x, mut max_x) = (f32::INFINITY, f32::NEG_INFINITY);
        for p in points {
            min_x = min_x.min(p.x);
            max_x = max_x.max(p.x);
        }
        if min_x.is_finite() {
            max_x - min_x
        } else {
            0.0
        }
    };

    let (initial_sw, has_apricot_glow) = vcx.read_entity(&view, |v, _| {
        let items = v.annotation_items();
        let item = items.last().expect("highlighter stroke must be committed");
        let (sw, glow_ok) = match item.kind {
            AnnotationKind::Freehand {
                stroke_width,
                glow_color,
                ..
            } => (
                stroke_width,
                glow_color == Some(cbx_model::AnnotationColor::GLOW_APRICOT),
            ),
            _ => (0.0, false),
        };
        (sw, glow_ok)
    });
    let initial_span = vcx.read_entity(&view, |v, _| freehand_span(v.annotation_items()));
    assert!(
        has_apricot_glow,
        "highlighter stroke must carry the selected soft glow color"
    );
    assert!(initial_span > 50.0);

    // Scroll wheel up right after finishing the stroke -> increases stroke_width without stretching path.
    vcx.simulate_event(gpui_kit::ScrollEvent {
        position: point(px(220.0), px(150.0)),
        delta: gpui_kit::ScrollDelta::Lines(point(0.0, 2.0)),
        modifiers: Modifiers::none(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: Default::default(),
    });
    vcx.run_until_parked();

    let (scaled_sw, scaled_span) = vcx.read_entity(&view, |v, _| {
        let items = v.annotation_items();
        let sw = items.last().and_then(|it| it.stroke_width()).unwrap_or(0.0) * 3.0;
        (sw, freehand_span(items))
    });
    assert!(
        scaled_sw > initial_sw + 1.0,
        "scrolling mouse wheel right after drawing must increase highlighter stroke width ({initial_sw} -> {scaled_sw})"
    );
    assert!(
        (scaled_span - initial_span).abs() < 0.01,
        "scrolling mouse wheel must keep stroke path coordinates stable ({initial_span} -> {scaled_span})"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_ocr_copy_exits_overlay_after_clipboard_write(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_ocr_copy_exit");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(960, 600);
    let snap_rect = SelectionRect::new(120, 80, 640, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 7,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    vcx.simulate_mouse_move(point(px(260.0), px(180.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let ocr_btn = vcx
        .debug_bounds("ss-btn-ocr")
        .expect("missing ss-btn-ocr button");
    let ocr_center = point(
        ocr_btn.origin.x + ocr_btn.size.width * 0.5,
        ocr_btn.origin.y + ocr_btn.size.height * 0.5,
    );
    vcx.simulate_mouse_down(ocr_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(ocr_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.is_ocr_panel_open()));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.seed_ocr_ready_text("ClipboardX OCR", window, cx);
        });
    });
    vcx.run_until_parked();

    let copy_btn = vcx
        .debug_bounds("ss-ocr-copy-btn")
        .expect("missing ss-ocr-copy-btn");
    let copy_center = point(
        copy_btn.origin.x + copy_btn.size.width * 0.5,
        copy_btn.origin.y + copy_btn.size.height * 0.5,
    );
    vcx.simulate_mouse_down(copy_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(copy_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        outcomes
            .borrow()
            .iter()
            .any(|out| matches!(out, ScreenshotOutcome::Cancelled)),
        "copying OCR text must exit the screenshot overlay"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_selection_shows_loupe_and_moves_with_drag(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_loupe_move");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(960, 600);
    let snap_rect = SelectionRect::new(120, 80, 640, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 7,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    vcx.simulate_mouse_move(point(px(260.0), px(180.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_some(),
        "loupe must appear while choosing a screenshot region"
    );

    vcx.simulate_mouse_down(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(260.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    vcx.simulate_mouse_move(point(px(300.0), px(200.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.current_canvas_cursor()),
        gpui_kit::CursorStyle::OpenHand,
        "hovering inside a finished selection must show the move cursor"
    );
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_some(),
        "moving the mouse inside the screenshot frame must keep the color loupe visible"
    );

    let before = vcx
        .read_entity(&view, |v, _| v.active_selection_rect())
        .expect("selection must exist after confirming the snapped window");
    vcx.simulate_mouse_down(
        point(px(300.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(348.0), px(236.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(348.0), px(236.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let after = vcx
        .read_entity(&view, |v, _| v.active_selection_rect())
        .expect("selection must remain after dragging");
    assert_eq!(after.x, before.x + 48);
    assert_eq!(after.y, before.y + 36);
    assert_eq!(after.width, before.width);
    assert_eq!(after.height, before.height);

    vcx.simulate_mouse_move(point(px(40.0), px(40.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_none(),
        "loupe must hide when the cursor leaves the finished screenshot frame"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_text_shift_enter_newline_and_wheel_font_zoom(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_text_multiline_zoom");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(640, 480);
    let snap_rect = SelectionRect::new(40, 30, 460, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 77,
        owner_app: Some("TextApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let win = cx.open_window(size(px(640.0), px(480.0)), move |window, cx| {
        ScreenshotOverlayView::new(runtime, frame, window_rects, Rc::new(|_| {}), window, cx)
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("headless screenshot overlay root view should exist");
    };

    vcx.simulate_mouse_move(point(px(220.0), px(150.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(220.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(220.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let text_btn = vcx
        .debug_bounds("ss-tool-text")
        .expect("missing ss-tool-text button");
    let text_btn_center = point(
        text_btn.origin.x + text_btn.size.width * 0.5,
        text_btn.origin.y + text_btn.size.height * 0.5,
    );
    vcx.simulate_mouse_down(text_btn_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(text_btn_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    let click_pt = point(px(160.0), px(120.0));
    vcx.simulate_mouse_down(click_pt, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(click_pt, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();

    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()));

    let read_font_size = |vcx: &gpui_kit::VisualTestContext| -> f32 {
        vcx.read_entity(&view, |v, _| {
            v.annotation_items()
                .iter()
                .find_map(|it| match it.kind {
                    AnnotationKind::Text { font_size, .. } => Some(font_size),
                    _ => None,
                })
                .unwrap_or(0.0)
        })
    };
    let initial_fs = read_font_size(&vcx);
    assert!(initial_fs > 0.0);

    // Type line 1, press Shift+Enter to insert a newline, then type line 2.
    vcx.simulate_keystrokes("A B");
    vcx.simulate_keystrokes("shift-enter");
    vcx.simulate_keystrokes("C D");
    vcx.run_until_parked();

    assert!(
        vcx.read_entity(&view, |v, _| v.editing_text_id().is_some()),
        "Shift+Enter must keep editing active instead of committing"
    );
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.text_input_value(cx)),
        "AB\nCD",
        "Shift+Enter must insert a newline inside the screenshot text editor"
    );

    // Scroll wheel up over the active text input box -> increases font size while staying focused.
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
    let larger_fs = read_font_size(&vcx);
    assert!(
        larger_fs > initial_fs,
        "scrolling wheel up while typing must increase font size ({initial_fs} -> {larger_fs})"
    );

    // Scroll wheel down -> shrinks font size.
    vcx.simulate_event(gpui_kit::ScrollEvent {
        position: box_center,
        delta: gpui_kit::ScrollDelta::Lines(point(0.0, -2.0)),
        modifiers: Modifiers::none(),
        touch_phase: gpui_kit::TouchPhase::Moved,
        source: Default::default(),
    });
    vcx.run_until_parked();
    let shrunk_fs = read_font_size(&vcx);
    assert!(
        shrunk_fs < larger_fs,
        "scrolling wheel down while typing must decrease font size ({larger_fs} -> {shrunk_fs})"
    );

    // Plain Enter commits the multi-line text annotation.
    vcx.simulate_keystrokes("enter");
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.editing_text_id().is_none()));
    let committed = vcx.read_entity(&view, |v, _| {
        v.annotation_items().iter().find_map(|it| match &it.kind {
            AnnotationKind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
    });
    assert_eq!(committed.as_deref(), Some("AB\nCD"));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_ocr_overlay_selects_blocks_and_toggles_layout_mode(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_ocr_overlay_select");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(960, 600);
    let snap_rect = SelectionRect::new(80, 80, 500, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 9,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let outcomes_sink = Rc::clone(&outcomes);
    let rt = Rc::clone(&runtime);
    let frame_arc = Arc::clone(&frame);

    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt,
            frame_arc,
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

    vcx.simulate_mouse_move(point(px(200.0), px(180.0)), None, Modifiers::none());
    vcx.simulate_mouse_down(
        point(px(200.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(200.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let blocks = vec![
        cbx_model::OcrTextBlock {
            text: "这是一段被自动折行的长中文句子".to_owned(),
            bounds: cbx_model::OcrNormalizedRect::clamped(0.05, 0.10, 0.88, 0.08),
            confidence: 0.99,
        },
        cbx_model::OcrTextBlock {
            text: "第二行延续。".to_owned(),
            bounds: cbx_model::OcrNormalizedRect::clamped(0.05, 0.20, 0.45, 0.08),
            confidence: 0.98,
        },
    ];

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.seed_ocr_ready_blocks(blocks, window, cx);
        });
    });
    vcx.run_until_parked();

    assert!(vcx.debug_bounds("screenshot-ocr-image-overlay").is_some());
    assert!(vcx.debug_bounds("ss-ocr-block-0").is_some());
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.ocr_panel_text(cx)),
        "这是一段被自动折行的长中文句子第二行延续。"
    );

    // Toggle layout mode to PreserveLines and verify immediate reformatting.
    let layout_btn = vcx
        .debug_bounds("ss-ocr-layout-toggle")
        .expect("missing ss-ocr-layout-toggle");
    let layout_center = point(
        layout_btn.origin.x + layout_btn.size.width * 0.5,
        layout_btn.origin.y + layout_btn.size.height * 0.5,
    );
    vcx.simulate_mouse_down(layout_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(layout_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, cx| v.ocr_panel_text(cx)),
        "这是一段被自动折行的长中文句子\n第二行延续。"
    );

    // Click block 0 directly on the image overlay to select it.
    let blk0 = vcx
        .debug_bounds("ss-ocr-block-0")
        .expect("missing ss-ocr-block-0");
    let blk0_center = point(
        blk0.origin.x + blk0.size.width * 0.5,
        blk0.origin.y + blk0.size.height * 0.5,
    );
    vcx.simulate_mouse_down(blk0_center, MouseButton::Left, Modifiers::none());
    vcx.simulate_mouse_up(blk0_center, MouseButton::Left, Modifiers::none());
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.ocr_image_selected_count()),
        1
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_escape_after_pencil_clears_preview_and_right_click_in_loupe_cancels(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_esc_and_right_click");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_synthetic_frame(960, 600);
    let snap_rect = SelectionRect::new(80, 80, 500, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 11,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];

    // 1. In HoverSnap (color-picker mode before selecting a region), right-clicking even inside a
    //    hovered snapped window must immediately cancel screenshot mode.
    let cancel_outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let cancel_sink = Rc::clone(&cancel_outcomes);
    let rt1 = Rc::clone(&runtime);
    let frame1 = Arc::clone(&frame);
    let rects1 = window_rects.clone();
    let win1 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            rt1,
            frame1,
            rects1,
            Rc::new(move |out| cancel_sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx1 = gpui_kit::VisualTestContext::from_window(win1.into(), cx);
    let Ok(view1) = win1.root(&mut vcx1) else {
        panic!("screenshot overlay root view should exist");
    };
    vcx1.simulate_mouse_move(point(px(200.0), px(180.0)), None, Modifiers::none());
    vcx1.simulate_mouse_down(
        point(px(200.0), px(180.0)),
        MouseButton::Right,
        Modifiers::none(),
    );
    vcx1.run_until_parked();
    assert!(matches!(
        cancel_outcomes.borrow().as_slice(),
        [ScreenshotOutcome::Cancelled]
    ));
    let _ = vcx1.update_window(win1.into(), |_, window, cx| {
        view1.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });

    // 2. Drawing with the pencil tool then pressing Escape must clear `annotated_preview` and
    //    all annotations so hovering a larger window in HoverSnap never stretches the old crop.
    let outcomes2: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let sink2 = Rc::clone(&outcomes2);
    let win2 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| sink2.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx2 = gpui_kit::VisualTestContext::from_window(win2.into(), cx);
    let Ok(view2) = win2.root(&mut vcx2) else {
        panic!("screenshot overlay root view should exist");
    };

    vcx2.simulate_mouse_down(
        point(px(120.0), px(120.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_move(
        point(px(320.0), px(260.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(320.0), px(260.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.run_until_parked();

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| {
            ov.toggle_tool(cbx_model::AnnotationTool::Pen, window, cx);
        });
    });
    vcx2.simulate_mouse_down(
        point(px(150.0), px(150.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_move(
        point(px(240.0), px(200.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(240.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.run_until_parked();
    assert_eq!(
        vcx2.read_entity(&view2, |v, _| v.annotation_items().len()),
        1
    );
    assert!(vcx2.read_entity(&view2, |v, _| v.has_annotated_preview()));

    vcx2.simulate_keystrokes("escape");
    vcx2.run_until_parked();
    assert!(matches!(
        vcx2.read_entity(&view2, |v, _| v.fsm_state()),
        ScreenshotState::HoverSnap { .. }
    ));
    assert!(vcx2.read_entity(&view2, |v, _| v.annotation_items().is_empty()));
    assert!(!vcx2.read_entity(&view2, |v, _| v.has_annotated_preview()));

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}
