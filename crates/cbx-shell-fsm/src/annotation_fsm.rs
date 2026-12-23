//! Pure-functional annotation editor state machine (`AnnotationFsm`) shared by
//! the screenshot overlay and pin-sticker editor.

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    AnnotationTool, ArrowEndpoint,
};

pub const ANNOTATION_STROKE_MIN: f32 = 1.0;
pub const ANNOTATION_STROKE_MAX: f32 = 24.0;
pub const ANNOTATION_FONT_MIN: f32 = 10.0;
pub const ANNOTATION_FONT_MAX: f32 = 144.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum ActiveGesture {
    Drawing {
        anchor: AnnotationPoint,
    },
    Moving {
        item_id: u64,
        last_pos: AnnotationPoint,
        pushed_undo: bool,
    },
    ResizingArrow {
        item_id: u64,
        endpoint: ArrowEndpoint,
        pushed_undo: bool,
    },
}

/// Pure annotation editor state machine with undo/redo, selection/dragging, deletion,
/// and scroll-wheel scaling / sizing.
#[derive(Debug, Clone)]
pub struct AnnotationFsm {
    pub tool: AnnotationTool,
    pub arrow_tapered: bool,
    pub color: AnnotationColor,
    pub glow_enabled: bool,
    pub glow_color_override: Option<AnnotationColor>,
    pub stroke_width: f32,
    pub font_size: f32,
    pub items: Vec<AnnotationItem>,
    pub draft: Option<AnnotationItem>,
    pub selected_id: Option<u64>,
    undo_stack: Vec<Vec<AnnotationItem>>,
    redo_stack: Vec<Vec<AnnotationItem>>,
    next_id: u64,
    gesture: Option<ActiveGesture>,
}

impl Default for AnnotationFsm {
    fn default() -> Self {
        Self::new()
    }
}

impl AnnotationFsm {
    pub fn new() -> Self {
        Self {
            tool: AnnotationTool::Select,
            arrow_tapered: false,
            color: AnnotationColor::RED,
            glow_enabled: true,
            glow_color_override: None,
            stroke_width: 3.0,
            font_size: 20.0,
            items: Vec::new(),
            draft: None,
            selected_id: None,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            next_id: 1,
            gesture: None,
        }
    }

    pub fn set_tool(&mut self, tool: AnnotationTool) {
        self.tool = tool;
        self.draft = None;
        self.gesture = None;
        if tool != AnnotationTool::Select {
            self.selected_id = None;
        }
    }

    /// Selects the straight arrow tool and records whether newly drawn arrows are tapered.
    pub fn set_arrow_style(&mut self, tapered: bool) {
        self.arrow_tapered = tapered;
        self.set_tool(AnnotationTool::Arrow);
    }

    /// Selects the numbered step-arrow tool and records whether newly drawn shafts are tapered.
    pub fn set_numbered_arrow_style(&mut self, tapered: bool) {
        self.arrow_tapered = tapered;
        self.set_tool(AnnotationTool::NumberedArrow);
    }

    /// Cancels any uncommitted drawing draft.
    pub fn cancel_draft(&mut self) -> bool {
        let had = self.draft.is_some() || self.gesture.is_some();
        self.draft = None;
        self.gesture = None;
        had
    }

    /// Clears all annotations, drafts, undo/redo history, and returns to `Select` when abandoning
    /// or replacing the active screenshot selection.
    pub fn reset_for_new_selection(&mut self) {
        self.tool = AnnotationTool::Select;
        self.items.clear();
        self.draft = None;
        self.selected_id = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.gesture = None;
    }

    pub fn set_color(&mut self, color: AnnotationColor) {
        self.color = color;
        // Reset explicit glow override so the soft halo tracks the newly selected stroke hue.
        self.glow_color_override = None;
    }

    pub fn set_glow_enabled(&mut self, enabled: bool) {
        self.glow_enabled = enabled;
    }

