//! Right-side floating OCR result panel inside [`ScreenshotOverlayView`].
//!
//! Displays recognized text inside a plain read-only selectable multi-line text box preserving
//! natural reading-order line breaks, with a dedicated Copy button docked in the bottom-right
//! corner.

use std::sync::{Arc, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use cbx_model::{CapturedClipboardEvent, ClipboardPayload, ScreenRect, SelectionRect};
use cbx_ui_primitives::{
    AppIcon, SelectableTextSpec, ThemePalette, app_icon, render_selectable_text_box,
    selected_textarea_snippet, sync_readonly_textarea, ui_font_family,
};
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, Entity, FontWeight, MouseButton, Window, div, px, rgb};

use crate::platform_bridge::primary_modifier_is_command;
use crate::runtime::UiEvent;
use crate::runtime::worker_supervisor::spawn_tracked_task;
use crate::shell::screenshot::actions::crop_and_encode_selection;
use crate::shell::screenshot::overlay_view::ScreenshotOverlayView;
use crate::t;

const OCR_PANEL_DEFAULT_W: f32 = 300.0;
const OCR_PANEL_MIN_H: f32 = 220.0;
const OCR_PANEL_GAP: f32 = 10.0;
const OCR_PANEL_EDGE_MARGIN: f32 = 10.0;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum OcrPanelStatus {
    Closed,
    Loading,
    Ready(String),
    Empty,
    Error(String),
}

pub(super) struct OcrPanelState {
    pub(super) status: OcrPanelStatus,
    pub(super) textarea: Entity<TextareaState>,
    pub(super) copied_feedback: bool,
    pub(super) generation: u64,
}

impl OcrPanelState {
    pub(super) fn new(window: &mut Window, cx: &mut Context<'_, ScreenshotOverlayView>) -> Self {
        let textarea = cx.new(|cx| TextareaState::new(window, cx).soft_wrap(true));
        Self {
            status: OcrPanelStatus::Closed,
            textarea,
            copied_feedback: false,
            generation: 0,
        }
    }

    pub(super) fn is_open(&self) -> bool {
        !matches!(self.status, OcrPanelStatus::Closed)
    }
}

