//! Off-UI-thread screenshot capture post-processing (BGRA crop, PNG encode, clipboard/history
//! write, OCR recognition, atomic disk save, and pin-sticker handoff) plus pure overlay geometry
//! and loupe sampling helpers.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{SystemTime, UNIX_EPOCH};

use cbx_model::{
    AnnotationItem, AnnotationTool, CapturedClipboardEvent, CapturedDisplayFrame, ClipboardPayload,
    ResizeHandle, RgbColor, ScreenPixelGrid, ScreenRect, SelectionRect,
};
use cbx_platform_shared::annotation_raster::composite_annotations_onto_bgra;
use cbx_platform_shared::ocr_preprocess::{OcrPreprocessTransform, preprocess_bgra_for_ocr};
use cbx_platform_shared::screenshot_ops::{crop_bgra_region, encode_bgra_to_png_bytes};
use gpui_kit::{AnyElement, App, CursorStyle, IntoElement, Styled, div, hsla, px};

use crate::runtime::worker_supervisor::spawn_tracked_task;
use crate::runtime::{AppRuntime, UiEvent};
use crate::shell::ShellController;

/// Encoded PNG output produced from cropping a [`CapturedDisplayFrame`] selection.
#[derive(Debug, Clone)]
pub(crate) struct CroppedPngResult {
    pub(crate) png_bytes: Vec<u8>,
    pub(crate) width: u32,
    pub(crate) height: u32,
}

/// Crops `selection` (in virtual desktop physical coordinates) from `frame`, composites
/// `annotations` off-screen onto the BGRA buffer, and encodes PNG bytes.
pub(crate) fn crop_and_encode_selection(
    frame: &CapturedDisplayFrame,
    selection: SelectionRect,
    annotations: &[AnnotationItem],
) -> Result<CroppedPngResult, String> {
    let local_rect = SelectionRect::new(
        selection.x.saturating_sub(frame.bounds.0),
        selection.y.saturating_sub(frame.bounds.1),
        selection.width,
        selection.height,
    );
    let (width, height, bgra) = crop_bgra_region(frame, local_rect)
        .ok_or_else(|| "screenshot selection outside display frame".to_owned())?;
    let composited = composite_annotations_onto_bgra(width, height, &bgra, annotations);
    let png_bytes =
        encode_bgra_to_png_bytes(width, height, &composited).map_err(|err| err.to_string())?;
    Ok(CroppedPngResult {
        png_bytes,
        width,
        height,
    })
}

/// Preprocessed PNG output paired with the exact inverse coordinate transform back to `selection`.
#[derive(Debug, Clone)]
pub(crate) struct PreparedOcrSelection {
    pub(crate) png_bytes: Vec<u8>,
    pub(crate) transform: OcrPreprocessTransform,
}

/// Crops `selection`, composites `annotations`, and runs adaptive OCR preprocessing (bicubic
/// upscaling for small/non-Retina regions + edge-sampled border padding).
pub(crate) fn crop_and_preprocess_for_ocr(
    frame: &CapturedDisplayFrame,
    selection: SelectionRect,
    annotations: &[AnnotationItem],
) -> Result<PreparedOcrSelection, String> {
    let local_rect = SelectionRect::new(
        selection.x.saturating_sub(frame.bounds.0),
        selection.y.saturating_sub(frame.bounds.1),
        selection.width,
        selection.height,
    );
    let (width, height, bgra) = crop_bgra_region(frame, local_rect)
        .ok_or_else(|| "screenshot selection outside display frame".to_owned())?;
    let composited = composite_annotations_onto_bgra(width, height, &bgra, annotations);
    let prepared = preprocess_bgra_for_ocr(width, height, &composited, frame.scale_factor)
        .map_err(|err| err.to_string())?;
    Ok(PreparedOcrSelection {
        png_bytes: prepared.png_bytes,
        transform: prepared.transform,
    })
}

