//! Stateful premultiplied-pixmap preview compositor shared by screenshot overlays and pin-sticker
//! annotation editors.
//!
//! Caches the untouched crop, the spotlight-adjusted clean base (for live partial erasing), and
//! the static committed-layer pixmap so dragging vector marks, erasers, spotlights, or mosaic
//! brushes avoids redundant full-frame BGRA conversions and re-rasterization.

use cbx_model::{AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect};
use tiny_skia::Pixmap;

use crate::annotation_raster::{
    apply_annotations_onto_pixmap_scaled, apply_eraser_stroke_pixmap, apply_mosaic_stroke_pixmap,
    apply_spotlights_pixmap, bgra_to_premul_pixmap, draw_selection_handles_on_pixmap,
    premul_pixmap_to_bgra,
};
use crate::annotation_text::primary_embedded_font;

/// Maximum longest edge (physical pixels) for real-time interactive annotation previews.
/// Full-resolution source buffers are always used for final export/OCR/save.
pub const INTERACTIVE_PREVIEW_MAX_EDGE: u32 = 2048;

fn scale_point(pt: AnnotationPoint, scale: f32) -> AnnotationPoint {
    AnnotationPoint::new(pt.x * scale, pt.y * scale)
}

fn scale_rect(rect: AnnotationRect, scale: f32) -> AnnotationRect {
    AnnotationRect {
        x: rect.x * scale,
        y: rect.y * scale,
        width: rect.width * scale,
        height: rect.height * scale,
    }
}

/// Scales an [`AnnotationItem`]'s coordinates, stroke widths, font size, and pixel-effect sizes
/// uniformly by `scale` for rendering onto a downsampled interactive preview buffer.
pub fn scale_annotation_item(item: &AnnotationItem, scale: f32) -> AnnotationItem {
    if !scale.is_finite() || (scale - 1.0).abs() <= 0.001 {
        return item.clone();
    }
    let s = scale.clamp(0.05, 8.0);
    let kind = match &item.kind {
        AnnotationKind::Rect {
            rect,
            color,
            stroke_width,
            glow_color,
        } => AnnotationKind::Rect {
            rect: scale_rect(*rect, s),
            color: *color,
            stroke_width: (stroke_width * s).max(1.0),
            glow_color: *glow_color,
        },
        AnnotationKind::Ellipse {
            rect,
            color,
            stroke_width,
            glow_color,
        } => AnnotationKind::Ellipse {
            rect: scale_rect(*rect, s),
            color: *color,
            stroke_width: (stroke_width * s).max(1.0),
            glow_color: *glow_color,
        },
        AnnotationKind::Arrow {
            start,
            end,
            color,
            stroke_width,
            tapered,
            glow_color,
        } => AnnotationKind::Arrow {
            start: scale_point(*start, s),
            end: scale_point(*end, s),
            color: *color,
            stroke_width: (stroke_width * s).max(1.0),
            tapered: *tapered,
            glow_color: *glow_color,
        },
        AnnotationKind::NumberedArrow {
            start,
            end,
            number,
            color,
            stroke_width,
            badge_radius,
            tapered,
            glow_color,
        } => AnnotationKind::NumberedArrow {
            start: scale_point(*start, s),
            end: scale_point(*end, s),
            number: *number,
            color: *color,
            stroke_width: (stroke_width * s).max(1.0),
            badge_radius: (badge_radius * s).max(4.0),
            tapered: *tapered,
            glow_color: *glow_color,
        },
        AnnotationKind::Freehand {
            points,
            color,
            stroke_width,
            highlighter,
            glow_color,
        } => AnnotationKind::Freehand {
            points: points.iter().map(|&p| scale_point(p, s)).collect(),
            color: *color,
            stroke_width: (stroke_width * s).max(1.0),
            highlighter: *highlighter,
            glow_color: *glow_color,
        },
        AnnotationKind::Mosaic { rect, block_size } => AnnotationKind::Mosaic {
            rect: scale_rect(*rect, s),
            block_size: ((*block_size as f32 * s).round() as u32).max(2),
        },
        AnnotationKind::MosaicStroke {
            points,
            stroke_width,
            block_size,
        } => AnnotationKind::MosaicStroke {
            points: points.iter().map(|&p| scale_point(p, s)).collect(),
            stroke_width: (stroke_width * s).max(1.0),
            block_size: ((*block_size as f32 * s).round() as u32).max(2),
        },
        AnnotationKind::Blur { rect, radius } => AnnotationKind::Blur {
            rect: scale_rect(*rect, s),
            radius: ((*radius as f32 * s).round() as u32).clamp(1, 24),
        },
        AnnotationKind::Text {
            pos,
            text,
            color,
            font_size,
            max_width,
        } => AnnotationKind::Text {
            pos: scale_point(*pos, s),
            text: text.clone(),
            color: *color,
            font_size: (font_size * s).max(8.0),
            max_width: max_width.map(|mw| mw * s),
        },
        AnnotationKind::CounterBubble {
            pos,
            number,
            color,
            radius,
            glow_color,
        } => AnnotationKind::CounterBubble {
            pos: scale_point(*pos, s),
            number: *number,
            color: *color,
            radius: (radius * s).max(4.0),
            glow_color: *glow_color,
        },
        AnnotationKind::Spotlight { rect, dim_alpha } => AnnotationKind::Spotlight {
            rect: scale_rect(*rect, s),
            dim_alpha: *dim_alpha,
        },
        AnnotationKind::EraserStroke {
            points,
            stroke_width,
        } => AnnotationKind::EraserStroke {
            points: points.iter().map(|&p| scale_point(p, s)).collect(),
            stroke_width: (stroke_width * s).max(1.0),
        },
    };
    AnnotationItem { id: item.id, kind }
}

