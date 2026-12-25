//! Pure GPU vector annotation overlay rendered via GPUI `PathBuilder` + `window.paint_path`.
//!
//! Splits the annotation stack into a minimal CPU raster prefix (only needed when pixel-destructive
//! marks sit above later items) and a GPU-drawn vector tail so drawing/dragging rectangles, ellipses,
//! arrows, freehand strokes, highlighters, counter bubbles, committed text, selection handles, and
//! dashed drag guides update at native display refresh rate with zero extra texture upload.

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    clamp_badge_center_to_canvas, numbered_arrow_badge_center, step_badge_font_size,
};
use cbx_ui_primitives::ui_font_family;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, FontWeight, LineCap, LineJoin, PathBuilder, PathStyle, Pixels, Point, Rgba,
    StrokeOptions, Window, div, point, px, rgb, rgba,
};

const ELLIPSE_KAPPA: f32 = 0.552_284_8;

#[derive(Clone, Copy)]
struct CanvasXform {
    ox: f32,
    oy: f32,
    scale_x: f32,
    scale_y: f32,
    stroke_scale: f32,
    canvas_w_phys: f32,
    canvas_h_phys: f32,
}

/// Accepts finite vector scales at or above `0.05`, including 4x/5x sticker zoom (`0.25`/`0.20`).
pub(crate) fn sanitize_vector_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale >= 0.05 {
        scale
    } else {
        1.0
    }
}

/// Maps a physical annotation point into local overlay coordinates with independent axis scales.
pub(crate) fn map_point_local(
    ox: f32,
    oy: f32,
    scale_x: f32,
    scale_y: f32,
    p: AnnotationPoint,
) -> (f32, f32) {
    (ox + p.x / scale_x, oy + p.y / scale_y)
}

/// Returns `true` when `item` can be rendered directly on the GPU via GPUI vector paths without
/// CPU pixel compositing.
pub(crate) const fn annotation_supports_gpu_vector(item: &AnnotationItem) -> bool {
    matches!(
        item.kind,
        AnnotationKind::Rect { .. }
            | AnnotationKind::Ellipse { .. }
            | AnnotationKind::Arrow { .. }
            | AnnotationKind::NumberedArrow { .. }
            | AnnotationKind::Freehand { .. }
            | AnnotationKind::CounterBubble { .. }
            | AnnotationKind::Text { .. }
    )
}

/// Partition describing which annotations belong to the CPU raster prefix versus the GPU vector
/// overlay tail while preserving strict Z-order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct AnnotationLayerSplit {
    /// Number of leading items from `items` that must be rendered on the CPU raster layer.
    pub(crate) raster_prefix_len: usize,
    /// Whether the active `draft` must be rendered on the CPU raster layer.
    pub(crate) raster_includes_draft: bool,
    /// Whether `moving_id` targets an item inside the CPU raster prefix.
    pub(crate) raster_moving_active: bool,
    /// Whether at least one visible item/draft is rendered on the GPU vector overlay.
    pub(crate) has_vector_marks: bool,
}

/// Splits committed `items` and an optional active `draft` into CPU-raster and GPU-vector layers.
///
/// Any visible non-vector item (`Mosaic`, `MosaicStroke`, `Blur`, `Spotlight`, `EraserStroke`)
/// forces everything up to and including it into the raster prefix so strict Z-order
/// compositing (especially partial erasing and spotlight dimming) matches final export identically.
pub(crate) fn split_raster_and_vector_layers(
    items: &[AnnotationItem],
    draft: Option<&AnnotationItem>,
    moving_id: Option<u64>,
    hidden_id: Option<u64>,
) -> AnnotationLayerSplit {
    let visible_draft = draft.filter(|d| hidden_id != Some(d.id));
    if let Some(d) = visible_draft
        && !annotation_supports_gpu_vector(d)
    {
        let raster_moving_active = moving_id
            .is_some_and(|mid| hidden_id != Some(mid) && items.iter().any(|it| it.id == mid));
        return AnnotationLayerSplit {
            raster_prefix_len: items.len(),
            raster_includes_draft: true,
            raster_moving_active,
            has_vector_marks: false,
        };
    }

    let mut last_raster_idx: Option<usize> = None;
    for (idx, item) in items.iter().enumerate() {
        if hidden_id == Some(item.id) {
            continue;
        }
        if !annotation_supports_gpu_vector(item) {
            last_raster_idx = Some(idx);
        }
    }
    let raster_prefix_len = last_raster_idx.map_or(0, |idx| idx + 1);
    let raster_moving_active = moving_id.is_some_and(|mid| {
        hidden_id != Some(mid) && items[..raster_prefix_len].iter().any(|it| it.id == mid)
    });
    let has_tail_items = items[raster_prefix_len..]
        .iter()
        .any(|it| hidden_id != Some(it.id));
    let has_vector_draft = visible_draft.is_some_and(annotation_supports_gpu_vector);

    AnnotationLayerSplit {
        raster_prefix_len,
        raster_includes_draft: false,
        raster_moving_active,
        has_vector_marks: has_tail_items || has_vector_draft,
    }
}