    /// Sets an explicit outer soft-glow color (`None` = automatic same-hue glow).
    pub fn set_glow_color(&mut self, color: Option<AnnotationColor>) {
        self.glow_enabled = true;
        self.glow_color_override = color;
    }

    /// Returns the effective outer soft-glow color for newly drawn vector marks.
    pub fn effective_glow_color(&self) -> Option<AnnotationColor> {
        if !self.glow_enabled {
            return None;
        }
        Some(
            self.glow_color_override
                .unwrap_or_else(|| self.color.default_glow_color()),
        )
    }

    pub fn set_stroke_width(&mut self, width: f32) {
        self.stroke_width = width.clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX);
    }

    /// Adjusts font size when `Text` tool is active, or stroke width otherwise.
    pub fn adjust_wheel(&mut self, delta_steps: f32) {
        if self.tool == AnnotationTool::Text {
            self.font_size = (self.font_size + delta_steps * 2.0)
                .clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
        } else {
            self.stroke_width = (self.stroke_width + delta_steps)
                .clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX);
        }
    }

    /// Returns `true` when the currently selected annotation is an `Arrow` or `NumberedArrow`.
    pub fn is_selected_arrow(&self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        self.items.iter().any(|it| it.id == sel && it.is_arrow())
    }

    /// Returns `true` when the currently selected annotation supports scroll-wheel scaling.
    pub fn has_scalable_selection(&self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        self.items.iter().any(|it| it.id == sel && it.is_scalable())
    }

    /// Returns the ID of the committed annotation currently being moved or resized.
    pub fn active_moving_item_id(&self) -> Option<u64> {
        match self.gesture {
            Some(ActiveGesture::Moving { item_id, .. })
            | Some(ActiveGesture::ResizingArrow { item_id, .. }) => Some(item_id),
            _ => None,
        }
    }

    /// Returns the topmost arrow ID and endpoint handle under `pos`, preferring the active selection.
    pub fn hit_test_arrow_endpoint(&self, pos: AnnotationPoint) -> Option<(u64, ArrowEndpoint)> {
        if let Some(sel) = self.selected_id
            && let Some(item) = self.items.iter().find(|it| it.id == sel)
            && let Some(ep) = item.hit_test_arrow_endpoint(pos)
        {
            return Some((sel, ep));
        }
        self.items
            .iter()
            .rev()
            .find_map(|it| it.hit_test_arrow_endpoint(pos).map(|ep| (it.id, ep)))
    }

    /// Uniformly scales the currently selected annotation about its geometric center.
    pub fn scale_selected_item(&mut self, delta_steps: f32) -> bool {
        if !self.has_scalable_selection() || delta_steps.abs() <= 0.001 {
            return false;
        }
        let Some(sel) = self.selected_id else {
            return false;
        };
        let factor = 1.12_f32.powf(delta_steps.clamp(-4.0, 4.0));
        self.push_undo_snapshot();
        let mut updated_width = None;
        let mut updated_font = None;
        let scaled = self
            .items
            .iter_mut()
            .find(|it| it.id == sel)
            .is_some_and(|item| {
                let ok = item.scale_about_center(factor);
                if ok {
                    match item.kind {
                        AnnotationKind::Arrow { stroke_width, .. }
                        | AnnotationKind::NumberedArrow { stroke_width, .. }
                        | AnnotationKind::Rect { stroke_width, .. }
                        | AnnotationKind::Ellipse { stroke_width, .. } => {
                            updated_width = Some(stroke_width);
                        }
                        AnnotationKind::Text { font_size, .. } => {
                            updated_font = Some(font_size);
                        }
                        _ => {}
                    }
                }
                ok
            });
        if let Some(w) = updated_width {
            self.stroke_width = w.clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX);
        }
        if let Some(fs) = updated_font {
            self.font_size = fs.clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
        }
        scaled
    }

    /// Uniformly scales the currently selected arrow (`Arrow` or `NumberedArrow`) about its center.
    pub fn scale_selected_arrow(&mut self, delta_steps: f32) -> bool {
        if !self.is_selected_arrow() {
            return false;
        }
        self.scale_selected_item(delta_steps)
    }

    /// Scales the currently selected / most recently drawn annotation when one is active
    /// (returning `true` so callers re-composite the preview), or otherwise adjusts the active
    /// tool's font size / stroke width.
    pub fn adjust_wheel_with_selection(&mut self, delta_steps: f32) -> bool {
        if self.has_scalable_selection() {
            return self.scale_selected_item(delta_steps);
        }
        self.adjust_wheel(delta_steps);
        false
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(prev) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push(self.items.clone());
        self.items = prev;
        self.draft = None;
        self.gesture = None;
        if let Some(sel) = self.selected_id
            && !self.items.iter().any(|it| it.id == sel)
        {
            self.selected_id = None;
        }
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push(self.items.clone());
        self.items = next;
        self.draft = None;
        self.gesture = None;
        true
    }

    pub fn delete_selected(&mut self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let Some(pos) = self.items.iter().position(|it| it.id == sel) else {
            self.selected_id = None;
            return false;
        };
        self.push_undo_snapshot();
        self.items.remove(pos);
        self.selected_id = None;
        true
    }

    pub fn pointer_down(&mut self, pos: AnnotationPoint) {
        if self.tool == AnnotationTool::Select {
            if let Some((item_id, endpoint)) = self.hit_test_arrow_endpoint(pos) {
                self.selected_id = Some(item_id);
                self.gesture = Some(ActiveGesture::ResizingArrow {
                    item_id,
                    endpoint,
                    pushed_undo: false,
                });
                return;
            }
            let hit = self
                .items
                .iter()
                .rev()
                .find(|it| it.hit_test(pos))
                .map(|it| it.id);
            self.selected_id = hit;
            if let Some(item_id) = hit {
                self.gesture = Some(ActiveGesture::Moving {
                    item_id,
                    last_pos: pos,
                    pushed_undo: false,
                });
            }
            return;
        }

        if self.tool == AnnotationTool::Eraser {
            let id = self.alloc_id();
            self.draft = Some(AnnotationItem {
                id,
                kind: AnnotationKind::EraserStroke {
                    points: vec![pos],
                    stroke_width: (self.stroke_width * 5.0).clamp(12.0, 64.0),
                },
            });
            self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            return;
        }

        if matches!(
            self.tool,
            AnnotationTool::Arrow | AnnotationTool::NumberedArrow
        ) && let Some(sel) = self.selected_id
            && let Some(ep) = self
                .items
                .iter()
                .find(|it| it.id == sel)
                .and_then(|it| it.hit_test_arrow_endpoint(pos))
        {
            self.gesture = Some(ActiveGesture::ResizingArrow {
                item_id: sel,
                endpoint: ep,
                pushed_undo: false,
            });
            return;
        }

        let id = self.alloc_id();
        let glow_color = self.effective_glow_color();
        match self.tool {
            AnnotationTool::CounterBubble => {
                self.push_undo_snapshot();
                let number = self.next_step_number();
                let radius = (10.0 + self.stroke_width * 1.2).clamp(12.0, 28.0);
                self.items.push(AnnotationItem {
                    id,
                    kind: AnnotationKind::CounterBubble {
                        pos,
                        number,
                        color: self.color,
                        radius,
                        glow_color,
                    },
                });
                self.selected_id = Some(id);
            }
            AnnotationTool::Text => {
                self.push_undo_snapshot();
                self.items.push(AnnotationItem {
                    id,
                    kind: AnnotationKind::Text {
                        pos,
                        text: String::new(),
                        color: self.color,
                        font_size: self.font_size,
                    },
                });
                self.selected_id = Some(id);
            }
            AnnotationTool::Rect => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Rect {
                        rect: AnnotationRect::from_points(pos, pos),
                        color: self.color,
                        stroke_width: self.stroke_width,
                        glow_color,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Ellipse => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Ellipse {
                        rect: AnnotationRect::from_points(pos, pos),
                        color: self.color,
                        stroke_width: self.stroke_width,
                        glow_color,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Arrow => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Arrow {
                        start: pos,
                        end: pos,
                        color: self.color,
                        stroke_width: self.stroke_width,
                        tapered: self.arrow_tapered,
                        glow_color,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::NumberedArrow => {
                let number = self.next_step_number();
                let badge_radius = (11.0 + self.stroke_width * 1.4).clamp(13.0, 30.0);
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::NumberedArrow {
                        start: pos,
                        end: pos,
                        number,
                        color: self.color,
                        stroke_width: self.stroke_width,
                        badge_radius,
                        tapered: self.arrow_tapered,
                        glow_color,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Pen | AnnotationTool::Highlighter => {
                let highlighter = self.tool == AnnotationTool::Highlighter;
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Freehand {
                        points: vec![pos],
                        color: self.color,
                        stroke_width: if highlighter {
                            (self.stroke_width * 3.0).clamp(8.0, 36.0)
                        } else {
                            self.stroke_width
                        },
                        highlighter,
                        glow_color,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Mosaic => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Mosaic {
                        rect: AnnotationRect::from_points(pos, pos),
                        block_size: (self.stroke_width.round() as u32 * 3).clamp(6, 40),
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::MosaicBrush => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::MosaicStroke {
                        points: vec![pos],
                        stroke_width: (self.stroke_width * 5.0).clamp(14.0, 64.0),
                        block_size: (self.stroke_width.round() as u32 * 3).clamp(6, 40),
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Blur => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Blur {
                        rect: AnnotationRect::from_points(pos, pos),
                        radius: (self.stroke_width.round() as u32 * 2).clamp(3, 24),
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Spotlight => {
                self.draft = Some(AnnotationItem {
                    id,
                    kind: AnnotationKind::Spotlight {
                        rect: AnnotationRect::from_points(pos, pos),
                        dim_alpha: 150,
                    },
                });
                self.gesture = Some(ActiveGesture::Drawing { anchor: pos });
            }
            AnnotationTool::Select | AnnotationTool::Eraser => {}
        }
    }

    pub fn pointer_move(&mut self, pos: AnnotationPoint) {
        let Some(gesture) = self.gesture else {
            return;
        };
        match gesture {
            ActiveGesture::Drawing { anchor } => {
                if let Some(ref mut draft) = self.draft {
                    match &mut draft.kind {
                        AnnotationKind::Rect { rect, .. }
                        | AnnotationKind::Ellipse { rect, .. }
                        | AnnotationKind::Mosaic { rect, .. }
                        | AnnotationKind::Blur { rect, .. }
                        | AnnotationKind::Spotlight { rect, .. } => {
                            *rect = AnnotationRect::from_points(anchor, pos);
                        }
                        AnnotationKind::Arrow { end, .. }
                        | AnnotationKind::NumberedArrow { end, .. } => {
                            *end = pos;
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
                    let _ = item.set_arrow_endpoint(endpoint, pos);
                }
                self.gesture = Some(ActiveGesture::ResizingArrow {
                    item_id,
                    endpoint,
                    pushed_undo: true,
                });
            }
        }
    }

    pub fn pointer_up(&mut self) {
        if let Some(draft) = self.draft.take()
            && is_meaningful_draft(&draft)
        {
            self.push_undo_snapshot();
            let id = draft.id;
            let selectable = draft.is_scalable();
            self.items.push(draft);
            self.selected_id = selectable.then_some(id);
        }
        self.gesture = None;
    }

    /// Returns the topmost annotation ID under `pos`, if any.
    pub fn hit_test_item(&self, pos: AnnotationPoint) -> Option<u64> {
        self.items
            .iter()
            .rev()
            .find(|it| it.hit_test(pos))
            .map(|it| it.id)
    }

    /// Returns the topmost `Text` annotation ID under `pos`, if any.
    pub fn hit_test_text_item(&self, pos: AnnotationPoint) -> Option<u64> {
        self.items
            .iter()
            .rev()
            .find(|it| matches!(it.kind, AnnotationKind::Text { .. }) && it.hit_test(pos))
            .map(|it| it.id)
    }

    /// Returns geometry and styling metadata for the text annotation with `id`.
    pub fn text_item_by_id(
        &self,
        id: u64,
    ) -> Option<(AnnotationPoint, &str, AnnotationColor, f32)> {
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
                } => Some((*pos, text.as_str(), *color, *font_size)),
                _ => None,
            }
        })
    }

    /// Updates the text payload of a specific `Text` annotation by `id`.
    pub fn update_text_by_id(&mut self, id: u64, text: String) -> bool {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text {
                text: ref mut t, ..
            } = item.kind
        {
            *t = text;
            return true;
        }
        false
    }

    /// Updates the color and font size of a specific `Text` annotation by `id`.
    pub fn update_text_style_by_id(
        &mut self,
        id: u64,
        color: AnnotationColor,
        font_size: f32,
    ) -> bool {
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text {
                color: ref mut c,
                font_size: ref mut fs,
                ..
            } = item.kind
        {
            *c = color;
            *fs = font_size.clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
            return true;
        }
        false
    }

    /// Updates the image-space origin of a specific `Text` annotation by `id` while dragging
    /// the live virtual text input box.
    pub fn set_text_pos_by_id(&mut self, id: u64, pos: AnnotationPoint) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text { pos: ref mut p, .. } = item.kind
        {
            *p = pos;
            return true;
        }
        false
    }

    /// Updates the color of the currently selected committed annotation (when it supports color),
    /// pushing a single undo snapshot before mutating.
    pub fn update_selected_color(&mut self, color: AnnotationColor) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let next_glow = self.effective_glow_color();
        let needs_update = self.items.iter().any(|it| {
            it.id == sel
                && match it.kind {
                    AnnotationKind::Rect {
                        color: c,
                        glow_color,
                        ..
                    }
                    | AnnotationKind::Ellipse {
                        color: c,
                        glow_color,
                        ..
                    }
                    | AnnotationKind::Arrow {
                        color: c,
                        glow_color,
                        ..
                    }
                    | AnnotationKind::NumberedArrow {
                        color: c,
                        glow_color,
                        ..
                    }
                    | AnnotationKind::Freehand {
                        color: c,
                        glow_color,
                        ..
                    }
                    | AnnotationKind::CounterBubble {
                        color: c,
                        glow_color,
                        ..
                    } => c != color || glow_color != next_glow,
                    AnnotationKind::Text { color: c, .. } => c != color,
                    _ => false,
                }
        });
        if !needs_update {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel) {
            match &mut item.kind {
                AnnotationKind::Rect {
                    color: c,
                    glow_color,
                    ..
                }
                | AnnotationKind::Ellipse {
                    color: c,
                    glow_color,
                    ..
                }
                | AnnotationKind::Arrow {
                    color: c,
                    glow_color,
                    ..
                }
                | AnnotationKind::NumberedArrow {
                    color: c,
                    glow_color,
                    ..
                }
                | AnnotationKind::Freehand {
                    color: c,
                    glow_color,
                    ..
                }
                | AnnotationKind::CounterBubble {
                    color: c,
                    glow_color,
                    ..
                } => {
                    *c = color;
                    *glow_color = next_glow;
                }
                AnnotationKind::Text { color: c, .. } => {
                    *c = color;
                }
                _ => return false,
            }
            return true;
        }
        false
    }

    /// Updates the outer glow color of the currently selected vector/bubble annotation to
    /// [`Self::effective_glow_color`], pushing one undo snapshot when modified.
    pub fn update_selected_glow(&mut self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let next_glow = self.effective_glow_color();
        let needs_update = self.items.iter().any(|it| {
            it.id == sel
                && match it.kind {
                    AnnotationKind::Rect { glow_color, .. }
                    | AnnotationKind::Ellipse { glow_color, .. }
                    | AnnotationKind::Arrow { glow_color, .. }
                    | AnnotationKind::NumberedArrow { glow_color, .. }
                    | AnnotationKind::Freehand { glow_color, .. }
                    | AnnotationKind::CounterBubble { glow_color, .. } => glow_color != next_glow,
                    _ => false,
                }
        });
        if !needs_update {
            return false;
        }
        self.push_undo_snapshot();
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel) {
            match &mut item.kind {
                AnnotationKind::Rect { glow_color, .. }
                | AnnotationKind::Ellipse { glow_color, .. }
                | AnnotationKind::Arrow { glow_color, .. }
                | AnnotationKind::NumberedArrow { glow_color, .. }
                | AnnotationKind::Freehand { glow_color, .. }
                | AnnotationKind::CounterBubble { glow_color, .. } => {
                    *glow_color = next_glow;
                    return true;
                }
                _ => return false,
            }
        }
        false
    }

    /// Maps the currently selected annotation item to its corresponding [`AnnotationTool`].
    pub fn selected_item_tool(&self) -> Option<AnnotationTool> {
        let sel = self.selected_id?;
        let item = self.items.iter().find(|it| it.id == sel)?;
        match item.kind {
            AnnotationKind::Rect { .. } => Some(AnnotationTool::Rect),
            AnnotationKind::Ellipse { .. } => Some(AnnotationTool::Ellipse),
            AnnotationKind::Arrow { .. } => Some(AnnotationTool::Arrow),
            AnnotationKind::NumberedArrow { .. } => Some(AnnotationTool::NumberedArrow),
            AnnotationKind::Freehand {
                highlighter: false, ..
            } => Some(AnnotationTool::Pen),
            AnnotationKind::Freehand {
                highlighter: true, ..
            } => Some(AnnotationTool::Highlighter),
            AnnotationKind::Mosaic { .. } => Some(AnnotationTool::Mosaic),
            AnnotationKind::MosaicStroke { .. } => Some(AnnotationTool::MosaicBrush),
            AnnotationKind::Blur { .. } => Some(AnnotationTool::Blur),
            AnnotationKind::Text { .. } => Some(AnnotationTool::Text),
            AnnotationKind::CounterBubble { .. } => Some(AnnotationTool::CounterBubble),
            AnnotationKind::Spotlight { .. } => Some(AnnotationTool::Spotlight),
            AnnotationKind::EraserStroke { .. } => None,
        }
    }

    /// Returns the primary color of the currently selected annotation, if it carries one.
    pub fn selected_item_color(&self) -> Option<AnnotationColor> {
        let sel = self.selected_id?;
        let item = self.items.iter().find(|it| it.id == sel)?;
        match item.kind {
            AnnotationKind::Rect { color, .. }
            | AnnotationKind::Ellipse { color, .. }
            | AnnotationKind::Arrow { color, .. }
            | AnnotationKind::NumberedArrow { color, .. }
            | AnnotationKind::Freehand { color, .. }
            | AnnotationKind::Text { color, .. }
            | AnnotationKind::CounterBubble { color, .. } => Some(color),
            _ => None,
        }
    }

    /// Returns the outer glow setting of the currently selected annotation, if it supports glow.
    pub fn selected_item_glow(&self) -> Option<Option<AnnotationColor>> {
        let sel = self.selected_id?;
        let item = self.items.iter().find(|it| it.id == sel)?;
        match item.kind {
            AnnotationKind::Rect { glow_color, .. }
            | AnnotationKind::Ellipse { glow_color, .. }
            | AnnotationKind::Arrow { glow_color, .. }
            | AnnotationKind::NumberedArrow { glow_color, .. }
            | AnnotationKind::Freehand { glow_color, .. }
            | AnnotationKind::CounterBubble { glow_color, .. } => Some(glow_color),
            _ => None,
        }
    }

    /// Removes `id` when it is still an empty `Text` annotation and cleans up its redundant undo
    /// snapshot if it was the most recent action.
    pub fn finalize_empty_text(&mut self, id: u64) -> bool {
        let Some(idx) = self.items.iter().position(|it| {
            it.id == id
                && matches!(&it.kind, AnnotationKind::Text { text, .. } if text.trim().is_empty())
        }) else {
            return false;
        };
        self.items.remove(idx);
        if self.selected_id == Some(id) {
            self.selected_id = None;
        }
        if self
            .undo_stack
            .last()
            .is_some_and(|snap| *snap == self.items)
        {
            self.undo_stack.pop();
        }
        true
    }

    /// Returns `true` when the currently selected annotation is a `Text` item.
    pub fn is_selected_text(&self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        self.items
            .iter()
            .any(|it| it.id == sel && matches!(it.kind, AnnotationKind::Text { .. }))
    }

    /// Appends `s` to the currently selected `Text` annotation.
    pub fn append_text_to_selected(&mut self, s: &str) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        if s.is_empty() {
            return false;
        }
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel)
            && let AnnotationKind::Text {
                text: ref mut t, ..
            } = item.kind
        {
            t.push_str(s);
            return true;
        }
        false
    }

    /// Removes the trailing Unicode scalar value from the currently selected `Text` annotation.
    pub fn pop_char_from_selected_text(&mut self) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel)
            && let AnnotationKind::Text {
                text: ref mut t, ..
            } = item.kind
        {
            return t.pop().is_some();
        }
        false
    }

    /// Updates the text string of the currently selected `Text` annotation.
    pub fn set_selected_text(&mut self, text: String) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        if let Some(item) = self.items.iter_mut().find(|it| it.id == sel)
            && let AnnotationKind::Text {
                text: ref mut t, ..
            } = item.kind
        {
            *t = text;
            return true;
        }
        false
    }

    /// Returns committed annotations plus any in-progress draft stroke for live preview.
    pub fn all_items(&self) -> Vec<AnnotationItem> {
        let mut out = self.items.clone();
        if let Some(ref d) = self.draft {
            out.push(d.clone());
        }
        out
    }

    fn alloc_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    fn next_step_number(&self) -> u32 {
        self.items
            .iter()
            .filter_map(|it| match it.kind {
                AnnotationKind::CounterBubble { number, .. }
                | AnnotationKind::NumberedArrow { number, .. } => Some(number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    fn push_undo_snapshot(&mut self) {
        self.undo_stack.push(self.items.clone());
        self.redo_stack.clear();
    }
}

fn is_meaningful_draft(item: &AnnotationItem) -> bool {
    match &item.kind {
        AnnotationKind::Rect { rect, .. }
        | AnnotationKind::Ellipse { rect, .. }
        | AnnotationKind::Mosaic { rect, .. }
        | AnnotationKind::Blur { rect, .. }
        | AnnotationKind::Spotlight { rect, .. } => rect.width >= 2.0 || rect.height >= 2.0,
        AnnotationKind::Arrow { start, end, .. }
        | AnnotationKind::NumberedArrow { start, end, .. } => {
            let dx = end.x - start.x;
            let dy = end.y - start.y;
            dx * dx + dy * dy >= 9.0
        }
        AnnotationKind::Freehand { points, .. }
        | AnnotationKind::MosaicStroke { points, .. }
        | AnnotationKind::EraserStroke { points, .. } => !points.is_empty(),
        AnnotationKind::Text { .. } | AnnotationKind::CounterBubble { .. } => true,
    }
}

#[cfg(test)]
mod tests {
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
            (11.0 + fsm.stroke_width * 1.4).clamp(13.0, 30.0),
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
}
