//! Pure off-screen raster composition of [`cbx_model::AnnotationItem`] marks onto BGRA8 images.
//!
//! Composition order:
//! 1. Spotlight dims all pixels outside the spotlight rect(s) to form the clean base layer.
//! 2. Remaining marks (`Mosaic`, `MosaicStroke`, `Blur`, `EraserStroke`, vector shapes with
//!    optional soft outer glow, and `Text`) are composited in strict Z-order so partial
//!    freehand erasing can restore any portion of prior marks back to the clean base image.

use ab_glyph::FontRef;
use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    numbered_arrow_badge_center,
};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, StrokeDash,
    Transform,
};

use crate::annotation_text::{draw_text_ab_glyph, fallback_cjk_font, primary_embedded_font};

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

    // Pass 1: Spotlight dims pixels outside every spotlight rect to form the clean base canvas.
    apply_spotlights(width, height, &mut out, annotations);

    // Pass 2: Composite destructive pixel ops, partial freehand eraser strokes, and vector/text
    // marks in strict Z-order so partial erasing cleanly restores prior marks back to `clean_base`.
    if let Some(clean_base) = bgra_to_premul_pixmap(width, height, &out) {
        let mut pixmap = clean_base.clone();
        let font = primary_embedded_font();
        let fallback_font = fallback_cjk_font();
        for item in annotations {
            match &item.kind {
                AnnotationKind::Mosaic { rect, block_size } => {
                    apply_mosaic_pixmap(&mut pixmap, *rect, (*block_size).max(2));
                }
                AnnotationKind::MosaicStroke {
                    points,
                    stroke_width,
                    block_size,
                } => {
                    apply_mosaic_stroke_pixmap(
                        &mut pixmap,
                        points,
                        *stroke_width,
                        (*block_size).max(2),
                    );
                }
                AnnotationKind::Blur { rect, radius } => {
                    apply_gaussian_blur_pixmap(&mut pixmap, *rect, (*radius).clamp(1, 24));
                }
                AnnotationKind::EraserStroke {
                    points,
                    stroke_width,
                } => {
                    apply_eraser_stroke_pixmap(&mut pixmap, &clean_base, points, *stroke_width);
                }
                AnnotationKind::Spotlight { .. } => {}
                _ => {
                    draw_vector_item(&mut pixmap, item, font.as_ref(), fallback_font.as_ref());
                }
            }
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
    composite_annotations_for_preview_excluding(
        width,
        height,
        src_bgra,
        annotations,
        selected_id,
        None,
    )
}

/// Same as [`composite_annotations_for_preview`], skipping `hidden_id` (e.g. a text annotation
/// currently rendered live inside an active overlay text input box to avoid double-drawing).
pub fn composite_annotations_for_preview_excluding(
    width: u32,
    height: u32,
    src_bgra: &[u8],
    annotations: &[AnnotationItem],
    selected_id: Option<u64>,
    hidden_id: Option<u64>,
) -> Vec<u8> {
    let filtered: Vec<AnnotationItem>;
    let visible: &[AnnotationItem] = if let Some(skip_id) = hidden_id {
        filtered = annotations
            .iter()
            .filter(|it| it.id != skip_id)
            .cloned()
            .collect();
        &filtered
    } else {
        annotations
    };
    let mut out = composite_annotations_onto_bgra(width, height, src_bgra, visible);
    let Some(sel) = selected_id else {
        return out;
    };
    let Some(selected_item) = visible.iter().find(|it| it.id == sel) else {
        return out;
    };
    if let Some((start, end)) = selected_item.arrow_endpoints() {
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
                    pixmap.stroke_path(
                        &circle,
                        &stroke_paint,
                        &stroke,
                        Transform::identity(),
                        None,
                    );
                }
            }
            premul_pixmap_to_bgra(&pixmap, &mut out);
        }
    } else if let Some(bounds) = selected_item.text_bounding_rect()
        && let Some(mut pixmap) = bgra_to_premul_pixmap(width, height, &out)
        && let Some(sk_rect) = tiny_skia::Rect::from_xywh(
            (bounds.x - 4.0).max(0.5),
            (bounds.y - 3.0).max(0.5),
            bounds.width + 8.0,
            bounds.height + 6.0,
        )
    {
        let path = PathBuilder::from_rect(sk_rect);
        let stroke_paint = make_paint(AnnotationColor::BLUE, Some(220));
        let stroke = Stroke {
            width: 1.5,
            dash: StrokeDash::new(vec![5.0, 3.0], 0.0),
            ..Stroke::default()
        };
        pixmap.stroke_path(&path, &stroke_paint, &stroke, Transform::identity(), None);
        premul_pixmap_to_bgra(&pixmap, &mut out);
    } else if let Some(bounds) = selected_item.rect_bounds()
        && let Some(mut pixmap) = bgra_to_premul_pixmap(width, height, &out)
        && let Some(sk_rect) = tiny_skia::Rect::from_xywh(
            bounds.x,
            bounds.y,
            bounds.width.max(1.0),
            bounds.height.max(1.0),
        )
    {
        let path = PathBuilder::from_rect(sk_rect);
        let dash_paint = make_paint(AnnotationColor::BLUE, Some(200));
        let dash_stroke = Stroke {
            width: 1.25,
            dash: StrokeDash::new(vec![5.0, 3.0], 0.0),
            ..Stroke::default()
        };
        pixmap.stroke_path(
            &path,
            &dash_paint,
            &dash_stroke,
            Transform::identity(),
            None,
        );

        let mx = bounds.x + bounds.width * 0.5;
        let my = bounds.y + bounds.height * 0.5;
        let rx = bounds.x + bounds.width;
        let by = bounds.y + bounds.height;
        let handle_fill = make_paint(AnnotationColor::WHITE, None);
        let handle_stroke_paint = make_paint(AnnotationColor::BLUE, None);
        let handle_stroke = Stroke {
            width: 1.75,
            ..Stroke::default()
        };
        for (hx, hy) in [
            (bounds.x, bounds.y),
            (mx, bounds.y),
            (rx, bounds.y),
            (rx, my),
            (rx, by),
            (mx, by),
            (bounds.x, by),
            (bounds.x, my),
        ] {
            if let Some(circle) = PathBuilder::from_circle(hx, hy, 4.5) {
                pixmap.fill_path(
                    &circle,
                    &handle_fill,
                    FillRule::Winding,
                    Transform::identity(),
                    None,
                );
                pixmap.stroke_path(
                    &circle,
                    &handle_stroke_paint,
                    &handle_stroke,
                    Transform::identity(),
                    None,
                );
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

fn apply_mosaic_pixmap(pixmap: &mut Pixmap, rect: AnnotationRect, block_size: u32) {
    let width = pixmap.width();
    let height = pixmap.height();
    let Some((x0, y0, x1, y1)) = clip_rect(width, height, rect) else {
        return;
    };
    let bs = block_size.max(2);
    let w = width as usize;
    let data = pixmap.data_mut();
    let mut by = y0;
    while by < y1 {
        let end_y = (by + bs).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let end_x = (bx + bs).min(x1);
            let mut sum0 = 0u64;
            let mut sum1 = 0u64;
            let mut sum2 = 0u64;
            let mut sum3 = 0u64;
            let mut count = 0u64;
            for y in by..end_y {
                for x in bx..end_x {
                    let idx = (y as usize * w + x as usize) * 4;
                    sum0 += u64::from(data[idx]);
                    sum1 += u64::from(data[idx + 1]);
                    sum2 += u64::from(data[idx + 2]);
                    sum3 += u64::from(data[idx + 3]);
                    count += 1;
                }
            }
            if let Some(nz) = std::num::NonZeroU64::new(count) {
                let d = nz.get();
                let avg = [
                    (sum0 / d) as u8,
                    (sum1 / d) as u8,
                    (sum2 / d) as u8,
                    (sum3 / d) as u8,
                ];
                for y in by..end_y {
                    for x in bx..end_x {
                        let idx = (y as usize * w + x as usize) * 4;
                        data[idx..idx + 4].copy_from_slice(&avg);
                    }
                }
            }
            bx = end_x;
        }
        by = end_y;
    }
}

fn rasterize_stroke_mask(
    canvas_w: u32,
    canvas_h: u32,
    points: &[AnnotationPoint],
    stroke_width: f32,
) -> Option<(u32, u32, u32, u32, Pixmap)> {
    if points.is_empty() {
        return None;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points {
        if !p.x.is_finite() || !p.y.is_finite() {
            continue;
        }
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    if !min_x.is_finite() {
        return None;
    }
    let pad = stroke_width.max(2.0) * 0.5 + 2.0;
    let bounds = AnnotationRect {
        x: min_x - pad,
        y: min_y - pad,
        width: (max_x - min_x) + pad * 2.0,
        height: (max_y - min_y) + pad * 2.0,
    };
    let (x0, y0, x1, y1) = clip_rect(canvas_w, canvas_h, bounds)?;
    let mw = x1 - x0;
    let mh = y1 - y0;
    let mut mask = Pixmap::new(mw, mh)?;

    let ox = x0 as f32;
    let oy = y0 as f32;
    let mut pb = PathBuilder::new();
    pb.move_to(points[0].x - ox, points[0].y - oy);
    if points.len() == 1 {
        pb.line_to(points[0].x - ox + 0.5, points[0].y - oy + 0.5);
    } else {
        for p in &points[1..] {
            pb.line_to(p.x - ox, p.y - oy);
        }
    }
    let path = pb.finish()?;
    let paint = make_paint(AnnotationColor::WHITE, Some(255));
    let stroke = Stroke {
        width: stroke_width.max(2.0),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    mask.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
    Some((x0, y0, x1, y1, mask))
}

fn apply_mosaic_stroke_pixmap(
    pixmap: &mut Pixmap,
    points: &[AnnotationPoint],
    stroke_width: f32,
    block_size: u32,
) {
    let width = pixmap.width();
    let height = pixmap.height();
    let Some((x0, y0, x1, y1, mask)) = rasterize_stroke_mask(width, height, points, stroke_width)
    else {
        return;
    };
    let bs = block_size.max(2);
    let w = width as usize;
    let mw = (x1 - x0) as usize;
    let mask_data = mask.data();
    let data = pixmap.data_mut();

    let start_by = (y0 / bs) * bs;
    let start_bx = (x0 / bs) * bs;
    let mut by = start_by;
    while by < y1 {
        let end_y = (by + bs).min(height);
        let clip_y0 = by.max(y0);
        let clip_y1 = end_y.min(y1);
        let mut bx = start_bx;
        while bx < x1 {
            let end_x = (bx + bs).min(width);
            let clip_x0 = bx.max(x0);
            let clip_x1 = end_x.min(x1);

            let mut touched = false;
            'probe: for y in clip_y0..clip_y1 {
                let ly = (y - y0) as usize;
                for x in clip_x0..clip_x1 {
                    let lx = (x - x0) as usize;
                    if mask_data[(ly * mw + lx) * 4 + 3] > 0 {
                        touched = true;
                        break 'probe;
                    }
                }
            }

            if touched {
                let mut sum0 = 0u64;
                let mut sum1 = 0u64;
                let mut sum2 = 0u64;
                let mut sum3 = 0u64;
                let mut count = 0u64;
                for y in by..end_y {
                    for x in bx..end_x {
                        let idx = (y as usize * w + x as usize) * 4;
                        sum0 += u64::from(data[idx]);
                        sum1 += u64::from(data[idx + 1]);
                        sum2 += u64::from(data[idx + 2]);
                        sum3 += u64::from(data[idx + 3]);
                        count += 1;
                    }
                }
                if let Some(nz) = std::num::NonZeroU64::new(count) {
                    let d = nz.get();
                    let avg = [
                        (sum0 / d) as u32,
                        (sum1 / d) as u32,
                        (sum2 / d) as u32,
                        (sum3 / d) as u32,
                    ];
                    for y in clip_y0..clip_y1 {
                        let ly = (y - y0) as usize;
                        for x in clip_x0..clip_x1 {
                            let lx = (x - x0) as usize;
                            let cov = u32::from(mask_data[(ly * mw + lx) * 4 + 3]);
                            if cov == 0 {
                                continue;
                            }
                            let idx = (y as usize * w + x as usize) * 4;
                            if cov == 255 {
                                data[idx] = avg[0] as u8;
                                data[idx + 1] = avg[1] as u8;
                                data[idx + 2] = avg[2] as u8;
                                data[idx + 3] = avg[3] as u8;
                            } else {
                                let inv = 255 - cov;
                                data[idx] =
                                    ((u32::from(data[idx]) * inv + avg[0] * cov) / 255) as u8;
                                data[idx + 1] =
                                    ((u32::from(data[idx + 1]) * inv + avg[1] * cov) / 255) as u8;
                                data[idx + 2] =
                                    ((u32::from(data[idx + 2]) * inv + avg[2] * cov) / 255) as u8;
                                data[idx + 3] =
                                    ((u32::from(data[idx + 3]) * inv + avg[3] * cov) / 255) as u8;
                            }
                        }
                    }
                }
            }
            bx = end_x;
        }
        by = end_y;
    }
}

fn apply_eraser_stroke_pixmap(
    pixmap: &mut Pixmap,
    clean_base: &Pixmap,
    points: &[AnnotationPoint],
    stroke_width: f32,
) {
    let width = pixmap.width();
    let height = pixmap.height();
    let Some((x0, y0, x1, y1, mask)) = rasterize_stroke_mask(width, height, points, stroke_width)
    else {
        return;
    };
    let w = width as usize;
    let mw = (x1 - x0) as usize;
    let mask_data = mask.data();
    let base_data = clean_base.data();
    let dst_data = pixmap.data_mut();

    for y in y0..y1 {
        let ly = (y - y0) as usize;
        for x in x0..x1 {
            let lx = (x - x0) as usize;
            let cov = u32::from(mask_data[(ly * mw + lx) * 4 + 3]);
            if cov == 0 {
                continue;
            }
            let idx = (y as usize * w + x as usize) * 4;
            if cov == 255 {
                dst_data[idx..idx + 4].copy_from_slice(&base_data[idx..idx + 4]);
            } else {
                let inv = 255 - cov;
                for c in 0..4 {
                    dst_data[idx + c] = ((u32::from(dst_data[idx + c]) * inv
                        + u32::from(base_data[idx + c]) * cov)
                        / 255) as u8;
                }
            }
        }
    }
}

fn apply_gaussian_blur_pixmap(pixmap: &mut Pixmap, rect: AnnotationRect, radius: u32) {
    let width = pixmap.width();
    let height = pixmap.height();
    let Some((x0, y0, x1, y1)) = clip_rect(width, height, rect) else {
        return;
    };
    let rw = (x1 - x0) as usize;
    let rh = (y1 - y0) as usize;
    let w = width as usize;
    let r = radius.clamp(1, 24) as isize;
    let sigma = (r as f32 / 2.0).max(0.8);
    let two_sigma_sq = 2.0 * sigma * sigma;

    let mut weights = Vec::with_capacity((r * 2 + 1) as usize);
    let mut weight_sum = 0.0_f32;
    for d in -r..=r {
        let g = (-(d * d) as f32 / two_sigma_sq).exp();
        weights.push(g);
        weight_sum += g;
    }
    if weight_sum > 0.0 {
        for wt in &mut weights {
            *wt /= weight_sum;
        }
    }

    let data = pixmap.data_mut();
    let mut tmp = vec![0u8; rw * rh * 4];
    // Horizontal Gaussian convolution pass
    for ly in 0..rh {
        let sy = y0 as usize + ly;
        for lx in 0..rw {
            let mut s0 = 0.0_f32;
            let mut s1 = 0.0_f32;
            let mut s2 = 0.0_f32;
            let mut s3 = 0.0_f32;
            for (k_idx, dx) in (-r..=r).enumerate() {
                let nx = (lx as isize + dx).clamp(0, rw as isize - 1) as usize;
                let idx = (sy * w + (x0 as usize + nx)) * 4;
                let wt = weights[k_idx];
                s0 += f32::from(data[idx]) * wt;
                s1 += f32::from(data[idx + 1]) * wt;
                s2 += f32::from(data[idx + 2]) * wt;
                s3 += f32::from(data[idx + 3]) * wt;
            }
            let tidx = (ly * rw + lx) * 4;
            tmp[tidx] = s0.round().clamp(0.0, 255.0) as u8;
            tmp[tidx + 1] = s1.round().clamp(0.0, 255.0) as u8;
            tmp[tidx + 2] = s2.round().clamp(0.0, 255.0) as u8;
            tmp[tidx + 3] = s3.round().clamp(0.0, 255.0) as u8;
        }
    }
    // Vertical Gaussian convolution pass
    for ly in 0..rh {
        let sy = y0 as usize + ly;
        for lx in 0..rw {
            let mut s0 = 0.0_f32;
            let mut s1 = 0.0_f32;
            let mut s2 = 0.0_f32;
            let mut s3 = 0.0_f32;
            for (k_idx, dy) in (-r..=r).enumerate() {
                let ny = (ly as isize + dy).clamp(0, rh as isize - 1) as usize;
                let tidx = (ny * rw + lx) * 4;
                let wt = weights[k_idx];
                s0 += f32::from(tmp[tidx]) * wt;
                s1 += f32::from(tmp[tidx + 1]) * wt;
                s2 += f32::from(tmp[tidx + 2]) * wt;
                s3 += f32::from(tmp[tidx + 3]) * wt;
            }
            let idx = (sy * w + (x0 as usize + lx)) * 4;
            data[idx] = s0.round().clamp(0.0, 255.0) as u8;
            data[idx + 1] = s1.round().clamp(0.0, 255.0) as u8;
            data[idx + 2] = s2.round().clamp(0.0, 255.0) as u8;
            data[idx + 3] = s3.round().clamp(0.0, 255.0) as u8;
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

fn stroke_glow_halo(
    pixmap: &mut Pixmap,
    path: &Path,
    base_width: f32,
    glow_color: Option<AnnotationColor>,
    subtle: bool,
) {
    let Some(gc) = glow_color else {
        return;
    };
    let spread = (0.75 + base_width * 0.08).clamp(0.85, 1.8);
    // Six-step diffused falloff for crisp vector marks; lighter 2-step feathering for highlighters.
    let layers: &[(f32, u8)] = if subtle {
        &[(6.0, 8), (3.0, 12)]
    } else {
        &[
            (14.0 * spread, 10),
            (10.5 * spread, 15),
            (7.5 * spread, 23),
            (5.0 * spread, 33),
            (3.0 * spread, 46),
            (1.4 * spread, 56),
        ]
    };
    for &(extra, alpha) in layers {
        let paint = make_paint(gc, Some(alpha));
        let stroke = Stroke {
            width: base_width + extra,
            line_cap: LineCap::Round,
            line_join: LineJoin::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(path, &paint, &stroke, Transform::identity(), None);
    }
}

fn draw_vector_item(
    pixmap: &mut Pixmap,
    item: &AnnotationItem,
    font: Option<&FontRef<'_>>,
    fallback_font: Option<&FontRef<'_>>,
) {
    match &item.kind {
        AnnotationKind::Rect {
            rect,
            color,
            stroke_width,
            glow_color,
        } => {
            let r = rect.normalized();
            if r.width >= 0.5
                && r.height >= 0.5
                && let Some(sk_rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.width, r.height)
            {
                let path = PathBuilder::from_rect(sk_rect);
                let width = stroke_width.max(1.0);
                stroke_glow_halo(pixmap, &path, width, *glow_color, false);
                let paint = make_paint(*color, None);
                let stroke = Stroke {
                    width,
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
            glow_color,
        } => {
            let r = rect.normalized();
            if r.width >= 0.5
                && r.height >= 0.5
                && let Some(sk_rect) = tiny_skia::Rect::from_xywh(r.x, r.y, r.width, r.height)
                && let Some(path) = PathBuilder::from_oval(sk_rect)
            {
                let width = stroke_width.max(1.0);
                stroke_glow_halo(pixmap, &path, width, *glow_color, false);
                let paint = make_paint(*color, None);
                let stroke = Stroke {
                    width,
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
            tapered,
            glow_color,
        } => {
            draw_arrow(
                pixmap,
                *start,
                *end,
                *color,
                *stroke_width,
                *tapered,
                *glow_color,
            );
        }
        AnnotationKind::NumberedArrow {
            start,
            end,
            number,
            color,
            stroke_width,
            badge_radius,
            tapered,
            glow_color,
        } => {
            let rad = badge_radius.max(10.0);
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            let len = (dx * dx + dy * dy).sqrt();
            if len >= 1.0 {
                draw_arrow(
                    pixmap,
                    *start,
                    *end,
                    *color,
                    *stroke_width,
                    *tapered,
                    *glow_color,
                );
            }
            let badge_center = numbered_arrow_badge_center(*start, *end, rad);
            draw_step_badge(
                pixmap,
                font,
                fallback_font,
                badge_center,
                *number,
                *color,
                rad,
                *glow_color,
            );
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
                let width = stroke_width.max(1.0);
                stroke_glow_halo(pixmap, &path, width, *glow_color, *highlighter);
                let alpha = if *highlighter { Some(96) } else { None };
                let paint = make_paint(*color, alpha);
                let stroke = Stroke {
                    width,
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
            glow_color,
        } => {
            draw_step_badge(
                pixmap,
                font,
                fallback_font,
                *pos,
                *number,
                *color,
                radius.max(8.0),
                *glow_color,
            );
        }
        AnnotationKind::Text {
            pos,
            text,
            color,
            font_size,
        } => {
            if !text.is_empty()
                && let Some(f) = font
            {
                draw_text_ab_glyph(
                    pixmap,
                    f,
                    fallback_font,
                    text,
                    pos.x,
                    pos.y,
                    *font_size,
                    *color,
                );
            }
        }
        AnnotationKind::Mosaic { .. }
        | AnnotationKind::MosaicStroke { .. }
        | AnnotationKind::Blur { .. }
        | AnnotationKind::Spotlight { .. }
        | AnnotationKind::EraserStroke { .. } => {}
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "step badge renderer accepts target pixmap, primary/fallback fonts, center, numeral, color, radius, and optional glow"
)]
fn draw_step_badge(
    pixmap: &mut Pixmap,
    font: Option<&FontRef<'_>>,
    fallback_font: Option<&FontRef<'_>>,
    pos: AnnotationPoint,
    number: u32,
    color: AnnotationColor,
    rad: f32,
    glow_color: Option<AnnotationColor>,
) {
    let contrast = if color == AnnotationColor::WHITE {
        AnnotationColor::BLACK
    } else {
        AnnotationColor::WHITE
    };
    if let Some(path) = PathBuilder::from_circle(pos.x, pos.y, rad) {
        stroke_glow_halo(pixmap, &path, 2.5, glow_color, false);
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
        draw_text_ab_glyph(pixmap, f, fallback_font, &label, tx, ty, font_px, contrast);
    }
}

fn draw_arrow(
    pixmap: &mut Pixmap,
    start: AnnotationPoint,
    end: AnnotationPoint,
    color: AnnotationColor,
    stroke_width: f32,
    tapered: bool,
    glow_color: Option<AnnotationColor>,
) {
    if tapered {
        draw_tapered_arrow(pixmap, start, end, color, stroke_width, glow_color);
        return;
    }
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

    let shaft = if len > head_len + 0.5 {
        let mut shaft_pb = PathBuilder::new();
        shaft_pb.move_to(start.x, start.y);
        shaft_pb.line_to(base_x, base_y);
        shaft_pb.finish()
    } else {
        None
    };

    let perp_x = -uy * head_w;
    let perp_y = ux * head_w;
    let mut head_pb = PathBuilder::new();
    head_pb.move_to(end.x, end.y);
    head_pb.line_to(base_x + perp_x, base_y + perp_y);
    head_pb.line_to(base_x - perp_x, base_y - perp_y);
    head_pb.close();
    let head = head_pb.finish();

    let sw = stroke_width.max(1.5);
    if let Some(ref shaft_path) = shaft {
        stroke_glow_halo(pixmap, shaft_path, sw, glow_color, false);
    }
    if let Some(ref head_path) = head {
        stroke_glow_halo(pixmap, head_path, (sw * 0.8).max(2.0), glow_color, false);
    }

    let paint = make_paint(color, None);
    if let Some(shaft_path) = shaft {
        let stroke = Stroke {
            width: sw,
            line_cap: LineCap::Round,
            ..Stroke::default()
        };
        pixmap.stroke_path(&shaft_path, &paint, &stroke, Transform::identity(), None);
    }
    if let Some(head_path) = head {
        pixmap.fill_path(
            &head_path,
            &paint,
            FillRule::Winding,
            Transform::identity(),
            None,
        );
    }
}

fn draw_tapered_arrow(
    pixmap: &mut Pixmap,
    start: AnnotationPoint,
    end: AnnotationPoint,
    color: AnnotationColor,
    stroke_width: f32,
    glow_color: Option<AnnotationColor>,
) {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let ux = dx / len;
    let uy = dy / len;
    let px = -uy;
    let py = ux;
    let sw = stroke_width.max(1.5);
    let head_len = (sw * 4.6).clamp(12.0, 72.0).min(len * 0.48);
    let start_half = (sw * 0.28).clamp(0.6, 3.2);
    let neck_half = (sw * 1.05).clamp(2.2, 14.0);
    let head_half = (head_len * 0.62).max(neck_half + 2.0);
    let neck_x = end.x - ux * head_len;
    let neck_y = end.y - uy * head_len;

    let mut pb = PathBuilder::new();
    pb.move_to(start.x + px * start_half, start.y + py * start_half);
    pb.line_to(neck_x + px * neck_half, neck_y + py * neck_half);
    pb.line_to(neck_x + px * head_half, neck_y + py * head_half);
    pb.line_to(end.x, end.y);
    pb.line_to(neck_x - px * head_half, neck_y - py * head_half);
    pb.line_to(neck_x - px * neck_half, neck_y - py * neck_half);
    pb.line_to(start.x - px * start_half, start.y - py * start_half);
    pb.close();
    let Some(path) = pb.finish() else {
        return;
    };
    stroke_glow_halo(pixmap, &path, sw, glow_color, false);
    let paint = make_paint(color, None);
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::identity(),
        None,
    );
}

#[cfg(test)]
#[path = "annotation_raster_tests.rs"]
mod tests;
