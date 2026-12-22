//! Always-on-top frameless desktop pin-sticker ("Pin to Screen") state, sizing geometry,
//! zoom/opacity stepping, derived soft-tint hex calculation, and GPU texture lifecycle cleanup.

use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cbx_engine::{decode_base64_bytes, parse_data_image_uri};
use cbx_model::{
    AnnotationPoint, AnnotationTool, ClipItem, ClipItemId, ClipKind, ClipboardPayload, LayoutSpec,
    NativeWindowHandle, SmartSubtype,
};
use cbx_platform_shared::annotation_raster::{
    composite_annotations_for_preview, composite_annotations_onto_bgra,
};
use cbx_platform_shared::screenshot_ops::encode_bgra_to_png_bytes;
use cbx_shell_fsm::AnnotationFsm;
use cbx_ui_primitives::{ThemePalette, selected_textarea_snippet, sync_readonly_textarea};
use gpui_kit::component::input::TextareaState;
use gpui_kit::prelude::*;
use gpui_kit::{
    App, BoxShadow, Context, Entity, FocusHandle, Focusable, Hsla, Image, ImageFormat,
    KeyDownEvent, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Rgba, ScrollDelta,
    ScrollEvent, Window, point, px, size,
};

use crate::focus_driver::focus_raw_handle;
use crate::history::preview::PreparedPreview;
use crate::image_registry::{CachedGpuImage, FULL_GPU_MAX_EDGE, png_dimensions, release_gpu_image};
use crate::platform_bridge::start_sticker_window_drag;
use crate::runtime::AppRuntime;
use crate::shell::sticker_ocr::StickerOcrState;
use crate::t;

/// Logical outer transparent margin around pinned sticker windows reserved for subtle elevation.
pub const PIN_WINDOW_MARGIN: f32 = 10.0;

/// Outer corner radius of borderless desktop pin stickers (`13.0px`).
pub const PIN_CARD_RADIUS: f32 = LayoutSpec::STICKER_RADIUS;

/// Inner tonal slot corner radius inside desktop pin stickers (`9.0px`).
pub const PIN_SLOT_RADIUS: f32 = LayoutSpec::STICKER_SLOT_RADIUS;

pub const PIN_SCALE_MIN: f32 = 0.20;
pub const PIN_SCALE_MAX: f32 = 5.00;
pub const PIN_SCALE_STEP: f32 = 0.10;
pub const PIN_OPACITY_MIN: f32 = 0.20;
pub const PIN_OPACITY_MAX: f32 = 1.00;
pub const PIN_OPACITY_STEP: f32 = 0.10;
pub const PIN_GHOST_OPACITY: f32 = 0.60;
pub const PIN_OPACITY_PRESETS: [f32; 4] = [1.00, 0.80, 0.60, 0.40];

/// Visual presentation mode for a pinned desktop sticker window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PinStickerMode {
    /// Traditional card with header/footer chrome (used for text, code, files, and color swatches).
    #[default]
    Card,
    /// Borderless 1:1 image capture with no title bar, 1px crisp border, and soft drop shadow.
    FramelessCapture,
}

/// Resolves the default [`PinStickerMode`] for a clipboard item kind.
pub const fn pin_sticker_mode_for_kind(kind: ClipKind) -> PinStickerMode {
    match kind {
        ClipKind::Image => PinStickerMode::FramelessCapture,
        _ => PinStickerMode::Card,
    }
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

/// Decodes PNG bytes into a BGRA8 buffer for lossless in-memory sticker transforms.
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

pub const PIN_IMG_BASE_MAX_W: f32 = 380.0;
pub const PIN_IMG_BASE_MAX_H: f32 = 320.0;
pub const PIN_IMG_BASE_MIN_SIDE: f32 = 148.0;
pub const PIN_IMG_CHROME_W: f32 = 16.0;
pub const PIN_IMG_CHROME_H: f32 = 38.0;

pub const PIN_NOTE_BASE_W: f32 = 320.0;
pub const PIN_NOTE_MIN_W: f32 = 244.0;
pub const PIN_NOTE_MIN_H: f32 = 156.0;
pub const PIN_NOTE_MAX_H: f32 = 360.0;
pub const PIN_NOTE_CARD_PAD_TOP: f32 = 7.0;
pub const PIN_NOTE_CARD_PAD_BOTTOM: f32 = 8.0;
pub const PIN_NOTE_CARD_PAD_X: f32 = 8.0;
pub const PIN_NOTE_HEADER_H: f32 = 20.0;
pub const PIN_NOTE_FOOTER_H: f32 = 26.0;
pub const PIN_NOTE_GAP: f32 = 6.0;
pub const PIN_NOTE_WELL_PAD_X: f32 = 10.0;
pub const PIN_NOTE_WELL_PAD_TOP: f32 = 9.0;
pub const PIN_NOTE_WELL_PAD_BOTTOM: f32 = 9.0;
pub const PIN_NOTE_BOTTOM_BREATHING: f32 = 4.0;

/// Total non-content vertical chrome reserved inside a sticky note card so the scroll viewport
/// never clips the last visible line behind the bottom interactive toolbar.
pub const PIN_NOTE_CHROME_H: f32 = PIN_NOTE_CARD_PAD_TOP
    + PIN_NOTE_CARD_PAD_BOTTOM
    + PIN_NOTE_HEADER_H
    + PIN_NOTE_FOOTER_H
    + PIN_NOTE_GAP * 2.0
    + PIN_NOTE_WELL_PAD_TOP
    + PIN_NOTE_WELL_PAD_BOTTOM;

pub const PIN_COLOR_BASE_W: f32 = 248.0;
pub const PIN_COLOR_BASE_H: f32 = 196.0;
pub const PIN_COLOR_MIN_W: f32 = 220.0;
pub const PIN_COLOR_MIN_H: f32 = 172.0;

/// Declarative window style contract for pinned desktop stickers.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PinWindowStyleSpec {
    pub outer_margin: f32,
    pub card_radius: f32,
    pub slot_radius: f32,
    pub uses_native_drag_control_area: bool,
    pub chrome_height_note: f32,
}

/// Returns the single-source-of-truth window style parameters shared by sizing, rendering, and tests.
pub const fn pin_window_style_spec() -> PinWindowStyleSpec {
    PinWindowStyleSpec {
        outer_margin: PIN_WINDOW_MARGIN,
        card_radius: PIN_CARD_RADIUS,
        slot_radius: PIN_SLOT_RADIUS,
        uses_native_drag_control_area: true,
        chrome_height_note: PIN_NOTE_CHROME_H,
    }
}

