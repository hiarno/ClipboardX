//! Pure-Rust screenshot pixel-buffer cropping, Z-order window hover-snap hit testing,
//! and lossless BGRA-to-PNG encoding without `unsafe` or external capture crates.

use std::borrow::Cow;

use cbx_model::{
    CapturedDisplayFrame, PlatformError, ScreenPoint, ScreenRect, ScreenWindowRect, SelectionRect,
    point_in_rect,
};
use image::{
    ExtendedColorType, ImageEncoder,
    codecs::png::{CompressionType, FilterType as PngFilterType, PngEncoder},
};

/// Crops `local_phys_rect` (in display-local physical pixel coordinates) out of `frame`'s
/// tightly packed top-down 32-bit `BGRA` buffer.
///
/// Returns `Some((width, height, bgra_bytes))` for any non-empty intersection with
/// `[0, frame.width_px) × [0, frame.height_px)`, or `None` when `frame` is malformed or the
/// clipped region is empty. Never panics or overflows on arbitrary inputs.
pub fn crop_bgra_region(
    frame: &CapturedDisplayFrame,
    local_phys_rect: SelectionRect,
) -> Option<(u32, u32, Vec<u8>)> {
    let (width, height, pixels) = crop_bgra_from_slice(
        frame.width_px,
        frame.height_px,
        &frame.bgra_bytes,
        local_phys_rect,
    )?;
    Some((width, height, pixels.into_owned()))
}

