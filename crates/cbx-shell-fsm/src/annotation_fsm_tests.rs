use super::*;

#[test]
fn undo_redo_drag_and_delete_work_deterministically() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Rect);
    fsm.pointer_down(AnnotationPoint::new(10.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(110.0, 80.0));
    fsm.pointer_up();
    assert_eq!(fsm.items.len(), 1);
    assert!(fsm.can_undo());

    // Drag existing mark in Select mode
    fsm.set_tool(AnnotationTool::Select);
    fsm.pointer_down(AnnotationPoint::new(50.0, 50.0));
    fsm.pointer_move(AnnotationPoint::new(70.0, 90.0));
    fsm.pointer_up();
    let moved_rect = match &fsm.items[0].kind {
        AnnotationKind::Rect { rect, .. } => *rect,
        _ => unreachable!(),
    };
    assert!((moved_rect.x - 30.0).abs() < 0.01);
    assert!((moved_rect.y - 60.0).abs() < 0.01);

    // Undo restores pre-drag position; Redo re-applies drag
    assert!(fsm.undo());
    let orig_rect = match &fsm.items[0].kind {
        AnnotationKind::Rect { rect, .. } => *rect,
        _ => unreachable!(),
    };
    assert!((orig_rect.x - 10.0).abs() < 0.01);
    assert!(fsm.redo());
    assert!(fsm.delete_selected());
    assert!(fsm.items.is_empty());
    assert!(fsm.undo());
    assert_eq!(fsm.items.len(), 1);
}

#[test]
fn wheel_adjusts_stroke_width_or_font_size_and_counter_increments() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Pen);
    let s0 = fsm.stroke_width;
    fsm.adjust_wheel(2.0);
    assert!((fsm.stroke_width - (s0 + 2.0)).abs() < 0.01);

    fsm.set_tool(AnnotationTool::Text);
    let f0 = fsm.font_size;
    fsm.adjust_wheel(3.0);
    assert!((fsm.font_size - (f0 + 6.0)).abs() < 0.01);

    fsm.set_tool(AnnotationTool::CounterBubble);
    fsm.pointer_down(AnnotationPoint::new(40.0, 40.0));
    fsm.pointer_down(AnnotationPoint::new(80.0, 80.0));
    assert_eq!(fsm.items.len(), 2);
    let nums: Vec<u32> = fsm
        .items
        .iter()
        .filter_map(|it| match it.kind {
            AnnotationKind::CounterBubble { number, .. } => Some(number),
            _ => None,
        })
        .collect();
    assert_eq!(nums, vec![1, 2]);
}

#[test]
fn hit_test_and_text_editing_helpers_work() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Text);
    fsm.pointer_down(AnnotationPoint::new(50.0, 60.0));
    assert!(fsm.is_selected_text());
    let initial_text = match &fsm.items[0].kind {
        AnnotationKind::Text { text, .. } => text.as_str(),
        _ => unreachable!(),
    };
    assert!(
        initial_text.is_empty(),
        "new text annotation must start empty instead of placeholder text"
    );
    assert!(
        fsm.hit_test_item(AnnotationPoint::new(55.0, 65.0))
            .is_some()
    );
    assert!(fsm.append_text_to_selected("H"));
    assert!(fsm.append_text_to_selected("i!"));
    assert!(fsm.pop_char_from_selected_text());
    let text = match &fsm.items[0].kind {
        AnnotationKind::Text { text, .. } => text.as_str(),
        _ => unreachable!(),
    };
    assert_eq!(text, "Hi");
}

#[test]
fn finalize_empty_text_removes_blank_mark_and_cleans_undo_stack() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Text);
    fsm.pointer_down(AnnotationPoint::new(30.0, 40.0));
    let id = fsm.selected_id.expect("new text id");
    assert!(fsm.finalize_empty_text(id));
    assert!(fsm.items.is_empty());
    assert!(!fsm.can_undo());
}

#[test]
fn tapered_arrow_style_is_recorded_on_drawn_marks() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_arrow_style(true);
    fsm.pointer_down(AnnotationPoint::new(10.0, 10.0));
    fsm.pointer_move(AnnotationPoint::new(110.0, 70.0));
    fsm.pointer_up();
    assert_eq!(fsm.items.len(), 1);
    match &fsm.items[0].kind {
        AnnotationKind::Arrow {
            tapered,
            start,
            end,
            ..
        } => {
            assert!(*tapered);
            assert!((start.x - 10.0).abs() < 0.01);
            assert!((end.x - 110.0).abs() < 0.01 && (end.y - 70.0).abs() < 0.01);
        }
        _ => unreachable!(),
    }

    fsm.set_arrow_style(false);
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(80.0, 20.0));
    fsm.pointer_up();
    match &fsm.items[1].kind {
        AnnotationKind::Arrow { tapered, .. } => assert!(!*tapered),
        _ => unreachable!(),
    }

    fsm.set_numbered_arrow_style(true);
    fsm.pointer_down(AnnotationPoint::new(30.0, 40.0));
    fsm.pointer_move(AnnotationPoint::new(140.0, 90.0));
    fsm.pointer_up();
    match &fsm.items[2].kind {
        AnnotationKind::NumberedArrow {
            tapered, number, ..
        } => {
            assert!(*tapered);
            assert_eq!(*number, 1);
        }
        _ => unreachable!(),
    }
}

