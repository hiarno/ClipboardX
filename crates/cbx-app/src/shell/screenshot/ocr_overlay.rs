//! On-image interactive OCR text selection layer rendered directly over the active screenshot
//! selection rectangle.
//!
//! Supports click-to-select, Cmd/Ctrl-click multi-select, Shift-click range select, drag-to-select
//! (reading-order range or rubber-band intersection), double-click instant line copy, and
//! Cmd/Ctrl+C copying of selected blocks formatted according to the active [`OcrLayoutMode`].

use cbx_model::{OcrLayoutMode, OcrNormalizedRect, OcrTextBlock, SelectionRect};
use cbx_platform_shared::ocr_layout::{format_ocr_blocks, sort_ocr_block_indices};
use cbx_ui_primitives::ThemePalette;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Window, div,
    hsla, px,
};

use crate::platform_bridge::primary_modifier_is_command;
use crate::shell::screenshot::overlay_view::ScreenshotOverlayView;
use crate::t;

const HIT_TOLERANCE_NORM: f32 = 0.008;
const DRAG_ACTIVATION_NORM: f32 = 0.006;

/// Pure interactive state for on-image OCR text block selection.
#[derive(Debug, Default, Clone)]
pub(super) struct OcrImageSelectionState {
    pub(super) blocks: Vec<OcrTextBlock>,
    pub(super) selected_indices: Vec<usize>,
    pub(super) hovered_index: Option<usize>,
    pub(super) anchor_index: Option<usize>,
    pub(super) drag_origin: Option<(f32, f32)>,
    pub(super) drag_current: Option<(f32, f32)>,
    pub(super) dragging: bool,
}

impl OcrImageSelectionState {
    pub(super) fn reset(&mut self) {
        self.blocks.clear();
        self.selected_indices.clear();
        self.hovered_index = None;
        self.anchor_index = None;
        self.drag_origin = None;
        self.drag_current = None;
        self.dragging = false;
    }

    /// Replaces `blocks` in deterministic reading order and clears any stale selection state.
    pub(super) fn set_blocks(&mut self, blocks: Vec<OcrTextBlock>) {
        let order = sort_ocr_block_indices(&blocks);
        let ordered: Vec<OcrTextBlock> = order
            .into_iter()
            .filter_map(|i| blocks.get(i).cloned())
            .collect();
        self.blocks = ordered;
        self.selected_indices.clear();
        self.hovered_index = None;
        self.anchor_index = None;
        self.drag_origin = None;
        self.drag_current = None;
        self.dragging = false;
    }

    pub(super) fn has_blocks(&self) -> bool {
        !self.blocks.is_empty()
    }

    pub(super) fn selected_count(&self) -> usize {
        self.selected_indices.len()
    }

    pub(super) fn is_selected(&self, idx: usize) -> bool {
        self.selected_indices.binary_search(&idx).is_ok()
    }

    /// Formats the currently selected blocks according to `mode`, returning `None` when no block
    /// is selected on the image.
    pub(super) fn selected_text(&self, mode: OcrLayoutMode) -> Option<String> {
        if self.selected_indices.is_empty() {
            return None;
        }
        let chosen: Vec<OcrTextBlock> = self
            .selected_indices
            .iter()
            .filter_map(|&idx| self.blocks.get(idx).cloned())
            .collect();
        let formatted = format_ocr_blocks(&chosen, mode);
        (!formatted.trim().is_empty()).then_some(formatted)
    }

