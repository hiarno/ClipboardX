//! Independent transient borderless context menu popup for pinned desktop stickers
//! ([`PinStickerView`]), preventing tiny stickers from clipping the menu or bubbling scroll events
//! into sticker zoom.

use std::rc::Rc;

use cbx_model::{ClipKind, LayoutSpec, WindowRole};
use cbx_ui_primitives::ThemePalette;
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, AnyWindowHandle, App, AppContext, Bounds, ClickEvent, Context, FocusHandle,
    Focusable, KeyDownEvent, MouseButton, Render, Subscription, Window, WindowBounds, WindowKind,
    WindowOptions, div, point, px, size,
};

use crate::focus_driver::focus_raw_handle;
use crate::platform_bridge::{
    apply_borderless_window_chrome, mount_borderless_window_root, resolve_window_role_app_id,
    window_shadow_margin,
};
use crate::shell::pin_sticker::{PinStickerMode, PinStickerView, pin_sticker_shadows};
use crate::t;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StickerMenuCommand {
    Copy,
    Ocr,
    Annotate,
    SavePng,
    Rotate,
    FlipH,
    FlipV,
    ToggleMode,
    ToggleClickThrough,
    Reset,
    HideAll,
    CloseSelf,
    CloseAll,
}

struct StickerMenuRow {
    id: &'static str,
    label: String,
    command: StickerMenuCommand,
    danger: bool,
}

type MenuCommandCallback = Rc<dyn Fn(StickerMenuCommand, &mut App)>;
type MenuDismissCallback = Rc<dyn Fn(&mut App)>;

struct StickerMenuSpec {
    rows: Vec<StickerMenuRow>,
    palette: ThemePalette,
    shadow_margin: f32,
    width: f32,
    on_command: MenuCommandCallback,
    on_dismiss: MenuDismissCallback,
}

struct StickerContextMenuView {
    rows: Vec<StickerMenuRow>,
    palette: ThemePalette,
    shadow_margin: f32,
    width: f32,
    focus_handle: FocusHandle,
    on_command: MenuCommandCallback,
    on_dismiss: MenuDismissCallback,
    _activation_sub: Subscription,
}

impl Focusable for StickerContextMenuView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl StickerContextMenuView {
    fn new(spec: StickerMenuSpec, window: &mut Window, cx: &mut Context<'_, Self>) -> Self {
        let StickerMenuSpec {
            rows,
            palette,
            shadow_margin,
            width,
            on_command,
            on_dismiss,
        } = spec;
        let focus_handle = cx.focus_handle();
        focus_raw_handle(&focus_handle, window, cx);
        let dismiss_cb = Rc::clone(&on_dismiss);
        let activation_sub = cx.observe_window_activation(window, move |_, window, cx| {
            if !window.is_window_active() {
                dismiss_cb(cx);
                window.remove_window();
            }
        });
        Self {
            rows,
            palette,
            shadow_margin,
            width,
            focus_handle,
            on_command,
            on_dismiss,
            _activation_sub: activation_sub,
        }
    }

    fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if ev.keystroke.key.as_str() == "escape" {
            let dismiss = Rc::clone(&self.on_dismiss);
            dismiss(cx);
            window.remove_window();
            cx.stop_propagation();
        }
    }
}

impl Render for StickerContextMenuView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<'_, Self>) -> impl IntoElement {
        let palette = self.palette.clone();
        let mut menu = div()
            .id("pin-sticker-context-menu")
            .occlude()
            .w(px(self.width))
            .p(px(5.0))
            .rounded(px(9.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(pin_sticker_shadows(palette.is_dark))
            .flex()
            .flex_col()
            .gap(px(1.0))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());

        for row in &self.rows {
            let cmd = row.command;
            let on_command = Rc::clone(&self.on_command);
            let on_dismiss = Rc::clone(&self.on_dismiss);
            menu = menu.child(pin_menu_row(
                row.id,
                row.label.clone(),
                &palette,
                row.danger,
                move |_, window, cx| {
                    on_dismiss(cx);
                    on_command(cmd, cx);
                    window.remove_window();
                },
            ));
        }

        div()
            .id("pin-sticker-context-menu-host")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::handle_key_down))
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .size_full()
            .p(px(self.shadow_margin))
            .bg(gpui_kit::transparent_black())
            .child(menu)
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
        .h(px(24.0))
        .px(px(8.0))
        .rounded(px(5.0))
        .flex()
        .items_center()
        .text_size(px(11.0))
        .whitespace_nowrap()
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

