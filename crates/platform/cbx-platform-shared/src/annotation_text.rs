//! Font fallback discovery and `ab_glyph` text rasterization helpers for off-screen
//! screenshot/sticker annotation compositing.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use ab_glyph::{Font, FontRef, PxScale, ScaleFont};
use cbx_model::AnnotationColor;
use tiny_skia::Pixmap;

static EMBEDDED_FONT_BYTES: &[u8] = include_bytes!("../../../../assets/fonts/Inter-Regular.ttf");

/// Candidate system font files for non-Latin (CJK) glyph fallback when exporting rasterized text.
/// Prefers TrueType CJK collections first for universal `ab_glyph` outline reliability, followed
/// by OpenType CFF collections across macOS, Linux, and Windows.
const SYSTEM_CJK_FONT_CANDIDATES: &[&str] = &[
    "/System/Library/Fonts/PingFang.ttc",
    "/System/Library/Fonts/STHeiti Medium.ttc",
    "/System/Library/Fonts/Hiragino Sans GB.ttc",
    "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
    "/System/Library/Fonts/Supplemental/Songti.ttc",
    "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
    "C:\\Windows\\Fonts\\msyh.ttc",
    "C:\\Windows\\Fonts\\simhei.ttf",
];

struct CachedFallbackFont {
    bytes: Vec<u8>,
    face_index: u32,
}

fn cjk_face_is_outlineable(bytes: &[u8], face_index: u32, probe_scale: PxScale) -> Option<bool> {
    let Ok(font) = FontRef::try_from_slice_and_index(bytes, face_index) else {
        return None;
    };
    let glyph_id = font.glyph_id('中');
    if glyph_id.0 == 0 {
        return Some(false);
    }
    let glyph = glyph_id.with_scale_and_position(probe_scale, ab_glyph::point(0.0, 24.0));
    Some(font.outline_glyph(glyph).is_some())
}

fn find_outlineable_cjk_face_index(bytes: &[u8]) -> Option<u32> {
    let probe_scale = PxScale::from(24.0);
    // PingFang.ttc face 3 is PingFangSC-Regular; face 0 is PingFangHK-Regular.
    if cjk_face_is_outlineable(bytes, 3, probe_scale) == Some(true) {
        return Some(3);
    }
    for face_index in 0..8u32 {
        if face_index == 3 {
            continue;
        }
        match cjk_face_is_outlineable(bytes, face_index, probe_scale) {
            None => break,
            Some(true) => return Some(face_index),
            Some(false) => {}
        }
    }
    None
}

fn probe_macos_assets_v2_pingfang() -> Option<PathBuf> {
    let base = Path::new("/System/Library/AssetsV2");
    let entries = std::fs::read_dir(base).ok()?;
    for dir in entries.flatten() {
        let name = dir.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        if !name_str.starts_with("com_apple_MobileAsset_Font") {
            continue;
        }
        let Ok(sub_entries) = std::fs::read_dir(dir.path()) else {
            continue;
        };
        for asset in sub_entries.flatten() {
            let candidate = asset.path().join("AssetData").join("PingFang.ttc");
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Preloads the system CJK fallback font into the process cache (intended to be called off the UI
/// thread when a user selects the text annotation tool).
pub fn prewarm_cjk_fallback_font() {
    let _ = load_system_cjk_font_cached();
}

pub(crate) fn primary_embedded_font() -> Option<FontRef<'static>> {
    FontRef::try_from_slice(EMBEDDED_FONT_BYTES).ok()
}

pub(crate) fn fallback_cjk_font() -> Option<FontRef<'static>> {
    let cached = load_system_cjk_font_cached()?;
    FontRef::try_from_slice_and_index(&cached.bytes, cached.face_index).ok()
}

/// Returns `true` if the system CJK fallback font cache has already been initialized.
#[cfg(test)]
pub(crate) fn is_cjk_font_loaded() -> bool {
    CJK_FONT_LOADED.load(std::sync::atomic::Ordering::Acquire)
}

static CJK_FONT_LOADED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn load_system_cjk_font_cached() -> Option<&'static CachedFallbackFont> {
    static FONT: OnceLock<Option<CachedFallbackFont>> = OnceLock::new();
    FONT.get_or_init(|| {
        CJK_FONT_LOADED.store(true, std::sync::atomic::Ordering::Release);
        if let Some(pingfang) = probe_macos_assets_v2_pingfang()
            && let Ok(raw) = std::fs::read(pingfang)
            && let Some(face_index) = find_outlineable_cjk_face_index(&raw)
        {
            return Some(CachedFallbackFont {
                bytes: raw,
                face_index,
            });
        }
        for path in SYSTEM_CJK_FONT_CANDIDATES {
            if let Ok(raw) = std::fs::read(path)
                && let Some(face_index) = find_outlineable_cjk_face_index(&raw)
            {
                return Some(CachedFallbackFont {
                    bytes: raw,
                    face_index,
                });
            }
        }
        None
    })
    .as_ref()
}

/// Converts an EM pixel size into the font-specific `ab_glyph` `PxScale`.
pub(crate) fn em_px_to_ab_glyph_scale(font: &FontRef<'_>, em_px: f32) -> PxScale {
    let ratio = font
        .units_per_em()
        .filter(|u| u.is_finite() && *u > 0.0)
        .map_or(1.0, |u| font.height_unscaled() / u);
    PxScale::from(em_px * ratio)
}

/// Styling and optional wrapping parameters for rasterizing a text annotation.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TextDrawSpec {
    pub(crate) origin_x: f32,
    pub(crate) origin_y: f32,
    pub(crate) font_size: f32,
    pub(crate) color: AnnotationColor,
    pub(crate) max_width: Option<f32>,
}