/// Returns whether a dashed GPU guide rectangle should be painted for a raster rect draft.
fn draft_guide_rect(
    draft: Option<&AnnotationItem>,
    hidden_id: Option<u64>,
) -> Option<AnnotationRect> {
    let d = draft.filter(|it| hidden_id != Some(it.id))?;
    match d.kind {
        AnnotationKind::Mosaic { rect, .. }
        | AnnotationKind::Blur { rect, .. }
        | AnnotationKind::Spotlight { rect, .. } => Some(rect.normalized()),
        _ => None,
    }
}

/// Renders GPU-accelerated vector annotations, selection handles (for both raster and vector
/// items), badge numbers, and active raster-rect drag guides above `selection`.
pub(crate) fn render_vector_annotation_layer(
    sel_local: (f32, f32, f32, f32),
    scale: f32,
    items: &[AnnotationItem],
    draft: Option<&AnnotationItem>,
    moving_id: Option<u64>,
    selected_id: Option<u64>,
    hidden_id: Option<u64>,
) -> Option<AnyElement> {
    render_vector_annotation_layer_xy(
        sel_local,
        (scale, scale),
        items,
        draft,
        moving_id,
        selected_id,
        hidden_id,
    )
}

/// Same as [`render_vector_annotation_layer`] with independent `(scale_x, scale_y)` axes.
pub(crate) fn render_vector_annotation_layer_xy(
    sel_local: (f32, f32, f32, f32),
    (scale_x, scale_y): (f32, f32),
    items: &[AnnotationItem],
    draft: Option<&AnnotationItem>,
    moving_id: Option<u64>,
    selected_id: Option<u64>,
    hidden_id: Option<u64>,
) -> Option<AnyElement> {
    let split = split_raster_and_vector_layers(items, draft, moving_id, hidden_id);
    let selected_item = selected_id
        .filter(|sid| hidden_id != Some(*sid))
        .and_then(|sid| items.iter().find(|it| it.id == sid))
        .cloned();
    let guide_rect = draft_guide_rect(draft, hidden_id);

    if !split.has_vector_marks && selected_item.is_none() && guide_rect.is_none() {
        return None;
    }

    let sx_scale = sanitize_vector_scale(scale_x);
    let sy_scale = sanitize_vector_scale(scale_y);
    let stroke_scale = sx_scale.min(sy_scale);
    let (sx, sy, sw, sh) = sel_local;
    let canvas_w_phys = (sw * sx_scale).max(1.0);
    let canvas_h_phys = (sh * sy_scale).max(1.0);
    let mut vector_items: Vec<AnnotationItem> = if split.has_vector_marks {
        items[split.raster_prefix_len..]
            .iter()
            .filter(|it| hidden_id != Some(it.id))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    if let Some(d) = draft
        && hidden_id != Some(d.id)
        && annotation_supports_gpu_vector(d)
    {
        vector_items.push(d.clone());
    }

    let badge_labels = collect_badge_labels(
        &vector_items,
        sx_scale,
        sy_scale,
        stroke_scale,
        canvas_w_phys,
        canvas_h_phys,
    );
    let text_elements = collect_text_elements(&vector_items, sx_scale, sy_scale, stroke_scale);
    let paint_items = vector_items;
    let canvas_el = gpui_kit::canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let xf = CanvasXform {
                ox: f32::from(bounds.origin.x),
                oy: f32::from(bounds.origin.y),
                scale_x: sx_scale,
                scale_y: sy_scale,
                stroke_scale,
                canvas_w_phys,
                canvas_h_phys,
            };
            for item in &paint_items {
                paint_vector_item(window, xf, item);
            }
            if let Some(gr) = guide_rect {
                paint_dashed_rect(window, xf, gr, rgba(0x0A84_FFE8), 1.25, &[5.0, 3.0]);
            }
            if let Some(ref sel_it) = selected_item {
                paint_selection_handles(window, xf, sel_it);
            }
        },
    )
    .absolute()
    .inset_0();

    let mut layer = div()
        .id("screenshot-vector-layer")
        .absolute()
        .left(px(sx))
        .top(px(sy))
        .w(px(sw))
        .h(px(sh))
        .overflow_hidden()
        .child(canvas_el);
    for label in badge_labels {
        layer = layer.child(label);
    }
    for text_el in text_elements {
        layer = layer.child(text_el);
    }
    Some(layer.into_any_element())
}

