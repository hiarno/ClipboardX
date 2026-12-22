//! Pure off-screen raster composition of [`cbx_model::AnnotationItem`] marks onto BGRA8 images.
//!
//! Composition order:
//! 1. Spotlight dims all pixels outside the spotlight rect(s).
//! 2. Mosaic and Blur irreversibly destroy underlying source pixels.
//! 3. `tiny-skia` renders vector shapes (`Rect`, `Ellipse`, `Arrow`, `NumberedArrow`, `Freehand`,
//!    `CounterBubble`) and `ab_glyph` rasterizes `Text` and step badge numerals.

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use cbx_model::{AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, Stroke, Transform,
};

static EMBEDDED_FONT_BYTES: &[u8] = include_bytes!("../../../../assets/fonts/Inter-Regular.ttf");

/// Composites `annotations` onto a BGRA8 image buffer without touching any GPU/UI window.
///
/// When `annotations` is empty, returns an exact copy of `src_bgra`. Out-of-bounds marks
/// are clipped safely and never panic.
pub fn composite_annotations_onto_bgra(
    width: u32,
    height: u32,
    src_bgra: &[u8],
    annotations: &[AnnotationItem],
) -> Vec<u8> {
    if annotations.is_empty() || width == 0 || height == 0 {
        return src_bgra.to_vec();
    }
    let Some(expected) = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return src_bgra.to_vec();
    };
    if src_bgra.len() < expected {
        return src_bgra.to_vec();
    }

    let mut out = src_bgra[..expected].to_vec();

    // Pass 1: Spotlight dims pixels outside every spotlight rect.
    apply_spotlights(width, height, &mut out, annotations);

    // Pass 2: Destructive Mosaic & Blur overwrite source pixels irreversibly.
    for item in annotations {
        match item.kind {
            AnnotationKind::Mosaic { rect, block_size } => {
                apply_mosaic_bgra(width, height, &mut out, rect, block_size.max(2));
            }
            AnnotationKind::Blur { rect, radius } => {
                apply_box_blur_bgra(width, height, &mut out, rect, radius.clamp(1, 24));
            }
            _ => {}
        }
    }

    // Pass 3: Vector marks via tiny-skia + glyph rasterization via ab_glyph.
    if let Some(mut pixmap) = bgra_to_premul_pixmap(width, height, &out) {
        let font = FontRef::try_from_slice(EMBEDDED_FONT_BYTES).ok();
        for item in annotations {
            draw_vector_item(&mut pixmap, item, font.as_ref());
        }
        premul_pixmap_to_bgra(&pixmap, &mut out);
    }

    out
}