#[test]
fn eraser_draws_partial_eraser_stroke_and_undoes_cleanly() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.pointer_down(AnnotationPoint::new(10.0, 30.0));
    fsm.pointer_move(AnnotationPoint::new(150.0, 30.0));
    fsm.pointer_up();
    assert_eq!(fsm.items.len(), 1);

    // Eraser leaves the original arrow intact and records a partial EraserStroke over its middle.
    fsm.set_tool(AnnotationTool::Eraser);
    fsm.pointer_down(AnnotationPoint::new(70.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(80.0, 40.0));
    assert!(matches!(
        fsm.draft.as_ref().map(|d| &d.kind),
        Some(AnnotationKind::EraserStroke { points, .. }) if points.len() >= 2
    ));
    fsm.pointer_up();
    assert_eq!(fsm.items.len(), 2);
    assert!(matches!(fsm.items[0].kind, AnnotationKind::Arrow { .. }));
    assert!(matches!(
        fsm.items[1].kind,
        AnnotationKind::EraserStroke { .. }
    ));
    assert!(fsm.selected_id.is_none());

    // Single undo removes only the partial eraser stroke.
    assert!(fsm.undo());
    assert_eq!(fsm.items.len(), 1);
}

#[test]
fn mosaic_brush_and_wheel_scaling_work_for_all_marks() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::MosaicBrush);
    fsm.pointer_down(AnnotationPoint::new(10.0, 10.0));
    fsm.pointer_move(AnnotationPoint::new(60.0, 40.0));
    fsm.pointer_up();
    assert_eq!(fsm.items.len(), 1);
    assert!(matches!(
        fsm.items[0].kind,
        AnnotationKind::MosaicStroke { .. }
    ));

    // Rect scales directly via wheel immediately after drawing.
    fsm.set_tool(AnnotationTool::Rect);
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(120.0, 80.0));
    fsm.pointer_up();
    assert!(fsm.has_scalable_selection());
    let orig_w = match &fsm.items[1].kind {
        AnnotationKind::Rect { rect, .. } => rect.width,
        _ => unreachable!(),
    };
    assert!(fsm.adjust_wheel_with_selection(2.0));
    let grown_w = match &fsm.items[1].kind {
        AnnotationKind::Rect { rect, .. } => rect.width,
        _ => unreachable!(),
    };
    assert!(grown_w > orig_w);

    // Highlighter scales directly via wheel and carries default same-hue soft glow color.
    fsm.set_tool(AnnotationTool::Highlighter);
    fsm.pointer_down(AnnotationPoint::new(30.0, 30.0));
    fsm.pointer_move(AnnotationPoint::new(130.0, 30.0));
    fsm.pointer_up();
    let (orig_sw, glow) = match &fsm.items[2].kind {
        AnnotationKind::Freehand {
            stroke_width,
            glow_color,
            ..
        } => (*stroke_width, *glow_color),
        _ => unreachable!(),
    };
    assert_eq!(glow, Some(AnnotationColor::GLOW_ROSE));
    // Switching stroke color clears any manual glow override so halo stays same-hue.
    fsm.set_glow_color(Some(AnnotationColor::GLOW_APRICOT));
    assert_eq!(
        fsm.effective_glow_color(),
        Some(AnnotationColor::GLOW_APRICOT)
    );
    fsm.set_color(AnnotationColor::BLUE);
    assert_eq!(fsm.effective_glow_color(), Some(AnnotationColor::GLOW_SKY));
    assert!(fsm.adjust_wheel_with_selection(2.0));
    let grown_sw = match &fsm.items[2].kind {
        AnnotationKind::Freehand { stroke_width, .. } => *stroke_width,
        _ => unreachable!(),
    };
    assert!(grown_sw > orig_sw);
}

