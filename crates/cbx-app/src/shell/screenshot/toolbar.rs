//! Single-row horizontal screenshot action toolbar and contextual tool property sub-bar.
//!
//! Main row strictly follows the ordered horizontal layout:
//! Shape (Rect/Ellipse), Arrow (Regular/Tapered/Tapered numbered), Pencil, Highlighter, Mosaic (Mosaic/Gaussian
//! Blur), Text, Eraser, Separator `|`, Undo, Redo, Cancel, Pin, Save, Copy.

use cbx_model::{AnnotationColor, AnnotationTool, ScreenshotAction, SelectionRect};
use cbx_ui_primitives::{
    AppIcon, COMPACT_TOOLTIP_SHOW_DELAY, KitIcon, ThemePalette, app_icon, build_compact_tooltip,
    kit_icon, mono_font_family, ui_font_family,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    AnyElement, App, ClickEvent, Context, FontWeight, Hsla, MouseButton, SharedString, Window, div,
    px, rgb,
};

use crate::platform_bridge::primary_modifier_is_command;
use crate::shell::screenshot::actions::compute_toolbar_position;
use crate::shell::screenshot::overlay_view::{
    ArrowSubTool, MosaicSubTool, ScreenshotOverlayView, ShapeSubTool,
};
use crate::t;

/// Estimated logical dimensions of the single-row main toolbar used for screen-edge clamping.
pub(super) const TOOLBAR_ESTIMATED_W: f32 = 464.0;
pub(super) const TOOLBAR_ESTIMATED_H: f32 = 38.0;
const SUBBAR_ESTIMATED_H: f32 = 32.0;
const SUBBAR_GAP: f32 = 5.0;

/// Ordered debug selectors of every item in the single-row screenshot toolbar, from left to right.
#[cfg(test)]
pub(crate) const ORDERED_TOOLBAR_SELECTORS: [&str; 15] = [
    "ss-tool-shape",
    "ss-tool-arrow",
    "ss-tool-pencil",
    "ss-tool-highlighter",
    "ss-tool-mosaic",
    "ss-tool-text",
    "ss-tool-eraser",
    "ss-toolbar-sep",
    "ss-btn-undo",
    "ss-btn-redo",
    "ss-btn-cancel",
    "ss-btn-ocr",
    "ss-btn-pin",
    "ss-btn-save",
    "ss-btn-copy",
];

fn attach_toolbar_tooltip<E: StatefulInteractiveElement>(
    el: E,
    label: String,
    shortcut: Option<&'static str>,
    palette: &ThemePalette,
) -> E {
    let tip_label: SharedString = label.into();
    let tip_shortcut: Option<SharedString> = shortcut.map(SharedString::from);
    let tip_palette = palette.clone();
    el.tooltip_show_delay(COMPACT_TOOLTIP_SHOW_DELAY)
        .tooltip(move |_, cx| {
            build_compact_tooltip(
                tip_label.clone(),
                tip_shortcut.clone(),
                1.0,
                tip_palette.clone(),
                cx,
            )
        })
}

struct ToolbarBtnSpec<'a> {
    id: &'static str,
    tooltip: String,
    shortcut: Option<&'static str>,
    bg: Hsla,
    hover_bg: Hsla,
    disabled: bool,
    palette: &'a ThemePalette,
}

fn toolbar_icon_btn(
    spec: ToolbarBtnSpec<'_>,
    icon: AnyElement,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let id = spec.id;
    let disabled = spec.disabled;
    let hover_bg = spec.hover_bg;
    let base = div()
        .id(SharedString::from(id))
        .debug_selector(move || id.to_owned())
        .occlude()
        .size(px(28.0))
        .rounded(px(6.0))
        .bg(spec.bg)
        .flex()
        .items_center()
        .justify_center()
        .when(!disabled, |d| {
            d.cursor_pointer().hover(move |s| s.bg(hover_bg))
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, win, cx| {
            if !disabled {
                on_click(ev, win, cx);
            }
            cx.stop_propagation();
        })
        .child(icon);
    attach_toolbar_tooltip(base, spec.tooltip, spec.shortcut, spec.palette).into_any_element()
}

fn subbar_mode_chip(
    id: &'static str,
    label: String,
    icon: AnyElement,
    active: bool,
    palette: &ThemePalette,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let bg = if active {
        palette.accent_blue_soft
    } else {
        palette.bg_surface
    };
    let fg = if active {
        palette.accent_blue
    } else {
        palette.text_secondary
    };
    div()
        .id(SharedString::from(id))
        .debug_selector(move || id.to_owned())
        .occlude()
        .cursor_pointer()
        .h(px(22.0))
        .px(px(7.0))
        .rounded(px(5.0))
        .bg(bg)
        .hover(|s| s.bg(palette.bg_control_secondary))
        .flex()
        .items_center()
        .gap(px(4.0))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, win, cx| {
            on_click(ev, win, cx);
            cx.stop_propagation();
        })
        .child(icon)
        .child(
            div()
                .font_family(ui_font_family())
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(fg)
                .whitespace_nowrap()
                .child(label),
        )
        .into_any_element()
}

