//! Annotation editor state machine (`AnnotationFsm`) for screenshot overlay and pin stickers.

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationKind, AnnotationPoint, AnnotationRect,
    AnnotationTool, ArrowEndpoint, ResizeHandle,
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
    ResizingRect {
        item_id: u64,
        handle: ResizeHandle,
        pushed_undo: bool,
    },
}

/// Annotation editor state machine with undo/redo, selection, and exact size stepping.
#[derive(Debug, Clone)]
pub struct AnnotationFsm {
    pub tool: AnnotationTool,
    pub arrow_tapered: bool,
    pub display_scale: f32,
    pub canvas_size: Option<(f32, f32)>,
    pub color: AnnotationColor,
    pub glow_enabled: bool,
    pub glow_color_override: Option<AnnotationColor>,
    pub stroke_width: f32,
    pub shape_stroke_width: f32,
    pub arrow_stroke_width: f32,
    pub pen_stroke_width: f32,
    pub highlighter_stroke_width: f32,
    pub mosaic_stroke_width: f32,
    pub eraser_stroke_width: f32,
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
            display_scale: 1.0,
            canvas_size: None,
            color: AnnotationColor::RED,
            glow_enabled: true,
            glow_color_override: None,
            stroke_width: 3.0,
            shape_stroke_width: 3.0,
            arrow_stroke_width: 3.0,
            pen_stroke_width: 3.0,
            highlighter_stroke_width: 3.0,
            mosaic_stroke_width: 3.0,
            eraser_stroke_width: 3.0,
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

    /// Returns the stored stroke width for the tool group containing `tool`.
    pub fn stroke_width_for_tool(&self, tool: AnnotationTool) -> f32 {
        match tool {
            AnnotationTool::Rect | AnnotationTool::Ellipse => self.shape_stroke_width,
            AnnotationTool::Arrow
            | AnnotationTool::NumberedArrow
            | AnnotationTool::CounterBubble => self.arrow_stroke_width,
            AnnotationTool::Pen => self.pen_stroke_width,
            AnnotationTool::Highlighter => self.highlighter_stroke_width,
            AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur => {
                self.mosaic_stroke_width
            }
            AnnotationTool::Eraser => self.eraser_stroke_width,
            AnnotationTool::Select | AnnotationTool::Text | AnnotationTool::Spotlight => {
                self.stroke_width
            }
        }
    }

    /// Stores a clamped stroke width in the tool group containing `tool`, keeping `stroke_width`
    /// synchronized when `tool` belongs to the active group.
    pub fn set_stroke_width_for_tool(&mut self, tool: AnnotationTool, width: f32) {
        let clamped = if width.is_finite() {
            width.clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        } else {
            3.0
        };
        match tool {
            AnnotationTool::Rect | AnnotationTool::Ellipse => {
                self.shape_stroke_width = clamped;
            }
            AnnotationTool::Arrow
            | AnnotationTool::NumberedArrow
            | AnnotationTool::CounterBubble => {
                self.arrow_stroke_width = clamped;
            }
            AnnotationTool::Pen => {
                self.pen_stroke_width = clamped;
            }
            AnnotationTool::Highlighter => {
                self.highlighter_stroke_width = clamped;
            }
            AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur => {
                self.mosaic_stroke_width = clamped;
            }
            AnnotationTool::Eraser => {
                self.eraser_stroke_width = clamped;
            }
            AnnotationTool::Select | AnnotationTool::Text | AnnotationTool::Spotlight => {
                self.stroke_width = clamped;
                return;
            }
        }
        if std::mem::discriminant(&self.tool) == std::mem::discriminant(&tool)
            || matches!(
                (self.tool, tool),
                (
                    AnnotationTool::Rect | AnnotationTool::Ellipse,
                    AnnotationTool::Rect | AnnotationTool::Ellipse
                ) | (
                    AnnotationTool::Arrow
                        | AnnotationTool::NumberedArrow
                        | AnnotationTool::CounterBubble,
                    AnnotationTool::Arrow
                        | AnnotationTool::NumberedArrow
                        | AnnotationTool::CounterBubble
                ) | (
                    AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur,
                    AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur
                )
            )
        {
            self.stroke_width = clamped;
        }
    }