fn color_to_rgba(c: AnnotationColor, alpha_override: Option<u8>) -> Rgba {
    let a = alpha_override.unwrap_or(c.a);
    let packed =
        (u32::from(c.r) << 24) | (u32::from(c.g) << 16) | (u32::from(c.b) << 8) | u32::from(a);
    rgba(packed)
}

fn pt_local(xf: CanvasXform, p: AnnotationPoint) -> Point<Pixels> {
    let (x, y) = map_point_local(xf.ox, xf.oy, xf.scale_x, xf.scale_y, p);
    point(px(x), px(y))
}

fn stroke_builder(width_logical: f32, cap: LineCap, join: LineJoin) -> PathBuilder {
    PathBuilder::stroke(px(width_logical.max(0.5))).with_style(PathStyle::Stroke(StrokeOptions {
        line_width: width_logical.max(0.5),
        line_cap: cap,
        line_join: join,
        miter_limit: 4.0,
    }))
}

fn push_rect_path(pb: &mut PathBuilder, xf: CanvasXform, rect: AnnotationRect) {
    let x0 = xf.ox + rect.x / xf.scale_x;
    let y0 = xf.oy + rect.y / xf.scale_y;
    let x1 = x0 + rect.width / xf.scale_x;
    let y1 = y0 + rect.height / xf.scale_y;
    pb.move_to(point(px(x0), px(y0)));
    pb.line_to(point(px(x1), px(y0)));
    pb.line_to(point(px(x1), px(y1)));
    pb.line_to(point(px(x0), px(y1)));
    pb.close();
}

fn push_ellipse_path(pb: &mut PathBuilder, xf: CanvasXform, rect: AnnotationRect) {
    let w = rect.width / xf.scale_x;
    let h = rect.height / xf.scale_y;
    let rx = w * 0.5;
    let ry = h * 0.5;
    let cx = xf.ox + rect.x / xf.scale_x + rx;
    let cy = xf.oy + rect.y / xf.scale_y + ry;
    let kx = rx * ELLIPSE_KAPPA;
    let ky = ry * ELLIPSE_KAPPA;
    pb.move_to(point(px(cx + rx), px(cy)));
    pb.cubic_bezier_to(
        point(px(cx), px(cy + ry)),
        point(px(cx + rx), px(cy + ky)),
        point(px(cx + kx), px(cy + ry)),
    );
    pb.cubic_bezier_to(
        point(px(cx - rx), px(cy)),
        point(px(cx - kx), px(cy + ry)),
        point(px(cx - rx), px(cy + ky)),
    );
    pb.cubic_bezier_to(
        point(px(cx), px(cy - ry)),
        point(px(cx - rx), px(cy - ky)),
        point(px(cx - kx), px(cy - ry)),
    );
    pb.cubic_bezier_to(
        point(px(cx + rx), px(cy)),
        point(px(cx + kx), px(cy - ry)),
        point(px(cx + rx), px(cy - ky)),
    );
    pb.close();
}

fn push_circle_path(pb: &mut PathBuilder, cx: f32, cy: f32, r: f32) {
    let k = r * ELLIPSE_KAPPA;
    pb.move_to(point(px(cx + r), px(cy)));
    pb.cubic_bezier_to(
        point(px(cx), px(cy + r)),
        point(px(cx + r), px(cy + k)),
        point(px(cx + k), px(cy + r)),
    );
    pb.cubic_bezier_to(
        point(px(cx - r), px(cy)),
        point(px(cx - k), px(cy + r)),
        point(px(cx - r), px(cy + k)),
    );
    pb.cubic_bezier_to(
        point(px(cx), px(cy - r)),
        point(px(cx - r), px(cy - k)),
        point(px(cx - k), px(cy - r)),
    );
    pb.cubic_bezier_to(
        point(px(cx + r), px(cy)),
        point(px(cx + k), px(cy - r)),
        point(px(cx + r), px(cy - k)),
    );
    pb.close();
}

