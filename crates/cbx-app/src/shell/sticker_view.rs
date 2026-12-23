//! Rendering surfaces and interactive toolbars for pinned desktop stickers (`PinStickerView`),
//! covering borderless image stickers, syntax-highlighted code/text/file notes, and WCAG color
//! swatch cards with derived soft-tint copy chips and bottom zoom steppers.

use std::rc::Rc;

use cbx_model::{AnnotationColor, AnnotationTool, ClipKind, SmartSubtype};
use cbx_ui_primitives::{
    SelectableTextSpec, ThemePalette, contrasting_fg_for_hex, mono_font_family, parse_hex_str_hsla,
    render_selectable_text_box, selected_textarea_snippet, ui_font_family,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, Focusable, FontWeight, Hsla, MouseButton, ObjectFit,
    Render, SharedString, StyledText, Window, WindowControlArea, div, hsla, img, px,
};

use crate::focus_driver::focus_raw_handle;
use crate::history::preview::{compute_color_formats, tokens_to_highlights};
use crate::i18n::current_locale;
use crate::platform_bridge::{primary_modifier_is_command, ui_weight_bold};
use crate::shell::pin_sticker::{
    PIN_CARD_RADIUS, PIN_NOTE_CARD_PAD_BOTTOM, PIN_NOTE_CARD_PAD_TOP, PIN_NOTE_CARD_PAD_X,
    PIN_NOTE_FOOTER_H, PIN_NOTE_GAP, PIN_NOTE_HEADER_H, PIN_NOTE_WELL_PAD_BOTTOM,
    PIN_NOTE_WELL_PAD_TOP, PIN_NOTE_WELL_PAD_X, PIN_SCALE_MAX, PIN_SCALE_MIN, PIN_SLOT_RADIUS,
    PinStickerMode, PinStickerView, compute_note_typography, derive_soft_tint_swatch,
    pin_sticker_shadows, pin_window_style_spec,
};
use crate::t;

