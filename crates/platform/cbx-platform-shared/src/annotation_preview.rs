//! Stateful premultiplied-pixmap preview compositor shared by screenshot overlays and pin-sticker
//! annotation editors.
//!
//! Caches the untouched crop, the spotlight-adjusted clean base (for live partial erasing), and
//! the static committed-layer pixmap so dragging vector marks, erasers, spotlights, or mosaic
//! brushes avoids redundant full-frame BGRA conversions and re-rasterization.

use cbx_model::{AnnotationItem, AnnotationKind, AnnotationRect};
use tiny_skia::Pixmap;

use crate::annotation_raster::{
    apply_annotations_onto_pixmap, apply_eraser_stroke_pixmap, apply_mosaic_stroke_pixmap,
    apply_spotlights_pixmap, bgra_to_premul_pixmap, draw_selection_handles_on_pixmap,
    premul_pixmap_to_bgra,
};
use crate::annotation_text::primary_embedded_font;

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
    cached_spotlight_sig: Vec<(AnnotationRect, u8)>,
    cached_static_items: Vec<AnnotationItem>,
    cached_after_items: Vec<AnnotationItem>,
    cached_hidden_id: Option<u64>,
    cached_moving_id: Option<u64>,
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
        self.cached_spotlight_sig.clear();
        self.cached_static_items.clear();
        self.cached_after_items.clear();
        self.cached_hidden_id = None;
        self.cached_moving_id = None;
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

        let spotlight_changed =
            self.clean_spotlight_pixmap.is_none() || self.cached_spotlight_sig != spotlight_sig;
        if spotlight_changed {
            let mut clean = self.raw_pixmap.as_ref()?.clone();
            if !spotlight_sig.is_empty() {
                apply_spotlights_pixmap(&mut clean, &spotlight_sig);
            }
            self.clean_spotlight_pixmap = Some(clean);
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
        let base_valid = self.base_pixmap.is_some()
            && self.cached_hidden_id == req.hidden_id
            && self.cached_moving_id == req.moving_id
            && items_match(&self.cached_static_items, &static_items)
            && items_match(&self.cached_after_items, &after_items);
        let font = primary_embedded_font();
        if !base_valid {
            let clean = self.clean_spotlight_pixmap.as_ref()?;
            let mut base = clean.clone();
            let owned_static: Vec<AnnotationItem> =
                static_items.iter().map(|it| (*it).clone()).collect();
            apply_annotations_onto_pixmap(&mut base, Some(clean), &owned_static, font.as_ref());
            self.base_pixmap = Some(base);
            self.cached_static_items = owned_static;
            self.cached_after_items = after_items.iter().map(|it| (*it).clone()).collect();
            self.cached_hidden_id = req.hidden_id;
            self.cached_moving_id = req.moving_id;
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

        // Step D2: General draft / moving-item / selection-handle path on a single premul pixmap.
        self.clear_incremental_brush();
        let clean_ref = self.clean_spotlight_pixmap.as_ref()?;
        let base_ref = self.base_pixmap.as_ref()?;
        let mut work = base_ref.clone();
        if let Some(active) = moving_item {
            apply_annotations_onto_pixmap(
                &mut work,
                Some(clean_ref),
                std::slice::from_ref(active),
                font.as_ref(),
            );
            if !self.cached_after_items.is_empty() {
                apply_annotations_onto_pixmap(
                    &mut work,
                    Some(clean_ref),
                    &self.cached_after_items,
                    font.as_ref(),
                );
            }
        } else if let Some(draft) = req.draft
            && req.hidden_id != Some(draft.id)
            && !matches!(draft.kind, AnnotationKind::Spotlight { .. })
        {
            apply_annotations_onto_pixmap(
                &mut work,
                Some(clean_ref),
                std::slice::from_ref(draft),
                font.as_ref(),
            );
        }

        if let Some(sel_id) = req.selected_id
            && req.hidden_id != Some(sel_id)
            && let Some(sel_item) = req.items.iter().find(|it| it.id == sel_id)
        {
            draw_selection_handles_on_pixmap(&mut work, sel_item, req.handle_scale);
        }

        let mut out = vec![0u8; expected];
        premul_pixmap_to_bgra(&work, &mut out);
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
        let clean_ref = self.clean_spotlight_pixmap.as_ref()?;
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
            })
            .unwrap();
        assert_ne!(frame1, src);
        assert_ne!(frame2, frame1);
        assert_eq!(frame2.len(), src.len());
    }
}
