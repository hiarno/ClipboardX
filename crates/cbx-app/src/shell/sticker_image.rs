//! Pixel-level transform, on-demand PNG decode, and display-aware GPU texture downsampling
//! helpers for pinned desktop image stickers (`PinStickerView`).

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use cbx_model::{AnnotationPoint, CapturedClipboardEvent, ClipKind, ClipboardPayload};
use cbx_platform_shared::annotation_raster::composite_annotations_onto_bgra;
use cbx_platform_shared::screenshot_ops::encode_bgra_to_png_bytes;
use cbx_platform_shared::{
    INTERACTIVE_PREVIEW_MAX_EDGE, PreviewRenderRequest, downsample_bgra_for_preview,
    scale_annotation_item,
};
use cbx_shell_fsm::AnnotationFsm;
use gpui_kit::{App, Context, Window};

use crate::image_registry::{CachedGpuImage, FULL_GPU_MAX_EDGE, release_gpu_image};
use crate::runtime::UiEvent;
use crate::shell::pin_sticker::PinStickerView;
use crate::t;

/// Minimum GPU texture longest edge (physical pixels) preserved when downsampling small stickers.
pub(crate) const STICKER_GPU_MIN_EDGE: u32 = 256;
const STICKER_ANNOTATION_DRAG_INTERVAL: Duration = Duration::from_millis(16);

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