#[test]
fn numbered_arrow_increments_cancels_tiny_drag_and_restores_on_undo() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::NumberedArrow);

    // Tiny accidental drag must not commit or consume step number 1.
    fsm.pointer_down(AnnotationPoint::new(10.0, 10.0));
    fsm.pointer_move(AnnotationPoint::new(11.0, 11.0));
    fsm.pointer_up();
    assert!(fsm.items.is_empty());

    // First real arrow gets ①, second gets ②.
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(120.0, 60.0));
    fsm.pointer_up();
    fsm.pointer_down(AnnotationPoint::new(40.0, 100.0));
    fsm.pointer_move(AnnotationPoint::new(160.0, 120.0));
    fsm.pointer_up();
    let nums: Vec<u32> = fsm
        .items
        .iter()
        .filter_map(|it| match it.kind {
            AnnotationKind::NumberedArrow { number, .. } => Some(number),
            _ => None,
        })
        .collect();
    assert_eq!(nums, vec![1, 2]);

    // Hit-test offset badge and shaft, then drag shaft to translate both endpoints.
    let badge = cbx_model::numbered_arrow_badge_center(
        AnnotationPoint::new(20.0, 20.0),
        AnnotationPoint::new(120.0, 60.0),
        cbx_model::numbered_arrow_badge_radius(fsm.stroke_width, fsm.display_scale),
    );
    assert!(fsm.hit_test_item(badge).is_some());
    assert!(
        fsm.hit_test_item(AnnotationPoint::new(70.0, 40.0))
            .is_some()
    );
    fsm.set_tool(AnnotationTool::Select);
    fsm.pointer_down(AnnotationPoint::new(70.0, 40.0));
    fsm.pointer_move(AnnotationPoint::new(80.0, 55.0));
    fsm.pointer_up();
    let (s, e) = match fsm.items[0].kind {
        AnnotationKind::NumberedArrow { start, end, .. } => (start, end),
        _ => unreachable!(),
    };
    assert!((s.x - 30.0).abs() < 0.01 && (s.y - 35.0).abs() < 0.01);
    assert!((e.x - 130.0).abs() < 0.01 && (e.y - 75.0).abs() < 0.01);

    // Undo removes drag, next undo removes ②, so next CounterBubble reuses ②.
    assert!(fsm.undo());
    assert!(fsm.undo());
    fsm.set_tool(AnnotationTool::CounterBubble);
    fsm.pointer_down(AnnotationPoint::new(80.0, 80.0));
    let last_num = match fsm.items.last().map(|it| &it.kind) {
        Some(AnnotationKind::CounterBubble { number, .. }) => *number,
        _ => unreachable!(),
    };
    assert_eq!(last_num, 2);
}

#[test]
fn scale_selected_arrow_grows_shrinks_and_undoes() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::NumberedArrow);
    fsm.pointer_down(AnnotationPoint::new(100.0, 100.0));
    fsm.pointer_move(AnnotationPoint::new(200.0, 100.0));
    fsm.pointer_up();
    assert!(fsm.is_selected_arrow());

    let (orig_start, orig_end, orig_w, orig_r) = match fsm.items[0].kind {
        AnnotationKind::NumberedArrow {
            start,
            end,
            stroke_width,
            badge_radius,
            ..
        } => (start, end, stroke_width, badge_radius),
        _ => unreachable!(),
    };
    let orig_len = orig_end.x - orig_start.x;

    assert!(fsm.adjust_wheel_with_selection(2.0));
    let (big_start, big_end, big_w, big_r) = match fsm.items[0].kind {
        AnnotationKind::NumberedArrow {
            start,
            end,
            stroke_width,
            badge_radius,
            ..
        } => (start, end, stroke_width, badge_radius),
        _ => unreachable!(),
    };
    assert!(big_end.x - big_start.x > orig_len);
    assert!(big_w > orig_w);
    assert!(big_r > orig_r);
    assert!(((big_start.x + big_end.x) * 0.5 - 150.0).abs() < 0.01);

    assert!(fsm.scale_selected_arrow(-3.0));
    let (small_start, small_end, small_w, small_r) = match fsm.items[0].kind {
        AnnotationKind::NumberedArrow {
            start,
            end,
            stroke_width,
            badge_radius,
            ..
        } => (start, end, stroke_width, badge_radius),
        _ => unreachable!(),
    };
    assert!(small_end.x - small_start.x < orig_len);
    assert!(small_w < orig_w);
    assert!(small_r < orig_r);

    // Extreme clamping stays bounded.
    for _ in 0..40 {
        assert!(fsm.scale_selected_arrow(-4.0));
    }
    let clamped_min = match fsm.items[0].kind {
        AnnotationKind::NumberedArrow {
            start,
            end,
            stroke_width,
            badge_radius,
            ..
        } => (end.x - start.x, stroke_width, badge_radius),
        _ => unreachable!(),
    };
    assert!(clamped_min.0 >= 15.9 && clamped_min.1 >= 1.0 && clamped_min.2 >= 10.0);

    // Undo reverts scale cleanly.
    assert!(fsm.undo());
    assert!(fsm.is_selected_arrow());
}