fn paint_glow_layers(
    window: &mut Window,
    base_width_phys: f32,
    stroke_scale: f32,
    glow_color: Option<AnnotationColor>,
    subtle: bool,
    mut build_shape: impl FnMut(&mut PathBuilder),
) {
    let Some(gc) = glow_color else {
        return;
    };
    let spread = (0.75 + base_width_phys * 0.08).clamp(0.85, 1.8);
    // Match `annotation_raster.rs` diffused glow using fewer GPU layers for ultra-fast redraw.
    let layers: &[(f32, u8)] = if subtle {
        &[(6.0, 10), (3.0, 16)]
    } else {
        &[(12.0 * spread, 16), (6.5 * spread, 28), (2.5 * spread, 48)]
    };
    for &(extra, alpha) in layers {
        let mut pb = stroke_builder(
            (base_width_phys + extra) / stroke_scale,
            LineCap::Round,
            LineJoin::Round,
        );
        build_shape(&mut pb);
        if let Ok(path) = pb.build() {
            window.paint_path(path, color_to_rgba(gc, Some(alpha)));
        }
    }
}

fn paint_vector_item(window: &mut Window, xf: CanvasXform, item: &AnnotationItem) {
    let CanvasXform {
        stroke_scale,
        canvas_w_phys,
        canvas_h_phys,
        ..
    } = xf;
    match &item.kind {
        AnnotationKind::Rect {
            rect,
            color,
            stroke_width,
            glow_color,
        } => {
            let r = rect.normalized();
            if r.width < 0.5 || r.height < 0.5 {
                return;
            }
            let sw_phys = stroke_width.max(1.0);
            paint_glow_layers(window, sw_phys, stroke_scale, *glow_color, false, |pb| {
                push_rect_path(pb, xf, r);
            });
            let mut pb = stroke_builder(sw_phys / stroke_scale, LineCap::Butt, LineJoin::Round);
            push_rect_path(&mut pb, xf, r);
            if let Ok(path) = pb.build() {
                window.paint_path(path, color_to_rgba(*color, None));
            }
        }
        AnnotationKind::Ellipse {
            rect,
            color,
            stroke_width,
            glow_color,
        } => {
            let r = rect.normalized();
            if r.width < 0.5 || r.height < 0.5 {
                return;
            }
            let sw_phys = stroke_width.max(1.0);
            paint_glow_layers(window, sw_phys, stroke_scale, *glow_color, false, |pb| {
                push_ellipse_path(pb, xf, r);
            });
            let mut pb = stroke_builder(sw_phys / stroke_scale, LineCap::Butt, LineJoin::Round);
            push_ellipse_path(&mut pb, xf, r);
            if let Ok(path) = pb.build() {
                window.paint_path(path, color_to_rgba(*color, None));
            }
        }
        AnnotationKind::Arrow {
            start,
            end,
            color,
            stroke_width,
            tapered,
            glow_color,
        } => {
            paint_arrow(
                window,
                xf,
                ArrowSpec {
                    start: *start,
                    end: *end,
                    color: *color,
                    stroke_width: *stroke_width,
                    tapered: *tapered,
                    glow_color: *glow_color,
                },
            );
        }
        AnnotationKind::NumberedArrow {
            start,
            end,
            color,
            stroke_width,
            badge_radius,
            tapered,
            glow_color,
            ..
        } => {
            let rad = badge_radius.max(8.0);
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            if (dx * dx + dy * dy).sqrt() >= 1.0 {
                paint_arrow(
                    window,
                    xf,
                    ArrowSpec {
                        start: *start,
                        end: *end,
                        color: *color,
                        stroke_width: *stroke_width,
                        tapered: *tapered,
                        glow_color: *glow_color,
                    },
                );
            }
            let raw_center = numbered_arrow_badge_center(*start, *end, rad);
            let center =
                clamp_badge_center_to_canvas(raw_center, rad, canvas_w_phys, canvas_h_phys);
            paint_step_badge_circle(window, xf, center, *color, rad, *glow_color);
        }
        AnnotationKind::Freehand {
            points,
            color,
            stroke_width,
            highlighter,
            glow_color,
        } => {
            if points.is_empty() {
                return;
            }
            let sw_phys = stroke_width.max(1.0);
            let build_stroke = |pb: &mut PathBuilder| {
                pb.move_to(pt_local(xf, points[0]));
                if points.len() == 1 {
                    let p0 = points[0];
                    pb.line_to(pt_local(xf, AnnotationPoint::new(p0.x + 0.5, p0.y + 0.5)));
                } else {
                    for p in &points[1..] {
                        pb.line_to(pt_local(xf, *p));
                    }
                }
            };
            paint_glow_layers(
                window,
                sw_phys,
                stroke_scale,
                *glow_color,
                *highlighter,
                build_stroke,
            );
            let mut pb = stroke_builder(sw_phys / stroke_scale, LineCap::Round, LineJoin::Round);
            build_stroke(&mut pb);
            if let Ok(path) = pb.build() {
                let alpha = if *highlighter { Some(96) } else { None };
                window.paint_path(path, color_to_rgba(*color, alpha));
            }
        }
        AnnotationKind::CounterBubble {
            pos,
            color,
            radius,
            glow_color,
            ..
        } => {
            paint_step_badge_circle(window, xf, *pos, *color, radius.max(8.0), *glow_color);
        }
        AnnotationKind::Mosaic { .. }
        | AnnotationKind::MosaicStroke { .. }
        | AnnotationKind::Blur { .. }
        | AnnotationKind::Spotlight { .. }
        | AnnotationKind::EraserStroke { .. }
        | AnnotationKind::Text { .. } => {}
    }
}