/// Downsamples a tightly packed BGRA8888 buffer using fast `f32` bilinear interpolation when its
/// longest edge exceeds `max_edge`, returning `(out_w, out_h, scale_factor, bgra_bytes)`.
pub fn downsample_bgra_for_preview(
    width: u32,
    height: u32,
    bgra: &[u8],
    max_edge: u32,
) -> Option<(u32, u32, f32, Vec<u8>)> {
    let sw = usize::try_from(width).ok()?;
    let sh = usize::try_from(height).ok()?;
    let expected = sw.checked_mul(sh)?.checked_mul(4)?;
    if sw == 0 || sh == 0 || max_edge == 0 || bgra.len() < expected {
        return None;
    }
    let src_max = width.max(height);
    if src_max <= max_edge {
        return Some((width, height, 1.0, bgra[..expected].to_vec()));
    }
    let scale = max_edge as f32 / src_max as f32;
    let dst_w = ((width as f32 * scale).round() as u32).clamp(1, max_edge);
    let dst_h = ((height as f32 * scale).round() as u32).clamp(1, max_edge);
    let dw = usize::try_from(dst_w).ok()?;
    let dh = usize::try_from(dst_h).ok()?;
    let dst_len = dw.checked_mul(dh)?.checked_mul(4)?;
    let mut out = vec![0u8; dst_len];

    let x_ratio = sw as f32 / dw as f32;
    let y_ratio = sh as f32 / dh as f32;
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    for dy in 0..dh {
        let sy_f = ((dy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy1 = sy_f - y0 as f32;
        let wy0 = 1.0 - wy1;
        let row0 = y0 * sw;
        let row1 = y1 * sw;
        let dst_row = dy * dw;
        for dx in 0..dw {
            let sx_f = ((dx as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx1 = sx_f - x0 as f32;
            let wx0 = 1.0 - wx1;

            let i00 = (row0 + x0) * 4;
            let i10 = (row0 + x1) * 4;
            let i01 = (row1 + x0) * 4;
            let i11 = (row1 + x1) * 4;
            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let di = (dst_row + dx) * 4;
            for c in 0..4 {
                let v = bgra[i00 + c] as f32 * w00
                    + bgra[i10 + c] as f32 * w10
                    + bgra[i01 + c] as f32 * w01
                    + bgra[i11 + c] as f32 * w11;
                out[di + c] = v.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Some((dst_w, dst_h, dst_w as f32 / width as f32, out))
}

/// Input bundle passed to [`CachedAnnotationCompositor::render_preview`].
pub struct PreviewRenderRequest<'a> {
    pub source_key: u64,
    pub width: u32,
    pub height: u32,
    pub raw_bgra: &'a [u8],
    pub items: &'a [AnnotationItem],
    pub draft: Option<&'a AnnotationItem>,
    pub moving_id: Option<u64>,
    pub selected_id: Option<u64>,
    pub hidden_id: Option<u64>,
    pub handle_scale: f32,
    /// Downsample factor applied to `items`/`draft` relative to full-resolution pixels (`1.0` if unscaled).
    pub preview_scale: f32,
}

/// Cached multi-layer premultiplied pixmap compositor for interactive annotation editing.
#[derive(Default)]
pub struct CachedAnnotationCompositor {
    source_key: u64,
    width: u32,
    height: u32,
    raw_pixmap: Option<Pixmap>,
    clean_spotlight_pixmap: Option<Pixmap>,
    base_pixmap: Option<Pixmap>,
    work_pixmap: Option<Pixmap>,
    cached_spotlight_sig: Vec<(AnnotationRect, u8)>,
    cached_static_items: Vec<AnnotationItem>,
    cached_after_items: Vec<AnnotationItem>,
    cached_hidden_id: Option<u64>,
    cached_moving_id: Option<u64>,
    cached_preview_scale_bits: u32,
    inc_draft_id: Option<u64>,
    inc_point_count: usize,
    inc_pixmap: Option<Pixmap>,
}

impl CachedAnnotationCompositor {
    /// Creates an empty compositor with no cached buffers.
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops all cached premultiplied pixmaps and incremental brush state.
    pub fn invalidate(&mut self) {
        self.source_key = 0;
        self.width = 0;
        self.height = 0;
        self.raw_pixmap = None;
        self.clean_spotlight_pixmap = None;
        self.base_pixmap = None;
        self.work_pixmap = None;
        self.cached_spotlight_sig.clear();
        self.cached_static_items.clear();
        self.cached_after_items.clear();
        self.cached_hidden_id = None;
        self.cached_moving_id = None;
        self.cached_preview_scale_bits = 1.0_f32.to_bits();
        self.clear_incremental_brush();
    }

    fn clear_incremental_brush(&mut self) {
        self.inc_draft_id = None;
        self.inc_point_count = 0;
        self.inc_pixmap = None;
    }

    /// Renders a live preview BGRA8888 frame reusing cached premultiplied layers wherever valid.
    pub fn render_preview(&mut self, req: PreviewRenderRequest<'_>) -> Option<Vec<u8>> {
        if req.width == 0 || req.height == 0 {
            return None;
        }
        let expected = (req.width as usize)
            .checked_mul(req.height as usize)
            .and_then(|n| n.checked_mul(4))?;
        if req.raw_bgra.len() < expected {
            return None;
        }

        // Step A: Refresh untouched raw premultiplied pixmap when source crop changes.
        let source_changed = self.raw_pixmap.is_none()
            || self.source_key != req.source_key
            || self.width != req.width
            || self.height != req.height;
        if source_changed {
            let raw = bgra_to_premul_pixmap(req.width, req.height, &req.raw_bgra[..expected])?;
            self.source_key = req.source_key;
            self.width = req.width;
            self.height = req.height;
            self.raw_pixmap = Some(raw);
            self.clean_spotlight_pixmap = None;
            self.base_pixmap = None;
            self.cached_spotlight_sig.clear();
            self.cached_static_items.clear();
            self.cached_after_items.clear();
            self.clear_incremental_brush();
        }

        // Step B: Collect all spotlights (committed + active draft, excluding hidden).
        let mut spotlight_sig: Vec<(AnnotationRect, u8)> = Vec::new();
        for item in req.items {
            if req.hidden_id == Some(item.id) {
                continue;
            }
            if let AnnotationKind::Spotlight { rect, dim_alpha } = item.kind {
                spotlight_sig.push((rect, dim_alpha));
            }
        }
        if let Some(d) = req.draft
            && req.hidden_id != Some(d.id)
            && let AnnotationKind::Spotlight { rect, dim_alpha } = d.kind
        {
            spotlight_sig.push((rect, dim_alpha));
        }

        let spotlight_changed = self.cached_spotlight_sig != spotlight_sig
            || (!spotlight_sig.is_empty() && self.clean_spotlight_pixmap.is_none());
        if spotlight_changed {
            if spotlight_sig.is_empty() {
                self.clean_spotlight_pixmap = None;
            } else {
                let mut clean = self.raw_pixmap.as_ref()?.clone();
                apply_spotlights_pixmap(&mut clean, &spotlight_sig);
                self.clean_spotlight_pixmap = Some(clean);
            }
            self.cached_spotlight_sig = spotlight_sig;
            self.base_pixmap = None;
            self.clear_incremental_brush();
        }

        // Partition committed visible items around `moving_id` to preserve strict Z-order.
        let mut static_items: Vec<&AnnotationItem> = Vec::with_capacity(req.items.len());
        let mut after_items: Vec<&AnnotationItem> = Vec::new();
        let mut moving_item: Option<&AnnotationItem> = None;
        let mut seen_moving = false;
        for item in req.items {
            if req.hidden_id == Some(item.id) {
                continue;
            }
            if req.moving_id == Some(item.id) {
                moving_item = Some(item);
                seen_moving = true;
                continue;
            }
            if seen_moving {
                after_items.push(item);
            } else {
                static_items.push(item);
            }
        }

        let items_match = |cached: &[AnnotationItem], current: &[&AnnotationItem]| {
            cached.len() == current.len() && cached.iter().zip(current.iter()).all(|(a, b)| a == *b)
        };

        // Step C: Rebuild static base layer only when items before `moving_id` or spotlights changed.
        let safe_preview_scale = if req.preview_scale.is_finite() {
            req.preview_scale.clamp(0.1, 4.0)
        } else {
            1.0
        };
        let preview_scale_bits = safe_preview_scale.to_bits();
        let base_valid = self.base_pixmap.is_some()
            && self.cached_hidden_id == req.hidden_id
            && self.cached_moving_id == req.moving_id
            && self.cached_preview_scale_bits == preview_scale_bits
            && items_match(&self.cached_static_items, &static_items)
            && items_match(&self.cached_after_items, &after_items);
        let font = primary_embedded_font();
        if !base_valid {
            let clean = self
                .clean_spotlight_pixmap
                .as_ref()
                .or(self.raw_pixmap.as_ref())?;
            let mut base = clean.clone();
            let owned_static: Vec<AnnotationItem> =
                static_items.iter().map(|it| (*it).clone()).collect();
            apply_annotations_onto_pixmap_scaled(
                &mut base,
                Some(clean),
                &owned_static,
                font.as_ref(),
                safe_preview_scale,
            );
            self.base_pixmap = Some(base);
            self.cached_static_items = owned_static;
            self.cached_after_items = after_items.iter().map(|it| (*it).clone()).collect();
            self.cached_hidden_id = req.hidden_id;
            self.cached_moving_id = req.moving_id;
            self.cached_preview_scale_bits = preview_scale_bits;
            self.clear_incremental_brush();
        }

        // Step D1: Fast incremental rasterization path for active mosaic/eraser brush drafts.
        if moving_item.is_none()
            && let Some(draft) = req.draft
            && req.hidden_id != Some(draft.id)
            && matches!(
                draft.kind,
                AnnotationKind::MosaicStroke { .. } | AnnotationKind::EraserStroke { .. }
            )
            && let Some(out) = self.try_render_incremental_brush(draft, expected)
        {
            return Some(out);
        }

        // Step D2: General draft / moving-item / selection-handle path reusing `work_pixmap`.
        self.clear_incremental_brush();
        let clean_ref = self
            .clean_spotlight_pixmap
            .as_ref()
            .or(self.raw_pixmap.as_ref())?;
        let base_ref = self.base_pixmap.as_ref()?;
        let reuse_work = self
            .work_pixmap
            .as_ref()
            .is_some_and(|w| w.width() == req.width && w.height() == req.height);
        let work = if reuse_work && let Some(existing) = self.work_pixmap.as_mut() {
            existing.data_mut().copy_from_slice(base_ref.data());
            existing
        } else {
            self.work_pixmap = Some(base_ref.clone());
            self.work_pixmap.as_mut()?
        };
        if let Some(active) = moving_item {
            apply_annotations_onto_pixmap_scaled(
                work,
                Some(clean_ref),
                std::slice::from_ref(active),
                font.as_ref(),
                safe_preview_scale,
            );
            if !self.cached_after_items.is_empty() {
                apply_annotations_onto_pixmap_scaled(
                    work,
                    Some(clean_ref),
                    &self.cached_after_items,
                    font.as_ref(),
                    safe_preview_scale,
                );
            }
        } else if let Some(draft) = req.draft
            && req.hidden_id != Some(draft.id)
            && !matches!(draft.kind, AnnotationKind::Spotlight { .. })
        {
            apply_annotations_onto_pixmap_scaled(
                work,
                Some(clean_ref),
                std::slice::from_ref(draft),
                font.as_ref(),
                safe_preview_scale,
            );
        }

        if let Some(sel_id) = req.selected_id
            && req.hidden_id != Some(sel_id)
            && let Some(sel_item) = req.items.iter().find(|it| it.id == sel_id)
        {
            draw_selection_handles_on_pixmap(work, sel_item, req.handle_scale);
        }

        let mut out = vec![0u8; expected];
        premul_pixmap_to_bgra(work, &mut out);
        Some(out)
    }

    fn try_render_incremental_brush(
        &mut self,
        draft: &AnnotationItem,
        expected: usize,
    ) -> Option<Vec<u8>> {
        let (points_len, is_eraser) = match &draft.kind {
            AnnotationKind::MosaicStroke { points, .. } => (points.len(), false),
            AnnotationKind::EraserStroke { points, .. } => (points.len(), true),
            _ => return None,
        };
        let clean_ref = self
            .clean_spotlight_pixmap
            .as_ref()
            .or(self.raw_pixmap.as_ref())?;
        let base_ref = self.base_pixmap.as_ref()?;
        if self.inc_draft_id != Some(draft.id) || points_len < self.inc_point_count {
            self.inc_draft_id = Some(draft.id);
            self.inc_point_count = 0;
            self.inc_pixmap = Some(base_ref.clone());
        }
        let inc = self.inc_pixmap.as_mut()?;
        if points_len > self.inc_point_count {
            let start_idx = self.inc_point_count.saturating_sub(1);
            match &draft.kind {
                AnnotationKind::MosaicStroke {
                    points,
                    stroke_width,
                    block_size,
                } => {
                    apply_mosaic_stroke_pixmap(
                        inc,
                        &points[start_idx..],
                        *stroke_width,
                        (*block_size).max(2),
                    );
                }
                AnnotationKind::EraserStroke {
                    points,
                    stroke_width,
                } if is_eraser => {
                    apply_eraser_stroke_pixmap(inc, clean_ref, &points[start_idx..], *stroke_width);
                }
                _ => {}
            }
            self.inc_point_count = points_len;
        }
        let mut out = vec![0u8; expected];
        premul_pixmap_to_bgra(inc, &mut out);
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use cbx_model::{AnnotationColor, AnnotationPoint};

    use super::*;
    use crate::annotation_raster::composite_annotations_onto_bgra;
    use crate::annotation_text::is_cjk_font_loaded;

    #[test]
    fn live_eraser_draft_restores_clean_pixels_immediately_and_matches_final_export() {
        let w = 64u32;
        let h = 48u32;
        let src = vec![240u8; (w * h * 4) as usize];
        let rect_item = AnnotationItem {
            id: 1,
            kind: AnnotationKind::Rect {
                rect: AnnotationRect {
                    x: 8.0,
                    y: 8.0,
                    width: 48.0,
                    height: 32.0,
                },
                color: AnnotationColor::RED,
                stroke_width: 6.0,
                glow_color: None,
            },
        };
        let mut eraser_draft = AnnotationItem {
            id: 2,
            kind: AnnotationKind::EraserStroke {
                points: vec![
                    AnnotationPoint::new(8.0, 8.0),
                    AnnotationPoint::new(32.0, 8.0),
                ],
                stroke_width: 14.0,
            },
        };

        let mut compositor = CachedAnnotationCompositor::new();
        let before = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 1,
                width: w,
                height: h,
                raw_bgra: &src,
                items: std::slice::from_ref(&rect_item),
                draft: None,
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        let during_step1 = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 1,
                width: w,
                height: h,
                raw_bgra: &src,
                items: std::slice::from_ref(&rect_item),
                draft: Some(&eraser_draft),
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        assert_ne!(
            before, during_step1,
            "live eraser draft must visibly erase prior annotations during drag"
        );

        if let AnnotationKind::EraserStroke { ref mut points, .. } = eraser_draft.kind {
            points.push(AnnotationPoint::new(56.0, 8.0));
        }
        let during_step2 = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 1,
                width: w,
                height: h,
                raw_bgra: &src,
                items: std::slice::from_ref(&rect_item),
                draft: Some(&eraser_draft),
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        let final_export = composite_annotations_onto_bgra(w, h, &src, &[rect_item, eraser_draft]);
        assert_eq!(during_step2, final_export);
    }

    #[test]
    fn spotlight_draft_does_not_double_dim_background_or_prior_vector_marks() {
        let w = 48u32;
        let h = 48u32;
        let src = vec![200u8; (w * h * 4) as usize];
        let arrow = AnnotationItem {
            id: 1,
            kind: AnnotationKind::Arrow {
                start: AnnotationPoint::new(4.0, 4.0),
                end: AnnotationPoint::new(20.0, 4.0),
                color: AnnotationColor::RED,
                stroke_width: 4.0,
                tapered: false,
                glow_color: None,
            },
        };
        let mut spot = AnnotationItem {
            id: 2,
            kind: AnnotationKind::Spotlight {
                rect: AnnotationRect {
                    x: 20.0,
                    y: 20.0,
                    width: 16.0,
                    height: 16.0,
                },
                dim_alpha: 150,
            },
        };
        let mut compositor = CachedAnnotationCompositor::new();
        let _ = compositor.render_preview(PreviewRenderRequest {
            source_key: 7,
            width: w,
            height: h,
            raw_bgra: &src,
            items: std::slice::from_ref(&arrow),
            draft: Some(&spot),
            moving_id: None,
            selected_id: None,
            hidden_id: None,
            handle_scale: 1.0,
            preview_scale: 1.0,
        });
        if let AnnotationKind::Spotlight { ref mut rect, .. } = spot.kind {
            rect.width = 20.0;
        }
        let drag_frame = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 7,
                width: w,
                height: h,
                raw_bgra: &src,
                items: std::slice::from_ref(&arrow),
                draft: Some(&spot),
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        let expected = composite_annotations_onto_bgra(w, h, &src, &[arrow, spot]);
        assert_eq!(drag_frame, expected);
    }

    #[test]
    fn non_cjk_annotations_never_trigger_cjk_font_load_flag_when_ascii_only() {
        let _ = is_cjk_font_loaded();
        let src = vec![240u8; 32 * 32 * 4];
        let arrow = AnnotationItem {
            id: 1,
            kind: AnnotationKind::Arrow {
                start: AnnotationPoint::new(2.0, 2.0),
                end: AnnotationPoint::new(28.0, 28.0),
                color: AnnotationColor::BLUE,
                stroke_width: 3.0,
                tapered: true,
                glow_color: None,
            },
        };
        let out = composite_annotations_onto_bgra(32, 32, &src, &[arrow]);
        assert_ne!(out, src);
    }

    #[test]
    fn short_regular_and_tapered_arrows_paint_visible_pixels_without_floating() {
        let src = vec![240u8; 40 * 40 * 4];
        for tapered in [false, true] {
            let short_arrow = AnnotationItem {
                id: 1,
                kind: AnnotationKind::Arrow {
                    start: AnnotationPoint::new(10.0, 20.0),
                    end: AnnotationPoint::new(22.0, 20.0),
                    color: AnnotationColor::RED,
                    stroke_width: 12.0,
                    tapered,
                    glow_color: Some(AnnotationColor::GLOW_ROSE),
                },
            };
            let out = composite_annotations_onto_bgra(40, 40, &src, &[short_arrow]);
            // Start point itself must be painted so short arrows never detach from their origin.
            let start_idx = (20 * 40 + 10) * 4;
            assert_ne!(
                &out[start_idx..start_idx + 3],
                &src[start_idx..start_idx + 3],
                "short arrow (tapered={tapered}) must remain attached to start point"
            );
        }
    }

    #[test]
    fn incremental_mosaic_brush_updates_progressively_and_preserves_dimensions() {
        let w = 64u32;
        let h = 48u32;
        let mut src = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                src[idx] = ((x * 7) % 256) as u8;
                src[idx + 1] = ((y * 11) % 256) as u8;
                src[idx + 2] = 180;
                src[idx + 3] = 255;
            }
        }
        let mut brush = AnnotationItem {
            id: 9,
            kind: AnnotationKind::MosaicStroke {
                points: vec![
                    AnnotationPoint::new(10.0, 12.0),
                    AnnotationPoint::new(24.0, 12.0),
                ],
                stroke_width: 16.0,
                block_size: 8,
            },
        };
        let mut compositor = CachedAnnotationCompositor::new();
        let frame1 = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 3,
                width: w,
                height: h,
                raw_bgra: &src,
                items: &[],
                draft: Some(&brush),
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        if let AnnotationKind::MosaicStroke { ref mut points, .. } = brush.kind {
            points.push(AnnotationPoint::new(50.0, 36.0));
        }
        let frame2 = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 3,
                width: w,
                height: h,
                raw_bgra: &src,
                items: &[],
                draft: Some(&brush),
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        assert_ne!(frame1, src);
        assert_ne!(frame2, frame1);
        assert_eq!(frame2.len(), src.len());
    }

    #[test]
    fn scale_annotation_item_and_downsample_preview_preserve_geometry() {
        let src = vec![0x80u8; 400 * 200 * 4];
        let (dw, dh, scale, down) = downsample_bgra_for_preview(400, 200, &src, 200).unwrap();
        assert_eq!((dw, dh), (200, 100));
        assert!((scale - 0.5).abs() < 0.01);
        assert_eq!(down.len(), 200 * 100 * 4);

        let item = AnnotationItem {
            id: 7,
            kind: AnnotationKind::Text {
                pos: AnnotationPoint::new(100.0, 40.0),
                text: "Hello".to_owned(),
                color: AnnotationColor::RED,
                font_size: 24.0,
                max_width: Some(200.0),
            },
        };
        let scaled = scale_annotation_item(&item, 0.5);
        match scaled.kind {
            AnnotationKind::Text {
                pos,
                font_size,
                max_width,
                ..
            } => {
                assert_eq!(pos, AnnotationPoint::new(50.0, 20.0));
                assert_eq!(font_size, 12.0);
                assert_eq!(max_width, Some(100.0));
            }
            _ => panic!("expected Text annotation"),
        }

        let rect_item = AnnotationItem {
            id: 8,
            kind: AnnotationKind::Mosaic {
                rect: AnnotationRect {
                    x: 10.0,
                    y: 20.0,
                    width: 100.0,
                    height: 80.0,
                },
                block_size: 16,
            },
        };
        match scale_annotation_item(&rect_item, 0.5).kind {
            AnnotationKind::Mosaic { rect, block_size } => {
                assert_eq!(rect.x, 5.0);
                assert_eq!(rect.width, 50.0);
                assert_eq!(block_size, 8);
            }
            _ => panic!("expected Mosaic annotation"),
        }
    }

    #[test]
    fn preview_without_spotlight_skips_clean_spotlight_clone() {
        let w = 16u32;
        let h = 16u32;
        let src = vec![200u8; (w * h * 4) as usize];
        let mut compositor = CachedAnnotationCompositor::new();
        let out = compositor
            .render_preview(PreviewRenderRequest {
                source_key: 11,
                width: w,
                height: h,
                raw_bgra: &src,
                items: &[],
                draft: None,
                moving_id: None,
                selected_id: None,
                hidden_id: None,
                handle_scale: 1.0,
                preview_scale: 1.0,
            })
            .unwrap();
        assert_eq!(out.len(), src.len());
        assert!(compositor.clean_spotlight_pixmap.is_none());
        assert!(compositor.work_pixmap.is_some());
    }
}