/// Computes `(font_px, line_px)` for sticky note body text at the given zoom scale.
pub fn compute_note_typography(scale: f32) -> (f32, f32) {
    let font_px = (10.5 * scale.clamp(0.75, 1.80)).round();
    let line_px = (font_px * 1.52).round().max(font_px + 4.5);
    (font_px, line_px)
}

/// Estimates visual wrapped line count for mixed CJK/ASCII note content inside a line budget
/// measured in full-width CJK character units.
pub fn estimate_wrapped_line_count(text: &str, max_units_per_line: f32) -> usize {
    let budget = max_units_per_line.max(8.0);
    let mut total_lines: usize = 0;

    for raw_line in text.split('\n') {
        let trimmed_cr = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        if trimmed_cr.is_empty() {
            total_lines += 1;
            continue;
        }
        let mut units = 0.0_f32;
        for ch in trimmed_cr.chars() {
            units += if ch == '\t' {
                2.0
            } else if ch.is_ascii() {
                0.58
            } else {
                1.0
            };
        }
        total_lines += ((units / budget).ceil() as usize).max(1);
    }

    total_lines.max(1)
}

/// Computes the exact initial height for a text/code note card aligned to integer text lines so
/// the final visible line is never sliced in half by the bottom action bar.
pub fn compute_note_card_height(estimated_lines: usize) -> f32 {
    let style = pin_window_style_spec();
    let (_, base_line_px) = compute_note_typography(1.0);
    let visible_rows = estimated_lines.clamp(3, 12) as f32;
    let ideal = style.chrome_height_note + visible_rows * base_line_px + PIN_NOTE_BOTTOM_BREATHING;
    ideal.ceil().clamp(PIN_NOTE_MIN_H, PIN_NOTE_MAX_H)
}

/// Computes the initial logical `(width, height)` for a pinned image sticker preserving aspect ratio
/// inside the `p=[7,8,8,8]` white frame and header bar.
pub fn compute_pin_image_base_size(orig_w: u32, orig_h: u32) -> (f32, f32) {
    let w = orig_w.max(1) as f32;
    let h = orig_h.max(1) as f32;
    let fit = (PIN_IMG_BASE_MAX_W / w)
        .min(PIN_IMG_BASE_MAX_H / h)
        .min(1.0);
    let mut slot_w = (w * fit).round();
    let mut slot_h = (h * fit).round();
    let min_dim = slot_w.min(slot_h).max(1.0);
    let min_slot = PIN_IMG_BASE_MIN_SIDE - PIN_IMG_CHROME_W;
    if min_dim < min_slot {
        let up = (min_slot / min_dim)
            .min(PIN_IMG_BASE_MAX_W / slot_w.max(1.0))
            .min(PIN_IMG_BASE_MAX_H / slot_h.max(1.0));
        slot_w = (slot_w * up).round().clamp(min_slot, PIN_IMG_BASE_MAX_W);
        slot_h = (slot_h * up).round().clamp(100.0, PIN_IMG_BASE_MAX_H);
    }
    (
        (slot_w + PIN_IMG_CHROME_W).max(180.0),
        (slot_h + PIN_IMG_CHROME_H).max(148.0),
    )
}

/// Computes initial logical `(width, height)` for a pinned sticker window based on item kind.
pub fn compute_pin_base_size(
    item: &ClipItem,
    prepared: &PreparedPreview,
    image_dims: (u32, u32),
) -> (f32, f32) {
    match item.summary.kind {
        ClipKind::Image => compute_pin_image_base_size(image_dims.0, image_dims.1),
        ClipKind::Text | ClipKind::RichText if item.summary.subtype == SmartSubtype::Color => {
            (PIN_COLOR_BASE_W, PIN_COLOR_BASE_H)
        }
        ClipKind::Files => {
            let rows = prepared.file_entries.len().clamp(1, 6) as f32;
            let file_h = (PIN_NOTE_CHROME_H + rows * 26.0 + PIN_NOTE_BOTTOM_BREATHING)
                .ceil()
                .clamp(PIN_NOTE_MIN_H, 296.0);
            (PIN_NOTE_BASE_W, file_h)
        }
        ClipKind::Text | ClipKind::RichText => {
            let content_w = PIN_NOTE_BASE_W - PIN_NOTE_CARD_PAD_X * 2.0 - PIN_NOTE_WELL_PAD_X * 2.0;
            let (font_px, _) = compute_note_typography(1.0);
            let max_units = (content_w / font_px).max(14.0);
            let estimated_lines = match item.summary.subtype {
                SmartSubtype::Json | SmartSubtype::Code | SmartSubtype::Jwt => {
                    let wrapped = if prepared.code_visible.is_empty() {
                        prepared.code_total_lines
                    } else {
                        estimate_wrapped_line_count(&prepared.code_visible, max_units)
                    };
                    wrapped.max(prepared.code_total_lines)
                }
                _ => {
                    let sample = if item.full_text.is_empty() {
                        item.summary.preview_text.as_str()
                    } else {
                        item.full_text.as_str()
                    };
                    let snippet: String = sample.chars().take(1200).collect();
                    estimate_wrapped_line_count(&snippet, max_units).max(prepared.line_count)
                }
            };
            (PIN_NOTE_BASE_W, compute_note_card_height(estimated_lines))
        }
    }
}

/// Computes scaled visual `(width, height)` enforcing toolbar-safe minimum dimensions per sticker type.
pub fn compute_visual_size(
    kind: ClipKind,
    subtype: SmartSubtype,
    base_w: f32,
    base_h: f32,
    scale: f32,
) -> (f32, f32) {
    let clamped_scale = scale.clamp(PIN_SCALE_MIN, PIN_SCALE_MAX);
    let raw_w = (base_w * clamped_scale).round();
    let raw_h = (base_h * clamped_scale).round();
    match kind {
        ClipKind::Image => (raw_w.max(168.0), raw_h.max(132.0)),
        ClipKind::Text | ClipKind::RichText if subtype == SmartSubtype::Color => {
            (raw_w.max(PIN_COLOR_MIN_W), raw_h.max(PIN_COLOR_MIN_H))
        }
        _ => (raw_w.max(PIN_NOTE_MIN_W), raw_h.max(PIN_NOTE_MIN_H)),
    }
}

