//! On-image interactive OCR & QR/barcode text selection overlay for pinned image stickers
//! ([`PinStickerView`]).
//!
//! Runs the active OCR provider (native Apple Vision `VNRecognizeTextRequest` +
//! `VNDetectBarcodesRequest` on macOS) asynchronously against the currently displayed sticker
//! pixels, renders selectable normalized text/QR highlight boxes directly over the sticker,
//! supports click/Shift-click/Cmd-click/drag selection, double-click instant block copy,
//! `Cmd/Ctrl+C` copy of selected blocks, and one-click browser open when a URL/QR link is detected.

use std::sync::{Arc, mpsc};
use std::time::Duration;

use cbx_model::{ClipKind, OcrLayoutMode, OcrRecognitionOptions, OcrTextBlock};
use cbx_platform_shared::screenshot_ops::encode_bgra_to_png_bytes;
use cbx_ui_primitives::ThemePalette;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, Context, FontWeight, MouseButton, MouseDownEvent, MouseMoveEvent, Window, div,
    hsla, px, rgb,
};

use crate::platform_bridge::primary_modifier_is_command;
use crate::runtime::worker_supervisor::spawn_tracked_task;
use crate::shell::pin_sticker::{PinStickerView, transform_bgra_pixels};
use crate::shell::screenshot::ocr_overlay::OcrImageSelectionState;
use crate::t;

const DRAG_ACTIVATION_NORM: f32 = 0.008;

/// Interactive OCR / QR selection state embedded inside [`PinStickerView`].
#[derive(Debug, Default, Clone)]
pub(super) struct StickerOcrState {
    pub(super) active: bool,
    pub(super) loading: bool,
    pub(super) generation: u64,
    pub(super) full_text: String,
    pub(super) detected_url: Option<String>,
    pub(super) selection: OcrImageSelectionState,
}

impl StickerOcrState {
    pub(super) fn close(&mut self) {
        self.active = false;
        self.loading = false;
        self.generation = self.generation.wrapping_add(1);
        self.selection.reset();
    }

    pub(super) fn invalidate_cache(&mut self) {
        self.full_text.clear();
        self.detected_url = None;
        self.selection.reset();
        if self.active {
            self.active = false;
            self.loading = false;
            self.generation = self.generation.wrapping_add(1);
        }
    }
}

struct StickerOcrResult {
    full_text: String,
    blocks: Vec<OcrTextBlock>,
}

