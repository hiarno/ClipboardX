//! Live virtual text-box resize handles for screenshot overlay editing.

use cbx_model::AnnotationPoint;
use cbx_shell_fsm::{ANNOTATION_FONT_MAX, ANNOTATION_FONT_MIN};
use gpui_kit::{Context, MouseDownEvent, Window};

use super::actions::compute_virtual_text_box_metrics;
use super::overlay_render::{
    VIRTUAL_TEXT_BOX_MIN_W, VIRTUAL_TEXT_BOX_PAD_X, VIRTUAL_TEXT_BOX_PAD_Y,
};
use super::overlay_view::ScreenshotOverlayView;

/// Which live text-box chrome handle is being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TextBoxResizeKind {
    RightEdge,
    LeftEdge,
    BottomRightCorner,
}

/// Pointer-captured resize gesture for the active virtual text input box.
#[derive(Debug, Clone, Copy)]
pub(super) struct TextBoxResizeState {
    pub(super) text_id: u64,
    pub(super) kind: TextBoxResizeKind,
    pub(super) pointer_start_local: (f32, f32),
    pub(super) initial_pos_phys: AnnotationPoint,
    pub(super) initial_box_w_logical: f32,
    pub(super) initial_font_size_phys: f32,
    pub(super) initial_max_width_phys: Option<f32>,
}

impl ScreenshotOverlayView {
    pub(super) fn reset_text_box_chrome(&mut self) {
        self.text_box_drag = None;
        self.text_box_resize = None;
        self.text_box_manual_width = false;
    }

    pub(super) fn begin_text_box_resize(
        &mut self,
        kind: TextBoxResizeKind,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some(id) = self.editing_text_id else {
            return;
        };
        let Some((pos, _, _, font_size, max_width)) = self.annotations.text_layout_by_id(id) else {
            return;
        };
        let Some(sel) = self.fsm.active_selection() else {
            return;
        };
        let scale = self.safe_scale();
        let (_, _, sw, _) = self.selection_to_local(sel);
        let max_w = (sw - 8.0).max(VIRTUAL_TEXT_BOX_MIN_W);
        let box_w = if self.text_box_manual_width
            && let Some(mw) = max_width
        {
            (mw / scale + VIRTUAL_TEXT_BOX_PAD_X * 2.0 + 8.0).clamp(VIRTUAL_TEXT_BOX_MIN_W, max_w)
        } else {
            let font_px = (font_size / scale).clamp(10.0, 72.0);
            let line_px = (font_px * 1.35).max(font_px + 4.0);
            let (computed_w, _, _) = compute_virtual_text_box_metrics(
                &self.text_input.read(cx).value(),
                font_px,
                line_px,
                VIRTUAL_TEXT_BOX_MIN_W,
                max_w,
                VIRTUAL_TEXT_BOX_PAD_Y,
            );
            computed_w
        };
        self.text_box_resize = Some(TextBoxResizeState {
            text_id: id,
            kind,
            pointer_start_local: (f32::from(ev.position.x), f32::from(ev.position.y)),
            initial_pos_phys: pos,
            initial_box_w_logical: box_w,
            initial_font_size_phys: font_size,
            initial_max_width_phys: max_width,
        });
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn update_text_box_resize(
        &mut self,
        lx: f32,
        ly: f32,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let Some(resize) = self.text_box_resize else {
            return false;
        };
        let Some(sel) = self.fsm.active_selection() else {
            self.text_box_resize = None;
            return false;
        };
        let scale = self.safe_scale();
        let (_, _, sw, _) = self.selection_to_local(sel);
        let max_w = (sw - 8.0).max(VIRTUAL_TEXT_BOX_MIN_W);
        let dx = lx - resize.pointer_start_local.0;
        let dy = ly - resize.pointer_start_local.1;
        match resize.kind {
            TextBoxResizeKind::RightEdge => {
                let box_w =
                    (resize.initial_box_w_logical + dx).clamp(VIRTUAL_TEXT_BOX_MIN_W, max_w);
                let inner_w_phys = ((box_w - VIRTUAL_TEXT_BOX_PAD_X * 2.0 - 8.0).max(1.0)) * scale;
                self.text_box_manual_width = true;
                let _ = self.annotations.set_text_font_and_width_by_id(
                    resize.text_id,
                    resize.initial_font_size_phys,
                    resize.initial_pos_phys,
                    Some(inner_w_phys),
                );
            }
            TextBoxResizeKind::LeftEdge => {
                let box_w =
                    (resize.initial_box_w_logical - dx).clamp(VIRTUAL_TEXT_BOX_MIN_W, max_w);
                let inner_w_phys = ((box_w - VIRTUAL_TEXT_BOX_PAD_X * 2.0 - 8.0).max(1.0)) * scale;
                let right_phys = resize.initial_pos_phys.x
                    + ((resize.initial_box_w_logical - VIRTUAL_TEXT_BOX_PAD_X * 2.0 - 8.0)
                        .max(1.0))
                        * scale;
                let next_pos =
                    AnnotationPoint::new(right_phys - inner_w_phys, resize.initial_pos_phys.y);
                self.text_box_manual_width = true;
                let _ = self.annotations.set_text_font_and_width_by_id(
                    resize.text_id,
                    resize.initial_font_size_phys,
                    next_pos,
                    Some(inner_w_phys),
                );
            }
            TextBoxResizeKind::BottomRightCorner => {
                let start = (resize.initial_box_w_logical).max(1.0);
                let ratio = ((start + dx.max(dy)) / start).clamp(0.25, 8.0);
                let next_fs = (resize.initial_font_size_phys * ratio)
                    .clamp(ANNOTATION_FONT_MIN, ANNOTATION_FONT_MAX);
                self.annotations.font_size = next_fs;
                let applied = next_fs / resize.initial_font_size_phys.max(0.01);
                let next_mw = if self.text_box_manual_width {
                    resize.initial_max_width_phys.map(|mw| mw * applied)
                } else {
                    resize.initial_max_width_phys
                };
                let _ = self.annotations.set_text_font_and_width_by_id(
                    resize.text_id,
                    next_fs,
                    resize.initial_pos_phys,
                    next_mw,
                );
            }
        }
        cx.notify();
        true
    }

    pub(super) fn finish_text_box_resize(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if self.text_box_resize.take().is_none() {
            return false;
        }
        if self.editing_text_id.is_some() {
            crate::focus_driver::focus_textarea(&self.text_input, None, window, cx);
        }
        cx.notify();
        true
    }
}
