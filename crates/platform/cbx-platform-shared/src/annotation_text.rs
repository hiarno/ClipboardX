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

fn find_outlineable_cjk_face_index(bytes: &[u8]) -> Option<u32> {
    let probe_scale = PxScale::from(24.0);
    for face_index in 0..8u32 {
        let Ok(font) = FontRef::try_from_slice_and_index(bytes, face_index) else {
            break;
        };
        let glyph_id = font.glyph_id('中');
        if glyph_id.0 == 0 {
            continue;
        }
        let glyph = glyph_id.with_scale_and_position(probe_scale, ab_glyph::point(0.0, 24.0));
        if font.outline_glyph(glyph).is_some() {
            return Some(face_index);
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

fn load_system_cjk_font_cached() -> Option<&'static CachedFallbackFont> {
    static FONT: OnceLock<Option<CachedFallbackFont>> = OnceLock::new();
    FONT.get_or_init(|| {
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

pub(crate) fn primary_embedded_font() -> Option<FontRef<'static>> {
    FontRef::try_from_slice(EMBEDDED_FONT_BYTES).ok()
}

pub(crate) fn fallback_cjk_font() -> Option<FontRef<'static>> {
    let cached = load_system_cjk_font_cached()?;
    FontRef::try_from_slice_and_index(&cached.bytes, cached.face_index).ok()
}

#[expect(
    clippy::too_many_arguments,
    reason = "glyph rasterizer accepts target pixmap, primary/fallback fonts, text payload, origin, size, and RGBA color"
)]
pub(crate) fn draw_text_ab_glyph(
    pixmap: &mut Pixmap,
    font: &FontRef<'_>,
    fallback_font: Option<&FontRef<'_>>,
    text: &str,
    origin_x: f32,
    origin_y: f32,
    font_size: f32,
    color: AnnotationColor,
) {
    let clamped_size = font_size.clamp(8.0, 160.0);
    let scale = PxScale::from(clamped_size);
    let scaled_primary = font.as_scaled(scale);
    let scaled_fallback = fallback_font.map(|f| f.as_scaled(scale));
    let line_height = (clamped_size * 1.35).max(clamped_size + 4.0);
    let mut baseline = origin_y + scaled_primary.ascent();
    let pw = pixmap.width() as i32;
    let ph = pixmap.height() as i32;
    let data = pixmap.data_mut();

    let mut cursor_x = origin_x;
    for ch in text.chars() {
        if ch == '\r' {
            continue;
        }
        if ch == '\n' {
            cursor_x = origin_x;
            baseline += line_height;
            continue;
        }
        let primary_id = scaled_primary.glyph_id(ch);
        let (use_font, glyph_id, advance) = if primary_id.0 != 0 {
            (font, primary_id, scaled_primary.h_advance(primary_id))
        } else if let (Some(fb), Some(s_fb)) = (fallback_font, scaled_fallback.as_ref()) {
            let fb_id = s_fb.glyph_id(ch);
            if fb_id.0 != 0 {
                (fb, fb_id, s_fb.h_advance(fb_id))
            } else {
                (font, primary_id, scaled_primary.h_advance(primary_id))
            }
        } else {
            (font, primary_id, scaled_primary.h_advance(primary_id))
        };

        let glyph = glyph_id.with_scale_and_position(scale, ab_glyph::point(cursor_x, baseline));
        if let Some(outlined) = use_font.outline_glyph(glyph) {
            let bounds = outlined.px_bounds();
            outlined.draw(|gx, gy, cov| {
                let px = bounds.min.x as i32 + gx as i32;
                let py = bounds.min.y as i32 + gy as i32;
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
        cursor_x += advance;
    }
}
