//! Cross-platform pure-safe OCR image preprocessing (adaptive bicubic upscaling and
//! edge-sampled border padding) with exact inverse coordinate mapping back to the
//! original screenshot selection.

use cbx_model::{OcrNormalizedRect, PlatformError};
use image::{
    ExtendedColorType, ImageBuffer, ImageEncoder, Rgba, RgbaImage,
    codecs::png::PngEncoder,
    imageops::{self, FilterType},
};

const MAX_PREPROCESSED_EDGE_PX: u32 = 2800;
const MIN_PADDING_PX: u32 = 16;
const MAX_PADDING_PX: u32 = 32;

/// Exact affine mapping between a preprocessed OCR image and the original cropped region.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OcrPreprocessTransform {
    pub orig_w: u32,
    pub orig_h: u32,
    pub scaled_w: u32,
    pub scaled_h: u32,
    pub out_w: u32,
    pub out_h: u32,
    pub pad_x: u32,
    pub pad_y: u32,
}

impl OcrPreprocessTransform {
    /// Returns an identity transform for an unmodified image of size `(width, height)`.
    pub const fn identity(width: u32, height: u32) -> Self {
        Self {
            orig_w: width,
            orig_h: height,
            scaled_w: width,
            scaled_h: height,
            out_w: width,
            out_h: height,
            pad_x: 0,
            pad_y: 0,
        }
    }

    /// Maps a normalized top-left rectangle from the preprocessed OCR image back into the
    /// original cropped selection's `[0.0, 1.0]` space.
    pub fn map_rect_to_original(&self, rect: OcrNormalizedRect) -> OcrNormalizedRect {
        if self.out_w == 0 || self.out_h == 0 || self.scaled_w == 0 || self.scaled_h == 0 {
            return rect;
        }
        let out_w = self.out_w as f32;
        let out_h = self.out_h as f32;
        let pad_x = self.pad_x as f32;
        let pad_y = self.pad_y as f32;
        let scaled_w = self.scaled_w as f32;
        let scaled_h = self.scaled_h as f32;

        let px_left = rect.x * out_w - pad_x;
        let px_top = rect.y * out_h - pad_y;
        let px_right = rect.right() * out_w - pad_x;
        let px_bottom = rect.bottom() * out_h - pad_y;

        let norm_left = (px_left / scaled_w).clamp(0.0, 1.0);
        let norm_top = (px_top / scaled_h).clamp(0.0, 1.0);
        let norm_right = (px_right / scaled_w).clamp(norm_left, 1.0);
        let norm_bottom = (px_bottom / scaled_h).clamp(norm_top, 1.0);

        OcrNormalizedRect::clamped(
            norm_left,
            norm_top,
            norm_right - norm_left,
            norm_bottom - norm_top,
        )
    }
}

/// Preprocessed lossless PNG bytes paired with the coordinate transform back to the source crop.
#[derive(Debug, Clone)]
pub struct PreprocessedOcrPng {
    pub png_bytes: Vec<u8>,
    pub transform: OcrPreprocessTransform,
}

/// Computes the adaptive integer-or-bounded upscale factor for a cropped screenshot region.
///
/// Small single-line crops and non-Retina captures benefit strongly from 2x–3x bicubic
/// upscaling before text recognition, while large Retina screenshots stay at 1x to avoid
/// unnecessary memory and latency overhead.
pub fn compute_ocr_upscale_factor(width: u32, height: u32, scale_factor: f32) -> f32 {
    if width == 0 || height == 0 {
        return 1.0;
    }
    let max_dim = width.max(height);
    if max_dim >= MAX_PREPROCESSED_EDGE_PX {
        return 1.0;
    }
    let safe_scale = if scale_factor.is_finite() && scale_factor > 0.25 {
        scale_factor
    } else {
        1.0
    };

    let desired: f32 = if height < 64 || width < 140 {
        3.0
    } else if height < 240 || width < 900 || (safe_scale < 1.5 && max_dim < 1400) {
        2.0
    } else {
        1.0
    };

    let max_allowed = (MAX_PREPROCESSED_EDGE_PX as f32 / max_dim as f32).max(1.0);
    desired.min(max_allowed).max(1.0)
}

