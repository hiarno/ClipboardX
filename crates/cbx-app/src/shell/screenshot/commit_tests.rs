use super::*;
use std::cell::RefCell;

use cbx_model::{AnnotationKind, ClipboardPayload};
use gpui_kit::{
    KeyDownEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext, point, size,
};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};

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
        2,
        "expected pin commit followed by cancellation"
    );
    assert!(matches!(
        captured.as_slice(),
        [ScreenshotOutcome::Commit {
            action: ScreenshotAction::Pin,
            annotations,
            ..
        }, ScreenshotOutcome::Cancelled] if annotations.iter().any(|it| matches!(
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