/// Composites `annotations` for live editor preview, additionally rendering circular endpoint drag
/// handles when `selected_id` references an `Arrow` or `NumberedArrow`.
///
/// Final copy/save/pin exports must use [`composite_annotations_onto_bgra`] so handles are omitted.
pub fn composite_annotations_for_preview(
    width: u32,
    height: u32,
    src_bgra: &[u8],
    annotations: &[AnnotationItem],
    selected_id: Option<u64>,
) -> Vec<u8> {
    let mut out = composite_annotations_onto_bgra(width, height, src_bgra, annotations);
    let Some(sel) = selected_id else {
        return out;
    };
    let Some((start, end)) = annotations
        .iter()
        .find(|it| it.id == sel)
        .and_then(AnnotationItem::arrow_endpoints)
    else {
        return out;
    };
    if let Some(mut pixmap) = bgra_to_premul_pixmap(width, height, &out) {
        let fill = make_paint(AnnotationColor::WHITE, None);
        let stroke_paint = make_paint(AnnotationColor::BLUE, None);
        let stroke = Stroke {
            width: 2.0,
            ..Stroke::default()
        };
        for pt in [start, end] {
            if let Some(circle) = PathBuilder::from_circle(pt.x, pt.y, 5.0) {
                pixmap.fill_path(
                    &circle,
                    &fill,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                pixmap.stroke_path(&circle, &stroke_paint, &stroke, Transform::identity(), None);
            }
        }
        premul_pixmap_to_bgra(&pixmap, &mut out);
    }
    out
}

fn clip_rect(width: u32, height: u32, rect: AnnotationRect) -> Option<(u32, u32, u32, u32)> {
    let r = rect.normalized();
    if !r.x.is_finite() || !r.y.is_finite() || !r.width.is_finite() || !r.height.is_finite() {
        return None;
    }
    let x0 = (r.x.floor() as i64).clamp(0, width as i64) as u32;
    let y0 = (r.y.floor() as i64).clamp(0, height as i64) as u32;
    let x1 = ((r.x + r.width).ceil() as i64).clamp(0, width as i64) as u32;
    let y1 = ((r.y + r.height).ceil() as i64).clamp(0, height as i64) as u32;
    if x1 <= x0 || y1 <= y0 {
        None
    } else {
        Some((x0, y0, x1, y1))
    }
}

fn apply_spotlights(width: u32, height: u32, bgra: &mut [u8], annotations: &[AnnotationItem]) {
    let mut rects = Vec::new();
    let mut max_dim_alpha = 0u8;
    for item in annotations {
        if let AnnotationKind::Spotlight { rect, dim_alpha } = item.kind {
            if let Some(clipped) = clip_rect(width, height, rect) {
                rects.push(clipped);
            }
            max_dim_alpha = max_dim_alpha.max(dim_alpha);
        }
    }
    if rects.is_empty() || max_dim_alpha == 0 {
        return;
    }
    let keep = 255u32.saturating_sub(u32::from(max_dim_alpha));
    let w = width as usize;
    for y in 0..height {
        for x in 0..width {
            let inside = rects
                .iter()
                .any(|&(x0, y0, x1, y1)| x >= x0 && x < x1 && y >= y0 && y < y1);
            if !inside {
                let idx = (y as usize * w + x as usize) * 4;
                bgra[idx] = ((u32::from(bgra[idx]) * keep) / 255) as u8;
                bgra[idx + 1] = ((u32::from(bgra[idx + 1]) * keep) / 255) as u8;
                bgra[idx + 2] = ((u32::from(bgra[idx + 2]) * keep) / 255) as u8;
            }
        }
    }
}

fn apply_mosaic_bgra(
    width: u32,
    height: u32,
    bgra: &mut [u8],
    rect: AnnotationRect,
    block_size: u32,
) {
    let Some((x0, y0, x1, y1)) = clip_rect(width, height, rect) else {
        return;
    };
    let bs = block_size.max(2);
    let w = width as usize;
    let mut by = y0;
    while by < y1 {
        let end_y = (by + bs).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let end_x = (bx + bs).min(x1);
            let mut sum_b = 0u64;
            let mut sum_g = 0u64;
            let mut sum_r = 0u64;
            let mut sum_a = 0u64;
            let mut count = 0u64;
            for y in by..end_y {
                for x in bx..end_x {
                    let idx = (y as usize * w + x as usize) * 4;
                    sum_b += u64::from(bgra[idx]);
                    sum_g += u64::from(bgra[idx + 1]);
                    sum_r += u64::from(bgra[idx + 2]);
                    sum_a += u64::from(bgra[idx + 3]);
                    count += 1;
                }
            }
            if let Some(nz) = std::num::NonZeroU64::new(count) {
                let d = nz.get();
                let avg = [
                    (sum_b / d) as u8,
                    (sum_g / d) as u8,
                    (sum_r / d) as u8,
                    (sum_a / d) as u8,
                ];
                for y in by..end_y {
                    for x in bx..end_x {
                        let idx = (y as usize * w + x as usize) * 4;
                        bgra[idx..idx + 4].copy_from_slice(&avg);
                    }
                }
            }
            bx = end_x;
        }
        by = end_y;
    }
}

