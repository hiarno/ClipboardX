//! Resize, transform-handle, and nudge helpers for [`AnnotationFsm`].

use super::{ANNOTATION_FONT_MAX, ANNOTATION_FONT_MIN, ActiveGesture, AnnotationFsm};
use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    AnnotationTool, ArrowEndpoint, ResizeHandle,
};

impl AnnotationFsm {
    /// Returns the topmost rect-based annotation ID and resize handle under `pos`.
    pub fn hit_test_rect_handle(&self, pos: AnnotationPoint) -> Option<(u64, ResizeHandle)> {
        let s = self.display_scale;
        if let Some(sel) = self.selected_id
            && let Some(item) = self.items.iter().find(|it| it.id == sel)
            && let Some(handle) = item.hit_test_rect_handle_with_scale(pos, 10.0, s)
        {
            return Some((sel, handle));
        }
        if self.tool == AnnotationTool::Select {
            return self.items.iter().rev().find_map(|it| {
                it.hit_test_rect_handle_with_scale(pos, 10.0, s)
                    .map(|h| (it.id, h))
            });
        }
        None
    }

    /// Returns the topmost arrow ID and endpoint handle under `pos`, preferring the active selection.
    pub fn hit_test_arrow_endpoint(&self, pos: AnnotationPoint) -> Option<(u64, ArrowEndpoint)> {
        let s = self.display_scale;
        if let Some(sel) = self.selected_id
            && let Some(item) = self.items.iter().find(|it| it.id == sel)
            && let Some(ep) = item.hit_test_arrow_endpoint_with_scale(pos, s)
        {
            return Some((sel, ep));
        }
        self.items.iter().rev().find_map(|it| {
            it.hit_test_arrow_endpoint_with_scale(pos, s)
                .map(|ep| (it.id, ep))
        })
    }

    /// Returns a rect, text, or freehand transform handle, preferring the current selection.
    pub fn hit_test_transform_handle(&self, pos: AnnotationPoint) -> Option<(u64, ResizeHandle)> {
        let s = self.display_scale;
        let hit_item = |it: &AnnotationItem| {
            it.hit_test_rect_handle_with_scale(pos, 10.0, s)
                .or_else(|| it.hit_test_text_handle_with_scale(pos, 10.0, s))
                .or_else(|| it.hit_test_freehand_handle_with_scale(pos, 10.0, s))
        };
        if let Some(sel) = self.selected_id
            && let Some(item) = self.items.iter().find(|it| it.id == sel)
            && let Some(handle) = hit_item(item)
        {
            return Some((sel, handle));
        }
        if self.tool == AnnotationTool::Select {
            return self
                .items
                .iter()
                .rev()
                .find_map(|it| hit_item(it).map(|h| (it.id, h)));
        }
        None
    }

    pub(super) fn begin_transform_handle(&mut self, item_id: u64, handle: ResizeHandle) {
        self.selected_id = Some(item_id);
        self.resize_snapshot = self.items.iter().find(|it| it.id == item_id).cloned();
        let gesture = match self.resize_snapshot.as_ref().map(|it| &it.kind) {
            Some(AnnotationKind::Text { .. }) => ActiveGesture::ResizingText {
                item_id,
                handle,
                pushed_undo: false,
            },
            Some(AnnotationKind::Freehand { .. } | AnnotationKind::MosaicStroke { .. }) => {
                ActiveGesture::ResizingFreehand {
                    item_id,
                    handle,
                    pushed_undo: false,
                }
            }
            _ => ActiveGesture::ResizingRect {
                item_id,
                handle,
                pushed_undo: false,
            },
        };
        self.gesture = Some(gesture);
    }