/// Computes a derived soft-tint `#RRGGBB` hex string and `(bg_hsla, fg_hsla)` pair by blending
/// `raw_hex` toward white (`90%` in light themes) or deep slate (`82%` in dark themes).
pub fn derive_soft_tint_swatch(
    raw_hex: &str,
    is_dark: bool,
    fallback_fg: Hsla,
) -> (String, Hsla, Hsla) {
    let parsed = raw_hex
        .trim()
        .strip_prefix('#')
        .filter(|s| s.len() >= 6)
        .and_then(|s| u32::from_str_radix(&s[..6], 16).ok());
    let Some(rgb) = parsed else {
        let hex_out = if is_dark {
            "#1E293B".to_owned()
        } else {
            "#E7F0FF".to_owned()
        };
        let bg = rgba_u32(if is_dark { 0x1E293B } else { 0xE7F0FF }, 1.0);
        return (hex_out, bg, fallback_fg);
    };

    let r = ((rgb >> 16) & 0xFF) as f32;
    let g = ((rgb >> 8) & 0xFF) as f32;
    let b = (rgb & 0xFF) as f32;

    let (tr, tg, tb) = if is_dark {
        let base_r = 20.0;
        let base_g = 23.0;
        let base_b = 29.0;
        (
            (r * 0.22 + base_r * 0.78).round().clamp(0.0, 255.0) as u8,
            (g * 0.22 + base_g * 0.78).round().clamp(0.0, 255.0) as u8,
            (b * 0.22 + base_b * 0.78).round().clamp(0.0, 255.0) as u8,
        )
    } else {
        (
            (r * 0.11 + 255.0 * 0.89).round().clamp(0.0, 255.0) as u8,
            (g * 0.11 + 255.0 * 0.89).round().clamp(0.0, 255.0) as u8,
            (b * 0.11 + 255.0 * 0.89).round().clamp(0.0, 255.0) as u8,
        )
    };
    let soft_hex = format!("#{tr:02X}{tg:02X}{tb:02X}");
    let soft_bg: Hsla = Rgba {
        r: f32::from(tr) / 255.0,
        g: f32::from(tg) / 255.0,
        b: f32::from(tb) / 255.0,
        a: 1.0,
    }
    .into();
    let fg: Hsla = if is_dark {
        Rgba {
            r: (r * 0.65 + 255.0 * 0.35).clamp(0.0, 255.0) / 255.0,
            g: (g * 0.65 + 255.0 * 0.35).clamp(0.0, 255.0) / 255.0,
            b: (b * 0.65 + 255.0 * 0.35).clamp(0.0, 255.0) / 255.0,
            a: 1.0,
        }
        .into()
    } else {
        Rgba {
            r: (r * 0.88).clamp(0.0, 255.0) / 255.0,
            g: (g * 0.88).clamp(0.0, 255.0) / 255.0,
            b: (b * 0.88).clamp(0.0, 255.0) / 255.0,
            a: 1.0,
        }
        .into()
    };
    (soft_hex, soft_bg, fg)
}

fn rgba_u32(hex: u32, alpha: f32) -> Hsla {
    Rgba {
        r: ((hex >> 16) & 0xFF) as f32 / 255.0,
        g: ((hex >> 8) & 0xFF) as f32 / 255.0,
        b: (hex & 0xFF) as f32 / 255.0,
        a: alpha,
    }
    .into()
}

/// Steps the sticker zoom scale smoothly within `[PIN_SCALE_MIN, PIN_SCALE_MAX]`.
pub fn step_pin_scale(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_SCALE_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_SCALE_MIN, PIN_SCALE_MAX)
}

/// Steps the sticker opacity smoothly within `[PIN_OPACITY_MIN, PIN_OPACITY_MAX]`.
pub fn step_pin_opacity(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_OPACITY_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
}

/// Cycles clickable opacity presets `100% -> 80% -> 60% -> 40% -> 100%`.
pub fn cycle_pin_opacity(current: f32) -> f32 {
    for preset in PIN_OPACITY_PRESETS {
        if current > preset + 0.03 {
            return preset;
        }
    }
    PIN_OPACITY_PRESETS[0]
}

/// Computes a staggered `(dx, dy)` pixel offset so simultaneous stickers never stack identically.
pub fn next_cascade_offset(seq: u64) -> (f32, f32) {
    let slot = (seq % 6) as f32;
    (slot * 28.0, slot * 28.0)
}

/// Computes total window bounds `(total_w, total_h)` including the compact sticker shadow margin.
pub fn pin_window_total_size(base_w: f32, base_h: f32) -> (Pixels, Pixels) {
    let pad = pin_window_style_spec().outer_margin * 2.0;
    (px(base_w + pad), px(base_h + pad))
}

/// Scales a sticker's logical base dimensions by the user's global `UiScale` factor while keeping
/// compact cards readable and large images bounded cleanly on desktop screens.
pub fn scale_pin_base_size_for_ui_scale(base_w: f32, base_h: f32, ui_scale: f32) -> (f32, f32) {
    let scale = if ui_scale.is_finite() && ui_scale > 0.0 {
        ui_scale.clamp(0.75, 1.6)
    } else {
        1.0
    };
    let w = (base_w * scale).round().clamp(140.0, 960.0);
    let h = (base_h * scale).round().clamp(110.0, 760.0);
    (w, h)
}

/// Returns `true` when `latest` carries updated OCR text, body text, preview text, or alias
/// relative to `current` so an open desktop sticker must re-prepare and re-render.
pub fn clip_item_needs_sticker_refresh(current: &ClipItem, latest: &ClipItem) -> bool {
    current.summary.id == latest.summary.id
        && (current.summary.ocr_text != latest.summary.ocr_text
            || current.summary.derived_text != latest.summary.derived_text
            || current.summary.preview_text != latest.summary.preview_text
            || current.summary.alias != latest.summary.alias
            || current.full_text != latest.full_text)
}

/// Decodes an inline `data:image/...;base64,...` text clip into a [`CachedGpuImage`] and dimensions
/// when pinning a Base64 data-URI image clip onto the desktop.
pub(super) fn decode_sticker_data_uri_image(item: &ClipItem) -> Option<(CachedGpuImage, u32, u32)> {
    if item.summary.subtype != SmartSubtype::Base64 {
        return None;
    }
    let raw = if item.full_text.is_empty() {
        item.summary.preview_text.trim()
    } else {
        item.full_text.trim()
    };
    let (mime_sub, b64_body) = parse_data_image_uri(raw)?;
    let bytes = decode_base64_bytes(b64_body)?;
    let format = match mime_sub {
        "png" => ImageFormat::Png,
        "jpeg" | "jpg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        _ => return None,
    };
    if format != ImageFormat::Gif
        && let Some(bounded) = cbx_storage::decode_image_to_bgra_for_gpu(&bytes, FULL_GPU_MAX_EDGE)
        && let Some(img) =
            CachedGpuImage::from_bgra_image(bounded.out_w, bounded.out_h, bounded.bgra)
    {
        return Some((img, bounded.orig_w, bounded.orig_h));
    }
    let (w, h) = png_dimensions(&bytes).unwrap_or((360, 240));
    Some((
        CachedGpuImage::Encoded(Arc::new(Image::from_bytes(format, bytes))),
        w,
        h,
    ))
}

