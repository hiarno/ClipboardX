//! Right-click context menu for pinned desktop stickers ([`PinStickerView`]), exposing
//! copy, interactive OCR/QR selection, inline annotation, PNG export, 90° rotation,
//! horizontal/vertical flip, pure borderless vs card mode toggle, click-through ghost mode,
//! multi-sticker visibility toggle, reset, and close actions.

use cbx_model::ClipKind;
use cbx_ui_primitives::ThemePalette;
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, App, ClickEvent, Context, MouseButton, Window, div, px};

use crate::runtime::UiEvent;
use crate::shell::pin_sticker::{PinStickerMode, PinStickerView, pin_sticker_shadows};
use crate::t;

impl PinStickerView {
    /// Toggles an image sticker between pure borderless 1:1 pixel mode (`FramelessCapture`)
    /// and the framed card mode (`Card`) with header badge and floating hover toolbar.
    pub(super) fn toggle_frameless_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        self.payload.mode = match self.payload.mode {
            PinStickerMode::FramelessCapture => PinStickerMode::Card,
            PinStickerMode::Card => PinStickerMode::FramelessCapture,
        };
        self.apply_window_size(window);
        self.schedule_pin_persist(cx);
        cx.notify();
    }

    /// Toggles visibility of all active desktop stickers via the shell event sink.
    pub(super) fn toggle_hide_all_stickers(&mut self, _cx: &mut Context<'_, Self>) {
        self.runtime
            .event_sink()
            .notify_ui(UiEvent::WorkerToggleAllStickersHidden);
    }

    /// Renders the right-click context menu for pinned stickers.
    pub(super) fn render_context_menu(
        &self,
        mx: f32,
        my: f32,
        card_w: f32,
        card_h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_image = self.payload.item.summary.kind == ClipKind::Image;
        let compact_menu = card_h < 180.0;
        let row_h = if compact_menu { 20.0_f32 } else { 22.0_f32 };
        let menu_pad = if compact_menu { 3.0_f32 } else { 4.0_f32 };
        let row_count = if is_image { 13.0_f32 } else { 6.0_f32 };
        let menu_w = 176.0_f32.min((card_w - 8.0).max(128.0));
        let natural_h = row_count * row_h + (row_count - 1.0) * 1.0 + menu_pad * 2.0;
        let max_h = (card_h - 8.0).max(28.0);
        let menu_h = natural_h.min(max_h);
        let left = mx.min((card_w - menu_w - 4.0).max(4.0)).max(4.0);
        let top = my.min((card_h - menu_h - 4.0).max(4.0)).max(4.0);

        let mut menu = div()
            .id("pin-sticker-context-menu")
            .occlude()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(menu_w))
            .max_h(px(max_h))
            .overflow_y_scroll()
            .p(px(menu_pad))
            .rounded(px(8.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(pin_sticker_shadows(palette.is_dark))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(pin_menu_row(
                "pin-ctx-copy",
                t!("pin.ctx_copy").into_owned(),
                palette,
                false,
                cx.listener(|this, _, _, cx| {
                    this.context_menu_pos = None;
                    this.copy_primary_content(cx);
                }),
            ));

        if is_image {
            let mode_label = if self.payload.mode == PinStickerMode::FramelessCapture {
                t!("pin.ctx_mode_card").into_owned()
            } else {
                t!("pin.ctx_mode_frameless").into_owned()
            };
            menu = menu
                .child(pin_menu_row(
                    "pin-ctx-ocr",
                    t!("pin.ctx_ocr").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu_pos = None;
                        this.toggle_sticker_ocr_overlay(cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-annotate",
                    t!("pin.ctx_annotate").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, win, cx| {
                        this.context_menu_pos = None;
                        this.enter_or_toggle_annotation_editor(win, cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-save-png",
                    t!("pin.ctx_save_png").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, _, cx| {
                        this.context_menu_pos = None;
                        this.save_png_to_disk(cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-rotate",
                    t!("pin.ctx_rotate").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, win, cx| {
                        this.context_menu_pos = None;
                        this.rotate_90_cw(win, cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-flip-h",
                    t!("pin.ctx_flip_h").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, win, cx| {
                        this.context_menu_pos = None;
                        this.toggle_flip_h(win, cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-flip-v",
                    t!("pin.ctx_flip_v").into_owned(),
                    palette,
                    false,
                    cx.listener(|this, _, win, cx| {
                        this.context_menu_pos = None;
                        this.toggle_flip_v(win, cx);
                    }),
                ))
                .child(pin_menu_row(
                    "pin-ctx-toggle-mode",
                    mode_label,
                    palette,
                    false,
                    cx.listener(|this, _, win, cx| {
                        this.context_menu_pos = None;
                        this.toggle_frameless_mode(win, cx);
                    }),
                ));
        }

        let ghost_label = if self.click_through {
            t!("pin.ctx_click_through_off").into_owned()
        } else {
            t!("pin.ctx_click_through").into_owned()
        };
        menu = menu
            .child(pin_menu_row(
                "pin-ctx-ghost",
                ghost_label,
                palette,
                false,
                cx.listener(|this, _, _, cx| {
                    let next = !this.click_through;
                    this.context_menu_pos = None;
                    this.set_click_through(next, cx);
                }),
            ))
            .child(pin_menu_row(
                "pin-ctx-reset",
                t!("pin.ctx_reset").into_owned(),
                palette,
                false,
                cx.listener(|this, _, win, cx| {
                    this.context_menu_pos = None;
                    this.reset_view(win, cx);
                }),
            ))
            .child(pin_menu_row(
                "pin-ctx-hide-all",
                t!("pin.ctx_hide_all").into_owned(),
                palette,
                false,
                cx.listener(|this, _, _, cx| {
                    this.context_menu_pos = None;
                    this.toggle_hide_all_stickers(cx);
                }),
            ))
            .child(pin_menu_row(
                "pin-ctx-close",
                t!("pin.ctx_close_this").into_owned(),
                palette,
                false,
                cx.listener(|this, _, win, cx| {
                    this.context_menu_pos = None;
                    this.close_self(win, cx);
                }),
            ))
            .child(pin_menu_row(
                "pin-ctx-close-all",
                t!("pin.ctx_close_all").into_owned(),
                palette,
                true,
                cx.listener(|this, _, _, cx| {
                    this.context_menu_pos = None;
                    this.close_all_stickers(cx);
                }),
            ));

        menu.into_any_element()
    }
}

fn pin_menu_row(
    id: &'static str,
    label: String,
    palette: &ThemePalette,
    danger: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let fg = if danger {
        palette.accent_red
    } else {
        palette.text_primary
    };
    div()
        .id(id)
        .cursor_pointer()
        .h(px(22.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .text_size(px(10.5))
        .text_color(fg)
        .hover(|s| {
            if danger {
                s.bg(palette.accent_red_soft)
            } else {
                s.bg(palette.bg_surface)
            }
        })
        .on_click(on_click)
        .child(label)
        .into_any_element()
}
