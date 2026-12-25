//! In-sticker annotation editing state helpers, draggable virtual text box, GPU vector layer
//! bridge, and compact editing toolbar for [`PinStickerView`].

use std::rc::Rc;

use cbx_model::{AnnotationColor, AnnotationPoint, AnnotationTool, ClipKind};
use cbx_platform_shared::prewarm_cjk_fallback_font;
use cbx_shell_fsm::AnnotationFsm;
use cbx_ui_primitives::{ThemePalette, mono_font_family, textarea_shield, ui_font_family};
use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, CursorStyle, DispatchPhase, Entity, Focusable, FontWeight, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta, ScrollEvent, SharedString, Window,
    div, hsla, px, rgb,
};

use crate::focus_driver::{focus_raw_handle, focus_textarea};
use crate::image_registry::CachedGpuImage;
use crate::shell::pin_sticker::{PinStickerView, pin_sticker_shadows, pin_window_style_spec};
use crate::shell::screenshot::actions::{
    ScreenshotCursorContext, accumulate_wheel_steps, compute_virtual_text_box_metrics,
    resolve_screenshot_cursor,
};
use crate::shell::screenshot::vector_canvas::render_vector_annotation_layer_xy;

const STICKER_TEXT_BOX_MIN_W: f32 = 112.0;
const STICKER_TEXT_BOX_PAD_X: f32 = 6.0;
const STICKER_TEXT_BOX_PAD_Y: f32 = 4.0;
const STICKER_TEXT_DRAG_HANDLE_H: f32 = 16.0;

#[derive(Debug, Clone, Copy)]
pub(super) struct StickerTextBoxDragState {
    pub(super) text_id: u64,
    pub(super) pointer_start_local: (f32, f32),
    pub(super) initial_pos_phys: AnnotationPoint,
}

fn should_place_sticker_text_handle_below(pos_y_local: f32) -> bool {
    pos_y_local < STICKER_TEXT_DRAG_HANDLE_H + STICKER_TEXT_BOX_PAD_Y
}