/// Payload snapshot pinned onto the desktop in an independent always-on-top borderless window.
#[derive(Clone)]
pub struct PinStickerPayload {
    pub sticker_id: u64,
    pub item: Rc<ClipItem>,
    pub prepared: Rc<PreparedPreview>,
    pub image: Option<CachedGpuImage>,
    pub source_bgra: Option<(u32, u32, Vec<u8>)>,
    pub mode: PinStickerMode,
    pub native_handle: Option<NativeWindowHandle>,
    pub base_w: f32,
    pub base_h: f32,
}

pub(super) type CloseStickerCallback = Rc<dyn Fn(u64, &mut App)>;
pub(super) type CloseAllStickersCallback = Rc<dyn Fn(&mut App)>;

/// Independent borderless always-on-top sticker window ("Pin to Screen").
///
/// Supports `FramelessCapture` 1:1 image stickers (zero title bar, 1px border, soft shadow,
/// R/H/V transforms, ghost click-through, and right-click context menu) alongside `Card`
/// syntax-highlighted code/text/file notes and WCAG color swatch cards.
pub struct PinStickerView {
    pub(super) runtime: Rc<AppRuntime>,
    pub(super) payload: PinStickerPayload,
    pub(super) note_textarea: Entity<TextareaState>,
    pub(super) on_close: CloseStickerCallback,
    pub(super) on_close_all: CloseAllStickersCallback,
    pub(super) focus_handle: FocusHandle,
    pub(super) palette: ThemePalette,
    pub(super) scale: f32,
    pub(super) opacity: f32,
    pub(super) pre_ghost_opacity: f32,
    pub(super) rotation_quarter_turns: u8,
    pub(super) flip_h: bool,
    pub(super) flip_v: bool,
    pub(super) click_through: bool,
    pub(super) context_menu_pos: Option<(f32, f32)>,
    pub(super) editing_annotations: bool,
    pub(super) annotation_dragging: bool,
    pub(super) annotations: AnnotationFsm,
    pub(super) ocr_overlay: StickerOcrState,
    pub(super) card_hovered: bool,
    pub(super) toolbar_hovered: bool,
    pub(super) code_selecting: bool,
    pub(super) copied_feedback: Option<(String, Instant)>,
}

fn initial_pin_note_text(payload: &PinStickerPayload) -> String {
    let summary = &payload.item.summary;
    if summary.kind == ClipKind::Image
        || summary.kind == ClipKind::Files
        || summary.subtype == SmartSubtype::Color
    {
        return String::new();
    }
    let is_code = matches!(summary.subtype, SmartSubtype::Code | SmartSubtype::Json);
    if is_code && !payload.prepared.code_visible.is_empty() {
        payload.prepared.code_visible.clone()
    } else if payload.item.full_text.is_empty() {
        summary.preview_text.clone()
    } else {
        payload.item.full_text.chars().take(4000).collect()
    }
}

