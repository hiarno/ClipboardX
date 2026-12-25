//! Seeded interrupt-matrix fuzz covering annotation and screenshot FSM invariants.

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    AnnotationTool, ResizeHandle, ScreenshotAction, SelectionRect,
};
use cbx_shell_fsm::{
    ANNOTATION_FONT_MAX, ANNOTATION_FONT_MIN, ANNOTATION_STROKE_MAX, ANNOTATION_STROKE_MIN,
    AnnotationFsm, NudgeDirection, ScreenshotFsm, ScreenshotInput, ScreenshotState,
};

const ANNOTATION_SEEDS: [u64; 5] = [
    0xC0FF_EE01_D15C_AFE1,
    0xA11C_E5EE_D000_0002,
    0x5EED_F00D_1234_5678,
    0xDEAD_BEEF_CAFE_BABE,
    0x1357_9BDF_2468_ACE0,
];
const ANNOTATION_STEPS: usize = 600;
const SCREENSHOT_SEED: u64 = 0x51C0_FFEE_5C4E_0001;
const SCREENSHOT_STEPS: usize = 2_000;
const DISPLAY_SCALES: [f32; 6] = [0.2, 0.25, 1.0, 1.5, 2.0, 3.0];
const ROUNDTRIP_SCALES: [f32; 4] = [1.0, 1.5, 2.0, 3.0];
const INITIAL_WIDTHS: [f32; 4] = [2.0, 5.0, 12.0, 20.0];
const CANVAS_SIZES: [Option<(f32, f32)>; 4] = [
    None,
    Some((120.0, 80.0)),
    Some((400.0, 300.0)),
    Some((1920.0, 1080.0)),
];
const ALL_TOOLS: [AnnotationTool; 14] = [
    AnnotationTool::Select,
    AnnotationTool::Rect,
    AnnotationTool::Ellipse,
    AnnotationTool::Arrow,
    AnnotationTool::NumberedArrow,
    AnnotationTool::Pen,
    AnnotationTool::Highlighter,
    AnnotationTool::Mosaic,
    AnnotationTool::MosaicBrush,
    AnnotationTool::Blur,
    AnnotationTool::Text,
    AnnotationTool::Eraser,
    AnnotationTool::CounterBubble,
    AnnotationTool::Spotlight,
];
const WIDTH_TOOLS: [AnnotationTool; 10] = [
    AnnotationTool::Rect,
    AnnotationTool::Ellipse,
    AnnotationTool::Arrow,
    AnnotationTool::NumberedArrow,
    AnnotationTool::Pen,
    AnnotationTool::Highlighter,
    AnnotationTool::Mosaic,
    AnnotationTool::MosaicBrush,
    AnnotationTool::Blur,
    AnnotationTool::CounterBubble,
];
const PRIMARY_BOUNDS: (i32, i32, i32, i32) = (0, 0, 1920, 1080);
const SECONDARY_BOUNDS: (i32, i32, i32, i32) = (-1920, -240, 0, 840);

/// Minimal deterministic xorshift64 PRNG with zero external dependencies.
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        Self {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_usize(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u64() as usize) % n
        }
    }

    fn next_bool(&mut self) -> bool {
        self.next_u64() & 1 == 1
    }

    fn next_f32_range(&mut self, lo: f32, hi: f32) -> f32 {
        let unit = (self.next_u64() >> 40) as f32 / ((1u32 << 24) as f32);
        lo + (hi - lo) * unit
    }

    fn next_i32_range(&mut self, lo: i32, hi: i32) -> i32 {
        if hi <= lo {
            lo
        } else {
            let span = (hi - lo) as u32;
            lo + (self.next_u64() as u32 % span) as i32
        }
    }
}

fn assert_finite(seed: u64, step: usize, log: &[String], label: &str, value: f32) {
    assert!(
        value.is_finite(),
        "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail={label} is not finite: {value}"
    );
}