#[test]
fn dragging_arrow_endpoint_resizes_and_repositions_handle() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.pointer_down(AnnotationPoint::new(40.0, 40.0));
    fsm.pointer_move(AnnotationPoint::new(140.0, 40.0));
    fsm.pointer_up();

    // Immediate endpoint drag right after drawing without switching tools.
    fsm.pointer_down(AnnotationPoint::new(142.0, 42.0));
    fsm.pointer_move(AnnotationPoint::new(220.0, 90.0));
    fsm.pointer_up();
    let (s1, e1) = fsm.items[0].arrow_endpoints().unwrap_or((
        AnnotationPoint::new(0.0, 0.0),
        AnnotationPoint::new(0.0, 0.0),
    ));
    assert!((s1.x - 40.0).abs() < 0.01 && (s1.y - 40.0).abs() < 0.01);
    assert!((e1.x - 220.0).abs() < 0.01 && (e1.y - 90.0).abs() < 0.01);

    // In Select mode, dragging Start moves only Start; dragging shaft translates both.
    fsm.set_tool(AnnotationTool::Select);
    fsm.pointer_down(AnnotationPoint::new(40.0, 40.0));
    fsm.pointer_move(AnnotationPoint::new(20.0, 30.0));
    fsm.pointer_up();
    let (s2, e2) = fsm.items[0].arrow_endpoints().unwrap_or((
        AnnotationPoint::new(0.0, 0.0),
        AnnotationPoint::new(0.0, 0.0),
    ));
    assert!((s2.x - 20.0).abs() < 0.01 && (s2.y - 30.0).abs() < 0.01);
    assert!((e2.x - 220.0).abs() < 0.01 && (e2.y - 90.0).abs() < 0.01);

    fsm.pointer_down(AnnotationPoint::new(120.0, 60.0));
    fsm.pointer_move(AnnotationPoint::new(130.0, 70.0));
    fsm.pointer_up();
    let (s3, e3) = fsm.items[0].arrow_endpoints().unwrap_or((
        AnnotationPoint::new(0.0, 0.0),
        AnnotationPoint::new(0.0, 0.0),
    ));
    assert!((s3.x - 30.0).abs() < 0.01 && (s3.y - 40.0).abs() < 0.01);
    assert!((e3.x - 230.0).abs() < 0.01 && (e3.y - 100.0).abs() < 0.01);
}

#[test]
fn live_recolor_and_glow_update_selected_arrow_with_undo() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_numbered_arrow_style(true);
    fsm.pointer_down(AnnotationPoint::new(80.0, 80.0));
    fsm.pointer_move(AnnotationPoint::new(180.0, 80.0));
    fsm.pointer_up();
    let id = fsm.selected_id.expect("arrow stays selected after draw");
    assert_eq!(
        fsm.selected_item_tool(),
        Some(AnnotationTool::NumberedArrow)
    );
    assert_eq!(fsm.selected_item_color(), Some(AnnotationColor::RED));

    fsm.set_color(AnnotationColor::BLUE);
    assert!(fsm.update_selected_color(AnnotationColor::BLUE));
    assert_eq!(fsm.selected_id, Some(id));
    assert_eq!(fsm.selected_item_color(), Some(AnnotationColor::BLUE));
    assert_eq!(
        fsm.selected_item_glow(),
        Some(Some(AnnotationColor::GLOW_SKY))
    );

    fsm.set_glow_color(Some(AnnotationColor::GLOW_APRICOT));
    assert!(fsm.update_selected_glow());
    assert_eq!(
        fsm.selected_item_glow(),
        Some(Some(AnnotationColor::GLOW_APRICOT))
    );

    // Re-clicking same primary color resets glow override back to same-hue glow.
    fsm.set_color(AnnotationColor::BLUE);
    assert!(fsm.update_selected_color(AnnotationColor::BLUE));
    assert_eq!(
        fsm.selected_item_glow(),
        Some(Some(AnnotationColor::GLOW_SKY))
    );

    fsm.set_glow_enabled(false);
    assert!(fsm.update_selected_glow());
    assert_eq!(fsm.selected_item_glow(), Some(None));

    assert!(fsm.undo());
    assert_eq!(
        fsm.selected_item_glow(),
        Some(Some(AnnotationColor::GLOW_SKY))
    );
}

