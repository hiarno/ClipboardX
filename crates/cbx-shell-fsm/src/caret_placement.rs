//! Non-occluding caret/input-box and cursor popup placement inside a target monitor work area.

use cbx_model::work_span_bounds;

pub(crate) fn rect_overlap_area(a: (i64, i64, i64, i64), b: (i64, i64, i64, i64)) -> i64 {
    let ox = (a.2.min(b.2) - a.0.max(b.0)).max(0);
    let oy = (a.3.min(b.3) - a.1.max(b.1)).max(0);
    ox.saturating_mul(oy)
}

fn candidate_score(
    origin: (i32, i32),
    pw: i64,
    ph: i64,
    avoid_box: (i64, i64, i64, i64),
) -> (i64, i64) {
    let ox = i64::from(origin.0);
    let oy = i64::from(origin.1);
    let overlap = rect_overlap_area((ox, oy, ox + pw, oy + ph), avoid_box);
    let panel_cx = ox + pw / 2;
    let panel_cy = oy + ph / 2;
    let avoid_cx = avoid_box.0 + (avoid_box.2 - avoid_box.0) / 2;
    let avoid_cy = avoid_box.1 + (avoid_box.3 - avoid_box.1) / 2;
    let dist = (panel_cx - avoid_cx).abs() + (panel_cy - avoid_cy).abs();
    (overlap, dist)
}

/// Resolves a non-occluding popup origin near `caret_rect` (caret or full compact input box)
/// inside `cwork`.
///
/// Placement priority:
/// 1. Below `caret_rect` (`cb + gap`) when it fits inside the work area.
/// 2. Above `caret_rect` (`ct - gap - phys_h`) when it fits inside the work area.
/// 3. To the right of `caret_rect` (`cr + gap`) when neither below nor above fits vertically.
/// 4. To the left of `caret_rect` (`cl - gap - phys_w`).
/// 5. Tight-display fallback: evaluates the 4 clamped cardinal positions plus all 4 work-area
///    corners, picking minimum overlap area with `caret_rect` (preferring `0`) and breaking ties
///    by proximity to the input center.
pub(crate) fn resolve_caret_popup_origin(
    caret_rect: (i32, i32, i32, i32),
    phys_w: i32,
    phys_h: i32,
    cwork: (i32, i32, i32, i32),
    margin: i32,
) -> (i32, i32) {
    let (cl, ct, cr, cb) = caret_rect;
    let (cwl, cwt, cwr, cwb) = cwork;
    let (cmin_x, cmax_x) = work_span_bounds(cwl, cwr, phys_w, margin);
    let (cmin_y, cmax_y) = work_span_bounds(cwt, cwb, phys_h, margin);
    let gap = (margin.max(0) / 2).clamp(6, 14);
    let eff_m = i64::from(margin.max(0));
    let pw = i64::from(phys_w.max(0));
    let ph = i64::from(phys_h.max(0));

    let x_aligned = cl.clamp(cmin_x, cmax_x);
    let below_y = i64::from(cb) + i64::from(gap);
    if below_y + ph <= i64::from(cwb) - eff_m {
        return (
            x_aligned,
            below_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32,
        );
    }

    let above_y = i64::from(ct) - i64::from(gap) - ph;
    if above_y >= i64::from(cwt) + eff_m {
        return (
            x_aligned,
            above_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32,
        );
    }

    let caret_mid_y = i64::from(ct) + (i64::from(cb) - i64::from(ct)) / 2;
    let side_y = (caret_mid_y - ph / 2).clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;

    let right_x = i64::from(cr) + i64::from(gap);
    if right_x + pw <= i64::from(cwr) - eff_m {
        return (
            right_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32,
            side_y,
        );
    }

    let left_x = i64::from(cl) - i64::from(gap) - pw;
    if left_x >= i64::from(cwl) + eff_m {
        return (
            left_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32,
            side_y,
        );
    }

    let avoid_box = (
        i64::from(cl),
        i64::from(ct),
        i64::from(cr.max(cl.saturating_add(1))),
        i64::from(cb.max(ct.saturating_add(1))),
    );
    let clamped_below_y = below_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;
    let clamped_above_y = above_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;
    let clamped_right_x = right_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32;
    let clamped_left_x = left_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32;

    let candidates = [
        (x_aligned, clamped_below_y),
        (x_aligned, clamped_above_y),
        (clamped_right_x, side_y),
        (clamped_left_x, side_y),
        (cmin_x, cmin_y),
        (cmax_x, cmin_y),
        (cmin_x, cmax_y),
        (cmax_x, cmax_y),
    ];

    candidates
        .into_iter()
        .min_by_key(|&cand| candidate_score(cand, pw, ph, avoid_box))
        .unwrap_or(candidates[0])
}