fn paint_step_badge_circle(
    window: &mut Window,
    xf: CanvasXform,
    pos: AnnotationPoint,
    color: AnnotationColor,
    rad_phys: f32,
    glow_color: Option<AnnotationColor>,
) {
    let (cx, cy) = map_point_local(xf.ox, xf.oy, xf.scale_x, xf.scale_y, pos);
    let r = rad_phys / xf.stroke_scale;
    paint_glow_layers(window, 2.5, xf.stroke_scale, glow_color, false, |pb| {
        push_circle_path(pb, cx, cy, r);
    });
    let mut fill_pb = PathBuilder::fill();
    push_circle_path(&mut fill_pb, cx, cy, r);
    if let Ok(path) = fill_pb.build() {
        window.paint_path(path, color_to_rgba(color, None));
    }
    let contrast = if color == AnnotationColor::WHITE {
        AnnotationColor::BLACK
    } else {
        AnnotationColor::WHITE
    };
    let mut border_pb = stroke_builder(2.0 / xf.stroke_scale, LineCap::Butt, LineJoin::Round);
    push_circle_path(&mut border_pb, cx, cy, r);
    if let Ok(path) = border_pb.build() {
        window.paint_path(path, color_to_rgba(contrast, None));
    }
}

#[derive(Clone, Copy)]
struct ArrowSpec {
    start: AnnotationPoint,
    end: AnnotationPoint,
    color: AnnotationColor,
    stroke_width: f32,
    tapered: bool,
    glow_color: Option<AnnotationColor>,
}

fn paint_arrow(window: &mut Window, xf: CanvasXform, spec: ArrowSpec) {
    let stroke_scale = xf.stroke_scale;
    let ArrowSpec {
        start,
        end,
        color,
        stroke_width,
        tapered,
        glow_color,
    } = spec;
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let sw = stroke_width.max(1.5);
    let fill_color = color_to_rgba(color, None);

    if tapered {
        let px_v = -uy;
        let py_v = ux;
        let head_len = (sw * 5.2).clamp(14.0, 80.0).min(len * 0.48);
        let neck_half = (sw * 1.35).clamp(2.2, 16.0).min(len * 0.16);
        let start_half = (sw * 0.42).clamp(0.8, 4.0).min(neck_half * 0.5);
        let head_half = (head_len * 0.60).max(neck_half + 2.0).min(len * 0.42);
        let neck_x = end.x - ux * head_len;
        let neck_y = end.y - uy * head_len;
        let build_poly = |pb: &mut PathBuilder| {
            pb.move_to(pt_local(
                xf,
                AnnotationPoint::new(start.x + px_v * start_half, start.y + py_v * start_half),
            ));
            pb.line_to(pt_local(
                xf,
                AnnotationPoint::new(neck_x + px_v * neck_half, neck_y + py_v * neck_half),
            ));
            pb.line_to(pt_local(
                xf,
                AnnotationPoint::new(neck_x + px_v * head_half, neck_y + py_v * head_half),
            ));
            pb.line_to(pt_local(xf, end));
            pb.line_to(pt_local(
                xf,
                AnnotationPoint::new(neck_x - px_v * head_half, neck_y - py_v * head_half),
            ));
            pb.line_to(pt_local(
                xf,
                AnnotationPoint::new(neck_x - px_v * neck_half, neck_y - py_v * neck_half),
            ));
            pb.line_to(pt_local(
                xf,
                AnnotationPoint::new(start.x - px_v * start_half, start.y - py_v * start_half),
            ));
            pb.close();
        };
        paint_glow_layers(
            window,
            (sw * 0.5).max(1.25),
            stroke_scale,
            glow_color,
            false,
            build_poly,
        );
        let mut pb = PathBuilder::fill();
        build_poly(&mut pb);
        if let Ok(path) = pb.build() {
            window.paint_path(path, fill_color);
        }
        return;
    }

    let head_len = (sw * 4.0).clamp(10.0, 64.0).min(len * 0.65);
    let head_w = (head_len * 0.52).min(len * 0.45);
    let base_x = end.x - ux * head_len;
    let base_y = end.y - uy * head_len;
    let shaft_end_len = if len > head_len * 0.75 {
        head_len * 0.72
    } else {
        head_len
    };
    let shaft_end = AnnotationPoint::new(end.x - ux * shaft_end_len, end.y - uy * shaft_end_len);
    let perp_x = -uy * head_w;
    let perp_y = ux * head_w;

    let build_shaft = |pb: &mut PathBuilder| {
        pb.move_to(pt_local(xf, start));
        pb.line_to(pt_local(xf, shaft_end));
    };
    let build_head = |pb: &mut PathBuilder| {
        pb.move_to(pt_local(xf, end));
        pb.line_to(pt_local(
            xf,
            AnnotationPoint::new(base_x + perp_x, base_y + perp_y),
        ));
        pb.line_to(pt_local(
            xf,
            AnnotationPoint::new(base_x - perp_x, base_y - perp_y),
        ));
        pb.close();
    };
    paint_glow_layers(window, sw, stroke_scale, glow_color, false, build_shaft);
    paint_glow_layers(
        window,
        (sw * 0.7).max(1.5),
        stroke_scale,
        glow_color,
        false,
        build_head,
    );
    let mut shaft_pb = stroke_builder(sw / stroke_scale, LineCap::Round, LineJoin::Round);
    build_shaft(&mut shaft_pb);
    if let Ok(path) = shaft_pb.build() {
        window.paint_path(path, fill_color);
    }
    let mut head_pb = PathBuilder::fill();
    build_head(&mut head_pb);
    if let Ok(path) = head_pb.build() {
        window.paint_path(path, fill_color);
    }
}

