//! Full-monitor X11 capture and EWMH window snapping, using physical root coordinates.

use cbx_model::{ScreenRect, ScreenWindowRect};

/// Converts an EWMH `_NET_CLIENT_LIST_STACKING` bottom-to-top window list into top-down Z-order
/// [`ScreenWindowRect`] entries while filtering out tiny or owned windows.
pub fn reverse_ewmh_stacking_to_z_order(
    bottom_to_top: &[(u64, ScreenRect)],
    own_window_ids: &[u64],
) -> Vec<ScreenWindowRect> {
    let mut out = Vec::with_capacity(bottom_to_top.len());
    for &(win_id, bounds) in bottom_to_top.iter().rev() {
        if own_window_ids.contains(&win_id) {
            continue;
        }
        if bounds.2.saturating_sub(bounds.0) < 24 || bounds.3.saturating_sub(bounds.1) < 24 {
            continue;
        }
        let z = out.len() as u32;
        out.push(ScreenWindowRect {
            window_id: win_id,
            bounds,
            z_order: z,
            owner_app: None,
        });
    }
    out
}

/// Clips RandR outputs to the current root and collapses mirrored outputs.
#[cfg(any(target_os = "linux", test))]
fn capture_rects(root: ScreenRect, outputs: &[ScreenRect]) -> Vec<ScreenRect> {
    let mut rects = Vec::new();
    for &(l, t, r, b) in outputs {
        let clipped = (l.max(root.0), t.max(root.1), r.min(root.2), b.min(root.3));
        if clipped.0 < clipped.2 && clipped.1 < clipped.3 && !rects.contains(&clipped) {
            rects.push(clipped);
        }
    }
    if rects.is_empty() && root.0 < root.2 && root.1 < root.3 {
        rects.push(root);
    }
    rects
}

#[cfg(target_os = "linux")]
pub(crate) mod linux_impl {
    use std::ffi::{c_int, c_ulong};

    use cbx_model::{CapturedDisplayFrame, ScreenWindowRect, WindowRole};
    use cbx_platform_shared::{extract_masked_pixel_rgb, global_window_roles};

    use super::{capture_rects, reverse_ewmh_stacking_to_z_order};
    use crate::ffi::x11::{
        XA_CARDINAL, XA_WINDOW, XImage, capture_x11_root_bgra, u64_to_ulong, ulong_to_u64,
        ulong_to_usize, with_x11,
    };