/// Clips a display-local selection to a tightly packed top-down BGRA buffer. Rows that
/// already occupy a single contiguous slice are borrowed directly from the source.
pub fn crop_bgra_from_slice(
    width_px: u32,
    height_px: u32,
    bgra: &[u8],
    local_phys_rect: SelectionRect,
) -> Option<(u32, u32, Cow<'_, [u8]>)> {
    let src_stride = usize::try_from(width_px).ok()?.checked_mul(4)?;
    if bgra.len() != src_stride.checked_mul(usize::try_from(height_px).ok()?)?
        || local_phys_rect.is_empty()
    {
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
    let dst_row_bytes = out_w.checked_mul(4)?;
    let out_total_bytes = dst_row_bytes.checked_mul(out_h)?;
    let start_col_bytes = usize::try_from(cl).ok()?.checked_mul(4)?;
    let start_row = usize::try_from(ct).ok()?;

    if dst_row_bytes == src_stride || out_h == 1 {
        let start = start_row
            .checked_mul(src_stride)?
            .checked_add(start_col_bytes)?;
        let end = start.checked_add(out_total_bytes)?;
        return Some((out_w_u32, out_h_u32, Cow::Borrowed(bgra.get(start..end)?)));
    }

    let mut cropped = Vec::with_capacity(out_total_bytes);
    for row_idx in 0..out_h {
        let src_row = start_row.checked_add(row_idx)?;
        let row_offset = src_row
            .checked_mul(src_stride)?
            .checked_add(start_col_bytes)?;
        let row_end = row_offset.checked_add(dst_row_bytes)?;
        let slice = bgra.get(row_offset..row_end)?;
        cropped.extend_from_slice(slice);
    }

    Some((out_w_u32, out_h_u32, Cow::Owned(cropped)))
}

/// Collects all visible window / UI-element snap rectangles under `cursor_phys`, ordered from
/// lowest `z_order` (most specific / topmost) to highest, clipped to `display_bounds` and deduped.
pub fn collect_snap_candidates_at(
    windows: &[ScreenWindowRect],
    cursor_phys: ScreenPoint,
    display_bounds: ScreenRect,
) -> Vec<ScreenRect> {
    let (dl, dt, dr, db) = display_bounds;
    if dr <= dl || db <= dt || !point_in_rect(display_bounds, cursor_phys.0, cursor_phys.1) {
        return Vec::new();
    }

    let mut hits: Vec<(u32, ScreenRect)> = windows
        .iter()
        .filter_map(|win| {
            let (wl, wt, wr, wb) = win.bounds;
            if wr <= wl || wb <= wt || !point_in_rect(win.bounds, cursor_phys.0, cursor_phys.1) {
                return None;
            }
            let cl = wl.max(dl);
            let ct = wt.max(dt);
            let cr = wr.min(dr);
            let cb = wb.min(db);
            (cr > cl && cb > ct).then_some((win.z_order, (cl, ct, cr, cb)))
        })
        .collect();
    hits.sort_by_key(|&(z_order, _)| z_order);

    let mut out: Vec<ScreenRect> = Vec::with_capacity(hits.len());
    for (_, rect) in hits {
        if !out.contains(&rect) {
            out.push(rect);
        }
    }
    out
}

/// Finds the topmost visible window or UI element (lowest `z_order`) under `cursor_phys` and clips
/// its rectangle strictly to `display_bounds` with zero heap allocations.
pub fn hit_test_snap_window(
    windows: &[ScreenWindowRect],
    cursor_phys: ScreenPoint,
    display_bounds: ScreenRect,
) -> Option<ScreenRect> {
    let (dl, dt, dr, db) = display_bounds;
    if dr <= dl || db <= dt || !point_in_rect(display_bounds, cursor_phys.0, cursor_phys.1) {
        return None;
    }

    let mut best: Option<(u32, ScreenRect)> = None;
    for win in windows {
        let (wl, wt, wr, wb) = win.bounds;
        if wr <= wl || wb <= wt || !point_in_rect(win.bounds, cursor_phys.0, cursor_phys.1) {
            continue;
        }
        let cl = wl.max(dl);
        let ct = wt.max(dt);
        let cr = wr.min(dr);
        let cb = wb.min(db);
        if cr <= cl || cb <= ct {
            continue;
        }
        if best.is_none_or(|(best_z, _)| win.z_order < best_z) {
            best = Some((win.z_order, (cl, ct, cr, cb)));
        }
    }
    best.map(|(_, rect)| rect)
}

/// Encodes a tightly packed top-down 32-bit `BGRA` pixel buffer into lossless `RGBA8` PNG bytes.
pub fn encode_bgra_to_png_bytes(
    width: u32,
    height: u32,
    bgra: &[u8],
) -> Result<Vec<u8>, PlatformError> {
    encode_cropped_bgra_to_png_bytes(width, height, Cow::Borrowed(bgra))
}

/// Encodes BGRA to lossless PNG, reusing the input allocation when the pixels are owned.
pub fn encode_cropped_bgra_to_png_bytes(
    width: u32,
    height: u32,
    bgra: Cow<'_, [u8]>,
) -> Result<Vec<u8>, PlatformError> {
    if width == 0 || height == 0 {
        return Err(PlatformError::Screenshot(
            "cannot encode empty screenshot region to PNG".to_owned(),
        ));
    }
    let expected_len = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| {
            PlatformError::Screenshot("screenshot dimensions overflow byte budget".to_owned())
        })?;
    if bgra.len() != expected_len {
        return Err(PlatformError::Screenshot(format!(
            "BGRA buffer length mismatch: expected {expected_len}, got {}",
            bgra.len()
        )));
    }

    let mut rgba = bgra.into_owned();
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }

    let mut png_bytes = Vec::new();
    let encoder =
        PngEncoder::new_with_quality(&mut png_bytes, CompressionType::Fast, PngFilterType::Sub);
    encoder
        .write_image(&rgba, width, height, ExtendedColorType::Rgba8)
        .map_err(|err| PlatformError::Screenshot(format!("PNG encode failed: {err}")))?;
    Ok(png_bytes)
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn make_frame(w: u32, h: u32) -> CapturedDisplayFrame {
        let mut bgra = Vec::with_capacity((w as usize) * (h as usize) * 4);
        for y in 0..h {
            for x in 0..w {
                bgra.extend_from_slice(&[(x & 0xFF) as u8, (y & 0xFF) as u8, 0xCC, 0xFF]);
            }
        }
        CapturedDisplayFrame {
            display_id: 1,
            bounds: (0, 0, w as i32, h as i32),
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: w as f32,
            logical_height: h as f32,
            scale_factor: 1.0,
            width_px: w,
            height_px: h,
            bgra_bytes: bgra,
        }
    }

    #[test]
    fn full_width_bgra_crop_borrows_original_scanlines() {
        let frame = make_frame(8, 6);
        let (width, height, pixels) = crop_bgra_from_slice(
            frame.width_px,
            frame.height_px,
            &frame.bgra_bytes,
            SelectionRect::new(0, 2, 8, 3),
        )
        .expect("valid full-width crop");
        assert_eq!((width, height), (8, 3));
        assert_eq!(pixels.as_ptr(), frame.bgra_bytes[2 * 8 * 4..].as_ptr());
        assert_eq!(pixels.len(), 8 * 3 * 4);
    }

    #[test]
    fn crop_bgra_region_extracts_exact_subrect_and_clips_partially_out_of_bounds() {
        let frame = make_frame(8, 6);
        let cropped = crop_bgra_region(&frame, SelectionRect::new(2, 1, 3, 2));
        assert!(cropped.is_some());
        if let Some((w, h, bytes)) = cropped {
            assert_eq!((w, h), (3, 2));
            assert_eq!(bytes.len(), 3 * 2 * 4);
            // First pixel should be (x=2, y=1) => [2, 1, 0xCC, 0xFF].
            assert_eq!(&bytes[0..4], &[2, 1, 0xCC, 0xFF]);
            // Last pixel should be (x=4, y=2) => [4, 2, 0xCC, 0xFF].
            assert_eq!(&bytes[bytes.len() - 4..], &[4, 2, 0xCC, 0xFF]);
        }

        // Negative origin partially overlapping `[0..8) x [0..6)` clips to `[0..2) x [0..3)`.
        let clipped = crop_bgra_region(&frame, SelectionRect::new(-2, -1, 4, 4));
        assert!(clipped.is_some());
        if let Some((w, h, bytes)) = clipped {
            assert_eq!((w, h), (2, 3));
            assert_eq!(&bytes[0..4], &[0, 0, 0xCC, 0xFF]);
        }

        // Completely outside or malformed frame returns None cleanly.
        assert_eq!(
            crop_bgra_region(&frame, SelectionRect::new(100, 100, 10, 10)),
            None
        );
        let mut bad = frame;
        bad.bgra_bytes.pop();
        assert_eq!(crop_bgra_region(&bad, SelectionRect::new(0, 0, 2, 2)), None);
    }

    #[test]
    fn hit_test_snap_window_prefers_lowest_z_order_and_clips_to_display() {
        let display = (0, 0, 1920, 1080);
        let windows = vec![
            ScreenWindowRect {
                bounds: (100, 100, 800, 600),
                z_order: 2,
                window_id: 20,
                owner_app: Some("Editor".to_owned()),
            },
            ScreenWindowRect {
                bounds: (-50, 150, 500, 1200),
                z_order: 0,
                window_id: 10,
                owner_app: Some("Browser".to_owned()),
            },
            ScreenWindowRect {
                bounds: (100, 100, 900, 700),
                z_order: 1,
                window_id: 15,
                owner_app: None,
            },
        ];

        assert_eq!(
            hit_test_snap_window(&windows, (200, 200), display),
            Some((0, 150, 500, 1080))
        );
        assert_eq!(
            hit_test_snap_window(&windows, (600, 200), display),
            Some((100, 100, 900, 700))
        );
        assert_eq!(hit_test_snap_window(&windows, (1800, 900), display), None);
        assert_eq!(hit_test_snap_window(&windows, (-10, 200), display), None);
    }

    #[test]
    fn encode_bgra_to_png_bytes_roundtrips_channels_and_rejects_invalid_buffers()
    -> Result<(), PlatformError> {
        let bgra = vec![
            0x30, 0x20, 0x10, 0xFF, // pixel (0,0): R=0x10, G=0x20, B=0x30, A=0xFF
            0xCC, 0xBB, 0xAA, 0x80, // pixel (1,0): R=0xAA, G=0xBB, B=0xCC, A=0x80
        ];
        let png = encode_bgra_to_png_bytes(2, 1, &bgra)?;
        assert!(png.starts_with(crate::PNG_MAGIC_HEADER));
        let decoded = image::load_from_memory(&png)
            .map_err(|e| PlatformError::Screenshot(e.to_string()))?
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 1));
        assert_eq!(decoded.get_pixel(0, 0).0, [0x10, 0x20, 0x30, 0xFF]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0xAA, 0xBB, 0xCC, 0x80]);

        assert!(encode_bgra_to_png_bytes(0, 1, &[]).is_err());
        assert!(encode_bgra_to_png_bytes(2, 1, &bgra[..7]).is_err());
        Ok(())
    }

    proptest! {
        #[test]
        fn prop_crop_bgra_region_never_panics_and_produces_exact_byte_budget(
            fw in 0u32..=32,
            fh in 0u32..=32,
            buf_delta in -8isize..=8,
            rx in -64i32..=64,
            ry in -64i32..=64,
            rw in 0u32..=64,
            rh in 0u32..=64,
        ) {
            let exact = (fw as usize) * (fh as usize) * 4;
            let len = (exact as isize + buf_delta).max(0) as usize;
            let frame = CapturedDisplayFrame {
                display_id: 0,
                bounds: (0, 0, fw as i32, fh as i32),
                logical_x: 0.0,
                logical_y: 0.0,
                logical_width: fw as f32,
                logical_height: fh as f32,
                scale_factor: 1.0,
                width_px: fw,
                height_px: fh,
                bgra_bytes: vec![0x5Au8; len],
            };
            let res = crop_bgra_region(&frame, SelectionRect::new(rx, ry, rw, rh));
            if let Some((w, h, out)) = res {
                prop_assert!(frame.is_valid());
                prop_assert!(w >= 1 && w <= fw);
                prop_assert!(h >= 1 && h <= fh);
                prop_assert_eq!(out.len(), (w as usize) * (h as usize) * 4);
            }
        }
    }

    #[test]
    fn collect_snap_candidates_returns_z_ordered_unique_nested_rects() {
        let windows = vec![
            ScreenWindowRect {
                bounds: (100, 100, 900, 700),
                z_order: 2,
                window_id: 1,
                owner_app: None,
            },
            ScreenWindowRect {
                bounds: (120, 120, 220, 160),
                z_order: 0,
                window_id: 1,
                owner_app: None,
            },
            ScreenWindowRect {
                bounds: (120, 120, 220, 160),
                z_order: 1,
                window_id: 1,
                owner_app: None,
            },
        ];
        let candidates = collect_snap_candidates_at(&windows, (150, 140), (0, 0, 1000, 800));
        assert_eq!(candidates, vec![(120, 120, 220, 160), (100, 100, 900, 700)]);
        assert_eq!(
            hit_test_snap_window(&windows, (150, 140), (0, 0, 1000, 800)),
            candidates.into_iter().next()
        );
    }
}