/// Crops `local_phys_rect` out of a tightly packed top-down 32-bit BGRA slice without requiring
/// an owned `CapturedDisplayFrame` copy.
pub(crate) fn crop_bgra_from_slice(
    width_px: u32,
    height_px: u32,
    bgra_bytes: &[u8],
    local_phys_rect: SelectionRect,
) -> Option<(u32, u32, Vec<u8>)> {
    if width_px == 0 || height_px == 0 || local_phys_rect.is_empty() {
        return None;
    }
    let fw = i64::from(width_px);
    let fh = i64::from(height_px);
    let sl = i64::from(local_phys_rect.x);
    let st = i64::from(local_phys_rect.y);
    let sr = sl.checked_add(i64::from(local_phys_rect.width))?;
    let sb = st.checked_add(i64::from(local_phys_rect.height))?;
    let cl = sl.max(0);
    let ct = st.max(0);
    let cr = sr.min(fw);
    let cb = sb.min(fh);
    if cr <= cl || cb <= ct {
        return None;
    }
    let out_w_u32 = u32::try_from(cr - cl).ok()?;
    let out_h_u32 = u32::try_from(cb - ct).ok()?;
    let out_w = usize::try_from(out_w_u32).ok()?;
    let out_h = usize::try_from(out_h_u32).ok()?;
    let src_stride = usize::try_from(width_px).ok()?.checked_mul(4)?;
    let dst_row_bytes = out_w.checked_mul(4)?;
    let out_total_bytes = dst_row_bytes.checked_mul(out_h)?;
    let start_col_bytes = usize::try_from(cl).ok()?.checked_mul(4)?;
    let start_row = usize::try_from(ct).ok()?;

    let mut cropped = Vec::with_capacity(out_total_bytes);
    for row_idx in 0..out_h {
        let src_row = start_row.checked_add(row_idx)?;
        let row_offset = src_row
            .checked_mul(src_stride)?
            .checked_add(start_col_bytes)?;
        let row_end = row_offset.checked_add(dst_row_bytes)?;
        let slice = bgra_bytes.get(row_offset..row_end)?;
        cropped.extend_from_slice(slice);
    }
    Some((out_w_u32, out_h_u32, cropped))
}

/// Samples a `(2 * radius + 1)` square pixel grid around `(local_x, local_y)` directly from a
/// read-only BGRA8888 slice (zero framebuffer cloning).
pub(crate) fn sample_loupe_grid_from_slice(
    width_px: u32,
    height_px: u32,
    scale_factor: f32,
    bgra_bytes: &[u8],
    local_x: f32,
    local_y: f32,
    radius: u32,
) -> Option<(ScreenPixelGrid, RgbColor)> {
    if width_px == 0 || height_px == 0 {
        return None;
    }
    let scale = if scale_factor.is_finite() && scale_factor > 0.25 {
        scale_factor
    } else {
        1.0
    };
    let cx = (local_x * scale).round() as i32;
    let cy = (local_y * scale).round() as i32;
    let max_x = width_px.saturating_sub(1) as i32;
    let max_y = height_px.saturating_sub(1) as i32;
    let r_usize = radius as usize;
    let side = r_usize.saturating_mul(2).saturating_add(1);
    let mut pixels = Vec::with_capacity(side.saturating_mul(side));
    let mut center_color = RgbColor::new(0, 0, 0);

    for dy in -(radius as i32)..=(radius as i32) {
        let py = cy.saturating_add(dy).clamp(0, max_y) as usize;
        for dx in -(radius as i32)..=(radius as i32) {
            let px = cx.saturating_add(dx).clamp(0, max_x) as usize;
            let idx = py
                .saturating_mul(width_px as usize)
                .saturating_add(px)
                .saturating_mul(4);
            let color = match bgra_bytes.get(idx..idx.saturating_add(3)) {
                Some([b, g, r]) => RgbColor::new(*r, *g, *b),
                _ => RgbColor::new(0, 0, 0),
            };
            if dx == 0 && dy == 0 {
                center_color = color;
            }
            pixels.push(color);
        }
    }

    let grid = ScreenPixelGrid::new(cx, cy, radius, pixels)?;
    Some((grid, center_color))
}

/// Formats `color` as `#RRGGBB` or `rgb(R, G, B)` according to `rgb_mode`.
pub(crate) fn format_color_copy_text(color: RgbColor, rgb_mode: bool) -> String {
    if rgb_mode {
        format!("rgb({}, {}, {})", color.r, color.g, color.b)
    } else {
        color.to_hex_uppercase()
    }
}

/// Snapshot of overlay interaction state used to pick the matching mouse cursor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScreenshotCursorContext {
    pub editing_text: bool,
    pub dragging_text_box: bool,
    pub tool: AnnotationTool,
    pub hovered_handle: Option<ResizeHandle>,
    pub dragging_handle: Option<ResizeHandle>,
    pub dragging_move: bool,
    pub dragging_new: bool,
    pub annotating_active: bool,
    pub hovering_annotation: bool,
    pub hovering_selected_annotation: bool,
    pub hovering_inside_selection: bool,
    pub hovering_arrow_endpoint: bool,
    pub hovered_annotation_rect_handle: Option<ResizeHandle>,
}

/// Maps a selection resize handle to the matching directional resize cursor.
pub(crate) const fn resize_handle_cursor(handle: ResizeHandle) -> CursorStyle {
    match handle {
        ResizeHandle::TopLeft | ResizeHandle::BottomRight => CursorStyle::ResizeUpLeftDownRight,
        ResizeHandle::TopRight | ResizeHandle::BottomLeft => CursorStyle::ResizeUpRightDownLeft,
        ResizeHandle::Top | ResizeHandle::Bottom => CursorStyle::ResizeUpDown,
        ResizeHandle::Left | ResizeHandle::Right => CursorStyle::ResizeLeftRight,
    }
}