impl Focusable for PinStickerView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PinStickerView {
    pub fn new(
        runtime: Rc<AppRuntime>,
        payload: PinStickerPayload,
        on_close: CloseStickerCallback,
        on_close_all: CloseAllStickersCallback,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> Self {
        let cfg = runtime.snapshot_config();
        let palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        let initial_opacity = (f32::from(cfg.portable.pin_default_opacity_percent.clamp(20, 100))
            / 100.0)
            .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        let initial_text = initial_pin_note_text(&payload);
        let note_textarea = cx.new(|cx| {
            TextareaState::new(window, cx)
                .soft_wrap(true)
                .default_value(initial_text)
        });
        let focus_handle = cx.focus_handle();
        focus_raw_handle(&focus_handle, window, cx);
        Self {
            runtime,
            payload,
            note_textarea,
            on_close,
            on_close_all,
            focus_handle,
            palette,
            scale: 1.0,
            opacity: initial_opacity,
            pre_ghost_opacity: initial_opacity,
            rotation_quarter_turns: 0,
            flip_h: false,
            flip_v: false,
            click_through: false,
            context_menu_pos: None,
            editing_annotations: false,
            annotation_dragging: false,
            annotations: AnnotationFsm::new(),
            ocr_overlay: StickerOcrState::default(),
            card_hovered: false,
            toolbar_hovered: false,
            code_selecting: false,
            copied_feedback: None,
        }
    }

    pub fn sync_theme(&mut self, window: &Window, cx: &mut Context<'_, Self>) {
        let cfg = self.runtime.snapshot_config();
        self.palette = ThemePalette::resolve_for_config(&cfg, window.appearance());
        cx.notify();
    }

    pub fn item_id(&self) -> ClipItemId {
        self.payload.item.summary.id
    }

    /// Refreshes this live sticker when background OCR or inline editing updates the underlying
    /// clip item in storage so image stickers receive newly recognized OCR text immediately.
    pub fn refresh_from_item(
        &mut self,
        latest: ClipItem,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        if !clip_item_needs_sticker_refresh(&self.payload.item, &latest) {
            return false;
        }
        let prepared = PreparedPreview::from_item(&latest);
        self.payload.item = Rc::new(latest);
        self.payload.prepared = Rc::new(prepared);
        let next_text = initial_pin_note_text(&self.payload);
        if !next_text.is_empty() {
            sync_readonly_textarea(&self.note_textarea, &next_text, window, cx);
        }
        cx.notify();
        true
    }

    /// Explicitly drops any GPU texture retained by this sticker window upon dismissal.
    pub(super) fn release_gpu_resources(&mut self, window: Option<&mut Window>, cx: &mut App) {
        if let Some(image) = self.payload.image.take() {
            release_gpu_image(image, window, cx);
        }
    }

    /// Re-uploads the transformed BGRA buffer to the GPU when a hidden sticker becomes visible.
    pub(super) fn restore_gpu_resources(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.image.is_none() && self.payload.source_bgra.is_some() {
            self.rebuild_transformed_gpu_image(window, cx);
        }
    }

    pub(super) fn visual_size(&self) -> (f32, f32) {
        if self.payload.mode == PinStickerMode::FramelessCapture {
            let (bw, bh) = if self.rotation_quarter_turns % 2 == 1 {
                (self.payload.base_h, self.payload.base_w)
            } else {
                (self.payload.base_w, self.payload.base_h)
            };
            return (
                (bw * self.scale).round().max(24.0),
                (bh * self.scale).round().max(24.0),
            );
        }
        compute_visual_size(
            self.payload.item.summary.kind,
            self.payload.item.summary.subtype,
            self.payload.base_w,
            self.payload.base_h,
            self.scale,
        )
    }

    pub(super) fn apply_window_size(&self, window: &mut Window) {
        let (w, h) = self.visual_size();
        let (total_w, total_h) = pin_window_total_size(w, h);
        window.resize(size(total_w, total_h));
    }

    pub(super) fn adjust_scale(
        &mut self,
        delta_steps: f32,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let next = step_pin_scale(self.scale, delta_steps);
        if (next - self.scale).abs() > 0.001 {
            self.scale = next;
            self.apply_window_size(window);
            cx.notify();
        }
    }

    pub(super) fn reset_scale_only(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if (self.scale - 1.0).abs() > 0.001 {
            self.scale = 1.0;
            self.apply_window_size(window);
            cx.notify();
        }
    }

    pub(super) fn rebuild_transformed_gpu_image(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((src_w, src_h, ref src_bgra)) = self.payload.source_bgra else {
            return;
        };
        let Some((out_w, out_h, out_bgra)) = transform_bgra_pixels(
            src_w,
            src_h,
            src_bgra,
            self.rotation_quarter_turns,
            self.flip_h,
            self.flip_v,
        ) else {
            return;
        };
        let final_bgra = if self.editing_annotations {
            let marks = self.annotations.all_items();
            composite_annotations_for_preview(
                out_w,
                out_h,
                &out_bgra,
                &marks,
                self.annotations.selected_id,
            )
        } else {
            out_bgra
        };
        if !self.editing_annotations {
            self.ocr_overlay.invalidate_cache();
        }
        if let Some(next_img) = CachedGpuImage::from_bgra_image(out_w, out_h, final_bgra)
            && let Some(old_img) = self.payload.image.replace(next_img)
        {
            release_gpu_image(old_img, Some(window), cx);
        }
    }

    pub(super) fn enter_or_toggle_annotation_editor(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.payload.item.summary.kind != ClipKind::Image || self.payload.source_bgra.is_none() {
            return;
        }
        self.editing_annotations = !self.editing_annotations;
        self.annotation_dragging = false;
        self.context_menu_pos = None;
        if self.editing_annotations {
            if self.annotations.tool == AnnotationTool::Select {
                self.annotations.set_tool(AnnotationTool::Rect);
            }
        } else {
            self.annotations = AnnotationFsm::new();
        }
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    /// Commits annotations onto the sticker BGRA buffer, updates its GPU texture, and copies PNG.
    pub(super) fn commit_annotations_and_copy(
        &mut self,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let Some((src_w, src_h, ref src_bgra)) = self.payload.source_bgra else {
            self.editing_annotations = false;
            return;
        };
        let Some((out_w, out_h, base_bgra)) = transform_bgra_pixels(
            src_w,
            src_h,
            src_bgra,
            self.rotation_quarter_turns,
            self.flip_h,
            self.flip_v,
        ) else {
            self.editing_annotations = false;
            return;
        };
        let composited =
            composite_annotations_onto_bgra(out_w, out_h, &base_bgra, &self.annotations.items);
        self.payload.source_bgra = Some((out_w, out_h, composited.clone()));
        self.rotation_quarter_turns = 0;
        self.flip_h = false;
        self.flip_v = false;
        self.editing_annotations = false;
        self.annotation_dragging = false;
        self.annotations = AnnotationFsm::new();
        if let Some(next_img) = CachedGpuImage::from_bgra_image(out_w, out_h, composited.clone())
            && let Some(old_img) = self.payload.image.replace(next_img)
        {
            release_gpu_image(old_img, Some(window), cx);
        }
        self.set_copied_toast(t!("pin.copied").into_owned(), cx);

        let host = Arc::clone(&self.runtime.host);
        let sink = self.runtime.event_sink();
        let sink_err = sink.clone();
        let _ = crate::runtime::worker_supervisor::spawn_tracked_task(
            "cbx-sticker-annotation-copy",
            move || match encode_bgra_to_png_bytes(out_w, out_h, &composited) {
                Ok(png_bytes) => {
                    let payload = ClipboardPayload::Image {
                        png_bytes,
                        width: out_w,
                        height: out_h,
                    };
                    if let Err(err) = host.write_clipboard_payload(&payload) {
                        tracing::warn!(error = %err, "annotated sticker copy failed");
                        sink.push_toast(
                            t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(error = %err, "annotated sticker PNG encode failed");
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
        cx.notify();
    }

    fn event_pos_to_annotation_point(&self, px_x: f32, px_y: f32) -> Option<AnnotationPoint> {
        let (src_w, src_h, _) = self.payload.source_bgra.as_ref()?;
        let (img_w, img_h) = if self.rotation_quarter_turns % 2 == 1 {
            (*src_h as f32, *src_w as f32)
        } else {
            (*src_w as f32, *src_h as f32)
        };
        let (vis_w, vis_h) = self.visual_size();
        let lx = (px_x - PIN_WINDOW_MARGIN).clamp(0.0, vis_w);
        let ly = (px_y - PIN_WINDOW_MARGIN).clamp(0.0, vis_h);
        Some(AnnotationPoint::new(
            (lx / vis_w.max(1.0)) * img_w,
            (ly / vis_h.max(1.0)) * img_h,
        ))
    }

    pub(super) fn rotate_90_cw(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        self.rotation_quarter_turns = (self.rotation_quarter_turns + 1) % 4;
        self.rebuild_transformed_gpu_image(window, cx);
        self.apply_window_size(window);
        cx.notify();
    }

    pub(super) fn toggle_flip_h(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        self.flip_h = !self.flip_h;
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_flip_v(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        if self.payload.item.summary.kind != ClipKind::Image {
            return;
        }
        self.flip_v = !self.flip_v;
        self.rebuild_transformed_gpu_image(window, cx);
        cx.notify();
    }

    /// Toggles OS ghost click-through mode, dropping opacity to ~60% while active.
    pub(crate) fn set_click_through(&mut self, enabled: bool, cx: &mut Context<'_, Self>) {
        if self.click_through == enabled {
            return;
        }
        self.click_through = enabled;
        if let Some(native) = self.payload.native_handle {
            let _ = self
                .runtime
                .platform
                .window_frame
                .set_window_click_through(native, enabled);
        }
        if enabled {
            self.pre_ghost_opacity = self.opacity;
            self.opacity = PIN_GHOST_OPACITY;
            self.context_menu_pos = None;
        } else {
            self.opacity = self
                .pre_ghost_opacity
                .clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX);
        }
        cx.notify();
    }

    pub(super) fn reset_view(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let transform_changed = self.rotation_quarter_turns != 0 || self.flip_h || self.flip_v;
        let changed = (self.scale - 1.0).abs() > 0.001
            || (self.opacity - 1.0).abs() > 0.001
            || transform_changed
            || self.click_through;
        self.scale = 1.0;
        self.opacity = 1.0;
        self.pre_ghost_opacity = 1.0;
        self.rotation_quarter_turns = 0;
        self.flip_h = false;
        self.flip_v = false;
        if self.click_through {
            self.click_through = false;
            if let Some(native) = self.payload.native_handle {
                let _ = self
                    .runtime
                    .platform
                    .window_frame
                    .set_window_click_through(native, false);
            }
        }
        if transform_changed {
            self.rebuild_transformed_gpu_image(window, cx);
        }
        if changed {
            self.apply_window_size(window);
            cx.notify();
        }
    }

    pub(super) fn save_png_to_disk(&mut self, cx: &mut Context<'_, Self>) {
        let item_id = self.payload.item.summary.id;
        let source_bgra = self.payload.source_bgra.clone();
        let (rot, fh, fv) = (self.rotation_quarter_turns, self.flip_h, self.flip_v);
        let pending_marks = if self.editing_annotations {
            self.annotations.all_items()
        } else {
            Vec::new()
        };
        let fallback_png = if source_bgra.is_none() {
            match self.runtime.engine.load_paste_payload(item_id, false) {
                Ok(ClipboardPayload::Image { png_bytes, .. }) => Some(png_bytes),
                _ => return,
            }
        } else {
            None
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
                    let png_bytes = if let Some((sw, sh, bgra)) = source_bgra {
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
                    } else if let Some(raw) = fallback_png {
                        raw
                    } else {
                        return;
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

    pub(super) fn close_all_stickers(&mut self, cx: &mut Context<'_, Self>) {
        let on_close_all = Rc::clone(&self.on_close_all);
        cx.defer(move |cx| {
            on_close_all(cx);
        });
    }

    pub(super) fn cycle_opacity(&mut self, cx: &mut Context<'_, Self>) {
        let next = cycle_pin_opacity(self.opacity);
        if (next - self.opacity).abs() > 0.001 {
            self.opacity = next;
            cx.notify();
        }
    }

    pub(super) fn is_image_toolbar_visible(&self) -> bool {
        self.card_hovered || self.toolbar_hovered || self.copied_feedback.is_some()
    }

    pub(super) fn close_self(&mut self, window: &mut Window, cx: &mut Context<'_, Self>) {
        let sid = self.payload.sticker_id;
        let on_close = Rc::clone(&self.on_close);
        self.release_gpu_resources(Some(window), cx);
        window.remove_window();
        cx.defer(move |cx| {
            on_close(sid, cx);
        });
    }

    pub(super) fn set_copied_toast(&mut self, msg: String, cx: &mut Context<'_, Self>) {
        let now = Instant::now();
        self.copied_feedback = Some((msg, now));
        cx.notify();
        cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(1400))
                .await;
            let _ = weak.update(cx, |this, cx| {
                if this
                    .copied_feedback
                    .as_ref()
                    .is_some_and(|(_, ts)| *ts == now)
                {
                    this.copied_feedback = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    pub(super) fn copy_primary_content(&mut self, cx: &mut Context<'_, Self>) {
        if let Some(selected) = selected_textarea_snippet(&self.note_textarea, cx) {
            self.copy_plain_snippet(selected, cx);
            return;
        }
        let id = self.payload.item.summary.id;
        if self.runtime.execute_paste(id, false, true).is_ok() {
            self.set_copied_toast(t!("pin.copied").into_owned(), cx);
        }
    }

    pub(super) fn copy_plain_snippet(&mut self, text: String, cx: &mut Context<'_, Self>) {
        let payload = ClipboardPayload::Text { plain: text };
        if self.runtime.write_clipboard_with_copy_cue(&payload).is_ok() {
            self.set_copied_toast(t!("pin.copied").into_owned(), cx);
        }
    }

    pub(super) fn handle_key_down(
        &mut self,
        ev: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let key = ev.keystroke.key.as_str();
        let secondary = ev.keystroke.modifiers.secondary(cx);
        let cmd_or_ctrl = ev.keystroke.modifiers.platform || ev.keystroke.modifiers.control;
        if self.editing_annotations
            && self.annotations.is_selected_text()
            && !cmd_or_ctrl
            && !matches!(key, "escape" | "enter" | "tab")
        {
            let edited = if key == "backspace" {
                self.annotations.pop_char_from_selected_text() || self.annotations.delete_selected()
            } else {
                ev.keystroke
                    .key_char
                    .as_deref()
                    .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
                    .is_some_and(|s| self.annotations.append_text_to_selected(s))
            };
            if edited {
                self.rebuild_transformed_gpu_image(window, cx);
                cx.notify();
                cx.stop_propagation();
                return;
            }
        }
        let mut handled = true;
        if self.editing_annotations {
            let changed = match key {
                "z" | "Z" if secondary && ev.keystroke.modifiers.shift => self.annotations.redo(),
                "z" | "Z" if secondary => self.annotations.undo(),
                "backspace" | "delete" => self.annotations.delete_selected(),
                "=" | "+" if !secondary => self.annotations.scale_selected_arrow(1.0),
                "-" if !secondary => self.annotations.scale_selected_arrow(-1.0),
                _ => {
                    handled = false;
                    false
                }
            };
            if handled {
                if changed {
                    self.rebuild_transformed_gpu_image(window, cx);
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            handled = true;
        }
        match key {
            "space" if !secondary => self.enter_or_toggle_annotation_editor(window, cx),
            "enter" if self.editing_annotations => self.commit_annotations_and_copy(window, cx),
            "escape" if self.editing_annotations => {
                self.enter_or_toggle_annotation_editor(window, cx)
            }
            "escape" if self.ocr_overlay.active => {
                self.ocr_overlay.close();
                cx.notify();
            }
            "escape" if self.context_menu_pos.is_some() => {
                self.context_menu_pos = None;
                cx.notify();
            }
            "escape" => self.close_self(window, cx),
            "c" if secondary && self.ocr_overlay.active => {
                let _ = self.copy_sticker_ocr_selection(cx);
            }
            "c" if secondary => self.copy_primary_content(cx),
            "s" if secondary && self.payload.item.summary.kind == ClipKind::Image => {
                self.save_png_to_disk(cx);
            }
            "o" | "O" if !secondary => self.toggle_sticker_ocr_overlay(cx),
            "b" | "B" if !secondary => self.toggle_frameless_mode(window, cx),
            "x" | "X" if !secondary => self.set_click_through(!self.click_through, cx),
            "0" if cmd_or_ctrl => self.reset_view(window, cx),
            "r" | "R" if !secondary => self.rotate_90_cw(window, cx),
            "h" | "H" if !secondary => self.toggle_flip_h(window, cx),
            "v" | "V" if !secondary => self.toggle_flip_v(window, cx),
            "=" | "+" if secondary => self.adjust_scale(1.0, window, cx),
            "-" if secondary => self.adjust_scale(-1.0, window, cx),
            _ => handled = false,
        }
        if handled {
            cx.stop_propagation();
        }
    }

    pub(super) fn handle_scroll_wheel(
        &mut self,
        ev: &ScrollEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        let dy = match ev.delta {
            ScrollDelta::Lines(p) => p.y,
            ScrollDelta::Pixels(p) => f32::from(p.y) / 36.0,
        };
        if dy.abs() < 0.01 {
            return;
        }
        let step_dir = if dy > 0.0 { 1.0 } else { -1.0 };
        if self.editing_annotations {
            if self.annotations.adjust_wheel_with_selection(step_dir) {
                self.rebuild_transformed_gpu_image(window, cx);
            }
            cx.notify();
            cx.stop_propagation();
            return;
        }
        let ctrl_or_cmd = ev.modifiers.control || ev.modifiers.platform;
        if ctrl_or_cmd {
            let next = step_pin_opacity(self.opacity, step_dir);
            if (next - self.opacity).abs() > 0.001 {
                self.opacity = next;
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }

        // Plain wheel zooms image and color stickers directly; for text/code/file notes,
        // Shift+wheel zooms so regular wheel scrolling moves smoothly through long note bodies.
        let is_zoomable_directly = self.payload.item.summary.kind == ClipKind::Image
            || self.payload.item.summary.subtype == SmartSubtype::Color;
        if is_zoomable_directly || ev.modifiers.shift {
            self.adjust_scale(step_dir, window, cx);
            cx.stop_propagation();
        }
    }

    pub(super) fn handle_card_mouse_down(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        focus_raw_handle(&self.focus_handle, window, cx);
        if self.editing_annotations {
            if let Some(pt) = self
                .event_pos_to_annotation_point(f32::from(ev.position.x), f32::from(ev.position.y))
            {
                self.annotation_dragging = true;
                self.annotations.pointer_down(pt);
                self.rebuild_transformed_gpu_image(window, cx);
                cx.notify();
            }
            cx.stop_propagation();
            return;
        }
        if self.context_menu_pos.is_some() {
            self.context_menu_pos = None;
            cx.notify();
            cx.stop_propagation();
            return;
        }
        if ev.click_count >= 2 {
            if self
                .runtime
                .snapshot_config()
                .portable
                .pin_double_click_close
            {
                self.close_self(window, cx);
            }
            cx.stop_propagation();
            return;
        }
        start_sticker_window_drag(window);
    }

    pub(super) fn handle_card_mouse_move(
        &mut self,
        ev: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.editing_annotations
            && self.annotation_dragging
            && let Some(pt) = self
                .event_pos_to_annotation_point(f32::from(ev.position.x), f32::from(ev.position.y))
        {
            self.annotations.pointer_move(pt);
            self.rebuild_transformed_gpu_image(window, cx);
            cx.notify();
        }
    }

    pub(super) fn handle_card_mouse_up(
        &mut self,
        _ev: &MouseUpEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if self.editing_annotations && self.annotation_dragging {
            self.annotation_dragging = false;
            self.annotations.pointer_up();
            self.rebuild_transformed_gpu_image(window, cx);
            cx.notify();
        }
    }

    pub(super) fn handle_card_right_click(
        &mut self,
        ev: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        focus_raw_handle(&self.focus_handle, window, cx);
        let lx = (f32::from(ev.position.x) - PIN_WINDOW_MARGIN).max(4.0);
        let ly = (f32::from(ev.position.y) - PIN_WINDOW_MARGIN).max(4.0);
        self.context_menu_pos = Some((lx, ly));
        cx.notify();
        cx.stop_propagation();
    }
}

/// Builds the clean, compact two-layer drop shadow surrounding pinned sticker cards without muddy outer halos.
pub(super) fn pin_sticker_shadows(is_dark: bool) -> Vec<BoxShadow> {
    let base_hex = if is_dark { 0x000000 } else { 0x0F172A };
    let (a1, a2) = if is_dark { (0.34, 0.18) } else { (0.07, 0.035) };
    vec![
        BoxShadow {
            color: rgba_u32(base_hex, a1),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(11.0),
            spread_radius: px(-2.0),
            inset: false,
        },
        BoxShadow {
            color: rgba_u32(base_hex, a2),
            offset: point(px(0.0), px(1.0)),
            blur_radius: px(3.0),
            spread_radius: px(0.0),
            inset: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use cbx_model::{ClipItemId, ClipSummary};

    use super::*;

    fn make_text_item(text: &str, subtype: SmartSubtype) -> ClipItem {
        ClipItem {
            summary: ClipSummary {
                id: ClipItemId(1),
                content_hash: "test-hash".to_owned(),
                kind: ClipKind::Text,
                subtype,
                detected_lang: None,
                preview_text: text.chars().take(120).collect(),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("Notepad".to_owned()),
                is_favorite: false,
                pin_order: None,
                group_id: None,
                use_count: 1,
                byte_size: text.len() as u64,
                meta_json: "{}".to_owned(),
                created_at_ms: 0,
                updated_at_ms: 0,
                sync_uuid: String::new(),
                derived_text: None,
                has_native_formats: false,
                tags: Vec::new(),
                match_snippet: None,
            },
            full_text: text.to_owned(),
            formats: Vec::new(),
        }
    }

    #[test]
    fn pin_window_style_matches_sticker_radii_and_shadow_margin() {
        let spec = pin_window_style_spec();
        assert_eq!(spec.outer_margin, PIN_WINDOW_MARGIN);
        assert!(spec.outer_margin > 0.0 && spec.outer_margin <= 20.0);
        assert!(spec.uses_native_drag_control_area);
        assert_eq!(spec.card_radius, 13.0);
        assert_eq!(spec.slot_radius, 9.0);

        let (tw, th) = pin_window_total_size(320.0, 210.0);
        assert_eq!(f32::from(tw), 320.0 + PIN_WINDOW_MARGIN * 2.0);
        assert_eq!(f32::from(th), 210.0 + PIN_WINDOW_MARGIN * 2.0);
    }

    #[test]
    fn pin_image_base_size_preserves_aspect_ratio_inside_frame() {
        let (w, h) = compute_pin_image_base_size(1920, 1080);
        assert_eq!(w, 380.0 + PIN_IMG_CHROME_W);
        assert!((h - (214.0 + PIN_IMG_CHROME_H)).abs() <= 1.0);

        let (pw, ph) = compute_pin_image_base_size(600, 1200);
        assert_eq!(ph, 320.0 + PIN_IMG_CHROME_H);
        assert_eq!(pw, (160.0 + PIN_IMG_CHROME_W).max(180.0));
    }

    #[test]
    fn pin_scale_opacity_and_derived_soft_tint_work_cleanly() {
        assert_eq!(step_pin_scale(1.0, 1.0), 1.1);
        assert_eq!(step_pin_scale(1.0, -1.0), 0.9);
        assert_eq!(step_pin_scale(PIN_SCALE_MAX, 5.0), PIN_SCALE_MAX);
        assert_eq!(step_pin_scale(PIN_SCALE_MIN, -5.0), PIN_SCALE_MIN);
        assert_eq!(PIN_SCALE_MIN, 0.20);
        assert_eq!(PIN_SCALE_MAX, 5.00);
        assert_eq!(PIN_OPACITY_MIN, 0.20);
        assert_eq!(PIN_OPACITY_MAX, 1.00);
        assert!((PIN_GHOST_OPACITY - 0.60).abs() < 0.01);

        let mode = pin_sticker_mode_for_kind;
        assert_eq!(mode(ClipKind::Image), PinStickerMode::FramelessCapture);
        assert_eq!(mode(ClipKind::Text), PinStickerMode::Card);
        assert_eq!(mode(ClipKind::Files), PinStickerMode::Card);

        assert_eq!(step_pin_opacity(1.0, -1.0), 0.9);
        assert_eq!(step_pin_opacity(0.20, -2.0), 0.20);
        assert_eq!(cycle_pin_opacity(1.00), 0.80);
        assert_eq!(cycle_pin_opacity(0.40), 1.00);

        let fallback = rgba_u32(0x2563EB, 1.0);
        let (soft_hex, _, _) = derive_soft_tint_swatch("#2563EB", false, fallback);
        assert!(soft_hex.starts_with('#') && soft_hex.len() == 7);
    }

    #[test]
    fn transform_bgra_pixels_rotates_and_flips_accurately() {
        let src = vec![1, 2, 3, 255, 10, 20, 30, 255];
        let rot90 = transform_bgra_pixels(2, 1, &src, 1, false, false).unwrap();
        assert_eq!(rot90, (1, 2, src.clone()));
        let fliph = transform_bgra_pixels(2, 1, &src, 0, true, false).unwrap();
        assert_eq!(fliph, (2, 1, vec![10, 20, 30, 255, 1, 2, 3, 255]));
    }

    #[test]
    fn note_layout_height_fits_integer_lines_without_bottom_clipping() {
        let (_, line_px) = compute_note_typography(1.0);
        for rows in 3..=12 {
            let total_h = compute_note_card_height(rows);
            let available_body_h = total_h - PIN_NOTE_CHROME_H;
            assert!(
                available_body_h >= rows as f32 * line_px + PIN_NOTE_BOTTOM_BREATHING,
                "rows={rows}: available_body_h={available_body_h} must fit {rows} full lines"
            );
        }

        let short_cjk = make_text_item(
            "会议待办事项：\n1. 排查桌面贴纸外围灰框\n2. 修复左键拖动响应\n3. 优化底栏操作按钮与滚动留白",
            SmartSubtype::Plain,
        );
        let prepared_short = PreparedPreview::from_item(&short_cjk);
        let (w, h) = compute_pin_base_size(&short_cjk, &prepared_short, (0, 0));
        assert_eq!(w, PIN_NOTE_BASE_W);
        assert!(h - PIN_NOTE_CHROME_H >= 4.0 * line_px + PIN_NOTE_BOTTOM_BREATHING);

        let color_item = make_text_item("#2563EB", SmartSubtype::Color);
        let prepared_color = PreparedPreview::from_item(&color_item);
        let c = compute_pin_base_size(&color_item, &prepared_color, (0, 0));
        assert_eq!(c, (PIN_COLOR_BASE_W, PIN_COLOR_BASE_H));
    }

    #[test]
    fn counterexample_sticker_refreshes_when_background_ocr_populates_text() {
        let before = make_text_item("image", SmartSubtype::Plain);
        let mut after = before.clone();
        assert!(!clip_item_needs_sticker_refresh(&before, &after));

        after.summary.ocr_text = "Detected invoice #4096".to_owned();
        assert!(clip_item_needs_sticker_refresh(&before, &after));

        let mut other_item = after.clone();
        other_item.summary.id = cbx_model::ClipItemId(999);
        assert!(!clip_item_needs_sticker_refresh(&before, &other_item));
    }

    #[test]
    fn property_pin_base_size_scaling_is_monotonic_and_bounded_across_ui_scales() {
        let scales = [f32::NAN, -1.0_f32, 0.75, 0.9, 1.0, 1.15, 1.35, 1.6, 2.5];
        for (bw, bh) in [(180.0_f32, 160.0), (320.0, 240.0), (396.0, 358.0)] {
            let mut prev_w = 0.0_f32;
            let mut prev_h = 0.0_f32;
            for &s in &scales {
                let (w, h) = scale_pin_base_size_for_ui_scale(bw, bh, s);
                assert!((140.0..=960.0).contains(&w));
                assert!((110.0..=760.0).contains(&h));
                if s.is_finite() && (0.75..=1.6).contains(&s) {
                    assert!(w >= prev_w);
                    assert!(h >= prev_h);
                    prev_w = w;
                    prev_h = h;
                }
            }
        }
    }
}
