//! Deterministic headless GPUI tests for the Stage 3 screenshot overlay:
//! start -> hover window snap -> click select -> arrow nudge -> Esc releases GPU texture ->
//! Enter copies cropped BGRA->PNG off-thread to clipboard & history.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cbx_model::{
    CapturedDisplayFrame, ClipboardPayload, ScreenWindowRect, ScreenshotAction, SelectionRect,
};
use cbx_shell_fsm::ScreenshotState;
use gpui_kit::{AppContext, Modifiers, MouseButton, TestAppContext, point, px, size};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};
use crate::shell::screenshot::actions::execute_copy_action;
use crate::shell::screenshot::{ScreenshotOutcome, ScreenshotOverlayView};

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