fn assert_non_negative_dim(seed: u64, step: usize, log: &[String], label: &str, value: f32) {
    assert_finite(seed, step, log, label, value);
    assert!(
        value >= 0.0,
        "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail={label} has negative dimension {value}"
    );
}

fn assert_point(seed: u64, step: usize, log: &[String], label: &str, p: AnnotationPoint) {
    assert_finite(seed, step, log, &format!("{label}.x"), p.x);
    assert_finite(seed, step, log, &format!("{label}.y"), p.y);
}

fn assert_rect(seed: u64, step: usize, log: &[String], label: &str, rect: AnnotationRect) {
    assert_finite(seed, step, log, &format!("{label}.x"), rect.x);
    assert_finite(seed, step, log, &format!("{label}.y"), rect.y);
    assert_finite(seed, step, log, &format!("{label}.width"), rect.width);
    assert_finite(seed, step, log, &format!("{label}.height"), rect.height);
    assert_non_negative_dim(seed, step, log, &format!("{label}.width"), rect.width);
    assert_non_negative_dim(seed, step, log, &format!("{label}.height"), rect.height);
}

fn assert_item_geometry(seed: u64, step: usize, log: &[String], item: &AnnotationItem) {
    match &item.kind {
        AnnotationKind::Rect {
            rect, stroke_width, ..
        }
        | AnnotationKind::Ellipse {
            rect, stroke_width, ..
        } => {
            assert_rect(seed, step, log, "rect", *rect);
            assert_finite(seed, step, log, "stroke_width", *stroke_width);
        }
        AnnotationKind::Arrow {
            start,
            end,
            stroke_width,
            ..
        } => {
            assert_point(seed, step, log, "arrow.start", *start);
            assert_point(seed, step, log, "arrow.end", *end);
            assert_finite(seed, step, log, "arrow.stroke_width", *stroke_width);
        }
        AnnotationKind::NumberedArrow {
            start,
            end,
            stroke_width,
            badge_radius,
            ..
        } => {
            assert_point(seed, step, log, "numbered.start", *start);
            assert_point(seed, step, log, "numbered.end", *end);
            assert_finite(seed, step, log, "numbered.stroke_width", *stroke_width);
            assert_finite(seed, step, log, "numbered.badge_radius", *badge_radius);
        }
        AnnotationKind::Freehand {
            points,
            stroke_width,
            ..
        }
        | AnnotationKind::MosaicStroke {
            points,
            stroke_width,
            ..
        }
        | AnnotationKind::EraserStroke {
            points,
            stroke_width,
        } => {
            for (i, p) in points.iter().enumerate() {
                assert_point(seed, step, log, &format!("stroke[{i}]"), *p);
            }
            assert_finite(seed, step, log, "stroke.stroke_width", *stroke_width);
        }
        AnnotationKind::Mosaic { rect, .. }
        | AnnotationKind::Blur { rect, .. }
        | AnnotationKind::Spotlight { rect, .. } => {
            assert_rect(seed, step, log, "effect.rect", *rect);
        }
        AnnotationKind::Text {
            pos,
            font_size,
            max_width,
            ..
        } => {
            assert_point(seed, step, log, "text.pos", *pos);
            assert_finite(seed, step, log, "text.font_size", *font_size);
            if let Some(w) = max_width {
                assert_finite(seed, step, log, "text.max_width", *w);
            }
        }
        AnnotationKind::CounterBubble { pos, radius, .. } => {
            assert_point(seed, step, log, "bubble.pos", *pos);
            assert_finite(seed, step, log, "bubble.radius", *radius);
        }
    }
}