fn paint_dashed_rect(
    window: &mut Window,
    xf: CanvasXform,
    rect: AnnotationRect,
    color: Rgba,
    width_logical: f32,
    dash_logical: &[f32],
) {
    let dashes: Vec<Pixels> = dash_logical.iter().map(|&d| px(d)).collect();
    let mut pb = stroke_builder(width_logical, LineCap::Butt, LineJoin::Miter).dash_array(&dashes);
    push_rect_path(&mut pb, xf, rect);
    if let Ok(path) = pb.build() {
        window.paint_path(path, color);
    }
}

fn paint_selection_handles(window: &mut Window, xf: CanvasXform, item: &AnnotationItem) {
    let white = rgba(0xFFFF_FFFF);
    let blue = rgba(0x0A84_FFFF);
    let dash_blue = rgba(0x0A84_FFC8);
    if let Some((start, end)) = item.arrow_endpoints() {
        for pt in [start, end] {
            let (cx, cy) = map_point_local(xf.ox, xf.oy, xf.scale_x, xf.scale_y, pt);
            let mut fill_pb = PathBuilder::fill();
            push_circle_path(&mut fill_pb, cx, cy, 5.0);
            if let Ok(path) = fill_pb.build() {
                window.paint_path(path, white);
            }
            let mut stroke_pb = stroke_builder(2.0, LineCap::Butt, LineJoin::Round);
            push_circle_path(&mut stroke_pb, cx, cy, 5.0);
            if let Ok(path) = stroke_pb.build() {
                window.paint_path(path, blue);
            }
        }
    } else if let Some(bounds) = item.text_bounding_rect() {
        let padded = AnnotationRect {
            x: (bounds.x - 4.0 * xf.scale_x).max(0.5),
            y: (bounds.y - 3.0 * xf.scale_y).max(0.5),
            width: bounds.width + 8.0 * xf.scale_x,
            height: bounds.height + 6.0 * xf.scale_y,
        };
        paint_dashed_rect(window, xf, padded, rgba(0x0A84_FFDC), 1.5, &[5.0, 3.0]);
        paint_box_handles(window, xf, bounds, true);
    } else if let Some(bounds) = item.freehand_bounding_rect() {
        paint_dashed_rect(window, xf, bounds, dash_blue, 1.25, &[5.0, 3.0]);
        paint_box_handles(window, xf, bounds, false);
    } else if let Some(bounds) = item.rect_bounds() {
        let b = AnnotationRect {
            x: bounds.x,
            y: bounds.y,
            width: bounds.width.max(1.0),
            height: bounds.height.max(1.0),
        };
        paint_dashed_rect(window, xf, b, dash_blue, 1.25, &[5.0, 3.0]);
        let mx = b.x + b.width * 0.5;
        let my = b.y + b.height * 0.5;
        let rx = b.x + b.width;
        let by = b.y + b.height;
        for (hx, hy) in [
            (b.x, b.y),
            (mx, b.y),
            (rx, b.y),
            (rx, my),
            (rx, by),
            (mx, by),
            (b.x, by),
            (b.x, my),
        ] {
            paint_handle_dot(window, xf, hx, hy, 4.5, white, blue);
        }
    }
}