impl PinStickerView {
    /// Builds the compact borderless zoom/opacity stepper bar shared by note and color stickers.
    fn render_footer_toolbar(
        &self,
        id_prefix: &'static str,
        include_copy: bool,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let can_zoom_out = self.scale > PIN_SCALE_MIN + 0.001;
        let can_zoom_in = self.scale < PIN_SCALE_MAX - 0.001;
        let scale_changed = (self.scale - 1.0).abs() > 0.001;
        let opacity_changed = (self.opacity - 1.0).abs() > 0.001;
        let is_modified = scale_changed || opacity_changed;
        let zoom_fg = if scale_changed {
            palette.accent_blue
        } else {
            palette.text_primary
        };

        let zoom_capsule = div()
            .p(px(2.0))
            .rounded(px(7.0))
            .bg(palette.bg_surface)
            .flex()
            .items_center()
            .gap(px(2.0))
            .child(pin_step_button(
                SharedString::from(format!("{id_prefix}-zoom-out")),
                "−",
                can_zoom_out,
                palette,
                cx.listener(|this, _, win, cx| this.adjust_scale(-1.0, win, cx)),
            ))
            .child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-zoom-pct")),
                format!("{scale_pct}%"),
                (zoom_fg, palette.bg_window),
                true,
                palette,
                cx.listener(|this, _, win, cx| this.reset_scale_only(win, cx)),
            ))
            .child(pin_step_button(
                SharedString::from(format!("{id_prefix}-zoom-in")),
                "+",
                can_zoom_in,
                palette,
                cx.listener(|this, _, win, cx| this.adjust_scale(1.0, win, cx)),
            ));

        let op_colors = if opacity_changed {
            (palette.accent_purple, palette.accent_purple_soft)
        } else {
            (palette.text_secondary, palette.bg_surface)
        };
        let reset_colors = if is_modified {
            (palette.accent_blue, palette.accent_blue_soft)
        } else {
            (palette.text_muted, palette.bg_surface)
        };

        let mut right_group = div()
            .flex()
            .items_center()
            .gap(px(4.0))
            .child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-opacity")),
                format!("{} {opacity_pct}%", t!("pin.opacity_short")),
                op_colors,
                false,
                palette,
                cx.listener(|this, _, _, cx| this.cycle_opacity(cx)),
            ))
            .child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-reset")),
                "1:1".to_owned(),
                reset_colors,
                true,
                palette,
                cx.listener(|this, _, win, cx| this.reset_view(win, cx)),
            ));

        if include_copy {
            right_group = right_group.child(pin_inline_pill(
                SharedString::from(format!("{id_prefix}-copy")),
                t!("pin.copy").into_owned(),
                (palette.accent_blue, palette.accent_blue_soft),
                false,
                palette,
                cx.listener(|this, _, _, cx| this.copy_primary_content(cx)),
            ));
        }

        div()
            .id(SharedString::from(format!("{id_prefix}-toolbar")))
            .occlude()
            .w_full()
            .h(px(PIN_NOTE_FOOTER_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(zoom_capsule)
            .child(right_group)
            .into_any_element()
    }

    fn render_image_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_zh = current_locale().to_ascii_lowercase().starts_with("zh");
        let scale_pct = (self.scale * 100.0).round() as u32;
        let opacity_pct = (self.opacity * 100.0).round() as u32;
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());
        let compact_bar = w < 268.0;
        let can_zoom_out = self.scale > PIN_SCALE_MIN + 0.001;
        let can_zoom_in = self.scale < PIN_SCALE_MAX - 0.001;
        let copy_label = t!("pin.copy");

        let (badge_label, badge_bg, badge_fg) = if let Some(msg) = &toast {
            (msg.clone(), palette.accent_green_soft, palette.accent_green)
        } else {
            let text = if is_zh {
                format!("置顶图片 · {scale_pct}%")
            } else {
                format!("Pinned Image · {scale_pct}%")
            };
            (text, palette.accent_blue_soft, palette.accent_blue)
        };

        let header = div()
            .w_full()
            .h(px(18.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(
                div()
                    .id("pin-img-header-badge")
                    .occlude()
                    .cursor_pointer()
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(badge_bg)
                    .hover(|s| s.bg(palette.bg_selected))
                    .text_size(px(8.5))
                    .line_height(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(badge_fg)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, win, cx| this.reset_scale_only(win, cx)))
                    .child(badge_label),
            )
            .child(
                div()
                    .id("pin-img-header-actions")
                    .occlude()
                    .flex()
                    .items_center()
                    .gap(px(3.0))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .id("pin-img-top-ocr")
                            .cursor_pointer()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .hover(|s| s.bg(palette.bg_surface))
                            .text_size(px(8.5))
                            .line_height(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.text_tertiary)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.toggle_sticker_ocr_overlay(cx);
                            }))
                            .child("OCR"),
                    )
                    .child(pin_close_button(
                        "pin-img-top-close",
                        17.0,
                        palette,
                        cx.listener(|this, _, win, cx| this.close_self(win, cx)),
                    )),
            );

        let media = if let Some(image) = &self.payload.image {
            img(image.clone().into_image_source())
                .size_full()
                .rounded(px(PIN_SLOT_RADIUS))
                .object_fit(ObjectFit::Contain)
                .into_any_element()
        } else {
            div()
                .text_size(px(9.5))
                .text_color(palette.text_tertiary)
                .child(if is_zh {
                    "双击关闭 · Ctrl+滚轮调透明".to_owned()
                } else {
                    t!("preview.image_loading").into_owned()
                })
                .into_any_element()
        };

        let mut slot = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded(px(PIN_SLOT_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_surface)
            .flex()
            .items_center()
            .justify_center()
            .child(media);

        if self.is_image_toolbar_visible() {
            let mut bar = div()
                .id("pin-image-hover-bar")
                .occlude()
                .px(px(6.0))
                .py(px(4.0))
                .rounded(px(999.0))
                .bg(palette.bg_window)
                .shadow(palette.popover_shadows())
                .flex()
                .items_center()
                .gap(px(4.0))
                .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    if this.toolbar_hovered != *hovered {
                        this.toolbar_hovered = *hovered;
                        cx.notify();
                    }
                }))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

            if let Some(msg) = toast {
                bar = bar.child(
                    div()
                        .px(px(8.0))
                        .py(px(2.0))
                        .rounded(px(999.0))
                        .bg(palette.accent_green_soft)
                        .text_size(px(10.0))
                        .line_height(px(13.0))
                        .font_weight(ui_weight_bold())
                        .text_color(palette.accent_green)
                        .child(msg),
                );
            } else {
                if !compact_bar {
                    let fg = if can_zoom_out {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    };
                    bar = bar.child(pin_action_chip(
                        "pin-img-zoom-out",
                        "−",
                        fg,
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| this.adjust_scale(-1.0, win, cx)),
                    ));
                }
                bar = bar.child(pin_action_chip(
                    "pin-img-zoom-reset",
                    &format!("{scale_pct}%"),
                    palette.text_primary,
                    true,
                    palette,
                    cx.listener(|this, _, win, cx| this.reset_view(win, cx)),
                ));
                if !compact_bar {
                    let fg = if can_zoom_in {
                        palette.text_primary
                    } else {
                        palette.text_muted
                    };
                    bar = bar.child(pin_action_chip(
                        "pin-img-zoom-in",
                        "+",
                        fg,
                        true,
                        palette,
                        cx.listener(|this, _, win, cx| this.adjust_scale(1.0, win, cx)),
                    ));
                }
                let opacity_color = if (self.opacity - 1.0).abs() > 0.001 {
                    palette.accent_purple
                } else {
                    palette.text_secondary
                };
                bar = bar
                    .child(pin_action_chip(
                        "pin-img-opacity",
                        &format!("{opacity_pct}%"),
                        opacity_color,
                        true,
                        palette,
                        cx.listener(|this, _, _, cx| this.cycle_opacity(cx)),
                    ))
                    .child(pin_action_chip(
                        "pin-act-ocr",
                        "OCR",
                        palette.accent_purple,
                        true,
                        palette,
                        cx.listener(|this, _, _, cx| {
                            this.toggle_sticker_ocr_overlay(cx);
                        }),
                    ))
                    .child(pin_action_chip(
                        "pin-act-copy",
                        copy_label.as_ref(),
                        palette.accent_blue,
                        false,
                        palette,
                        cx.listener(|this, _, _, cx| this.copy_primary_content(cx)),
                    ))
                    .child(pin_action_chip(
                        "pin-act-close",
                        "×",
                        palette.accent_red,
                        false,
                        palette,
                        cx.listener(|this, _, win, cx| this.close_self(win, cx)),
                    ));
            }

            slot = slot.child(
                div()
                    .absolute()
                    .bottom(px(8.0))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(bar),
            );
        }

        div()
            .id("pin-image-body")
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_window)
            .pt(px(PIN_NOTE_CARD_PAD_TOP))
            .px(px(PIN_NOTE_CARD_PAD_X))
            .pb(px(PIN_NOTE_CARD_PAD_BOTTOM))
            .flex()
            .flex_col()
            .gap(px(PIN_NOTE_GAP))
            .child(header)
            .child(slot)
            .into_any_element()
    }

    fn render_color_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let hex_raw = if self.payload.prepared.color_hex.is_empty() {
            self.payload.item.summary.preview_text.trim().to_owned()
        } else {
            self.payload.prepared.color_hex.clone()
        };
        let fmt = self
            .payload
            .prepared
            .color_formats
            .clone()
            .unwrap_or_else(|| compute_color_formats(&hex_raw));
        let swatch_bg = parse_hex_str_hsla(&fmt.hex).unwrap_or(palette.accent_blue);
        let swatch_fg = contrasting_fg_for_hex(&fmt.hex);
        let best_ratio = fmt.vs_white.max(fmt.vs_black);
        let grade = if best_ratio >= 7.0 {
            "AAA"
        } else if best_ratio >= 4.5 {
            "AA+"
        } else if best_ratio >= 3.0 {
            "AA"
        } else {
            "LOW"
        };
        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());
        let wcag_pill_text = toast.unwrap_or_else(|| format!("WCAG {grade} {best_ratio:.2}:1"));

        let hex_copy = fmt.hex.clone();
        let rgb_copy = fmt.rgb.clone();
        let rgb_display = format_compact_rgb_chip(&fmt.rgb);
        let (soft_hex, soft_bg, soft_fg) =
            derive_soft_tint_swatch(&fmt.hex, palette.is_dark, palette.accent_blue);
        let soft_copy = soft_hex.clone();

        let swatch_block = div()
            .flex_1()
            .min_h(px(82.0))
            .w_full()
            .rounded(px(PIN_SLOT_RADIUS))
            .bg(swatch_bg)
            .px(px(11.0))
            .py(px(9.0))
            .flex()
            .flex_col()
            .justify_between()
            .child(
                div()
                    .w_full()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(
                        div()
                            .px(px(6.0))
                            .py(px(2.0))
                            .rounded(px(5.0))
                            .bg(hsla(swatch_fg.h, swatch_fg.s, swatch_fg.l, 0.18))
                            .text_size(px(8.5))
                            .line_height(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(swatch_fg)
                            .child(wcag_pill_text),
                    )
                    .child(
                        div()
                            .id("pin-color-close")
                            .occlude()
                            .cursor_pointer()
                            .size(px(18.0))
                            .rounded(px(5.0))
                            .bg(hsla(swatch_fg.h, swatch_fg.s, swatch_fg.l, 0.16))
                            .hover(|s| s.bg(hsla(swatch_fg.h, swatch_fg.s, swatch_fg.l, 0.28)))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.0))
                            .text_color(swatch_fg)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|this, _, win, cx| this.close_self(win, cx)))
                            .child("×"),
                    ),
            )
            .child(
                div()
                    .id("pin-c-hex")
                    .occlude()
                    .cursor_pointer()
                    .font_family(mono_font_family())
                    .text_size(px((17.0 * self.scale.clamp(0.85, 1.35)).round()))
                    .line_height(px((21.0 * self.scale.clamp(0.85, 1.35)).round()))
                    .font_weight(FontWeight::BOLD)
                    .text_color(swatch_fg)
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_plain_snippet(hex_copy.clone(), cx)
                    }))
                    .child(fmt.hex),
            );

        let chips_row = div()
            .id("pin-color-chips-row")
            .occlude()
            .w_full()
            .h(px(20.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("pin-c-rgb")
                    .cursor_pointer()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .bg(palette.bg_surface)
                    .hover(|s| s.bg(palette.bg_control_secondary))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(mono_font_family())
                    .text_size(px(8.5))
                    .line_height(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_primary)
                    .truncate()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_plain_snippet(rgb_copy.clone(), cx)
                    }))
                    .child(rgb_display),
            )
            .child(
                div()
                    .id("pin-c-soft-tint")
                    .cursor_pointer()
                    .flex_shrink_0()
                    .h_full()
                    .px(px(7.0))
                    .rounded(px(6.0))
                    .bg(soft_bg)
                    .hover(|s| s.opacity(0.88))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(mono_font_family())
                    .text_size(px(8.5))
                    .line_height(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(soft_fg)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.copy_plain_snippet(soft_copy.clone(), cx)
                    }))
                    .child(soft_hex),
            );

        div()
            .id("pin-color-body")
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_window)
            .p(px(8.0))
            .flex()
            .flex_col()
            .gap(px(PIN_NOTE_GAP))
            .child(swatch_block)
            .child(chips_row)
            .child(self.render_footer_toolbar("pin-color", false, palette, cx))
            .into_any_element()
    }

    fn render_note_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> AnyElement {
        let is_zh = current_locale().to_ascii_lowercase().starts_with("zh");
        let summary = &self.payload.item.summary;
        let is_code_like = matches!(
            summary.subtype,
            SmartSubtype::Code | SmartSubtype::Json | SmartSubtype::Jwt
        );
        let is_mono_subtype = is_code_like || summary.subtype == SmartSubtype::Url;

        let default_badge = if !summary.alias.trim().is_empty() {
            summary.alias.trim().to_owned()
        } else if is_code_like {
            let lang_tag = match summary.subtype {
                SmartSubtype::Json => "JSON".to_owned(),
                SmartSubtype::Jwt => "JWT".to_owned(),
                _ => summary
                    .detected_lang
                    .as_deref()
                    .map(format_language_badge_name)
                    .unwrap_or_else(|| "Code".to_owned()),
            };
            if is_zh {
                format!("代码便签 · {lang_tag}")
            } else {
                format!("Code Note · {lang_tag}")
            }
        } else if let Some(app) = &summary.source_app_name {
            format!("{app} · {}", t!("pin.note_tag"))
        } else {
            t!("pin.note_title").into_owned()
        };

        let toast = self.copied_feedback.as_ref().map(|(m, _)| m.clone());
        let (badge_text, badge_bg, badge_fg) = if let Some(msg) = toast {
            (msg, palette.accent_green_soft, palette.accent_green)
        } else if is_code_like {
            (
                default_badge,
                palette.accent_purple_soft,
                palette.accent_purple,
            )
        } else {
            (default_badge, palette.accent_blue_soft, palette.accent_blue)
        };

        let (font_px, line_px) = compute_note_typography(self.scale);
        let has_selection = self
            .note_textarea
            .as_ref()
            .is_some_and(|ta| selected_textarea_snippet(ta, cx).is_some());
        let copy_text = if has_selection {
            t!("pin.copy_selected")
        } else {
            t!("pin.copy")
        };

        let badge_el = div()
            .max_w(px((w - 86.0).max(96.0)))
            .px(px(6.0))
            .py(px(2.0))
            .rounded(px(5.0))
            .bg(badge_bg)
            .text_size(px(8.5))
            .line_height(px(12.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(badge_fg)
            .truncate()
            .child(badge_text);

        let actions = div()
            .id("pin-note-header-actions")
            .occlude()
            .flex()
            .items_center()
            .gap(px(4.0))
            .flex_shrink_0()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .id("pin-note-copy")
                    .cursor_pointer()
                    .px(px(6.5))
                    .py(px(2.0))
                    .rounded(px(5.0))
                    .bg(palette.bg_window)
                    .hover(|s| s.bg(palette.bg_surface))
                    .text_size(px(8.5))
                    .line_height(px(12.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.text_secondary)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_primary_content(cx)))
                    .child(copy_text.into_owned()),
            )
            .child(pin_close_button(
                "pin-note-close",
                18.0,
                palette,
                cx.listener(|this, _, win, cx| this.close_self(win, cx)),
            ));

        let header = div()
            .w_full()
            .h(px(PIN_NOTE_HEADER_H))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(badge_el)
            .child(actions);

        let show_highlighted_code = summary.kind != ClipKind::Files
            && is_code_like
            && !self.code_selecting
            && !self.payload.prepared.code_visible.is_empty()
            && !self.payload.prepared.code_tokens.is_empty();

        let well: AnyElement = if summary.kind == ClipKind::Files {
            let entries =
                self.payload
                    .prepared
                    .file_entries
                    .iter()
                    .take(24)
                    .map(|(path, exists)| {
                        let fg = if *exists {
                            palette.text_primary
                        } else {
                            palette.text_muted
                        };
                        div()
                            .w_full()
                            .px(px(8.0))
                            .py(px(4.0))
                            .rounded(px(6.0))
                            .bg(palette.bg_window)
                            .font_family(mono_font_family())
                            .text_size(px(10.0))
                            .line_height(px(14.0))
                            .text_color(fg)
                            .truncate()
                            .child(path.clone())
                    });
            let inner = div()
                .w_full()
                .px(px(PIN_NOTE_WELL_PAD_X))
                .pt(px(PIN_NOTE_WELL_PAD_TOP))
                .pb(px(PIN_NOTE_WELL_PAD_BOTTOM))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .children(entries);
            div()
                .id("pin-note-scroll")
                .occlude()
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded(px(PIN_SLOT_RADIUS))
                .bg(palette.bg_surface)
                .overflow_y_scroll()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(inner)
                .into_any_element()
        } else if show_highlighted_code {
            let code_vis = self.payload.prepared.code_visible.clone();
            let code_hl = tokens_to_highlights(&self.payload.prepared.code_tokens, palette);
            div()
                .id("pin-note-scroll")
                .occlude()
                .cursor_text()
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded(px(PIN_SLOT_RADIUS))
                .bg(palette.bg_surface)
                .px(px(PIN_NOTE_WELL_PAD_X))
                .pt(px(PIN_NOTE_WELL_PAD_TOP))
                .pb(px(PIN_NOTE_WELL_PAD_BOTTOM))
                .overflow_y_scroll()
                .font_family(mono_font_family())
                .text_size(px(font_px))
                .line_height(px(line_px))
                .text_color(palette.text_primary)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.code_selecting = true;
                        if let Some(ref textarea) = this.note_textarea {
                            let focus = textarea.read(cx).focus_handle(cx);
                            focus_raw_handle(&focus, window, cx);
                        }
                        cx.notify();
                    }),
                )
                .child(StyledText::new(code_vis).with_highlights(code_hl))
                .into_any_element()
        } else {
            let use_mono = is_mono_subtype && !self.payload.prepared.code_visible.is_empty();
            let (box_id, font_family) = if use_mono {
                ("pin-note-code-selectable", mono_font_family())
            } else {
                ("pin-note-plain-selectable", ui_font_family())
            };
            let weak_copy = cx.weak_entity();
            let Some(ref textarea) = self.note_textarea else {
                return div().into_any_element();
            };
            let body_el = render_selectable_text_box(
                box_id,
                textarea,
                SelectableTextSpec {
                    font_px,
                    line_px,
                    font_family: font_family.into(),
                    text_color: palette.text_primary,
                    primary_modifier_is_command: primary_modifier_is_command(),
                },
                Rc::new(move |sel, cx| {
                    let _ = weak_copy.update(cx, |this, cx| this.copy_plain_snippet(sel, cx));
                }),
            );
            div()
                .id("pin-note-scroll")
                .occlude()
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded(px(PIN_SLOT_RADIUS))
                .bg(palette.bg_surface)
                .px(px(PIN_NOTE_WELL_PAD_X))
                .pt(px(PIN_NOTE_WELL_PAD_TOP))
                .pb(px(PIN_NOTE_WELL_PAD_BOTTOM))
                .overflow_hidden()
                .child(body_el)
                .into_any_element()
        };

        div()
            .id("pin-note-body")
            .w(px(w))
            .h(px(h))
            .rounded(px(PIN_CARD_RADIUS))
            .overflow_hidden()
            .bg(palette.bg_window)
            .pt(px(PIN_NOTE_CARD_PAD_TOP))
            .px(px(PIN_NOTE_CARD_PAD_X))
            .pb(px(PIN_NOTE_CARD_PAD_BOTTOM))
            .flex()
            .flex_col()
            .gap(px(PIN_NOTE_GAP))
            .child(header)
            .child(well)
            .child(self.render_footer_toolbar("pin-note", false, palette, cx))
            .into_any_element()
    }
}

