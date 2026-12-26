//! Pointer, scroll-wheel, and keyboard input handlers for [`ScreenshotOverlayView`].

use cbx_model::{AnnotationTool, DEFAULT_COLOR_PICKER_GRID_RADIUS, ScreenshotAction};
use cbx_platform_shared::screenshot_ops::{collect_snap_candidates_at, hit_test_snap_window};
use cbx_shell_fsm::{NudgeDirection, ScreenshotInput, ScreenshotState};
use gpui_kit::{
    Context, KeyDownEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ScrollDelta, ScrollEvent,
    Window,
};

use crate::focus_driver::focus_raw_handle;
use crate::platform_bridge::primary_modifier_is_command;
use crate::shell::screenshot::actions::{
    accumulate_wheel_steps, format_color_copy_text, hit_test_resize_handle,
    resolve_screenshot_cursor,
};
use crate::shell::screenshot::overlay_view::{
    HANDLE_HIT_RADIUS_LOGICAL, ScreenshotOutcome, ScreenshotOverlayView,
};
use crate::shell::screenshot::vector_canvas::split_raster_and_vector_layers;

impl ScreenshotOverlayView {
    pub(crate) fn set_on_selection_started(&mut self, cb: std::rc::Rc<dyn Fn(u32)>) {
        self.on_selection_started = Some(cb);
    }

    pub(crate) fn reset_selection_from_sibling(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if matches!(self.fsm.state(), ScreenshotState::Selected { .. }) {
            let _ = self.fsm.transition(ScreenshotInput::StartSession {
                display_bounds: self.frame.bounds,
            });
            self.clear_selection_overlays(window, cx);
            cx.notify();
        }
    }