struct GlyphEntry {
    ch: char,
    use_fallback: bool,
    glyph_id: ab_glyph::GlyphId,
    advance: f32,
    scale: PxScale,
}

fn resolve_glyph(
    ch: char,
    font: &FontRef<'_>,
    em_px: f32,
    primary_scale: PxScale,
    fallback_slot: &mut Option<Option<FontRef<'static>>>,
) -> GlyphEntry {
    let scaled_primary = font.as_scaled(primary_scale);
    let primary_id = scaled_primary.glyph_id(ch);
    if primary_id.0 != 0 {
        return GlyphEntry {
            ch,
            use_fallback: false,
            glyph_id: primary_id,
            advance: scaled_primary.h_advance(primary_id),
            scale: primary_scale,
        };
    }
    let fb = fallback_slot.get_or_insert_with(fallback_cjk_font);
    if let Some(fb_font) = fb.as_ref() {
        let fallback_scale = em_px_to_ab_glyph_scale(fb_font, em_px);
        let scaled_fb = fb_font.as_scaled(fallback_scale);
        let fb_id = scaled_fb.glyph_id(ch);
        if fb_id.0 != 0 {
            return GlyphEntry {
                ch,
                use_fallback: true,
                glyph_id: fb_id,
                advance: scaled_fb.h_advance(fb_id),
                scale: fallback_scale,
            };
        }
    }
    GlyphEntry {
        ch,
        use_fallback: false,
        glyph_id: primary_id,
        advance: scaled_primary.h_advance(primary_id),
        scale: primary_scale,
    }
}

fn wrap_paragraph_lines(entries: Vec<GlyphEntry>, max_width: f32) -> Vec<Vec<GlyphEntry>> {
    let mut lines: Vec<Vec<GlyphEntry>> = Vec::new();
    let mut current: Vec<GlyphEntry> = Vec::new();
    let mut current_w = 0.0_f32;
    let mut last_break_idx: Option<usize> = None;

    for entry in entries {
        let is_space = entry.ch == ' ' || entry.ch == '\t';
        if current_w > 0.0 && current_w + entry.advance > max_width {
            if let Some(space_idx) = last_break_idx
                && space_idx + 1 < current.len()
            {
                let tail = current.split_off(space_idx + 1);
                if let Some(last_sp) = current.last()
                    && (last_sp.ch == ' ' || last_sp.ch == '\t')
                {
                    let _ = current.pop();
                }
                lines.push(current);
                current_w = tail.iter().map(|g| g.advance).sum();
                current = tail;
                last_break_idx = None;
            } else {
                lines.push(current);
                current = Vec::new();
                current_w = 0.0;
                last_break_idx = None;
                if is_space {
                    continue;
                }
            }
        }
        if is_space {
            last_break_idx = Some(current.len());
        }
        current_w += entry.advance;
        current.push(entry);
    }
    if !current.is_empty() || lines.is_empty() {
        lines.push(current);
    }
    lines
}