/// Pure pixel-level 90° clockwise rotation (`quarter_turns % 4`) and horizontal/vertical flip
/// on a tightly packed BGRA8888 buffer. Never panics on malformed inputs.
pub fn transform_bgra_pixels(
    width: u32,
    height: u32,
    src: &[u8],
    quarter_turns: u8,
    flip_h: bool,
    flip_v: bool,
) -> Option<(u32, u32, Vec<u8>)> {
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let expected = w.checked_mul(h)?.checked_mul(4)?;
    if w == 0 || h == 0 || src.len() < expected {
        return None;
    }
    let turns = quarter_turns % 4;
    if turns == 0 && !flip_h && !flip_v {
        return Some((width, height, src[..expected].to_vec()));
    }
    let (out_w, out_h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
    let mut dst = vec![0u8; expected];
    for sy in 0..h {
        let fy = if flip_v { h - 1 - sy } else { sy };
        for sx in 0..w {
            let fx = if flip_h { w - 1 - sx } else { sx };
            let (dx, dy) = match turns {
                0 => (fx, fy),
                1 => (h - 1 - fy, fx),
                2 => (w - 1 - fx, h - 1 - fy),
                _ => (fy, w - 1 - fx),
            };
            let src_idx = (sy * w + sx) * 4;
            let dst_idx = (dy * out_w + dx) * 4;
            dst[dst_idx..dst_idx + 4].copy_from_slice(&src[src_idx..src_idx + 4]);
        }
    }
    Some((out_w as u32, out_h as u32, dst))
}

/// Decodes PNG bytes into a tightly packed BGRA8888 buffer for on-demand sticker transforms.
pub(crate) fn decode_png_to_bgra(png_bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = image::load_from_memory(png_bytes).ok()?.into_rgba8();
    let (w, h) = img.dimensions();
    let mut bgra = img.into_raw();
    let (pixels, _) = bgra.as_chunks_mut::<4>();
    for px in pixels {
        px.swap(0, 2);
    }
    Some((w, h, bgra))
}

/// Computes the target GPU texture longest edge (in physical pixels) for a sticker currently
/// rendered at `(vis_w, vis_h)` logical points on a display with `backing_scale`, given source
/// dimensions `(src_w, src_h)` and hard cap `max_cap`.
pub(crate) fn compute_sticker_gpu_max_edge(
    vis_w: f32,
    vis_h: f32,
    backing_scale: f32,
    src_w: u32,
    src_h: u32,
    max_cap: u32,
) -> u32 {
    let src_max = src_w.max(src_h).max(1);
    let upper = src_max.min(max_cap.max(1));
    let scale = if backing_scale.is_finite() && backing_scale > 0.25 {
        backing_scale
    } else {
        1.0
    };
    let desired = (vis_w.max(vis_h).max(1.0) * scale * 1.25).ceil() as u32;
    desired.clamp(STICKER_GPU_MIN_EDGE.min(upper), upper)
}

/// Returns `true` when the currently uploaded GPU texture edge (`uploaded_edge`) differs enough
/// from `target_edge` to justify rebuilding the GPU texture (hysteresis avoids thrashing during
/// incremental wheel zoom while still reclaiming VRAM on zoom-out and restoring sharpness on zoom-in).
pub(crate) fn sticker_gpu_needs_rebuild(
    uploaded_edge: u32,
    target_edge: u32,
    src_max: u32,
) -> bool {
    if uploaded_edge == 0 || target_edge == 0 {
        return true;
    }
    // Zoomed in: need sharper texture and we have not yet uploaded full source resolution.
    if uploaded_edge < src_max && target_edge > uploaded_edge.saturating_add(uploaded_edge / 6) {
        return true;
    }
    // Zoomed out significantly: drop oversized texture to reclaim GPU/CPU memory.
    if target_edge.saturating_mul(5) < uploaded_edge.saturating_mul(3) {
        return true;
    }
    false
}

/// Downsamples a tightly packed BGRA8888 buffer so its longest edge does not exceed `max_edge`,
/// using bilinear interpolation directly on BGRA channels with zero RGBA round-trip.
/// Returns the original buffer untouched when `width.max(height) <= max_edge`.
pub(crate) fn downsample_bgra_max_edge(
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    max_edge: u32,
) -> (u32, u32, Vec<u8>) {
    let src_max = width.max(height);
    if width == 0 || height == 0 || max_edge == 0 || src_max <= max_edge {
        return (width, height, bgra);
    }
    let scale = max_edge as f32 / src_max as f32;
    let dst_w = ((width as f32 * scale).round() as u32).clamp(1, max_edge);
    let dst_h = ((height as f32 * scale).round() as u32).clamp(1, max_edge);

    let (sw, sh) = (width as usize, height as usize);
    let (dw, dh) = (dst_w as usize, dst_h as usize);
    let Some(src_expected) = sw.checked_mul(sh).and_then(|n| n.checked_mul(4)) else {
        return (width, height, bgra);
    };
    if bgra.len() < src_expected {
        return (width, height, bgra);
    }
    let Some(dst_len) = dw.checked_mul(dh).and_then(|n| n.checked_mul(4)) else {
        return (width, height, bgra);
    };
    let mut out = vec![0u8; dst_len];

    let x_ratio = sw as f32 / dw as f32;
    let y_ratio = sh as f32 / dh as f32;
    let max_x = (sw - 1) as f32;
    let max_y = (sh - 1) as f32;
    for dy in 0..dh {
        let sy_f = ((dy as f32 + 0.5) * y_ratio - 0.5).clamp(0.0, max_y);
        let y0 = sy_f.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy1 = sy_f - y0 as f32;
        let wy0 = 1.0 - wy1;
        let row0 = y0 * sw;
        let row1 = y1 * sw;
        let dst_row = dy * dw;

        for dx in 0..dw {
            let sx_f = ((dx as f32 + 0.5) * x_ratio - 0.5).clamp(0.0, max_x);
            let x0 = sx_f.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx1 = sx_f - x0 as f32;
            let wx0 = 1.0 - wx1;

            let i00 = (row0 + x0) * 4;
            let i10 = (row0 + x1) * 4;
            let i01 = (row1 + x0) * 4;
            let i11 = (row1 + x1) * 4;

            let w00 = wx0 * wy0;
            let w10 = wx1 * wy0;
            let w01 = wx0 * wy1;
            let w11 = wx1 * wy1;

            let dst_idx = (dst_row + dx) * 4;
            for c in 0..4 {
                let val = bgra[i00 + c] as f32 * w00
                    + bgra[i10 + c] as f32 * w10
                    + bgra[i01 + c] as f32 * w01
                    + bgra[i11 + c] as f32 * w11;
                out[dst_idx + c] = val.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    (dst_w, dst_h, out)
}

impl PinStickerView {
    /// Drops GPU textures while hiding stickers only when the source image can be reloaded from
    /// CAS storage or `edited_png`, protecting unpersisted instant-pin captures from turning blank.
    pub(super) fn release_gpu_resources_for_hide(
        &mut self,
        window: Option<&mut Window>,
        cx: &mut App,
    ) {
        if self.payload.item.summary.id.0 != 0 || self.payload.edited_png.is_some() {
            self.release_gpu_resources(window, cx);
        }
    }

    /// Triggers initial GPU texture sizing once restored scale/orientation fields are populated.
    pub(super) fn sync_initial_gpu_resolution(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.id.0 != 0 || self.payload.edited_png.is_some() {
            self.maybe_sync_gpu_resolution_for_scale(window, cx);
        }
    }

    /// Synchronizes a sticker text annotation's wrap width and clamped origin with the live
    /// inline edit box so committed text wraps identically instead of overflowing on one line.
    pub(super) fn sync_sticker_text_layout(&mut self, id: u64, live_text: &str) {
        let Some((img_w, img_h)) = self.effective_source_dims() else {
            return;
        };
        let Some((pos, _, _, font_size)) = self.annotations.text_item_by_id(id) else {
            return;
        };
        let (_, _, draw_w, draw_h) = self.image_viewport_in_sticker();
        let scale_x = draw_w.max(1.0) / img_w.max(1) as f32;
        let scale_y = draw_h.max(1.0) / img_h.max(1) as f32;
        let font_px = (font_size * scale_y).clamp(10.0, 48.0);
        let line_px = (font_px * 1.35).max(font_px + 4.0);
        let max_box_w = (draw_w * 0.72).clamp(112.0, draw_w.max(112.0));
        let (box_w, _, box_h) = crate::shell::screenshot::actions::compute_virtual_text_box_metrics(
            live_text,
            font_px,
            line_px,
            max_box_w.min(112.0),
            max_box_w,
            4.0,
        );
        let max_x_px = (img_w as f32 - box_w / scale_x).max(0.0);
        let max_y_px = (img_h as f32 - box_h / scale_y).max(0.0);
        let clamped_pos =
            AnnotationPoint::new(pos.x.clamp(0.0, max_x_px), pos.y.clamp(0.0, max_y_px));
        let wrap_w_src = ((max_box_w - 16.0).max(font_px)) / scale_x;
        let _ = self
            .annotations
            .set_text_layout_by_id(id, clamped_pos, Some(wrap_w_src));
    }

    /// Loads compressed PNG source bytes on demand (preferring locally committed annotation edits
    /// and falling back to CAS blob storage, or encoding the live GPU BGRA buffer if async history
    /// ingest is still in flight) so idle stickers hold zero uncompressed BGRA copies.
    pub(super) fn load_source_png_bytes(&self) -> Option<Vec<u8>> {
        if let Some(ref edited) = self.payload.edited_png {
            return Some(edited.to_vec());
        }
        let item_id = self.payload.item.summary.id;
        if item_id.0 != 0
            && let Ok(ClipboardPayload::Image { png_bytes, .. }) =
                self.runtime.engine.load_paste_payload(item_id, false)
        {
            return Some(png_bytes);
        }
        if let Some((w, h)) = self.payload.source_dims
            && let Some(bgra) = self
                .payload
                .image
                .as_ref()
                .and_then(CachedGpuImage::as_bgra_bytes)
            && bgra.len() == (w as usize).saturating_mul(h as usize).saturating_mul(4)
        {
            return encode_bgra_to_png_bytes(w, h, bgra).ok();
        }
        None
    }

    fn load_source_bgra(&self) -> Option<(u32, u32, Vec<u8>)> {
        if self.payload.edited_png.is_none()
            && self.payload.item.summary.id.0 == 0
            && let Some((w, h)) = self.payload.source_dims
            && let Some(bgra) = self
                .payload
                .image
                .as_ref()
                .and_then(CachedGpuImage::as_bgra_bytes)
            && bgra.len() == (w as usize).saturating_mul(h as usize).saturating_mul(4)
        {
            return Some((w, h, bgra.to_vec()));
        }
        let png = self.load_source_png_bytes()?;
        decode_png_to_bgra(&png)
    }

    fn current_gpu_max_edge_target(&self, window: &Window) -> Option<(u32, u32)> {
        let (src_w, src_h) = self.payload.source_dims?;
        let src_max = src_w.max(src_h).max(1);
        let (vis_w, vis_h) = self.visual_size();
        let target = compute_sticker_gpu_max_edge(
            vis_w,
            vis_h,
            window.scale_factor(),
            src_w,
            src_h,
            FULL_GPU_MAX_EDGE,
        );
        Some((target, src_max))
    }

    pub(super) fn maybe_sync_gpu_resolution_for_scale(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image
            || self.editing_annotations
            || self.payload.image.is_none()
        {
            return;
        }
        let Some((target_edge, src_max)) = self.current_gpu_max_edge_target(window) else {
            return;
        };
        let uploaded = self.uploaded_gpu_max_edge.unwrap_or(src_max);
        if !sticker_gpu_needs_rebuild(uploaded, target_edge, src_max) {
            return;
        }
        let Some(raw_png) = self.load_source_png_bytes() else {
            return;
        };
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        self.gpu_rebuild_gen = self.gpu_rebuild_gen.wrapping_add(1);
        let gen_id = self.gpu_rebuild_gen;
        let win_handle = window.window_handle();
        let weak = cx.weak_entity();
        cx.spawn(async move |_this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (sw, sh, src_bgra) = decode_png_to_bgra(&raw_png)?;
                    let (tw, th, transformed) =
                        transform_bgra_pixels(sw, sh, &src_bgra, rot, fh, fv)?;
                    let (out_w, out_h, out_bgra) =
                        downsample_bgra_max_edge(tw, th, transformed, target_edge);
                    Some((sw, sh, out_w, out_h, out_bgra))
                })
                .await;
            let Some((sw, sh, out_w, out_h, out_bgra)) = result else {
                return;
            };
            let _ = win_handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.gpu_rebuild_gen != gen_id || this.editing_annotations {
                        return;
                    }
                    this.payload.source_dims = Some((sw, sh));
                    if let Some(next_img) = CachedGpuImage::from_bgra_image(out_w, out_h, out_bgra)
                    {
                        this.uploaded_gpu_max_edge = Some(out_w.max(out_h));
                        if let Some(old_img) = this.payload.image.replace(next_img) {
                            release_gpu_image(old_img, Some(window), cx);
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    /// Copies the currently displayed image (including committed annotations and rotation/flip)
    /// to the system clipboard off the UI thread.
    pub(super) fn copy_transformed_image_to_clipboard(&mut self, cx: &mut Context<'_, Self>) {
        let Some(raw_png) = self.load_source_png_bytes() else {
            return;
        };
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        let host = Arc::clone(&self.runtime.host);
        let sink = self.runtime.event_sink();
        let sink_err = sink.clone();
        let _ = crate::runtime::worker_supervisor::spawn_tracked_task(
            "cbx-sticker-copy-transformed",
            move || {
                let Some((sw, sh, bgra)) = decode_png_to_bgra(&raw_png) else {
                    return;
                };
                let (ow, oh, png_bytes) = if !rot.is_multiple_of(4) || fh || fv {
                    let Some((ow, oh, transformed)) =
                        transform_bgra_pixels(sw, sh, &bgra, rot, fh, fv)
                    else {
                        return;
                    };
                    match encode_bgra_to_png_bytes(ow, oh, &transformed) {
                        Ok(bytes) => (ow, oh, bytes),
                        Err(err) => {
                            sink.push_toast(
                                t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                            );
                            return;
                        }
                    }
                } else {
                    (sw, sh, raw_png)
                };
                let payload = ClipboardPayload::Image {
                    png_bytes,
                    width: ow,
                    height: oh,
                };
                if let Err(err) = host.write_clipboard_payload(&payload) {
                    tracing::warn!(error = %err, "transformed sticker copy failed");
                    sink.push_toast(
                        t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                    );
                }
            },
            move |err| {
                sink_err
                    .push_toast(t!("screenshot.copy_failed", error = err.to_string()).into_owned());
            },
        );
        self.set_copied_toast(t!("pin.copied").into_owned(), cx);
    }

    /// Throttled variant for high-frequency pointer moves during in-sticker annotation dragging.
    pub(super) fn rebuild_transformed_gpu_image_throttled(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(last) = self.last_annotation_preview_at
            && last.elapsed() < STICKER_ANNOTATION_DRAG_INTERVAL
        {
            return;
        }
        self.rebuild_transformed_gpu_image(window, cx);
    }

    /// Offloads CAS reads, PNG decoding, rotation/flip transforms, and display-aware downsampling
    /// to the background executor so restoring or rotating stickers never stalls the UI thread.
    pub(super) fn rebuild_transformed_gpu_image_async(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image || self.editing_annotations {
            return;
        }
        self.editing_base_bgra = None;
        self.editing_preview_scale = 1.0;
        self.annotation_compositor.invalidate();
        self.ocr_overlay.invalidate_cache();

        let edited_png = self.payload.edited_png.clone();
        let item_id = self.payload.item.summary.id;
        let fallback_live = (edited_png.is_none() && item_id.0 == 0)
            .then(|| {
                let (w, h) = self.payload.source_dims?;
                let bytes = self
                    .payload
                    .image
                    .as_ref()
                    .and_then(CachedGpuImage::as_bgra_bytes)?;
                (bytes.len() == (w as usize).saturating_mul(h as usize).saturating_mul(4))
                    .then(|| (w, h, bytes.to_vec()))
            })
            .flatten();
        let engine = self.runtime.engine.clone();
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        let target_edge = self
            .current_gpu_max_edge_target(window)
            .map_or(FULL_GPU_MAX_EDGE, |(t, _)| t);

        self.gpu_rebuild_gen = self.gpu_rebuild_gen.wrapping_add(1);
        let gen_id = self.gpu_rebuild_gen;
        let win_handle = window.window_handle();
        let weak = cx.weak_entity();
        cx.spawn(async move |_this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let (sw, sh, src_bgra) = if let Some(edited) = edited_png {
                        decode_png_to_bgra(&edited)?
                    } else if item_id.0 != 0 {
                        let Ok(ClipboardPayload::Image { png_bytes, .. }) =
                            engine.load_paste_payload(item_id, false)
                        else {
                            return None;
                        };
                        decode_png_to_bgra(&png_bytes)?
                    } else {
                        fallback_live?
                    };
                    let (tw, th, transformed) =
                        transform_bgra_pixels(sw, sh, &src_bgra, rot, fh, fv)?;
                    let (out_w, out_h, out_bgra) =
                        downsample_bgra_max_edge(tw, th, transformed, target_edge);
                    Some((sw, sh, out_w, out_h, out_bgra))
                })
                .await;
            let Some((sw, sh, out_w, out_h, out_bgra)) = result else {
                return;
            };
            let _ = win_handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    if this.gpu_rebuild_gen != gen_id || this.editing_annotations {
                        return;
                    }
                    this.payload.source_dims = Some((sw, sh));
                    if let Some(next_img) = CachedGpuImage::from_bgra_image(out_w, out_h, out_bgra)
                    {
                        this.uploaded_gpu_max_edge = Some(out_w.max(out_h));
                        if let Some(old_img) = this.payload.image.replace(next_img) {
                            release_gpu_image(old_img, Some(window), cx);
                        }
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    pub(super) fn rebuild_transformed_gpu_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let (out_w, out_h, final_bgra) = if self.editing_annotations {
            if self.editing_base_bgra.is_none() {
                let Some((src_w, src_h, src_bgra)) = self.load_source_bgra() else {
                    return;
                };
                self.payload.source_dims = Some((src_w, src_h));
                let Some((tw, th, transformed)) = transform_bgra_pixels(
                    src_w,
                    src_h,
                    &src_bgra,
                    self.rotation_quarter_turns,
                    self.flip_h,
                    self.flip_v,
                ) else {
                    return;
                };
                let Some((pw, ph, pscale, preview_base)) =
                    downsample_bgra_for_preview(tw, th, &transformed, INTERACTIVE_PREVIEW_MAX_EDGE)
                else {
                    return;
                };
                self.editing_preview_scale = pscale;
                self.editing_base_bgra = Some((pw, ph, preview_base));
            }
            let Some((bw, bh, ref base_bgra)) = self.editing_base_bgra else {
                return;
            };
            let pscale = self.editing_preview_scale;
            let needs_scale = (pscale - 1.0).abs() > 0.001;
            let scaled_items: Vec<cbx_model::AnnotationItem> = if needs_scale {
                self.annotations
                    .items
                    .iter()
                    .map(|it| scale_annotation_item(it, pscale))
                    .collect()
            } else {
                Vec::new()
            };
            let scaled_draft = if needs_scale {
                self.annotations
                    .draft
                    .as_ref()
                    .map(|d| scale_annotation_item(d, pscale))
            } else {
                None
            };
            let items_slice = if needs_scale {
                &scaled_items[..]
            } else {
                &self.annotations.items[..]
            };
            let draft_ref = if needs_scale {
                scaled_draft.as_ref()
            } else {
                self.annotations.draft.as_ref()
            };
            let (_, _, draw_w, _) = self.image_viewport_in_sticker();
            let handle_scale = (bw as f32 / draw_w.max(1.0)).clamp(1.0, 3.0);
            let source_key = ((bw as u64) << 32)
                | (bh as u64)
                | ((u64::from(self.rotation_quarter_turns % 4)) << 60)
                | ((u64::from(self.flip_h)) << 59)
                | ((u64::from(self.flip_v)) << 58);
            let Some(composited) =
                self.annotation_compositor
                    .render_preview(PreviewRenderRequest {
                        source_key,
                        width: bw,
                        height: bh,
                        raw_bgra: base_bgra,
                        items: items_slice,
                        draft: draft_ref,
                        moving_id: self.annotations.active_moving_item_id(),
                        selected_id: self.annotations.selected_id,
                        hidden_id: self.editing_text_id,
                        handle_scale,
                    })
            else {
                return;
            };
            (bw, bh, composited)
        } else {
            self.rebuild_transformed_gpu_image_async(window, cx);
            return;
        };
        if let Some(next_img) = CachedGpuImage::from_bgra_image(out_w, out_h, final_bgra) {
            self.uploaded_gpu_max_edge = Some(out_w.max(out_h));
            self.last_annotation_preview_at = Some(Instant::now());
            if let Some(old_img) = self.payload.image.replace(next_img) {
                release_gpu_image(old_img, Some(window), cx);
            }
        }
    }

    /// Commits annotations asynchronously onto the full-resolution sticker image, encodes PNG,
    /// refreshes the display-sized GPU texture, copies to the clipboard, and persists the edited
    /// clip into history so edits survive restarts.
    pub(super) fn commit_annotations_and_copy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.editing_text_id.is_some() {
            self.finish_sticker_text_editing(window, cx);
        }
        let items = self.annotations.items.clone();
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        let edited_png = self.payload.edited_png.clone();
        let item_id = self.payload.item.summary.id;
        let fallback_live = (edited_png.is_none() && item_id.0 == 0)
            .then(|| {
                let (w, h) = self.payload.source_dims?;
                let bytes = self
                    .payload
                    .image
                    .as_ref()
                    .and_then(CachedGpuImage::as_bgra_bytes)?;
                (bytes.len() == (w as usize).saturating_mul(h as usize).saturating_mul(4))
                    .then(|| (w, h, bytes.to_vec()))
            })
            .flatten();
        let target_edge = self
            .current_gpu_max_edge_target(window)
            .map_or(FULL_GPU_MAX_EDGE, |(t, _)| t);

        self.editing_base_bgra = None;
        self.editing_preview_scale = 1.0;
        self.editing_annotations = false;
        self.annotation_dragging = false;
        self.annotations = AnnotationFsm::new();
        self.annotation_compositor.invalidate();
        self.ocr_overlay.invalidate_cache();
        self.gpu_rebuild_gen = self.gpu_rebuild_gen.wrapping_add(1);
        let gen_id = self.gpu_rebuild_gen;
        self.set_copied_toast(t!("pin.copied").into_owned(), cx);

        let host = Arc::clone(&self.runtime.host);
        let engine = self.runtime.engine.clone();
        let sink = self.runtime.event_sink();
        let win_handle = window.window_handle();
        let weak = cx.weak_entity();
        cx.spawn(async move |_this, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    let (src_w, src_h, src_bgra) = if let Some(edited) = edited_png {
                        decode_png_to_bgra(&edited)?
                    } else if item_id.0 != 0 {
                        let Ok(ClipboardPayload::Image { png_bytes, .. }) =
                            engine.load_paste_payload(item_id, false)
                        else {
                            return None;
                        };
                        decode_png_to_bgra(&png_bytes)?
                    } else {
                        fallback_live?
                    };
                    let (out_w, out_h, base_bgra) =
                        transform_bgra_pixels(src_w, src_h, &src_bgra, rot, fh, fv)?;
                    let composited =
                        composite_annotations_onto_bgra(out_w, out_h, &base_bgra, &items);
                    let encoded_png = match encode_bgra_to_png_bytes(out_w, out_h, &composited) {
                        Ok(bytes) => bytes,
                        Err(err) => {
                            tracing::warn!(error = %err, "annotated sticker PNG encode failed");
                            sink.push_toast(
                                t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                            );
                            return None;
                        }
                    };
                    let (gpu_w, gpu_h, gpu_bgra) =
                        downsample_bgra_max_edge(out_w, out_h, composited, target_edge);
                    let payload = ClipboardPayload::Image {
                        png_bytes: encoded_png.clone(),
                        width: out_w,
                        height: out_h,
                    };
                    if let Err(err) = host.write_clipboard_payload(&payload) {
                        tracing::warn!(error = %err, "annotated sticker copy failed");
                        sink.push_toast(
                            t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                        );
                    }
                    let persisted_item = engine
                        .ingest_event(CapturedClipboardEvent {
                            payload,
                            native_formats: Vec::new(),
                            source_app_name: Some("ClipboardX".to_owned()),
                            source_app_id: None,
                            source_window_title: None,
                            captured_at_ms: now_epoch_ms(),
                        })
                        .ok()
                        .flatten()
                        .and_then(|new_id| {
                            sink.notify_ui(UiEvent::HistoryUpdated);
                            engine.load_cold_clip(new_id).ok()
                        });
                    Some((
                        out_w,
                        out_h,
                        gpu_w,
                        gpu_h,
                        gpu_bgra,
                        Arc::<[u8]>::from(encoded_png.as_slice()),
                        persisted_item,
                    ))
                })
                .await;
            let Some((out_w, out_h, gpu_w, gpu_h, gpu_bgra, edited_arc, persisted_item)) = outcome
            else {
                return;
            };
            let _ = win_handle.update(cx, |_, window, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.payload.source_dims = Some((out_w, out_h));
                    this.payload.edited_png = Some(edited_arc);
                    this.rotation_quarter_turns = 0;
                    this.flip_h = false;
                    this.flip_v = false;
                    if let Some(item) = persisted_item {
                        this.attach_ingested_item(item, cx);
                    }
                    if this.gpu_rebuild_gen == gen_id
                        && let Some(next_img) =
                            CachedGpuImage::from_bgra_image(gpu_w, gpu_h, gpu_bgra)
                    {
                        this.uploaded_gpu_max_edge = Some(gpu_w.max(gpu_h));
                        if let Some(old_img) = this.payload.image.replace(next_img) {
                            release_gpu_image(old_img, Some(window), cx);
                        }
                    }
                    this.schedule_pin_persist(cx);
                    cx.notify();
                });
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn save_png_to_disk(&mut self, cx: &mut Context<'_, Self>) {
        let item_id = self.payload.item.summary.id;
        let Some(raw_png) = self.load_source_png_bytes() else {
            return;
        };
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        let pending_marks = if self.editing_annotations {
            self.annotations.all_items()
        } else {
            Vec::new()
        };
        let default_dir = self.runtime.backup_dir();
        let suggested = format!("clipboardx-sticker-{}.png", item_id.0);
        let modal_guard = self.runtime.enter_modal_dialog();
        let sink = self.runtime.event_sink();
        let rx = cx.prompt_for_new_path(&default_dir, Some(&suggested));
        cx.spawn(async move |_weak, _cx| {
            let _modal_guard = modal_guard;
            let Ok(Ok(Some(path))) = rx.await else {
                return;
            };
            let sink_err = sink.clone();
            let file_name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or(&suggested)
                .to_owned();
            let _ = crate::runtime::worker_supervisor::spawn_tracked_task(
                "cbx-sticker-save-png",
                move || {
                    let needs_pixel_work = rot % 4 != 0 || fh || fv || !pending_marks.is_empty();
                    let png_bytes = if needs_pixel_work {
                        let Some((sw, sh, bgra)) = decode_png_to_bgra(&raw_png) else {
                            return;
                        };
                        let Some((ow, oh, transformed)) =
                            transform_bgra_pixels(sw, sh, &bgra, rot, fh, fv)
                        else {
                            return;
                        };
                        let final_bgra = if pending_marks.is_empty() {
                            transformed
                        } else {
                            composite_annotations_onto_bgra(ow, oh, &transformed, &pending_marks)
                        };
                        match encode_bgra_to_png_bytes(ow, oh, &final_bgra) {
                            Ok(bytes) => bytes,
                            Err(err) => {
                                sink.push_toast(
                                    crate::t!("screenshot.save_failed", error = err.to_string())
                                        .into_owned(),
                                );
                                return;
                            }
                        }
                    } else {
                        raw_png
                    };
                    match cbx_engine::write_bytes_atomic(&path, &png_bytes) {
                        Ok(()) => {
                            sink.push_toast(
                                crate::t!("screenshot.saved_toast", name = file_name).into_owned(),
                            );
                        }
                        Err(err) => {
                            tracing::warn!(error = %err, "pin sticker save PNG failed");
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
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsample_preserves_image_within_max_edge() {
        let bgra = vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ];
        let (w, h, out) = downsample_bgra_max_edge(2, 2, bgra.clone(), 4);
        assert_eq!((w, h), (2, 2));
        assert_eq!(out, bgra);
    }

    #[test]
    fn downsample_shrinks_oversized_buffer_preserving_color() {
        let bgra = [12, 34, 56, 255].repeat(800 * 400);
        let (w, h, out) = downsample_bgra_max_edge(800, 400, bgra, 200);
        assert_eq!((w, h), (200, 100));
        assert_eq!(out.len(), 200 * 100 * 4);
        assert_eq!(&out[0..4], &[12, 34, 56, 255]);
    }

    #[test]
    fn gpu_max_edge_tracks_display_scale_with_hysteresis() {
        let target_small = compute_sticker_gpu_max_edge(300.0, 200.0, 2.0, 3000, 2000, 4096);
        assert_eq!(target_small, 750);
        assert!(sticker_gpu_needs_rebuild(3000, target_small, 3000));
        assert!(!sticker_gpu_needs_rebuild(750, 800, 3000));
        assert!(sticker_gpu_needs_rebuild(750, 1200, 3000));
    }
}
