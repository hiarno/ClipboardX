//! Fullscreen per-display screenshot selection overlay view (`ScreenshotOverlayView`).
//!
//! Renders the frozen display frame via [`CachedGpuImage::from_bgra_image`], a 4-quad dim mask,
//! 1px selection border with 8 resize handles, live `W×H` badge, pixel magnifier loupe (`C` copies
//! HEX/RGB and exits), live virtual text input box with blinking caret, and a single-row
//! horizontal action toolbar driving [`ScreenshotFsm`] and [`AnnotationFsm`].

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationPoint, AnnotationTool, CapturedDisplayFrame,
    RgbColor, ScreenPixelGrid, ScreenWindowRect, ScreenshotAction, SelectionRect,
};
use cbx_platform_shared::{CachedAnnotationCompositor, prewarm_cjk_fallback_font};
use cbx_shell_fsm::{
    AnnotationFsm, ScreenshotEffect, ScreenshotFsm, ScreenshotInput, ScreenshotState,
    SelectionDragOp,
};
use cbx_ui_primitives::ThemePalette;
use gpui_kit::component::input::{InputEvent, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Context, CursorStyle, Entity, FocusHandle, Focusable, Global, KeyBinding, MouseButton,
    MouseDownEvent, ObjectFit, Render, SharedString, Subscription, Window, WindowAppearance, div,
    img, px,
};

use crate::focus_driver::{focus_raw_handle, focus_textarea};
use crate::image_registry::{CachedGpuImage, release_gpu_image};
use crate::runtime::AppRuntime;
use crate::shell::screenshot::actions::{
    ScreenshotCursorContext, crop_bgra_from_slice, hit_test_resize_handle,
    resolve_screenshot_cursor, sample_loupe_grid_from_slice,
};
use crate::shell::screenshot::ocr_panel::OcrPanelState;
use crate::shell::screenshot::vector_canvas::{
    render_vector_annotation_layer, split_raster_and_vector_layers,
};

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

pub(super) const HANDLE_HIT_RADIUS_LOGICAL: f32 = 8.0;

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
    DelayRecapture {
        delay_secs: u8,
    },
    Cancelled,
}

const TOOL_PREFS_PERSIST_DEBOUNCE: Duration = Duration::from_millis(300);

/// Active drag gesture repositioning the live virtual text input box inside the selection.
#[derive(Debug, Clone, Copy)]
pub(super) struct TextBoxDragState {
    pub(super) text_id: u64,
    pub(super) pointer_start_local: (f32, f32),
    pub(super) initial_pos_phys: AnnotationPoint,
}

/// Interactive fullscreen selection overlay bound to one [`CapturedDisplayFrame`].
pub(crate) struct ScreenshotOverlayView {
    pub(super) runtime: Rc<AppRuntime>,
    pub(super) frame: Arc<CapturedDisplayFrame>,
    gpu_image: Option<CachedGpuImage>,
    pub(super) annotated_preview: Option<CachedGpuImage>,
    pub(super) annotation_compositor: CachedAnnotationCompositor,
    pub(super) cached_crop: Option<(SelectionRect, u32, u32, f32, Vec<u8>)>,
    pub(super) last_annotation_preview_at: Option<Instant>,
    tool_prefs_persist_gen: u64,
    tool_prefs_dirty: bool,
    pub(super) annotations: AnnotationFsm,
    pub(super) shape_mode: ShapeSubTool,
    pub(super) arrow_mode: ArrowSubTool,
    pub(super) mosaic_mode: MosaicSubTool,
    pub(super) annotating_active: bool,
    pub(super) text_input: Entity<TextareaState>,
    pub(super) editing_text_id: Option<u64>,
    pub(super) text_box_drag: Option<TextBoxDragState>,
    pub(super) text_box_resize: Option<super::text_box::TextBoxResizeState>,
    pub(super) text_box_manual_width: bool,
    pub(super) wheel_pixel_accum: f32,
    _text_input_sub: Subscription,
    pub(super) ocr_panel: OcrPanelState,
    pub(super) window_rects: Vec<ScreenWindowRect>,
    pub(super) snap_cycle_index: usize,
    pub(super) fsm: ScreenshotFsm,
    pub(super) cursor_local: Option<(f32, f32)>,
    pub(super) rgb_mode: bool,
    pub(super) loupe_hint: SharedString,
    cached_palette: (WindowAppearance, ThemePalette),
    pub(super) last_focus_request_at: Option<Instant>,
    pub(super) last_loupe_visible: bool,
    pub(super) last_cursor_style: CursorStyle,
    pub(super) emitted: bool,
    pub(super) focus_handle: FocusHandle,
    pub(super) on_outcome: Rc<dyn Fn(ScreenshotOutcome)>,
    pub(super) on_selection_started: Option<Rc<dyn Fn(u32)>>,
}