/// Resolves the overlay canvas cursor from the current tool, drag, hover, and text-edit state.
pub(crate) fn resolve_screenshot_cursor(ctx: ScreenshotCursorContext) -> CursorStyle {
    if ctx.dragging_text_box {
        return CursorStyle::ClosedHand;
    }
    if ctx.editing_text {
        return CursorStyle::IBeam;
    }
    if let Some(handle) = ctx.dragging_handle {
        return resize_handle_cursor(handle);
    }
    if ctx.dragging_move || ctx.annotating_active {
        return CursorStyle::ClosedHand;
    }
    if ctx.dragging_new {
        return CursorStyle::Crosshair;
    }
    if let Some(handle) = ctx.hovered_handle {
        return resize_handle_cursor(handle);
    }
    if let Some(handle) = ctx.hovered_annotation_rect_handle {
        return resize_handle_cursor(handle);
    }
    if ctx.hovering_arrow_endpoint {
        return CursorStyle::PointingHand;
    }
    match ctx.tool {
        AnnotationTool::Text => CursorStyle::IBeam,
        AnnotationTool::Eraser => CursorStyle::PointingHand,
        AnnotationTool::Select => {
            if ctx.hovering_annotation || ctx.hovering_inside_selection {
                CursorStyle::OpenHand
            } else {
                CursorStyle::Crosshair
            }
        }
        AnnotationTool::Rect
        | AnnotationTool::Ellipse
        | AnnotationTool::Arrow
        | AnnotationTool::NumberedArrow
        | AnnotationTool::Mosaic
        | AnnotationTool::Blur
        | AnnotationTool::Spotlight
            if ctx.hovering_selected_annotation =>
        {
            CursorStyle::OpenHand
        }
        _ => CursorStyle::Crosshair,
    }
}

/// Hit-tests the 8 resize handles around `selection` in physical virtual-desktop coordinates.
pub(crate) fn hit_test_resize_handle(
    selection: SelectionRect,
    pos: (i32, i32),
    hit_radius: i32,
) -> Option<ResizeHandle> {
    let left = selection.x;
    let top = selection.y;
    let right = selection.right();
    let bottom = selection.bottom();
    let mid_x = left.saturating_add(right.saturating_sub(left) / 2);
    let mid_y = top.saturating_add(bottom.saturating_sub(top) / 2);
    let candidates = [
        (ResizeHandle::TopLeft, (left, top)),
        (ResizeHandle::TopRight, (right, top)),
        (ResizeHandle::BottomRight, (right, bottom)),
        (ResizeHandle::BottomLeft, (left, bottom)),
        (ResizeHandle::Top, (mid_x, top)),
        (ResizeHandle::Right, (right, mid_y)),
        (ResizeHandle::Bottom, (mid_x, bottom)),
        (ResizeHandle::Left, (left, mid_y)),
    ];
    let r = hit_radius.max(1);
    for (handle, (hx, hy)) in candidates {
        if (pos.0.saturating_sub(hx)).abs() <= r && (pos.1.saturating_sub(hy)).abs() <= r {
            return Some(handle);
        }
    }
    None
}

/// Computes local logical `(x, y)` origin for the floating color loupe card beside `(lx, ly)`,
/// flipping to the opposite side when near the right or bottom edge of `(disp_w, disp_h)`.
pub(crate) fn compute_loupe_card_origin(
    lx: f32,
    ly: f32,
    disp_w: f32,
    disp_h: f32,
    card_w: f32,
    card_h: f32,
) -> (f32, f32) {
    let offset = 18.0;
    let card_x = if lx + offset + card_w + 8.0 <= disp_w {
        lx + offset
    } else {
        (lx - offset - card_w).max(8.0)
    };
    let card_y = if ly + offset + card_h + 8.0 <= disp_h {
        ly + offset
    } else {
        (ly - offset - card_h).max(8.0)
    };
    (card_x, card_y)
}

/// Threshold in logical pixels before a smooth-scroll gesture triggers one size step.
pub(crate) const WHEEL_PIXEL_STEP_THRESHOLD: f32 = 24.0;

/// Converts a scroll wheel delta into discrete zoom steps, accumulating fractional pixel deltas
/// across smooth-scroll / trackpad events so font size and stroke width never jump erratically.
pub(crate) fn accumulate_wheel_steps(
    pixel_accum: &mut f32,
    lines_y: Option<f32>,
    pixels_y: Option<f32>,
) -> f32 {
    if let Some(lines) = lines_y {
        if lines.abs() <= 0.01 {
            return 0.0;
        }
        *pixel_accum = 0.0;
        let rounded = lines.round();
        return if rounded.abs() >= 1.0 {
            rounded
        } else {
            lines.signum()
        };
    }

    let Some(dy) = pixels_y else {
        return 0.0;
    };
    if !dy.is_finite() || dy.abs() <= 0.01 {
        return 0.0;
    }
    if (*pixel_accum > 0.0 && dy < 0.0) || (*pixel_accum < 0.0 && dy > 0.0) {
        *pixel_accum = 0.0;
    }
    *pixel_accum += dy;
    let steps = (*pixel_accum / WHEEL_PIXEL_STEP_THRESHOLD).trunc();
    if steps.abs() >= 1.0 {
        *pixel_accum -= steps * WHEEL_PIXEL_STEP_THRESHOLD;
        steps
    } else {
        0.0
    }
}