impl Render for PinStickerView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let style = pin_window_style_spec();
        let (w, h) = self.visual_size();
        let kind = self.payload.item.summary.kind;
        let subtype = self.payload.item.summary.subtype;
        let is_frameless = self.payload.mode == PinStickerMode::FramelessCapture;
        let card: AnyElement = if is_frameless {
            self.render_frameless_capture_sticker(w, h, &palette)
        } else if kind == ClipKind::Image {
            self.render_image_sticker(w, h, &palette, cx)
        } else if matches!(kind, ClipKind::Text | ClipKind::RichText)
            && subtype == SmartSubtype::Color
        {
            self.render_color_sticker(w, h, &palette, cx)
        } else {
            self.render_note_sticker(w, h, &palette, cx)
        };
        let card_radius = if is_frameless { 0.0 } else { style.card_radius };

        let mut shell = div()
            .id("pin-sticker-shell")
            .relative()
            .w(px(w))
            .h(px(h))
            .rounded(px(card_radius))
            .shadow(pin_sticker_shadows(palette.is_dark))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if this.card_hovered != *hovered {
                    this.card_hovered = *hovered;
                    cx.notify();
                }
            }))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::handle_card_mouse_down))
            .on_mouse_move(cx.listener(Self::handle_card_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::handle_card_mouse_up))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(Self::handle_card_right_click),
            )
            .on_scroll(cx.listener(Self::handle_scroll_wheel))
            .child(
                div()
                    .size_full()
                    .rounded(px(card_radius))
                    .overflow_hidden()
                    .opacity(self.opacity)
                    .child(card),
            );
        if self.editing_annotations {
            if let Some(text_box) = self.render_sticker_text_input_box(&palette, cx) {
                shell = shell.child(text_box);
            }
            shell = shell.child(self.render_annotation_toolbar(w, &palette, cx));
        }
        if self.ocr_overlay.active {
            shell = shell.child(self.render_sticker_ocr_overlay(w, h, &palette, cx));
        }
        if let Some((mx, my)) = self.context_menu_pos {
            shell = shell.child(self.render_context_menu(mx, my, w, h, &palette, cx));
        }
        if style.uses_native_drag_control_area
            && !self.editing_annotations
            && !self.ocr_overlay.active
        {
            shell = shell.window_control_area(WindowControlArea::Drag);
        }

        div()
            .id(SharedString::from(format!(
                "pin-sticker-host-{}",
                self.payload.sticker_id
            )))
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .size_full()
            .p(px(style.outer_margin))
            .bg(gpui_kit::transparent_black())
            .font_family(ui_font_family())
            .child(shell)
    }
}

