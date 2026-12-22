//! Fullscreen per-display screenshot selection overlay view (`ScreenshotOverlayView`).
//!
//! Renders the frozen display frame via [`CachedGpuImage::from_bgra_image`], a 4-quad dim mask,
//! 1px selection border with 8 resize handles, live `W×H` badge, pixel magnifier loupe (`C` copies
//! HEX/RGB and exits), live virtual text input box with blinking caret, and a single-row
//! horizontal action toolbar driving [`ScreenshotFsm`] and [`AnnotationFsm`].

use std::rc::Rc;
use std::sync::Arc;

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationPoint, AnnotationTool, CapturedDisplayFrame,
    DEFAULT_COLOR_PICKER_GRID_RADIUS, ResizeHandle, RgbColor, ScreenWindowRect, ScreenshotAction,
    SelectionRect,
};
use cbx_platform_shared::annotation_raster::composite_annotations_for_preview_excluding;
use cbx_platform_shared::screenshot_ops::{crop_bgra_region, hit_test_snap_window};
use cbx_shell_fsm::{
    AnnotationFsm, NudgeDirection, ScreenshotEffect, ScreenshotFsm, ScreenshotInput,
    ScreenshotState, SelectionDragOp,
};
use cbx_ui_primitives::{ThemePalette, mono_font_family, textarea_shield, ui_font_family};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Global, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Render,
    ScrollDelta, ScrollEvent, Subscription, Window, div, hsla, img, px, rgb,
};

use crate::focus_driver::{focus_raw_handle, focus_textarea};
use crate::image_registry::{CachedGpuImage, release_gpu_image};
use crate::platform_bridge::primary_modifier_is_command;
use crate::runtime::AppRuntime;
use crate::shell::screenshot::actions::{
    ScreenshotCursorContext, accumulate_wheel_steps, compute_loupe_card_origin,
    compute_virtual_text_box_metrics, format_color_copy_text, hit_test_resize_handle,
    resize_handle_cursor, resolve_screenshot_cursor, sample_loupe_grid,
};
use crate::shell::screenshot::ocr_panel::OcrPanelState;
use crate::t;

gpui_kit::actions!(cbx_screenshot_overlay, [ToggleLoupeColorFormat]);

const SCREENSHOT_OVERLAY_KEY_CONTEXT: &str = "ClipboardXScreenshotOverlay";

struct ScreenshotOverlayKeyBindingsInstalled;
impl Global for ScreenshotOverlayKeyBindingsInstalled {}

fn ensure_screenshot_overlay_key_bindings(cx: &mut App) {
    if cx.has_global::<ScreenshotOverlayKeyBindingsInstalled>() {
        return;
    }
    cx.set_global(ScreenshotOverlayKeyBindingsInstalled);
    cx.bind_keys([
        KeyBinding::new(
            "tab",
            ToggleLoupeColorFormat,
            Some(SCREENSHOT_OVERLAY_KEY_CONTEXT),
        ),
        KeyBinding::new(
            "shift-tab",
            ToggleLoupeColorFormat,
            Some(SCREENSHOT_OVERLAY_KEY_CONTEXT),
        ),
    ]);
}