/// Samples the median border color of an RGBA image so OCR border padding blends seamlessly
/// with both light and dark UI captures without introducing synthetic high-contrast edges.
fn sample_border_fill_rgba(img: &RgbaImage) -> Rgba<u8> {
    let w = img.width();
    let h = img.height();
    if w == 0 || h == 0 {
        return Rgba([255, 255, 255, 255]);
    }
    let step_x = (w / 32).max(1);
    let step_y = (h / 32).max(1);
    let mut rs = Vec::new();
    let mut gs = Vec::new();
    let mut bs = Vec::new();

    let mut x = 0;
    while x < w {
        for y in [0, h.saturating_sub(1)] {
            let p = img.get_pixel(x, y);
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
        x = x.saturating_add(step_x);
    }
    let mut y = 0;
    while y < h {
        for x_edge in [0, w.saturating_sub(1)] {
            let p = img.get_pixel(x_edge, y);
            rs.push(p[0]);
            gs.push(p[1]);
            bs.push(p[2]);
        }
        y = y.saturating_add(step_y);
    }

    if rs.is_empty() {
        return Rgba([255, 255, 255, 255]);
    }
    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    Rgba([rs[mid], gs[mid], bs[mid], 255])
}

/// Preprocesses a tightly packed 32-bit `BGRA` screenshot crop for OCR by adaptively upscaling
/// small/non-Retina regions with Catmull-Rom bicubic filtering and adding edge-sampled border
/// padding, then encodes lossless `RGBA8` PNG bytes.
pub fn preprocess_bgra_for_ocr(
    width: u32,
    height: u32,
    bgra: &[u8],
    scale_factor: f32,
) -> Result<PreprocessedOcrPng, PlatformError> {
    if width == 0 || height == 0 {
        return Err(PlatformError::Screenshot(
            "cannot preprocess empty screenshot region for OCR".to_owned(),
        ));
    }
    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| {
            PlatformError::Screenshot("OCR preprocess dimensions overflow byte budget".to_owned())
        })?;
    if bgra.len() != expected_len {
        return Err(PlatformError::Screenshot(format!(
            "BGRA buffer length mismatch: expected {expected_len}, got {}",
            bgra.len()
        )));
    }

    let mut rgba_raw = Vec::with_capacity(expected_len);
    for &[b, g, r, a] in bgra.as_chunks::<4>().0 {
        rgba_raw.extend_from_slice(&[r, g, b, a]);
    }

    let src_img: RgbaImage = ImageBuffer::from_raw(width, height, rgba_raw).ok_or_else(|| {
        PlatformError::Screenshot("failed to build RGBA image buffer for OCR".to_owned())
    })?;

    let upscale = compute_ocr_upscale_factor(width, height, scale_factor);
    let (scaled_img, scaled_w, scaled_h) = if upscale > 1.05 {
        let new_w =
            ((width as f32 * upscale).round() as u32).clamp(width, MAX_PREPROCESSED_EDGE_PX);
        let new_h =
            ((height as f32 * upscale).round() as u32).clamp(height, MAX_PREPROCESSED_EDGE_PX);
        (
            imageops::resize(&src_img, new_w, new_h, FilterType::CatmullRom),
            new_w,
            new_h,
        )
    } else {
        (src_img, width, height)
    };

    let short_side = scaled_w.min(scaled_h);
    let pad = (short_side / 8).clamp(MIN_PADDING_PX, MAX_PADDING_PX);
    let out_w = scaled_w.saturating_add(pad.saturating_mul(2));
    let out_h = scaled_h.saturating_add(pad.saturating_mul(2));
    let fill = sample_border_fill_rgba(&scaled_img);

    let mut padded = RgbaImage::from_pixel(out_w, out_h, fill);
    imageops::replace(&mut padded, &scaled_img, i64::from(pad), i64::from(pad));

    let mut png_bytes = Vec::new();
    let encoder = PngEncoder::new(&mut png_bytes);
    encoder
        .write_image(padded.as_raw(), out_w, out_h, ExtendedColorType::Rgba8)
        .map_err(|err| PlatformError::Screenshot(format!("OCR PNG encode failed: {err}")))?;

    Ok(PreprocessedOcrPng {
        png_bytes,
        transform: OcrPreprocessTransform {
            orig_w: width,
            orig_h: height,
            scaled_w,
            scaled_h,
            out_w,
            out_h,
            pad_x: pad,
            pad_y: pad,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_upscale_factor_enlarges_small_and_non_retina_crops_within_cap() {
        assert!((compute_ocr_upscale_factor(120, 32, 1.0) - 3.0).abs() < 0.01);
        assert!((compute_ocr_upscale_factor(400, 120, 2.0) - 2.0).abs() < 0.01);
        assert!((compute_ocr_upscale_factor(1200, 800, 1.0) - 2.0).abs() < 0.01);
        assert!((compute_ocr_upscale_factor(1600, 1000, 2.0) - 1.0).abs() < 0.01);
        assert!((compute_ocr_upscale_factor(3200, 1800, 1.0) - 1.0).abs() < 0.01);
    }

    #[test]
    fn preprocess_transform_maps_padded_coordinates_back_to_original_selection() {
        let tf = OcrPreprocessTransform {
            orig_w: 100,
            orig_h: 50,
            scaled_w: 200,
            scaled_h: 100,
            out_w: 240,
            out_h: 140,
            pad_x: 20,
            pad_y: 20,
        };
        // Full inner image in padded coordinates: x in [20/240, 220/240], y in [20/140, 120/140]
        let inner =
            OcrNormalizedRect::clamped(20.0 / 240.0, 20.0 / 140.0, 200.0 / 240.0, 100.0 / 140.0);
        let mapped = tf.map_rect_to_original(inner);
        assert!(mapped.x.abs() < 1e-4);
        assert!(mapped.y.abs() < 1e-4);
        assert!((mapped.width - 1.0).abs() < 1e-4);
        assert!((mapped.height - 1.0).abs() < 1e-4);
    }

    #[test]
    fn preprocess_bgra_for_ocr_upscales_pads_with_border_color_and_encodes_png() {
        // Dark-mode 60x24 BGRA crop filled with rgb(30, 34, 40)
        let w = 60u32;
        let h = 24u32;
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            bgra.extend_from_slice(&[40, 34, 30, 255]);
        }
        let prepared = preprocess_bgra_for_ocr(w, h, &bgra, 1.0);
        assert!(prepared.is_ok());
        if let Ok(prep) = prepared {
            assert_eq!(prep.transform.scaled_w, 180);
            assert_eq!(prep.transform.scaled_h, 72);
            assert!(prep.transform.pad_x >= MIN_PADDING_PX);
            assert!(prep.png_bytes.starts_with(&[0x89, b'P', b'N', b'G']));
        }
    }
}