/// Resolves a non-occluding popup origin beside pointer `(cx, cy)` inside `work` when caret bounds
/// are unavailable, avoiding clamping on top of the pointer/input area on tight screens.
pub(crate) fn resolve_cursor_popup_origin(
    cursor: (i32, i32),
    phys_w: i32,
    phys_h: i32,
    work: (i32, i32, i32, i32),
    margin: i32,
) -> (i32, i32) {
    let (cx, cy) = cursor;
    let (wl, wt, wr, wb) = work;
    let (min_x, max_x) = work_span_bounds(wl, wr, phys_w, margin);
    let (min_y, max_y) = work_span_bounds(wt, wb, phys_h, margin);
    let offset = margin.clamp(8, 18) + 6;
    let eff_m = i64::from(margin.max(0));
    let pw = i64::from(phys_w.max(0));
    let ph = i64::from(phys_h.max(0));

    let right_x = i64::from(cx) + i64::from(offset);
    let left_x = i64::from(cx) - i64::from(offset) - pw;
    let fits_right = right_x + pw <= i64::from(wr) - eff_m;
    let fits_left = left_x >= i64::from(wl) + eff_m;

    let below_y = i64::from(cy) + i64::from(offset);
    let above_y = i64::from(cy) - i64::from(offset) - ph;
    let fits_below = below_y + ph <= i64::from(wb) - eff_m;
    let fits_above = above_y >= i64::from(wt) + eff_m;

    if (fits_right || fits_left) || (fits_below || fits_above) {
        let x = if fits_right {
            right_x
        } else if fits_left {
            left_x
        } else {
            right_x
        }
        .clamp(i64::from(min_x), i64::from(max_x)) as i32;
        let y = if fits_below {
            below_y
        } else if fits_above {
            above_y
        } else {
            below_y
        }
        .clamp(i64::from(min_y), i64::from(max_y)) as i32;
        return (x, y);
    }

    let pad = i64::from(offset);
    let avoid_box = (
        i64::from(cx) - pad,
        i64::from(cy) - pad,
        i64::from(cx) + pad,
        i64::from(cy) + pad,
    );
    let candidates = [
        (min_x, min_y),
        (max_x, min_y),
        (min_x, max_y),
        (max_x, max_y),
    ];
    candidates
        .into_iter()
        .min_by_key(|&cand| candidate_score(cand, pw, ph, avoid_box))
        .unwrap_or(candidates[0])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wechat_input_box_on_top_bottom_and_left_right_monitors_avoids_occlusion() {
        // Top/bottom dual-monitor setup: external 1080p above MacBook 1440x900.
        let top_work = (0, -1055, 1920, 0);
        let bottom_work = (0, 25, 1440, 845);

        // WeChat compose box at bottom of upper monitor: popup must sit strictly above it.
        let top_input = (420, -210, 1120, -30);
        let (tx, ty) = resolve_caret_popup_origin(top_input, 360, 480, top_work, 12);
        assert!(ty + 480 <= top_input.1);
        assert_eq!(
            rect_overlap_area(
                (
                    i64::from(tx),
                    i64::from(ty),
                    i64::from(tx) + 360,
                    i64::from(ty) + 480
                ),
                (420, -210, 1120, -30),
            ),
            0
        );

        // WeChat compose box near bottom-right of lower laptop monitor: corner/above avoids it.
        let bottom_input = (580, 420, 1280, 620);
        let (bx, by) = resolve_caret_popup_origin(bottom_input, 480, 500, bottom_work, 12);
        assert_eq!(
            rect_overlap_area(
                (
                    i64::from(bx),
                    i64::from(by),
                    i64::from(bx) + 480,
                    i64::from(by) + 500
                ),
                (580, 420, 1280, 620),
            ),
            0
        );

        // Left/right dual-monitor setup: WeChat on left negative-X monitor, compose box mid-screen.
        let left_work = (-1920, 25, 0, 1040);
        let left_input = (-1400, 460, -700, 640);
        let (lx, ly) = resolve_caret_popup_origin(left_input, 360, 500, left_work, 12);
        assert!(lx >= left_work.0 && lx + 360 <= left_work.2);
        assert_eq!(
            rect_overlap_area(
                (
                    i64::from(lx),
                    i64::from(ly),
                    i64::from(lx) + 360,
                    i64::from(ly) + 500
                ),
                (-1400, 460, -700, 640),
            ),
            0
        );
    }

    #[test]
    fn tight_dual_pane_panel_picks_zero_overlap_corner_over_overlapping_cardinal() {
        // 1440x900 laptop work area, wide dual-pane panel 640x500, input box in lower-right.
        // Neither below, above, right, nor left fits cleanly, so corner fallback picks top-left.
        let work = (0, 25, 1440, 860);
        let input = (720, 440, 1380, 640);
        let (px, py) = resolve_caret_popup_origin(input, 640, 500, work, 12);
        assert_eq!(
            rect_overlap_area(
                (
                    i64::from(px),
                    i64::from(py),
                    i64::from(px) + 640,
                    i64::from(py) + 500
                ),
                (720, 440, 1380, 640),
            ),
            0
        );
    }
}