fn assert_annotation_invariants(fsm: &AnnotationFsm, seed: u64, step: usize, log: &[String]) {
    if let Some(id) = fsm.selected_id {
        assert!(
            fsm.items.iter().any(|it| it.id == id),
            "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=selected_id {id} is missing from items"
        );
    }
    assert!(
        fsm.stroke_width.is_finite()
            && fsm.stroke_width >= ANNOTATION_STROKE_MIN
            && fsm.stroke_width <= ANNOTATION_STROKE_MAX,
        "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=stroke_width {} outside {ANNOTATION_STROKE_MIN}..={ANNOTATION_STROKE_MAX}",
        fsm.stroke_width
    );
    assert!(
        fsm.font_size.is_finite()
            && fsm.font_size >= ANNOTATION_FONT_MIN
            && fsm.font_size <= ANNOTATION_FONT_MAX,
        "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=font_size {} outside {ANNOTATION_FONT_MIN}..={ANNOTATION_FONT_MAX}",
        fsm.font_size
    );
    for item in &fsm.items {
        assert_item_geometry(seed, step, log, item);
    }
    if let Some(draft) = &fsm.draft {
        assert_item_geometry(seed, step, log, draft);
    }
}

fn random_point(rng: &mut XorShift64, canvas: Option<(f32, f32)>) -> AnnotationPoint {
    let (w, h) = canvas.unwrap_or((640.0, 480.0));
    AnnotationPoint::new(
        rng.next_f32_range(-20.0, w + 20.0),
        rng.next_f32_range(-20.0, h + 20.0),
    )
}

fn draw_width_tool(fsm: &mut AnnotationFsm, tool: AnnotationTool) {
    fsm.set_tool(tool);
    match tool {
        AnnotationTool::CounterBubble => {
            fsm.pointer_down(AnnotationPoint::new(40.0, 40.0));
        }
        AnnotationTool::Pen | AnnotationTool::Highlighter | AnnotationTool::MosaicBrush => {
            fsm.pointer_down(AnnotationPoint::new(12.0, 16.0));
            fsm.pointer_move(AnnotationPoint::new(48.0, 28.0));
            fsm.pointer_move(AnnotationPoint::new(90.0, 44.0));
            fsm.pointer_up();
        }
        AnnotationTool::Arrow | AnnotationTool::NumberedArrow => {
            fsm.pointer_down(AnnotationPoint::new(16.0, 20.0));
            fsm.pointer_move(AnnotationPoint::new(120.0, 70.0));
            fsm.pointer_up();
        }
        _ => {
            fsm.pointer_down(AnnotationPoint::new(10.0, 10.0));
            fsm.pointer_move(AnnotationPoint::new(110.0, 80.0));
            fsm.pointer_up();
        }
    }
}

fn expected_roundtrip_width(tool: AnnotationTool, requested: f32, display_scale: f32) -> f32 {
    let w = requested.clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX);
    match tool {
        AnnotationTool::Rect
        | AnnotationTool::Ellipse
        | AnnotationTool::Arrow
        | AnnotationTool::NumberedArrow
        | AnnotationTool::Pen => w,
        AnnotationTool::Highlighter => {
            let stored = (w * 3.0).clamp(8.0, 72.0);
            (stored / 3.0).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        }
        AnnotationTool::Mosaic => {
            let block = (w.round() as u32 * 3).clamp(6, 40);
            (block as f32 / 3.0).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        }
        AnnotationTool::MosaicBrush => {
            let stored = (w * 5.0).clamp(14.0, 64.0);
            (stored / 5.0).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        }
        AnnotationTool::Blur => {
            let radius = (w.round() as u32 * 2).clamp(3, 24);
            (radius as f32 / 2.0).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        }
        AnnotationTool::CounterBubble => {
            let s = if display_scale.is_finite() {
                display_scale.clamp(1.0, 4.0)
            } else {
                1.0
            };
            let radius = cbx_model::counter_bubble_radius(w, display_scale);
            ((radius / s - 7.5) / 0.85).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        }
        _ => w,
    }
}

fn tool_effective_max(tool: AnnotationTool, display_scale: f32) -> f32 {
    expected_roundtrip_width(tool, ANNOTATION_STROKE_MAX, display_scale)
}