fn apply_box_blur_bgra(
    width: u32,
    height: u32,
    bgra: &mut [u8],
    rect: AnnotationRect,
    radius: u32,
) {
    let Some((x0, y0, x1, y1)) = clip_rect(width, height, rect) else {
        return;
    };
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    let w = width as usize;
    let r = radius as isize;

    let mut tmp = vec![0u8; rw * rh * 4];
    // Horizontal pass
    for ly in 0..rh {
        let sy = y0 as usize + ly;
        for lx in 0..rw {
            let mut sb = 0u32;
            let mut sg = 0u32;
            let mut sr = 0u32;
            let mut sa = 0u32;
            let mut cnt = 0u32;
            for dx in -r..=r {
                let nx = (lx as isize + dx).clamp(0, rw as isize - 1) as usize;
                let idx = (sy * w + (x0 as usize + nx)) * 4;
                sb += u32::from(bgra[idx]);
                sg += u32::from(bgra[idx + 1]);
                sr += u32::from(bgra[idx + 2]);
                sa += u32::from(bgra[idx + 3]);
                cnt += 1;
            }
            let tidx = (ly * rw + lx) * 4;
            tmp[tidx] = (sb / cnt) as u8;
            tmp[tidx + 1] = (sg / cnt) as u8;
            tmp[tidx + 2] = (sr / cnt) as u8;
            tmp[tidx + 3] = (sa / cnt) as u8;
        }
    }
    // Vertical pass
    for ly in 0..rh {
        let sy = y0 as usize + ly;
        for lx in 0..rw {
            let mut sb = 0u32;
            let mut sg = 0u32;
            let mut sr = 0u32;
            let mut sa = 0u32;
            let mut cnt = 0u32;
            for dy in -r..=r {
                let ny = (ly as isize + dy).clamp(0, rh as isize - 1) as usize;
                let tidx = (ny * rw + lx) * 4;
                sb += u32::from(tmp[tidx]);
                sg += u32::from(tmp[tidx + 1]);
                sr += u32::from(tmp[tidx + 2]);
                sa += u32::from(tmp[tidx + 3]);
                cnt += 1;
            }
            let idx = (sy * w + (x0 as usize + lx)) * 4;
            bgra[idx] = (sb / cnt) as u8;
            bgra[idx + 1] = (sg / cnt) as u8;
            bgra[idx + 2] = (sr / cnt) as u8;
            bgra[idx + 3] = (sa / cnt) as u8;
        }
    }
}

fn bgra_to_premul_pixmap(width: u32, height: u32, bgra: &[u8]) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(width, height)?;
    let (src_px, _) = bgra.as_chunks::<4>();
    let (dst_px, _) = pixmap.data_mut().as_chunks_mut::<4>();
    for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
        let a = u16::from(s[3]);
        d[0] = ((u16::from(s[2]) * a + 127) / 255) as u8;
        d[1] = ((u16::from(s[1]) * a + 127) / 255) as u8;
        d[2] = ((u16::from(s[0]) * a + 127) / 255) as u8;
        d[3] = s[3];
    }
    Some(pixmap)
}

fn premul_pixmap_to_bgra(pixmap: &Pixmap, bgra: &mut [u8]) {
    let (src_px, _) = pixmap.data().as_chunks::<4>();
    let (dst_px, _) = bgra.as_chunks_mut::<4>();
    for (s, d) in src_px.iter().zip(dst_px.iter_mut()) {
        let a = s[3];
        if a == 0 {
            *d = [0, 0, 0, 0];
        } else if a == 255 {
            *d = [s[2], s[1], s[0], 255];
        } else {
            let a16 = u16::from(a);
            d[0] = ((u16::from(s[2]) * 255) / a16).min(255) as u8;
            d[1] = ((u16::from(s[1]) * 255) / a16).min(255) as u8;
            d[2] = ((u16::from(s[0]) * 255) / a16).min(255) as u8;
            d[3] = a;
        }
    }
}

fn make_paint(color: AnnotationColor, alpha_override: Option<u8>) -> Paint<'static> {
    let mut paint = Paint::default();
    let a = alpha_override.unwrap_or(color.a);
    paint.set_color(Color::from_rgba8(color.r, color.g, color.b, a));
    paint.anti_alias = true;
    paint
}

