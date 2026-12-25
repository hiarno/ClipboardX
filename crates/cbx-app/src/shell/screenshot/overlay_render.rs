//! Overlay chrome, virtual text input box, and pixel magnifier loupe render helpers for
//! [`ScreenshotOverlayView`].

use std::time::Instant;

use cbx_model::{
    AnnotationColor, DEFAULT_COLOR_PICKER_GRID_RADIUS, ResizeHandle, RgbColor, SelectionRect,
};
use cbx_platform_shared::{
    INTERACTIVE_PREVIEW_MAX_EDGE, PreviewRenderRequest, downsample_bgra_for_preview,
    scale_annotation_item,
};
use cbx_ui_primitives::{ThemePalette, mono_font_family, textarea_shield, ui_font_family};
use gpui_kit::component::input::Textarea;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, CursorStyle, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ScrollEvent, Window, div, hsla, px, rgb,
};

use crate::image_registry::{CachedGpuImage, release_gpu_image};
use crate::shell::screenshot::actions::{
    compute_loupe_card_origin, compute_virtual_text_box_metrics, crop_bgra_from_slice,
    format_color_copy_text, render_dim_mask_quads, resize_handle_cursor,
};
use crate::shell::screenshot::overlay_view::ScreenshotOverlayView;
use crate::shell::screenshot::vector_canvas::split_raster_and_vector_layers;

const ANNOTATION_DRAG_PREVIEW_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);

fn selection_crop_source_key(r: SelectionRect) -> u64 {
    let a = ((r.x as u32) as u64) << 32 | (r.y as u32) as u64;
    let b = ((r.width) as u64) << 32 | (r.height) as u64;
    a ^ b.rotate_left(17)
}

const HANDLE_VISUAL_SIZE: f32 = 7.0;
const LOUPE_GRID_CELL_PX: f32 = 10.0;
const LOUPE_CARD_W: f32 = 152.0;
const LOUPE_CARD_H: f32 = 148.0;
pub(super) const VIRTUAL_TEXT_BOX_MIN_W: f32 = 132.0;
pub(super) const VIRTUAL_TEXT_BOX_PAD_X: f32 = 6.0;
pub(super) const VIRTUAL_TEXT_BOX_PAD_Y: f32 = 4.0;
pub(super) const VIRTUAL_TEXT_DRAG_HANDLE_H: f32 = 16.0;

pub(super) fn should_place_text_drag_handle_below(pos_y_local: f32) -> bool {
    pos_y_local < VIRTUAL_TEXT_DRAG_HANDLE_H + VIRTUAL_TEXT_BOX_PAD_Y
}

impl ScreenshotOverlayView {
    /// Replaces snap targets with asynchronously enriched AX UI-element bounds while in `HoverSnap`.
    pub(crate) fn update_window_rects(
        &mut self,
        rects: Vec<cbx_model::ScreenWindowRect>,
        cx: &mut Context<'_, Self>,
    ) {
        self.window_rects = rects;
        self.snap_cycle_index = 0;
        if let cbx_shell_fsm::ScreenshotState::HoverSnap { snapped_rect } = self.fsm.state()
            && let Some((lx, ly)) = self.cursor_local
        {
            let pos = self.local_to_physical(lx, ly);
            let next = cbx_platform_shared::screenshot_ops::hit_test_snap_window(
                &self.window_rects,
                pos,
                self.frame.bounds,
            );
            let next_sel = next
                .and_then(SelectionRect::from_screen_rect)
                .map(|r| r.clamp_to_bounds(self.frame.bounds))
                .filter(|r| !r.is_empty());
            if next_sel != snapped_rect {
                let _ = self
                    .fsm
                    .transition(cbx_shell_fsm::ScreenshotInput::SetHoverSnapOverride(next));
                cx.notify();
            }
        }
    }

    /// Throttled preview update for high-frequency pointer drag (`~60fps` cap) while reusing the
    /// cached committed-annotation base layer so prior heavy marks (mosaic/blur) are not re-rasterized.
    pub(super) fn refresh_annotated_preview_throttled(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(last) = self.last_annotation_preview_at
            && last.elapsed() < ANNOTATION_DRAG_PREVIEW_INTERVAL
        {
            return;
        }
        self.refresh_annotated_preview(window, cx);
    }

