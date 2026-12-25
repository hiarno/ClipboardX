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

fn candidate_score_with_margin(
    origin: (i32, i32),
    pw: i64,
    ph: i64,
    avoid_box: (i64, i64, i64, i64),
    margin_bounds: (i32, i32, i32, i32),
) -> (i64, u8, i64) {
    let (overlap, dist) = candidate_score(origin, pw, ph, avoid_box);
    let (cmin_x, cmax_x, cmin_y, cmax_y) = margin_bounds;
    let outside_margin =
        origin.0 < cmin_x || origin.0 > cmax_x || origin.1 < cmin_y || origin.1 > cmax_y;
    (overlap, u8::from(outside_margin), dist)
}

/// Resolves a non-occluding popup origin near `caret_rect` (caret or full compact input box)
/// inside `cwork`.
///
/// Placement priority:
/// 1. Below `avoid_box` (`avoid_box.3 + gap`) when it fits inside the work area without overlap.
/// 2. Above `avoid_box` (`avoid_box.1 - gap - phys_h`) when it fits without overlap.
/// 3. To the right of `avoid_box` (`avoid_box.2 + gap`) when neither below nor above fits vertically.
/// 4. To the left of `avoid_box` (`avoid_box.0 - gap - phys_w`).
/// 5. Tight-display fallback: evaluates margin-inset and edge-flush cardinal positions plus all 4
///    corners, strictly preferring zero overlap, then margin clearance, then proximity.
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
    let (edge_min_x, edge_max_x) = work_span_bounds(cwl, cwr, phys_w, 0);
    let (edge_min_y, edge_max_y) = work_span_bounds(cwt, cwb, phys_h, 0);
    let gap = margin.max(8);
    let eff_m = i64::from(margin.max(0));
    let pw = i64::from(phys_w.max(0));
    let ph = i64::from(phys_h.max(0));

    let caret_w = i64::from(cr.saturating_sub(cl).max(1));
    let caret_h = i64::from(cb.saturating_sub(ct).max(1));
    let is_bare_caret =
        caret_w <= i64::from(margin.max(8)) && caret_h <= i64::from(margin.max(8)) * 4;
    let v_pad = if is_bare_caret {
        (caret_h / 2).clamp(i64::from(gap) / 2, i64::from(gap))
    } else {
        0
    };
    let avoid_box = (
        i64::from(cl),
        i64::from(ct) - v_pad,
        i64::from(cr.max(cl.saturating_add(1))),
        i64::from(cb.max(ct.saturating_add(1))) + v_pad,
    );
    let is_clear = |(x, y): (i32, i32)| {
        rect_overlap_area(
            (
                i64::from(x),
                i64::from(y),
                i64::from(x) + pw,
                i64::from(y) + ph,
            ),
            avoid_box,
        ) == 0
    };

    let x_aligned = cl.clamp(cmin_x, cmax_x);
    let below_y = avoid_box.3 + i64::from(gap);
    if below_y + ph <= i64::from(cwb) - eff_m {
        let cand = (
            x_aligned,
            below_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32,
        );
        if is_clear(cand) {
            return cand;
        }
    }

    let above_y = avoid_box.1 - i64::from(gap) - ph;
    if above_y >= i64::from(cwt) + eff_m {
        let cand = (
            x_aligned,
            above_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32,
        );
        if is_clear(cand) {
            return cand;
        }
    }

    let caret_mid_y = avoid_box.1 + (avoid_box.3 - avoid_box.1) / 2;
    let side_y = (caret_mid_y - ph / 2).clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;

    let right_x = avoid_box.2 + i64::from(gap);
    if right_x + pw <= i64::from(cwr) - eff_m {
        let cand = (
            right_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32,
            side_y,
        );
        if is_clear(cand) {
            return cand;
        }
    }

    let left_x = avoid_box.0 - i64::from(gap) - pw;
    if left_x >= i64::from(cwl) + eff_m {
        let cand = (
            left_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32,
            side_y,
        );
        if is_clear(cand) {
            return cand;
        }
    }

    let clamped_below_y = below_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;
    let clamped_above_y = above_y.clamp(i64::from(cmin_y), i64::from(cmax_y)) as i32;
    let clamped_right_x = right_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32;
    let clamped_left_x = left_x.clamp(i64::from(cmin_x), i64::from(cmax_x)) as i32;
    let margin_bounds = (cmin_x, cmax_x, cmin_y, cmax_y);

    let candidates = [
        (x_aligned, clamped_below_y),
        (x_aligned, clamped_above_y),
        (clamped_right_x, side_y),
        (clamped_left_x, side_y),
        (cmin_x, cmin_y),
        (cmax_x, cmin_y),
        (cmin_x, cmax_y),
        (cmax_x, cmax_y),
        (x_aligned, edge_max_y),
        (x_aligned, edge_min_y),
        (edge_max_x, side_y),
        (edge_min_x, side_y),
        (edge_min_x, edge_min_y),
        (edge_max_x, edge_min_y),
        (edge_min_x, edge_max_y),
        (edge_max_x, edge_max_y),
    ];

    candidates
        .into_iter()
        .min_by_key(|&cand| candidate_score_with_margin(cand, pw, ph, avoid_box, margin_bounds))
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
    let offset = margin.max(10) + (margin.max(10) / 2);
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

    if fits_below || fits_above {
        let x = if fits_right {
            right_x
        } else if fits_left {
            left_x
        } else {
            i64::from(cx)
        }
        .clamp(i64::from(min_x), i64::from(max_x)) as i32;
        let y = if fits_below { below_y } else { above_y }.clamp(i64::from(min_y), i64::from(max_y))
            as i32;
        return (x, y);
    }

    if fits_right || fits_left {
        let x = if fits_right { right_x } else { left_x }.clamp(i64::from(min_x), i64::from(max_x))
            as i32;
        let y = (i64::from(cy) - ph / 2).clamp(i64::from(min_y), i64::from(max_y)) as i32;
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

    #[test]
    fn hidpi_gap_bare_caret_padding_edge_fallback_and_cursor_centering() {
        // 2x Retina DPI (margin = 24): visual gap stays 24px (12pt), not clamped to 12px.
        let work_2x = (0, 0, 2880, 1800);
        let input_2x = (400, 1400, 1600, 1640);
        let (_, above_2x_y) = resolve_caret_popup_origin(input_2x, 720, 880, work_2x, 24);
        assert_eq!(above_2x_y, 1400 - 24 - 880);

        // Bare 2x20pt caret inside a 44pt single-line input box clears vertical padding below/above.
        let work = (0, 0, 1440, 900);
        let bare_top = (300, 112, 302, 132);
        let (_, below_y) = resolve_caret_popup_origin(bare_top, 360, 420, work, 12);
        assert!(below_y >= 132 + 10 + 12);
        let bare_bot = (300, 768, 302, 788);
        let (_, above_y) = resolve_caret_popup_origin(bare_bot, 360, 420, work, 12);
        assert!(above_y + 420 <= 768 - 10 - 12);

        // Tight display where `below` is 4px shy of `margin`: edge-flush zero-overlap wins.
        let tight_work = (0, 0, 800, 900);
        let mid_input = (100, 380, 700, 460);
        let (_, tight_y) = resolve_caret_popup_origin(mid_input, 400, 436, tight_work, 12);
        assert_eq!(
            rect_overlap_area(
                (100, i64::from(tight_y), 500, i64::from(tight_y) + 436),
                (100, 380, 700, 460),
            ),
            0
        );

        // Cursor popup on tight vertical display centers `y` around cursor when docked horizontally.
        let (cx_pos, cy_pos) = resolve_cursor_popup_origin((300, 450), 360, 860, work, 12);
        assert_eq!(cx_pos, 300 + 18);
        assert_eq!(cy_pos, 450 - 430);
        let (cx_2x, _) = resolve_cursor_popup_origin((600, 900), 720, 880, work_2x, 24);
        assert_eq!(cx_2x, 600 + 36);
    }
}