    pub fn set_tool(&mut self, tool: AnnotationTool) {
        self.tool = tool;
        self.stroke_width = self.stroke_width_for_tool(tool);
        self.draft = None;
        self.gesture = None;
        if tool != AnnotationTool::Select {
            self.selected_id = None;
        }
    }

    /// Switches the active drawing tool while preserving the currently selected annotation ID.
    pub fn set_tool_keeping_selection(&mut self, tool: AnnotationTool) {
        self.tool = tool;
        self.stroke_width = self.stroke_width_for_tool(tool);
        self.draft = None;
        self.gesture = None;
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

    /// Clears annotations, drafts, undo/redo, and canvas size when replacing the selection.
    pub fn reset_for_new_selection(&mut self) {
        self.tool = AnnotationTool::Select;
        self.items.clear();
        self.draft = None;
        self.selected_id = None;
        self.undo_stack.clear();
        self.redo_stack.clear();
        self.gesture = None;
        self.canvas_size = None;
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
        let clamped = if width.is_finite() {
            width.clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX)
        } else {
            3.0
        };
        self.stroke_width = clamped;
        self.set_stroke_width_for_tool(self.tool, clamped);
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
            | Some(ActiveGesture::ResizingArrow { item_id, .. })
            | Some(ActiveGesture::ResizingRect { item_id, .. }) => Some(item_id),
            _ => None,
        }
    }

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

    /// Returns `true` when `pos` lies inside the currently selected annotation.
    pub fn hit_test_selected_item(&self, pos: AnnotationPoint) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let s = self.display_scale;
        self.items
            .iter()
            .find(|it| it.id == sel)
            .is_some_and(|it| it.hit_test_with_scale_in_canvas(pos, s, self.canvas_size))
    }

    /// Adjusts stroke width (`±1px` per step) or text font size (`±font_step_px` per step) on the
    /// selected annotation without altering coordinates or endpoints; falls back to updating the
    /// active tool's remembered size when nothing is selected.
    pub fn adjust_size_with_selection(&mut self, delta_steps: f32, font_step_px: f32) -> bool {
        if delta_steps.abs() <= 0.001 {
            return false;
        }
        if let Some(sel) = self.selected_id
            && let Some(idx) = self.items.iter().position(|it| it.id == sel)
        {
            if let Some(cur_fs) = self.items[idx].font_size() {
                let next_fs = (cur_fs + delta_steps * font_step_px)
                    .clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
                self.font_size = next_fs;
                if (next_fs - cur_fs).abs() > 0.01 {
                    self.push_undo_snapshot();
                    let _ = self.items[idx].set_font_size(next_fs);
                    return true;
                }
                return false;
            }
            if let Some(cur_w) = self.items[idx].stroke_width_with_scale(self.display_scale) {
                let next_w =
                    (cur_w + delta_steps).clamp(ANNOTATION_STROKE_MIN, ANNOTATION_STROKE_MAX);
                let item_tool = self.selected_item_tool();
                self.stroke_width = next_w;
                if let Some(t) = item_tool {
                    self.set_stroke_width_for_tool(t, next_w);
                }
                if (next_w - cur_w).abs() > 0.01 {
                    self.push_undo_snapshot();
                    let _ = self.items[idx].set_stroke_width_with_scale(next_w, self.display_scale);
                    return true;
                }
                return false;
            }
        }
        if self.tool == AnnotationTool::Text {
            self.font_size = (self.font_size + delta_steps * font_step_px)
                .clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
        } else {
            self.set_stroke_width(self.stroke_width + delta_steps);
        }
        false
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
            if let Some((item_id, handle)) = self.hit_test_rect_handle(pos) {
                self.selected_id = Some(item_id);
                self.gesture = Some(ActiveGesture::ResizingRect {
                    item_id,
                    handle,
                    pushed_undo: false,
                });
                return;
            }
            let hit = self.hit_test_item(pos);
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
            AnnotationTool::Rect
                | AnnotationTool::Ellipse
                | AnnotationTool::Arrow
                | AnnotationTool::NumberedArrow
                | AnnotationTool::Mosaic
                | AnnotationTool::Blur
                | AnnotationTool::Spotlight
        ) && let Some(sel) = self.selected_id
            && let Some(item) = self.items.iter().find(|it| it.id == sel)
        {
            if let Some(ep) = item.hit_test_arrow_endpoint_with_scale(pos, self.display_scale) {
                self.gesture = Some(ActiveGesture::ResizingArrow {
                    item_id: sel,
                    endpoint: ep,
                    pushed_undo: false,
                });
                return;
            }
            if let Some(handle) =
                item.hit_test_rect_handle_with_scale(pos, 10.0, self.display_scale)
            {
                self.gesture = Some(ActiveGesture::ResizingRect {
                    item_id: sel,
                    handle,
                    pushed_undo: false,
                });
                return;
            }
            if item.hit_test_with_scale_in_canvas(pos, self.display_scale, self.canvas_size) {
                self.gesture = Some(ActiveGesture::Moving {
                    item_id: sel,
                    last_pos: pos,
                    pushed_undo: false,
                });
                return;
            }
        }

        let id = self.alloc_id();
        let glow_color = self.effective_glow_color();
        let badge_s = self.display_scale.clamp(1.0, 4.0);
        match self.tool {
            AnnotationTool::CounterBubble => {
                self.push_undo_snapshot();
                let number = self.next_step_number();
                let radius = ((10.0 + self.stroke_width * 1.2) * badge_s)
                    .clamp(12.0 * badge_s, 28.0 * badge_s);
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
                        max_width: None,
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
                let badge_radius = ((11.0 + self.stroke_width * 1.4) * badge_s)
                    .clamp(13.0 * badge_s, 30.0 * badge_s);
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
                            (self.stroke_width * 3.0).clamp(8.0, 72.0)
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
        self.pointer_move_with_modifiers(pos, false);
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
    }

    /// Returns the topmost annotation ID under `pos` (borders before hollow interiors).
    pub fn hit_test_item(&self, pos: AnnotationPoint) -> Option<u64> {
        let s = self.display_scale;
        self.items
            .iter()
            .rev()
            .find(|it| it.hit_test_precise_with_scale_in_canvas(pos, s, self.canvas_size))
            .or_else(|| {
                self.items
                    .iter()
                    .rev()
                    .find(|it| it.hit_test_with_scale_in_canvas(pos, s, self.canvas_size))
            })
            .map(|it| it.id)
    }

    /// Returns the topmost `Text` annotation ID under `pos`, if any.
    pub fn hit_test_text_item(&self, pos: AnnotationPoint) -> Option<u64> {
        let s = self.display_scale;
        self.items
            .iter()
            .rev()
            .find(|it| {
                matches!(it.kind, AnnotationKind::Text { .. })
                    && it.hit_test_with_scale_in_canvas(pos, s, self.canvas_size)
            })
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
                    ..
                } => Some((*pos, text.as_str(), *color, *font_size)),
                _ => None,
            }
        })
    }

    pub fn update_text_by_id(&mut self, id: u64, text: String) -> bool {
        self.items.iter_mut().any(|it| match &mut it.kind {
            AnnotationKind::Text { text: t, .. } if it.id == id => {
                *t = text.clone();
                true
            }
            _ => false,
        })
    }

    pub fn update_text_style_by_id(&mut self, id: u64, color: AnnotationColor, fs: f32) -> bool {
        if let Some(it) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text {
                color: c,
                font_size,
                ..
            } = &mut it.kind
        {
            *c = color;
            *font_size = fs.clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
            return true;
        }
        false
    }

    pub fn set_text_layout_by_id(
        &mut self,
        id: u64,
        pos: AnnotationPoint,
        max_width: Option<f32>,
    ) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        if let Some(it) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text {
                pos: p,
                max_width: mw,
                ..
            } = &mut it.kind
        {
            *p = pos;
            *mw = max_width.filter(|w| w.is_finite() && *w > 0.0);
            return true;
        }
        false
    }

    /// Translates every committed, draft, and undo/redo annotation by `(dx, dy)`.
    pub fn translate_all_items(&mut self, dx: f32, dy: f32) {
        if dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON {
            return;
        }
        for item in &mut self.items {
            item.translate(dx, dy);
        }
        if let Some(ref mut d) = self.draft {
            d.translate(dx, dy);
        }
        for snap in self.undo_stack.iter_mut().chain(self.redo_stack.iter_mut()) {
            for item in snap {
                item.translate(dx, dy);
            }
        }
    }

    pub fn set_text_pos_by_id(&mut self, id: u64, pos: AnnotationPoint) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        if let Some(item) = self.items.iter_mut().find(|it| it.id == id)
            && let AnnotationKind::Text { pos: p, .. } = &mut item.kind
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

    /// Returns the normalized stroke width of the currently selected annotation.
    pub fn selected_item_stroke_width(&self) -> Option<f32> {
        let sel = self.selected_id?;
        self.items
            .iter()
            .find(|it| it.id == sel)
            .and_then(|it| it.stroke_width_with_scale(self.display_scale))
    }

    /// Returns the physical pixel font size of the currently selected `Text` annotation.
    pub fn selected_item_font_size(&self) -> Option<f32> {
        let sel = self.selected_id?;
        self.items
            .iter()
            .find(|it| it.id == sel)
            .and_then(AnnotationItem::font_size)
    }

    /// Returns `(tapered, numbered)` for the currently selected arrow annotation.
    pub fn selected_arrow_style(&self) -> Option<(bool, bool)> {
        let sel = self.selected_id?;
        let item = self.items.iter().find(|it| it.id == sel)?;
        match item.kind {
            AnnotationKind::Arrow { tapered, .. } => Some((tapered, false)),
            AnnotationKind::NumberedArrow { tapered, .. } => Some((tapered, true)),
            _ => None,
        }
    }

    /// Converts the currently selected `Arrow` or `NumberedArrow` in-place while preserving its
    /// endpoints, color, stroke width, glow, and selection state.
    pub fn convert_selected_arrow_style(&mut self, tapered: bool, numbered: bool) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let Some(idx) = self.items.iter().position(|it| it.id == sel) else {
            return false;
        };
        let cur_style = match self.items[idx].kind {
            AnnotationKind::Arrow {
                tapered: cur_tapered,
                ..
            } => (cur_tapered, false),
            AnnotationKind::NumberedArrow {
                tapered: cur_tapered,
                ..
            } => (cur_tapered, true),
            _ => return false,
        };
        if cur_style == (tapered, numbered) {
            return false;
        }
        let next_num = self
            .items
            .iter()
            .filter(|it| it.id != sel)
            .filter_map(|it| match it.kind {
                AnnotationKind::CounterBubble { number, .. }
                | AnnotationKind::NumberedArrow { number, .. } => Some(number),
                _ => None,
            })
            .max()
            .unwrap_or(0)
            .saturating_add(1);
        self.push_undo_snapshot();
        let next_kind = match &self.items[idx].kind {
            AnnotationKind::Arrow {
                start,
                end,
                color,
                stroke_width,
                glow_color,
                ..
            } if numbered => {
                let bs = self.display_scale.clamp(1.0, 4.0);
                AnnotationKind::NumberedArrow {
                    start: *start,
                    end: *end,
                    number: next_num,
                    color: *color,
                    stroke_width: *stroke_width,
                    badge_radius: ((11.0 + *stroke_width * 1.4) * bs).clamp(13.0 * bs, 30.0 * bs),
                    tapered,
                    glow_color: *glow_color,
                }
            }
            AnnotationKind::Arrow {
                start,
                end,
                color,
                stroke_width,
                glow_color,
                ..
            } => AnnotationKind::Arrow {
                start: *start,
                end: *end,
                color: *color,
                stroke_width: *stroke_width,
                tapered,
                glow_color: *glow_color,
            },
            AnnotationKind::NumberedArrow {
                start,
                end,
                number,
                color,
                stroke_width,
                badge_radius,
                glow_color,
                ..
            } if numbered => AnnotationKind::NumberedArrow {
                start: *start,
                end: *end,
                number: *number,
                color: *color,
                stroke_width: *stroke_width,
                badge_radius: *badge_radius,
                tapered,
                glow_color: *glow_color,
            },
            AnnotationKind::NumberedArrow {
                start,
                end,
                color,
                stroke_width,
                glow_color,
                ..
            } => AnnotationKind::Arrow {
                start: *start,
                end: *end,
                color: *color,
                stroke_width: *stroke_width,
                tapered,
                glow_color: *glow_color,
            },
            _ => return false,
        };
        self.items[idx].kind = next_kind;
        true
    }

    /// Converts the currently selected `Rect` or `Ellipse` in-place while preserving bounds,
    /// color, stroke width, glow, and selection state.
    pub fn convert_selected_shape_kind(&mut self, ellipse: bool) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let Some(idx) = self.items.iter().position(|it| it.id == sel) else {
            return false;
        };
        let next_kind = match &self.items[idx].kind {
            AnnotationKind::Rect {
                rect,
                color,
                stroke_width,
                glow_color,
            } if ellipse => AnnotationKind::Ellipse {
                rect: *rect,
                color: *color,
                stroke_width: *stroke_width,
                glow_color: *glow_color,
            },
            AnnotationKind::Ellipse {
                rect,
                color,
                stroke_width,
                glow_color,
            } if !ellipse => AnnotationKind::Rect {
                rect: *rect,
                color: *color,
                stroke_width: *stroke_width,
                glow_color: *glow_color,
            },
            _ => return false,
        };
        self.push_undo_snapshot();
        self.items[idx].kind = next_kind;
        true
    }

    /// Converts the currently selected `Mosaic` or `Blur` region in-place while preserving bounds
    /// and selection state.
    pub fn convert_selected_mosaic_kind(&mut self, blur: bool) -> bool {
        let Some(sel) = self.selected_id else {
            return false;
        };
        let Some(idx) = self.items.iter().position(|it| it.id == sel) else {
            return false;
        };
        let next_kind = match &self.items[idx].kind {
            AnnotationKind::Mosaic { rect, block_size } if blur => AnnotationKind::Blur {
                rect: *rect,
                radius: ((*block_size as f32 / 3.0).round() as u32 * 2).clamp(3, 24),
            },
            AnnotationKind::Blur { rect, radius } if !blur => AnnotationKind::Mosaic {
                rect: *rect,
                block_size: ((*radius as f32 / 2.0).round() as u32 * 3).clamp(6, 40),
            },
            _ => return false,
        };
        self.push_undo_snapshot();
        self.items[idx].kind = next_kind;
        true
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

    fn selected_text_mut(&mut self) -> Option<&mut String> {
        let sel = self.selected_id?;
        self.items.iter_mut().find_map(|it| match &mut it.kind {
            AnnotationKind::Text { text, .. } if it.id == sel => Some(text),
            _ => None,
        })
    }

    /// Appends `s` to the currently selected `Text` annotation.
    pub fn append_text_to_selected(&mut self, s: &str) -> bool {
        if s.is_empty() {
            return false;
        }
        self.selected_text_mut().is_some_and(|t| {
            t.push_str(s);
            true
        })
    }

    /// Removes the trailing Unicode scalar value from the currently selected `Text` annotation.
    pub fn pop_char_from_selected_text(&mut self) -> bool {
        self.selected_text_mut().is_some_and(|t| t.pop().is_some())
    }

    /// Updates the text string of the currently selected `Text` annotation.
    pub fn set_selected_text(&mut self, text: String) -> bool {
        self.selected_text_mut().is_some_and(|t| {
            *t = text;
            true
        })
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

    /// Pushes the current items onto the undo stack before an in-place edit.
    pub fn snapshot_undo(&mut self) {
        self.push_undo_snapshot();
    }
}

#[cfg(test)]
#[path = "annotation_fsm_tests.rs"]
mod tests;