pub(crate) fn draw_text_ab_glyph(
    pixmap: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    spec: TextDrawSpec,
) {
    let clamped_size = spec.font_size.clamp(8.0, 200.0);
    let scale = em_px_to_ab_glyph_scale(font, clamped_size);
    let scaled_primary = font.as_scaled(scale);
    let line_height = (clamped_size * 1.35).max(clamped_size + 4.0);
    let primary_h = scaled_primary.ascent() - scaled_primary.descent();
    let half_leading = ((line_height - primary_h) * 0.5).max(0.0);
    let wrap_w = spec
        .max_width
        .filter(|w| w.is_finite() && *w > clamped_size);
    let mut baseline = spec.origin_y + half_leading + scaled_primary.ascent();
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();
    let mut fallback_slot: Option<Option<FontRef<'static>>> = None;

    for raw_para in text.split('\n') {
        let entries: Vec<GlyphEntry> = raw_para
            .chars()
            .filter(|&c| c != '\r')
            .map(|ch| resolve_glyph(ch, font, clamped_size, scale, &mut fallback_slot))
            .collect();
        let visual_lines = match wrap_w {
            Some(mw) => wrap_paragraph_lines(entries, mw),
            None => vec![entries],
        };
        for line in visual_lines {
            let mut cursor_x = spec.origin_x;
            for entry in line {
                let use_font = if entry.use_fallback {
                    fallback_slot
                        .as_ref()
                        .and_then(|o| o.as_ref())
                        .unwrap_or(font)
                } else {
                    font
                };
                let glyph = entry
                    .glyph_id
                    .with_scale_and_position(entry.scale, ab_glyph::point(cursor_x, baseline));
                if let Some(outlined) = use_font.outline_glyph(glyph) {
                    let bounds = outlined.px_bounds();
                    outlined.draw(|gx, gy, cov| {
                        let px = bounds.min.x as i32 + gx as i32;
                        let py = bounds.min.y as i32 + gy as i32;
                        if px < 0 || py < 0 || px >= pw || py >= ph {
                            return;
                        }
                        let src_a = (cov * f32::from(spec.color.a) / 255.0).clamp(0.0, 1.0);
                        if src_a <= 0.001 {
                            return;
                        }
                        let inv_a = 1.0 - src_a;
                        let idx = (py as usize * pw as usize + px as usize) * 4;
                        let sr = f32::from(spec.color.r) * src_a;
                        let sg = f32::from(spec.color.g) * src_a;
                        let sb = f32::from(spec.color.b) * src_a;
                        let sa = 255.0 * src_a;
                        data[idx] = (sr + f32::from(data[idx]) * inv_a).clamp(0.0, 255.0) as u8;
                        data[idx + 1] =
                            (sg + f32::from(data[idx + 1]) * inv_a).clamp(0.0, 255.0) as u8;
                        data[idx + 2] =
                            (sb + f32::from(data[idx + 2]) * inv_a).clamp(0.0, 255.0) as u8;
                        data[idx + 3] =
                            (sa + f32::from(data[idx + 3]) * inv_a).clamp(0.0, 255.0) as u8;
                    });
                }
                cursor_x += entry.advance;
            }
            baseline += line_height;
        }
    }
}

/// Rasterizes a short badge label (`"1"`, `"12"`, etc.) centered exactly by the union of its
/// outlined glyph bounding boxes around `(center_x, center_y)`.
pub(crate) fn draw_centered_label_ab_glyph(
    pixmap: &mut Pixmap,
    font: &FontRef<'_>,
    text: &str,
    center_x: f32,
    center_y: f32,
    font_size: f32,
    color: AnnotationColor,
) {
    if text.is_empty() {
        return;
    }
    let clamped_size = font_size.clamp(4.0, 200.0);
    let scale = em_px_to_ab_glyph_scale(font, clamped_size);
    let scaled_font = font.as_scaled(scale);
    let mut cursor_x = 0.0_f32;
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    let mut outlined_glyphs = Vec::with_capacity(text.len());

    for ch in text.chars() {
        let gid = scaled_font.glyph_id(ch);
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(cursor_x, 0.0));
        if let Some(outlined) = font.outline_glyph(glyph) {
            let b = outlined.px_bounds();
            min_x = min_x.min(b.min.x);
            min_y = min_y.min(b.min.y);
            max_x = max_x.max(b.max.x);
            max_y = max_y.max(b.max.y);
            outlined_glyphs.push(outlined);
        }
        cursor_x += scaled_font.h_advance(gid);
    }
    if outlined_glyphs.is_empty() || !min_x.is_finite() {
        return;
    }
    let shift_x = center_x - (min_x + max_x) * 0.5;
    let shift_y = center_y - (min_y + max_y) * 0.5;
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    for outlined in outlined_glyphs {
        let bounds = outlined.px_bounds();
        outlined.draw(|gx, gy, cov| {
            let px = (bounds.min.x + shift_x).round() as i32 + gx as i32;
            let py = (bounds.min.y + shift_y).round() as i32 + gy as i32;
            if px < 0 || py < 0 || px >= pw || py >= ph {
                return;
            }
            let src_a = (cov * f32::from(color.a) / 255.0).clamp(0.0, 1.0);
            if src_a <= 0.001 {
                return;
            }
            let inv_a = 1.0 - src_a;
            let idx = (py as usize * pw as usize + px as usize) * 4;
            let sr = f32::from(color.r) * src_a;
            let sg = f32::from(color.g) * src_a;
            let sb = f32::from(color.b) * src_a;
            let sa = 255.0 * src_a;
            data[idx] = (sr + f32::from(data[idx]) * inv_a).clamp(0.0, 255.0) as u8;
            data[idx + 1] = (sg + f32::from(data[idx + 1]) * inv_a).clamp(0.0, 255.0) as u8;
            data[idx + 2] = (sb + f32::from(data[idx + 2]) * inv_a).clamp(0.0, 255.0) as u8;
            data[idx + 3] = (sa + f32::from(data[idx + 3]) * inv_a).clamp(0.0, 255.0) as u8;
        });
    }
}