#[test]
fn snipaste_style_conversion_exact_sizing_direct_manipulation_and_per_tool_memory() {
    let mut fsm = AnnotationFsm::new();

    // Per-tool stroke width memory stays isolated between Arrow, Shape, and Pen.
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.set_stroke_width(15.0);
    fsm.set_tool(AnnotationTool::Rect);
    fsm.set_stroke_width(5.0);
    fsm.set_tool(AnnotationTool::Pen);
    fsm.set_stroke_width(2.0);
    fsm.set_tool(AnnotationTool::Arrow);
    assert!((fsm.stroke_width - 15.0).abs() < 0.01);
    fsm.set_tool(AnnotationTool::Rect);
    assert!((fsm.stroke_width - 5.0).abs() < 0.01);

    // Draw a Rect, then directly drag its BottomRight handle and body without switching to Select.
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(120.0, 80.0));
    fsm.pointer_up();
    let rect_id = fsm.selected_id.expect("rect stays selected after draw");
    fsm.pointer_down(AnnotationPoint::new(120.0, 80.0));
    fsm.pointer_move(AnnotationPoint::new(150.0, 100.0));
    fsm.pointer_up();
    match fsm.items[0].kind {
        AnnotationKind::Rect { rect, .. } => {
            assert!((rect.width - 130.0).abs() < 0.01 && (rect.height - 80.0).abs() < 0.01);
        }
        _ => unreachable!(),
    }
    fsm.pointer_down(AnnotationPoint::new(80.0, 60.0));
    fsm.pointer_move(AnnotationPoint::new(90.0, 75.0));
    fsm.pointer_up();
    match fsm.items[0].kind {
        AnnotationKind::Rect { rect, .. } => {
            assert!((rect.x - 30.0).abs() < 0.01 && (rect.y - 35.0).abs() < 0.01);
        }
        _ => unreachable!(),
    }

    // Live convert Rect <-> Ellipse preserving bounds and selection.
    assert!(fsm.convert_selected_shape_kind(true));
    assert_eq!(fsm.selected_id, Some(rect_id));
    assert!(matches!(fsm.items[0].kind, AnnotationKind::Ellipse { .. }));
    assert!(fsm.undo());
    assert!(matches!(fsm.items[0].kind, AnnotationKind::Rect { .. }));

    // Draw a numbered tapered arrow, drag shaft directly in Arrow mode, resize width by exact 1px
    // without moving endpoints, and live-convert between all 3 styles.
    fsm.set_numbered_arrow_style(true);
    fsm.pointer_down(AnnotationPoint::new(50.0, 200.0));
    fsm.pointer_move(AnnotationPoint::new(200.0, 200.0));
    fsm.pointer_up();
    let arrow_id = fsm.selected_id.expect("arrow selected");

    // Drag shaft body directly while still in NumberedArrow tool.
    fsm.pointer_down(AnnotationPoint::new(125.0, 200.0));
    fsm.pointer_move(AnnotationPoint::new(135.0, 210.0));
    fsm.pointer_up();
    let (s_before, e_before) = fsm.items[1]
        .arrow_endpoints()
        .expect("arrow endpoints after move");
    assert!((s_before.x - 60.0).abs() < 0.01 && (s_before.y - 210.0).abs() < 0.01);
    assert!((e_before.x - 210.0).abs() < 0.01 && (e_before.y - 210.0).abs() < 0.01);

    // Exact +2px stroke width step leaves endpoints completely untouched.
    assert!(fsm.adjust_size_with_selection(2.0, 2.0));
    let (s_after, e_after) = fsm.items[1]
        .arrow_endpoints()
        .expect("arrow endpoints after width change");
    assert_eq!(s_before, s_after);
    assert_eq!(e_before, e_after);
    assert_eq!(fsm.selected_item_stroke_width(), Some(17.0));

    // Convert TaperedNumbered -> Tapered -> Regular -> TaperedNumbered keeping selection.
    assert!(fsm.convert_selected_arrow_style(true, false));
    assert_eq!(fsm.selected_id, Some(arrow_id));
    assert_eq!(fsm.selected_arrow_style(), Some((true, false)));
    assert!(fsm.convert_selected_arrow_style(false, false));
    assert_eq!(fsm.selected_arrow_style(), Some((false, false)));
    assert!(fsm.convert_selected_arrow_style(true, true));
    assert_eq!(fsm.selected_arrow_style(), Some((true, true)));
    assert!(fsm.undo());
    assert_eq!(fsm.selected_arrow_style(), Some((false, false)));
}

#[test]
fn two_pass_hit_test_selects_arrow_nested_inside_hollow_rect_and_respects_hidpi_scale() {
    let mut fsm = AnnotationFsm::new();
    fsm.display_scale = 2.0;
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.pointer_down(AnnotationPoint::new(80.0, 80.0));
    fsm.pointer_move(AnnotationPoint::new(160.0, 80.0));
    fsm.pointer_up();
    let arrow_id = fsm.selected_id.expect("arrow id");

    // Draw a larger hollow Rect enclosing the arrow on top of it.
    fsm.set_tool(AnnotationTool::Rect);
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(220.0, 140.0));
    fsm.pointer_up();
    let rect_id = fsm.selected_id.expect("rect id");

    fsm.set_tool(AnnotationTool::Select);
    // Clicking the arrow inside the hollow rect must select the arrow, not the enclosing rect.
    assert_eq!(
        fsm.hit_test_item(AnnotationPoint::new(120.0, 80.0)),
        Some(arrow_id)
    );
    // Clicking empty space inside the hollow rect falls back to selecting the rect.
    assert_eq!(
        fsm.hit_test_item(AnnotationPoint::new(50.0, 120.0)),
        Some(rect_id)
    );
    // Clicking the rect border hits the rect directly.
    assert_eq!(
        fsm.hit_test_item(AnnotationPoint::new(20.0, 80.0)),
        Some(rect_id)
    );

    // Translating all items keeps undo/redo snapshots aligned.
    fsm.translate_all_items(-10.0, -20.0);
    let moved = fsm.items[1].rect_bounds().expect("rect bounds");
    assert!((moved.x - 10.0).abs() < 0.01 && (moved.y - 0.0).abs() < 0.01);
    assert!(fsm.undo());
    let undone_arrow = fsm.items[0].arrow_endpoints().expect("arrow endpoints");
    assert!((undone_arrow.0.x - 70.0).abs() < 0.01 && (undone_arrow.0.y - 60.0).abs() < 0.01);
}