impl PinStickerView {
    /// Toggles an image sticker between pure borderless 1:1 pixel mode (`FramelessCapture`)
    /// and the framed card mode (`Card`) with header badge and floating hover toolbar.
    pub(super) fn toggle_frameless_mode(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image || self.editing_annotations {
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
            .notify_ui(crate::runtime::UiEvent::WorkerToggleAllStickersHidden);
    }

    pub(super) fn close_context_menu(&mut self, cx: &mut App) {
        self.context_menu_gen = self.context_menu_gen.wrapping_add(1);
        if let Some(handle) = self.context_menu_window.take() {
            let _ = handle.update(cx, |_, window, _| {
                window.remove_window();
            });
        }
    }

    fn build_context_menu_rows(&self) -> Vec<StickerMenuRow> {
        let is_image = self.payload.item.summary.kind == ClipKind::Image;
        let mut rows = vec![StickerMenuRow {
            id: "pin-ctx-copy",
            label: t!("pin.ctx_copy").into_owned(),
            command: StickerMenuCommand::Copy,
            danger: false,
        }];
        if is_image {
            let mode_label = if self.payload.mode == PinStickerMode::FramelessCapture {
                t!("pin.ctx_mode_card").into_owned()
            } else {
                t!("pin.ctx_mode_frameless").into_owned()
            };
            rows.extend([
                StickerMenuRow {
                    id: "pin-ctx-ocr",
                    label: t!("pin.ctx_ocr").into_owned(),
                    command: StickerMenuCommand::Ocr,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-annotate",
                    label: t!("pin.ctx_annotate").into_owned(),
                    command: StickerMenuCommand::Annotate,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-save-png",
                    label: t!("pin.ctx_save_png").into_owned(),
                    command: StickerMenuCommand::SavePng,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-rotate",
                    label: t!("pin.ctx_rotate").into_owned(),
                    command: StickerMenuCommand::Rotate,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-flip-h",
                    label: t!("pin.ctx_flip_h").into_owned(),
                    command: StickerMenuCommand::FlipH,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-flip-v",
                    label: t!("pin.ctx_flip_v").into_owned(),
                    command: StickerMenuCommand::FlipV,
                    danger: false,
                },
                StickerMenuRow {
                    id: "pin-ctx-toggle-mode",
                    label: mode_label,
                    command: StickerMenuCommand::ToggleMode,
                    danger: false,
                },
            ]);
        }
        let ghost_label = if self.click_through {
            t!("pin.ctx_click_through_off").into_owned()
        } else {
            t!("pin.ctx_click_through").into_owned()
        };
        rows.extend([
            StickerMenuRow {
                id: "pin-ctx-ghost",
                label: ghost_label,
                command: StickerMenuCommand::ToggleClickThrough,
                danger: false,
            },
            StickerMenuRow {
                id: "pin-ctx-reset",
                label: t!("pin.ctx_reset").into_owned(),
                command: StickerMenuCommand::Reset,
                danger: false,
            },
            StickerMenuRow {
                id: "pin-ctx-hide-all",
                label: t!("pin.ctx_hide_all").into_owned(),
                command: StickerMenuCommand::HideAll,
                danger: false,
            },
            StickerMenuRow {
                id: "pin-ctx-close",
                label: t!("pin.ctx_close_this").into_owned(),
                command: StickerMenuCommand::CloseSelf,
                danger: false,
            },
            StickerMenuRow {
                id: "pin-ctx-close-all",
                label: t!("pin.ctx_close_all").into_owned(),
                command: StickerMenuCommand::CloseAll,
                danger: true,
            },
        ]);
        rows
    }

    fn execute_menu_command(
        &mut self,
        cmd: StickerMenuCommand,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        match cmd {
            StickerMenuCommand::Copy => self.copy_primary_content(cx),
            StickerMenuCommand::Ocr => self.toggle_sticker_ocr_overlay(window, cx),
            StickerMenuCommand::Annotate => self.enter_or_toggle_annotation_editor(window, cx),
            StickerMenuCommand::SavePng => self.save_png_to_disk(cx),
            StickerMenuCommand::Rotate => self.rotate_90_cw(window, cx),
            StickerMenuCommand::FlipH => self.toggle_flip_h(window, cx),
            StickerMenuCommand::FlipV => self.toggle_flip_v(window, cx),
            StickerMenuCommand::ToggleMode => self.toggle_frameless_mode(window, cx),
            StickerMenuCommand::ToggleClickThrough => {
                self.set_click_through(!self.click_through, cx);
            }
            StickerMenuCommand::Reset => self.reset_view(window, cx),
            StickerMenuCommand::HideAll => self.toggle_hide_all_stickers(cx),
            StickerMenuCommand::CloseSelf => self.close_self(window, cx),
            StickerMenuCommand::CloseAll => self.close_all_stickers(cx),
        }
    }

    /// Opens an independent borderless popup window hosting this sticker's context menu,
    /// positioned at `(local_x, local_y)` inside the sticker window and clamped to the display.
    pub(super) fn open_context_menu_popup(
        &mut self,
        local_x: f32,
        local_y: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        self.close_context_menu(cx);
        let rows = self.build_context_menu_rows();
        let row_count = rows.len() as f32;
        let menu_w = 204.0_f32;
        let menu_h = row_count * 24.0 + (row_count - 1.0).max(0.0) + 10.0;
        let margin = window_shadow_margin().min(10.0);
        let total_w = menu_w + margin * 2.0;
        let total_h = menu_h + margin * 2.0;

        let win_bounds = window.bounds();
        let mut desired_x = f32::from(win_bounds.origin.x) + local_x - margin;
        let mut desired_y = f32::from(win_bounds.origin.y) + local_y - margin;
        if let Some(disp) = window.display(cx) {
            let vb = disp.visible_bounds();
            let dl = f32::from(vb.origin.x);
            let dt = f32::from(vb.origin.y);
            let dr = dl + f32::from(vb.size.width);
            let db = dt + f32::from(vb.size.height);
            desired_x = desired_x.clamp(dl, (dr - total_w).max(dl));
            desired_y = desired_y.clamp(dt, (db - total_h).max(dt));
        }

        let bounds = WindowBounds::Windowed(Bounds::new(
            point(px(desired_x), px(desired_y)),
            size(px(total_w), px(total_h)),
        ));
        let compositor = cx.compositor_name();
        let options = apply_borderless_window_chrome(
            WindowOptions {
                window_bounds: Some(bounds),
                display_id: window.display(cx).map(|d| d.id()),
                app_id: resolve_window_role_app_id(compositor, WindowRole::ContextPopup),
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            compositor,
        );

        let palette = self.palette.clone();
        let sticker_handle = window.window_handle();
        let weak_sticker = cx.weak_entity();
        let weak_dismiss = cx.weak_entity();
        let on_command: MenuCommandCallback = Rc::new(move |cmd, cx| {
            let _ = sticker_handle.update(cx, |_, win, cx| {
                let _ = weak_sticker.update(cx, |this, cx| {
                    this.execute_menu_command(cmd, win, cx);
                });
            });
        });
        let on_dismiss: MenuDismissCallback = Rc::new(move |cx| {
            let _ = weak_dismiss.update(cx, |this, _| {
                this.context_menu_window = None;
            });
        });

        self.context_menu_gen = self.context_menu_gen.wrapping_add(1);
        let menu_gen = self.context_menu_gen;
        let open_task = cx.open_window(options, move |popup_win, cx| {
            let view = cx.new(|cx| {
                StickerContextMenuView::new(
                    StickerMenuSpec {
                        rows,
                        palette,
                        shadow_margin: margin,
                        width: menu_w,
                        on_command,
                        on_dismiss,
                    },
                    popup_win,
                    cx,
                )
            });
            mount_borderless_window_root(view, LayoutSpec::POPOVER_RADIUS, popup_win, cx)
        });
        let weak_store = cx.weak_entity();
        cx.spawn(async move |_this, cx| {
            if let Ok(handle) = open_task.await {
                let any: AnyWindowHandle = handle.into();
                let stored = matches!(
                    weak_store.update(cx, |this, _| {
                        if this.context_menu_gen != menu_gen {
                            return false;
                        }
                        this.context_menu_window = Some(any);
                        true
                    }),
                    Ok(true)
                );
                if !stored {
                    let _ = any.update(cx, |_, win, _| win.remove_window());
                }
            }
        })
        .detach();
    }
}