    pub(super) fn handle_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.emitted {
            return;
        }
        if self.editing_text_id.is_none() && !self.ocr_panel.is_open() {
            if window.is_window_active() {
                self.last_focus_request_at = None;
            } else if self
                .last_focus_request_at
                .is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(50))
                && let Some(native) = crate::platform_bridge::extract_native_window_handle(window)
            {
                self.last_focus_request_at = Some(std::time::Instant::now());
                self.runtime
                    .platform
                    .window_frame
                    .focus_screenshot_overlay_window(native);
            }
            if !self.focus_handle.is_focused(window) {
                focus_raw_handle(&self.focus_handle, window, cx);
            }
        }
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        if self.update_text_box_resize(lx, ly, cx) || self.update_text_box_drag(lx, ly, cx) {
            return;
        }
        if self.annotating_active
            && let Some(pt) = self.local_to_annotation_point(lx, ly)
        {
            self.annotations
                .pointer_move_with_modifiers(pt, ev.modifiers.shift);
            let split = split_raster_and_vector_layers(
                &self.annotations.items,
                self.annotations.draft.as_ref(),
                self.annotations.active_moving_item_id(),
                self.editing_text_id,
            );
            if split.raster_includes_draft || split.raster_moving_active {
                self.refresh_annotated_preview_throttled(window, cx);
            }
            cx.notify();
            return;
        }
        let state = self.fsm.state();
        if matches!(state, ScreenshotState::Selected { drag: None, .. }) {
            let cursor_ctx = self.screenshot_cursor_context();
            let show_loupe_now = self.annotations.tool == AnnotationTool::Select
                && cursor_ctx.hovering_inside_selection
                && self.editing_text_id.is_none()
                && !self.ocr_panel.is_open();
            let cursor_now = resolve_screenshot_cursor(cursor_ctx);
            if !show_loupe_now && !self.last_loupe_visible && cursor_now == self.last_cursor_style {
                return;
            }
            self.last_loupe_visible = show_loupe_now;
            self.last_cursor_style = cursor_now;
            cx.notify();
            return;
        }
        let pos = self.local_to_physical(lx, ly);
        let snapped_window = if matches!(state, ScreenshotState::HoverSnap { .. }) {
            self.snap_cycle_index = 0;
            hit_test_snap_window(&self.window_rects, pos, self.frame.bounds)
        } else {
            None
        };
        self.apply_fsm_input(
            ScreenshotInput::PointerMove {
                pos,
                snapped_window,
                shift_held: ev.modifiers.shift,
            },
            window,
            cx,
        );
    }

    /// Cycles through nested UI element and enclosing window snap candidates under the current
    /// cursor while in [`ScreenshotState::HoverSnap`].
    pub(super) fn cycle_hover_snap_candidate(
        &mut self,
        delta: isize,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if !matches!(self.fsm.state(), ScreenshotState::HoverSnap { .. }) {
            return false;
        }
        let Some((lx, ly)) = self.cursor_local else {
            return false;
        };
        let pos = self.local_to_physical(lx, ly);
        let candidates = collect_snap_candidates_at(&self.window_rects, pos, self.frame.bounds);
        if candidates.len() <= 1 {
            return false;
        }
        let len = candidates.len() as isize;
        let next = ((self.snap_cycle_index as isize + delta).rem_euclid(len)) as usize;
        self.snap_cycle_index = next;
        let chosen = candidates.get(next).copied();
        self.apply_fsm_input(ScreenshotInput::SetHoverSnapOverride(chosen), window, cx);
        true
    }

    /// Nudges the virtual pixel-aiming cursor by 1 physical pixel in `HoverSnap` or `DraggingNew`
    /// state (Snipaste-style W/A/S/D fine cursor aiming with live pixel magnifier feedback).
    fn nudge_cursor_by_physical_px(
        &mut self,
        dx_phys: i32,
        dy_phys: i32,
        shift_held: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if !matches!(
            self.fsm.state(),
            ScreenshotState::HoverSnap { .. } | ScreenshotState::DraggingNew { .. }
        ) {
            return false;
        }
        let scale = self.safe_scale();
        let (cur_lx, cur_ly) = self.cursor_local.unwrap_or((
            self.frame.logical_width * 0.5,
            self.frame.logical_height * 0.5,
        ));
        let next_lx = (cur_lx + dx_phys as f32 / scale).clamp(0.0, self.frame.logical_width);
        let next_ly = (cur_ly + dy_phys as f32 / scale).clamp(0.0, self.frame.logical_height);
        self.cursor_local = Some((next_lx, next_ly));
        self.snap_cycle_index = 0;
        let pos = self.local_to_physical(next_lx, next_ly);
        let snapped_window = hit_test_snap_window(&self.window_rects, pos, self.frame.bounds);
        self.apply_fsm_input(
            ScreenshotInput::PointerMove {
                pos,
                snapped_window,
                shift_held,
            },
            window,
            cx,
        );
        true
    }

    pub(super) fn handle_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.emitted {
            return;
        }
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
            if let Some(sel) = self.fsm.active_selection() {
                self.annotations.canvas_size = Some((sel.width as f32, sel.height as f32));
            }
            // Text tool opens an empty virtual text input box (or re-edits an existing text mark).
            // `window.prevent_default()` + `cx.stop_propagation()` stop the outer root element's
            // `.track_focus(&self.focus_handle)` mouse handler from stealing focus back from Input.
            if self.annotations.tool == AnnotationTool::Text {
                if let Some(existing_id) = self.annotations.hit_test_text_item(pt)
                    && let Some((_, existing_text, existing_color, existing_fs)) =
                        self.annotations.text_item_by_id(existing_id)
                {
                    let copied = existing_text.to_owned();
                    if !copied.trim().is_empty() {
                        self.annotations.snapshot_undo();
                    }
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

            if !matches!(
                self.annotations.tool,
                AnnotationTool::Eraser
                    | AnnotationTool::Pen
                    | AnnotationTool::Highlighter
                    | AnnotationTool::MosaicBrush
            ) && ev.click_count >= 2
                && let Some(existing_id) = self.annotations.hit_test_text_item(pt)
                && let Some((_, existing_text, existing_color, existing_fs)) =
                    self.annotations.text_item_by_id(existing_id)
            {
                let copied = existing_text.to_owned();
                if !copied.trim().is_empty() {
                    self.annotations.snapshot_undo();
                }
                self.annotations.selected_id = Some(existing_id);
                self.annotations.color = existing_color;
                self.annotations.font_size = existing_fs;
                self.begin_text_editing(existing_id, &copied, window, cx);
                window.prevent_default();
                cx.stop_propagation();
                return;
            }

            let wants_annotation = self.annotations.tool != AnnotationTool::Select
                || (!self.annotations.items.is_empty()
                    && (self.annotations.hit_test_arrow_endpoint(pt).is_some()
                        || self.annotations.hit_test_rect_handle(pt).is_some()
                        || self.annotations.hit_test_transform_handle(pt).is_some()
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
            self.apply_fsm_input(ScreenshotInput::DoubleClick { pos }, window, cx);
            return;
        }
        if let Some(ref cb) = self.on_selection_started
            && matches!(
                self.fsm.state(),
                ScreenshotState::HoverSnap { .. } | ScreenshotState::Idle
            )
        {
            cb(self.frame.display_id);
        }
        self.apply_fsm_input(
            ScreenshotInput::PointerDown {
                pos,
                hit_handle,
                shift_held: ev.modifiers.shift,
            },
            window,
            cx,
        );
    }

    pub(super) fn handle_mouse_up(
        &mut self,
        ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.emitted {
            return;
        }
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        if self.finish_text_box_resize(window, cx) || self.finish_text_box_drag(window, cx) {
            return;
        }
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
            window,
            cx,
        );
    }

    pub(super) fn handle_right_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.emitted {
            return;
        }
        let lx = f32::from(ev.position.x);
        let ly = f32::from(ev.position.y);
        self.cursor_local = Some((lx, ly));
        let pos = self.local_to_physical(lx, ly);

        let inside_selection = matches!(self.fsm.state(), ScreenshotState::Selected { .. })
            && self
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

    pub(super) fn consume_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.emitted {
            return true;
        }
        let editing = self.editing_text_id.is_some();
        let (lines_y, pixels_y) = match ev.delta {
            ScrollDelta::Lines(d) => (Some(d.y), None),
            ScrollDelta::Pixels(d) => (None, Some(f32::from(d.y))),
        };
        if !editing && matches!(self.fsm.state(), ScreenshotState::HoverSnap { .. }) {
            let steps = accumulate_wheel_steps(&mut self.wheel_pixel_accum, lines_y, pixels_y);
            if steps.abs() >= 1.0 {
                let dir = if steps > 0.0 { 1 } else { -1 };
                return self.cycle_hover_snap_candidate(dir, window, cx);
            }
            return false;
        }
        if !editing
            && self.annotations.tool == AnnotationTool::Select
            && !self.annotations.has_scalable_selection()
        {
            return false;
        }
        let steps = accumulate_wheel_steps(&mut self.wheel_pixel_accum, lines_y, pixels_y);
        if steps.abs() >= 1.0 {
            self.step_tool_size(steps, window, cx);
        }
        editing || steps.abs() >= 1.0
    }

    pub(super) fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        if self.emitted {
            if key == "escape" && self.fsm.state() == ScreenshotState::Idle {
                (self.on_outcome)(ScreenshotOutcome::Cancelled);
            }
            cx.stop_propagation();
            return;
        }
        let primary_mod = if primary_modifier_is_command() {
            ev.keystroke.modifiers.platform
        } else {
            ev.keystroke.modifiers.control
        };

        // While the virtual text input box is active:
        // - Escape commits non-empty text (or discards empty text) and exits editing without closing
        //   the screenshot overlay;
        // - Cmd/Ctrl+Enter commits the text and immediately copies the annotated screenshot;
        // - `TextareaState::submit_on_enter(true)` routes plain Enter to commit and Shift+Enter to newline.
        if self.editing_text_id.is_some() {
            let composing = self.text_input.read(cx).is_composing();
            if key == "escape" && !composing {
                self.finish_text_editing(window, cx);
                cx.stop_propagation();
            } else if key == "enter" && primary_mod && !composing {
                self.trigger_commit(ScreenshotAction::Copy, window, cx);
                cx.stop_propagation();
            }
            return;
        }

        if self.handle_ocr_panel_key_down(key, primary_mod, window, cx) {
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
                self.apply_fsm_input(ScreenshotInput::EscapePressed, window, cx);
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
            "c" | "C" if primary_mod => {
                self.trigger_commit(ScreenshotAction::Copy, window, cx);
                cx.stop_propagation();
            }
            "c" | "C" if !primary_mod => {
                if let Some((lx, ly)) = self.cursor_local
                    && let Some((_, center)) =
                        self.sample_loupe_at(lx, ly, DEFAULT_COLOR_PICKER_GRID_RADIUS)
                {
                    let text = format_color_copy_text(center, self.rgb_mode);
                    self.emit_outcome(ScreenshotOutcome::ColorPicked { text });
                    cx.stop_propagation();
                }
            }
            "3" | "5"
                if !primary_mod
                    && !ev.keystroke.modifiers.control
                    && matches!(self.fsm.state(), ScreenshotState::HoverSnap { .. }) =>
            {
                let delay_secs = if key == "5" { 5 } else { 3 };
                self.emit_outcome(ScreenshotOutcome::DelayRecapture { delay_secs });
                cx.stop_propagation();
            }
            "1" | "2" | "3" | "4" | "5" | "6" | "7"
                if !primary_mod
                    && !ev.keystroke.modifiers.control
                    && !ev.keystroke.modifiers.alt
                    && matches!(
                        self.fsm.state(),
                        ScreenshotState::Selected { drag: None, .. }
                    ) =>
            {
                match key {
                    "1" => self.toggle_shape_tool(window, cx),
                    "2" => self.toggle_arrow_tool(window, cx),
                    "3" => self.toggle_tool(AnnotationTool::Pen, window, cx),
                    "4" => self.toggle_tool(AnnotationTool::Highlighter, window, cx),
                    "5" => self.toggle_mosaic_tool(window, cx),
                    "6" => self.toggle_tool(AnnotationTool::Text, window, cx),
                    "7" => self.toggle_tool(AnnotationTool::Eraser, window, cx),
                    _ => {}
                }
                cx.stop_propagation();
            }
            "=" | "+"
                if !primary_mod
                    && !ev.keystroke.modifiers.control
                    && self.annotations.has_scalable_selection() =>
            {
                self.step_tool_size(1.0, window, cx);
                cx.stop_propagation();
            }
            "-" if !primary_mod
                && !ev.keystroke.modifiers.control
                && self.annotations.has_scalable_selection() =>
            {
                self.step_tool_size(-1.0, window, cx);
                cx.stop_propagation();
            }
            "w" | "W" if !primary_mod && !ev.keystroke.modifiers.control => {
                if self.nudge_cursor_by_physical_px(0, -1, ev.keystroke.modifiers.shift, window, cx)
                {
                    cx.stop_propagation();
                }
            }
            "s" | "S" if !primary_mod && !ev.keystroke.modifiers.control => {
                if self.nudge_cursor_by_physical_px(0, 1, ev.keystroke.modifiers.shift, window, cx)
                {
                    cx.stop_propagation();
                }
            }
            "a" | "A" if !primary_mod && !ev.keystroke.modifiers.control => {
                if self.nudge_cursor_by_physical_px(-1, 0, ev.keystroke.modifiers.shift, window, cx)
                {
                    cx.stop_propagation();
                }
            }
            "d" | "D" if !primary_mod && !ev.keystroke.modifiers.control => {
                if self.nudge_cursor_by_physical_px(1, 0, ev.keystroke.modifiers.shift, window, cx)
                {
                    cx.stop_propagation();
                }
            }
            "," | "[" if !primary_mod => {
                if self.cycle_hover_snap_candidate(-1, window, cx) {
                    cx.stop_propagation();
                }
            }
            "." | "]" if !primary_mod => {
                if self.cycle_hover_snap_candidate(1, window, cx) {
                    cx.stop_propagation();
                }
            }
            "up" | "down" | "left" | "right"
                if !primary_mod
                    && !ev.keystroke.modifiers.alt
                    && self.annotations.selected_id.is_some() =>
            {
                let scale = self.safe_scale();
                let step = if ev.keystroke.modifiers.shift {
                    10.0 * scale
                } else {
                    1.0 * scale
                };
                let (dx, dy) = match key {
                    "up" => (0.0, -step),
                    "down" => (0.0, step),
                    "left" => (-step, 0.0),
                    _ => (step, 0.0),
                };
                if self.annotations.nudge_selected(dx, dy) {
                    self.refresh_annotated_preview(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
            }
            "up" | "down" | "left" | "right" => {
                let direction = match key {
                    "up" => NudgeDirection::Up,
                    "down" => NudgeDirection::Down,
                    "left" => NudgeDirection::Left,
                    _ => NudgeDirection::Right,
                };
                let input = if ev.keystroke.modifiers.alt {
                    ScreenshotInput::FineEdgeNudge {
                        direction,
                        step_px: 1,
                    }
                } else if primary_mod {
                    ScreenshotInput::FastMoveNudge {
                        direction,
                        step_px: 10,
                    }
                } else {
                    ScreenshotInput::ArrowNudge {
                        direction,
                        shift_held: ev.keystroke.modifiers.shift,
                    }
                };
                self.apply_fsm_input(input, window, cx);
                cx.stop_propagation();
            }
            _ => {}
        }
    }
}