    /// Hit-tests normalized `(nx, ny)` in `[0.0, 1.0]` against recognized blocks with a small
    /// tolerance margin to make thin single lines easy to click.
    pub(super) fn hit_test(&self, nx: f32, ny: f32) -> Option<usize> {
        if let Some(exact) = self
            .blocks
            .iter()
            .position(|b| b.bounds.contains_point(nx, ny))
        {
            return Some(exact);
        }
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| {
                let expanded = OcrNormalizedRect::clamped(
                    b.bounds.x - HIT_TOLERANCE_NORM,
                    b.bounds.y - HIT_TOLERANCE_NORM,
                    b.bounds.width + HIT_TOLERANCE_NORM * 2.0,
                    b.bounds.height + HIT_TOLERANCE_NORM * 2.0,
                );
                if expanded.contains_point(nx, ny) {
                    let dx = nx - b.bounds.mid_x();
                    let dy = ny - b.bounds.mid_y();
                    Some((idx, dx * dx + dy * dy))
                } else {
                    None
                }
            })
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(idx, _)| idx)
    }

    /// Computes the block indices selected by dragging from `origin` to `current`.
    ///
    /// When both endpoints hit recognized blocks across multiple lines, selects the contiguous
    /// reading-order span between them (like Live Text); otherwise selects every block whose
    /// bounding box intersects the drag rectangle.
    pub(super) fn compute_drag_selection(
        &self,
        origin: (f32, f32),
        current: (f32, f32),
    ) -> Vec<usize> {
        let min_x = origin.0.min(current.0);
        let max_x = origin.0.max(current.0);
        let min_y = origin.1.min(current.1);
        let max_y = origin.1.max(current.1);
        let drag_rect = OcrNormalizedRect::clamped(min_x, min_y, max_x - min_x, max_y - min_y);

        if let (Some(start_idx), Some(end_idx)) = (
            self.hit_test(origin.0, origin.1),
            self.hit_test(current.0, current.1),
        ) {
            let lo = start_idx.min(end_idx);
            let hi = start_idx.max(end_idx);
            return (lo..=hi).collect();
        }

        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(idx, b)| b.bounds.intersects(drag_rect).then_some(idx))
            .collect()
    }

    /// Applies a single click at normalized `(nx, ny)`, respecting Shift range selection and
    /// primary-modifier toggle selection.
    pub(super) fn apply_click(&mut self, nx: f32, ny: f32, toggle_mod: bool, shift_mod: bool) {
        let Some(hit) = self.hit_test(nx, ny) else {
            if !toggle_mod && !shift_mod {
                self.selected_indices.clear();
                self.anchor_index = None;
            }
            return;
        };

        if shift_mod && let Some(anchor) = self.anchor_index {
            let lo = anchor.min(hit);
            let hi = anchor.max(hit);
            self.selected_indices = (lo..=hi).collect();
        } else if toggle_mod {
            match self.selected_indices.binary_search(&hit) {
                Ok(pos) => {
                    self.selected_indices.remove(pos);
                }
                Err(pos) => {
                    self.selected_indices.insert(pos, hit);
                }
            }
            self.anchor_index = Some(hit);
        } else {
            self.selected_indices = vec![hit];
            self.anchor_index = Some(hit);
        }
    }

    pub(super) fn drag_rect_normalized(&self) -> Option<OcrNormalizedRect> {
        if !self.dragging {
            return None;
        }
        let origin = self.drag_origin?;
        let current = self.drag_current?;
        let x = origin.0.min(current.0);
        let y = origin.1.min(current.1);
        let w = (origin.0 - current.0).abs();
        let h = (origin.1 - current.1).abs();
        if w < DRAG_ACTIVATION_NORM && h < DRAG_ACTIVATION_NORM {
            return None;
        }
        Some(OcrNormalizedRect::clamped(x, y, w, h))
    }
}

impl ScreenshotOverlayView {
    /// Converts a window-local logical point `(lx, ly)` into normalized `[0.0, 1.0]` coordinates
    /// inside `selection`, clamped for active drags or returning `None` when outside.
    fn local_point_to_ocr_norm(
        &self,
        selection: SelectionRect,
        lx: f32,
        ly: f32,
        clamp_outside: bool,
    ) -> Option<(f32, f32)> {
        let (sx, sy, sw, sh) = self.selection_to_local_bounds(selection);
        if sw <= 1.0 || sh <= 1.0 {
            return None;
        }
        let raw_x = (lx - sx) / sw;
        let raw_y = (ly - sy) / sh;
        if !clamp_outside && (!(0.0..=1.0).contains(&raw_x) || !(0.0..=1.0).contains(&raw_y)) {
            return None;
        }
        Some((raw_x.clamp(0.0, 1.0), raw_y.clamp(0.0, 1.0)))
    }

    fn selection_to_local_bounds(&self, rect: SelectionRect) -> (f32, f32, f32, f32) {
        let scale = self.safe_scale();
        (
            (rect.x.saturating_sub(self.frame.bounds.0)) as f32 / scale,
            (rect.y.saturating_sub(self.frame.bounds.1)) as f32 / scale,
            (rect.width as f32 / scale).max(1.0),
            (rect.height as f32 / scale).max(1.0),
        )
    }