impl PinStickerView {
    /// Renders the live IME-capable virtual text box while editing a text annotation on a sticker.
    fn render_sticker_text_input_box(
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
        let font_px = (font_size * scale_y).clamp(10.0, 48.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let box_w = (draw_w * 0.72).clamp(112.0, draw_w.max(112.0));
        let box_y = (rel_oy + pos.y * scale_y - 3.0)
            .clamp(rel_oy, (rel_oy + draw_h - (line_px + 12.0)).max(rel_oy));
        let box_bg = if color == AnnotationColor::WHITE {
            hsla(0.0, 0.0, 0.06, 0.42)
        } else {
            hsla(0.0, 0.0, 1.0, 0.24)
        };
        let text_ink = gpui_kit::rgb(color.to_hex_u32());
        let val = input.read(cx).value();
        let (computed_w, text_h, _) =
            crate::shell::screenshot::actions::compute_virtual_text_box_metrics(
                &val,
                font_px,
                line_px,
                box_w.min(112.0),
                box_w,
                4.0,
            );
        let eff_box_w = computed_w.max(box_w.min(112.0)).min(draw_w.max(112.0));
        let box_x = (rel_ox + pos.x * scale_x - 4.0)
            .clamp(rel_ox, (rel_ox + draw_w - eff_box_w).max(rel_ox));
        Some(
            div()
                .id("pin-sticker-text-input-box")
                .occlude()
                .absolute()
                .left(px(box_x))
                .top(px(box_y))
                .w(px(eff_box_w))
                .p(px(4.0))
                .rounded(px(5.0))
                .bg(box_bg)
                .border_1()
                .border_color(palette.accent_blue)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .child(cbx_ui_primitives::textarea_shield(
                    "pin-sticker-text-input-shield",
                    gpui_kit::component::input::Textarea::new(input)
                        .appearance(false)
                        .bordered(false)
                        .h(px(text_h))
                        .p_0()
                        .font_family(ui_font_family())
                        .text_size(px(font_px))
                        .line_height(px(line_px))
                        .text_color(text_ink)
                        .into_any_element(),
                ))
                .into_any_element(),
        )
    }

    /// Renders a pure borderless 1:1 image capture sticker with zero title bar or frame chrome.
    fn render_frameless_capture_sticker(
        &self,
        w: f32,
        h: f32,
        palette: &ThemePalette,
    ) -> AnyElement {
        let mut root = div().relative().w(px(w)).h(px(h)).bg(palette.bg_window);

        if let Some(ref image) = self.payload.image {
            root = root.child(
                img(image.clone().into_image_source())
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            );
        }
        if self.click_through {
            root = root.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .right(px(6.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(palette.bg_window)
                    .border_1()
                    .border_color(palette.divider_subtle)
                    .text_size(px(9.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_purple)
                    .child(t!("pin.ghost_badge").into_owned()),
            );
        }
        if let Some((ref msg, _)) = self.copied_feedback {
            root = root.child(
                div()
                    .absolute()
                    .top(px(6.0))
                    .left(px(6.0))
                    .px(px(7.0))
                    .py(px(2.5))
                    .rounded(px(5.0))
                    .bg(palette.bg_window)
                    .border_1()
                    .border_color(palette.divider_subtle)
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(palette.accent_green)
                    .child(msg.clone()),
            );
        }
        root.into_any_element()
    }

    /// Renders the compact inline annotation toolbar when `Space` enters sticker edit mode.
    fn render_annotation_toolbar(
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
                                cbx_platform_shared::prewarm_cjk_fallback_font();
                            })
                            .detach();
                    }
                    this.annotations.set_tool(next);
                    cx.notify();
                    cx.stop_propagation();
                }))
                .child(label)
        };

        let size_badge = if self.annotations.tool == AnnotationTool::Text {
            format!("{}pt", self.annotations.font_size.round() as u32)
        } else {
            format!("{}px", self.annotations.stroke_width.round() as u32)
        };

        let mut bar = div()
            .id("pin-annotation-toolbar")
            .occlude()
            .absolute()
            .left(px(6.0))
            .bottom(px(6.0))
            .max_w(px((card_w - 12.0).max(120.0)))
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

        for (idx, color) in AnnotationColor::PALETTE.iter().copied().enumerate() {
            let is_cur = self.annotations.color == color;
            bar = bar.child(
                div()
                    .id(SharedString::from(format!("pin-ann-color-{idx}")))
                    .occlude()
                    .cursor_pointer()
                    .size(px(11.0))
                    .rounded(px(999.0))
                    .bg(gpui_kit::rgb(color.to_hex_u32()))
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
                                crate::focus_driver::focus_textarea(input, None, win, cx);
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
                .text_color(gpui_kit::rgb(0xFFFFFF))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(|this, _, win, cx| {
                    this.commit_annotations_and_copy(win, cx);
                    cx.stop_propagation();
                }))
                .child("↵"),
        )
        .into_any_element()
    }
}