#[test]
fn shift_snaps_arrows_45_deg_and_rects_to_squares() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.pointer_down(AnnotationPoint::new(100.0, 100.0));
    // Slight angle above horizontal should snap to 0° preserving length.
    fsm.pointer_move_with_modifiers(AnnotationPoint::new(200.0, 112.0), true);
    fsm.pointer_up();
    let (s, e) = fsm.items[0].arrow_endpoints().expect("arrow endpoints");
    assert!((s.x - 100.0).abs() < 0.01 && (s.y - 100.0).abs() < 0.01);
    assert!((e.y - 100.0).abs() < 0.5 && e.x > 199.0);

    // Near 45° diagonal snaps to exact 45°.
    fsm.set_tool(AnnotationTool::Arrow);
    fsm.pointer_down(AnnotationPoint::new(50.0, 50.0));
    fsm.pointer_move_with_modifiers(AnnotationPoint::new(140.0, 150.0), true);
    fsm.pointer_up();
    let (s2, e2) = fsm.items[1].arrow_endpoints().expect("diagonal arrow");
    assert!(((e2.x - s2.x) - (e2.y - s2.y)).abs() < 0.5);

    // Rect snaps to square while keeping anchor corner fixed.
    fsm.set_tool(AnnotationTool::Rect);
    fsm.pointer_down(AnnotationPoint::new(20.0, 30.0));
    fsm.pointer_move_with_modifiers(AnnotationPoint::new(120.0, 80.0), true);
    fsm.pointer_up();
    let r = fsm.items[2].rect_bounds().expect("rect bounds");
    assert!((r.width - 100.0).abs() < 0.01 && (r.height - 100.0).abs() < 0.01);
}

#[test]
fn retina_2x_scales_badge_radii_without_mutating_stroke_width_and_clamps_scaled_centers() {
    let mut fsm = AnnotationFsm::new();
    fsm.display_scale = 2.0;
    fsm.set_numbered_arrow_style(true);
    fsm.pointer_down(AnnotationPoint::new(200.0, 200.0));
    fsm.pointer_move(AnnotationPoint::new(360.0, 200.0));
    fsm.pointer_up();
    match fsm.items[0].kind {
        AnnotationKind::NumberedArrow {
            stroke_width,
            badge_radius,
            ..
        } => {
            assert!((stroke_width - 3.0).abs() < 0.01);
            assert!((badge_radius - 20.1).abs() < 0.1);
        }
        ref other => panic!("expected NumberedArrow, got {other:?}"),
    }

    let full = cbx_model::numbered_arrow_badge_center_scaled(
        AnnotationPoint::new(100.0, 100.0),
        AnnotationPoint::new(200.0, 100.0),
        16.0,
        1.0,
    );
    let half = cbx_model::numbered_arrow_badge_center_scaled(
        AnnotationPoint::new(50.0, 50.0),
        AnnotationPoint::new(100.0, 50.0),
        8.0,
        0.5,
    );
    assert!((half.x - full.x * 0.5).abs() < 0.01);
    assert!((half.y - full.y * 0.5).abs() < 0.01);

    let clamped = cbx_model::clamp_badge_center_to_canvas(
        AnnotationPoint::new(-10.0, -5.0),
        15.0,
        200.0,
        200.0,
    );
    assert!((clamped.x - 17.0).abs() < 0.01 && (clamped.y - 17.0).abs() < 0.01);
}

#[test]
fn retina_counter_bubble_stroke_width_roundtrips_and_steps_by_one() {
    let mut fsm = AnnotationFsm::new();
    fsm.display_scale = 2.0;
    fsm.set_tool(AnnotationTool::CounterBubble);
    fsm.set_stroke_width(3.0);
    fsm.pointer_down(AnnotationPoint::new(40.0, 40.0));
    assert!(
        fsm.selected_item_stroke_width()
            .is_some_and(|reported| (reported - 3.0).abs() < 0.05),
        "Retina CounterBubble toolbar width must stay near 3.0"
    );
    assert!(fsm.adjust_size_with_selection(1.0, 2.0));
    assert!(
        fsm.selected_item_stroke_width()
            .is_some_and(|stepped| (stepped - 4.0).abs() < 0.05),
        "adjust_size_with_selection(+1) must yield ~4.0"
    );
}