    /// Renders the interactive on-image OCR highlight boxes and rubber-band drag box directly
    /// over `selection` whenever structured OCR blocks are ready.
    pub(super) fn render_ocr_image_overlay(
        &self,
        selection: SelectionRect,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if !self.ocr_panel.is_open() || !self.ocr_panel.image_sel.has_blocks() {
            return None;
        }

        let (sx, sy, sw, sh) = self.selection_to_local_bounds(selection);
        let mut layer = div()
            .id("screenshot-ocr-image-overlay")
            .debug_selector(|| "screenshot-ocr-image-overlay".to_owned())
            .absolute()
            .left(px(sx))
            .top(px(sy))
            .w(px(sw))
            .h(px(sh))
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                    this.handle_ocr_overlay_mouse_down(selection, ev, window, cx);
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _window, cx| {
                this.handle_ocr_overlay_mouse_move(selection, ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseUpEvent, _window, cx| {
                    this.handle_ocr_overlay_mouse_up(selection, ev, cx);
                }),
            );

        for (idx, block) in self.ocr_panel.image_sel.blocks.iter().enumerate() {
            let bx = block.bounds.x * sw;
            let by = block.bounds.y * sh;
            let bw = (block.bounds.width * sw).max(4.0);
            let bh = (block.bounds.height * sh).max(4.0);
            let is_selected = self.ocr_panel.image_sel.is_selected(idx);
            let is_hovered = self.ocr_panel.image_sel.hovered_index == Some(idx);

            let (fill, border) = if is_selected {
                (hsla(0.59, 0.90, 0.56, 0.34), hsla(0.59, 0.95, 0.62, 0.92))
            } else if is_hovered {
                (hsla(0.59, 0.85, 0.62, 0.22), hsla(0.59, 0.90, 0.64, 0.78))
            } else {
                (hsla(0.59, 0.65, 0.70, 0.08), hsla(0.59, 0.70, 0.68, 0.32))
            };

            layer = layer.child(
                div()
                    .id(("ss-ocr-block", idx))
                    .debug_selector(move || format!("ss-ocr-block-{idx}"))
                    .absolute()
                    .left(px(bx))
                    .top(px(by))
                    .w(px(bw))
                    .h(px(bh))
                    .rounded(px(2.5))
                    .bg(fill)
                    .border_1()
                    .border_color(border),
            );
        }

        if let Some(drag_rect) = self.ocr_panel.image_sel.drag_rect_normalized() {
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(drag_rect.x * sw))
                    .top(px(drag_rect.y * sh))
                    .w(px((drag_rect.width * sw).max(1.0)))
                    .h(px((drag_rect.height * sh).max(1.0)))
                    .rounded(px(2.0))
                    .bg(hsla(0.59, 0.90, 0.58, 0.16))
                    .border_1()
                    .border_color(palette.accent_blue),
            );
        }

        Some(layer.into_any_element())
    }

    fn handle_ocr_overlay_mouse_down(
        &mut self,
        selection: SelectionRect,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        let Some((nx, ny)) = self.local_point_to_ocr_norm(selection, lx, ly, true) else {
            return;
        };

        let toggle_mod = if primary_modifier_is_command() {
            ev.modifiers.platform
        } else {
            ev.modifiers.control
        };

        // Double-clicking any recognized block copies that line immediately for fast single-line pickup.
        if ev.click_count >= 2
            && let Some(hit) = self.ocr_panel.image_sel.hit_test(nx, ny)
            && let Some(block) = self.ocr_panel.image_sel.blocks.get(hit)
        {
            let text = block.text.trim().to_owned();
            if !text.is_empty() {
                self.ocr_panel.image_sel.selected_indices = vec![hit];
                self.ocr_panel.image_sel.anchor_index = Some(hit);
                self.write_ocr_snippet_to_clipboard(
                    text,
                    t!("screenshot.ocr_panel.block_copied_toast").into_owned(),
                    false,
                    window,
                    cx,
                );
            }
            cx.stop_propagation();
            return;
        }

        self.ocr_panel.image_sel.drag_origin = Some((nx, ny));
        self.ocr_panel.image_sel.drag_current = Some((nx, ny));
        self.ocr_panel.image_sel.dragging = true;
        self.ocr_panel
            .image_sel
            .apply_click(nx, ny, toggle_mod, ev.modifiers.shift);
        cx.notify();
        cx.stop_propagation();
    }

    fn handle_ocr_overlay_mouse_move(
        &mut self,
        selection: SelectionRect,
        ev: &MouseMoveEvent,
        cx: &mut Context<'_, Self>,
    ) {
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        if self.ocr_panel.image_sel.dragging {
            if let Some((nx, ny)) = self.local_point_to_ocr_norm(selection, lx, ly, true) {
                self.ocr_panel.image_sel.drag_current = Some((nx, ny));
                if let Some(origin) = self.ocr_panel.image_sel.drag_origin {
                    let moved =
                        (nx - origin.0).abs().max((ny - origin.1).abs()) >= DRAG_ACTIVATION_NORM;
                    if moved {
                        let picked = self
                            .ocr_panel
                            .image_sel
                            .compute_drag_selection(origin, (nx, ny));
                        self.ocr_panel.image_sel.selected_indices = picked;
                    }
                }
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        let next_hover = self
            .local_point_to_ocr_norm(selection, lx, ly, false)
            .and_then(|(nx, ny)| self.ocr_panel.image_sel.hit_test(nx, ny));
        if next_hover != self.ocr_panel.image_sel.hovered_index {
            self.ocr_panel.image_sel.hovered_index = next_hover;
            cx.notify();
        }
    }

    fn handle_ocr_overlay_mouse_up(
        &mut self,
        selection: SelectionRect,
        ev: &MouseUpEvent,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.ocr_panel.image_sel.dragging {
            return;
        }
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        if let (Some(origin), Some((nx, ny))) = (
            self.ocr_panel.image_sel.drag_origin,
            self.local_point_to_ocr_norm(selection, lx, ly, true),
        ) {
            let moved = (nx - origin.0).abs().max((ny - origin.1).abs()) >= DRAG_ACTIVATION_NORM;
            if moved {
                let picked = self
                    .ocr_panel
                    .image_sel
                    .compute_drag_selection(origin, (nx, ny));
                self.ocr_panel.image_sel.selected_indices = picked;
            }
        }
        self.ocr_panel.image_sel.dragging = false;
        self.ocr_panel.image_sel.drag_origin = None;
        self.ocr_panel.image_sel.drag_current = None;
        cx.notify();
        cx.stop_propagation();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_blocks() -> Vec<OcrTextBlock> {
        vec![
            OcrTextBlock {
                text: "First line".to_owned(),
                bounds: OcrNormalizedRect::clamped(0.05, 0.10, 0.40, 0.08),
                confidence: 0.99,
            },
            OcrTextBlock {
                text: "Second line".to_owned(),
                bounds: OcrNormalizedRect::clamped(0.05, 0.25, 0.45, 0.08),
                confidence: 0.98,
            },
            OcrTextBlock {
                text: "Third line".to_owned(),
                bounds: OcrNormalizedRect::clamped(0.05, 0.40, 0.35, 0.08),
                confidence: 0.97,
            },
        ]
    }

    #[test]
    fn click_toggle_and_shift_range_selection_work_deterministically() {
        let mut sel = OcrImageSelectionState::default();
        sel.set_blocks(sample_blocks());

        sel.apply_click(0.10, 0.14, false, false);
        assert_eq!(sel.selected_indices, vec![0]);

        sel.apply_click(0.10, 0.44, false, true);
        assert_eq!(sel.selected_indices, vec![0, 1, 2]);

        sel.apply_click(0.10, 0.29, true, false);
        assert_eq!(sel.selected_indices, vec![0, 2]);
        assert_eq!(
            sel.selected_text(OcrLayoutMode::PreserveLines).as_deref(),
            Some("First line\nThird line")
        );

        // Clicking empty space clears selection.
        sel.apply_click(0.90, 0.90, false, false);
        assert!(sel.selected_indices.is_empty());
    }

    #[test]
    fn drag_selection_selects_intersecting_or_reading_order_range() {
        let mut sel = OcrImageSelectionState::default();
        sel.set_blocks(sample_blocks());

        let range = sel.compute_drag_selection((0.10, 0.14), (0.15, 0.44));
        assert_eq!(range, vec![0, 1, 2]);

        let rubber_band = sel.compute_drag_selection((0.01, 0.20), (0.60, 0.35));
        assert_eq!(rubber_band, vec![1]);
    }
}