pub(super) fn estimate_subbar_width(effective_tool: AnnotationTool) -> f32 {
    match effective_tool {
        AnnotationTool::Arrow | AnnotationTool::NumberedArrow => 580.0,
        AnnotationTool::Rect | AnnotationTool::Ellipse => 520.0,
        AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur => 340.0,
        AnnotationTool::Pen | AnnotationTool::Highlighter | AnnotationTool::CounterBubble => 410.0,
        AnnotationTool::Text => 260.0,
        AnnotationTool::Eraser => 96.0,
        _ => TOOLBAR_ESTIMATED_W,
    }
}

pub(super) fn compute_subbar_x(main_x: f32, subbar_w: f32, disp_w: f32) -> f32 {
    let margin = 8.0;
    main_x.clamp(margin, (disp_w - subbar_w - margin).max(margin))
}

impl ScreenshotOverlayView {
    pub(super) fn render_toolbar(
        &self,
        selection: SelectionRect,
        disp_w: f32,
        disp_h: f32,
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
        let is_cmd = primary_modifier_is_command();
        let undo_hint = if is_cmd { "⌘Z" } else { "Ctrl+Z" };
        let redo_hint = if is_cmd { "⇧⌘Z" } else { "Ctrl+Shift+Z" };
        let save_hint = if is_cmd { "⌘S" } else { "Ctrl+S" };
        let copy_hint = if is_cmd { "↵ / ⌘C" } else { "↵ / Ctrl+C" };

        let active_tool = self.annotations.tool;
        let shape_active = matches!(active_tool, AnnotationTool::Rect | AnnotationTool::Ellipse);
        let arrow_active = matches!(
            active_tool,
            AnnotationTool::Arrow | AnnotationTool::NumberedArrow
        );
        let pencil_active = active_tool == AnnotationTool::Pen;
        let highlighter_active = active_tool == AnnotationTool::Highlighter;
        let mosaic_active = matches!(
            active_tool,
            AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur
        );
        let text_active = active_tool == AnnotationTool::Text;
        let eraser_active = active_tool == AnnotationTool::Eraser;

        let tool_style = |active: bool| -> (Hsla, Hsla, Hsla) {
            if active {
                (
                    palette.accent_blue_soft,
                    palette.accent_blue_soft,
                    palette.accent_blue,
                )
            } else {
                (
                    gpui_kit::transparent_black(),
                    palette.bg_surface,
                    palette.text_primary,
                )
            }
        };

        let (shape_bg, shape_hover, shape_fg) = tool_style(shape_active);
        let shape_icon = match self.shape_mode {
            ShapeSubTool::Rect => app_icon(AppIcon::SsRect, 14.0, shape_fg),
            ShapeSubTool::Ellipse => app_icon(AppIcon::SsEllipse, 14.0, shape_fg),
        };

        let (arrow_bg, arrow_hover, arrow_fg) = tool_style(arrow_active);
        let arrow_icon = match self.arrow_mode {
            ArrowSubTool::Regular => app_icon(AppIcon::SsArrow, 14.0, arrow_fg),
            ArrowSubTool::Tapered => app_icon(AppIcon::SsTaperedArrow, 14.0, arrow_fg),
            ArrowSubTool::TaperedNumbered => {
                app_icon(AppIcon::SsTaperedNumberedArrow, 14.0, arrow_fg)
            }
        };

        let (pen_bg, pen_hover, pen_fg) = tool_style(pencil_active);
        let (hi_bg, hi_hover, hi_fg) = tool_style(highlighter_active);

        let (mosaic_bg, mosaic_hover, mosaic_fg) = tool_style(mosaic_active);
        let mosaic_icon = match self.mosaic_mode {
            MosaicSubTool::Brush | MosaicSubTool::Mosaic => {
                app_icon(AppIcon::SsMosaic, 14.0, mosaic_fg)
            }
            MosaicSubTool::GaussianBlur => app_icon(AppIcon::SsBlur, 14.0, mosaic_fg),
        };

        let (text_bg, text_hover, text_fg) = tool_style(text_active);
        let (eraser_bg, eraser_hover, eraser_fg) = tool_style(eraser_active);

        let can_undo = self.annotations.can_undo();
        let can_redo = self.annotations.can_redo();
        let undo_fg = if can_undo {
            palette.text_primary
        } else {
            palette.text_muted
        };
        let redo_fg = if can_redo {
            palette.text_primary
        } else {
            palette.text_muted
        };

        let main_row = div()
            .id("screenshot-action-toolbar")
            .debug_selector(|| "screenshot-action-toolbar".to_owned())
            .occlude()
            .cursor_default()
            .px(px(6.0))
            .py(px(5.0))
            .rounded(px(9.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(palette.popover_shadows())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(3.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            // 1. 形状（矩形 / 椭圆）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-shape",
                    tooltip: t!("screenshot.toolbar.shape").into_owned(),
                    shortcut: Some("1"),
                    bg: shape_bg,
                    hover_bg: shape_hover,
                    disabled: false,
                    palette,
                },
                shape_icon,
                cx.listener(|this, _, win, cx| this.toggle_shape_tool(win, cx)),
            ))
            // 2. 箭头（普通 / 渐宽 / 渐宽带序号）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-arrow",
                    tooltip: t!("screenshot.toolbar.arrow").into_owned(),
                    shortcut: Some("2"),
                    bg: arrow_bg,
                    hover_bg: arrow_hover,
                    disabled: false,
                    palette,
                },
                arrow_icon,
                cx.listener(|this, _, win, cx| this.toggle_arrow_tool(win, cx)),
            ))
            // 3. 铅笔（自由绘制）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-pencil",
                    tooltip: t!("screenshot.toolbar.pencil").into_owned(),
                    shortcut: Some("3"),
                    bg: pen_bg,
                    hover_bg: pen_hover,
                    disabled: false,
                    palette,
                },
                kit_icon(KitIcon::Pencil, 14.0, pen_fg),
                cx.listener(|this, _, win, cx| this.toggle_tool(AnnotationTool::Pen, win, cx)),
            ))
            // 4. 马克笔（荧光笔）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-highlighter",
                    tooltip: t!("screenshot.toolbar.highlighter").into_owned(),
                    shortcut: Some("4"),
                    bg: hi_bg,
                    hover_bg: hi_hover,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::SsHighlighter, 14.0, hi_fg),
                cx.listener(|this, _, win, cx| {
                    this.toggle_tool(AnnotationTool::Highlighter, win, cx)
                }),
            ))
            // 5. 马赛克（可切高斯模糊）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-mosaic",
                    tooltip: t!("screenshot.toolbar.mosaic").into_owned(),
                    shortcut: Some("5"),
                    bg: mosaic_bg,
                    hover_bg: mosaic_hover,
                    disabled: false,
                    palette,
                },
                mosaic_icon,
                cx.listener(|this, _, win, cx| this.toggle_mosaic_tool(win, cx)),
            ))
            // 6. 文字
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-text",
                    tooltip: t!("screenshot.toolbar.text").into_owned(),
                    shortcut: Some("6"),
                    bg: text_bg,
                    hover_bg: text_hover,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::Text, 14.0, text_fg),
                cx.listener(|this, _, win, cx| this.toggle_tool(AnnotationTool::Text, win, cx)),
            ))
            // 7. 橡皮擦
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-tool-eraser",
                    tooltip: t!("screenshot.toolbar.eraser").into_owned(),
                    shortcut: Some("7"),
                    bg: eraser_bg,
                    hover_bg: eraser_hover,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::SsEraser, 14.0, eraser_fg),
                cx.listener(|this, _, win, cx| this.toggle_tool(AnnotationTool::Eraser, win, cx)),
            ))
            // | （分隔符）
            .child(
                div()
                    .id("ss-toolbar-sep")
                    .debug_selector(|| "ss-toolbar-sep".to_owned())
                    .w(px(1.0))
                    .h(px(16.0))
                    .mx(px(3.0))
                    .bg(palette.divider_subtle),
            )
            // 8. 撤销
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-undo",
                    tooltip: t!("screenshot.toolbar.undo").into_owned(),
                    shortcut: Some(undo_hint),
                    bg: gpui_kit::transparent_black(),
                    hover_bg: palette.bg_surface,
                    disabled: !can_undo,
                    palette,
                },
                app_icon(AppIcon::SsUndo, 14.0, undo_fg),
                cx.listener(|this, _, win, cx| this.trigger_undo(win, cx)),
            ))
            // 9. 重做
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-redo",
                    tooltip: t!("screenshot.toolbar.redo").into_owned(),
                    shortcut: Some(redo_hint),
                    bg: gpui_kit::transparent_black(),
                    hover_bg: palette.bg_surface,
                    disabled: !can_redo,
                    palette,
                },
                app_icon(AppIcon::SsRedo, 14.0, redo_fg),
                cx.listener(|this, _, win, cx| this.trigger_redo(win, cx)),
            ))
            // 10. 取消（关闭截图）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-cancel",
                    tooltip: t!("screenshot.toolbar.cancel").into_owned(),
                    shortcut: Some("Esc"),
                    bg: gpui_kit::transparent_black(),
                    hover_bg: palette.accent_red_soft,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::Close, 13.0, palette.accent_red),
                cx.listener(|this, _, win, cx| this.trigger_cancel(win, cx)),
            ))
            // 11. 提取文字
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-ocr",
                    tooltip: t!("screenshot.toolbar.ocr").into_owned(),
                    shortcut: Some("O"),
                    bg: if self.ocr_panel.is_open() {
                        palette.accent_blue_soft
                    } else {
                        gpui_kit::transparent_black()
                    },
                    hover_bg: palette.bg_surface,
                    disabled: false,
                    palette,
                },
                kit_icon(
                    KitIcon::ScanText,
                    14.0,
                    if self.ocr_panel.is_open() {
                        palette.accent_blue
                    } else {
                        palette.text_primary
                    },
                ),
                cx.listener(|this, _, win, cx| this.start_inline_ocr(win, cx)),
            ))
            // 12. 置顶贴图（贴到屏幕）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-pin",
                    tooltip: t!("screenshot.toolbar.pin").into_owned(),
                    shortcut: Some("T"),
                    bg: gpui_kit::transparent_black(),
                    hover_bg: palette.bg_surface,
                    disabled: false,
                    palette,
                },
                kit_icon(KitIcon::Pin, 14.0, palette.text_primary),
                cx.listener(|this, _, win, cx| this.trigger_commit(ScreenshotAction::Pin, win, cx)),
            ))
            // 13. 保存（保存到文件）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-save",
                    tooltip: t!("screenshot.toolbar.save").into_owned(),
                    shortcut: Some(save_hint),
                    bg: gpui_kit::transparent_black(),
                    hover_bg: palette.bg_surface,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::SsSave, 14.0, palette.text_primary),
                cx.listener(|this, _, win, cx| {
                    this.trigger_commit(ScreenshotAction::Save, win, cx)
                }),
            ))
            // 14. 复制（复制到剪贴板）
            .child(toolbar_icon_btn(
                ToolbarBtnSpec {
                    id: "ss-btn-copy",
                    tooltip: t!("screenshot.toolbar.copy").into_owned(),
                    shortcut: Some(copy_hint),
                    bg: palette.accent_blue,
                    hover_bg: palette.accent_blue,
                    disabled: false,
                    palette,
                },
                app_icon(AppIcon::Copy, 14.0, rgb(0xFFFFFF).into()),
                cx.listener(|this, _, win, cx| {
                    this.trigger_commit(ScreenshotAction::Copy, win, cx)
                }),
            ));

        let subbar = self.render_tool_subbar(palette, cx);
        let subbar_below =
            ty + TOOLBAR_ESTIMATED_H + SUBBAR_GAP + SUBBAR_ESTIMATED_H + 8.0 <= disp_h;
        let sub_y = if subbar_below {
            ty + TOOLBAR_ESTIMATED_H + SUBBAR_GAP
        } else {
            (ty - SUBBAR_ESTIMATED_H - SUBBAR_GAP).max(8.0)
        };
        let effective_tool = (active_tool == AnnotationTool::Select)
            .then(|| self.annotations.selected_item_tool())
            .flatten()
            .unwrap_or(active_tool);
        let sub_x = compute_subbar_x(tx, estimate_subbar_width(effective_tool), disp_w);

        let mut stack = div()
            .absolute()
            .inset_0()
            .child(div().absolute().left(px(tx)).top(px(ty)).child(main_row));
        if let Some(sub) = subbar {
            stack = stack.child(div().absolute().left(px(sub_x)).top(px(sub_y)).child(sub));
        }
        stack.into_any_element()
    }

    fn render_tool_subbar(
        &self,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        let tool = self.annotations.tool;
        let in_select = tool == AnnotationTool::Select;
        let selected_tool = in_select
            .then(|| self.annotations.selected_item_tool())
            .flatten();
        let effective_tool = selected_tool.unwrap_or(tool);
        let show_colors = matches!(
            effective_tool,
            AnnotationTool::Rect
                | AnnotationTool::Ellipse
                | AnnotationTool::Arrow
                | AnnotationTool::NumberedArrow
                | AnnotationTool::Pen
                | AnnotationTool::Highlighter
                | AnnotationTool::Text
                | AnnotationTool::CounterBubble
        );
        let show_shape_switch = matches!(
            effective_tool,
            AnnotationTool::Rect | AnnotationTool::Ellipse
        );
        let show_arrow_switch = matches!(
            effective_tool,
            AnnotationTool::Arrow | AnnotationTool::NumberedArrow
        );
        let show_mosaic_switch = matches!(
            effective_tool,
            AnnotationTool::MosaicBrush | AnnotationTool::Mosaic | AnnotationTool::Blur
        );
        let show_eraser = tool == AnnotationTool::Eraser;
        let show_glow = matches!(
            effective_tool,
            AnnotationTool::Rect
                | AnnotationTool::Ellipse
                | AnnotationTool::Arrow
                | AnnotationTool::NumberedArrow
                | AnnotationTool::Pen
                | AnnotationTool::Highlighter
                | AnnotationTool::CounterBubble
        );
        let active_color = if in_select {
            self.annotations
                .selected_item_color()
                .unwrap_or(self.annotations.color)
        } else {
            self.annotations.color
        };
        let (glow_on, active_glow_override) = if in_select {
            match self.annotations.selected_item_glow() {
                Some(Some(g)) => (true, Some(g)),
                Some(None) => (false, None),
                None => (
                    self.annotations.glow_enabled,
                    self.annotations.glow_color_override,
                ),
            }
        } else {
            (
                self.annotations.glow_enabled,
                self.annotations.glow_color_override,
            )
        };

        if !show_colors && !show_mosaic_switch && !show_eraser {
            return None;
        }

        let mut row = div()
            .id("screenshot-tool-subbar")
            .debug_selector(|| "screenshot-tool-subbar".to_owned())
            .occlude()
            .cursor_default()
            .px(px(7.0))
            .py(px(4.0))
            .rounded(px(8.0))
            .bg(palette.bg_window)
            .border_1()
            .border_color(palette.divider_subtle)
            .shadow(palette.popover_shadows())
            .flex()
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation());

        if show_shape_switch {
            let is_rect = effective_tool == AnnotationTool::Rect;
            let rect_fg = if is_rect {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            let oval_fg = if !is_rect {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            row = row
                .child(subbar_mode_chip(
                    "ss-sub-rect",
                    t!("screenshot.toolbar.shape_rect").into_owned(),
                    app_icon(AppIcon::SsRect, 12.0, rect_fg),
                    is_rect,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_shape_mode(ShapeSubTool::Rect, win, cx)
                    }),
                ))
                .child(subbar_mode_chip(
                    "ss-sub-ellipse",
                    t!("screenshot.toolbar.shape_ellipse").into_owned(),
                    app_icon(AppIcon::SsEllipse, 12.0, oval_fg),
                    !is_rect,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_shape_mode(ShapeSubTool::Ellipse, win, cx)
                    }),
                ))
                .child(div().w(px(1.0)).h(px(14.0)).bg(palette.divider_subtle));
        }

        if show_arrow_switch {
            let active_arrow_mode = match self.annotations.selected_arrow_style() {
                Some((false, false)) => ArrowSubTool::Regular,
                Some((true, false)) => ArrowSubTool::Tapered,
                Some((_, true)) => ArrowSubTool::TaperedNumbered,
                None => self.arrow_mode,
            };
            let is_regular = active_arrow_mode == ArrowSubTool::Regular;
            let is_tapered = active_arrow_mode == ArrowSubTool::Tapered;
            let is_numbered = active_arrow_mode == ArrowSubTool::TaperedNumbered;
            let regular_fg = if is_regular {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            let tapered_fg = if is_tapered {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            let numbered_fg = if is_numbered {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            row = row
                .child(subbar_mode_chip(
                    "ss-sub-arrow-regular",
                    t!("screenshot.toolbar.arrow_regular").into_owned(),
                    app_icon(AppIcon::SsArrow, 12.0, regular_fg),
                    is_regular,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_arrow_mode(ArrowSubTool::Regular, win, cx)
                    }),
                ))
                .child(subbar_mode_chip(
                    "ss-sub-arrow-tapered",
                    t!("screenshot.toolbar.arrow_tapered").into_owned(),
                    app_icon(AppIcon::SsTaperedArrow, 12.0, tapered_fg),
                    is_tapered,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_arrow_mode(ArrowSubTool::Tapered, win, cx)
                    }),
                ))
                .child(subbar_mode_chip(
                    "ss-sub-arrow-numbered",
                    t!("screenshot.toolbar.arrow_tapered_numbered").into_owned(),
                    app_icon(AppIcon::SsTaperedNumberedArrow, 12.0, numbered_fg),
                    is_numbered,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_arrow_mode(ArrowSubTool::TaperedNumbered, win, cx)
                    }),
                ))
                .child(div().w(px(1.0)).h(px(14.0)).bg(palette.divider_subtle));
        }

        if show_mosaic_switch {
            let is_brush = effective_tool == AnnotationTool::MosaicBrush;
            let is_mosaic = effective_tool == AnnotationTool::Mosaic;
            let is_blur = effective_tool == AnnotationTool::Blur;
            let brush_fg = if is_brush {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            let mosaic_fg = if is_mosaic {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            let blur_fg = if is_blur {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            row = row
                .child(subbar_mode_chip(
                    "ss-sub-mosaic-brush",
                    t!("screenshot.toolbar.mosaic_brush").into_owned(),
                    kit_icon(KitIcon::Pencil, 12.0, brush_fg),
                    is_brush,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_mosaic_mode(MosaicSubTool::Brush, win, cx)
                    }),
                ))
                .child(subbar_mode_chip(
                    "ss-sub-mosaic-pixel",
                    t!("screenshot.toolbar.mosaic_pixel").into_owned(),
                    app_icon(AppIcon::SsMosaic, 12.0, mosaic_fg),
                    is_mosaic,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_mosaic_mode(MosaicSubTool::Mosaic, win, cx)
                    }),
                ))
                .child(subbar_mode_chip(
                    "ss-sub-mosaic-blur",
                    t!("screenshot.toolbar.mosaic_blur").into_owned(),
                    app_icon(AppIcon::SsBlur, 12.0, blur_fg),
                    is_blur,
                    palette,
                    cx.listener(|this, _, win, cx| {
                        this.select_mosaic_mode(MosaicSubTool::GaussianBlur, win, cx)
                    }),
                ))
                .child(div().w(px(1.0)).h(px(14.0)).bg(palette.divider_subtle));
        }

        if show_colors {
            for (idx, color) in AnnotationColor::PALETTE.iter().copied().enumerate() {
                let is_cur = active_color == color;
                row = row.child(
                    div()
                        .id(SharedString::from(format!("ss-color-{idx}")))
                        .debug_selector(move || format!("ss-color-{idx}"))
                        .occlude()
                        .cursor_pointer()
                        .size(px(18.0))
                        .rounded(px(999.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_surface))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, win, cx| {
                            this.select_annotation_color(color, win, cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            div()
                                .size(px(14.0))
                                .rounded(px(999.0))
                                .bg(rgb(color.to_hex_u32()))
                                .border_1()
                                .border_color(if is_cur {
                                    palette.accent_blue
                                } else {
                                    palette.divider_subtle
                                }),
                        ),
                );
            }
            row = row.child(div().w(px(1.0)).h(px(14.0)).bg(palette.divider_subtle));
        }

        if show_glow {
            let glow_toggle_bg = if glow_on {
                palette.accent_blue_soft
            } else {
                palette.bg_surface
            };
            let glow_toggle_fg = if glow_on {
                palette.accent_blue
            } else {
                palette.text_secondary
            };
            row = row.child(
                div()
                    .id("ss-glow-toggle")
                    .debug_selector(|| "ss-glow-toggle".to_owned())
                    .occlude()
                    .cursor_pointer()
                    .h(px(20.0))
                    .px(px(6.0))
                    .rounded(px(5.0))
                    .bg(glow_toggle_bg)
                    .hover(|s| s.bg(palette.bg_control_secondary))
                    .flex()
                    .items_center()
                    .justify_center()
                    .font_family(ui_font_family())
                    .text_size(px(10.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(glow_toggle_fg)
                    .whitespace_nowrap()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(|this, _, win, cx| {
                        this.toggle_glow_enabled(win, cx);
                        cx.stop_propagation();
                    }))
                    .child(t!("screenshot.toolbar.glow_label").into_owned()),
            );
            for (idx, gcolor) in AnnotationColor::GLOW_PALETTE.iter().copied().enumerate() {
                let is_cur = glow_on && active_glow_override == Some(gcolor);
                row = row.child(
                    div()
                        .id(SharedString::from(format!("ss-glow-color-{idx}")))
                        .debug_selector(move || format!("ss-glow-color-{idx}"))
                        .occlude()
                        .cursor_pointer()
                        .size(px(16.0))
                        .rounded(px(999.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .hover(|s| s.bg(palette.bg_surface))
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(move |this, _, win, cx| {
                            this.select_glow_color(Some(gcolor), win, cx);
                            cx.stop_propagation();
                        }))
                        .child(
                            div()
                                .size(px(12.0))
                                .rounded(px(999.0))
                                .bg(rgb(gcolor.to_hex_u32()))
                                .border_1()
                                .border_color(if is_cur {
                                    palette.text_primary
                                } else {
                                    palette.divider_subtle
                                }),
                        ),
                );
            }
            row = row.child(div().w(px(1.0)).h(px(14.0)).bg(palette.divider_subtle));
        }

        let size_label = if effective_tool == AnnotationTool::Text {
            let active_fs = self
                .annotations
                .selected_item_font_size()
                .unwrap_or(self.annotations.font_size);
            format!("{}pt", (active_fs / self.safe_scale()).round() as u32)
        } else {
            let active_sw = self
                .annotations
                .selected_item_stroke_width()
                .unwrap_or(self.annotations.stroke_width);
            format!("{}px", active_sw.round() as u32)
        };
        row = row.child(
            div()
                .flex()
                .items_center()
                .gap(px(2.0))
                .child(
                    div()
                        .id("ss-size-dec")
                        .debug_selector(|| "ss-size-dec".to_owned())
                        .occlude()
                        .cursor_pointer()
                        .size(px(18.0))
                        .rounded(px(4.0))
                        .bg(palette.bg_surface)
                        .hover(|s| s.bg(palette.bg_control_secondary))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_primary)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, win, cx| {
                            this.step_tool_size(-1.0, win, cx);
                            cx.stop_propagation();
                        }))
                        .child("−"),
                )
                .child(
                    div()
                        .px(px(5.0))
                        .font_family(mono_font_family())
                        .text_size(px(10.0))
                        .text_color(palette.text_secondary)
                        .child(size_label),
                )
                .child(
                    div()
                        .id("ss-size-inc")
                        .debug_selector(|| "ss-size-inc".to_owned())
                        .occlude()
                        .cursor_pointer()
                        .size(px(18.0))
                        .rounded(px(4.0))
                        .bg(palette.bg_surface)
                        .hover(|s| s.bg(palette.bg_control_secondary))
                        .flex()
                        .items_center()
                        .justify_center()
                        .font_family(mono_font_family())
                        .text_size(px(11.0))
                        .text_color(palette.text_primary)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, win, cx| {
                            this.step_tool_size(1.0, win, cx);
                            cx.stop_propagation();
                        }))
                        .child("+"),
                ),
        );

        Some(row.into_any_element())
    }
}