    /// Converts a live XImage with its stride, byte order and color masks intact.
    pub(in crate::ffi) unsafe fn decode_image(
        raw: *mut XImage,
        pixel_reader: Option<unsafe extern "C" fn(*mut XImage, c_int, c_int) -> c_ulong>,
        len: usize,
    ) -> Option<Vec<u8>> {
        // SAFETY: The caller holds the XImage guard and has validated the image and its geometry.
        let image = unsafe { &*raw };
        let (w, h) = (image.width, image.height);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len).ok()?;
        let stride = usize::try_from(image.bytes_per_line).ok()?;
        let row_bytes = w as usize * 4;
        if image.bits_per_pixel == 32
            && image.byte_order == 0
            && stride >= row_bytes
            && (image.red_mask, image.green_mask, image.blue_mask) == (0xff0000, 0xff00, 0xff)
        {
            // SAFETY: XGetImage allocated one stride per row and the layout was checked above.
            let rows = unsafe {
                std::slice::from_raw_parts(image.data.cast::<u8>(), stride.checked_mul(h as usize)?)
            };
            for row in rows.chunks(stride) {
                bytes.extend_from_slice(&row[..row_bytes]);
            }
            for pixel in bytes.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        } else {
            let get_pixel = pixel_reader?;
            for row in 0..h {
                for col in 0..w {
                    // SAFETY: The coordinates are within this live XImage.
                    let raw_pixel = unsafe { get_pixel(raw, col, row) };
                    let color = extract_masked_pixel_rgb(
                        ulong_to_u64(raw_pixel),
                        ulong_to_u64(image.red_mask),
                        ulong_to_u64(image.green_mask),
                        ulong_to_u64(image.blue_mask),
                    );
                    bytes.extend_from_slice(&[color.b, color.g, color.r, 255]);
                }
            }
        }
        Some(bytes)
    }

    pub(crate) fn capture_all_x11_displays() -> Result<Vec<CapturedDisplayFrame>, String> {
        let rects = with_x11(|conn| {
            let root = conn
                .window_rect(conn.root())
                .or_else(|| conn.default_screen_dimensions().map(|(w, h)| (0, 0, w, h)))?;
            let outputs = conn.query_xrandr_displays().unwrap_or_default();
            Some(capture_rects(root, &outputs))
        })
        .flatten()
        .ok_or_else(|| "X11 capture could not read root window geometry".to_owned())?;

        let frames: Vec<_> = rects
            .into_iter()
            .enumerate()
            .filter_map(|(idx, bounds)| {
                let w = bounds.2.checked_sub(bounds.0)? as u32;
                let h = bounds.3.checked_sub(bounds.1)? as u32;
                let bgra_bytes = capture_x11_root_bgra(bounds.0, bounds.1, w, h)?;
                Some(CapturedDisplayFrame {
                    display_id: idx as u32 + 1,
                    bounds,
                    scale_factor: 1.0,
                    logical_x: bounds.0 as f32,
                    logical_y: bounds.1 as f32,
                    logical_width: w as f32,
                    logical_height: h as f32,
                    width_px: w,
                    height_px: h,
                    bgra_bytes,
                })
            })
            .collect();

        if frames.is_empty() {
            Err("XGetImage returned no display frames".to_owned())
        } else {
            Ok(frames)
        }
    }

    /// Enumerates windows visible on the current EWMH desktop in front-to-back order.
    pub(crate) fn list_x11_visible_windows(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
        with_x11(|conn| {
            let root = conn.root();
            let clients = conn.atom("_NET_CLIENT_LIST_STACKING");
            let stacking = conn.read_u64_prop(root, clients, XA_WINDOW);
            let current_desktop = conn.atom("_NET_CURRENT_DESKTOP");
            let desktop = conn
                .read_u64_prop(root, current_desktop, XA_CARDINAL)
                .first()
                .copied();
            let window_desktop = conn.atom("_NET_WM_DESKTOP");
            let extents = conn.atom("_NET_FRAME_EXTENTS");
            let roles = global_window_roles();
            let candidates: Vec<_> = stacking
                .into_iter()
                .filter_map(|id| {
                    let window = u64_to_ulong(id);
                    let role = roles.role_of(ulong_to_usize(window));
                    if exclude_own_windows
                        && role != Some(WindowRole::PinSticker)
                        && (role.is_some() || conn.window_pid(window) == Some(std::process::id()))
                    {
                        return None;
                    }
                    if conn.window_has_net_wm_state(window, "_NET_WM_STATE_HIDDEN")
                        || desktop
                            .zip(
                                conn.read_u64_prop(window, window_desktop, XA_CARDINAL)
                                    .first()
                                    .copied(),
                            )
                            .is_some_and(|(active, assigned)| {
                                assigned != active && assigned != u64::from(u32::MAX)
                            })
                    {
                        return None;
                    }

                    let (l, t, r, b) = conn.window_rect(window)?;
                    let decorations = conn.read_u64_prop(window, extents, XA_CARDINAL);
                    let bounds = match decorations.as_slice() {
                        &[left, right, top, bottom] => (
                            l.saturating_sub(i32::try_from(left).unwrap_or(0)),
                            t.saturating_sub(i32::try_from(top).unwrap_or(0)),
                            r.saturating_add(i32::try_from(right).unwrap_or(0)),
                            b.saturating_add(i32::try_from(bottom).unwrap_or(0)),
                        ),
                        _ => (l, t, r, b),
                    };
                    Some((id, bounds))
                })
                .collect();
            reverse_ewmh_stacking_to_z_order(&candidates, &[])
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewmh_stacking_reverses_to_top_down_z_order_and_skips_own_windows() {
        let stacking = vec![
            (10, (0, 0, 800, 600)),
            (20, (100, 100, 500, 400)),
            (30, (200, 200, 600, 500)),
            (40, (0, 0, 10, 10)),
        ];
        let res = reverse_ewmh_stacking_to_z_order(&stacking, &[20]);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].window_id, 30);
        assert_eq!(res[0].z_order, 0);
        assert_eq!(res[1].window_id, 10);
        assert_eq!(res[1].z_order, 1);
    }

    #[test]
    fn screenshot_uses_full_monitor_bounds_and_deduplicates_mirrors() {
        let root = (0, 0, 3840, 1080);
        let outputs = [
            (0, 0, 1920, 1080),
            (1920, -40, 4000, 1080),
            (0, 0, 1920, 1080),
        ];
        assert_eq!(
            capture_rects(root, &outputs),
            [(0, 0, 1920, 1080), (1920, 0, 3840, 1080)]
        );
        assert_eq!(capture_rects(root, &[]), [root]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a private X11 display such as Xvfb"]
    fn captures_full_x11_root_with_opaque_pixels() {
        let frames = linux_impl::capture_all_x11_displays().expect("capture from isolated X11");
        let root = crate::ffi::x11::with_x11(|conn| conn.window_rect(conn.root()))
            .flatten()
            .expect("root bounds");
        assert_eq!(frames.len(), 1);
        let frame = &frames[0];
        assert_eq!(frame.bounds, root);
        assert_eq!(
            frame.bgra_bytes.len(),
            (frame.width_px * frame.height_px * 4) as usize
        );
        assert!(
            frame
                .bgra_bytes
                .as_chunks::<4>()
                .0
                .iter()
                .all(|pixel| pixel[3] == 255)
        );
    }
}