const HANDLE_VISUAL_SIZE: f32 = 7.0;
const HANDLE_HIT_RADIUS_LOGICAL: f32 = 8.0;
const LOUPE_GRID_CELL_PX: f32 = 10.0;
const LOUPE_CARD_W: f32 = 152.0;
const LOUPE_CARD_H: f32 = 148.0;
const VIRTUAL_TEXT_BOX_MIN_W: f32 = 124.0;
const VIRTUAL_TEXT_BOX_PAD_X: f32 = 6.0;
const VIRTUAL_TEXT_BOX_PAD_Y: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ShapeSubTool {
    Rect,
    Ellipse,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArrowSubTool {
    Regular,
    Tapered,
    TaperedNumbered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MosaicSubTool {
    Brush,
    Mosaic,
    GaussianBlur,
}

/// Terminal outcome emitted by a [`ScreenshotOverlayView`] back to `ShellController`.
#[derive(Clone)]
pub(crate) enum ScreenshotOutcome {
    Commit {
        action: ScreenshotAction,
        selection: SelectionRect,
        frame: Arc<CapturedDisplayFrame>,
        annotations: Vec<AnnotationItem>,
    },
    ColorPicked {
        text: String,
    },
    Cancelled,
}

/// Interactive fullscreen selection overlay bound to one [`CapturedDisplayFrame`].
pub(crate) struct ScreenshotOverlayView {
    pub(super) runtime: Rc<AppRuntime>,
    pub(super) frame: Arc<CapturedDisplayFrame>,
    gpu_image: Option<CachedGpuImage>,
    annotated_preview: Option<CachedGpuImage>,
    pub(super) annotations: AnnotationFsm,
    pub(super) shape_mode: ShapeSubTool,
    pub(super) arrow_mode: ArrowSubTool,
    pub(super) mosaic_mode: MosaicSubTool,
    annotating_active: bool,
    text_input: Entity<TextareaState>,
    editing_text_id: Option<u64>,
    wheel_pixel_accum: f32,
    _text_input_sub: Subscription,
    pub(super) ocr_panel: OcrPanelState,
    window_rects: Vec<ScreenWindowRect>,
    fsm: ScreenshotFsm,
    cursor_local: Option<(f32, f32)>,
    rgb_mode: bool,
    emitted: bool,
    focus_handle: FocusHandle,
    on_outcome: Rc<dyn Fn(ScreenshotOutcome)>,
}

impl Focusable for ScreenshotOverlayView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ScreenshotOverlayView {
    pub(crate) fn new(
        runtime: Rc<AppRuntime>,
        frame: Arc<CapturedDisplayFrame>,
        window_rects: Vec<ScreenWindowRect>,
        on_outcome: Rc<dyn Fn(ScreenshotOutcome)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let gpu_image = CachedGpuImage::from_bgra_image(
            frame.width_px,
            frame.height_px,
            frame.bgra_bytes.clone(),
        );
        let mut fsm = ScreenshotFsm::new();
        let _ = fsm.transition(ScreenshotInput::StartSession {
            display_bounds: frame.bounds,
        });
        ensure_screenshot_overlay_key_bindings(cx);
        let focus_handle = cx.focus_handle();
        focus_raw_handle(&focus_handle, window, cx);

        let text_input = cx.new(|cx| TextareaState::new(window, cx).submit_on_enter(true));
        let _text_input_sub = cx.subscribe_in(
            &text_input,
            window,
            |this, state, ev: &InputEvent, window, cx| match ev {
                InputEvent::Change => {
                    if let Some(id) = this.editing_text_id {
                        let live = state.read(cx).value().to_string();
                        this.annotations.update_text_by_id(id, live);
                        cx.notify();
                    }
                }
                InputEvent::PressEnter { shift: false, .. } if !state.read(cx).is_composing() => {
                    this.finish_text_editing(window, cx);
                }
                _ => {}
            },
        );

        let ocr_panel = OcrPanelState::new(window, cx);

        Self {
            runtime,
            frame,
            gpu_image,
            annotated_preview: None,
            annotations: AnnotationFsm::new(),
            shape_mode: ShapeSubTool::Rect,
            arrow_mode: ArrowSubTool::TaperedNumbered,
            mosaic_mode: MosaicSubTool::Brush,
            annotating_active: false,
            text_input,
            editing_text_id: None,
            wheel_pixel_accum: 0.0,
            _text_input_sub,
            ocr_panel,
            window_rects,
            fsm,
            cursor_local: None,
            rgb_mode: false,
            emitted: false,
            focus_handle,
            on_outcome,
        }
    }

    /// Explicitly drops the fullscreen frozen GPU texture from the window sprite atlas.
    pub(crate) fn release_gpu_resources(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(image) = self.gpu_image.take() {
            release_gpu_image(image, Some(window), cx);
        }
        if let Some(preview) = self.annotated_preview.take() {
            release_gpu_image(preview, Some(window), cx);
        }
    }

    fn refresh_annotated_preview(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(sel) = self.fsm.active_selection() else {
            return;
        };
        let marks = self.annotations.all_items();
        let has_visible_marks = marks.iter().any(|it| self.editing_text_id != Some(it.id));
        if !has_visible_marks {
            if let Some(old) = self.annotated_preview.take() {
                release_gpu_image(old, Some(window), cx);
            }
            return;
        }
        let local_rect = SelectionRect::new(
            sel.x.saturating_sub(self.frame.bounds.0),
            sel.y.saturating_sub(self.frame.bounds.1),
            sel.width,
            sel.height,
        );
        let Some((cw, ch, cropped)) = crop_bgra_region(&self.frame, local_rect) else {
            return;
        };
        let composited = composite_annotations_for_preview_excluding(
            cw,
            ch,
            &cropped,
            &marks,
            self.annotations.selected_id,
            self.editing_text_id,
        );
        if let Some(next) = CachedGpuImage::from_bgra_image(cw, ch, composited)
            && let Some(old) = self.annotated_preview.replace(next)
        {
            release_gpu_image(old, Some(window), cx);
        }
    }

    fn begin_text_editing(
        &mut self,
        id: u64,
        initial_text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.editing_text_id = Some(id);
        let val = initial_text.to_owned();
        self.text_input
            .update(cx, |s, cx| s.set_value(val, window, cx));
        window.activate_window();
        focus_textarea(&self.text_input, None, window, cx);
        let text_input = self.text_input.clone();
        window.defer(cx, move |w, cx| focus_textarea(&text_input, None, w, cx));
        self.refresh_annotated_preview(window, cx);
        cx.notify();
    }

    pub(super) fn finish_text_editing(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let Some(id) = self.editing_text_id.take() else {
            return;
        };
        let live = self
            .text_input
            .read(cx)
            .value()
            .trim_end_matches('\n')
            .to_owned();
        self.annotations.update_text_by_id(id, live);
        let _ = self.annotations.finalize_empty_text(id);
        self.text_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        focus_raw_handle(&self.focus_handle, window, cx);
        self.refresh_annotated_preview(window, cx);
        cx.notify();
    }

    pub(super) fn flush_pending_edits(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.editing_text_id.is_some() {
            self.finish_text_editing(window, cx);
        }
    }

    pub(super) fn active_selection_rect(&self) -> Option<SelectionRect> {
        self.fsm.active_selection()
    }

    pub(super) fn restore_root_focus(&self, window: &mut Window, cx: &mut Context<'_, Self>) {
        focus_raw_handle(&self.focus_handle, window, cx);
    }

    pub(super) fn toggle_shape_tool(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let target = match self.shape_mode {
            ShapeSubTool::Rect => AnnotationTool::Rect,
            ShapeSubTool::Ellipse => AnnotationTool::Ellipse,
        };
        let is_shape = matches!(
            self.annotations.tool,
            AnnotationTool::Rect | AnnotationTool::Ellipse
        );
        self.flush_pending_edits(window, cx);
        self.annotations.set_tool(if is_shape {
            AnnotationTool::Select
        } else {
            target
        });
        cx.notify();
    }

    pub(super) fn select_shape_mode(
        &mut self,
        mode: ShapeSubTool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_pending_edits(window, cx);
        self.shape_mode = mode;
        let tool = match mode {
            ShapeSubTool::Rect => AnnotationTool::Rect,
            ShapeSubTool::Ellipse => AnnotationTool::Ellipse,
        };
        self.annotations.set_tool(tool);
        cx.notify();
    }

    fn apply_arrow_mode(&mut self) {
        match self.arrow_mode {
            ArrowSubTool::Regular => self.annotations.set_arrow_style(false),
            ArrowSubTool::Tapered => self.annotations.set_arrow_style(true),
            ArrowSubTool::TaperedNumbered => self.annotations.set_numbered_arrow_style(true),
        }
    }

    pub(super) fn toggle_arrow_tool(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let is_arrow = matches!(
            self.annotations.tool,
            AnnotationTool::Arrow | AnnotationTool::NumberedArrow
        );
        self.flush_pending_edits(window, cx);
        if is_arrow {
            self.annotations.set_tool(AnnotationTool::Select);
        } else {
            self.apply_arrow_mode();
        }
        cx.notify();
    }

    pub(super) fn select_arrow_mode(
        &mut self,
        mode: ArrowSubTool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_pending_edits(window, cx);
        self.arrow_mode = mode;
        self.apply_arrow_mode();
        cx.notify();
    }

    pub(super) fn toggle_mosaic_tool(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let target = match self.mosaic_mode {
            MosaicSubTool::Brush => AnnotationTool::MosaicBrush,
            MosaicSubTool::Mosaic => AnnotationTool::Mosaic,
            MosaicSubTool::GaussianBlur => AnnotationTool::Blur,
        };
        let is_mosaic = matches!(
            self.annotations.tool,
            AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur
        );
        self.flush_pending_edits(window, cx);
        self.annotations.set_tool(if is_mosaic {
            AnnotationTool::Select
        } else {
            target
        });
        cx.notify();
    }

    pub(super) fn select_mosaic_mode(
        &mut self,
        mode: MosaicSubTool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_pending_edits(window, cx);
        self.mosaic_mode = mode;
        let tool = match mode {
            MosaicSubTool::Brush => AnnotationTool::MosaicBrush,
            MosaicSubTool::Mosaic => AnnotationTool::Mosaic,
            MosaicSubTool::GaussianBlur => AnnotationTool::Blur,
        };
        self.annotations.set_tool(tool);
        cx.notify();
    }

    pub(super) fn toggle_glow_enabled(&mut self, cx: &mut Context<'_, Self>) {
        let next = !self.annotations.glow_enabled;
        self.annotations.set_glow_enabled(next);
        cx.notify();
    }

    pub(super) fn select_glow_color(
        &mut self,
        color: Option<AnnotationColor>,
        cx: &mut Context<'_, Self>,
    ) {
        if self.annotations.glow_enabled && self.annotations.glow_color_override == color {
            self.annotations.set_glow_color(None);
        } else {
            self.annotations.set_glow_color(color);
        }
        cx.notify();
    }

    pub(super) fn toggle_tool(
        &mut self,
        tool: AnnotationTool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_pending_edits(window, cx);
        let next = if self.annotations.tool == tool {
            AnnotationTool::Select
        } else {
            tool
        };
        self.annotations.set_tool(next);
        cx.notify();
    }

    pub(super) fn select_annotation_color(
        &mut self,
        color: AnnotationColor,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.annotations.set_color(color);
        if let Some(id) = self.editing_text_id {
            let fs = self.annotations.font_size;
            self.annotations.update_text_style_by_id(id, color, fs);
            focus_textarea(&self.text_input, None, window, cx);
        }
        cx.notify();
    }

    pub(super) fn step_tool_size(
        &mut self,
        delta_steps: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(id) = self.editing_text_id {
            let next_fs = (self.annotations.font_size + delta_steps * 2.0).clamp(
                cbx_shell_fsm::ANNOTATION_FONT_MIN,
                cbx_shell_fsm::ANNOTATION_FONT_MAX,
            );
            self.annotations.font_size = next_fs;
            self.annotations
                .update_text_style_by_id(id, self.annotations.color, next_fs);
            if !self.is_text_input_focused(window, cx) {
                focus_textarea(&self.text_input, None, window, cx);
            }
            cx.notify();
            return;
        }
        if self.annotations.adjust_wheel_with_selection(delta_steps) {
            self.refresh_annotated_preview(window, cx);
        }
        cx.notify();
    }

    pub(super) fn trigger_undo(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.flush_pending_edits(window, cx);
        if self.annotations.undo() {
            self.refresh_annotated_preview(window, cx);
            cx.notify();
        }
    }

    pub(super) fn trigger_redo(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.flush_pending_edits(window, cx);
        if self.annotations.redo() {
            self.refresh_annotated_preview(window, cx);
            cx.notify();
        }
    }

    pub(super) fn trigger_cancel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.flush_pending_edits(window, cx);
        self.emit_outcome(ScreenshotOutcome::Cancelled);
        cx.notify();
    }

    pub(super) fn trigger_commit(
        &mut self,
        action: ScreenshotAction,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_pending_edits(window, cx);
        self.apply_fsm_input(ScreenshotInput::CommitAction(action), cx);
    }

    fn local_to_annotation_point(&self, lx: f32, ly: f32) -> Option<AnnotationPoint> {
        let sel = self.fsm.active_selection()?;
        let (sx, sy, _, _) = self.selection_to_local(sel);
        let scale = self.safe_scale();
        Some(AnnotationPoint::new((lx - sx) * scale, (ly - sy) * scale))
    }

    fn screenshot_cursor_context(&self) -> ScreenshotCursorContext {
        let state = self.fsm.state();
        let (dragging_handle, dragging_move, dragging_new) = match state {
            ScreenshotState::Selected {
                drag: Some(SelectionDragOp::Resizing { handle, .. }),
                ..
            } => (Some(handle), false, false),
            ScreenshotState::Selected {
                drag: Some(SelectionDragOp::Moving { .. }),
                ..
            } => (None, true, false),
            ScreenshotState::DraggingNew { .. } => (None, false, true),
            _ => (None, false, false),
        };
        let hovered_handle = self.cursor_local.and_then(|(lx, ly)| {
            if !matches!(state, ScreenshotState::Selected { drag: None, .. }) {
                return None;
            }
            let pos = self.local_to_physical(lx, ly);
            let hit_radius_phys = (HANDLE_HIT_RADIUS_LOGICAL * self.safe_scale()).round() as i32;
            self.fsm
                .active_selection()
                .and_then(|sel| hit_test_resize_handle(sel, pos, hit_radius_phys))
        });
        let annotation_pt = self
            .cursor_local
            .and_then(|(lx, ly)| self.local_to_annotation_point(lx, ly));
        let hovering_arrow_endpoint =
            annotation_pt.is_some_and(|pt| self.annotations.hit_test_arrow_endpoint(pt).is_some());
        let hovering_annotation = annotation_pt.is_some_and(|pt| {
            self.annotations.hit_test_item(pt).is_some() || hovering_arrow_endpoint
        });
        let hovering_inside_selection = match (self.cursor_local, state) {
            (Some((lx, ly)), ScreenshotState::Selected { selection, .. }) => {
                let pos = self.local_to_physical(lx, ly);
                selection.contains_point(pos.0, pos.1)
            }
            _ => false,
        };
        ScreenshotCursorContext {
            editing_text: self.editing_text_id.is_some(),
            tool: self.annotations.tool,
            hovered_handle,
            dragging_handle,
            dragging_move,
            dragging_new,
            annotating_active: self.annotating_active,
            hovering_annotation,
            hovering_inside_selection,
            hovering_arrow_endpoint,
        }
    }

    #[cfg(test)]
    pub(crate) fn has_gpu_image(&self) -> bool {
        self.gpu_image.is_some()
    }

    #[cfg(test)]
    pub(crate) fn fsm_state(&self) -> ScreenshotState {
        self.fsm.state()
    }

    #[cfg(test)]
    pub(crate) fn active_tool(&self) -> AnnotationTool {
        self.annotations.tool
    }

    #[cfg(test)]
    pub(crate) fn editing_text_id(&self) -> Option<u64> {
        self.editing_text_id
    }

    #[cfg(test)]
    pub(crate) fn text_input_value(&self, cx: &App) -> String {
        self.text_input.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(crate) fn annotation_items(&self) -> &[AnnotationItem] {
        &self.annotations.items
    }

    #[cfg(test)]
    pub(crate) fn is_ocr_panel_open(&self) -> bool {
        self.ocr_panel.is_open()
    }

    #[cfg(test)]
    pub(crate) fn ocr_panel_text(&self, cx: &App) -> String {
        self.ocr_panel.textarea.read(cx).value().to_string()
    }

    #[cfg(test)]
    pub(crate) fn seed_ocr_ready_text(
        &mut self,
        text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.ocr_panel.generation = self.ocr_panel.generation.wrapping_add(1);
        self.ocr_panel.status =
            crate::shell::screenshot::ocr_panel::OcrPanelStatus::Ready(text.to_owned());
        cbx_ui_primitives::sync_readonly_textarea(&self.ocr_panel.textarea, text, window, cx);
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn current_canvas_cursor(&self) -> gpui_kit::CursorStyle {
        resolve_screenshot_cursor(self.screenshot_cursor_context())
    }

    #[cfg(test)]
    pub(crate) fn is_text_input_focused(&self, window: &Window, cx: &App) -> bool {
        self.text_input.read(cx).focus_handle(cx).is_focused(window)
    }

    pub(super) fn safe_scale(&self) -> f32 {
        if self.frame.scale_factor.is_finite() && self.frame.scale_factor > 0.25 {
            self.frame.scale_factor
        } else {
            1.0
        }
    }

    fn local_to_physical(&self, local_x: f32, local_y: f32) -> (i32, i32) {
        let scale = self.safe_scale();
        let px_x = self
            .frame
            .bounds
            .0
            .saturating_add((local_x * scale).round() as i32);
        let px_y = self
            .frame
            .bounds
            .1
            .saturating_add((local_y * scale).round() as i32);
        (px_x, px_y)
    }

    fn selection_to_local(&self, rect: SelectionRect) -> (f32, f32, f32, f32) {
        let scale = self.safe_scale();
        let x = (rect.x.saturating_sub(self.frame.bounds.0)) as f32 / scale;
        let y = (rect.y.saturating_sub(self.frame.bounds.1)) as f32 / scale;
        let w = (rect.width as f32 / scale).max(1.0);
        let h = (rect.height as f32 / scale).max(1.0);
        (x, y, w, h)
    }

    fn emit_outcome(&mut self, outcome: ScreenshotOutcome) {
        if self.emitted {
            return;
        }
        self.emitted = true;
        (self.on_outcome)(outcome);
    }

    fn apply_fsm_input(&mut self, input: ScreenshotInput, cx: &mut Context<'_, Self>) {
        match self.fsm.transition(input) {
            ScreenshotEffect::None => {}
            ScreenshotEffect::Commit { action, selection } => {
                self.emit_outcome(ScreenshotOutcome::Commit {
                    action,
                    selection,
                    frame: Arc::clone(&self.frame),
                    annotations: self.annotations.items.clone(),
                });
            }
            ScreenshotEffect::Dismissed => {
                self.emit_outcome(ScreenshotOutcome::Cancelled);
            }
        }
        cx.notify();
    }

    fn handle_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.editing_text_id.is_none()
            && !self.ocr_panel.is_open()
            && !self.focus_handle.is_focused(window)
        {
            focus_raw_handle(&self.focus_handle, window, cx);
        }
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        if self.annotating_active
            && let Some(pt) = self.local_to_annotation_point(lx, ly)
        {
            self.annotations.pointer_move(pt);
            self.refresh_annotated_preview(window, cx);
            cx.notify();
            return;
        }
        let pos = self.local_to_physical(lx, ly);
        let snapped_window = hit_test_snap_window(&self.window_rects, pos, self.frame.bounds);
        self.apply_fsm_input(
            ScreenshotInput::PointerMove {
                pos,
                snapped_window,
                shift_held: ev.modifiers.shift,
            },
            cx,
        );
    }

    fn handle_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));

        if self.editing_text_id.is_some() {
            self.finish_text_editing(window, cx);
        }

        let pos = self.local_to_physical(lx, ly);
        let hit_radius_phys = (HANDLE_HIT_RADIUS_LOGICAL * self.safe_scale()).round() as i32;
        let hit_handle = matches!(
            self.fsm.state(),
            ScreenshotState::Selected { drag: None, .. }
        )
        .then(|| {
            self.fsm
                .active_selection()
                .and_then(|sel| hit_test_resize_handle(sel, pos, hit_radius_phys))
        })
        .flatten();
        let resize_takes_priority = hit_handle.is_some();

        if !resize_takes_priority
            && matches!(
                self.fsm.state(),
                ScreenshotState::Selected { drag: None, .. }
            )
            && let Some(pt) = self.local_to_annotation_point(lx, ly)
        {
            // Text tool opens an empty virtual text input box (or re-edits an existing text mark).
            // `window.prevent_default()` + `cx.stop_propagation()` stop the outer root element's
            // `.track_focus(&self.focus_handle)` mouse handler from stealing focus back from Input.
            if self.annotations.tool == AnnotationTool::Text {
                if let Some(existing_id) = self.annotations.hit_test_text_item(pt)
                    && let Some((_, existing_text, existing_color, existing_fs)) =
                        self.annotations.text_item_by_id(existing_id)
                {
                    let copied = existing_text.to_owned();
                    self.annotations.selected_id = Some(existing_id);
                    self.annotations.color = existing_color;
                    self.annotations.font_size = existing_fs;
                    self.begin_text_editing(existing_id, &copied, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                self.annotations.pointer_down(pt);
                if let Some(new_id) = self.annotations.selected_id {
                    self.begin_text_editing(new_id, "", window, cx);
                }
                window.prevent_default();
                cx.stop_propagation();
                return;
            }

            let wants_annotation = self.annotations.tool != AnnotationTool::Select
                || (!self.annotations.items.is_empty()
                    && (self.annotations.hit_test_arrow_endpoint(pt).is_some()
                        || self.annotations.hit_test_item(pt).is_some()));
            if wants_annotation {
                self.annotating_active = true;
                self.annotations.pointer_down(pt);
                self.refresh_annotated_preview(window, cx);
                cx.notify();
                return;
            }
        }
        if ev.click_count >= 2 {
            self.apply_fsm_input(ScreenshotInput::DoubleClick { pos }, cx);
            return;
        }
        self.apply_fsm_input(
            ScreenshotInput::PointerDown {
                pos,
                hit_handle,
                shift_held: ev.modifiers.shift,
            },
            cx,
        );
    }

    fn handle_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        if self.annotating_active {
            self.annotating_active = false;
            self.annotations.pointer_up();
            self.refresh_annotated_preview(window, cx);
            cx.notify();
            return;
        }
        let pos = self.local_to_physical(lx, ly);
        self.apply_fsm_input(
            ScreenshotInput::PointerUp {
                pos,
                shift_held: ev.modifiers.shift,
            },
            cx,
        );
    }

    fn handle_right_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        let pos = self.local_to_physical(lx, ly);

        let inside_selection = self
            .fsm
            .active_selection()
            .is_some_and(|sel| sel.contains_point(pos.0, pos.1));

        if !inside_selection {
            self.trigger_cancel(window, cx);
            cx.stop_propagation();
            return;
        }

        if self.annotations.draft.is_some() && self.annotations.cancel_draft() {
            self.refresh_annotated_preview(window, cx);
            cx.notify();
            cx.stop_propagation();
        }
    }

    fn consume_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let editing = self.editing_text_id.is_some();
        if !editing
            && self.annotations.tool == AnnotationTool::Select
            && !self.annotations.has_scalable_selection()
        {
            return false;
        }
        let (lines_y, pixels_y) = match ev.delta {
            ScrollDelta::Lines(d) => (Some(d.y), None),
            ScrollDelta::Pixels(d) => (None, Some(f32::from(d.y))),
        };
        let steps = accumulate_wheel_steps(&mut self.wheel_pixel_accum, lines_y, pixels_y);
        if steps.abs() >= 1.0 {
            self.step_tool_size(steps, window, cx);
        }
        editing || steps.abs() >= 1.0
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        let primary_mod = if primary_modifier_is_command() {
            ev.keystroke.modifiers.platform
        } else {
            ev.keystroke.modifiers.control
        };

        // While the virtual text input box is active, only intercept Escape to commit & exit;
        // `TextareaState::submit_on_enter(true)` routes plain Enter to commit and Shift+Enter to newline.
        if self.editing_text_id.is_some() {
            if key == "escape" {
                self.finish_text_editing(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        // While the inline OCR result panel is open, Escape closes the panel first while all other
        // shortcuts (e.g. Cmd/Ctrl+C, Cmd/Ctrl+A) flow naturally to the selectable text box.
        if self.ocr_panel.is_open() {
            if key == "escape" {
                self.close_ocr_panel(window, cx);
                cx.stop_propagation();
            }
            return;
        }

        match key {
            "z" | "Z" if primary_mod && ev.keystroke.modifiers.shift => {
                self.trigger_redo(window, cx);
                cx.stop_propagation();
                return;
            }
            "z" | "Z" if primary_mod => {
                self.trigger_undo(window, cx);
                cx.stop_propagation();
                return;
            }
            "backspace" | "delete" if self.annotations.selected_id.is_some() => {
                if self.annotations.delete_selected() {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            _ => {}
        }

        match key {
            "escape" => {
                self.apply_fsm_input(ScreenshotInput::EscapePressed, cx);
                cx.stop_propagation();
            }
            "enter" => {
                self.trigger_commit(ScreenshotAction::Copy, window, cx);
                cx.stop_propagation();
            }
            "t" | "T" => {
                self.trigger_commit(ScreenshotAction::Pin, window, cx);
                cx.stop_propagation();
            }
            "o" | "O" => {
                self.start_inline_ocr(window, cx);
                cx.stop_propagation();
            }
            "s" | "S" if primary_mod => {
                self.trigger_commit(ScreenshotAction::Save, window, cx);
                cx.stop_propagation();
            }
            "c" | "C" if !primary_mod => {
                if let Some((lx, ly)) = self.cursor_local
                    && let Some((_, center)) =
                        sample_loupe_grid(&self.frame, lx, ly, DEFAULT_COLOR_PICKER_GRID_RADIUS)
                {
                    let text = format_color_copy_text(center, self.rgb_mode);
                    self.emit_outcome(ScreenshotOutcome::ColorPicked { text });
                    cx.stop_propagation();
                }
            }
            "=" | "+"
                if !primary_mod
                    && !ev.keystroke.modifiers.control
                    && self.annotations.has_scalable_selection() =>
            {
                if self.annotations.scale_selected_item(1.0) {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "-" if !primary_mod
                && !ev.keystroke.modifiers.control
                && self.annotations.has_scalable_selection() =>
            {
                if self.annotations.scale_selected_item(-1.0) {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "up" => {
                self.apply_fsm_input(
                    ScreenshotInput::ArrowNudge {
                        direction: NudgeDirection::Up,
                        shift_held: ev.keystroke.modifiers.shift,
                    },
                    cx,
                );
                cx.stop_propagation();
            }
            "down" => {
                self.apply_fsm_input(
                    ScreenshotInput::ArrowNudge {
                        direction: NudgeDirection::Down,
                        shift_held: ev.keystroke.modifiers.shift,
                    },
                    cx,
                );
                cx.stop_propagation();
            }
            "left" => {
                self.apply_fsm_input(
                    ScreenshotInput::ArrowNudge {
                        direction: NudgeDirection::Left,
                        shift_held: ev.keystroke.modifiers.shift,
                    },
                    cx,
                );
                cx.stop_propagation();
            }
            "right" => {
                self.apply_fsm_input(
                    ScreenshotInput::ArrowNudge {
                        direction: NudgeDirection::Right,
                        shift_held: ev.keystroke.modifiers.shift,
                    },
                    cx,
                );
                cx.stop_propagation();
            }
            _ => {}
        }
    }

    fn render_dim_mask(
        &self,
        disp_w: f32,
        disp_h: f32,
        active_rect: Option<SelectionRect>,
    ) -> Vec<AnyElement> {
        let mask_bg = hsla(0.0, 0.0, 0.0, 0.46);
        let Some(rect) = active_rect else {
            return vec![div().absolute().inset_0().bg(mask_bg).into_any_element()];
        };
        let (x, y, w, h) = self.selection_to_local(rect);
        let right = (x + w).min(disp_w);
        let bottom = (y + h).min(disp_h);
        let top_h = y.max(0.0);
        let bottom_h = (disp_h - bottom).max(0.0);
        let left_w = x.max(0.0);
        let right_w = (disp_w - right).max(0.0);

        vec![
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .w(px(disp_w))
                .h(px(top_h))
                .bg(mask_bg)
                .into_any_element(),
            div()
                .absolute()
                .left(px(0.0))
                .top(px(bottom))
                .w(px(disp_w))
                .h(px(bottom_h))
                .bg(mask_bg)
                .into_any_element(),
            div()
                .absolute()
                .left(px(0.0))
                .top(px(top_h))
                .w(px(left_w))
                .h(px((bottom - top_h).max(0.0)))
                .bg(mask_bg)
                .into_any_element(),
            div()
                .absolute()
                .left(px(right))
                .top(px(top_h))
                .w(px(right_w))
                .h(px((bottom - top_h).max(0.0)))
                .bg(mask_bg)
                .into_any_element(),
        ]
    }

    fn render_selection_chrome(
        &self,
        rect: SelectionRect,
        show_handles: bool,
        palette: &ThemePalette,
    ) -> Vec<AnyElement> {
        let (x, y, w, h) = self.selection_to_local(rect);
        let mut els: Vec<AnyElement> = Vec::with_capacity(11);

        els.push(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .border_1()
                .border_color(palette.accent_blue)
                .into_any_element(),
        );

        let badge_y = if y >= 26.0 { y - 24.0 } else { y + 6.0 };
        let badge_x = x.max(6.0);
        els.push(
            div()
                .absolute()
                .left(px(badge_x))
                .top(px(badge_y))
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(5.0))
                .bg(hsla(0.0, 0.0, 0.08, 0.86))
                .font_family(mono_font_family())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xF8FAFC))
                .child(format!("{} × {}", rect.width, rect.height))
                .into_any_element(),
        );

        if show_handles {
            let half = HANDLE_VISUAL_SIZE * 0.5;
            let mid_x = x + w * 0.5;
            let mid_y = y + h * 0.5;
            let coords = [
                (x, y),
                (mid_x, y),
                (x + w, y),
                (x + w, mid_y),
                (x + w, y + h),
                (mid_x, y + h),
                (x, y + h),
                (x, mid_y),
            ];
            for (handle, (hx, hy)) in ResizeHandle::ALL.iter().copied().zip(coords) {
                els.push(
                    div()
                        .absolute()
                        .left(px(hx - half))
                        .top(px(hy - half))
                        .w(px(HANDLE_VISUAL_SIZE))
                        .h(px(HANDLE_VISUAL_SIZE))
                        .rounded(px(1.5))
                        .bg(rgb(0xFFFFFF))
                        .border_1()
                        .border_color(palette.accent_blue)
                        .cursor(resize_handle_cursor(handle))
                        .into_any_element(),
                );
            }
        }

        els
    }

    fn render_virtual_text_input_box(
        &self,
        selection: SelectionRect,
        palette: &ThemePalette,
        cx: &Context<'_, Self>,
    ) -> Option<AnyElement> {
        let id = self.editing_text_id?;
        let (pos, _, color, font_size) = self.annotations.text_item_by_id(id)?;
        let (sx, sy, sw, _sh) = self.selection_to_local(selection);
        let scale = self.safe_scale();
        let font_px = (font_size / scale).clamp(10.0, 72.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let box_x = (sx + pos.x / scale - VIRTUAL_TEXT_BOX_PAD_X).max(sx);
        let box_y = (sy + pos.y / scale - VIRTUAL_TEXT_BOX_PAD_Y).max(sy);
        let max_w = ((sx + sw) - box_x - 4.0).max(VIRTUAL_TEXT_BOX_MIN_W);

        let (box_w, text_h, box_h) = compute_virtual_text_box_metrics(
            &self.text_input.read(cx).value(),
            font_px,
            line_px,
            VIRTUAL_TEXT_BOX_MIN_W,
            max_w,
            VIRTUAL_TEXT_BOX_PAD_Y,
        );
        let text_ink = rgb(color.to_hex_u32());
        let box_bg = if color == AnnotationColor::WHITE {
            hsla(0.0, 0.0, 0.06, 0.28)
        } else {
            hsla(0.0, 0.0, 1.0, 0.14)
        };

        let view_weak = cx.entity().downgrade();
        Some(
            div()
                .id("screenshot-text-input-box")
                .debug_selector(|| "screenshot-text-input-box".to_owned())
                .occlude()
                .absolute()
                .left(px(box_x))
                .top(px(box_y))
                .w(px(box_w))
                .min_h(px(box_h))
                .px(px(VIRTUAL_TEXT_BOX_PAD_X))
                .py(px(VIRTUAL_TEXT_BOX_PAD_Y))
                .rounded(px(4.0))
                .bg(box_bg)
                .border_1()
                .border_color(palette.accent_blue)
                .shadow(palette.popover_shadows())
                .cursor_text()
                .flex()
                .items_start()
                .font_family(ui_font_family())
                .text_size(px(font_px))
                .line_height(px(line_px))
                .text_color(text_ink)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(
                    gpui_kit::canvas(
                        |_, _, _| {},
                        move |_, _, window, _| {
                            let view = view_weak.clone();
                            window.on_mouse_event(move |ev: &ScrollEvent, phase, win, cx| {
                                if phase == gpui_kit::DispatchPhase::Capture
                                    && view.upgrade().is_some_and(|e| {
                                        e.update(cx, |this, cx| {
                                            this.consume_scroll_wheel(ev, win, cx)
                                        })
                                    })
                                {
                                    cx.stop_propagation();
                                }
                            });
                        },
                    )
                    .absolute()
                    .size_0(),
                )
                .child(
                    div().w_full().min_w_0().child(textarea_shield(
                        "screenshot-text-input-shield",
                        Textarea::new(&self.text_input)
                            .appearance(false)
                            .bordered(false)
                            .h(px(text_h))
                            .p_0()
                            .font_family(ui_font_family())
                            .text_size(px(font_px))
                            .line_height(px(line_px))
                            .text_color(text_ink)
                            .into_any_element(),
                    )),
                )
                .into_any_element(),
        )
    }

    fn render_loupe(&self, disp_w: f32, disp_h: f32) -> Option<AnyElement> {
        let (lx, ly) = self.cursor_local?;
        let (grid, center) =
            sample_loupe_grid(&self.frame, lx, ly, DEFAULT_COLOR_PICKER_GRID_RADIUS)?;
        let side = grid.side_len as usize;
        let center_idx = side / 2;

        let (card_x, card_y) =
            compute_loupe_card_origin(lx, ly, disp_w, disp_h, LOUPE_CARD_W, LOUPE_CARD_H);

        let mut rows = div()
            .flex()
            .flex_col()
            .rounded(px(6.0))
            .overflow_hidden()
            .border_1()
            .border_color(hsla(0.0, 0.0, 1.0, 0.25));

        for row in 0..side {
            let mut row_el = div().flex().flex_row();
            for col in 0..side {
                let c = grid
                    .pixels
                    .get(row.saturating_mul(side).saturating_add(col))
                    .copied()
                    .unwrap_or_else(|| RgbColor::new(0, 0, 0));
                let packed = (u32::from(c.r) << 16) | (u32::from(c.g) << 8) | u32::from(c.b);
                let is_center = row == center_idx && col == center_idx;
                let mut cell = div()
                    .w(px(LOUPE_GRID_CELL_PX))
                    .h(px(LOUPE_GRID_CELL_PX))
                    .bg(rgb(packed));
                if is_center {
                    cell = cell.border_1().border_color(rgb(0xFFFFFF));
                }
                row_el = row_el.child(cell);
            }
            rows = rows.child(row_el);
        }

        let color_text = format_color_copy_text(center, self.rgb_mode);
        let swatch_rgb =
            (u32::from(center.r) << 16) | (u32::from(center.g) << 8) | u32::from(center.b);

        Some(
            div()
                .id("screenshot-loupe")
                .absolute()
                .left(px(card_x))
                .top(px(card_y))
                .w(px(LOUPE_CARD_W))
                .p(px(6.0))
                .rounded(px(10.0))
                .bg(hsla(0.0, 0.0, 0.08, 0.88))
                .border_1()
                .border_color(hsla(0.0, 0.0, 1.0, 0.14))
                .flex()
                .flex_col()
                .items_center()
                .gap(px(5.0))
                .child(rows)
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .gap(px(5.0))
                        .child(
                            div()
                                .w(px(10.0))
                                .h(px(10.0))
                                .rounded(px(3.0))
                                .bg(rgb(swatch_rgb))
                                .border_1()
                                .border_color(hsla(0.0, 0.0, 1.0, 0.35)),
                        )
                        .child(
                            div()
                                .font_family(mono_font_family())
                                .text_size(px(10.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(0xF8FAFC))
                                .child(color_text),
                        ),
                )
                .child(
                    div()
                        .font_family(ui_font_family())
                        .text_size(px(9.0))
                        .whitespace_nowrap()
                        .text_color(hsla(0.0, 0.0, 0.82, 0.85))
                        .child(t!("screenshot.loupe_copy_hint").into_owned()),
                )
                .debug_selector(|| "screenshot-loupe".to_owned())
                .into_any_element(),
        )
    }
}

impl Render for ScreenshotOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let cfg = self.runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        let scale = self.safe_scale();
        let disp_w =
            (self.frame.bounds.2.saturating_sub(self.frame.bounds.0) as f32 / scale).max(1.0);
        let disp_h =
            (self.frame.bounds.3.saturating_sub(self.frame.bounds.1) as f32 / scale).max(1.0);

        let state = self.fsm.state();
        let active_rect = match state {
            ScreenshotState::HoverSnap { snapped_rect } => snapped_rect,
            ScreenshotState::DraggingNew { selection, .. } => Some(selection),
            ScreenshotState::Selected { selection, .. } => Some(selection),
            ScreenshotState::Idle => None,
        };
        let is_selected = matches!(state, ScreenshotState::Selected { drag: None, .. });
        let hovering_inside_selection = self.screenshot_cursor_context().hovering_inside_selection;
        let show_loupe = if is_selected {
            hovering_inside_selection
                && !self.annotating_active
                && self.editing_text_id.is_none()
                && !self.ocr_panel.is_open()
        } else {
            !matches!(state, ScreenshotState::Selected { .. })
        };
        let canvas_cursor = resolve_screenshot_cursor(self.screenshot_cursor_context());

        let mut root = div()
            .id("screenshot-overlay-root")
            .debug_selector(|| "screenshot-overlay-root".to_owned())
            .key_context(SCREENSHOT_OVERLAY_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .cursor(canvas_cursor)
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &ToggleLoupeColorFormat, _, cx| {
                this.rgb_mode = !this.rgb_mode;
                cx.notify();
            }))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::handle_right_mouse_down),
            )
            .on_scroll(cx.listener(|this, ev, window, cx| {
                if this.consume_scroll_wheel(ev, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_key_down(cx.listener(Self::handle_key_down));

        if let Some(gpu_img) = &self.gpu_image {
            root = root.child(
                div().absolute().inset_0().child(
                    img(gpu_img.clone().into_image_source())
                        .size_full()
                        .object_fit(ObjectFit::Fill),
                ),
            );
        }

        if let (Some(sel), Some(preview)) = (active_rect, &self.annotated_preview) {
            let (sx, sy, sw, sh) = self.selection_to_local(sel);
            root = root.child(
                div()
                    .absolute()
                    .left(px(sx))
                    .top(px(sy))
                    .w(px(sw))
                    .h(px(sh))
                    .child(
                        img(preview.clone().into_image_source())
                            .size_full()
                            .object_fit(ObjectFit::Fill),
                    ),
            );
        }

        for quad in self.render_dim_mask(disp_w, disp_h, active_rect) {
            root = root.child(quad);
        }

        if let Some(rect) = active_rect {
            for chrome in self.render_selection_chrome(
                rect,
                matches!(state, ScreenshotState::Selected { .. }),
                &palette,
            ) {
                root = root.child(chrome);
            }
        }

        if is_selected
            && let Some(sel) = active_rect
            && let Some(text_box) = self.render_virtual_text_input_box(sel, &palette, cx)
        {
            root = root.child(text_box);
        }

        if is_selected && let Some(sel) = active_rect {
            root = root.child(self.render_toolbar(sel, disp_h, &palette, cx));
            if let Some(ocr_panel) = self.render_ocr_panel(sel, &palette, cx) {
                root = root.child(ocr_panel);
            }
        }

        if show_loupe && let Some(loupe) = self.render_loupe(disp_w, disp_h) {
            root = root.child(loupe);
        }

        root
    }
}
