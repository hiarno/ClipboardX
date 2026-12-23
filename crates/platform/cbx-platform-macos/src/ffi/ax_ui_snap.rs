//! Bounded macOS Accessibility (`AXUIElement`) child-element rectangle enumeration for
//! Snipaste-style UI element hover-snapping during interactive screenshot capture.
//!
//! Gracefully returns empty when Accessibility permission is not granted, and enforces strict
//! per-capture time (`35ms`), depth (`5`), and node (`220`) budgets so screenshot entry stays
//! instant on large Electron/browser accessibility trees.

use cbx_model::{ScreenRect, ScreenWindowRect};

/// Minimum physical pixel width and height for an Accessibility UI element to be snap-eligible.
pub(crate) const MIN_UI_ELEMENT_DIM_PX: i32 = 16;

/// Merges top-level visible windows (in front-to-back order) with their corresponding child
/// Accessibility UI element rectangles.
///
/// Within each window, child UI elements are ordered smallest-area-first ahead of the enclosing
/// window itself so hover-snapping prefers the most specific control under the cursor while
/// preserving strict inter-window Z-order occlusion.
pub(crate) fn merge_window_and_ui_element_rects(
    windows: &[ScreenWindowRect],
    elements_by_window: &[Vec<ScreenRect>],
) -> Vec<ScreenWindowRect> {
    let mut out = Vec::with_capacity(windows.len());
    let mut next_z: u32 = 0;

    for (idx, win) in windows.iter().enumerate() {
        let (wl, wt, wr, wb) = win.bounds;
        if wr <= wl || wb <= wt {
            continue;
        }
        let win_area = i64::from(wr - wl).saturating_mul(i64::from(wb - wt));

        if let Some(raw_children) = elements_by_window.get(idx) {
            let mut clipped: Vec<(i64, ScreenRect)> = raw_children
                .iter()
                .filter_map(|&(el, et, er, eb)| {
                    let cl = el.max(wl);
                    let ct = et.max(wt);
                    let cr = er.min(wr);
                    let cb = eb.min(wb);
                    let cw = cr.saturating_sub(cl);
                    let ch = cb.saturating_sub(ct);
                    if cw < MIN_UI_ELEMENT_DIM_PX || ch < MIN_UI_ELEMENT_DIM_PX {
                        return None;
                    }
                    let area = i64::from(cw).saturating_mul(i64::from(ch));
                    // Drop elements virtually identical to the enclosing window frame.
                    if area.saturating_mul(100) >= win_area.saturating_mul(96) {
                        return None;
                    }
                    Some((area, (cl, ct, cr, cb)))
                })
                .collect();

            clipped.sort_by_key(|&(area, rect)| (area, rect));
            clipped.dedup_by_key(|&mut (_, rect)| rect);

            for (_, rect) in clipped {
                out.push(ScreenWindowRect {
                    bounds: rect,
                    z_order: next_z,
                    window_id: win.window_id,
                    owner_app: win.owner_app.clone(),
                });
                next_z = next_z.saturating_add(1);
            }
        }

        out.push(ScreenWindowRect {
            bounds: win.bounds,
            z_order: next_z,
            window_id: win.window_id,
            owner_app: win.owner_app.clone(),
        });
        next_z = next_z.saturating_add(1);
    }

    out
}

#[cfg(target_os = "macos")]
mod native {
    use std::collections::{HashSet, VecDeque};
    use std::ffi::c_void;
    use std::ptr::null_mut;
    use std::time::{Duration, Instant};

    use cbx_model::{ScreenRect, ScreenWindowRect};

    use crate::ffi::ax_cg::{
        AXUIElementCopyAttributeValue, AXUIElementCreateApplication,
        AXUIElementSetMessagingTimeout, CFArrayGetCount, CFArrayGetValueAtIndex, CfGuard,
        K_AX_VALUE_TYPE_CGPOINT, K_AX_VALUE_TYPE_CGSIZE, ax_value_get_value, cf_str,
        is_accessibility_trusted,
    };
    use crate::ffi::cocoa_display::CocoaMultiDisplaySpace;
    use crate::ffi::objc::{CgPoint, CgSize};

    const MAX_TARGET_PIDS: usize = 3;
    const MAX_BFS_DEPTH: usize = 5;
    const MAX_TOTAL_NODES: usize = 220;
    const MAX_ELEMENTS_PER_WINDOW: usize = 64;
    const TOTAL_TIME_BUDGET: Duration = Duration::from_millis(35);