#[test]
fn numbered_arrow_hit_test_uses_clamped_badge_center_when_canvas_size_is_set() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::NumberedArrow);
    fsm.pointer_down(AnnotationPoint::new(5.0, 50.0));
    fsm.pointer_move(AnnotationPoint::new(80.0, 50.0));
    fsm.pointer_up();
    let AnnotationKind::NumberedArrow {
        start,
        end,
        badge_radius,
        ..
    } = fsm.items[0].kind
    else {
        panic!("expected NumberedArrow");
    };
    let raw = cbx_model::numbered_arrow_badge_center(start, end, badge_radius);
    let clamped = cbx_model::clamp_badge_center_to_canvas(raw, badge_radius.max(8.0), 400.0, 300.0);
    fsm.canvas_size = Some((400.0, 300.0));
    assert!(
        fsm.hit_test_item(clamped).is_some(),
        "clamped badge center must hit the numbered arrow"
    );
    assert!(
        fsm.hit_test_item(raw).is_none(),
        "unclamped off-canvas badge center must miss once canvas_size is set"
    );
}

#[test]
fn highlighter_creation_allows_stroke_width_sixty_and_reads_back_twenty() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Highlighter);
    fsm.set_stroke_width(20.0);
    fsm.pointer_down(AnnotationPoint::new(10.0, 10.0));
    fsm.pointer_move(AnnotationPoint::new(80.0, 10.0));
    fsm.pointer_up();
    assert!(matches!(
        fsm.items[0].kind,
        AnnotationKind::Freehand {
            stroke_width,
            highlighter: true,
            ..
        } if (stroke_width - 60.0).abs() < 0.01
    ));
    assert!(
        fsm.selected_item_stroke_width()
            .is_some_and(|reported| (reported - 20.0).abs() < 0.01)
    );
}

#[test]
fn snapshot_undo_restores_reedited_text_font_and_position() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Text);
    fsm.pointer_down(AnnotationPoint::new(30.0, 40.0));
    let Some(id) = fsm.selected_id else {
        panic!("text id");
    };
    assert!(fsm.update_text_by_id(id, "Hello".to_string()));
    assert!(fsm.update_text_style_by_id(id, AnnotationColor::RED, 20.0));
    assert!(fsm.set_text_pos_by_id(id, AnnotationPoint::new(30.0, 40.0)));
    fsm.snapshot_undo();
    assert!(fsm.update_text_by_id(id, "World".to_string()));
    assert!(fsm.update_text_style_by_id(id, AnnotationColor::BLUE, 36.0));
    assert!(fsm.set_text_pos_by_id(id, AnnotationPoint::new(90.0, 110.0)));
    assert!(fsm.undo());
    assert!(matches!(
        &fsm.items[0].kind,
        AnnotationKind::Text {
            pos,
            text,
            font_size,
            ..
        } if text == "Hello"
            && (*font_size - 20.0).abs() < 0.01
            && (pos.x - 30.0).abs() < 0.01
            && (pos.y - 40.0).abs() < 0.01
    ));
}

#[test]
fn step_badge_font_size_uses_tighter_ratio_for_two_digit_labels() {
    let rad = 12.0;
    assert!((cbx_model::step_badge_font_size(rad, 1) - rad * 1.08).abs() < 0.001);
    assert!((cbx_model::step_badge_font_size(rad, 2) - rad * 0.86).abs() < 0.001);
}

#[test]
fn numbered_arrow_badge_radius_clamps_stroke_and_scale_bounds() {
    assert!((cbx_model::numbered_arrow_badge_radius(3.0, 1.0) - 10.05).abs() < 0.001);
    assert!((cbx_model::numbered_arrow_badge_radius(3.0, 2.0) - 20.1).abs() < 0.001);
    assert!((cbx_model::numbered_arrow_badge_radius(1.0, 1.0) - 9.0).abs() < 0.001);
    assert!((cbx_model::numbered_arrow_badge_radius(24.0, 1.0) - 18.0).abs() < 0.001);
    assert!((cbx_model::numbered_arrow_badge_radius(f32::NAN, 1.0) - 10.05).abs() < 0.001);
    assert!((cbx_model::counter_bubble_radius(3.0, 2.0) - 20.1).abs() < 0.001);
}