/// Extracts the first `http://` or `https://` URL found inside recognized OCR/QR blocks or text.
pub(crate) fn extract_first_http_url(blocks: &[OcrTextBlock], full_text: &str) -> Option<String> {
    for candidate in blocks
        .iter()
        .map(|b| b.text.as_str())
        .chain(std::iter::once(full_text))
    {
        for token in candidate.split_whitespace() {
            let trimmed = token.trim_matches(|c: char| {
                matches!(
                    c,
                    '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';'
                )
            });
            if (trimmed.starts_with("https://") || trimmed.starts_with("http://"))
                && trimmed.len() > 10
            {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

impl PinStickerView {
    /// Toggles the on-sticker OCR & QR text selection overlay (`O` key or context menu).
    pub(super) fn toggle_sticker_ocr_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        if self.ocr_overlay.active {
            self.ocr_overlay.close();
            cx.notify();
            return;
        }
        if self.editing_annotations {
            if self.editing_text_id.is_some() {
                self.finish_sticker_text_editing(window, cx);
            }
            if self.annotations.items.is_empty() {
                self.exit_annotation_editor_discarding(window, cx);
            } else {
                self.set_hud_toast(t!("pin.esc_discard_hint").into_owned(), cx);
                return;
            }
        }
        self.close_context_menu(cx);
        self.ocr_overlay.active = true;

        if self.ocr_overlay.selection.has_blocks() {
            cx.notify();
            return;
        }

        self.ocr_overlay.loading = true;
        self.ocr_overlay.generation = self.ocr_overlay.generation.wrapping_add(1);
        let generation_id = self.ocr_overlay.generation;
        cx.notify();

        let Some(raw_png) = self.load_source_png_bytes() else {
            self.ocr_overlay.loading = false;
            cx.notify();
            return;
        };
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);

        let registry = Arc::clone(&self.runtime.ocr_registry);
        let cfg = self.runtime.snapshot_config();
        let lang_hint = cfg
            .portable
            .ocr_language_strategy
            .ocr_lang_hint()
            .map(str::to_owned);
        let preferred_plugin = cfg.local.active_ocr_plugin.clone();

        let (tx, rx) = mpsc::channel::<Result<StickerOcrResult, String>>();
        let tx_err = tx.clone();
        let _ = spawn_tracked_task(
            "cbx-sticker-inline-ocr",
            move || {
                let png_bytes = if rot % 4 != 0 || fh || fv {
                    let Some((sw, sh, bgra)) =
                        crate::shell::pin_sticker::decode_png_to_bgra(&raw_png)
                    else {
                        let _ = tx.send(Err("sticker PNG decode failed".to_owned()));
                        return;
                    };
                    let Some((ow, oh, transformed)) =
                        transform_bgra_pixels(sw, sh, &bgra, rot, fh, fv)
                    else {
                        let _ = tx.send(Err("sticker pixel transform failed".to_owned()));
                        return;
                    };
                    match encode_bgra_to_png_bytes(ow, oh, &transformed) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            let _ = tx.send(Err(err.to_string()));
                            return;
                        }
                    }
                } else {
                    raw_png
                };

                let provider = registry.resolve_provider_for_worker(preferred_plugin.as_deref());
                match provider.recognize_png_with_options(
                    &png_bytes,
                    lang_hint.as_deref(),
                    OcrRecognitionOptions::default(),
                ) {
                    Ok(out) => {
                        let _ = tx.send(Ok(StickerOcrResult {
                            full_text: out.full_text.trim().to_owned(),
                            blocks: out.blocks,
                        }));
                    }
                    Err(err) => {
                        let _ = tx.send(Err(err.to_string()));
                    }
                }
            },
            move |err| {
                let _ = tx_err.send(Err(err.to_string()));
            },
        );

        cx.spawn(async move |weak, cx| {
            let outcome = loop {
                match rx.try_recv() {
                    Ok(res) => break Some(res),
                    Err(mpsc::TryRecvError::Empty) => {
                        cx.background_executor()
                            .timer(Duration::from_millis(20))
                            .await;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => break None,
                }
            };
            let _ = weak.update(cx, |this, cx| {
                if this.ocr_overlay.generation != generation_id || !this.ocr_overlay.active {
                    return;
                }
                this.ocr_overlay.loading = false;
                match outcome {
                    Some(Ok(res)) => {
                        this.ocr_overlay.detected_url =
                            extract_first_http_url(&res.blocks, &res.full_text);
                        this.ocr_overlay.full_text = res.full_text;
                        this.ocr_overlay.selection.set_blocks(res.blocks);
                        if !this.ocr_overlay.selection.has_blocks()
                            && this.ocr_overlay.full_text.is_empty()
                        {
                            this.set_copied_toast(t!("pin.ocr_empty").into_owned(), cx);
                        }
                    }
                    Some(Err(_)) | None => {
                        this.ocr_overlay.close();
                        this.set_copied_toast(t!("pin.ocr_empty").into_owned(), cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Copies the currently selected OCR blocks on the sticker, falling back to full recognized text.
    pub(super) fn copy_sticker_ocr_selection(&mut self, cx: &mut Context<'_, Self>) -> bool {
        if !self.ocr_overlay.active {
            return false;
        }
        if let Some(selected) = self
            .ocr_overlay
            .selection
            .selected_text(OcrLayoutMode::SmartParagraph)
        {
            self.copy_plain_snippet(selected, cx);
            return true;
        }
        let full = self.ocr_overlay.full_text.trim().to_owned();
        if !full.is_empty() {
            self.copy_plain_snippet(full, cx);
            return true;
        }
        false
    }

    fn ocr_viewport_in_shell(&self) -> (f32, f32, f32, f32) {
        let margin = crate::shell::pin_sticker::PIN_WINDOW_MARGIN;
        let (ox, oy, draw_w, draw_h) = self.image_viewport_in_sticker();
        (ox - margin, oy - margin, draw_w.max(1.0), draw_h.max(1.0))
    }

    fn event_pos_to_ocr_norm(&self, ev_x: f32, ev_y: f32) -> (f32, f32) {
        let (ox, oy, draw_w, draw_h) = self.image_viewport_in_sticker();
        let lx = (ev_x - ox).clamp(0.0, draw_w.max(1.0));
        let ly = (ev_y - oy).clamp(0.0, draw_h.max(1.0));
        (
            (lx / draw_w.max(1.0)).clamp(0.0, 1.0),
            (ly / draw_h.max(1.0)).clamp(0.0, 1.0),
        )
    }

    pub(super) fn handle_ocr_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.ocr_overlay.selection.has_blocks() {
            return;
        }
        let (nx, ny) =
            self.event_pos_to_ocr_norm(f32::from(ev.position.x), f32::from(ev.position.y));
        if ev.click_count >= 2
            && let Some(idx) = self.ocr_overlay.selection.hit_test(nx, ny)
            && let Some(blk) = self.ocr_overlay.selection.blocks.get(idx)
        {
            let text = blk.text.clone();
            self.ocr_overlay.selection.selected_indices = vec![idx];
            self.ocr_overlay.selection.anchor_index = Some(idx);
            self.ocr_overlay.selection.drag_origin = None;
            self.ocr_overlay.selection.drag_current = None;
            self.ocr_overlay.selection.dragging = false;
            self.copy_plain_snippet(text, cx);
            return;
        }

        let toggle_mod = if primary_modifier_is_command() {
            ev.modifiers.platform
        } else {
            ev.modifiers.control
        };
        self.ocr_overlay
            .selection
            .apply_click(nx, ny, toggle_mod, ev.modifiers.shift);
        self.ocr_overlay.selection.drag_origin = Some((nx, ny));
        self.ocr_overlay.selection.drag_current = Some((nx, ny));
        self.ocr_overlay.selection.dragging = false;
        cx.notify();
    }

    pub(super) fn handle_ocr_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        cx: &mut Context<'_, Self>,
    ) {
        if !self.ocr_overlay.selection.has_blocks() {
            return;
        }
        let (nx, ny) =
            self.event_pos_to_ocr_norm(f32::from(ev.position.x), f32::from(ev.position.y));
        if let Some(origin) = self.ocr_overlay.selection.drag_origin {
            let moved = (nx - origin.0).abs().max((ny - origin.1).abs());
            if self.ocr_overlay.selection.dragging || moved >= DRAG_ACTIVATION_NORM {
                self.ocr_overlay.selection.dragging = true;
                self.ocr_overlay.selection.drag_current = Some((nx, ny));
                self.ocr_overlay.selection.selected_indices = self
                    .ocr_overlay
                    .selection
                    .compute_drag_selection(origin, (nx, ny));
                cx.notify();
                return;
            }
        }
        let next_hover = self.ocr_overlay.selection.hit_test(nx, ny);
        if self.ocr_overlay.selection.hovered_index != next_hover {
            self.ocr_overlay.selection.hovered_index = next_hover;
            cx.notify();
        }
    }

    pub(super) fn handle_ocr_mouse_up(&mut self, cx: &mut Context<'_, Self>) {
        if self.ocr_overlay.selection.drag_origin.is_some() || self.ocr_overlay.selection.dragging {
            self.ocr_overlay.selection.drag_origin = None;
            self.ocr_overlay.selection.drag_current = None;
            self.ocr_overlay.selection.dragging = false;
            cx.notify();
        }
    }

    /// Renders the interactive OCR/QR highlight boxes and compact action pill over the sticker.
    pub(super) fn render_sticker_ocr_overlay(
        &self,
        _card_w: f32,
        _card_h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let (vp_x, vp_y, vp_w, vp_h) = self.ocr_viewport_in_shell();
        let mut layer = div()
            .id("pin-sticker-ocr-overlay")
            .occlude()
            .absolute()
            .inset_0()
            .cursor_text()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev, _, cx| {
                    this.handle_ocr_mouse_down(ev, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, ev, _, cx| {
                this.handle_ocr_mouse_move(ev, cx);
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.handle_ocr_mouse_up(cx);
                    cx.stop_propagation();
                }),
            );

        for (idx, blk) in self.ocr_overlay.selection.blocks.iter().enumerate() {
            let selected = self.ocr_overlay.selection.is_selected(idx);
            let hovered = self.ocr_overlay.selection.hovered_index == Some(idx);
            let (bg, border) = if selected {
                (hsla(0.59, 0.90, 0.56, 0.34), hsla(0.59, 0.95, 0.52, 0.92))
            } else if hovered {
                (hsla(0.59, 0.85, 0.62, 0.20), hsla(0.59, 0.90, 0.60, 0.65))
            } else {
                (hsla(0.59, 0.60, 0.72, 0.10), hsla(0.59, 0.70, 0.62, 0.35))
            };
            let bx = (vp_x + blk.bounds.x * vp_w).floor();
            let by = (vp_y + blk.bounds.y * vp_h).floor();
            let bw = (blk.bounds.width * vp_w).ceil().max(6.0);
            let bh = (blk.bounds.height * vp_h).ceil().max(6.0);
            layer = layer.child(
                div()
                    .absolute()
                    .left(px(bx))
                    .top(px(by))
                    .w(px(bw))
                    .h(px(bh))
                    .rounded(px(2.5))
                    .bg(bg)
                    .border_1()
                    .border_color(border),
            );
        }

        if let Some(drag) = self.ocr_overlay.selection.drag_rect_normalized() {
            layer = layer.child(
                div()
                    .absolute()
                    .left(px((vp_x + drag.x * vp_w).floor()))
                    .top(px((vp_y + drag.y * vp_h).floor()))
                    .w(px((drag.width * vp_w).ceil().max(2.0)))
                    .h(px((drag.height * vp_h).ceil().max(2.0)))
                    .rounded(px(2.0))
                    .bg(hsla(0.59, 0.90, 0.55, 0.14))
                    .border_1()
                    .border_color(hsla(0.59, 0.95, 0.55, 0.85)),
            );
        }

        let selected_count = self.ocr_overlay.selection.selected_count();
        let copy_label = if selected_count > 0 {
            format!("{} ({selected_count})", t!("pin.copy_selected"))
        } else {
            t!("pin.ocr_copy_all").into_owned()
        };

        let mut bar = div()
            .id("pin-ocr-floating-bar")
            .occlude()
            .px(px(6.0))
            .py(px(3.5))
            .rounded(px(999.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(palette.popover_shadows())
            .flex()
            .items_center()
            .gap(px(4.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        if self.ocr_overlay.loading {
            bar = bar.child(
                div()
                    .px(px(6.0))
                    .text_size(px(9.5))
                    .text_color(palette.text_secondary)
                    .child(t!("pin.ocr_loading").into_owned()),
            );
        } else {
            bar = bar.child(
                div()
                    .id("pin-ocr-copy-btn")
                    .cursor_pointer()
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(999.0))
                    .bg(palette.accent_blue)
                    .text_size(px(9.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(0xFFFFFF))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.copy_sticker_ocr_selection(cx);
                        cx.stop_propagation();
                    }))
                    .child(copy_label),
            );
            if let Some(url) = self.ocr_overlay.detected_url.clone() {
                bar = bar.child(
                    div()
                        .id("pin-ocr-open-url-btn")
                        .cursor_pointer()
                        .px(px(7.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(palette.accent_purple_soft)
                        .text_size(px(9.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_purple)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let _ = this.runtime.platform.system.open_external_url(&url);
                            cx.stop_propagation();
                        }))
                        .child(t!("pin.ocr_open_link").into_owned()),
                );
            }
        }

        bar = bar.child(
            div()
                .id("pin-ocr-close-btn")
                .cursor_pointer()
                .px(px(5.0))
                .py(px(2.0))
                .rounded(px(999.0))
                .bg(palette.bg_surface)
                .hover(|s| s.bg(palette.accent_red_soft).text_color(palette.accent_red))
                .text_size(px(9.5))
                .text_color(palette.text_secondary)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.ocr_overlay.close();
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child("×"),
        );

        layer = layer.child(
            div()
                .absolute()
                .bottom(px(8.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(bar),
        );

        layer.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use cbx_model::OcrNormalizedRect;

    use super::*;

    #[test]
    fn extract_first_http_url_finds_qr_link_and_strips_punctuation() {
        let blocks = vec![OcrTextBlock {
            text: "Scan (https://clipboardx.dev/docs),".to_owned(),
            bounds: OcrNormalizedRect::clamped(0.1, 0.1, 0.4, 0.4),
            confidence: 1.0,
        }];
        assert_eq!(
            extract_first_http_url(&blocks, "").as_deref(),
            Some("https://clipboardx.dev/docs")
        );
        assert_eq!(extract_first_http_url(&[], "plain text only"), None);
    }
}