fn paint_box_handles(
    window: &mut Window,
    xf: CanvasXform,
    bounds: AnnotationRect,
    include_sides: bool,
) {
    let white = rgba(0xFFFF_FFFF);
    let blue = rgba(0x0A84_FFFF);
    let rx = bounds.x + bounds.width;
    let by = bounds.y + bounds.height;
    let my = bounds.y + bounds.height * 0.5;
    for (hx, hy) in [
        (bounds.x, bounds.y),
        (rx, bounds.y),
        (rx, by),
        (bounds.x, by),
    ] {
        paint_handle_dot(window, xf, hx, hy, 4.5, white, blue);
    }
    if include_sides {
        paint_handle_dot(window, xf, bounds.x, my, 4.0, white, blue);
        paint_handle_dot(window, xf, rx, my, 4.0, white, blue);
    }
}

fn paint_handle_dot(
    window: &mut Window,
    xf: CanvasXform,
    hx: f32,
    hy: f32,
    radius: f32,
    white: Rgba,
    blue: Rgba,
) {
    let (cx, cy) = map_point_local(
        xf.ox,
        xf.oy,
        xf.scale_x,
        xf.scale_y,
        AnnotationPoint::new(hx, hy),
    );
    let mut fill_pb = PathBuilder::fill();
    push_circle_path(&mut fill_pb, cx, cy, radius);
    if let Ok(path) = fill_pb.build() {
        window.paint_path(path, white);
    }
    let mut stroke_pb = stroke_builder(1.75, LineCap::Butt, LineJoin::Round);
    push_circle_path(&mut stroke_pb, cx, cy, radius);
    if let Ok(path) = stroke_pb.build() {
        window.paint_path(path, blue);
    }
}

fn collect_badge_labels(
    items: &[AnnotationItem],
    scale_x: f32,
    scale_y: f32,
    stroke_scale: f32,
    canvas_w_phys: f32,
    canvas_h_phys: f32,
) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for item in items {
        let (center, number, color, rad_phys) = match item.kind {
            AnnotationKind::NumberedArrow {
                start,
                end,
                number,
                color,
                badge_radius,
                ..
            } => {
                let rad = badge_radius.max(8.0);
                let raw = numbered_arrow_badge_center(start, end, rad);
                (
                    clamp_badge_center_to_canvas(raw, rad, canvas_w_phys, canvas_h_phys),
                    number,
                    color,
                    rad,
                )
            }
            AnnotationKind::CounterBubble {
                pos,
                number,
                color,
                radius,
                ..
            } => (pos, number, color, radius.max(8.0)),
            _ => continue,
        };
        let rad = rad_phys / stroke_scale;
        let cx = center.x / scale_x;
        let cy = center.y / scale_y;
        let label = number.to_string();
        let font_px = step_badge_font_size(rad, label.len());
        let ink = if color == AnnotationColor::WHITE {
            rgba(0x0000_00FF)
        } else {
            rgba(0xFFFF_FFFF)
        };
        out.push(
            div()
                .absolute()
                .left(px(cx - rad))
                .top(px(cy - rad))
                .w(px(rad * 2.0))
                .h(px(rad * 2.0))
                .flex()
                .items_center()
                .justify_center()
                .font_family(ui_font_family())
                .text_size(px(font_px))
                .font_weight(FontWeight::BOLD)
                .text_color(ink)
                .child(label)
                .into_any_element(),
        );
    }
    out
}