impl Focusable for ScreenshotOverlayView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ScreenshotOverlayView {
    #[cfg(test)]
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
        Self::new_with_gpu_image(
            runtime,
            frame,
            gpu_image,
            window_rects,
            None,
            on_outcome,
            window,
            cx,
        )
    }

    /// Zero-copy constructor taking ownership of a pre-built [`CachedGpuImage`] whose internal
    /// BGRA buffer serves both GPU presentation and read-only loupe/crop queries without cloning
    /// the full-display framebuffer.
    #[expect(
        clippy::too_many_arguments,
        reason = "constructor binds frame, cursor, and callbacks once"
    )]
    pub(crate) fn new_with_gpu_image(
        runtime: Rc<AppRuntime>,
        frame: Arc<CapturedDisplayFrame>,
        gpu_image: Option<CachedGpuImage>,
        window_rects: Vec<ScreenWindowRect>,
        initial_cursor_phys: Option<cbx_model::ScreenPoint>,
        on_outcome: Rc<dyn Fn(ScreenshotOutcome)>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let mut fsm = ScreenshotFsm::new();
        let _ = fsm.transition(ScreenshotInput::StartSession {
            display_bounds: frame.bounds,
        });
        ensure_screenshot_overlay_key_bindings(cx);
        let focus_handle = cx.focus_handle();
        focus_raw_handle(&focus_handle, window, cx);

        let text_input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).submit_on_enter(true);
            state
                .set_scrollbar_renderer(Some(Rc::new(|_, _, _| div().size_0().into_any_element())));
            state
        });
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
        let init_scale = if frame.scale_factor.is_finite() && frame.scale_factor > 0.25 {
            frame.scale_factor
        } else {
            1.0
        };
        let prefs = runtime.snapshot_config().window.screenshot_tool_prefs();
        let mut annotations = AnnotationFsm::new();
        annotations.display_scale = init_scale;
        annotations.set_stroke_width_for_tool(AnnotationTool::Rect, prefs.shape_stroke_width);
        annotations.set_stroke_width_for_tool(AnnotationTool::Arrow, prefs.arrow_stroke_width);
        annotations.set_stroke_width_for_tool(AnnotationTool::Pen, prefs.pen_stroke_width);
        annotations
            .set_stroke_width_for_tool(AnnotationTool::Highlighter, prefs.highlighter_stroke_width);
        annotations.set_stroke_width_for_tool(AnnotationTool::Mosaic, prefs.mosaic_stroke_width);
        annotations.set_stroke_width_for_tool(AnnotationTool::Eraser, prefs.eraser_stroke_width);
        annotations.stroke_width = prefs.arrow_stroke_width;
        annotations.font_size = (prefs.font_size_pt * init_scale).clamp(
            cbx_shell_fsm::ANNOTATION_FONT_MIN,
            cbx_shell_fsm::ANNOTATION_FONT_MAX,
        );
        annotations.color = AnnotationColor::from_hex_u32(prefs.color_hex);
        annotations.glow_enabled = prefs.glow_enabled;
        annotations.glow_color_override = prefs.glow_color_hex.map(AnnotationColor::from_hex_u32);

        let shape_mode = match prefs.shape_mode.as_deref() {
            Some("ellipse") => ShapeSubTool::Ellipse,
            _ => ShapeSubTool::Rect,
        };
        let arrow_mode = match prefs.arrow_mode.as_deref() {
            Some("regular") => ArrowSubTool::Regular,
            Some("tapered") => ArrowSubTool::Tapered,
            _ => ArrowSubTool::TaperedNumbered,
        };
        let mosaic_mode = match prefs.mosaic_mode.as_deref() {
            Some("mosaic") => MosaicSubTool::Mosaic,
            Some("blur") => MosaicSubTool::GaussianBlur,
            _ => MosaicSubTool::Brush,
        };

        let appearance = window.appearance();
        let initial_palette =
            ThemePalette::resolve_for_config(&runtime.snapshot_config(), appearance);
        let loupe_hint: SharedString = crate::t!("screenshot.loupe_copy_hint").into_owned().into();
        let cursor_local = initial_cursor_phys.and_then(|pt| {
            let b = frame.bounds;
            if pt.0 >= b.0 && pt.0 < b.2 && pt.1 >= b.1 && pt.1 < b.3 {
                let lx = (pt.0.saturating_sub(b.0)) as f32 / init_scale;
                let ly = (pt.1.saturating_sub(b.1)) as f32 / init_scale;
                let snapped =
                    cbx_platform_shared::screenshot_ops::hit_test_snap_window(&window_rects, pt, b);
                let _ = fsm.transition(ScreenshotInput::PointerMove {
                    pos: pt,
                    snapped_window: snapped,
                    shift_held: false,
                });
                Some((lx, ly))
            } else {
                None
            }
        });

        Self {
            runtime,
            frame,
            gpu_image,
            annotated_preview: None,
            annotation_compositor: CachedAnnotationCompositor::new(),
            cached_crop: None,
            last_annotation_preview_at: None,
            tool_prefs_persist_gen: 0,
            tool_prefs_dirty: false,
            annotations,
            shape_mode,
            arrow_mode,
            mosaic_mode,
            annotating_active: false,
            text_input,
            editing_text_id: None,
            text_box_drag: None,
            text_box_resize: None,
            text_box_manual_width: false,
            wheel_pixel_accum: 0.0,
            _text_input_sub,
            ocr_panel,
            window_rects,
            snap_cycle_index: 0,
            fsm,
            cursor_local,
            rgb_mode: false,
            loupe_hint,
            cached_palette: (appearance, initial_palette),
            last_focus_request_at: None,
            last_loupe_visible: cursor_local.is_some(),
            last_cursor_style: CursorStyle::Crosshair,
            emitted: false,
            focus_handle,
            on_outcome,
            on_selection_started: None,
        }
    }

    /// Explicitly drops the fullscreen frozen GPU texture from the window sprite atlas.
    pub(crate) fn release_gpu_resources(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.flush_tool_prefs();
        self.annotation_compositor.invalidate();
        self.cached_crop = None;
        if let Some(image) = self.gpu_image.take() {
            release_gpu_image(image, Some(window), cx);
        }
        if let Some(preview) = self.annotated_preview.take() {
            release_gpu_image(preview, Some(window), cx);
        }
    }

    /// Zero-copy read-only view over the frozen display BGRA8888 pixels.
    pub(super) fn frame_bgra_slice(&self) -> &[u8] {
        if !self.frame.bgra_bytes.is_empty() {
            &self.frame.bgra_bytes
        } else {
            self.gpu_image
                .as_ref()
                .and_then(CachedGpuImage::as_bgra_bytes)
                .unwrap_or(&[])
        }
    }

    /// Samples the live pixel loupe directly from the zero-copy display buffer.
    pub(super) fn sample_loupe_at(
        &self,
        local_x: f32,
        local_y: f32,
        radius: u32,
    ) -> Option<(ScreenPixelGrid, RgbColor)> {
        sample_loupe_grid_from_slice(
            self.frame.width_px,
            self.frame.height_px,
            self.frame.scale_factor,
            self.frame_bgra_slice(),
            local_x,
            local_y,
            radius,
        )
    }

    /// Materializes a compact [`CapturedDisplayFrame`] scoped strictly to `selection` when the
    /// full-screen buffer lives inside `gpu_image` (zero full-display clone on commit or OCR).
    pub(super) fn snapshot_frame_for_selection(
        &self,
        selection: SelectionRect,
    ) -> Arc<CapturedDisplayFrame> {
        if !self.frame.bgra_bytes.is_empty() {
            return Arc::clone(&self.frame);
        }
        let local_rect = SelectionRect::new(
            selection.x.saturating_sub(self.frame.bounds.0),
            selection.y.saturating_sub(self.frame.bounds.1),
            selection.width,
            selection.height,
        );
        let Some((cw, ch, cropped)) = crop_bgra_from_slice(
            self.frame.width_px,
            self.frame.height_px,
            self.frame_bgra_slice(),
            local_rect,
        ) else {
            return Arc::clone(&self.frame);
        };
        let scale = self.safe_scale();
        Arc::new(CapturedDisplayFrame {
            display_id: self.frame.display_id,
            bounds: (
                selection.x,
                selection.y,
                selection.x.saturating_add(cw as i32),
                selection.y.saturating_add(ch as i32),
            ),
            logical_x: self.frame.logical_x + local_rect.x as f32 / scale,
            logical_y: self.frame.logical_y + local_rect.y as f32 / scale,
            logical_width: cw as f32 / scale,
            logical_height: ch as f32 / scale,
            scale_factor: self.frame.scale_factor,
            width_px: cw,
            height_px: ch,
            bgra_bytes: cropped,
        })
    }

    fn compute_text_wrap_width_phys(&self, selection: SelectionRect, font_px: f32) -> f32 {
        self.compute_text_wrap_width_phys_impl(selection, font_px)
    }

    pub(super) fn begin_text_editing(
        &mut self,
        id: u64,
        initial_text: &str,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        cx.background_executor()
            .spawn(async {
                prewarm_cjk_fallback_font();
            })
            .detach();
        self.reset_text_box_chrome();
        self.editing_text_id = Some(id);
        let val = initial_text.to_owned();
        if let Some(sel) = self.fsm.active_selection()
            && let Some((pos, _, _, font_size)) = self.annotations.text_item_by_id(id)
        {
            let font_px = (font_size / self.safe_scale()).clamp(10.0, 72.0);
            let wrap_w = self.compute_text_wrap_width_phys(sel, font_px);
            let _ = self
                .annotations
                .set_text_layout_by_id(id, pos, Some(wrap_w));
        }
        self.text_input
            .update(cx, |s, cx| s.set_value(val, window, cx));
        window.activate_window();
        focus_textarea(&self.text_input, None, window, cx);
        let text_input = self.text_input.clone();
        window.defer(cx, move |w, cx| focus_textarea(&text_input, None, w, cx));
        self.refresh_annotated_preview(window, cx);
        cx.notify();
    }

    pub(super) fn begin_text_box_drag(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(id) = self.editing_text_id else {
            return;
        };
        let Some((pos, _, _, _)) = self.annotations.text_item_by_id(id) else {
            return;
        };
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        self.text_box_drag = Some(TextBoxDragState {
            text_id: id,
            pointer_start_local: (lx, ly),
            initial_pos_phys: pos,
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn update_text_box_drag(
        &mut self,
        lx: f32,
        ly: f32,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(drag) = self.text_box_drag else {
            return false;
        };
        let Some(sel) = self.fsm.active_selection() else {
            self.reset_text_box_chrome();
            return false;
        };
        self.cursor_local = Some((lx, ly));
        let scale = self.safe_scale();
        let dx_phys = (lx - drag.pointer_start_local.0) * scale;
        let dy_phys = (ly - drag.pointer_start_local.1) * scale;
        let max_x = (sel.width as f32 - 24.0 * scale).max(0.0);
        let max_y = (sel.height as f32 - 20.0 * scale).max(0.0);
        let next_pos = AnnotationPoint::new(
            (drag.initial_pos_phys.x + dx_phys).clamp(0.0, max_x),
            (drag.initial_pos_phys.y + dy_phys).clamp(0.0, max_y),
        );
        if self
            .annotations
            .text_item_by_id(drag.text_id)
            .is_some_and(|(cur, _, _, _)| cur == next_pos)
        {
            return true;
        }
        self.annotations.set_text_pos_by_id(drag.text_id, next_pos);
        cx.notify();
        true
    }

    pub(super) fn finish_text_box_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.text_box_drag.take().is_none() {
            return false;
        }
        if self.editing_text_id.is_some() {
            focus_textarea(&self.text_input, None, window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn finish_text_editing(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset_text_box_chrome();
        let Some(id) = self.editing_text_id.take() else {
            return;
        };
        let live = self
            .text_input
            .read(cx)
            .value()
            .trim_end_matches('\n')
            .to_owned();
        self.sync_active_text_layout(id, &live);
        self.annotations.update_text_by_id(id, live);
        let _ = self.annotations.finalize_empty_text(id);
        self.text_input
            .update(cx, |s, cx| s.set_value("", window, cx));
        focus_raw_handle(&self.focus_handle, window, cx);
        self.refresh_annotated_preview(window, cx);
        cx.notify();
    }

    pub(super) fn flush_pending_edits(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.reset_text_box_chrome();
        if self.annotating_active {
            self.annotating_active = false;
            self.annotations.pointer_up();
            self.refresh_annotated_preview(window, cx);
        }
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
        let selected_is_shape = matches!(
            self.annotations.selected_item_tool(),
            Some(AnnotationTool::Rect | AnnotationTool::Ellipse)
        );
        if selected_is_shape {
            if self
                .annotations
                .convert_selected_shape_kind(mode == ShapeSubTool::Ellipse)
            {
                self.refresh_annotated_preview(window, cx);
            }
            if matches!(
                self.annotations.tool,
                AnnotationTool::Rect | AnnotationTool::Ellipse
            ) {
                self.annotations.set_tool_keeping_selection(tool);
            }
        } else {
            self.annotations.set_tool(tool);
        }
        self.schedule_persist_tool_prefs(cx);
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
        let (tapered, numbered) = match mode {
            ArrowSubTool::Regular => (false, false),
            ArrowSubTool::Tapered => (true, false),
            ArrowSubTool::TaperedNumbered => (true, true),
        };
        let target = if numbered {
            AnnotationTool::NumberedArrow
        } else {
            AnnotationTool::Arrow
        };
        if self.annotations.is_selected_arrow() {
            self.annotations.arrow_tapered = tapered;
            if self
                .annotations
                .convert_selected_arrow_style(tapered, numbered)
            {
                self.refresh_annotated_preview(window, cx);
            }
            if matches!(
                self.annotations.tool,
                AnnotationTool::Arrow | AnnotationTool::NumberedArrow
            ) {
                self.annotations.set_tool_keeping_selection(target);
            }
        } else {
            self.apply_arrow_mode();
        }
        self.schedule_persist_tool_prefs(cx);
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
        let selected_is_region_mosaic = matches!(
            self.annotations.selected_item_tool(),
            Some(AnnotationTool::Mosaic | AnnotationTool::Blur)
        );
        if selected_is_region_mosaic && mode != MosaicSubTool::Brush {
            if self
                .annotations
                .convert_selected_mosaic_kind(mode == MosaicSubTool::GaussianBlur)
            {
                self.refresh_annotated_preview(window, cx);
            }
            if matches!(
                self.annotations.tool,
                AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur
            ) {
                self.annotations.set_tool_keeping_selection(tool);
            }
        } else {
            self.annotations.set_tool(tool);
        }
        self.schedule_persist_tool_prefs(cx);
        cx.notify();
    }

    pub(super) fn schedule_persist_tool_prefs(&mut self, cx: &mut Context<'_, Self>) {
        self.tool_prefs_dirty = true;
        self.tool_prefs_persist_gen = self.tool_prefs_persist_gen.wrapping_add(1);
        let generation = self.tool_prefs_persist_gen;
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(TOOL_PREFS_PERSIST_DEBOUNCE)
                .await;
            let _ = weak.update(cx, |this, _| {
                if this.tool_prefs_persist_gen == generation && this.tool_prefs_dirty {
                    this.flush_tool_prefs();
                }
            });
        })
        .detach();
    }

    pub(super) fn flush_tool_prefs(&mut self) {
        if !self.tool_prefs_dirty {
            return;
        }
        self.tool_prefs_dirty = false;
        self.persist_tool_prefs();
    }

    pub(super) fn persist_tool_prefs(&self) {
        let font_pt = (self.annotations.font_size / self.safe_scale()).clamp(10.0, 72.0);
        let shape_mode = match self.shape_mode {
            ShapeSubTool::Rect => "rect",
            ShapeSubTool::Ellipse => "ellipse",
        };
        let arrow_mode = match self.arrow_mode {
            ArrowSubTool::Regular => "regular",
            ArrowSubTool::Tapered => "tapered",
            ArrowSubTool::TaperedNumbered => "tapered_numbered",
        };
        let mosaic_mode = match self.mosaic_mode {
            MosaicSubTool::Brush => "brush",
            MosaicSubTool::Mosaic => "mosaic",
            MosaicSubTool::GaussianBlur => "blur",
        };
        self.runtime
            .persist_screenshot_tool_prefs(cbx_model::ScreenshotToolPrefs {
                shape_stroke_width: self.annotations.shape_stroke_width,
                arrow_stroke_width: self.annotations.arrow_stroke_width,
                pen_stroke_width: self.annotations.pen_stroke_width,
                highlighter_stroke_width: self.annotations.highlighter_stroke_width,
                mosaic_stroke_width: self.annotations.mosaic_stroke_width,
                eraser_stroke_width: self.annotations.eraser_stroke_width,
                font_size_pt: font_pt,
                color_hex: self.annotations.color.to_hex_u32(),
                glow_enabled: self.annotations.glow_enabled,
                glow_color_hex: self
                    .annotations
                    .glow_color_override
                    .map(AnnotationColor::to_hex_u32),
                shape_mode: Some(shape_mode.to_owned()),
                arrow_mode: Some(arrow_mode.to_owned()),
                mosaic_mode: Some(mosaic_mode.to_owned()),
            });
    }

    pub(super) fn toggle_glow_enabled(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let next = !self.annotations.glow_enabled;
        self.annotations.set_glow_enabled(next);
        if self.annotations.update_selected_glow() {
            self.refresh_annotated_preview(window, cx);
        }
        self.schedule_persist_tool_prefs(cx);
        cx.notify();
    }

    pub(super) fn select_glow_color(
        &mut self,
        color: Option<AnnotationColor>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.annotations.glow_enabled && self.annotations.glow_color_override == color {
            self.annotations.set_glow_color(None);
        } else {
            self.annotations.set_glow_color(color);
        }
        if self.annotations.update_selected_glow() {
            self.refresh_annotated_preview(window, cx);
        }
        self.schedule_persist_tool_prefs(cx);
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
        if next == AnnotationTool::Text {
            cx.background_executor()
                .spawn(async {
                    prewarm_cjk_fallback_font();
                })
                .detach();
        }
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
        } else if self.annotations.update_selected_color(color) {
            self.refresh_annotated_preview(window, cx);
        }
        self.schedule_persist_tool_prefs(cx);
        cx.notify();
    }

    pub(super) fn step_tool_size(
        &mut self,
        delta_steps: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let scale = self.safe_scale();
        if let Some(id) = self.editing_text_id {
            let next_fs = (self.annotations.font_size + delta_steps * 2.0 * scale).clamp(
                cbx_shell_fsm::ANNOTATION_FONT_MIN,
                cbx_shell_fsm::ANNOTATION_FONT_MAX,
            );
            self.annotations.font_size = next_fs;
            self.annotations
                .update_text_style_by_id(id, self.annotations.color, next_fs);
            if !self.is_text_input_focused(window, cx) {
                focus_textarea(&self.text_input, None, window, cx);
            }
            self.schedule_persist_tool_prefs(cx);
            cx.notify();
            return;
        }
        if self
            .annotations
            .adjust_size_with_selection(delta_steps, 2.0 * scale)
        {
            self.refresh_annotated_preview(window, cx);
        }
        self.schedule_persist_tool_prefs(cx);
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
        self.apply_fsm_input(ScreenshotInput::CommitAction(action), window, cx);
    }

    pub(super) fn local_to_annotation_point(&self, lx: f32, ly: f32) -> Option<AnnotationPoint> {
        let sel = self.fsm.active_selection()?;
        let (sx, sy, _, _) = self.selection_to_local(sel);
        let scale = self.safe_scale();
        Some(AnnotationPoint::new((lx - sx) * scale, (ly - sy) * scale))
    }

    pub(super) fn screenshot_cursor_context(&self) -> ScreenshotCursorContext {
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
        let hovered_annotation_rect_handle =
            annotation_pt.and_then(|pt| self.annotations.hit_test_rect_handle(pt).map(|(_, h)| h));
        let hovering_arrow_endpoint = annotation_pt.is_some_and(|pt| {
            if self.annotations.tool == AnnotationTool::Select {
                self.annotations.hit_test_arrow_endpoint(pt).is_some()
            } else {
                self.annotations
                    .selected_id
                    .and_then(|sel| self.annotations.items.iter().find(|it| it.id == sel))
                    .and_then(|it| it.hit_test_arrow_endpoint_with_scale(pt, self.safe_scale()))
                    .is_some()
            }
        });
        let hovering_selected_annotation =
            annotation_pt.is_some_and(|pt| self.annotations.hit_test_selected_item(pt));
        let hovering_annotation = annotation_pt.is_some_and(|pt| {
            self.annotations.hit_test_item(pt).is_some()
                || hovering_arrow_endpoint
                || hovered_annotation_rect_handle.is_some()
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
            dragging_text_box: self.text_box_drag.is_some(),
            tool: self.annotations.tool,
            hovered_handle,
            dragging_handle,
            dragging_move,
            dragging_new,
            annotating_active: self.annotating_active,
            hovering_annotation,
            hovering_selected_annotation,
            hovering_inside_selection,
            hovering_arrow_endpoint,
            hovered_annotation_rect_handle,
        }
    }

    #[cfg(test)]
    pub(crate) fn has_gpu_image(&self) -> bool {
        self.gpu_image.is_some()
    }

    #[cfg(test)]
    pub(crate) fn has_annotated_preview(&self) -> bool {
        self.annotated_preview.is_some()
            || split_raster_and_vector_layers(
                &self.annotations.items,
                self.annotations.draft.as_ref(),
                self.annotations.active_moving_item_id(),
                self.editing_text_id,
            )
            .has_vector_marks
    }

    #[cfg(test)]
    pub(crate) fn has_raster_annotated_preview(&self) -> bool {
        self.annotated_preview.is_some()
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
    pub(crate) fn selected_annotation_id(&self) -> Option<u64> {
        self.annotations.selected_id
    }

    #[cfg(test)]
    pub(crate) fn stroke_width(&self) -> f32 {
        self.annotations.stroke_width
    }

    #[cfg(test)]
    pub(crate) fn font_size_pt(&self) -> f32 {
        self.annotations.font_size / self.safe_scale()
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

    pub(super) fn local_to_physical(&self, local_x: f32, local_y: f32) -> (i32, i32) {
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

    pub(super) fn selection_to_local(&self, rect: SelectionRect) -> (f32, f32, f32, f32) {
        let scale = self.safe_scale();
        let x = (rect.x.saturating_sub(self.frame.bounds.0)) as f32 / scale;
        let y = (rect.y.saturating_sub(self.frame.bounds.1)) as f32 / scale;
        let w = (rect.width as f32 / scale).max(1.0);
        let h = (rect.height as f32 / scale).max(1.0);
        (x, y, w, h)
    }

    pub(super) fn emit_outcome(&mut self, outcome: ScreenshotOutcome) {
        if self.emitted {
            return;
        }
        self.flush_tool_prefs();
        self.emitted = true;
        (self.on_outcome)(outcome);
    }

    pub(super) fn clear_selection_overlays(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.annotating_active = false;
        self.editing_text_id = None;
        self.reset_text_box_chrome();
        self.annotations.reset_for_new_selection();
        self.annotation_compositor.invalidate();
        self.cached_crop = None;
        if let Some(old) = self.annotated_preview.take() {
            release_gpu_image(old, Some(window), cx);
        }
        if self.ocr_panel.is_open() {
            self.close_ocr_panel(window, cx);
        }
    }

    pub(super) fn apply_fsm_input(
        &mut self,
        input: ScreenshotInput,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let prev_state = self.fsm.state();
        let effect = self.fsm.transition(input);
        let next_state = self.fsm.state();
        // Snapshot committed annotations BEFORE `clear_selection_overlays` resets the annotation
        // store on the `Selected -> Idle` commit transition; otherwise exported PNGs lose all marks.
        let committed_annotations = matches!(effect, ScreenshotEffect::Commit { .. })
            .then(|| self.annotations.items.clone());
        if matches!(prev_state, ScreenshotState::Selected { .. })
            && !matches!(next_state, ScreenshotState::Selected { .. })
        {
            self.clear_selection_overlays(window, cx);
        } else if let (
            ScreenshotState::Selected {
                selection: prev, ..
            },
            ScreenshotState::Selected {
                selection: next,
                drag,
            },
        ) = (prev_state, next_state)
            && prev != next
        {
            if !self.annotations.items.is_empty() && (prev.x != next.x || prev.y != next.y) {
                self.annotations
                    .translate_all_items((prev.x - next.x) as f32, (prev.y - next.y) as f32);
            }
            let split = split_raster_and_vector_layers(
                &self.annotations.items,
                self.annotations.draft.as_ref(),
                self.annotations.active_moving_item_id(),
                self.editing_text_id,
            );
            if self.annotated_preview.is_some()
                || split.raster_prefix_len > 0
                || split.raster_includes_draft
            {
                if drag.is_some() {
                    self.refresh_annotated_preview_throttled(window, cx);
                } else {
                    self.refresh_annotated_preview(window, cx);
                }
            }
        }
        match effect {
            ScreenshotEffect::None => {}
            ScreenshotEffect::Commit { action, selection } => {
                let commit_frame = self.snapshot_frame_for_selection(selection);
                self.emit_outcome(ScreenshotOutcome::Commit {
                    action,
                    selection,
                    frame: commit_frame,
                    annotations: committed_annotations.unwrap_or_default(),
                });
            }
            ScreenshotEffect::Dismissed => {
                self.emit_outcome(ScreenshotOutcome::Cancelled);
            }
        }
        cx.notify();
    }
}

impl Render for ScreenshotOverlayView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let appearance = window.appearance();
        if self.cached_palette.0 != appearance {
            let cfg = self.runtime.snapshot_config();
            self.cached_palette = (
                appearance,
                ThemePalette::resolve_for_config(&cfg, appearance),
            );
        }
        let palette = self.cached_palette.1.clone();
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
        let cursor_ctx = self.screenshot_cursor_context();
        let hovering_inside_selection = cursor_ctx.hovering_inside_selection;
        let show_loupe = if is_selected {
            self.annotations.tool == AnnotationTool::Select
                && hovering_inside_selection
                && !self.annotating_active
                && self.editing_text_id.is_none()
                && !self.ocr_panel.is_open()
        } else {
            !matches!(state, ScreenshotState::Selected { .. })
        };
        let canvas_cursor = resolve_screenshot_cursor(cursor_ctx);
        self.last_loupe_visible = show_loupe;
        self.last_cursor_style = canvas_cursor;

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

        if matches!(state, ScreenshotState::Selected { .. })
            && let Some(sel) = active_rect
        {
            let sel_local = self.selection_to_local(sel);
            if let Some(preview) = &self.annotated_preview {
                let (sx, sy, sw, sh) = sel_local;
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
            if let Some(vector_layer) = render_vector_annotation_layer(
                sel_local,
                scale,
                &self.annotations.items,
                self.annotations.draft.as_ref(),
                self.annotations.active_moving_item_id(),
                self.annotations.selected_id,
                self.editing_text_id,
            ) {
                root = root.child(vector_layer);
            }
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

        if is_selected && let Some(sel) = active_rect {
            if let Some(text_box) = self.render_virtual_text_input_box(sel, &palette, cx) {
                root = root.child(text_box);
            }
            if let Some(ocr_overlay) = self.render_ocr_image_overlay(sel, &palette, cx) {
                root = root.child(ocr_overlay);
            }
            root = root.child(self.render_toolbar(sel, disp_w, disp_h, &palette, cx));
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

#[cfg(test)]
mod commit_tests {
    use super::*;
    use std::cell::RefCell;

    use cbx_model::AnnotationKind;
    use gpui_kit::{Modifiers, TestAppContext, VisualTestContext, point, size};

    use crate::headless_ui_tests::{
        IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
    };

    #[gpui_kit::test]
    fn headless_screenshot_pin_commit_preserves_text_annotation(cx: &mut TestAppContext) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("screenshot_pin_preserves_text");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };

        cx.update(gpui_kit::init);
        let frame = Arc::new(CapturedDisplayFrame {
            display_id: 1,
            bounds: (0, 0, 640, 400),
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 640.0,
            logical_height: 400.0,
            scale_factor: 1.0,
            width_px: 640,
            height_px: 400,
            bgra_bytes: vec![0xFF; 640 * 400 * 4],
        });
        let outcomes: Rc<RefCell<Vec<ScreenshotOutcome>>> = Rc::new(RefCell::new(Vec::new()));
        let sink = Rc::clone(&outcomes);
        let win = cx.open_window(size(px(640.0), px(400.0)), move |window, cx| {
            ScreenshotOverlayView::new(
                runtime,
                frame,
                Vec::new(),
                Rc::new(move |out| sink.borrow_mut().push(out)),
                window,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let Ok(view) = win.root(&mut vcx) else {
            return;
        };
        vcx.run_until_parked();

        vcx.simulate_mouse_down(
            point(px(60.0), px(60.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            point(px(360.0), px(260.0)),
            Some(MouseButton::Left),
            Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            point(px(360.0), px(260.0)),
            MouseButton::Left,
            Modifiers::none(),
        );
        vcx.run_until_parked();

        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |ov, cx| {
                ov.toggle_tool(AnnotationTool::Text, window, cx);
                ov.annotations
                    .pointer_down(AnnotationPoint { x: 40.0, y: 40.0 });
                if let Some(id) = ov.annotations.selected_id {
                    ov.begin_text_editing(id, "PinText", window, cx);
                }
                ov.trigger_commit(ScreenshotAction::Pin, window, cx);
                ov.release_gpu_resources(window, cx);
            });
            window.remove_window();
        });

        let captured = outcomes.borrow();
        assert!(matches!(
            captured.as_slice(),
            [ScreenshotOutcome::Commit {
                action: ScreenshotAction::Pin,
                annotations,
                ..
            }] if annotations.iter().any(|it| matches!(
                &it.kind,
                AnnotationKind::Text { text, .. } if text == "PinText"
            ))
        ));
    }
}