impl PinStickerView {
    /// Applies persisted screenshot annotation preferences onto this sticker's `AnnotationFsm`,
    /// scaling text font size to match physical image pixels relative to the sticker viewport.
    pub(super) fn apply_screenshot_prefs_to_sticker_annotations(&mut self) {
        self.sync_annotation_display_scale();
        let scale = self.annotations.display_scale;
        let prefs = self
            .runtime
            .snapshot_config()
            .window
            .screenshot_tool_prefs();
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Rect, prefs.shape_stroke_width);
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Arrow, prefs.arrow_stroke_width);
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Pen, prefs.pen_stroke_width);
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Highlighter, prefs.highlighter_stroke_width);
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Mosaic, prefs.mosaic_stroke_width);
        self.annotations
            .set_stroke_width_for_tool(AnnotationTool::Eraser, prefs.eraser_stroke_width);
        self.annotations.stroke_width = self
            .annotations
            .stroke_width_for_tool(self.annotations.tool);
        self.annotations.font_size = (prefs.font_size_pt * scale).clamp(
            cbx_shell_fsm::ANNOTATION_FONT_MIN,
            cbx_shell_fsm::ANNOTATION_FONT_MAX,
        );
        self.annotations.color = AnnotationColor::from_hex_u32(prefs.color_hex);
        self.annotations.glow_enabled = prefs.glow_enabled;
        self.annotations.glow_color_override =
            prefs.glow_color_hex.map(AnnotationColor::from_hex_u32);
        self.annotations.arrow_tapered = matches!(
            prefs.arrow_mode.as_deref(),
            Some("tapered") | Some("tapered_numbered") | None
        );
    }

    pub(super) fn sync_annotation_display_scale(&mut self) {
        if let Some((img_w, img_h)) = self.effective_source_dims() {
            let (_, _, draw_w, _) = self.image_viewport_in_sticker();
            self.annotations.canvas_size = Some((img_w as f32, img_h as f32));
            self.annotations.display_scale = (img_w as f32 / draw_w.max(1.0)).clamp(1.0, 4.0);
        }
    }

    pub(super) fn effective_source_dims(&self) -> Option<(u32, u32)> {
        self.payload
            .source_dims
            .map(|(w, h)| {
                if self.rotation_quarter_turns % 2 == 1 {
                    (h, w)
                } else {
                    (w, h)
                }
            })
            .or_else(|| self.editing_base_bgra.as_ref().map(|(w, h, _)| (*w, *h)))
    }

    pub(super) fn ensure_sticker_text_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Entity<TextareaState> {
        if let Some(ref existing) = self.annotation_text_input {
            return existing.clone();
        }
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx).submit_on_enter(true);
            state
                .set_scrollbar_renderer(Some(Rc::new(|_, _, _| div().size_0().into_any_element())));
            state
        });
        let sub = cx.subscribe_in(
            &input,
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
                    this.finish_sticker_text_editing(window, cx);
                }
                _ => {}
            },
        );
        self.annotation_text_input = Some(input.clone());
        self._annotation_text_sub = Some(sub);
        input
    }

    pub(super) fn begin_sticker_text_editing(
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
        self.text_box_drag = None;
        self.discard_confirm_at = None;
        let input = self.ensure_sticker_text_input(window, cx);
        self.editing_text_id = Some(id);
        let val = initial_text.to_owned();
        self.sync_sticker_text_layout(id, &val);
        input.update(cx, |s, cx| s.set_value(val, window, cx));
        window.activate_window();
        focus_textarea(&input, None, window, cx);
        let input_clone = input.clone();
        window.defer(cx, move |w, cx| focus_textarea(&input_clone, None, w, cx));
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    pub(super) fn finish_sticker_text_editing(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.text_box_drag = None;
        let Some(id) = self.editing_text_id.take() else {
            return;
        };
        if let Some(input) = self.annotation_text_input.clone() {
            let live = input.read(cx).value().trim_end_matches('\n').to_owned();
            self.sync_sticker_text_layout(id, &live);
            self.annotations.update_text_by_id(id, live);
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        let _ = self.annotations.finalize_empty_text(id);
        focus_raw_handle(&self.focus_handle, window, cx);
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    pub(super) fn begin_sticker_text_box_drag(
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
        self.text_box_drag = Some(StickerTextBoxDragState {
            text_id: id,
            pointer_start_local: (f32::from(ev.position.x), f32::from(ev.position.y)),
            initial_pos_phys: pos,
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn update_sticker_text_box_drag(
        &mut self,
        lx: f32,
        ly: f32,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(drag) = self.text_box_drag else {
            return false;
        };
        let Some((img_w, img_h)) = self.effective_source_dims() else {
            self.text_box_drag = None;
            return false;
        };
        let (_, _, draw_w, draw_h) = self.image_viewport_in_sticker();
        let scale_x = img_w.max(1) as f32 / draw_w.max(1.0);
        let scale_y = img_h.max(1) as f32 / draw_h.max(1.0);
        let dx_phys = (lx - drag.pointer_start_local.0) * scale_x;
        let dy_phys = (ly - drag.pointer_start_local.1) * scale_y;
        let max_x = (img_w as f32 - 24.0 * scale_x).max(0.0);
        let max_y = (img_h as f32 - 20.0 * scale_y).max(0.0);
        let next_pos = AnnotationPoint::new(
            (drag.initial_pos_phys.x + dx_phys).clamp(0.0, max_x),
            (drag.initial_pos_phys.y + dy_phys).clamp(0.0, max_y),
        );
        self.annotations.set_text_pos_by_id(drag.text_id, next_pos);
        cx.notify();
        true
    }

    pub(super) fn finish_sticker_text_box_drag(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.text_box_drag.take().is_none() {
            return false;
        }
        if self.editing_text_id.is_some()
            && let Some(ref input) = self.annotation_text_input
        {
            focus_textarea(input, None, window, cx);
        }
        cx.notify();
        true
    }

    pub(super) fn consume_sticker_text_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(id) = self.editing_text_id else {
            return false;
        };
        let (lines_y, pixels_y) = match ev.delta {
            ScrollDelta::Lines(d) => (Some(d.y), None),
            ScrollDelta::Pixels(d) => (None, Some(f32::from(d.y))),
        };
        let steps = accumulate_wheel_steps(&mut self.wheel_pixel_accum, lines_y, pixels_y);
        if steps.abs() < 1.0 {
            return true;
        }
        let scale = self.annotations.display_scale.clamp(1.0, 4.0);
        let next_fs = (self.annotations.font_size + steps * 2.0 * scale).clamp(
            cbx_shell_fsm::ANNOTATION_FONT_MIN,
            cbx_shell_fsm::ANNOTATION_FONT_MAX,
        );
        self.annotations.font_size = next_fs;
        self.annotations
            .update_text_style_by_id(id, self.annotations.color, next_fs);
        if let Some(ref input) = self.annotation_text_input
            && !input.read(cx).focus_handle(cx).is_focused(window)
        {
            focus_textarea(input, None, window, cx);
        }
        cx.notify();
        true
    }

    /// Captures a clean un-annotated source buffer for instant unpersisted screenshot stickers
    /// (`item_id == 0`) before any annotation preview ever mutates `self.payload.image`.
    pub(super) fn snapshot_clean_raw_source_if_needed(&mut self) {
        if self.payload.edited_png.is_some()
            || self.payload.item.summary.id.0 != 0
            || self.editing_raw_source_bgra.is_some()
            || !self.rotation_quarter_turns.is_multiple_of(4)
            || self.flip_h
            || self.flip_v
        {
            return;
        }
        if let Some((w, h)) = self.payload.source_dims
            && let Some(bgra) = self
                .payload
                .image
                .as_ref()
                .and_then(CachedGpuImage::as_bgra_bytes)
            && bgra.len() == (w as usize).saturating_mul(h as usize).saturating_mul(4)
        {
            self.editing_raw_source_bgra = Some((w, h, bgra.to_vec()));
        }
    }

    pub(super) fn enter_or_toggle_annotation_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        self.close_context_menu(cx);
        if self.editing_text_id.is_some() {
            self.finish_sticker_text_editing(window, cx);
        }
        if self.editing_annotations {
            if !self.annotations.items.is_empty() {
                self.commit_annotations(false, window, cx);
            } else {
                self.exit_annotation_editor_discarding(window, cx);
            }
            return;
        }
        self.snapshot_clean_raw_source_if_needed();
        self.editing_annotations = true;
        self.annotation_dragging = false;
        self.discard_confirm_at = None;
        self.text_box_drag = None;
        self.apply_screenshot_prefs_to_sticker_annotations();
        if self.annotations.tool == AnnotationTool::Select {
            self.annotations.set_tool(AnnotationTool::Rect);
        }
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    pub(super) fn exit_annotation_editor_discarding(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.editing_annotations = false;
        self.annotation_dragging = false;
        self.annotation_committing = false;
        self.discard_confirm_at = None;
        self.text_box_drag = None;
        self.editing_text_id = None;
        self.annotations = AnnotationFsm::new();
        self.editing_base_bgra = None;
        self.editing_preview_scale = 1.0;
        self.annotation_compositor.invalidate();
        self.annotation_commit_gen = self.annotation_commit_gen.wrapping_add(1);
        self.rebuild_transformed_gpu_image_async(window, cx);
        cx.notify();
    }

    /// Ignores in-sticker drawing while an annotation commit is in flight.
    pub(super) fn annotation_commit_blocks_pointer(&self, cx: &mut Context<'_, Self>) -> bool {
        if self.editing_annotations && self.annotation_committing {
            cx.stop_propagation();
            true
        } else {
            false
        }
    }

    pub(super) fn event_pos_to_annotation_point(
        &self,
        px_x: f32,
        px_y: f32,
    ) -> Option<AnnotationPoint> {
        let (src_w, src_h) = self.effective_source_dims()?;
        let (ox, oy, draw_w, draw_h) = self.image_viewport_in_sticker();
        let lx = (px_x - ox).clamp(0.0, draw_w);
        let ly = (px_y - oy).clamp(0.0, draw_h);
        Some(AnnotationPoint::new(
            (lx / draw_w.max(1.0)) * src_w as f32,
            (ly / draw_h.max(1.0)) * src_h as f32,
        ))
    }

    pub(super) fn resolve_sticker_edit_cursor(&self) -> CursorStyle {
        if !self.editing_annotations {
            return CursorStyle::Arrow;
        }
        let hovering_inside = self.editing_annotations;
        resolve_screenshot_cursor(ScreenshotCursorContext {
            editing_text: self.editing_text_id.is_some(),
            dragging_text_box: self.text_box_drag.is_some(),
            tool: self.annotations.tool,
            hovered_handle: None,
            dragging_handle: None,
            dragging_move: false,
            dragging_new: false,
            annotating_active: self.annotation_dragging,
            hovering_annotation: false,
            hovering_selected_annotation: false,
            hovering_inside_selection: hovering_inside,
            hovering_arrow_endpoint: false,
            hovered_annotation_rect_handle: None,
        })
    }

    /// Renders GPU-accelerated vector annotations over the sticker image viewport at display rate.
    pub(super) fn render_sticker_vector_layer(&self) -> Option<AnyElement> {
        if !self.editing_annotations {
            return None;
        }
        let (img_w, img_h) = self.effective_source_dims()?;
        let (ox, oy, draw_w, draw_h) = self.image_viewport_in_sticker();
        let margin = pin_window_style_spec().outer_margin;
        let scale_x = (img_w as f32 / draw_w.max(1.0)).max(0.05);
        let scale_y = (img_h as f32 / draw_h.max(1.0)).max(0.05);
        render_vector_annotation_layer_xy(
            (ox - margin, oy - margin, draw_w, draw_h),
            (scale_x, scale_y),
            &self.annotations.items,
            self.annotations.draft.as_ref(),
            self.annotations.active_moving_item_id(),
            self.annotations.selected_id,
            self.editing_text_id,
        )
    }

    /// Renders the live draggable IME-capable virtual text box while editing text on a sticker.
    pub(super) fn render_sticker_text_input_box(
        &self,
        palette: &ThemePalette,
        cx: &Context<'_, Self>,
    ) -> Option<AnyElement> {
        let id = self.editing_text_id?;
        let input = self.annotation_text_input.as_ref()?;
        let (pos, _, color, font_size) = self.annotations.text_item_by_id(id)?;
        let (img_w, img_h) = self.effective_source_dims()?;
        let (ox, oy, draw_w, draw_h) = self.image_viewport_in_sticker();
        let margin = pin_window_style_spec().outer_margin;
        let rel_ox = ox - margin;
        let rel_oy = oy - margin;
        let scale_x = draw_w / img_w.max(1) as f32;
        let scale_y = draw_h / img_h.max(1) as f32;
        let font_px = (font_size * scale_y).clamp(10.0, cbx_shell_fsm::ANNOTATION_FONT_MAX);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let max_box_w =
            (draw_w * 0.78).clamp(STICKER_TEXT_BOX_MIN_W, draw_w.max(STICKER_TEXT_BOX_MIN_W));
        let val = input.read(cx).value();
        let (computed_w, text_h, inner_box_h) = compute_virtual_text_box_metrics(
            &val,
            font_px,
            line_px,
            max_box_w.min(STICKER_TEXT_BOX_MIN_W),
            max_box_w,
            STICKER_TEXT_BOX_PAD_Y,
        );
        let total_h = inner_box_h + STICKER_TEXT_DRAG_HANDLE_H;
        let eff_box_w = computed_w
            .max(max_box_w.min(STICKER_TEXT_BOX_MIN_W))
            .min(draw_w.max(STICKER_TEXT_BOX_MIN_W));
        let box_x = (rel_ox + pos.x * scale_x - STICKER_TEXT_BOX_PAD_X)
            .clamp(rel_ox, (rel_ox + draw_w - eff_box_w).max(rel_ox));
        let handle_below = should_place_sticker_text_handle_below(pos.y * scale_y);
        let box_y = if handle_below {
            (rel_oy + pos.y * scale_y - STICKER_TEXT_BOX_PAD_Y)
                .clamp(rel_oy, (rel_oy + draw_h - total_h).max(rel_oy))
        } else {
            (rel_oy + pos.y * scale_y - STICKER_TEXT_DRAG_HANDLE_H - STICKER_TEXT_BOX_PAD_Y)
                .clamp(rel_oy, (rel_oy + draw_h - total_h).max(rel_oy))
        };
        let is_dragging = self.text_box_drag.is_some();
        let drag_cursor = if is_dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        };
        let box_bg = if color == AnnotationColor::WHITE {
            hsla(0.0, 0.0, 0.06, 0.42)
        } else {
            hsla(0.0, 0.0, 1.0, 0.24)
        };
        let handle_bg = if is_dragging {
            hsla(0.59, 0.85, 0.52, 0.34)
        } else {
            hsla(0.59, 0.85, 0.52, 0.20)
        };
        let text_ink = rgb(color.to_hex_u32());
        let grip_dot = || {
            div()
                .size(px(2.5))
                .rounded(px(999.0))
                .bg(palette.accent_blue)
        };
        let display_pt = (font_size / self.annotations.display_scale.max(0.25)).round() as u32;
        let view_weak = cx.entity().downgrade();

        let handle_el = div()
            .id("pin-sticker-text-drag-handle")
            .w_full()
            .h(px(STICKER_TEXT_DRAG_HANDLE_H))
            .px(px(6.0))
            .bg(handle_bg)
            .when(!handle_below, |d| d.border_b_1())
            .when(handle_below, |d| d.border_t_1())
            .border_color(hsla(0.59, 0.85, 0.52, 0.30))
            .cursor(drag_cursor)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(2.5))
                    .child(grip_dot())
                    .child(grip_dot())
                    .child(grip_dot()),
            )
            .child(
                div()
                    .font_family(mono_font_family())
                    .text_size(px(9.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_blue)
                    .child(format!("{display_pt}pt")),
            );
        let editor_el = div()
            .w_full()
            .min_w_0()
            .px(px(STICKER_TEXT_BOX_PAD_X))
            .py(px(STICKER_TEXT_BOX_PAD_Y))
            .cursor_text()
            .child(textarea_shield(
                "pin-sticker-text-input-shield",
                Textarea::new(input)
                    .appearance(false)
                    .bordered(false)
                    .h(px(text_h))
                    .p_0()
                    .font_family(ui_font_family())
                    .text_size(px(font_px))
                    .line_height(px(line_px))
                    .text_color(text_ink)
                    .into_any_element(),
            ));

        let mut box_el = div()
            .id("pin-sticker-text-input-box")
            .occlude()
            .absolute()
            .left(px(box_x))
            .top(px(box_y))
            .w(px(eff_box_w))
            .min_h(px(total_h))
            .rounded(px(5.0))
            .overflow_hidden()
            .bg(box_bg)
            .border_1()
            .border_color(palette.accent_blue)
            .cursor(drag_cursor)
            .flex()
            .flex_col()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::begin_sticker_text_box_drag),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, win, cx| {
                    this.finish_sticker_text_box_drag(win, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(
                gpui_kit::canvas(
                    |_, _, _| {},
                    move |_, _, window, _| {
                        let view_scroll = view_weak.clone();
                        window.on_mouse_event(move |ev: &ScrollEvent, phase, win, cx| {
                            if phase == DispatchPhase::Capture
                                && view_scroll.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| {
                                        this.consume_sticker_text_scroll_wheel(ev, win, cx)
                                    })
                                })
                            {
                                cx.stop_propagation();
                            }
                        });
                        let view_move = view_weak.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase == DispatchPhase::Capture
                                && view_move.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| {
                                        this.update_sticker_text_box_drag(
                                            f32::from(ev.position.x),
                                            f32::from(ev.position.y),
                                            cx,
                                        )
                                    })
                                })
                            {
                                cx.stop_propagation();
                            }
                        });
                        let view_up = view_weak.clone();
                        window.on_mouse_event(move |ev: &MouseUpEvent, phase, win, cx| {
                            if phase == DispatchPhase::Capture
                                && ev.button == MouseButton::Left
                                && view_up.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| {
                                        this.finish_sticker_text_box_drag(win, cx)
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
            );
        if handle_below {
            box_el = box_el.child(editor_el).child(handle_el);
        } else {
            box_el = box_el.child(handle_el).child(editor_el);
        }
        Some(box_el.into_any_element())
    }

    /// Renders the compact inline annotation toolbar when `Space` enters sticker edit mode.
    pub(super) fn render_annotation_toolbar(
        &self,
        card_w: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let cur_tool = self.annotations.tool;
        let tool_btn = |id: &'static str,
                        label: &'static str,
                        tool: AnnotationTool,
                        cx: &mut Context<'_, Self>| {
            let active = cur_tool == tool;
            div()
                .id(id)
                .occlude()
                .cursor_pointer()
                .px(px(4.5))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(if active {
                    palette.accent_blue_soft
                } else {
                    palette.bg_surface
                })
                .text_size(px(9.5))
                .text_color(if active {
                    palette.accent_blue
                } else {
                    palette.text_secondary
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, win, cx| {
                    if this.editing_text_id.is_some() {
                        this.finish_sticker_text_editing(win, cx);
                    }
                    let next = if this.annotations.tool == tool {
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
                    this.annotations.set_tool(next);
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(label)
        };

        let disp_scale = self.annotations.display_scale.max(0.25);
        let size_badge = if self.annotations.tool == AnnotationTool::Text {
            let fs = self
                .annotations
                .selected_item_font_size()
                .unwrap_or(self.annotations.font_size);
            format!("{}pt", (fs / disp_scale).round() as u32)
        } else {
            let sw = self
                .annotations
                .selected_item_stroke_width()
                .unwrap_or(self.annotations.stroke_width);
            format!("{}px", sw.round() as u32)
        };

        let mut bar = div()
            .id("pin-annotation-toolbar")
            .occlude()
            .absolute()
            .left(px(6.0))
            .bottom(px(6.0))
            .max_w(px((card_w - 12.0).max(48.0)))
            .p(px(4.0))
            .rounded(px(7.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(pin_sticker_shadows(palette.is_dark))
            .overflow_x_scroll()
            .flex()
            .flex_nowrap()
            .items_center()
            .gap(px(2.5))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for (id, label, tool) in [
            ("pin-ann-rect", "□", AnnotationTool::Rect),
            ("pin-ann-oval", "○", AnnotationTool::Ellipse),
            ("pin-ann-arrow", "↗", AnnotationTool::Arrow),
            ("pin-ann-num-arrow", "①↗", AnnotationTool::NumberedArrow),
            ("pin-ann-pen", "✎", AnnotationTool::Pen),
            ("pin-ann-hi", "HL", AnnotationTool::Highlighter),
            ("pin-ann-mosaic", "▦", AnnotationTool::Mosaic),
            ("pin-ann-blur", "◌", AnnotationTool::Blur),
            ("pin-ann-text", "T", AnnotationTool::Text),
            ("pin-ann-num", "①", AnnotationTool::CounterBubble),
            ("pin-ann-spot", "◎", AnnotationTool::Spotlight),
        ] {
            bar = bar.child(tool_btn(id, label, tool, cx));
        }

        let glow_on = self.annotations.glow_enabled;
        bar = bar.child(
            div()
                .id("pin-ann-glow")
                .occlude()
                .cursor_pointer()
                .px(px(4.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(if glow_on {
                    palette.accent_blue_soft
                } else {
                    palette.bg_surface
                })
                .text_size(px(9.0))
                .text_color(if glow_on {
                    palette.accent_blue
                } else {
                    palette.text_secondary
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, win, cx| {
                    let next = !this.annotations.glow_enabled;
                    this.annotations.set_glow_enabled(next);
                    if this.annotations.update_selected_glow() {
                        this.rebuild_transformed_gpu_image(win, cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child("✦"),
        );

        for (idx, color) in AnnotationColor::PALETTE.iter().copied().enumerate() {
            let is_cur = self.annotations.color == color;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("pin-ann-color-{idx}")))
                    .occlude()
                    .cursor_pointer()
                    .size(px(11.0))
                    .rounded(px(999.0))
                    .bg(rgb(color.to_hex_u32()))
                    .border_1()
                    .border_color(if is_cur {
                        palette.accent_blue
                    } else {
                        palette.divider_subtle
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, win, cx| {
                        this.annotations.set_color(color);
                        if let Some(id) = this.editing_text_id {
                            let fs = this.annotations.font_size;
                            this.annotations.update_text_style_by_id(id, color, fs);
                            if let Some(ref input) = this.annotation_text_input {
                                focus_textarea(input, None, win, cx);
                            }
                        } else if this.annotations.update_selected_color(color) {
                            this.rebuild_transformed_gpu_image(win, cx);
                        }
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
        }

        bar.child(
            div()
                .px(px(4.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(palette.bg_surface)
                .font_family(mono_font_family())
                .text_size(px(9.0))
                .text_color(palette.text_secondary)
                .child(size_badge),
        )
        .child(
            div()
                .id("pin-ann-undo")
                .occlude()
                .cursor_pointer()
                .px(px(4.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(palette.bg_surface)
                .text_size(px(9.5))
                .text_color(if self.annotations.can_undo() {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, win, cx| {
                    if this.editing_text_id.is_some() {
                        this.finish_sticker_text_editing(win, cx);
                    }
                    if this.annotations.undo() {
                        this.rebuild_transformed_gpu_image(win, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                }))
                .child("↩"),
        )
        .child(
            div()
                .id("pin-ann-redo")
                .occlude()
                .cursor_pointer()
                .px(px(4.0))
                .py(px(1.5))
                .rounded(px(4.0))
                .bg(palette.bg_surface)
                .text_size(px(9.5))
                .text_color(if self.annotations.can_redo() {
                    palette.text_primary
                } else {
                    palette.text_muted
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, win, cx| {
                    if this.editing_text_id.is_some() {
                        this.finish_sticker_text_editing(win, cx);
                    }
                    if this.annotations.redo() {
                        this.rebuild_transformed_gpu_image(win, cx);
                        cx.notify();
                    }
                    cx.stop_propagation();
                }))
                .child("↪"),
        )
        .child(
            div()
                .id("pin-ann-commit")
                .occlude()
                .cursor_pointer()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .bg(palette.accent_blue)
                .text_size(px(9.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(0xFFFFFF))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, win, cx| {
                    this.commit_annotations(true, win, cx);
                    cx.stop_propagation();
                }))
                .child("↵"),
        )
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::Arc;

    use cbx_model::{ClipItem, ClipItemId, ClipKind, ClipSummary, SmartSubtype};
    use gpui_kit::{AppContext, TestAppContext, VisualTestContext, size};

    use super::*;
    use crate::headless_ui_tests::{
        IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime,
    };
    use crate::history::preview::PreparedPreview;
    use crate::shell::pin_sticker::{PinStickerMode, PinStickerPayload};

    #[test]
    fn sticker_text_handle_flips_below_near_top_edge() {
        assert!(should_place_sticker_text_handle_below(0.0));
        assert!(should_place_sticker_text_handle_below(12.0));
        assert!(!should_place_sticker_text_handle_below(28.0));
    }

    #[gpui_kit::test]
    fn headless_sticker_edit_inherits_prefs_guards_esc_and_snapshots_clean_source(
        cx: &mut TestAppContext,
    ) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("sticker_edit_prefs_and_esc");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };
        runtime.persist_screenshot_tool_prefs(cbx_model::ScreenshotToolPrefs {
            shape_stroke_width: 5.0,
            arrow_stroke_width: 7.0,
            pen_stroke_width: 3.0,
            highlighter_stroke_width: 4.0,
            mosaic_stroke_width: 3.0,
            eraser_stroke_width: 3.0,
            font_size_pt: 24.0,
            color_hex: AnnotationColor::BLUE.to_hex_u32(),
            glow_enabled: false,
            glow_color_hex: None,
            shape_mode: Some("rect".to_owned()),
            arrow_mode: Some("regular".to_owned()),
            mosaic_mode: Some("brush".to_owned()),
        });

        cx.update(gpui_kit::init);
        let item = ClipItem {
            summary: ClipSummary {
                id: ClipItemId(0),
                content_hash: String::new(),
                kind: ClipKind::Image,
                subtype: SmartSubtype::Plain,
                detected_lang: None,
                preview_text: "400x200".to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("ClipboardX".to_owned()),
                is_favorite: false,
                pin_order: None,
                group_id: None,
                use_count: 0,
                byte_size: (400 * 200 * 4) as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: 0,
                updated_at_ms: 0,
                sync_uuid: String::new(),
                derived_text: None,
                has_native_formats: false,
                tags: Vec::new(),
                match_snippet: None,
            },
            full_text: String::new(),
            formats: Vec::new(),
        };
        let prepared = PreparedPreview::from_item(&item);
        let img = CachedGpuImage::from_bgra_image(400, 200, vec![220u8; 400 * 200 * 4]);
        let payload = PinStickerPayload {
            sticker_id: 77,
            item: Rc::new(item),
            prepared: Rc::new(prepared),
            image: img,
            source_dims: Some((400, 200)),
            edited_png: None,
            mode: PinStickerMode::FramelessCapture,
            native_handle: None,
            base_w: 200.0,
            base_h: 100.0,
        };
        let closed_id = Rc::new(Cell::new(None::<u64>));
        let closed_sink = Rc::clone(&closed_id);
        let rt = Rc::clone(&runtime);
        let win = cx.open_window(size(px(220.0), px(120.0)), move |window, cx| {
            PinStickerView::new(
                rt,
                payload,
                Rc::new(move |sid, _| closed_sink.set(Some(sid))),
                Rc::new(|_| {}),
                window,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let Ok(view) = win.root(&mut vcx) else {
            panic!("pin sticker root view should exist");
        };
        vcx.run_until_parked();

        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.enter_or_toggle_annotation_editor(window, cx);
                assert!(v.editing_annotations);
                assert!(
                    v.editing_raw_source_bgra.is_some(),
                    "item_id == 0 sticker must snapshot clean raw source before editing"
                );
                assert_eq!(v.annotations.color, AnnotationColor::BLUE);
                assert!(!v.annotations.glow_enabled);
                assert!(
                    (v.annotations.font_size - 48.0).abs() < 0.1,
                    "24pt @ 2x viewport scale must become 48px physical font size"
                );

                // Add an annotation, press Esc once -> arms discard confirmation instead of dropping.
                v.annotations.set_tool(AnnotationTool::Rect);
                v.annotations.pointer_down(AnnotationPoint::new(10.0, 10.0));
                v.annotations.pointer_move(AnnotationPoint::new(80.0, 60.0));
                v.annotations.pointer_up();
                assert_eq!(v.annotations.items.len(), 1);
            });
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        // First Esc clears selected_id; second Esc arms discard confirm; third Esc exits.
        assert!(vcx.read_entity(&view, |v, _| v.editing_annotations));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(vcx.read_entity(&view, |v, _| v.editing_annotations
            && v.discard_confirm_at.is_some()));
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        assert!(!vcx.read_entity(&view, |v, _| v.editing_annotations));

        // Cmd+W / Ctrl+W closes the sticker.
        let close_chord = if crate::platform_bridge::primary_modifier_is_command() {
            "cmd-w"
        } else {
            "ctrl-w"
        };
        vcx.simulate_keystrokes(close_chord);
        vcx.run_until_parked();
        assert_eq!(closed_id.get(), Some(77));
        let _ = Arc::strong_count(&Arc::new(()));
    }

    fn instant_image_item() -> ClipItem {
        ClipItem {
            summary: ClipSummary {
                id: ClipItemId(0),
                content_hash: String::new(),
                kind: ClipKind::Image,
                subtype: SmartSubtype::Plain,
                detected_lang: None,
                preview_text: "400x200".to_owned(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("ClipboardX".to_owned()),
                is_favorite: false,
                pin_order: None,
                group_id: None,
                use_count: 0,
                byte_size: (400 * 200 * 4) as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: 0,
                updated_at_ms: 0,
                sync_uuid: String::new(),
                derived_text: None,
                has_native_formats: false,
                tags: Vec::new(),
                match_snippet: None,
            },
            full_text: String::new(),
            formats: Vec::new(),
        }
    }

    fn open_instant_sticker(
        cx: &mut TestAppContext,
        runtime: Rc<crate::runtime::AppRuntime>,
        sticker_id: u64,
    ) -> (
        gpui_kit::WindowHandle<PinStickerView>,
        gpui_kit::Entity<PinStickerView>,
        VisualTestContext,
    ) {
        cx.update(gpui_kit::init);
        let item = instant_image_item();
        let prepared = PreparedPreview::from_item(&item);
        let img = CachedGpuImage::from_bgra_image(400, 200, vec![220u8; 400 * 200 * 4]);
        let payload = PinStickerPayload {
            sticker_id,
            item: Rc::new(item),
            prepared: Rc::new(prepared),
            image: img,
            source_dims: Some((400, 200)),
            edited_png: None,
            mode: PinStickerMode::FramelessCapture,
            native_handle: None,
            base_w: 200.0,
            base_h: 100.0,
        };
        let win = cx.open_window(size(px(220.0), px(120.0)), move |window, cx| {
            PinStickerView::new(
                runtime,
                payload,
                Rc::new(|_, _| {}),
                Rc::new(|_| {}),
                window,
                cx,
            )
        });
        let mut vcx = VisualTestContext::from_window(win.into(), cx);
        let Ok(view) = win.root(&mut vcx) else {
            panic!("pin sticker root view should exist");
        };
        vcx.run_until_parked();
        (win, view, vcx)
    }

    fn draw_rect(v: &mut PinStickerView) {
        v.annotations.set_tool(AnnotationTool::Rect);
        v.annotations.pointer_down(AnnotationPoint::new(10.0, 10.0));
        v.annotations.pointer_move(AnnotationPoint::new(80.0, 60.0));
        v.annotations.pointer_up();
    }

    #[gpui_kit::test]
    fn headless_instant_sticker_rotate_esc_keeps_clean_source(cx: &mut TestAppContext) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("sticker_rotate_esc_clean_source");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };
        let (win, view, mut vcx) = open_instant_sticker(cx, runtime, 81);
        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.rotate_90_cw(window, cx);
                v.enter_or_toggle_annotation_editor(window, cx);
                draw_rect(v);
            });
        });
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.simulate_keystrokes("escape");
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            assert!(v.editing_raw_source_bgra.is_some());
            assert_eq!(v.rotation_quarter_turns, 1);
            assert!(!v.editing_annotations);
        });
    }

    #[gpui_kit::test]
    fn headless_editing_guards_reset_click_through_and_frameless(cx: &mut TestAppContext) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("sticker_edit_mode_guards");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };
        let (win, view, mut vcx) = open_instant_sticker(cx, runtime, 82);
        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.rotate_90_cw(window, cx);
                v.enter_or_toggle_annotation_editor(window, cx);
                let mode = v.payload.mode;
                v.reset_view(window, cx);
                v.set_click_through(true, cx);
                v.toggle_frameless_mode(window, cx);
                assert_eq!(v.rotation_quarter_turns, 1);
                assert!(!v.click_through);
                assert_eq!(v.payload.mode, mode);
                assert!(v.editing_annotations);
            });
        });
    }

    #[gpui_kit::test]
    fn headless_editing_hides_image_toolbar(cx: &mut TestAppContext) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("sticker_edit_hides_toolbar");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };
        let (win, view, mut vcx) = open_instant_sticker(cx, runtime, 83);
        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.card_hovered = true;
                v.enter_or_toggle_annotation_editor(window, cx);
                assert!(v.editing_annotations);
                assert!(!v.is_image_toolbar_visible());
            });
        });
    }

    #[gpui_kit::test]
    fn headless_rotated_commit_swaps_base_size(cx: &mut TestAppContext) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("sticker_rotated_commit_swaps_base");
        let Some(runtime) = build_test_runtime(&dir) else {
            return;
        };
        let (win, view, mut vcx) = open_instant_sticker(cx, runtime, 84);
        let _ = vcx.update_window(win.into(), |_, window, cx| {
            view.update(cx, |v, cx| {
                v.rotate_90_cw(window, cx);
                v.enter_or_toggle_annotation_editor(window, cx);
                draw_rect(v);
                v.commit_annotations(false, window, cx);
            });
        });
        vcx.run_until_parked();
        vcx.read_entity(&view, |v, _| {
            assert_eq!(v.payload.base_w, 100.0);
            assert_eq!(v.payload.base_h, 200.0);
            assert_eq!(v.rotation_quarter_turns, 0);
        });
    }
}