    pub(super) fn refresh_annotated_preview(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(sel) = self.fsm.active_selection() else {
            return;
        };
        let split = split_raster_and_vector_layers(
            &self.annotations.items,
            self.annotations.draft.as_ref(),
            self.annotations.active_moving_item_id(),
            self.editing_text_id,
        );
        if split.raster_prefix_len == 0 && !split.raster_includes_draft {
            self.annotation_compositor.invalidate();
            self.cached_crop = None;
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
        if self
            .cached_crop
            .as_ref()
            .is_none_or(|(rect, _, _, _, _)| *rect != local_rect)
        {
            let Some((cw, ch, cropped)) = crop_bgra_from_slice(
                self.frame.width_px,
                self.frame.height_px,
                self.frame_bgra_slice(),
                local_rect,
            ) else {
                return;
            };
            let Some((pw, ph, pscale, preview_buf)) =
                downsample_bgra_for_preview(cw, ch, &cropped, INTERACTIVE_PREVIEW_MAX_EDGE)
            else {
                return;
            };
            self.cached_crop = Some((local_rect, pw, ph, pscale, preview_buf));
        }
        let Some((_, cw, ch, pscale, ref cropped)) = self.cached_crop else {
            return;
        };
        let raster_items = &self.annotations.items[..split.raster_prefix_len];
        let raster_draft = split
            .raster_includes_draft
            .then_some(self.annotations.draft.as_ref())
            .flatten();
        let raster_moving_id = split
            .raster_moving_active
            .then(|| self.annotations.active_moving_item_id())
            .flatten();
        let needs_scale = (pscale - 1.0).abs() > 0.001;
        let scaled_items: Vec<cbx_model::AnnotationItem> = if needs_scale {
            raster_items
                .iter()
                .map(|it| scale_annotation_item(it, pscale))
                .collect()
        } else {
            Vec::new()
        };
        let scaled_draft = if needs_scale {
            raster_draft.map(|d| scale_annotation_item(d, pscale))
        } else {
            None
        };
        let items_slice = if needs_scale {
            &scaled_items[..]
        } else {
            raster_items
        };
        let draft_ref = if needs_scale {
            scaled_draft.as_ref()
        } else {
            raster_draft
        };
        let handle_scale = self.safe_scale() * pscale;
        let Some(composited) = self
            .annotation_compositor
            .render_preview(PreviewRenderRequest {
                source_key: selection_crop_source_key(local_rect),
                width: cw,
                height: ch,
                raw_bgra: cropped,
                items: items_slice,
                draft: draft_ref,
                moving_id: raster_moving_id,
                selected_id: None,
                hidden_id: self.editing_text_id,
                handle_scale,
                preview_scale: pscale,
            })
        else {
            return;
        };

        self.last_annotation_preview_at = Some(Instant::now());
        if let Some(next) = CachedGpuImage::from_bgra_image(cw, ch, composited)
            && let Some(old) = self.annotated_preview.replace(next)
        {
            release_gpu_image(old, Some(window), cx);
        }
    }

    pub(super) fn compute_text_wrap_width_phys_impl(
        &self,
        selection: SelectionRect,
        font_px: f32,
    ) -> f32 {
        let scale = self.safe_scale();
        let (_, _, sw, _) = self.selection_to_local(selection);
        let max_w_logical = (sw - 8.0).max(VIRTUAL_TEXT_BOX_MIN_W);
        (max_w_logical - VIRTUAL_TEXT_BOX_PAD_X * 2.0 - 8.0).max(font_px) * scale
    }

    pub(super) fn sync_active_text_layout(&mut self, id: u64, live_text: &str) {
        let Some(sel) = self.fsm.active_selection() else {
            return;
        };
        let Some((pos, _, _, font_size)) = self.annotations.text_item_by_id(id) else {
            return;
        };
        let (sx, sy, sw, sh) = self.selection_to_local(sel);
        let scale = self.safe_scale();
        let font_px = (font_size / scale).clamp(10.0, 72.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let raw_x = (sx + pos.x / scale - VIRTUAL_TEXT_BOX_PAD_X).max(sx);
        let max_w = (sw - 8.0).max(VIRTUAL_TEXT_BOX_MIN_W);
        let (box_w, _, inner_box_h) = compute_virtual_text_box_metrics(
            live_text,
            font_px,
            line_px,
            VIRTUAL_TEXT_BOX_MIN_W,
            max_w,
            VIRTUAL_TEXT_BOX_PAD_Y,
        );
        let total_h = inner_box_h + VIRTUAL_TEXT_DRAG_HANDLE_H;
        let box_x = raw_x.clamp(sx, (sx + sw - box_w).max(sx));
        let handle_below = should_place_text_drag_handle_below(pos.y / scale);
        let clamped_pos = if handle_below {
            let box_y = (sy + pos.y / scale - VIRTUAL_TEXT_BOX_PAD_Y)
                .clamp(sy, (sy + sh - total_h).max(sy));
            cbx_model::AnnotationPoint::new(
                (box_x + VIRTUAL_TEXT_BOX_PAD_X - sx) * scale,
                (box_y + VIRTUAL_TEXT_BOX_PAD_Y - sy) * scale,
            )
        } else {
            let box_y = (sy + pos.y / scale - VIRTUAL_TEXT_DRAG_HANDLE_H - VIRTUAL_TEXT_BOX_PAD_Y)
                .clamp(sy, (sy + sh - total_h).max(sy));
            cbx_model::AnnotationPoint::new(
                (box_x + VIRTUAL_TEXT_BOX_PAD_X - sx) * scale,
                (box_y + VIRTUAL_TEXT_DRAG_HANDLE_H + VIRTUAL_TEXT_BOX_PAD_Y - sy) * scale,
            )
        };
        let wrap_w_phys = if self.text_box_manual_width {
            self.annotations
                .text_layout_by_id(id)
                .and_then(|t| t.4)
                .unwrap_or_else(|| self.compute_text_wrap_width_phys_impl(sel, font_px))
        } else {
            self.compute_text_wrap_width_phys_impl(sel, font_px)
        };
        let _ = self
            .annotations
            .set_text_layout_by_id(id, clamped_pos, Some(wrap_w_phys));
    }

    pub(super) fn render_dim_mask(
        &self,
        disp_w: f32,
        disp_h: f32,
        active_rect: Option<SelectionRect>,
    ) -> Vec<AnyElement> {
        render_dim_mask_quads(
            disp_w,
            disp_h,
            active_rect.map(|r| self.selection_to_local(r)),
        )
    }

    pub(super) fn render_selection_chrome(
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

    pub(super) fn render_virtual_text_input_box(
        &self,
        selection: SelectionRect,
        palette: &ThemePalette,
        cx: &Context<'_, Self>,
    ) -> Option<AnyElement> {
        let id = self.editing_text_id?;
        let (pos, _, color, font_size) = self.annotations.text_item_by_id(id)?;
        let (sx, sy, sw, sh) = self.selection_to_local(selection);
        let scale = self.safe_scale();
        let font_px = (font_size / scale).clamp(10.0, 72.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let raw_x = (sx + pos.x / scale - VIRTUAL_TEXT_BOX_PAD_X).max(sx);
        // Keep max width tied to the selection width rather than remaining right-edge distance so
        // dragging the box horizontally never triggers text reflow jitter.
        let max_w = (sw - 8.0).max(VIRTUAL_TEXT_BOX_MIN_W);

        let live_text = self.text_input.read(cx).value();
        let (box_w, text_h, inner_box_h) = if self.text_box_manual_width
            && let Some((_, _, _, _, Some(mw))) = self.annotations.text_layout_by_id(id)
        {
            let locked_w = (mw / scale + VIRTUAL_TEXT_BOX_PAD_X * 2.0 + 8.0)
                .clamp(VIRTUAL_TEXT_BOX_MIN_W, max_w);
            compute_virtual_text_box_metrics(
                &live_text,
                font_px,
                line_px,
                locked_w,
                locked_w,
                VIRTUAL_TEXT_BOX_PAD_Y,
            )
        } else {
            compute_virtual_text_box_metrics(
                &live_text,
                font_px,
                line_px,
                VIRTUAL_TEXT_BOX_MIN_W,
                max_w,
                VIRTUAL_TEXT_BOX_PAD_Y,
            )
        };
        let total_h = inner_box_h + VIRTUAL_TEXT_DRAG_HANDLE_H;
        let box_x = raw_x.clamp(sx, (sx + sw - box_w).max(sx));
        let handle_below = should_place_text_drag_handle_below(pos.y / scale);
        let box_y = if handle_below {
            (sy + pos.y / scale - VIRTUAL_TEXT_BOX_PAD_Y).clamp(sy, (sy + sh - total_h).max(sy))
        } else {
            (sy + pos.y / scale - VIRTUAL_TEXT_DRAG_HANDLE_H - VIRTUAL_TEXT_BOX_PAD_Y)
                .clamp(sy, (sy + sh - total_h).max(sy))
        };
        let text_ink = rgb(color.to_hex_u32());
        let is_dragging = self.text_box_drag.is_some();
        let drag_cursor = if is_dragging {
            CursorStyle::ClosedHand
        } else {
            CursorStyle::OpenHand
        };
        let box_bg = if color == AnnotationColor::WHITE {
            hsla(0.0, 0.0, 0.06, 0.34)
        } else {
            hsla(0.0, 0.0, 1.0, 0.18)
        };
        let handle_bg = if is_dragging {
            hsla(0.59, 0.85, 0.52, 0.32)
        } else {
            hsla(0.59, 0.85, 0.52, 0.18)
        };
        let grip_dot = || {
            div()
                .size(px(2.5))
                .rounded(px(999.0))
                .bg(palette.accent_blue)
        };

        let view_weak = cx.entity().downgrade();
        let mut box_el = div()
            .id("screenshot-text-input-box")
            .debug_selector(|| "screenshot-text-input-box".to_owned())
            .occlude()
            .absolute()
            .left(px(box_x))
            .top(px(box_y))
            .w(px(box_w))
            .min_h(px(total_h))
            .rounded(px(5.0))
            .bg(box_bg)
            .border_1()
            .border_color(palette.accent_blue)
            .cursor(drag_cursor)
            .flex()
            .flex_col()
            .items_stretch();
        if !is_dragging {
            box_el = box_el.shadow(palette.popover_shadows());
        }
        let handle_el = div()
            .id("screenshot-text-drag-handle")
            .debug_selector(|| "screenshot-text-drag-handle".to_owned())
            .w_full()
            .h(px(VIRTUAL_TEXT_DRAG_HANDLE_H))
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
                    .flex_row()
                    .items_center()
                    .gap(px(2.5))
                    .child(grip_dot())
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
                    .child(format!("{}pt", font_px.round() as u32)),
            );
        let editor_el = div()
            .w_full()
            .min_w_0()
            .px(px(VIRTUAL_TEXT_BOX_PAD_X))
            .py(px(VIRTUAL_TEXT_BOX_PAD_Y))
            .cursor(drag_cursor)
            .font_family(ui_font_family())
            .text_size(px(font_px))
            .line_height(px(line_px))
            .text_color(text_ink)
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .cursor_text()
                    .child(textarea_shield(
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
            );
        let mut final_box = box_el
            .on_mouse_down(MouseButton::Left, cx.listener(Self::begin_text_box_drag))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, win, cx| {
                    this.finish_text_box_drag(win, cx);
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
                            if phase == gpui_kit::DispatchPhase::Capture
                                && view_scroll.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| this.consume_scroll_wheel(ev, win, cx))
                                })
                            {
                                cx.stop_propagation();
                            }
                        });
                        // Capture pointer movement and release at window scope so `.occlude()`
                        // on the virtual text box and inner textarea shield never blocks drag
                        // updates while the cursor stays inside the box.
                        let view_move = view_weak.clone();
                        window.on_mouse_event(move |ev: &MouseMoveEvent, phase, _, cx| {
                            if phase == gpui_kit::DispatchPhase::Capture
                                && view_move.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| {
                                        this.update_text_box_resize(
                                            f32::from(ev.position.x),
                                            f32::from(ev.position.y),
                                            cx,
                                        ) || this.update_text_box_drag(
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
                            if phase == gpui_kit::DispatchPhase::Capture
                                && ev.button == MouseButton::Left
                                && view_up.upgrade().is_some_and(|e| {
                                    e.update(cx, |this, cx| {
                                        this.finish_text_box_resize(win, cx)
                                            || this.finish_text_box_drag(win, cx)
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
            final_box = final_box.child(editor_el).child(handle_el);
        } else {
            final_box = final_box.child(handle_el).child(editor_el);
        }
        let resize_handle = |id: &'static str,
                             kind: crate::shell::screenshot::text_box::TextBoxResizeKind,
                             cursor: CursorStyle| {
            div()
                .id(id)
                .debug_selector(move || id.to_owned())
                .absolute()
                .cursor(cursor)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        this.begin_text_box_resize(kind, ev, window, cx);
                    }),
                )
        };
        final_box = final_box
            .child(
                resize_handle(
                    "screenshot-text-resize-left",
                    crate::shell::screenshot::text_box::TextBoxResizeKind::LeftEdge,
                    CursorStyle::ResizeLeftRight,
                )
                .left(px(0.0))
                .top(px(0.0))
                .w(px(8.0))
                .h_full(),
            )
            .child(
                resize_handle(
                    "screenshot-text-resize-right",
                    crate::shell::screenshot::text_box::TextBoxResizeKind::RightEdge,
                    CursorStyle::ResizeLeftRight,
                )
                .right(px(0.0))
                .top(px(0.0))
                .w(px(8.0))
                .h_full(),
            )
            .child(
                resize_handle(
                    "screenshot-text-resize-se",
                    crate::shell::screenshot::text_box::TextBoxResizeKind::BottomRightCorner,
                    CursorStyle::ResizeUpLeftDownRight,
                )
                .right(px(0.0))
                .bottom(px(0.0))
                .w(px(12.0))
                .h(px(12.0))
                .rounded_tl(px(3.0))
                .bg(hsla(0.59, 0.85, 0.52, 0.72))
                .border_t_1()
                .border_l_1()
                .border_color(hsla(0.0, 0.0, 1.0, 0.85)),
            );
        Some(final_box.into_any_element())
    }

    pub(super) fn render_loupe(&self, disp_w: f32, disp_h: f32) -> Option<AnyElement> {
        let (lx, ly) = self.cursor_local?;
        let radius = DEFAULT_COLOR_PICKER_GRID_RADIUS;
        let side = (radius as usize).saturating_mul(2).saturating_add(1);
        if side * side > 225 || self.frame.width_px == 0 || self.frame.height_px == 0 {
            return None;
        }
        let bgra = self.frame_bgra_slice();
        let fw = self.frame.width_px as usize;
        let max_x = self.frame.width_px.saturating_sub(1) as i32;
        let max_y = self.frame.height_px.saturating_sub(1) as i32;
        let scale = self.safe_scale();
        let center_x = (lx * scale).round() as i32;
        let center_y = (ly * scale).round() as i32;
        let r_i32 = radius as i32;
        let mut packed_pixels = [0u32; 225];
        let mut center = RgbColor::new(0, 0, 0);
        for row in 0..side {
            let py = center_y.saturating_add(row as i32 - r_i32).clamp(0, max_y) as usize;
            let row_base = py.saturating_mul(fw);
            for col in 0..side {
                let px_x = center_x.saturating_add(col as i32 - r_i32).clamp(0, max_x) as usize;
                let idx = row_base.saturating_add(px_x).saturating_mul(4);
                let (r, g, b) = match bgra.get(idx..idx.saturating_add(3)) {
                    Some([b, g, r]) => (*r, *g, *b),
                    _ => (0, 0, 0),
                };
                if row == radius as usize && col == radius as usize {
                    center = RgbColor::new(r, g, b);
                }
                packed_pixels[row * side + col] =
                    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b);
            }
        }
        let center_idx = side / 2;

        let (card_x, card_y) =
            compute_loupe_card_origin(lx, ly, disp_w, disp_h, LOUPE_CARD_W, LOUPE_CARD_H);

        let grid_side_px = side as f32 * LOUPE_GRID_CELL_PX;
        let grid_canvas = gpui_kit::canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let cell_sz = gpui_kit::size(px(LOUPE_GRID_CELL_PX), px(LOUPE_GRID_CELL_PX));
                for row in 0..side {
                    for col in 0..side {
                        let packed = packed_pixels[row * side + col];
                        let cell_bounds = gpui_kit::Bounds::new(
                            gpui_kit::point(
                                bounds.origin.x + px(col as f32 * LOUPE_GRID_CELL_PX),
                                bounds.origin.y + px(row as f32 * LOUPE_GRID_CELL_PX),
                            ),
                            cell_sz,
                        );
                        window.paint_quad(gpui_kit::fill(cell_bounds, rgb(packed)));
                    }
                }
                let center_bounds = gpui_kit::Bounds::new(
                    gpui_kit::point(
                        bounds.origin.x + px(center_idx as f32 * LOUPE_GRID_CELL_PX),
                        bounds.origin.y + px(center_idx as f32 * LOUPE_GRID_CELL_PX),
                    ),
                    cell_sz,
                );
                window.paint_quad(gpui_kit::quad(
                    center_bounds,
                    gpui_kit::Corners::all(px(0.0)),
                    gpui_kit::transparent_black(),
                    gpui_kit::Edges::all(px(1.0)),
                    rgb(0xFFFFFF),
                    gpui_kit::BorderStyle::Solid,
                ));
            },
        )
        .w(px(grid_side_px))
        .h(px(grid_side_px));

        let rows = div()
            .rounded(px(6.0))
            .overflow_hidden()
            .border_1()
            .border_color(hsla(0.0, 0.0, 1.0, 0.25))
            .child(grid_canvas);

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
                        .child(self.loupe_hint.clone()),
                )
                .debug_selector(|| "screenshot-loupe".to_owned())
                .into_any_element(),
        )
    }
}
