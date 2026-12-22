//! Fullscreen per-display screenshot selection overlay view (`ScreenshotOverlayView`).
//!
//! Renders the frozen display frame via [`CachedGpuImage::from_bgra_image`], a 4-quad dim mask,
//! 1px selection border with 8 resize handles, live `W×H` badge, pixel magnifier loupe (`C` copies
//! HEX/RGB and exits), and an edge-flipping action toolbar driving [`ScreenshotFsm`].

use std::rc::Rc;
use std::sync::Arc;

use cbx_model::{
    AnnotationColor, AnnotationItem, AnnotationPoint, AnnotationTool, CapturedDisplayFrame,
    DEFAULT_COLOR_PICKER_GRID_RADIUS, RgbColor, ScreenWindowRect, ScreenshotAction, SelectionRect,
};
use cbx_platform_shared::annotation_raster::composite_annotations_for_preview;
use cbx_platform_shared::screenshot_ops::{crop_bgra_region, hit_test_snap_window};
use cbx_shell_fsm::{
    AnnotationFsm, NudgeDirection, ScreenshotEffect, ScreenshotFsm, ScreenshotInput,
    ScreenshotState,
};
use cbx_ui_primitives::{ThemePalette, mono_font_family, ui_font_family};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, Context, CursorStyle, FocusHandle, Focusable, FontWeight, Global, KeyBinding,
    KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Render,
    ScrollDelta, ScrollEvent, SharedString, Window, div, hsla, img, px, rgb,
};