fn collect_text_elements(
    items: &[AnnotationItem],
    scale_x: f32,
    scale_y: f32,
    stroke_scale: f32,
) -> Vec<AnyElement> {
    let mut out = Vec::new();
    for item in items {
        let AnnotationKind::Text {
            pos,
            text,
            color,
            font_size,
            max_width,
            ..
        } = &item.kind
        else {
            continue;
        };
        if text.is_empty() {
            continue;
        }
        let tx = pos.x / scale_x;
        let ty = pos.y / scale_y;
        let font_px = (font_size / stroke_scale).clamp(10.0, 144.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let wrap_w = max_width
            .filter(|w| w.is_finite() && *w > 0.0)
            .map(|w| w / scale_x);
        let mut col = div()
            .id(("screenshot-committed-text", item.id))
            .debug_selector({
                let id = item.id;
                move || format!("screenshot-committed-text-{id}")
            })
            .absolute()
            .left(px(tx))
            .top(px(ty))
            .when_some(wrap_w, |d, w| d.w(px(w)))
            .flex()
            .flex_col()
            .font_family(ui_font_family())
            .text_size(px(font_px))
            .line_height(px(line_px))
            .text_color(rgb(color.to_hex_u32()));
        for para in text.split('\n') {
            let line = if para.is_empty() { "\u{00A0}" } else { para };
            col = col.child(div().w_full().min_h(px(line_px)).child(line.to_owned()));
        }
        out.push(col.into_any_element());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rect(id: u64) -> AnnotationItem {
        AnnotationItem {
            id,
            kind: AnnotationKind::Rect {
                rect: AnnotationRect {
                    x: 10.0,
                    y: 10.0,
                    width: 40.0,
                    height: 30.0,
                },
                color: AnnotationColor::RED,
                stroke_width: 3.0,
                glow_color: None,
            },
        }
    }

    fn mk_mosaic(id: u64) -> AnnotationItem {
        AnnotationItem {
            id,
            kind: AnnotationKind::Mosaic {
                rect: AnnotationRect {
                    x: 20.0,
                    y: 20.0,
                    width: 40.0,
                    height: 30.0,
                },
                block_size: 10,
            },
        }
    }

    #[test]
    fn split_raster_and_vector_layers_preserves_strict_z_order() {
        let vectors = vec![mk_rect(1), mk_rect(2)];
        let s1 = split_raster_and_vector_layers(&vectors, None, None, None);
        assert_eq!(
            s1,
            AnnotationLayerSplit {
                raster_prefix_len: 0,
                raster_includes_draft: false,
                raster_moving_active: false,
                has_vector_marks: true,
            }
        );

        let mixed = vec![mk_rect(1), mk_mosaic(2), mk_rect(3)];
        let s2 = split_raster_and_vector_layers(&mixed, None, Some(3), None);
        assert_eq!(s2.raster_prefix_len, 2);
        assert!(!s2.raster_includes_draft);
        assert!(!s2.raster_moving_active);
        assert!(s2.has_vector_marks);

        let s3 = split_raster_and_vector_layers(&mixed, None, Some(2), None);
        assert!(s3.raster_moving_active);

        let mosaic_draft = mk_mosaic(9);
        let s4 = split_raster_and_vector_layers(&mixed, Some(&mosaic_draft), None, None);
        assert_eq!(s4.raster_prefix_len, 3);
        assert!(s4.raster_includes_draft);
        assert!(!s4.has_vector_marks);

        let text = AnnotationItem {
            id: 4,
            kind: AnnotationKind::Text {
                pos: AnnotationPoint::new(12.0, 16.0),
                text: "Hi".to_owned(),
                color: AnnotationColor::RED,
                font_size: 20.0,
                max_width: None,
            },
        };
        let text_only = vec![text.clone()];
        let s5 = split_raster_and_vector_layers(&text_only, None, None, None);
        assert_eq!(s5.raster_prefix_len, 0);
        assert!(s5.has_vector_marks);
        let text_under_mosaic = vec![text, mk_mosaic(5)];
        let s6 = split_raster_and_vector_layers(&text_under_mosaic, None, None, None);
        assert_eq!(s6.raster_prefix_len, 2);
        assert!(!s6.has_vector_marks);
    }

    #[test]
    fn sanitize_vector_scale_keeps_sticker_zoom_and_rejects_invalid() {
        assert_eq!(sanitize_vector_scale(0.25), 0.25);
        assert_eq!(sanitize_vector_scale(0.20), 0.20);
        assert_eq!(sanitize_vector_scale(0.0), 1.0);
        assert_eq!(sanitize_vector_scale(f32::NAN), 1.0);
    }

    #[test]
    fn independent_axis_scales_map_points_and_stroke_scale() {
        let p = AnnotationPoint::new(40.0, 30.0);
        let (x, y) = map_point_local(10.0, 20.0, 0.5, 0.25, p);
        assert!((x - 90.0).abs() < 0.01);
        assert!((y - 140.0).abs() < 0.01);
        let stroke_scale = 0.5_f32.min(0.25);
        assert!((stroke_scale - 0.25).abs() < 0.01);
        assert!((6.0 / stroke_scale - 24.0).abs() < 0.01);
        let canvas_w_phys = (200.0_f32 * 0.5).max(1.0);
        let canvas_h_phys = (120.0_f32 * 0.25).max(1.0);
        assert!((canvas_w_phys - 100.0).abs() < 0.01);
        assert!((canvas_h_phys - 30.0).abs() < 0.01);
    }
}
