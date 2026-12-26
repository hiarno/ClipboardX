//! Offline QR and barcode recognition for the Windows OCR worker.

use std::io::Cursor;

use cbx_model::{OcrNormalizedRect, OcrTextBlock};
use image::{ImageFormat, ImageReader, Limits, imageops::FilterType};
use rxing::RXingResult;

const MAX_SCAN_EDGE: u32 = 2400;

pub(crate) fn recognize(png_bytes: &[u8]) -> Vec<OcrTextBlock> {
    let mut reader = ImageReader::with_format(Cursor::new(png_bytes), ImageFormat::Png);
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    let Ok(mut image) = reader.decode() else {
        return Vec::new();
    };
    if image.width().max(image.height()) > MAX_SCAN_EDGE {
        image = image.resize(MAX_SCAN_EDGE, MAX_SCAN_EDGE, FilterType::Triangle);
    }
    let width = image.width();
    let height = image.height();
    let luma = image.into_luma8().into_raw();
    rxing::helpers::detect_multiple_in_luma(luma, width, height)
        .into_iter()
        .flatten()
        .filter_map(|code| barcode_block(&code, width as f32, height as f32))
        .collect()
}

fn barcode_block(code: &RXingResult, width: f32, height: f32) -> Option<OcrTextBlock> {
    let text = code.getText().trim();
    if text.is_empty() || code.getPoints().is_empty() {
        return None;
    }
    let (mut left, mut top, mut right, mut bottom) = (width, height, 0.0_f32, 0.0_f32);
    for point in code.getPoints() {
        left = left.min(point.x);
        top = top.min(point.y);
        right = right.max(point.x);
        bottom = bottom.max(point.y);
    }
    // Linear barcodes can report a single scan line. Give it a clickable band.
    let x_pad = ((right - left) * 0.08).max(5.0);
    let y_pad = ((bottom - top) * 0.08).max(5.0);
    let bounds = OcrNormalizedRect::clamped(
        (left - x_pad) / width,
        (top - y_pad) / height,
        (right - left + x_pad * 2.0) / width,
        (bottom - top + y_pad * 2.0) / height,
    );
    (!bounds.is_empty()).then(|| OcrTextBlock {
        text: text.to_owned(),
        bounds,
        confidence: 1.0,
    })
}