/// Computes logical `(width, text_height, box_height)` for the multi-line virtual text input box.
pub(crate) fn compute_virtual_text_box_metrics(
    live_text: &str,
    font_px: f32,
    line_px: f32,
    min_w: f32,
    max_w: f32,
    pad_y: f32,
) -> (f32, f32, f32) {
    let mut max_line_units = 0.0_f32;
    let mut line_widths: Vec<f32> = Vec::new();
    for line in live_text.split('\n') {
        let units: f32 = line
            .chars()
            .map(|c| if c.is_ascii() { 0.58 } else { 1.04 })
            .sum();
        max_line_units = max_line_units.max(units);
        line_widths.push(units * font_px);
    }
    let box_w = (max_line_units * font_px + 36.0).max(min_w).min(max_w);
    let inner_w = (box_w - 20.0).max(font_px);
    let visual_lines: usize = line_widths
        .iter()
        .map(|w| ((*w / inner_w).ceil().max(1.0)) as usize)
        .sum::<usize>()
        .max(1);
    let text_h = visual_lines as f32 * line_px + 8.0;
    let box_h = text_h + pad_y * 2.0 + 4.0;
    (box_w, text_h, box_h)
}

/// Builds the 4-quad dark overlay mask surrounding an optional local logical selection rect.
pub(super) fn render_dim_mask_quads(
    disp_w: f32,
    disp_h: f32,
    local_rect: Option<(f32, f32, f32, f32)>,
) -> Vec<AnyElement> {
    let mask_bg = hsla(0.0, 0.0, 0.0, 0.46);
    let Some((x, y, w, h)) = local_rect else {
        return vec![div().absolute().inset_0().bg(mask_bg).into_any_element()];
    };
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

/// Computes local logical `(x, y)` origin for the floating screenshot action toolbar, placing it
/// below `selection` by default and flipping above when near the bottom edge of `display_bounds`.
pub(crate) fn compute_toolbar_position(
    selection: SelectionRect,
    display_bounds: ScreenRect,
    toolbar_w: f32,
    toolbar_h: f32,
    scale: f32,
) -> (f32, f32) {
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
    let sel_bottom = (selection.bottom().saturating_sub(display_bounds.1)) as f32 / safe_scale;

    let margin = 8.0;
    let desired_x = sel_right - toolbar_w;
    let x = desired_x
        .max(sel_left)
        .clamp(margin, (disp_w - toolbar_w - margin).max(margin));

    let below_y = sel_bottom + margin;
    let above_y = sel_top - toolbar_h - margin;
    let y = if below_y + toolbar_h + margin <= disp_h {
        below_y
    } else if above_y >= margin {
        above_y
    } else {
        (disp_h - toolbar_h - margin).max(margin)
    };
    (x, y)
}

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Keep the screenshot in front until the clipboard write is acknowledged.
pub(super) fn execute_copy_action(
    shell: &mut ShellController,
    frame: Arc<CapturedDisplayFrame>,
    selection: SelectionRect,
    annotations: Vec<AnnotationItem>,
    cx: &mut App,
) {
    let host = Arc::clone(&shell.runtime.host);
    let sequence = shell.runtime.platform.clipboard.sequence_number();
    let engine = shell.runtime.engine.clone();
    let sink = shell.runtime.event_sink();
    let weak_shell = shell.weak_self.clone();
    let generation = Arc::clone(&shell.screenshot_session_gen);
    let session = generation.load(Ordering::Acquire);
    cx.spawn(async move |cx| {
        let written = cx
            .background_executor()
            .spawn(async move {
                let payload = encode_screenshot_payload(&frame, selection, &annotations)?;
                if generation.load(Ordering::Acquire) != session {
                    return Ok(None);
                }
                host.write_clipboard_payload_if_current(&payload, sequence)
                    .map_err(|err| err.to_string())?;
                Ok::<_, String>(Some(payload))
            })
            .await;

        cx.update(|cx| {
            let Some(ctrl) = weak_shell.upgrade() else {
                return;
            };
            let mut shell = ctrl.borrow_mut();
            if shell.screenshot_session_gen.load(Ordering::Acquire) != session {
                return;
            }
            shell.close_all_screenshot_overlays(cx);
            shell.restore_focus_after_screenshot(cx);
            match &written {
                Ok(Some(_)) => sink.push_toast(crate::t!("screenshot.copied_toast").into_owned()),
                Err(error) => {
                    tracing::warn!(%error, "screenshot clipboard write failed");
                    sink.push_toast(
                        crate::t!("screenshot.copy_failed", error = error.as_str()).into_owned(),
                    );
                }
                Ok(None) => {}
            }
        });

        if let Ok(Some(payload)) = written {
            cx.background_executor()
                .spawn(async move {
                    let event = CapturedClipboardEvent {
                        payload,
                        native_formats: Vec::new(),
                        source_app_name: Some("ClipboardX".to_owned()),
                        source_app_id: None,
                        source_window_title: None,
                        captured_at_ms: now_epoch_ms(),
                    };
                    match engine.ingest_event(event) {
                        Ok(_) => sink.notify_ui(UiEvent::HistoryUpdated),
                        Err(error) => tracing::warn!(%error, "screenshot history ingest failed"),
                    }
                })
                .await;
        }
    })
    .detach();
}

pub(super) fn encode_screenshot_payload(
    frame: &CapturedDisplayFrame,
    selection: SelectionRect,
    annotations: &[AnnotationItem],
) -> Result<ClipboardPayload, String> {
    let encoded = crop_and_encode_selection(frame, selection, annotations)?;
    Ok(ClipboardPayload::Image {
        png_bytes: encoded.png_bytes,
        width: encoded.width,
        height: encoded.height,
    })
}

/// Crops `selection`, encodes PNG, runs `cbx-ocr` off the UI thread via [`spawn_tracked_task`],
/// copies recognized text to the clipboard and history, and shows toast feedback.
pub(crate) fn execute_ocr_action(
    runtime: &Rc<AppRuntime>,
    frame: Arc<CapturedDisplayFrame>,
    selection: SelectionRect,
    annotations: Vec<AnnotationItem>,
) {
    let host = Arc::clone(&runtime.host);
    let engine = runtime.engine.clone();
    let registry = Arc::clone(&runtime.ocr_registry);
    let cfg = runtime.snapshot_config();
    let lang_hint = cfg
        .portable
        .ocr_language_strategy
        .ocr_lang_hint()
        .map(str::to_owned);
    let preferred_plugin = cfg.local.active_ocr_plugin.clone();
    let sink = runtime.event_sink();
    let sink_spawn_err = sink.clone();

    let _ = spawn_tracked_task(
        "cbx-screenshot-ocr",
        move || {
            let prepared = match crop_and_preprocess_for_ocr(&frame, selection, &annotations) {
                Ok(res) => res,
                Err(err) => {
                    tracing::warn!(error = %err, "screenshot OCR crop/preprocess failed");
                    sink.push_toast(crate::t!("screenshot.ocr_failed", error = err).into_owned());
                    return;
                }
            };
            let provider = registry.resolve_provider_for_worker(preferred_plugin.as_deref());
            let output = match provider.recognize_png(&prepared.png_bytes, lang_hint.as_deref()) {
                Ok(out) => out,
                Err(err) => {
                    tracing::warn!(error = %err, "screenshot OCR recognition failed");
                    sink.push_toast(
                        crate::t!("screenshot.ocr_failed", error = err.to_string()).into_owned(),
                    );
                    return;
                }
            };
            let trimmed = output.full_text.trim().to_owned();
            if trimmed.is_empty() {
                sink.push_toast(crate::t!("screenshot.ocr_empty").into_owned());
                return;
            }
            let payload = ClipboardPayload::Text { plain: trimmed };
            if let Err(err) = host.write_clipboard_payload(&payload) {
                tracing::warn!(error = %err, "screenshot OCR clipboard write failed");
                sink.push_toast(
                    crate::t!("screenshot.ocr_failed", error = err.to_string()).into_owned(),
                );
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
            if let Err(err) = engine.ingest_event(event) {
                tracing::warn!(error = %err, "screenshot OCR history ingest failed");
            }
            sink.notify_ui(UiEvent::HistoryUpdated);
            sink.push_toast(crate::t!("screenshot.ocr_copied_toast").into_owned());
        },
        move |err| {
            tracing::error!(error = %err, "failed to spawn screenshot OCR worker");
            sink_spawn_err.push_toast(
                crate::t!("screenshot.ocr_failed", error = err.to_string()).into_owned(),
            );
        },
    );
}

/// Crops `selection` and saves PNG off the UI thread either directly into the configured
/// `screenshot_save_dir` or via the native save-file dialog (`cx.prompt_for_new_path`).
pub(crate) fn execute_save_action(
    runtime: &Rc<AppRuntime>,
    frame: Arc<CapturedDisplayFrame>,
    selection: SelectionRect,
    annotations: Vec<AnnotationItem>,
    cx: &mut App,
) {
    let cfg = runtime.snapshot_config();
    let configured_dir = cfg
        .portable
        .screenshot_save_dir
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    let suggested = format!("clipboardx-screenshot-{}.png", now_epoch_ms());
    let sink = runtime.event_sink();

    if let Some(dir) = configured_dir {
        let sink_err = sink.clone();
        let _ = spawn_tracked_task(
            "cbx-screenshot-save",
            move || {
                let encoded = match crop_and_encode_selection(&frame, selection, &annotations) {
                    Ok(res) => res,
                    Err(err) => {
                        sink.push_toast(
                            crate::t!("screenshot.save_failed", error = err).into_owned(),
                        );
                        return;
                    }
                };
                if let Err(err) = std::fs::create_dir_all(&dir) {
                    sink.push_toast(
                        crate::t!("screenshot.save_failed", error = err.to_string()).into_owned(),
                    );
                    return;
                }
                let target = dir.join(&suggested);
                match cbx_engine::write_bytes_atomic(&target, &encoded.png_bytes) {
                    Ok(()) => {
                        sink.push_toast(
                            crate::t!("screenshot.saved_toast", name = suggested).into_owned(),
                        );
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "screenshot direct save failed");
                        sink.push_toast(
                            crate::t!("screenshot.save_failed", error = err.to_string())
                                .into_owned(),
                        );
                    }
                }
            },
            move |err| {
                sink_err.push_toast(
                    crate::t!("screenshot.save_failed", error = err.to_string()).into_owned(),
                );
            },
        );
        return;
    }

    let encode_frame = Arc::clone(&frame);
    let encode_annotations = annotations;
    let encode_task = cx.background_executor().spawn(async move {
        crop_and_encode_selection(&encode_frame, selection, &encode_annotations)
    });

    let default_dir = runtime.backup_dir();
    let modal_guard = runtime.enter_modal_dialog();
    let path_rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
    cx.spawn(async move |cx| {
        let _modal_guard = modal_guard;
        let Ok(Ok(Some(path))) = path_rx.await else {
            return;
        };
        let encoded = match encode_task.await {
            Ok(res) => res,
            Err(err) => {
                sink.push_toast(crate::t!("screenshot.save_failed", error = err).into_owned());
                return;
            }
        };
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&suggested)
            .to_owned();
        let write_result = cx
            .background_executor()
            .spawn(async move { cbx_engine::write_bytes_atomic(&path, &encoded.png_bytes) })
            .await;
        match write_result {
            Ok(()) => {
                sink.push_toast(crate::t!("screenshot.saved_toast", name = file_name).into_owned());
            }
            Err(err) => {
                tracing::warn!(error = %err, "screenshot dialog save failed");
                sink.push_toast(
                    crate::t!("screenshot.save_failed", error = err.to_string()).into_owned(),
                );
            }
        }
    })
    .detach();
}