    #[cfg_attr(
        target_vendor = "apple",
        link(name = "CoreFoundation", kind = "framework")
    )]
    unsafe extern "C" {
        fn CFRetain(cf: *const c_void) -> *const c_void;
    }

    fn copy_ax_element_rect_pts(
        element: *mut c_void,
        pos_key: *const c_void,
        size_key: *const c_void,
    ) -> Option<(f64, f64, f64, f64)> {
        if element.is_null() {
            return None;
        }
        let mut pos_val: *mut c_void = null_mut();
        // SAFETY: Copies `AXPosition` attribute from a live `AXUIElementRef` under the Copy Rule.
        let pos_err = unsafe { AXUIElementCopyAttributeValue(element, pos_key, &mut pos_val) };
        if pos_err != 0 || pos_val.is_null() {
            return None;
        }
        // SAFETY: `pos_val` is owned under CoreFoundation Copy Rule.
        let pos_guard = unsafe { CfGuard::from_owned(pos_val.cast_const()) }?;

        let mut size_val: *mut c_void = null_mut();
        // SAFETY: Copies `AXSize` attribute from a live `AXUIElementRef` under the Copy Rule.
        let size_err = unsafe { AXUIElementCopyAttributeValue(element, size_key, &mut size_val) };
        if size_err != 0 || size_val.is_null() {
            return None;
        }
        // SAFETY: `size_val` is owned under CoreFoundation Copy Rule.
        let size_guard = unsafe { CfGuard::from_owned(size_val.cast_const()) }?;

        let mut pt = CgPoint::default();
        let mut sz = CgSize::default();
        // SAFETY: `pt` and `sz` match `K_AX_VALUE_TYPE_CGPOINT` and `K_AX_VALUE_TYPE_CGSIZE`.
        let ok = unsafe {
            ax_value_get_value(
                pos_guard.as_ptr(),
                K_AX_VALUE_TYPE_CGPOINT,
                (&mut pt as *mut CgPoint).cast::<c_void>(),
            ) && ax_value_get_value(
                size_guard.as_ptr(),
                K_AX_VALUE_TYPE_CGSIZE,
                (&mut sz as *mut CgSize).cast::<c_void>(),
            )
        };
        if !ok
            || !pt.x.is_finite()
            || !pt.y.is_finite()
            || !sz.width.is_finite()
            || !sz.height.is_finite()
            || sz.width < 12.0
            || sz.height < 12.0
        {
            return None;
        }
        Some((pt.x, pt.y, sz.width, sz.height))
    }

    fn rects_overlap(a: ScreenRect, b: ScreenRect) -> bool {
        a.0 < b.2 && a.2 > b.0 && a.1 < b.3 && a.3 > b.1
    }

    fn collect_app_ui_rects(
        pid: i32,
        space: &CocoaMultiDisplaySpace,
        deadline: Instant,
        remaining_nodes: &mut usize,
    ) -> Vec<ScreenRect> {
        let (Some(k_windows), Some(k_children), Some(k_pos), Some(k_size)) = (
            cf_str("AXWindows"),
            cf_str("AXChildren"),
            cf_str("AXPosition"),
            cf_str("AXSize"),
        ) else {
            return Vec::new();
        };

        // SAFETY: `AXUIElementCreateApplication` returns an owned `AXUIElementRef` released by `CfGuard`.
        let Some(app_el) = (unsafe { CfGuard::from_owned(AXUIElementCreateApplication(pid)) })
        else {
            return Vec::new();
        };
        // Bound per-call Mach IPC timeout so a hung foreground app cannot stall screenshot launch.
        // SAFETY: `app_el` is a live `AXUIElementRef` created above.
        unsafe {
            let _ = AXUIElementSetMessagingTimeout(app_el.as_ptr().cast_mut(), 0.025);
        }

        let mut win_arr_raw: *mut c_void = null_mut();
        // SAFETY: Copies `AXWindows` array from the live application `AXUIElementRef`.
        let err = unsafe {
            AXUIElementCopyAttributeValue(
                app_el.as_ptr().cast_mut(),
                k_windows.as_ptr(),
                &mut win_arr_raw,
            )
        };
        if err != 0 || win_arr_raw.is_null() {
            return Vec::new();
        }
        // SAFETY: `win_arr_raw` is owned under CoreFoundation Copy Rule.
        let Some(win_arr) = (unsafe { CfGuard::from_owned(win_arr_raw.cast_const()) }) else {
            return Vec::new();
        };

        let mut queue: VecDeque<(CfGuard, usize)> = VecDeque::new();
        // SAFETY: Iterates the live `CFArrayRef` of `AXUIElementRef` windows and retains each item
        // into `CfGuard` so queue entries outlive `win_arr`.
        unsafe {
            let count = CFArrayGetCount(win_arr.as_ptr()).min(4);
            for i in 0..count {
                let item = CFArrayGetValueAtIndex(win_arr.as_ptr(), i);
                if !item.is_null()
                    && let Some(retained) = CfGuard::from_owned(CFRetain(item))
                {
                    queue.push_back((retained, 0));
                }
            }
        }

        let mut collected = Vec::new();
        while let Some((node, depth)) = queue.pop_front() {
            if Instant::now() >= deadline
                || *remaining_nodes == 0
                || collected.len() >= MAX_ELEMENTS_PER_WINDOW * 2
            {
                break;
            }
            *remaining_nodes = remaining_nodes.saturating_sub(1);
            // SAFETY: `node` is a live `AXUIElementRef` retained inside the BFS queue.
            unsafe {
                let _ = AXUIElementSetMessagingTimeout(node.as_ptr().cast_mut(), 0.020);
            }

            if depth > 0
                && let Some((x, y, w, h)) = copy_ax_element_rect_pts(
                    node.as_ptr().cast_mut(),
                    k_pos.as_ptr(),
                    k_size.as_ptr(),
                )
                && let Some(phys) = space.top_left_float_rect_to_phys(x, y, w, h)
                && phys.2 > phys.0
                && phys.3 > phys.1
            {
                collected.push(phys);
            }

            if depth >= MAX_BFS_DEPTH {
                continue;
            }

            let mut children_raw: *mut c_void = null_mut();
            // SAFETY: Copies `AXChildren` array from the live `AXUIElementRef`.
            let c_err = unsafe {
                AXUIElementCopyAttributeValue(
                    node.as_ptr().cast_mut(),
                    k_children.as_ptr(),
                    &mut children_raw,
                )
            };
            if c_err != 0 || children_raw.is_null() {
                continue;
            }
            // SAFETY: `children_raw` is owned under CoreFoundation Copy Rule.
            let Some(children_arr) = (unsafe { CfGuard::from_owned(children_raw.cast_const()) })
            else {
                continue;
            };
            // SAFETY: Iterates child elements up to a bounded fan-out and retains each for the queue.
            unsafe {
                let child_count = CFArrayGetCount(children_arr.as_ptr()).min(32);
                for i in 0..child_count {
                    if *remaining_nodes == 0 {
                        break;
                    }
                    let child = CFArrayGetValueAtIndex(children_arr.as_ptr(), i);
                    if !child.is_null()
                        && let Some(retained) = CfGuard::from_owned(CFRetain(child))
                    {
                        queue.push_back((retained, depth + 1));
                    }
                }
            }
        }

        collected
    }

    pub(crate) fn collect_ax_ui_element_rects_for_windows(
        windows: &[ScreenWindowRect],
        window_pids: &[i32],
        space: &CocoaMultiDisplaySpace,
    ) -> Vec<Vec<ScreenRect>> {
        let mut by_window = vec![Vec::new(); windows.len()];
        if windows.is_empty() || windows.len() != window_pids.len() || !is_accessibility_trusted() {
            return by_window;
        }

        let deadline = Instant::now() + TOTAL_TIME_BUDGET;
        let mut remaining_nodes = MAX_TOTAL_NODES;
        let mut visited_pids = HashSet::new();

        for (win_idx, (&pid, win)) in window_pids.iter().zip(windows.iter()).enumerate() {
            if Instant::now() >= deadline
                || remaining_nodes == 0
                || visited_pids.len() >= MAX_TARGET_PIDS
            {
                break;
            }
            if pid <= 0 || !visited_pids.insert(pid) {
                continue;
            }

            let rects = collect_app_ui_rects(pid, space, deadline, &mut remaining_nodes);
            if rects.is_empty() {
                continue;
            }

            // Assign each collected UI element to the topmost window of that PID that contains it.
            for rect in rects {
                let target_idx = window_pids
                    .iter()
                    .enumerate()
                    .skip(win_idx)
                    .find(|&(i, &p)| p == pid && rects_overlap(windows[i].bounds, rect))
                    .map(|(i, _)| i)
                    .unwrap_or(win_idx);
                if by_window[target_idx].len() < MAX_ELEMENTS_PER_WINDOW {
                    by_window[target_idx].push(rect);
                }
            }
            let _ = win;
        }

        by_window
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::collect_ax_ui_element_rects_for_windows;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_window_and_ui_element_rects_orders_smallest_elements_before_enclosing_window() {
        let windows = vec![
            ScreenWindowRect {
                bounds: (100, 100, 900, 700),
                z_order: 0,
                window_id: 10,
                owner_app: Some("Safari".to_owned()),
            },
            ScreenWindowRect {
                bounds: (0, 0, 1440, 900),
                z_order: 1,
                window_id: 20,
                owner_app: Some("Finder".to_owned()),
            },
        ];
        let elements = vec![
            vec![
                (120, 120, 880, 180), // toolbar (760x60 = 45600)
                (140, 130, 220, 170), // button (80x40 = 3200)
                (140, 130, 220, 170), // duplicate button -> deduped
                (100, 100, 900, 700), // identical to window -> filtered
                (150, 150, 160, 160), // 10x10 tiny -> filtered
            ],
            vec![],
        ];

        let merged = merge_window_and_ui_element_rects(&windows, &elements);
        assert_eq!(merged.len(), 4);
        assert_eq!(merged[0].bounds, (140, 130, 220, 170)); // smallest button first
        assert_eq!(merged[1].bounds, (120, 120, 880, 180)); // enclosing toolbar second
        assert_eq!(merged[2].bounds, (100, 100, 900, 700)); // Safari window third
        assert_eq!(merged[3].bounds, (0, 0, 1440, 900)); // occluded Finder window last
        assert_eq!(
            merged.iter().map(|w| w.z_order).collect::<Vec<_>>(),
            vec![0, 1, 2, 3]
        );
    }
}
