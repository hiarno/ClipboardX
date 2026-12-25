//! Headless GPUI regression tests for live selected-arrow recoloring/glow toggling and
//! cross-session persistence of screenshot stroke width and logical text font size.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use cbx_model::{
    AnnotationColor, AnnotationKind, AnnotationTool, CapturedDisplayFrame, ScreenWindowRect,
    SelectionRect,
};
use gpui_kit::{AppContext, Modifiers, MouseButton, TestAppContext, point, px, size};

use crate::headless_ui_tests::{
    IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
};
use crate::shell::screenshot::{ScreenshotOutcome, ScreenshotOverlayView};

fn make_uniform_frame(width: u32, height: u32, scale_factor: f32) -> Arc<CapturedDisplayFrame> {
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
        logical_width: width as f32 / scale_factor,
        logical_height: height as f32 / scale_factor,
        scale_factor,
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
fn headless_screenshot_selected_arrow_recolors_and_updates_glow_live(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_arrow_live_recolor");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 500, 1.0);
    let snap_rect = SelectionRect::new(80, 60, 600, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 31,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&outcomes);

    let win = cx.open_window(size(px(800.0), px(500.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };

    // Lock selection and draw a tapered numbered arrow.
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

    click_selector(&mut vcx, "ss-tool-arrow");
    vcx.simulate_mouse_down(
        point(px(180.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(340.0), px(180.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(340.0), px(180.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let arrow_id = vcx
        .read_entity(&view, |v, _| v.selected_annotation_id())
        .expect("newly drawn arrow must remain selected");

    // Click Blue swatch -> arrow color and same-hue glow update live while staying selected.
    click_selector(&mut vcx, "ss-color-3");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.selected_annotation_id()),
        Some(arrow_id)
    );
    let (color, glow) = vcx.read_entity(&view, |v, _| {
        v.annotation_items()
            .iter()
            .find_map(|it| match it.kind {
                AnnotationKind::NumberedArrow {
                    color, glow_color, ..
                } if it.id == arrow_id => Some((color, glow_color)),
                _ => None,
            })
            .expect("committed numbered arrow must exist")
    });
    assert_eq!(color, AnnotationColor::BLUE);
    assert_eq!(glow, Some(AnnotationColor::GLOW_SKY));

    // Click Apricot glow swatch -> selected arrow glow updates live.
    click_selector(&mut vcx, "ss-glow-color-1");
    let glow_after_swatch = vcx.read_entity(&view, |v, _| {
        v.annotation_items().iter().find_map(|it| match it.kind {
            AnnotationKind::NumberedArrow { glow_color, .. } if it.id == arrow_id => {
                Some(glow_color)
            }
            _ => None,
        })
    });
    assert_eq!(glow_after_swatch, Some(Some(AnnotationColor::GLOW_APRICOT)));

    // Toggle glow off -> selected arrow glow clears live.
    click_selector(&mut vcx, "ss-glow-toggle");
    let glow_after_toggle = vcx.read_entity(&view, |v, _| {
        v.annotation_items().iter().find_map(|it| match it.kind {
            AnnotationKind::NumberedArrow { glow_color, .. } if it.id == arrow_id => {
                Some(glow_color)
            }
            _ => None,
        })
    });
    assert_eq!(glow_after_toggle, Some(None));

    // Toggle Arrow tool off into Select mode while arrow remains selected -> color swatches stay
    // visible and recoloring updates the selected arrow to Red.
    click_selector(&mut vcx, "ss-tool-arrow");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_tool()),
        AnnotationTool::Select
    );
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.selected_annotation_id()),
        Some(arrow_id)
    );
    assert!(
        vcx.debug_bounds("ss-color-0").is_some(),
        "subbar color swatches must stay visible when an arrow is selected in Select mode"
    );
    click_selector(&mut vcx, "ss-color-0");
    let color_after_select_mode = vcx.read_entity(&view, |v, _| {
        v.annotation_items().iter().find_map(|it| match it.kind {
            AnnotationKind::NumberedArrow { color, .. } if it.id == arrow_id => Some(color),
            _ => None,
        })
    });
    assert_eq!(color_after_select_mode, Some(AnnotationColor::RED));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_remembers_stroke_width_and_font_size_across_sessions(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_remember_tool_sizes");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(1920, 1200, 2.0);
    let snap_rect = SelectionRect::new(120, 100, 1200, 720);
    let window_rects = vec![ScreenWindowRect {
        window_id: 32,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];

    // Session 1: set arrow stroke width to 15px and text font size to 30pt.
    let rt1 = Rc::clone(&runtime);
    let frame1 = Arc::clone(&frame);
    let rects1 = window_rects.clone();
    let win1 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(rt1, frame1, rects1, Rc::new(|_| {}), window, cx)
    });
    let mut vcx1 = gpui_kit::VisualTestContext::from_window(win1.into(), cx);
    let Ok(view1) = win1.root(&mut vcx1) else {
        panic!("first screenshot overlay root view should exist");
    };

    vcx1.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx1.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx1.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx1.run_until_parked();

    click_selector(&mut vcx1, "ss-tool-arrow");
    for _ in 0..12 {
        click_selector(&mut vcx1, "ss-size-inc");
    }
    let got_sw = vcx1.read_entity(&view1, |v, _| v.stroke_width());
    assert!(
        (got_sw - 15.0).abs() < 0.01,
        "12 steps from default 3px must reach 15px (got {got_sw})"
    );

    click_selector(&mut vcx1, "ss-tool-text");
    for _ in 0..5 {
        click_selector(&mut vcx1, "ss-size-inc");
    }
    let got_pt = vcx1.read_entity(&view1, |v, _| v.font_size_pt());
    assert!(
        (got_pt - 30.0).abs() < 0.01,
        "5 steps of 2pt from default 20pt must reach 30pt (got {got_pt})"
    );

    let _ = vcx1.update_window(win1.into(), |_, window, cx| {
        view1.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });

    // Session 2: opens immediately with remembered 15px stroke and 30pt (60px@2x) font size.
    let rt2 = Rc::clone(&runtime);
    let win2 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(rt2, frame, window_rects, Rc::new(|_| {}), window, cx)
    });
    let mut vcx2 = gpui_kit::VisualTestContext::from_window(win2.into(), cx);
    let Ok(view2) = win2.root(&mut vcx2) else {
        panic!("second screenshot overlay root view should exist");
    };

    assert!(
        (vcx2.read_entity(&view2, |v, _| v.stroke_width()) - 15.0).abs() < 0.01,
        "second screenshot session must remember 15px stroke width"
    );
    assert!(
        (vcx2.read_entity(&view2, |v, _| v.font_size_pt()) - 30.0).abs() < 0.01,
        "second screenshot session must remember 30pt logical font size"
    );

    // Verify snapshot state holds exact values.
    let win_state = runtime.snapshot_config().window.clone();
    assert_eq!(win_state.screenshot_arrow_stroke_width, Some(15.0));
    assert_eq!(win_state.screenshot_font_size_pt, Some(30.0));

    // Lock selection, draw an arrow and place text, and confirm committed geometry matches.
    vcx2.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx2.simulate_mouse_down(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(220.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.run_until_parked();

    click_selector(&mut vcx2, "ss-tool-arrow");
    vcx2.simulate_mouse_down(
        point(px(160.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_move(
        point(px(280.0), px(140.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(280.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.run_until_parked();

    let committed_arrow_width = vcx2.read_entity(&view2, |v, _| {
        v.annotation_items().iter().find_map(|it| match it.kind {
            AnnotationKind::NumberedArrow { stroke_width, .. } => Some(stroke_width),
            _ => None,
        })
    });
    assert_eq!(committed_arrow_width, Some(15.0));

    click_selector(&mut vcx2, "ss-tool-text");
    vcx2.simulate_mouse_down(
        point(px(200.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.simulate_mouse_up(
        point(px(200.0), px(200.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx2.run_until_parked();
    vcx2.simulate_keystrokes("H i");
    vcx2.simulate_keystrokes("enter");
    vcx2.run_until_parked();

    let committed_font_px = vcx2.read_entity(&view2, |v, _| {
        v.annotation_items().iter().find_map(|it| match it.kind {
            AnnotationKind::Text { font_size, .. } => Some(font_size),
            _ => None,
        })
    });
    assert_eq!(committed_font_px, Some(60.0));

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_live_style_conversion_direct_drag_exact_size_and_per_tool_memory(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_snipaste_object_first");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(960, 600, 1.0);
    let snap_rect = SelectionRect::new(60, 50, 760, 420);
    let window_rects = vec![ScreenWindowRect {
        window_id: 41,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];

    // Session 1: configure Arrow=15px and Shape=5px, test live style conversion + direct drag + exact size.
    let rt1 = Rc::clone(&runtime);
    let frame1 = Arc::clone(&frame);
    let rects1 = window_rects.clone();
    let win1 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(rt1, frame1, rects1, Rc::new(|_| {}), window, cx)
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win1.into(), cx);
    let Ok(view) = win1.root(&mut vcx) else {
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

    // Draw a numbered tapered arrow, then switch style chips live preserving endpoints & selection.
    click_selector(&mut vcx, "ss-tool-arrow");
    vcx.simulate_mouse_down(
        point(px(160.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(320.0), px(160.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(320.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    let arrow_id = vcx
        .read_entity(&view, |v, _| v.selected_annotation_id())
        .expect("arrow remains selected");
    let orig_endpoints = vcx
        .read_entity(&view, |v, _| v.annotation_items()[0].arrow_endpoints())
        .expect("arrow endpoints");

    // Drag arrow shaft directly while still in Arrow mode.
    vcx.simulate_mouse_down(
        point(px(240.0), px(160.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(250.0), px(175.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(250.0), px(175.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let moved_endpoints = vcx
        .read_entity(&view, |v, _| v.annotation_items()[0].arrow_endpoints())
        .expect("moved endpoints");
    assert!((moved_endpoints.0.x - (orig_endpoints.0.x + 10.0)).abs() < 0.5);
    assert!((moved_endpoints.0.y - (orig_endpoints.0.y + 15.0)).abs() < 0.5);

    // Live style conversion Regular -> Tapered -> Numbered keeping selection and endpoints.
    click_selector(&mut vcx, "ss-sub-arrow-regular");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.selected_annotation_id()),
        Some(arrow_id)
    );
    assert!(vcx.read_entity(&view, |v, _| {
        matches!(
            v.annotation_items()[0].kind,
            AnnotationKind::Arrow { tapered: false, .. }
        )
    }));
    click_selector(&mut vcx, "ss-sub-arrow-tapered");
    assert!(vcx.read_entity(&view, |v, _| {
        matches!(
            v.annotation_items()[0].kind,
            AnnotationKind::Arrow { tapered: true, .. }
        )
    }));
    click_selector(&mut vcx, "ss-sub-arrow-numbered");
    assert!(vcx.read_entity(&view, |v, _| {
        matches!(
            v.annotation_items()[0].kind,
            AnnotationKind::NumberedArrow { tapered: true, .. }
        )
    }));
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items()[0].arrow_endpoints()),
        Some(moved_endpoints)
    );

    // Increase arrow width to 15px (12 clicks from 3px) without moving endpoints.
    for _ in 0..12 {
        click_selector(&mut vcx, "ss-size-inc");
    }
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items()[0].stroke_width()),
        Some(15.0)
    );
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.annotation_items()[0].arrow_endpoints()),
        Some(moved_endpoints)
    );

    // Switch to Shape tool -> starts at its own 3px (not arrow's 15px), bump to 5px.
    click_selector(&mut vcx, "ss-tool-shape");
    assert!((vcx.read_entity(&view, |v, _| v.stroke_width()) - 3.0).abs() < 0.01);
    for _ in 0..2 {
        click_selector(&mut vcx, "ss-size-inc");
    }
    assert!((vcx.read_entity(&view, |v, _| v.stroke_width()) - 5.0).abs() < 0.01);

    // Draw a Rect, directly convert to Ellipse in-place, resize handle & drag body in Shape mode.
    vcx.simulate_mouse_down(
        point(px(200.0), px(250.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(340.0), px(340.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(340.0), px(340.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let shape_id = vcx
        .read_entity(&view, |v, _| v.selected_annotation_id())
        .expect("rect selected");
    click_selector(&mut vcx, "ss-sub-ellipse");
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.selected_annotation_id()),
        Some(shape_id)
    );
    assert!(vcx.read_entity(&view, |v, _| {
        matches!(
            v.annotation_items()[1].kind,
            AnnotationKind::Ellipse {
                stroke_width,
                ..
            } if (stroke_width - 5.0).abs() < 0.01
        )
    }));

    // Resize BottomRight handle directly in Shape mode.
    vcx.simulate_mouse_down(
        point(px(340.0), px(340.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(380.0), px(370.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(380.0), px(370.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    let resized = vcx
        .read_entity(&view, |v, _| v.annotation_items()[1].rect_bounds())
        .expect("ellipse bounds");
    assert!((resized.width - 180.0).abs() < 0.5 && (resized.height - 120.0).abs() < 0.5);

    // Arrow tool still remembers 15px independently from Shape's 5px.
    click_selector(&mut vcx, "ss-tool-arrow");
    assert!((vcx.read_entity(&view, |v, _| v.stroke_width()) - 15.0).abs() < 0.01);

    // Close session 1 and verify session 2 restores both per-tool widths independently.
    let _ = vcx.update_window(win1.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });

    let rt2 = Rc::clone(&runtime);
    let win2 = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(rt2, frame, window_rects, Rc::new(|_| {}), window, cx)
    });
    let mut vcx2 = gpui_kit::VisualTestContext::from_window(win2.into(), cx);
    let Ok(view2) = win2.root(&mut vcx2) else {
        panic!("second screenshot overlay root view should exist");
    };
    vcx2.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx2.simulate_click(point(px(220.0), px(160.0)), Modifiers::none());
    vcx2.run_until_parked();

    click_selector(&mut vcx2, "ss-tool-arrow");
    assert!((vcx2.read_entity(&view2, |v, _| v.stroke_width()) - 15.0).abs() < 0.01);
    click_selector(&mut vcx2, "ss-tool-shape");
    assert!((vcx2.read_entity(&view2, |v, _| v.stroke_width()) - 5.0).abs() < 0.01);

    let _ = vcx2.update_window(win2.into(), |_, window, cx| {
        view2.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_gpu_vector_layer_avoids_raster_preview_until_pixel_mark(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_gpu_vector_split");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(960, 600, 1.0);
    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            vec![ScreenWindowRect {
                bounds: (100, 80, 700, 480),
                z_order: 0,
                window_id: 1,
                owner_app: Some("Demo".to_owned()),
            }],
            Rc::new(|_| {}),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };
    vcx.simulate_mouse_move(point(px(200.0), px(150.0)), None, Modifiers::none());
    vcx.simulate_click(point(px(200.0), px(150.0)), Modifiers::none());
    vcx.run_until_parked();

    click_selector(&mut vcx, "ss-tool-shape");
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_none(),
        "loupe must hide while a drawing tool is active inside selection"
    );

    vcx.simulate_mouse_down(
        point(px(140.0), px(120.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(280.0), px(220.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(280.0), px(220.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();

    assert!(vcx.read_entity(&view, |v, _| v.has_annotated_preview()));
    assert!(
        !vcx.read_entity(&view, |v, _| v.has_raster_annotated_preview()),
        "pure vector Rect must stay on GPU vector canvas with zero CPU raster preview"
    );

    // Switch to Mosaic region tool and verify raster preview activates, then add an Arrow tail.
    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| {
            ov.select_mosaic_mode(
                crate::shell::screenshot::overlay_view::MosaicSubTool::Mosaic,
                window,
                cx,
            );
        });
    });
    vcx.simulate_mouse_down(
        point(px(320.0), px(140.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(420.0), px(220.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(420.0), px(220.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert!(vcx.read_entity(&view, |v, _| v.has_raster_annotated_preview()));

    click_selector(&mut vcx, "ss-tool-arrow");
    vcx.simulate_mouse_down(
        point(px(450.0), px(250.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.simulate_mouse_move(
        point(px(560.0), px(310.0)),
        Some(MouseButton::Left),
        Modifiers::none(),
    );
    vcx.simulate_mouse_up(
        point(px(560.0), px(310.0)),
        MouseButton::Left,
        Modifiers::none(),
    );
    vcx.run_until_parked();
    assert_eq!(vcx.read_entity(&view, |v, _| v.annotation_items().len()), 3);
    assert!(vcx.read_entity(&view, |v, _| v.has_raster_annotated_preview()));
    assert!(vcx.read_entity(&view, |v, _| v.has_annotated_preview()));

    // Deactivate drawing tool -> Select mode restores loupe inside the selection.
    click_selector(&mut vcx, "ss-tool-arrow");
    vcx.simulate_mouse_move(point(px(260.0), px(180.0)), None, Modifiers::none());
    vcx.run_until_parked();
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_some(),
        "Select mode must show loupe inside the selection"
    );

    // Escape drops selection and releases both raster and vector layers.
    vcx.simulate_keystrokes("escape");
    vcx.run_until_parked();
    assert!(!vcx.read_entity(&view, |v, _| v.has_raster_annotated_preview()));
    assert!(!vcx.read_entity(&view, |v, _| v.has_annotated_preview()));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_initial_cursor_snaps_and_ax_enrichment_refines_first_frame(
    cx: &mut TestAppContext,
) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_initial_cursor_ax_enrich");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(800, 600, 1.0);
    let bgra = frame.bgra_bytes.clone();
    let gpu = crate::image_registry::CachedGpuImage::from_bgra_image(800, 600, bgra);
    let fast_windows = vec![ScreenWindowRect {
        bounds: (100, 100, 700, 500),
        z_order: 0,
        window_id: 1,
        owner_app: Some("Browser".to_owned()),
    }];
    let win = cx.open_window(size(px(800.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new_with_gpu_image(
            runtime,
            frame,
            gpu,
            fast_windows,
            Some((240, 220)),
            Rc::new(|_| {}),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };
    vcx.run_until_parked();

    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_selection_rect()),
        Some(cbx_model::SelectionRect::new(100, 100, 600, 400)),
        "first frame must immediately highlight window under initial cursor"
    );
    assert!(
        vcx.debug_bounds("screenshot-loupe").is_some(),
        "first frame must show loupe without waiting for pointer movement"
    );

    // Simulate async AX enrichment returning a finer button rect under (240, 220).
    let enriched = vec![
        ScreenWindowRect {
            bounds: (180, 180, 320, 260),
            z_order: 0,
            window_id: 1,
            owner_app: Some("Browser".to_owned()),
        },
        ScreenWindowRect {
            bounds: (100, 100, 700, 500),
            z_order: 1,
            window_id: 1,
            owner_app: Some("Browser".to_owned()),
        },
    ];
    let _ = vcx.update_window(win.into(), |_, _, cx| {
        view.update(cx, |ov, cx| ov.update_window_rects(enriched, cx));
    });
    vcx.run_until_parked();
    assert_eq!(
        vcx.read_entity(&view, |v, _| v.active_selection_rect()),
        Some(cbx_model::SelectionRect::new(180, 180, 140, 80)),
        "async AX enrichment must refine the active HoverSnap rect"
    );

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[gpui_kit::test]
fn headless_screenshot_primary_c_copies_and_digit_keys_switch_tools(cx: &mut TestAppContext) {
    let _serial = acquire_headless_ui_test_lock();
    let dir = IsolatedTestDir::new("screenshot_cmd_c_and_digits");
    let Some(runtime) = build_test_runtime(&dir) else {
        return;
    };

    cx.update(gpui_kit::init);
    let frame = make_uniform_frame(960, 600, 1.0);
    let snap_rect = SelectionRect::new(100, 80, 640, 320);
    let window_rects = vec![ScreenWindowRect {
        window_id: 41,
        owner_app: Some("TestApp".to_owned()),
        bounds: snap_rect.to_screen_rect(),
        z_order: 0,
    }];
    let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&outcomes);
    let win = cx.open_window(size(px(960.0), px(600.0)), move |window, cx| {
        ScreenshotOverlayView::new(
            runtime,
            frame,
            window_rects,
            Rc::new(move |out| sink.borrow_mut().push(out)),
            window,
            cx,
        )
    });
    let mut vcx = gpui_kit::VisualTestContext::from_window(win.into(), cx);
    let Ok(view) = win.root(&mut vcx) else {
        panic!("screenshot overlay root view should exist");
    };
    vcx.simulate_mouse_move(point(px(220.0), px(160.0)), None, Modifiers::none());
    vcx.simulate_click(point(px(220.0), px(160.0)), Modifiers::none());
    vcx.run_until_parked();

    for (key, expected) in [
        ("1", AnnotationTool::Rect),
        ("2", AnnotationTool::NumberedArrow),
        ("3", AnnotationTool::Pen),
        ("4", AnnotationTool::Highlighter),
        ("5", AnnotationTool::MosaicBrush),
        ("6", AnnotationTool::Text),
        ("7", AnnotationTool::Eraser),
    ] {
        vcx.simulate_keystrokes(key);
        vcx.run_until_parked();
        assert_eq!(
            vcx.read_entity(&view, |v, _| v.active_tool()),
            expected,
            "digit `{key}` must switch active screenshot tool"
        );
    }

    let copy_chord = if crate::platform_bridge::primary_modifier_is_command() {
        "cmd-c"
    } else {
        "ctrl-c"
    };
    vcx.simulate_keystrokes(copy_chord);
    vcx.run_until_parked();
    assert!(matches!(
        outcomes.borrow().as_slice(),
        [ScreenshotOutcome::Commit {
            action: cbx_model::ScreenshotAction::Copy,
            ..
        }]
    ));

    let _ = vcx.update_window(win.into(), |_, window, cx| {
        view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
        window.remove_window();
    });
}

#[test]
fn screenshot_wide_subbar_and_top_edge_text_handle_stay_within_bounds() {
    let arrow_w = crate::shell::screenshot::toolbar::estimate_subbar_width(AnnotationTool::Arrow);
    let sub_x = crate::shell::screenshot::toolbar::compute_subbar_x(700.0, arrow_w, 900.0);
    assert!(
        sub_x >= 8.0 && sub_x + arrow_w <= 900.0 - 8.0 + 0.01,
        "arrow subbar must clamp cleanly inside right display edge, got x={sub_x} w={arrow_w}"
    );
    assert!(crate::shell::screenshot::overlay_render::should_place_text_drag_handle_below(4.0));
    assert!(!crate::shell::screenshot::overlay_render::should_place_text_drag_handle_below(40.0));
}