/// Computes local logical `(x, y, w, h)` bounds for the floating OCR panel, placing it on the
/// right side of `selection` whenever room exists, falling back to the left side or display edge.
pub(crate) fn compute_ocr_panel_bounds(
    selection: SelectionRect,
    display_bounds: ScreenRect,
    scale: f32,
) -> (f32, f32, f32, f32) {
    let safe_scale = if scale.is_finite() && scale > 0.25 {
        scale
    } else {
        1.0
    };
    let disp_w = (display_bounds.2.saturating_sub(display_bounds.0) as f32 / safe_scale).max(1.0);
    let disp_h = (display_bounds.3.saturating_sub(display_bounds.1) as f32 / safe_scale).max(1.0);
    let sel_left = (selection.x.saturating_sub(display_bounds.0)) as f32 / safe_scale;
    let sel_top = (selection.y.saturating_sub(display_bounds.1)) as f32 / safe_scale;
    let sel_right = (selection.right().saturating_sub(display_bounds.0)) as f32 / safe_scale;
    let sel_h = (selection.height as f32 / safe_scale).max(1.0);

    let panel_w = OCR_PANEL_DEFAULT_W.min((disp_w - OCR_PANEL_EDGE_MARGIN * 2.0).max(180.0));
    let max_h = (disp_h - OCR_PANEL_EDGE_MARGIN * 2.0).max(OCR_PANEL_MIN_H);
    let panel_h = sel_h.clamp(OCR_PANEL_MIN_H, max_h.min(520.0));

    let right_x = sel_right + OCR_PANEL_GAP;
    let left_x = sel_left - panel_w - OCR_PANEL_GAP;
    let x = if right_x + panel_w + OCR_PANEL_EDGE_MARGIN <= disp_w {
        right_x
    } else if left_x >= OCR_PANEL_EDGE_MARGIN {
        left_x
    } else {
        (disp_w - panel_w - OCR_PANEL_EDGE_MARGIN).max(OCR_PANEL_EDGE_MARGIN)
    };

    let y = sel_top.clamp(
        OCR_PANEL_EDGE_MARGIN,
        (disp_h - panel_h - OCR_PANEL_EDGE_MARGIN).max(OCR_PANEL_EDGE_MARGIN),
    );
    (x, y, panel_w, panel_h)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

impl ScreenshotOverlayView {
    /// Runs OCR off the UI thread for the active selection and opens the right-side result panel
    /// directly inside the overlay without dismissing the screenshot session.
    pub(super) fn start_inline_ocr(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        self.flush_pending_edits(window, cx);
        let Some(selection) = self.active_selection_rect() else {
            return;
        };

        self.ocr_panel.generation = self.ocr_panel.generation.wrapping_add(1);
        let generation_id = self.ocr_panel.generation;
        self.ocr_panel.status = OcrPanelStatus::Loading;
        self.ocr_panel.copied_feedback = false;
        sync_readonly_textarea(&self.ocr_panel.textarea, "", window, cx);
        cx.notify();

        let frame = Arc::clone(&self.frame);
        let annotations = self.annotations.items.clone();
        let registry = Arc::clone(&self.runtime.ocr_registry);
        let cfg = self.runtime.snapshot_config();
        let lang_hint = cfg
            .portable
            .ocr_language_strategy
            .ocr_lang_hint()
            .map(str::to_owned);
        let preferred_plugin = cfg.local.active_ocr_plugin.clone();

        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        let tx_spawn_err = tx.clone();
        let _ = spawn_tracked_task(
            "cbx-screenshot-inline-ocr",
            move || {
                let encoded = match crop_and_encode_selection(&frame, selection, &annotations) {
                    Ok(res) => res,
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                };
                let provider = registry.resolve_provider_for_worker(preferred_plugin.as_deref());
                match provider.recognize_png(&encoded.png_bytes, lang_hint.as_deref()) {
                    Ok(out) => {
                        let _ = tx.send(Ok(out.full_text.trim().to_owned()));
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                    }
                }
            },
            move |err| {
                let _ = tx_spawn_err.send(Err(err.to_string()));
            },
        );

        let weak = cx.weak_entity();
        let win_handle = window.window_handle();
        cx.spawn(async move |_this, cx| {
            loop {
                match rx.try_recv() {
                    Ok(outcome) => {
                        let _ = win_handle.update(cx, |_, window, cx| {
                            let _ = weak.update(cx, |view, cx| {
                                if view.ocr_panel.generation != generation_id {
                                    return;
                                }
                                match outcome {
                                    Ok(text) if text.is_empty() => {
                                        view.ocr_panel.status = OcrPanelStatus::Empty;
                                        sync_readonly_textarea(
                                            &view.ocr_panel.textarea,
                                            "",
                                            window,
                                            cx,
                                        );
                                    }
                                    Ok(text) => {
                                        sync_readonly_textarea(
                                            &view.ocr_panel.textarea,
                                            &text,
                                            window,
                                            cx,
                                        );
                                        view.ocr_panel.status = OcrPanelStatus::Ready(text);
                                    }
                                    Err(err) => {
                                        view.ocr_panel.status = OcrPanelStatus::Error(err);
                                    }
                                }
                                cx.notify();
                            });
                        });
                        return;
                    }
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(16))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
        })
        .detach();
    }

    pub(super) fn close_ocr_panel(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if !self.ocr_panel.is_open() {
            return;
        }
        self.ocr_panel.generation = self.ocr_panel.generation.wrapping_add(1);
        self.ocr_panel.status = OcrPanelStatus::Closed;
        self.ocr_panel.copied_feedback = false;
        sync_readonly_textarea(&self.ocr_panel.textarea, "", window, cx);
        self.restore_root_focus(window, cx);
        cx.notify();
    }

    pub(super) fn copy_ocr_panel_text(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let selected = selected_textarea_snippet(&self.ocr_panel.textarea, cx);
        let text = match selected {
            Some(sel) if !sel.is_empty() => sel,
            _ => match &self.ocr_panel.status {
                OcrPanelStatus::Ready(full) if !full.is_empty() => full.clone(),
                _ => return,
            },
        };
        let payload = ClipboardPayload::Text { plain: text };
        if let Err(err) = self.runtime.write_clipboard_payload_checked(&payload) {
            tracing::warn!(error = %err, "screenshot OCR panel copy failed");
            self.runtime
                .push_toast(t!("screenshot.ocr_failed", error = err.to_string()).into_owned());
            return;
        }
        let event = CapturedClipboardEvent {
            payload,
            native_formats: Vec::new(),
            source_app_name: Some("ClipboardX".to_owned()),
            source_app_id: None,
            source_window_title: None,
            captured_at_ms: now_epoch_ms(),
        };
        if let Err(err) = self.runtime.engine.ingest_event(event) {
            tracing::warn!(error = %err, "screenshot OCR panel history ingest failed");
        }
        self.runtime.event_sink().notify_ui(UiEvent::HistoryUpdated);
        self.runtime
            .push_toast(t!("screenshot.ocr_copied_toast").into_owned());
        self.trigger_cancel(window, cx);
    }

    pub(super) fn render_ocr_panel(
        &self,
        selection: SelectionRect,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if !self.ocr_panel.is_open() {
            return None;
        }

        let (px_x, px_y, panel_w, panel_h) =
            compute_ocr_panel_bounds(selection, self.frame.bounds, self.safe_scale());
        let has_copyable_text =
            matches!(&self.ocr_panel.status, OcrPanelStatus::Ready(s) if !s.is_empty());

        let runtime_for_copy = std::rc::Rc::clone(&self.runtime);
        let on_copy_selected = std::rc::Rc::new(move |snippet: String, _cx: &mut gpui_kit::App| {
            let payload = ClipboardPayload::Text { plain: snippet };
            if let Err(err) = runtime_for_copy.write_clipboard_payload_checked(&payload) {
                tracing::warn!(error = %err, "inline screenshot OCR selection copy failed");
                runtime_for_copy
                    .push_toast(t!("screenshot.copy_failed", error = err.to_string()).into_owned());
            }
        });

        let body: AnyElement = match &self.ocr_panel.status {
            OcrPanelStatus::Loading => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .font_family(ui_font_family())
                .text_size(px(12.0))
                .text_color(palette.text_secondary)
                .child(t!("screenshot.ocr_panel.loading").into_owned())
                .into_any_element(),
            OcrPanelStatus::Empty => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .font_family(ui_font_family())
                .text_size(px(12.0))
                .text_color(palette.text_secondary)
                .child(t!("screenshot.ocr_empty").into_owned())
                .into_any_element(),
            OcrPanelStatus::Error(err) => div()
                .size_full()
                .p(px(6.0))
                .font_family(ui_font_family())
                .text_size(px(11.5))
                .text_color(palette.accent_red)
                .child(t!("screenshot.ocr_failed", error = err.clone()).into_owned())
                .into_any_element(),
            OcrPanelStatus::Ready(_) => render_selectable_text_box(
                "ss-ocr-textarea",
                &self.ocr_panel.textarea,
                SelectableTextSpec {
                    font_px: 12.5,
                    line_px: 19.0,
                    font_family: ui_font_family().into(),
                    text_color: palette.text_primary,
                    primary_modifier_is_command: primary_modifier_is_command(),
                },
                on_copy_selected,
            ),
            OcrPanelStatus::Closed => return None,
        };

        let copy_label = if self.ocr_panel.copied_feedback {
            t!("screenshot.ocr_panel.copied").into_owned()
        } else {
            t!("screenshot.ocr_panel.copy").into_owned()
        };

        Some(
            div()
                .id("screenshot-ocr-panel")
                .debug_selector(|| "screenshot-ocr-panel".to_owned())
                .occlude()
                .absolute()
                .left(px(px_x))
                .top(px(px_y))
                .w(px(panel_w))
                .h(px(panel_h))
                .p(px(10.0))
                .rounded(px(10.0))
                .bg(palette.bg_window)
                .border_1()
                .border_color(palette.divider_subtle)
                .shadow(palette.popover_shadows())
                .cursor_default()
                .flex()
                .flex_col()
                .gap(px(8.0))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                // Header with title and close button
                .child(
                    div()
                        .w_full()
                        .flex()
                        .items_center()
                        .justify_between()
                        .child(
                            div()
                                .font_family(ui_font_family())
                                .text_size(px(12.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(palette.text_primary)
                                .child(t!("screenshot.ocr_panel.title").into_owned()),
                        )
                        .child(
                            div()
                                .id("ss-ocr-close")
                                .debug_selector(|| "ss-ocr-close".to_owned())
                                .occlude()
                                .cursor_pointer()
                                .size(px(22.0))
                                .rounded(px(5.0))
                                .hover(|s| s.bg(palette.bg_surface))
                                .flex()
                                .items_center()
                                .justify_center()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(cx.listener(|this, _, win, cx| {
                                    this.close_ocr_panel(win, cx);
                                    cx.stop_propagation();
                                }))
                                .child(app_icon(AppIcon::Close, 11.0, palette.text_secondary)),
                        ),
                )
                // Plain selectable text area body
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .p(px(8.0))
                        .rounded(px(7.0))
                        .bg(palette.bg_surface)
                        .border_1()
                        .border_color(palette.divider_subtle)
                        .overflow_hidden()
                        .child(body),
                )
                // Bottom-right dedicated Copy button
                .child(
                    div().w_full().flex().items_center().justify_end().child(
                        div()
                            .id("ss-ocr-copy-btn")
                            .debug_selector(|| "ss-ocr-copy-btn".to_owned())
                            .occlude()
                            .h(px(28.0))
                            .px(px(12.0))
                            .rounded(px(6.0))
                            .bg(if has_copyable_text {
                                palette.accent_blue
                            } else {
                                palette.bg_surface
                            })
                            .when(has_copyable_text, |d| d.cursor_pointer())
                            .flex()
                            .items_center()
                            .justify_center()
                            .gap(px(5.0))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if has_copyable_text {
                                    this.copy_ocr_panel_text(window, cx);
                                }
                                cx.stop_propagation();
                            }))
                            .child(app_icon(
                                AppIcon::Copy,
                                12.5,
                                if has_copyable_text {
                                    rgb(0xFFFFFF).into()
                                } else {
                                    palette.text_muted
                                },
                            ))
                            .child(
                                div()
                                    .font_family(ui_font_family())
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(if has_copyable_text {
                                        rgb(0xFFFFFF).into()
                                    } else {
                                        palette.text_muted
                                    })
                                    .child(copy_label),
                            ),
                    ),
                )
                .into_any_element(),
        )
    }
}