use crate::focus_driver::focus_raw_handle;
use crate::image_registry::{CachedGpuImage, release_gpu_image};
use crate::platform_bridge::primary_modifier_is_command;
use crate::runtime::AppRuntime;
use crate::shell::screenshot::actions::{
    compute_toolbar_position, format_color_copy_text, hit_test_resize_handle, sample_loupe_grid,
};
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
const TOOLBAR_ESTIMATED_W: f32 = 612.0;
const TOOLBAR_ESTIMATED_H: f32 = 66.0;
const LOUPE_GRID_CELL_PX: f32 = 10.0;
const LOUPE_CARD_W: f32 = 152.0;
const LOUPE_CARD_H: f32 = 148.0;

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
    runtime: Rc<AppRuntime>,
    frame: Arc<CapturedDisplayFrame>,
    gpu_image: Option<CachedGpuImage>,
    annotated_preview: Option<CachedGpuImage>,
    annotations: AnnotationFsm,
    annotating_active: bool,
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

        Self {
            runtime,
            frame,
            gpu_image,
            annotated_preview: None,
            annotations: AnnotationFsm::new(),
            annotating_active: false,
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
        if marks.is_empty() {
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
        let composited = composite_annotations_for_preview(
            cw,
            ch,
            &cropped,
            &marks,
            self.annotations.selected_id,
        );
        if let Some(next) = CachedGpuImage::from_bgra_image(cw, ch, composited)
            && let Some(old) = self.annotated_preview.replace(next)
        {
            release_gpu_image(old, Some(window), cx);
        }
    }

    fn local_to_annotation_point(&self, lx: f32, ly: f32) -> Option<AnnotationPoint> {
        let sel = self.fsm.active_selection()?;
        let (sx, sy, _, _) = self.selection_to_local(sel);
        let scale = self.safe_scale();
        Some(AnnotationPoint::new((lx - sx) * scale, (ly - sy) * scale))
    }

    #[cfg(test)]
    pub(crate) fn has_gpu_image(&self) -> bool {
        self.gpu_image.is_some()
    }

    #[cfg(test)]
    pub(crate) fn fsm_state(&self) -> ScreenshotState {
        self.fsm.state()
    }

    fn safe_scale(&self) -> f32 {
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
        if !self.focus_handle.is_focused(window) {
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
        if matches!(
            self.fsm.state(),
            ScreenshotState::Selected { drag: None, .. }
        ) && let Some(pt) = self.local_to_annotation_point(lx, ly)
        {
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
        let pos = self.local_to_physical(lx, ly);
        if ev.click_count >= 2 {
            self.apply_fsm_input(ScreenshotInput::DoubleClick { pos }, cx);
            return;
        }
        let hit_radius_phys = (HANDLE_HIT_RADIUS_LOGICAL * self.safe_scale()).round() as i32;
        let hit_handle = self
            .fsm
            .active_selection()
            .and_then(|sel| hit_test_resize_handle(sel, pos, hit_radius_phys));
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

    fn handle_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.annotations.tool == AnnotationTool::Select && !self.annotations.is_selected_arrow()
        {
            return;
        }
        let dy = match ev.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 24.0,
        };
        if dy.abs() > 0.01 {
            if self
                .annotations
                .adjust_wheel_with_selection(if dy > 0.0 { 1.0 } else { -1.0 })
            {
                self.refresh_annotated_preview(window, cx);
            }
            cx.notify();
            cx.stop_propagation();
        }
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

        match key {
            "z" | "Z" if primary_mod && ev.keystroke.modifiers.shift => {
                if self.annotations.redo() {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            "z" | "Z" if primary_mod => {
                if self.annotations.undo() {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            "backspace" | "delete" if self.annotations.selected_id.is_some() => {
                let changed =
                    if key == "backspace" && self.annotations.is_selected_text() && !primary_mod {
                        if self.annotations.pop_char_from_selected_text() {
                            true
                        } else {
                            self.annotations.delete_selected()
                        }
                    } else {
                        self.annotations.delete_selected()
                    };
                if changed {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            _ => {}
        }

        if self.annotations.is_selected_text()
            && !primary_mod
            && !ev.keystroke.modifiers.control
            && !ev.keystroke.modifiers.platform
            && !matches!(
                key,
                "escape" | "enter" | "tab" | "up" | "down" | "left" | "right"
            )
            && let Some(ref ch) = ev.keystroke.key_char
            && !ch.is_empty()
            && !ch.chars().any(char::is_control)
        {
            if self.annotations.append_text_to_selected(ch) {
                self.refresh_annotated_preview(window, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        match key {
            "escape" => {
                self.apply_fsm_input(ScreenshotInput::EscapePressed, cx);
                cx.stop_propagation();
            }
            "enter" => {
                self.apply_fsm_input(ScreenshotInput::CommitAction(ScreenshotAction::Copy), cx);
                cx.stop_propagation();
            }
            "t" | "T" => {
                self.apply_fsm_input(ScreenshotInput::CommitAction(ScreenshotAction::Pin), cx);
                cx.stop_propagation();
            }
            "o" | "O" => {
                self.apply_fsm_input(ScreenshotInput::CommitAction(ScreenshotAction::Ocr), cx);
                cx.stop_propagation();
            }
            "s" | "S" if primary_mod => {
                self.apply_fsm_input(ScreenshotInput::CommitAction(ScreenshotAction::Save), cx);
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
                    && self.annotations.is_selected_arrow() =>
            {
                if self.annotations.scale_selected_arrow(1.0) {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "-" if !primary_mod
                && !ev.keystroke.modifiers.control
                && self.annotations.is_selected_arrow() =>
            {
                if self.annotations.scale_selected_arrow(-1.0) {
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
            for (hx, hy) in coords {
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
                        .into_any_element(),
                );
            }
        }

        els
    }

    fn render_loupe(&self, disp_w: f32, disp_h: f32) -> Option<AnyElement> {
        let (lx, ly) = self.cursor_local?;
        let (grid, center) =
            sample_loupe_grid(&self.frame, lx, ly, DEFAULT_COLOR_PICKER_GRID_RADIUS)?;
        let side = grid.side_len as usize;
        let center_idx = side / 2;

        let offset = 18.0;
        let card_x = if lx + offset + LOUPE_CARD_W + 8.0 <= disp_w {
            lx + offset
        } else {
            (lx - offset - LOUPE_CARD_W).max(8.0)
        };
        let card_y = if ly + offset + LOUPE_CARD_H + 8.0 <= disp_h {
            ly + offset
        } else {
            (ly - offset - LOUPE_CARD_H).max(8.0)
        };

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
                .into_any_element(),
        )
    }

    fn render_toolbar(
        &self,
        selection: SelectionRect,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let (tx, ty) = compute_toolbar_position(
            selection,
            self.frame.bounds,
            TOOLBAR_ESTIMATED_W,
            TOOLBAR_ESTIMATED_H,
            self.safe_scale(),
        );
        let save_hint = if primary_modifier_is_command() {
            "⌘S"
        } else {
            "Ctrl+S"
        };

        let btn = |id: &'static str,
                   label: String,
                   hint: &'static str,
                   primary: bool,
                   action: Option<ScreenshotAction>,
                   cx: &mut Context<'_, Self>| {
            let bg = if primary {
                palette.accent_blue
            } else {
                palette.bg_surface
            };
            let fg = if primary {
                rgb(0xFFFFFF).into()
            } else {
                palette.text_primary
            };
            div()
                .id(SharedString::from(id))
                .occlude()
                .cursor_pointer()
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(6.0))
                .bg(bg)
                .hover(|s| s.opacity(0.88))
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(act) = action {
                        this.apply_fsm_input(ScreenshotInput::CommitAction(act), cx);
                    } else {
                        this.apply_fsm_input(ScreenshotInput::EscapePressed, cx);
                    }
                    cx.stop_propagation();
                }))
                .child(
                    div()
                        .font_family(ui_font_family())
                        .text_size(px(11.0))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(label),
                )
                .child(
                    div()
                        .font_family(mono_font_family())
                        .text_size(px(9.5))
                        .text_color(if primary {
                            hsla(0.0, 0.0, 1.0, 0.85)
                        } else {
                            palette.text_tertiary
                        })
                        .child(hint),
                )
        };

        let active_tool = self.annotations.tool;
        let tool_btn = |id: &'static str,
                        label: &'static str,
                        tool: AnnotationTool,
                        cx: &mut Context<'_, Self>| {
            let selected = active_tool == tool;
            div()
                .id(SharedString::from(id))
                .occlude()
                .cursor_pointer()
                .px(px(6.0))
                .py(px(3.0))
                .rounded(px(5.0))
                .bg(if selected {
                    palette.accent_blue_soft
                } else {
                    palette.bg_surface
                })
                .text_size(px(10.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(if selected {
                    palette.accent_blue
                } else {
                    palette.text_secondary
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _, cx| {
                    let next = if this.annotations.tool == tool {
                        AnnotationTool::Select
                    } else {
                        tool
                    };
                    this.annotations.set_tool(next);
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(label)
        };

        let mut annotation_row = div()
            .flex()
            .items_center()
            .gap(px(3.0))
            .child(tool_btn("ss-tool-rect", "□", AnnotationTool::Rect, cx))
            .child(tool_btn(
                "ss-tool-ellipse",
                "○",
                AnnotationTool::Ellipse,
                cx,
            ))
            .child(tool_btn("ss-tool-arrow", "↗", AnnotationTool::Arrow, cx))
            .child(tool_btn(
                "ss-tool-num-arrow",
                "①↗",
                AnnotationTool::NumberedArrow,
                cx,
            ))
            .child(tool_btn("ss-tool-pen", "✎", AnnotationTool::Pen, cx))
            .child(tool_btn(
                "ss-tool-hi",
                "HL",
                AnnotationTool::Highlighter,
                cx,
            ))
            .child(tool_btn("ss-tool-mosaic", "▦", AnnotationTool::Mosaic, cx))
            .child(tool_btn("ss-tool-blur", "◌", AnnotationTool::Blur, cx))
            .child(tool_btn("ss-tool-text", "T", AnnotationTool::Text, cx))
            .child(tool_btn(
                "ss-tool-counter",
                "①",
                AnnotationTool::CounterBubble,
                cx,
            ))
            .child(tool_btn(
                "ss-tool-spotlight",
                "◎",
                AnnotationTool::Spotlight,
                cx,
            ));

        for (idx, color) in AnnotationColor::PALETTE.iter().copied().enumerate() {
            let is_cur = self.annotations.color == color;
            annotation_row = annotation_row.child(
                div()
                    .id(SharedString::from(format!("ss-color-{idx}")))
                    .occlude()
                    .cursor_pointer()
                    .size(px(14.0))
                    .rounded(px(999.0))
                    .bg(rgb(color.to_hex_u32()))
                    .border_1()
                    .border_color(if is_cur {
                        palette.accent_blue
                    } else {
                        palette.divider_subtle
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.annotations.set_color(color);
                        cx.notify();
                        cx.stop_propagation();
                    })),
            );
        }

        annotation_row = annotation_row
            .child(
                div()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(palette.bg_surface)
                    .font_family(mono_font_family())
                    .text_size(px(9.5))
                    .text_color(palette.text_secondary)
                    .child(if self.annotations.tool == AnnotationTool::Text {
                        format!("{}pt", self.annotations.font_size.round() as u32)
                    } else {
                        format!("{}px", self.annotations.stroke_width.round() as u32)
                    }),
            )
            .child(
                div()
                    .id("ss-btn-undo")
                    .occlude()
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(palette.bg_surface)
                    .text_size(px(10.0))
                    .text_color(if self.annotations.can_undo() {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, win, cx| {
                        if this.annotations.undo() {
                            this.refresh_annotated_preview(win, cx);
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }))
                    .child("↩"),
            )
            .child(
                div()
                    .id("ss-btn-redo")
                    .occlude()
                    .cursor_pointer()
                    .px(px(5.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(palette.bg_surface)
                    .text_size(px(10.0))
                    .text_color(if self.annotations.can_redo() {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    })
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, win, cx| {
                        if this.annotations.redo() {
                            this.refresh_annotated_preview(win, cx);
                            cx.notify();
                        }
                        cx.stop_propagation();
                    }))
                    .child("↪"),
            );

        let action_row = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(btn(
                "ss-btn-copy",
                t!("screenshot.toolbar.copy").into_owned(),
                "↵",
                true,
                Some(ScreenshotAction::Copy),
                cx,
            ))
            .child(btn(
                "ss-btn-pin",
                t!("screenshot.toolbar.pin").into_owned(),
                "T",
                false,
                Some(ScreenshotAction::Pin),
                cx,
            ))
            .child(btn(
                "ss-btn-ocr",
                t!("screenshot.toolbar.ocr").into_owned(),
                "O",
                false,
                Some(ScreenshotAction::Ocr),
                cx,
            ))
            .child(btn(
                "ss-btn-save",
                t!("screenshot.toolbar.save").into_owned(),
                save_hint,
                false,
                Some(ScreenshotAction::Save),
                cx,
            ))
            .child(btn(
                "ss-btn-cancel",
                t!("screenshot.toolbar.cancel").into_owned(),
                "Esc",
                false,
                None,
                cx,
            ));

        div()
            .id("screenshot-action-toolbar")
            .debug_selector(|| "screenshot-action-toolbar".to_owned())
            .occlude()
            .absolute()
            .left(px(tx))
            .top(px(ty))
            .px(px(6.0))
            .py(px(5.0))
            .rounded(px(9.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .flex()
            .flex_col()
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(annotation_row)
            .child(action_row)
            .into_any_element()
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
        let show_loupe = !is_selected;

        let mut root = div()
            .id("screenshot-overlay-root")
            .debug_selector(|| "screenshot-overlay-root".to_owned())
            .key_context(SCREENSHOT_OVERLAY_KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .cursor(CursorStyle::Crosshair)
            .overflow_hidden()
            .on_action(cx.listener(|this, _: &ToggleLoupeColorFormat, _, cx| {
                this.rgb_mode = !this.rgb_mode;
                cx.notify();
            }))
            .on_mouse_move(cx.listener(Self::handle_mouse_move))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_mouse_up))
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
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

        if show_loupe && let Some(loupe) = self.render_loupe(disp_w, disp_h) {
            root = root.child(loupe);
        }

        if is_selected && let Some(sel) = active_rect {
            root = root.child(self.render_toolbar(sel, &palette, cx));
        }

        root
    }
}