    pub fn pointer_move_with_modifiers(&mut self, pos: AnnotationPoint, shift_held: bool) {
        let Some(gesture) = self.gesture else {
            return;
        };
        match gesture {
            ActiveGesture::Drawing { anchor } => {
                if let Some(ref mut draft) = self.draft {
                    match &mut draft.kind {
                        AnnotationKind::Rect { rect, .. }
                        | AnnotationKind::Ellipse { rect, .. } => {
                            *rect = if shift_held {
                                cbx_model::snap_rect_square_from_anchor(anchor, pos)
                            } else {
                                AnnotationRect::from_points(anchor, pos)
                            };
                        }
                        AnnotationKind::Mosaic { rect, .. }
                        | AnnotationKind::Blur { rect, .. }
                        | AnnotationKind::Spotlight { rect, .. } => {
                            *rect = AnnotationRect::from_points(anchor, pos);
                        }
                        AnnotationKind::Arrow { end, .. }
                        | AnnotationKind::NumberedArrow { end, .. } => {
                            *end = if shift_held {
                                cbx_model::snap_arrow_endpoint_45_deg(anchor, pos)
                            } else {
                                pos
                            };
                        }
                        AnnotationKind::Freehand { points, .. }
                        | AnnotationKind::MosaicStroke { points, .. }
                        | AnnotationKind::EraserStroke { points, .. } => {
                            let should_push = points.last().is_none_or(|last| {
                                let dx = pos.x - last.x;
                                let dy = pos.y - last.y;
                                dx * dx + dy * dy >= 2.25
                            });
                            if should_push {
                                points.push(pos);
                            }
                        }
                        AnnotationKind::Text { .. } | AnnotationKind::CounterBubble { .. } => {}
                    }
                }
            }
            ActiveGesture::Moving {
                item_id,
                last_pos,
                pushed_undo,
            } => {
                let dx = pos.x - last_pos.x;
                let dy = pos.y - last_pos.y;
                if dx.abs() < 0.01 && dy.abs() < 0.01 {
                    return;
                }
                if !pushed_undo {
                    self.push_undo_snapshot();
                }
                if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
                    item.translate(dx, dy);
                }
                self.gesture = Some(ActiveGesture::Moving {
                    item_id,
                    last_pos: pos,
                    pushed_undo: true,
                });
            }
            ActiveGesture::ResizingArrow {
                item_id,
                endpoint,
                pushed_undo,
            } => {
                if !pushed_undo {
                    self.push_undo_snapshot();
                }
                if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
                    let target = if shift_held && let Some((start, end)) = item.arrow_endpoints() {
                        let anchor = match endpoint {
                            ArrowEndpoint::Start => end,
                            ArrowEndpoint::End => start,
                        };
                        cbx_model::snap_arrow_endpoint_45_deg(anchor, pos)
                    } else {
                        pos
                    };
                    let _ = item.set_arrow_endpoint(endpoint, target);
                }
                self.gesture = Some(ActiveGesture::ResizingArrow {
                    item_id,
                    endpoint,
                    pushed_undo: true,
                });
            }
            ActiveGesture::ResizingRect {
                item_id,
                handle,
                pushed_undo,
            } => {
                if !pushed_undo {
                    self.push_undo_snapshot();
                }
                if let Some(item) = self.items.iter_mut().find(|it| it.id == item_id) {
                    let _ = item.resize_rect_handle(handle, pos);
                }
                self.gesture = Some(ActiveGesture::ResizingRect {
                    item_id,
                    handle,
                    pushed_undo: true,
                });
            }
            ActiveGesture::ResizingText {
                item_id,
                handle,
                pushed_undo,
            }
            | ActiveGesture::ResizingFreehand {
                item_id,
                handle,
                pushed_undo,
            } => {
                if !pushed_undo {
                    self.push_undo_snapshot();
                }
                let snapshot = self.resize_snapshot.clone();
                let scale = self.display_scale;
                if let (Some(initial), Some(item)) = (
                    snapshot.as_ref(),
                    self.items.iter_mut().find(|it| it.id == item_id),
                ) {
                    if matches!(gesture, ActiveGesture::ResizingText { .. }) {
                        let _ = item.resize_text_handle(handle, pos, initial, scale);
                    } else {
                        let _ = item.resize_freehand_handle(handle, pos, initial);
                    }
                }
                self.gesture = Some(if matches!(gesture, ActiveGesture::ResizingText { .. }) {
                    ActiveGesture::ResizingText {
                        item_id,
                        handle,
                        pushed_undo: true,
                    }
                } else {
                    ActiveGesture::ResizingFreehand {
                        item_id,
                        handle,
                        pushed_undo: true,
                    }
                });
            }
        }
    }

    pub fn pointer_up(&mut self) {
        if let Some(draft) = self.draft.take()
            && draft.is_meaningful_draft()
        {
            self.push_undo_snapshot();
            let id = draft.id;
            let selectable = draft.is_scalable();
            self.items.push(draft);
            self.selected_id = selectable.then_some(id);
        }
        self.gesture = None;
        self.resize_snapshot = None;
    }

    /// Translates the selected annotation and records an undo snapshot.
    pub fn nudge_selected(&mut self, dx: f32, dy: f32) -> bool {
        if !dx.is_finite()
            || !dy.is_finite()
            || (dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON)
        {
            return false;
        }
        let Some(sel) = self.selected_id else {
            return false;
        };
        if !self.items.iter().any(|it| it.id == sel) {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel) {
            item.translate(dx, dy);
            true
        } else {
            false
        }
    }

    /// Returns text layout including optional wrap width for the annotation `id`.
    pub fn text_layout_by_id(
        &self,
        id: u64,
    ) -> Option<(AnnotationPoint, &str, AnnotationColor, f32, Option<f32>)> {
        self.items.iter().find_map(|it| {
            if it.id != id {
                return None;
            }
            match &it.kind {
                AnnotationKind::Text {
                    pos,
                    text,
                    color,
                    font_size,
                    max_width,
                } => Some((*pos, text.as_str(), *color, *font_size, *max_width)),
                _ => None,
            }
        })
    }

    /// Updates font size, origin, and wrap width of the text annotation `id`.
    pub fn set_text_font_and_width_by_id(
        &mut self,
        id: u64,
        font_size: f32,
        pos: AnnotationPoint,
        max_width: Option<f32>,
    ) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() || !font_size.is_finite() {
            return false;
        }
        if let Some(it) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text {
                pos: p,
                font_size: fs,
                max_width: mw,
                ..
            } = &mut it.kind
        {
            *p = pos;
            *fs = font_size.clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
            *mw = max_width.filter(|w| w.is_finite() && *w > 0.0);
            return true;
        }
        false
    }
}