fn format_compact_rgb_chip(raw_rgb: &str) -> String {
    let trimmed = raw_rgb.trim();
    if trimmed.len() > 4
        && trimmed[..4].eq_ignore_ascii_case("rgb(")
        && let Some(inner) = trimmed[4..].strip_suffix(')')
    {
        let compact: String = inner.chars().filter(|c| !c.is_whitespace()).collect();
        return format!("RGB {compact}");
    }
    format!("RGB {trimmed}")
}

fn format_language_badge_name(raw_lang: &str) -> String {
    match raw_lang.trim().to_ascii_lowercase().as_str() {
        "rs" | "rust" => "Rust".to_owned(),
        "ts" | "typescript" => "TypeScript".to_owned(),
        "tsx" => "TSX".to_owned(),
        "js" | "javascript" => "JavaScript".to_owned(),
        "jsx" => "JSX".to_owned(),
        "py" | "python" => "Python".to_owned(),
        "go" | "golang" => "Go".to_owned(),
        "json" => "JSON".to_owned(),
        "toml" => "TOML".to_owned(),
        "yaml" | "yml" => "YAML".to_owned(),
        "sql" => "SQL".to_owned(),
        "html" => "HTML".to_owned(),
        "css" => "CSS".to_owned(),
        "sh" | "bash" | "shell" => "Shell".to_owned(),
        "ps1" | "powershell" => "PowerShell".to_owned(),
        "c" => "C".to_owned(),
        "cpp" | "c++" => "C++".to_owned(),
        "cs" | "csharp" => "C#".to_owned(),
        "java" => "Java".to_owned(),
        "kt" | "kotlin" => "Kotlin".to_owned(),
        "swift" => "Swift".to_owned(),
        other => {
            let mut chars = other.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                None => "Code".to_owned(),
            }
        }
    }
}