fn roundtrip_tolerance(tool: AnnotationTool) -> f32 {
    match tool {
        AnnotationTool::Mosaic | AnnotationTool::Blur => 1.0,
        _ => 0.1,
    }
}

fn apply_annotation_action(fsm: &mut AnnotationFsm, rng: &mut XorShift64, log: &mut Vec<String>) {
    match rng.next_usize(20) {
        0 => {
            let scale = DISPLAY_SCALES[rng.next_usize(DISPLAY_SCALES.len())];
            fsm.display_scale = scale;
            log.push(format!("display_scale={scale}"));
        }
        1 => {
            let canvas = CANVAS_SIZES[rng.next_usize(CANVAS_SIZES.len())];
            fsm.canvas_size = canvas;
            log.push(format!("canvas_size={canvas:?}"));
        }
        2 => {
            let tool = ALL_TOOLS[rng.next_usize(ALL_TOOLS.len())];
            fsm.set_tool(tool);
            log.push(format!("set_tool={tool:?}"));
        }
        3 => {
            let pos = random_point(rng, fsm.canvas_size);
            fsm.pointer_down(pos);
            log.push(format!("pointer_down=({:.2},{:.2})", pos.x, pos.y));
        }
        4 => {
            let pos = random_point(rng, fsm.canvas_size);
            let shift = rng.next_bool();
            fsm.pointer_move_with_modifiers(pos, shift);
            log.push(format!(
                "pointer_move=({:.2},{:.2}) shift={shift}",
                pos.x, pos.y
            ));
        }
        5 => {
            fsm.pointer_up();
            log.push("pointer_up".to_owned());
        }
        6 => {
            let had = fsm.cancel_draft();
            log.push(format!("cancel_draft={had}"));
        }
        7 => {
            let ok = fsm.undo();
            log.push(format!("undo={ok}"));
        }
        8 => {
            let ok = fsm.redo();
            log.push(format!("redo={ok}"));
        }
        9 => {
            let ok = fsm.delete_selected();
            log.push(format!("delete_selected={ok}"));
        }
        10 => {
            let delta = if rng.next_bool() { 1.0 } else { -1.0 };
            let font_step = 2.0 * fsm.display_scale;
            let ok = fsm.adjust_size_with_selection(delta, font_step);
            log.push(format!(
                "adjust_size delta={delta} font_step={font_step} -> {ok}"
            ));
        }
        11 => {
            let color = AnnotationColor::PALETTE[rng.next_usize(AnnotationColor::PALETTE.len())];
            fsm.set_color(color);
            log.push(format!("set_color={color:?}"));
        }
        12 => {
            let enabled = rng.next_bool();
            fsm.set_glow_enabled(enabled);
            log.push(format!("set_glow_enabled={enabled}"));
        }
        13 => {
            let color = AnnotationColor::PALETTE[rng.next_usize(AnnotationColor::PALETTE.len())];
            let ok = fsm.update_selected_color(color);
            log.push(format!("update_selected_color={ok}"));
        }
        14 => {
            let ok = fsm.update_selected_glow();
            log.push(format!("update_selected_glow={ok}"));
        }
        15 => {
            apply_text_interrupt_sequence(fsm, rng, log);
        }
        16 => {
            let dx = rng.next_f32_range(-12.0, 12.0);
            let dy = rng.next_f32_range(-12.0, 12.0);
            fsm.translate_all_items(dx, dy);
            log.push(format!("translate_all=({dx:.2},{dy:.2})"));
        }
        17 => {
            let pos = random_point(rng, fsm.canvas_size);
            let hit = fsm.hit_test_item(pos);
            log.push(format!("hit_test_item={hit:?}"));
        }
        18 => {
            let pos = random_point(rng, fsm.canvas_size);
            let hit = fsm.hit_test_text_item(pos);
            log.push(format!("hit_test_text_item={hit:?}"));
        }
        _ => {
            fsm.reset_for_new_selection();
            log.push("reset_for_new_selection".to_owned());
        }
    }
}