/// Crops and composites the pinned region off the UI thread while keeping the frozen screenshot
/// overlay up until the sticker window opens and settles at its target coordinates (seamless
/// peel-off), then encodes PNG and ingests into history asynchronously.
pub(crate) fn execute_pin_action(
    shell: &mut ShellController,
    frame: Arc<CapturedDisplayFrame>,
    selection: SelectionRect,
    annotations: Vec<AnnotationItem>,
    cx: &mut App,
) {
    let engine = shell.runtime.engine.clone();
    let sink = shell.runtime.event_sink();
    let sink_ui = shell.runtime.event_sink();
    let weak_shell = shell.weak_self.clone();
    let session_gen = shell.screenshot_session_gen.load(Ordering::Acquire);
    let scale = if frame.scale_factor.is_finite() && frame.scale_factor > 0.25 {
        frame.scale_factor
    } else {
        1.0
    };
    let logical_w = (selection.width as f32 / scale).max(1.0);
    let logical_h = (selection.height as f32 / scale).max(1.0);
    let phys_rect = selection.to_screen_rect();
    let local_rect = SelectionRect::new(
        selection.x.saturating_sub(frame.bounds.0),
        selection.y.saturating_sub(frame.bounds.1),
        selection.width,
        selection.height,
    );
    let logical_origin = (
        frame.logical_x + local_rect.x as f32 / scale,
        frame.logical_y + local_rect.y as f32 / scale,
    );

    let prep_task = cx.background_executor().spawn(async move {
        let (width_px, height_px, cropped) = crop_bgra_region(&frame, local_rect)?;
        let final_bgra = if annotations.is_empty() {
            cropped
        } else {
            cbx_platform_shared::annotation_raster::composite_annotations_onto_bgra(
                width_px,
                height_px,
                &cropped,
                &annotations,
            )
        };
        let bgra_for_ingest = final_bgra.clone();
        Some((width_px, height_px, final_bgra, bgra_for_ingest))
    });

    cx.spawn(async move |cx| {
        let Some((width_px, height_px, final_bgra, bgra_for_ingest)) = prep_task.await else {
            cx.update(|cx| {
                if let Some(ctrl) = weak_shell.upgrade() {
                    let mut shell = ctrl.borrow_mut();
                    if shell.screenshot_session_gen.load(Ordering::Acquire) == session_gen {
                        shell.close_all_screenshot_overlays(cx);
                        shell.restore_focus_after_screenshot(cx);
                        sink_ui.push_toast(crate::t!("screenshot.pin_failed", error = "empty screenshot crop").into_owned());
                    }
                }
            });
            return;
        };

        cx.update(|cx| {
            let Some(ctrl) = weak_shell.upgrade() else { return };
            let mut shell = ctrl.borrow_mut();
            if shell.screenshot_session_gen.load(Ordering::Acquire) != session_gen {
                return;
            }
            let on_settled: crate::shell::pin_persistence::PinStickerSettledFn =
                Box::new(move |shell, sticker_id, opened_ok, cx| {
                    if shell.screenshot_session_gen.load(Ordering::Acquire) != session_gen {
                        return;
                    }
                    shell.close_all_screenshot_overlays(cx);
                    if !opened_ok {
                        shell.restore_focus_after_screenshot(cx);
                        shell.runtime.push_toast(
                            crate::t!("screenshot.pin_failed", error = "sticker window failed to open").into_owned(),
                        );
                        return;
                    }
                    shell.screenshot_prev_foreground = None;
                    let weak_shell = shell.weak_self.clone();
                    cx.spawn(async move |cx| {
                        let result = cx.background_executor().spawn(async move {
                            let png_bytes = encode_bgra_to_png_bytes(width_px, height_px, &bgra_for_ingest)
                                .map_err(|err| err.to_string())?;
                            engine.ingest_event(CapturedClipboardEvent {
                                payload: ClipboardPayload::Image { png_bytes, width: width_px, height: height_px },
                                native_formats: Vec::new(),
                                source_app_name: Some("ClipboardX".to_owned()),
                                source_app_id: None,
                                source_window_title: None,
                                captured_at_ms: now_epoch_ms(),
                            }).map_err(|err| err.to_string())?
                              .ok_or_else(|| "screenshot clip was not persisted".to_owned())
                        }).await;
                        match result {
                            Ok(item_id) => {
                                sink.notify_ui(UiEvent::HistoryUpdated);
                                cx.update(|cx| {
                                    if let Some(ctrl) = weak_shell.upgrade() {
                                        ctrl.borrow_mut().attach_ingested_clip_to_sticker(sticker_id, item_id, cx);
                                    }
                                });
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "screenshot pin history ingest failed");
                                sink_ui.push_toast(crate::t!("screenshot.pin_failed", error = err).into_owned());
                            }
                        }
                    }).detach();
                });
            shell.open_pin_sticker_from_screenshot(
                crate::shell::screenshot::ScreenshotPinRequest {
                    selection: phys_rect,
                    logical_origin,
                    logical_w,
                    logical_h,
                    width_px,
                    height_px,
                    bgra_bytes: final_bgra,
                },
                session_gen,
                on_settled,
                cx,
            );
        });
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toolbar_flips_above_selection_when_near_bottom_edge() {
        let display = (0, 0, 1920, 1080);
        let near_bottom = SelectionRect::new(400, 900, 500, 160);
        let (_x, y) = compute_toolbar_position(near_bottom, display, 280.0, 36.0, 1.0);
        assert!(
            y < 900.0,
            "toolbar should flip above selection near bottom edge, got y={y}"
        );

        let middle = SelectionRect::new(400, 200, 500, 300);
        let (_x2, y2) = compute_toolbar_position(middle, display, 280.0, 36.0, 1.0);
        assert!(
            y2 > 500.0,
            "toolbar should sit below selection when room exists, got y={y2}"
        );
    }

    #[test]
    fn hit_test_resize_handle_detects_all_eight_handles() {
        let sel = SelectionRect::new(100, 200, 400, 400);
        assert_eq!(
            hit_test_resize_handle(sel, (100, 200), 8),
            Some(ResizeHandle::TopLeft)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (300, 200), 8),
            Some(ResizeHandle::Top)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (500, 200), 8),
            Some(ResizeHandle::TopRight)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (500, 400), 8),
            Some(ResizeHandle::Right)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (500, 600), 8),
            Some(ResizeHandle::BottomRight)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (300, 600), 8),
            Some(ResizeHandle::Bottom)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (100, 600), 8),
            Some(ResizeHandle::BottomLeft)
        );
        assert_eq!(
            hit_test_resize_handle(sel, (100, 400), 8),
            Some(ResizeHandle::Left)
        );
        assert_eq!(hit_test_resize_handle(sel, (300, 400), 8), None);
    }

    #[test]
    fn resize_handle_cursor_matches_all_eight_directions() {
        assert_eq!(
            resize_handle_cursor(ResizeHandle::TopLeft),
            CursorStyle::ResizeUpLeftDownRight
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::BottomRight),
            CursorStyle::ResizeUpLeftDownRight
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::TopRight),
            CursorStyle::ResizeUpRightDownLeft
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::BottomLeft),
            CursorStyle::ResizeUpRightDownLeft
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::Top),
            CursorStyle::ResizeUpDown
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::Bottom),
            CursorStyle::ResizeUpDown
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::Left),
            CursorStyle::ResizeLeftRight
        );
        assert_eq!(
            resize_handle_cursor(ResizeHandle::Right),
            CursorStyle::ResizeLeftRight
        );
    }

    #[test]
    fn resolve_screenshot_cursor_tracks_edit_resize_select_and_drag_states() {
        let idle = ScreenshotCursorContext {
            editing_text: false,
            dragging_text_box: false,
            tool: AnnotationTool::Select,
            hovered_handle: None,
            dragging_handle: None,
            dragging_move: false,
            dragging_new: false,
            annotating_active: false,
            hovering_annotation: false,
            hovering_selected_annotation: false,
            hovering_inside_selection: false,
            hovering_arrow_endpoint: false,
            hovered_annotation_rect_handle: None,
        };
        assert_eq!(resolve_screenshot_cursor(idle), CursorStyle::Crosshair);
        assert_eq!(
            resolve_screenshot_cursor(ScreenshotCursorContext {
                tool: AnnotationTool::Rect,
                hovered_annotation_rect_handle: Some(ResizeHandle::BottomRight),
                ..idle
            }),
            CursorStyle::ResizeUpLeftDownRight
        );
        assert_eq!(
            resolve_screenshot_cursor(ScreenshotCursorContext {
                tool: AnnotationTool::Arrow,
                hovering_selected_annotation: true,
                ..idle
            }),
            CursorStyle::OpenHand
        );

        let editing = ScreenshotCursorContext {
            editing_text: true,
            tool: AnnotationTool::Text,
            ..idle
        };
        assert_eq!(resolve_screenshot_cursor(editing), CursorStyle::IBeam);

        let hover_handle = ScreenshotCursorContext {
            hovered_handle: Some(ResizeHandle::Right),
            hovering_inside_selection: true,
            ..idle
        };
        assert_eq!(
            resolve_screenshot_cursor(hover_handle),
            CursorStyle::ResizeLeftRight
        );

        let dragging_handle = ScreenshotCursorContext {
            dragging_handle: Some(ResizeHandle::BottomLeft),
            ..idle
        };
        assert_eq!(
            resolve_screenshot_cursor(dragging_handle),
            CursorStyle::ResizeUpRightDownLeft
        );

        let selected_hover = ScreenshotCursorContext {
            hovering_inside_selection: true,
            ..idle
        };
        assert_eq!(
            resolve_screenshot_cursor(selected_hover),
            CursorStyle::OpenHand
        );

        let moving = ScreenshotCursorContext {
            dragging_move: true,
            hovering_inside_selection: true,
            ..idle
        };
        assert_eq!(resolve_screenshot_cursor(moving), CursorStyle::ClosedHand);

        let text_tool = ScreenshotCursorContext {
            tool: AnnotationTool::Text,
            hovering_inside_selection: true,
            ..idle
        };
        assert_eq!(resolve_screenshot_cursor(text_tool), CursorStyle::IBeam);

        let dragging_text = ScreenshotCursorContext {
            editing_text: true,
            dragging_text_box: true,
            tool: AnnotationTool::Text,
            ..idle
        };
        assert_eq!(
            resolve_screenshot_cursor(dragging_text),
            CursorStyle::ClosedHand
        );
    }

    #[test]
    fn wheel_accumulator_smooths_pixel_scroll_and_resets_on_direction_flip() {
        let mut accum = 0.0_f32;
        assert_eq!(accumulate_wheel_steps(&mut accum, None, Some(10.0)), 0.0);
        assert_eq!(accumulate_wheel_steps(&mut accum, None, Some(10.0)), 0.0);
        assert_eq!(accumulate_wheel_steps(&mut accum, None, Some(10.0)), 1.0);
        assert!((accum - 6.0).abs() < 0.01);

        // Reversing direction clears residual positive accumulator immediately.
        assert_eq!(accumulate_wheel_steps(&mut accum, None, Some(-12.0)), 0.0);
        assert_eq!(accumulate_wheel_steps(&mut accum, None, Some(-14.0)), -1.0);

        // Discrete line-based mouse wheel steps immediately and clears pixel residue.
        assert_eq!(accumulate_wheel_steps(&mut accum, Some(2.0), None), 2.0);
        assert_eq!(accum, 0.0);
    }

    #[test]
    fn virtual_text_box_metrics_grows_for_hard_newlines_and_soft_wrapping() {
        let (_, single_h, _) =
            compute_virtual_text_box_metrics("Hello", 20.0, 27.0, 124.0, 300.0, 3.0);
        let (_, multi_h, _) =
            compute_virtual_text_box_metrics("Hello\nWorld\n", 20.0, 27.0, 124.0, 300.0, 3.0);
        assert!(multi_h > single_h * 2.0);

        let long_line = "a".repeat(80);
        let (_, wrapped_h, _) =
            compute_virtual_text_box_metrics(&long_line, 20.0, 27.0, 124.0, 200.0, 3.0);
        assert!(wrapped_h > single_h * 2.0);
    }
}