fn pin_inline_pill(
    id: SharedString,
    label: String,
    colors: (Hsla, Hsla),
    mono: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .h(px(19.0))
        .px(px(6.5))
        .rounded(px(5.0))
        .bg(colors.1)
        .hover(|s| s.bg(palette.bg_control_secondary))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(9.0))
        .line_height(px(12.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.0)
        .when(mono, |d| d.font_family(mono_font_family()))
        .on_click(on_click)
        .child(label)
        .into_any_element()
}

fn pin_action_chip(
    id: &'static str,
    label: &str,
    color: Hsla,
    mono: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .cursor_pointer()
        .px(px(7.0))
        .py(px(2.5))
        .rounded(px(999.0))
        .bg(palette.bg_surface)
        .hover(|s| s.bg(palette.bg_control_secondary))
        .text_size(px(9.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::BOLD)
        .text_color(color)
        .when(mono, |d| d.font_family(mono_font_family()))
        .on_click(on_click)
        .child(label.to_owned())
        .into_any_element()
}

fn pin_close_button(
    id: &'static str,
    size_px: f32,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .occlude()
        .cursor_pointer()
        .size(px(size_px))
        .rounded(px(5.0))
        .bg(palette.bg_surface)
        .hover(|s| s.bg(palette.accent_red_soft).text_color(palette.accent_red))
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(11.0))
        .text_color(palette.text_tertiary)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(on_click)
        .child("×")
        .into_any_element()
}

fn pin_step_button(
    id: SharedString,
    label: &'static str,
    enabled: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let fg = if enabled {
        palette.text_primary
    } else {
        palette.text_muted
    };
    let mut el = div()
        .id(id)
        .size(px(19.0))
        .rounded(px(5.0))
        .bg(palette.bg_window)
        .flex()
        .items_center()
        .justify_center()
        .font_family(mono_font_family())
        .text_size(px(10.5))
        .line_height(px(12.0))
        .font_weight(FontWeight::BOLD)
        .text_color(fg);
    if enabled {
        el = el
            .cursor_pointer()
            .hover(|s| s.bg(palette.bg_control_secondary))
            .on_click(on_click);
    }
    el.child(label).into_any_element()
}