fn apply_text_interrupt_sequence(
    fsm: &mut AnnotationFsm,
    rng: &mut XorShift64,
    log: &mut Vec<String>,
) {
    let existing = fsm
        .items
        .iter()
        .find_map(|it| matches!(it.kind, AnnotationKind::Text { .. }).then_some(it.id));
    let id = if let Some(id) = existing {
        id
    } else {
        fsm.set_tool(AnnotationTool::Text);
        let pos = random_point(rng, fsm.canvas_size);
        fsm.pointer_down(pos);
        match fsm.selected_id {
            Some(id) => id,
            None => {
                log.push("text_sequence_skipped".to_owned());
                return;
            }
        }
    };
    fsm.snapshot_undo();
    let text = if rng.next_bool() {
        String::new()
    } else {
        format!("fuzz-{}", rng.next_usize(1000))
    };
    let _ = fsm.update_text_by_id(id, text.clone());
    let color = AnnotationColor::PALETTE[rng.next_usize(AnnotationColor::PALETTE.len())];
    let fs = rng.next_f32_range(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
    let _ = fsm.update_text_style_by_id(id, color, fs);
    let pos = random_point(rng, fsm.canvas_size);
    let max_width = if rng.next_bool() {
        Some(rng.next_f32_range(24.0, 240.0))
    } else {
        None
    };
    let _ = fsm.set_text_layout_by_id(id, pos, max_width);
    let finalized = fsm.finalize_empty_text(id);
    log.push(format!(
        "text_seq id={id} text={text:?} fs={fs:.2} finalized={finalized}"
    ));
}

#[test]
fn interrupt_matrix_annotation_fsm_seeded_fuzz_preserves_invariants() {
    for seed in ANNOTATION_SEEDS {
        let mut rng = XorShift64::new(seed);
        let mut fsm = AnnotationFsm::new();
        let mut log = Vec::with_capacity(ANNOTATION_STEPS);
        assert_annotation_invariants(&fsm, seed, 0, &log);
        for step in 1..=ANNOTATION_STEPS {
            apply_annotation_action(&mut fsm, &mut rng, &mut log);
            assert_annotation_invariants(&fsm, seed, step, &log);
        }
    }
}

#[test]
fn interrupt_matrix_all_tools_stroke_width_roundtrip_across_scales() {
    for tool in WIDTH_TOOLS {
        for display_scale in ROUNDTRIP_SCALES {
            for initial in INITIAL_WIDTHS {
                let mut fsm = AnnotationFsm::new();
                fsm.display_scale = display_scale;
                fsm.set_tool(tool);
                fsm.set_stroke_width(initial);
                draw_width_tool(&mut fsm, tool);
                let Some(reported) = fsm.selected_item_stroke_width() else {
                    panic!(
                        "tool {tool:?} scale {display_scale} width {initial} produced no selected stroke width"
                    );
                };
                let expected = expected_roundtrip_width(tool, initial, display_scale);
                let tol = roundtrip_tolerance(tool);
                assert!(
                    (reported - expected).abs() <= tol,
                    "roundtrip mismatch tool={tool:?} scale={display_scale} initial={initial} reported={reported} expected={expected} tol={tol}"
                );

                let before = reported;
                let max_w = tool_effective_max(tool, display_scale);
                let stepped = fsm.adjust_size_with_selection(1.0, 2.0 * display_scale);
                let Some(after) = fsm.selected_item_stroke_width() else {
                    panic!(
                        "tool {tool:?} scale {display_scale} width {initial} lost selection after +1 step"
                    );
                };
                if before + 0.05 < max_w {
                    assert!(
                        after > before + 0.01,
                        "non-monotonic +1 step tool={tool:?} scale={display_scale} initial={initial} before={before} after={after} max={max_w} stepped={stepped}"
                    );
                    assert!(
                        after <= max_w + tol,
                        "step jumped past tool max tool={tool:?} scale={display_scale} after={after} max={max_w}"
                    );
                    assert!(
                        after < ANNOTATION_STROKE_MAX - 0.05
                            || max_w >= ANNOTATION_STROKE_MAX - 0.05,
                        "abnormal jump to global stroke max tool={tool:?} scale={display_scale} before={before} after={after} max={max_w}"
                    );
                } else {
                    assert!(
                        after + 0.01 >= before,
                        "capped width decreased tool={tool:?} before={before} after={after}"
                    );
                    assert!(
                        (after - max_w).abs() <= tol.max(0.15),
                        "capped width left effective max tool={tool:?} after={after} max={max_w}"
                    );
                }
            }
        }
    }
}

fn random_screen_point(rng: &mut XorShift64, bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    (
        rng.next_i32_range(bounds.0 - 40, bounds.2 + 40),
        rng.next_i32_range(bounds.1 - 40, bounds.3 + 40),
    )
}

fn random_snap_rect(rng: &mut XorShift64, bounds: (i32, i32, i32, i32)) -> (i32, i32, i32, i32) {
    let l = rng.next_i32_range(bounds.0, bounds.2.saturating_sub(8).max(bounds.0 + 1));
    let t = rng.next_i32_range(bounds.1, bounds.3.saturating_sub(8).max(bounds.1 + 1));
    let r = rng.next_i32_range(l + 4, bounds.2.max(l + 5));
    let b = rng.next_i32_range(t + 4, bounds.3.max(t + 5));
    (l, t, r.min(bounds.2), b.min(bounds.3))
}

fn random_screenshot_input(rng: &mut XorShift64, bounds: (i32, i32, i32, i32)) -> ScreenshotInput {
    match rng.next_usize(14) {
        0 => ScreenshotInput::StartSession {
            display_bounds: if rng.next_bool() {
                PRIMARY_BOUNDS
            } else {
                SECONDARY_BOUNDS
            },
        },
        1 => ScreenshotInput::PointerMove {
            pos: random_screen_point(rng, bounds),
            snapped_window: rng.next_bool().then(|| random_snap_rect(rng, bounds)),
            shift_held: rng.next_bool(),
        },
        2 => ScreenshotInput::PointerDown {
            pos: random_screen_point(rng, bounds),
            hit_handle: None,
            shift_held: rng.next_bool(),
        },
        3 => ScreenshotInput::PointerDown {
            pos: random_screen_point(rng, bounds),
            hit_handle: Some(ResizeHandle::ALL[rng.next_usize(ResizeHandle::ALL.len())]),
            shift_held: rng.next_bool(),
        },
        4 => ScreenshotInput::PointerUp {
            pos: random_screen_point(rng, bounds),
            shift_held: rng.next_bool(),
        },
        5 => ScreenshotInput::DoubleClick {
            pos: random_screen_point(rng, bounds),
        },
        6 => ScreenshotInput::ArrowNudge {
            direction: nudge_dir(rng),
            shift_held: false,
        },
        7 => ScreenshotInput::ArrowNudge {
            direction: nudge_dir(rng),
            shift_held: true,
        },
        8 => ScreenshotInput::FineEdgeNudge {
            direction: nudge_dir(rng),
            step_px: rng.next_i32_range(1, 8),
        },
        9 => ScreenshotInput::FastMoveNudge {
            direction: nudge_dir(rng),
            step_px: rng.next_i32_range(1, 16),
        },
        10 => ScreenshotInput::SetHoverSnapOverride(
            rng.next_bool().then(|| random_snap_rect(rng, bounds)),
        ),
        11 => ScreenshotInput::CommitAction(match rng.next_usize(5) {
            0 => ScreenshotAction::Copy,
            1 => ScreenshotAction::Pin,
            2 => ScreenshotAction::Ocr,
            3 => ScreenshotAction::Save,
            _ => ScreenshotAction::Cancel,
        }),
        12 => ScreenshotInput::EscapePressed,
        _ => ScreenshotInput::PointerMove {
            pos: random_screen_point(rng, bounds),
            snapped_window: None,
            shift_held: rng.next_bool(),
        },
    }
}

fn nudge_dir(rng: &mut XorShift64) -> NudgeDirection {
    match rng.next_usize(4) {
        0 => NudgeDirection::Up,
        1 => NudgeDirection::Down,
        2 => NudgeDirection::Left,
        _ => NudgeDirection::Right,
    }
}

fn selection_positive(sel: SelectionRect) -> bool {
    sel.width > 0 && sel.height > 0
}

fn assert_screenshot_invariants(fsm: &ScreenshotFsm, seed: u64, step: usize, log: &[String]) {
    let bounds = fsm.display_bounds();
    match fsm.state() {
        ScreenshotState::Idle => {}
        ScreenshotState::HoverSnap { snapped_rect } => {
            if let Some(sel) = snapped_rect {
                assert!(
                    selection_positive(sel),
                    "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=HoverSnap snapped_rect is empty"
                );
            }
        }
        ScreenshotState::DraggingNew { selection, .. } => {
            if selection.width == 0 && selection.height == 0 {
                // Zero-size drag start is legal until the pointer moves.
            } else if selection.width == 0 || selection.height == 0 {
                // One-dimensional drag preview can occur before release.
            } else {
                assert!(
                    selection_positive(selection),
                    "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=DraggingNew selection is not positive"
                );
            }
        }
        ScreenshotState::Selected { selection, .. } => {
            assert!(
                selection_positive(selection),
                "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=Selected selection is not positive: {selection:?}"
            );
        }
    }
    if let Some(sel) = fsm.active_selection() {
        assert!(
            selection_positive(sel),
            "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=active_selection is not positive: {sel:?}"
        );
        if bounds.2 > bounds.0 && bounds.3 > bounds.1 {
            let clamped = sel.clamp_to_bounds(bounds);
            assert_eq!(
                clamped, sel,
                "interrupt-matrix fuzz failed: seed={seed:#x} step={step} action_log={log:?} detail=selection {sel:?} escaped display bounds {bounds:?}"
            );
        }
    }
}

#[test]
fn interrupt_matrix_screenshot_fsm_seeded_fuzz_preserves_invariants() {
    let seed = SCREENSHOT_SEED;
    let mut rng = XorShift64::new(seed);
    let mut fsm = ScreenshotFsm::new();
    let mut log = Vec::with_capacity(SCREENSHOT_STEPS);
    let mut bounds = PRIMARY_BOUNDS;
    fsm.transition(ScreenshotInput::StartSession {
        display_bounds: bounds,
    });
    log.push(format!("StartSession {bounds:?}"));
    assert_screenshot_invariants(&fsm, seed, 0, &log);

    for step in 1..=SCREENSHOT_STEPS {
        if rng.next_usize(40) == 0 {
            bounds = if rng.next_bool() {
                PRIMARY_BOUNDS
            } else {
                SECONDARY_BOUNDS
            };
            let input = ScreenshotInput::StartSession {
                display_bounds: bounds,
            };
            fsm.transition(input);
            log.push(format!("{input:?}"));
        } else {
            if matches!(fsm.state(), ScreenshotState::Idle) {
                bounds = if rng.next_bool() {
                    PRIMARY_BOUNDS
                } else {
                    SECONDARY_BOUNDS
                };
                fsm.transition(ScreenshotInput::StartSession {
                    display_bounds: bounds,
                });
                log.push(format!("re-StartSession {bounds:?}"));
            }
            let input = random_screenshot_input(&mut rng, bounds);
            if let ScreenshotInput::StartSession { display_bounds } = input {
                bounds = display_bounds;
            }
            fsm.transition(input);
            log.push(format!("{input:?}"));
        }
        assert_screenshot_invariants(&fsm, seed, step, &log);
    }
}