fn commit_text(fsm: &mut AnnotationFsm, text: &str, font_size: f32, max_width: Option<f32>) -> u64 {
    fsm.set_tool(AnnotationTool::Text);
    fsm.pointer_down(AnnotationPoint::new(40.0, 50.0));
    let id = fsm.selected_id.expect("text id");
    assert!(fsm.update_text_by_id(id, text.to_owned()));
    assert!(fsm.update_text_style_by_id(id, cbx_model::AnnotationColor::RED, font_size));
    assert!(fsm.set_text_layout_by_id(id, AnnotationPoint::new(40.0, 50.0), max_width));
    fsm.set_tool(AnnotationTool::Select);
    fsm.selected_id = Some(id);
    id
}

#[test]
fn text_right_handle_changes_max_width_without_moving_origin() {
    let mut fsm = AnnotationFsm::new();
    let id = commit_text(&mut fsm, "Hello wrap", 20.0, Some(80.0));
    let item = fsm.items.iter().find(|it| it.id == id).expect("text item");
    let rect = item.text_bounding_rect().expect("text bounds");
    let handle = AnnotationPoint::new(rect.x + rect.width, rect.y + rect.height * 0.5);
    fsm.pointer_down(handle);
    fsm.pointer_move(AnnotationPoint::new(handle.x + 36.0, handle.y));
    fsm.pointer_up();
    match fsm.items.iter().find(|it| it.id == id).map(|it| &it.kind) {
        Some(AnnotationKind::Text { pos, max_width, .. }) => {
            assert!((pos.x - 40.0).abs() < 0.01);
            assert!(max_width.is_some_and(|w| w > 80.0));
        }
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn text_bottom_right_handle_scales_font_size_and_max_width() {
    let mut fsm = AnnotationFsm::new();
    let id = commit_text(&mut fsm, "Scale", 20.0, Some(90.0));
    let item = fsm.items.iter().find(|it| it.id == id).expect("text item");
    let rect = item.text_bounding_rect().expect("text bounds");
    let handle = AnnotationPoint::new(rect.x + rect.width, rect.y + rect.height);
    fsm.pointer_down(handle);
    fsm.pointer_move(AnnotationPoint::new(handle.x, rect.y + rect.height * 2.0));
    fsm.pointer_up();
    match fsm.items.iter().find(|it| it.id == id).map(|it| &it.kind) {
        Some(AnnotationKind::Text {
            font_size,
            max_width,
            ..
        }) => {
            assert!(*font_size > 20.0);
            assert!(max_width.is_some_and(|w| w > 90.0));
        }
        other => panic!("expected Text, got {other:?}"),
    }
}

#[test]
fn freehand_bottom_right_handle_scales_stroke_points() {
    let mut fsm = AnnotationFsm::new();
    fsm.set_tool(AnnotationTool::Pen);
    fsm.pointer_down(AnnotationPoint::new(20.0, 20.0));
    fsm.pointer_move(AnnotationPoint::new(60.0, 40.0));
    fsm.pointer_up();
    fsm.set_tool(AnnotationTool::Select);
    let id = fsm.items[0].id;
    fsm.selected_id = Some(id);
    let rect = fsm.items[0]
        .freehand_bounding_rect()
        .expect("freehand bounds");
    let before = match &fsm.items[0].kind {
        AnnotationKind::Freehand { points, .. } => points.clone(),
        other => panic!("expected Freehand, got {other:?}"),
    };
    fsm.pointer_down(AnnotationPoint::new(
        rect.x + rect.width,
        rect.y + rect.height,
    ));
    fsm.pointer_move(AnnotationPoint::new(
        rect.x + rect.width + 30.0,
        rect.y + rect.height + 20.0,
    ));
    fsm.pointer_up();
    match &fsm.items[0].kind {
        AnnotationKind::Freehand { points, .. } => {
            assert_eq!(points.len(), before.len());
            assert!(
                points
                    .iter()
                    .zip(before.iter())
                    .any(|(a, b)| { (a.x - b.x).abs() > 0.5 || (a.y - b.y).abs() > 0.5 })
            );
        }
        other => panic!("expected Freehand, got {other:?}"),
    }
}

#[test]
fn nudge_selected_translates_and_undo_restores_origin() {
    let mut fsm = AnnotationFsm::new();
    let id = commit_text(&mut fsm, "Nudge", 20.0, None);
    assert!(fsm.nudge_selected(5.0, -3.0));
    match fsm.items.iter().find(|it| it.id == id).map(|it| &it.kind) {
        Some(AnnotationKind::Text { pos, .. }) => {
            assert!((pos.x - 45.0).abs() < 0.01 && (pos.y - 47.0).abs() < 0.01);
        }
        other => panic!("expected Text, got {other:?}"),
    }
    assert!(fsm.undo());
    match fsm.items.iter().find(|it| it.id == id).map(|it| &it.kind) {
        Some(AnnotationKind::Text { pos, .. }) => {
            assert!((pos.x - 40.0).abs() < 0.01 && (pos.y - 50.0).abs() < 0.01);
        }
        other => panic!("expected Text, got {other:?}"),
    }
}