fn draw_vector_item(pixmap: &mut Pixmap, item: &AnnotationItem, font: Option<&FontRef<'_>>) {
    match &item.kind {
        AnnotationKind::Rect {
            rect,
            color,
            stroke_width,
        } => {
            let r = rect.normalized();
            if r.width >= 0.5
                && r.height >= 0.5
                && let Some(sk_rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.width, r.height)
            {
                let path = PathBuilder::from_rect(sk_rect);
                let paint = make_paint(*color, None);
                let stroke = Stroke {
                    width: stroke_width.max(1.0),
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::Ellipse {
            rect,
            color,
            stroke_width,
        } => {
            let r = rect.normalized();
            if r.width >= 0.5
                && r.height >= 0.5
                && let Some(sk_rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.width, r.height)
                && let Some(path) = PathBuilder::from_oval(sk_rect)
            {
                let paint = make_paint(*color, None);
                let stroke = Stroke {
                    width: stroke_width.max(1.0),
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::Arrow {
            start,
            end,
            color,
            stroke_width,
        } => {
            draw_arrow(pixmap, *start, *end, *color, *stroke_width);
        }
        AnnotationKind::NumberedArrow {
            start,
            end,
            number,
            color,
            stroke_width,
            badge_radius,
        } => {
            let rad = badge_radius.max(10.0);
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len > rad + 2.0 {
                let ux = dx / len;
                let uy = dy / len;
                let shaft_start =
                    AnnotationPoint::new(start.x + ux * (rad - 1.0), start.y + uy * (rad - 1.0));
                draw_arrow(pixmap, shaft_start, *end, *color, *stroke_width);
            }
            draw_step_badge(pixmap, font, *start, *number, *color, rad);
        }
        AnnotationKind::Freehand {
            points,
            color,
            stroke_width,
            highlighter,
        } => {
            if points.is_empty() {
                return;
            }
            let mut pb = PathBuilder::new();
            pb.move_to(points[0].x, points[0].y);
            if points.len() == 1 {
                pb.line_to(points[0].x + 0.5, points[0].y + 0.5);
            } else {
                for p in &points[1..] {
                    pb.line_to(p.x, p.y);
                }
            }
            if let Some(path) = pb.finish() {
                let alpha = if *highlighter { Some(110) } else { None };
                let paint = make_paint(*color, alpha);
                let stroke = Stroke {
                    width: stroke_width.max(1.0),
                    line_cap: LineCap::Round,
                    line_join: LineJoin::Round,
                    ..Stroke::default()
                };
                pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
        AnnotationKind::CounterBubble {
            pos,
            number,
            color,
            radius,
        } => {
            draw_step_badge(pixmap, font, *pos, *number, *color, radius.max(8.0));
        }
        AnnotationKind::Text {
            pos,
            text,
            color,
            font_size,
        } => {
            if let Some(f) = font {
                draw_text_ab_glyph(pixmap, f, text, pos.x, pos.y, *font_size, *color);
            }
        }
        AnnotationKind::Mosaic { .. }
        | AnnotationKind::Blur { .. }
        | AnnotationKind::Spotlight { .. } => {}
    }
}

fn draw_step_badge(
    pixmap: &mut Pixmap,
    font: Option<&FontRef<'_>>,
    pos: AnnotationPoint,
    number: u32,
    color: AnnotationColor,
    rad: f32,
) {
    let contrast = if color == AnnotationColor::WHITE {
        AnnotationColor::BLACK
    } else {
        AnnotationColor::WHITE
    };
    if let Some(path) = PathBuilder::from_circle(pos.x, pos.y, rad) {
        let fill = make_paint(color, None);
        pixmap.fill_path(&path, &fill, FillRule::Winding, Transform::identity(), None);
        let border = make_paint(contrast, None);
        let stroke = Stroke {
            width: 2.0,
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &border, &stroke, Transform::identity(), None);
    }
    if let Some(f) = font {
        let label = number.to_string();
        let font_px = rad * if label.len() > 1 { 0.98 } else { 1.25 };
        let tx = pos.x - (label.len() as f32 * font_px * 0.30);
        let ty = pos.y - font_px * 0.52;
        draw_text_ab_glyph(pixmap, f, &label, tx, ty, font_px, contrast);
    }
}

fn draw_arrow(
    pixmap: &mut Pixmap,
    start: AnnotationPoint,
    end: AnnotationPoint,
    color: AnnotationColor,
    stroke_width: f32,
) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let head_len = (stroke_width * 4.0).clamp(10.0, 64.0).min(len * 0.55);
    let head_w = head_len * 0.55;
    let base_x = end.x - ux * head_len;
    let base_y = end.y - uy * head_len;

    let paint = make_paint(color, None);
    if len > head_len + 0.5 {
        let mut shaft_pb = PathBuilder::new();
        shaft_pb.move_to(start.x, start.y);
        shaft_pb.line_to(base_x, base_y);
        if let Some(shaft) = shaft_pb.finish() {
            let stroke = Stroke {
                width: stroke_width.max(1.5),
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            pixmap.stroke_path(&shaft, &paint, &stroke, Transform::identity(), None);
        }
    }

    let perp_x = -uy * head_w;
    let perp_y = ux * head_w;
    let mut head_pb = PathBuilder::new();
    head_pb.move_to(end.x, end.y);
    head_pb.line_to(base_x + perp_x, base_y + perp_y);
    head_pb.line_to(base_x - perp_x, base_y - perp_y);
    head_pb.close();
    if let Some(head) = head_pb.finish() {
        pixmap.fill_path(
            &head,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_text_ab_glyph(
    pixmap: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    font_size: f32,
    color: AnnotationColor,
) {
    let scale = PxScale::from(font_size.clamp(8.0, 120.0));
    let scaled = font.as_scaled(scale);
    let baseline = origin_y + scaled.ascent();
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    let mut cursor_x = origin_x;
    for ch in text.chars() {
        let glyph_id = scaled.glyph_id(ch);
        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
                if px < 0 || py < 0 || px >= pw || py >= ph {
                    return;
                }
                let src_a = (cov * f32::from(color.a) / 255.0).clamp(0.0, 1.0);
                if src_a <= 0.001 {
                    return;
                }
                let inv_a = 1.0 - src_a;
                let idx = (py as usize * pw as usize + px as usize) * 4;
                let sr = f32::from(color.r) * src_a;
                let sg = f32::from(color.g) * src_a;
                let sb = f32::from(color.b) * src_a;
                let sa = 255.0 * src_a;
                data[idx] = (sr + f32::from(data[idx]) * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 1] = (sg + f32::from(data[idx + 1]) * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 2] = (sb + f32::from(data[idx + 2]) * inv_a).clamp(0.0, 255.0) as u8;
                data[idx + 3] = (sa + f32::from(data[idx + 3]) * inv_a).clamp(0.0, 255.0) as u8;
            });
        }
        cursor_x += scaled.h_advance(glyph_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_checker_bgra(w: u32, h: u32) -> Vec<u8> {
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let hi = (x + y) % 2 == 0;
                buf[idx] = if hi { 240 } else { 20 };
                buf[idx + 1] = if hi { 180 } else { 60 };
                buf[idx + 2] = if hi { 100 } else { 220 };
                buf[idx + 3] = 255;
            }
        }
        buf
    }

    #[test]
    fn empty_annotations_returns_original_buffer() {
        let src = make_checker_bgra(16, 16);
        let out = composite_annotations_onto_bgra(16, 16, &src, &[]);
        assert_eq!(out, src);
    }

    #[test]
    fn mosaic_irreversibly_destroys_source_pixels() {
        let src = make_checker_bgra(16, 16);
        let item = AnnotationItem {
            id: 1,
            kind: AnnotationKind::Mosaic {
                rect: AnnotationRect {
                    x: 0.0,
                    y: 0.0,
                    width: 16.0,
                    height: 16.0,
                },
                block_size: 8,
            },
        };
        let out = composite_annotations_onto_bgra(16, 16, &src, &[item]);
        assert_ne!(out, src);
        // Every pixel inside the first 8x8 block must now be identical (source detail destroyed).
        let first = &out[0..4];
        for y in 0..8 {
            for x in 0..8 {
                let idx = ((y * 16 + x) * 4) as usize;
                assert_eq!(&out[idx..idx + 4], first);
            }
        }
    }

    #[test]
    fn out_of_bounds_marks_do_not_panic() {
        let src = make_checker_bgra(12, 12);
        let marks = vec![
            AnnotationItem {
                id: 1,
                kind: AnnotationKind::Spotlight {
                    rect: AnnotationRect {
                        x: -50.0,
                        y: -50.0,
                        width: 200.0,
                        height: 200.0,
                    },
                    dim_alpha: 140,
                },
            },
            AnnotationItem {
                id: 2,
                kind: AnnotationKind::Mosaic {
                    rect: AnnotationRect {
                        x: 100.0,
                        y: 100.0,
                        width: 50.0,
                        height: 50.0,
                    },
                    block_size: 8,
                },
            },
            AnnotationItem {
                id: 3,
                kind: AnnotationKind::Blur {
                    rect: AnnotationRect {
                        x: -10.0,
                        y: 5.0,
                        width: 30.0,
                        height: 30.0,
                    },
                    radius: 4,
                },
            },
            AnnotationItem {
                id: 4,
                kind: AnnotationKind::Arrow {
                    start: AnnotationPoint::new(-20.0, -20.0),
                    end: AnnotationPoint::new(50.0, 50.0),
                    color: AnnotationColor::RED,
                    stroke_width: 4.0,
                },
            },
            AnnotationItem {
                id: 5,
                kind: AnnotationKind::Text {
                    pos: AnnotationPoint::new(-5.0, 2.0),
                    text: "Clip".to_owned(),
                    color: AnnotationColor::BLUE,
                    font_size: 16.0,
                },
            },
        ];
        let out = composite_annotations_onto_bgra(12, 12, &src, &marks);
        assert_eq!(out.len(), src.len());
    }

    #[test]
    fn spotlight_dims_outside_and_preserves_inside() {
        let src = vec![200u8; 16 * 16 * 4];
        let item = AnnotationItem {
            id: 1,
            kind: AnnotationKind::Spotlight {
                rect: AnnotationRect {
                    x: 4.0,
                    y: 4.0,
                    width: 8.0,
                    height: 8.0,
                },
                dim_alpha: 128,
            },
        };
        let out = composite_annotations_onto_bgra(16, 16, &src, &[item]);
        // Inside (6,6) preserved
        let inside_idx = ((6 * 16 + 6) * 4) as usize;
        assert_eq!(out[inside_idx], 200);
        // Outside (0,0) dimmed
        assert!(out[0] < 120);
    }

    #[test]
    fn numbered_arrow_renders_badge_and_shaft_safely() {
        let src = vec![240u8; 120 * 80 * 4];
        let marks = vec![
            AnnotationItem {
                id: 1,
                kind: AnnotationKind::NumberedArrow {
                    start: AnnotationPoint::new(24.0, 40.0),
                    end: AnnotationPoint::new(100.0, 40.0),
                    number: 1,
                    color: AnnotationColor::RED,
                    stroke_width: 3.0,
                    badge_radius: 15.0,
                },
            },
            AnnotationItem {
                id: 2,
                kind: AnnotationKind::NumberedArrow {
                    start: AnnotationPoint::new(20.0, 20.0),
                    end: AnnotationPoint::new(28.0, 20.0),
                    number: 12,
                    color: AnnotationColor::WHITE,
                    stroke_width: 3.0,
                    badge_radius: 15.0,
                },
            },
        ];
        let out = composite_annotations_onto_bgra(120, 80, &src, &marks);
        assert_eq!(out.len(), src.len());
        // Red badge perimeter/fill alters source pixels near (16, 40)
        let badge_idx = (40 * 120 + 16) * 4;
        assert_ne!(
            &out[badge_idx..badge_idx + 3],
            &src[badge_idx..badge_idx + 3]
        );
        // Arrow shaft alters source pixels near (70, 40)
        let shaft_idx = (40 * 120 + 70) * 4;
        assert_ne!(
            &out[shaft_idx..shaft_idx + 3],
            &src[shaft_idx..shaft_idx + 3]
        );
    }

    #[test]
    fn preview_composite_draws_handles_for_selected_arrow_only() {
        let src = vec![200u8; 100 * 60 * 4];
        let arrow = AnnotationItem {
            id: 7,
            kind: AnnotationKind::Arrow {
                start: AnnotationPoint::new(20.0, 30.0),
                end: AnnotationPoint::new(80.0, 30.0),
                color: AnnotationColor::RED,
                stroke_width: 3.0,
            },
        };
        let exported = composite_annotations_onto_bgra(100, 60, &src, std::slice::from_ref(&arrow));
        let preview_none =
            composite_annotations_for_preview(100, 60, &src, std::slice::from_ref(&arrow), None);
        assert_eq!(exported, preview_none);

        let preview_sel = composite_annotations_for_preview(100, 60, &src, &[arrow], Some(7));
        assert_ne!(exported, preview_sel);
    }
}
