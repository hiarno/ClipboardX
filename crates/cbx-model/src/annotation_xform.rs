fn hit_test_box_handles(
    p: AnnotationPoint,
    r: AnnotationRect,
    hit_radius_logical: f32,
    scale: f32,
    corners_only: bool,
) -> Option<ResizeHandle> {
    let rad = (hit_radius_logical * safe_hit_scale(scale)).max(6.0);
    let rad_sq = rad * rad;
    let my = r.y + r.height * 0.5;
    let rx = r.x + r.width;
    let by = r.y + r.height;
    let corners = [
        (ResizeHandle::TopLeft, r.x, r.y),
        (ResizeHandle::TopRight, rx, r.y),
        (ResizeHandle::BottomRight, rx, by),
        (ResizeHandle::BottomLeft, r.x, by),
    ];
    for (handle, hx, hy) in corners {
        let dx = p.x - hx;
        let dy = p.y - hy;
        if dx * dx + dy * dy <= rad_sq {
            return Some(handle);
        }
    }
    if corners_only {
        return None;
    }
    for (handle, hx, hy) in [(ResizeHandle::Right, rx, my), (ResizeHandle::Left, r.x, my)] {
        let dx = p.x - hx;
        let dy = p.y - hy;
        if dx * dx + dy * dy <= rad_sq {
            return Some(handle);
        }
    }
    None
}

fn map_points_into_rect(
    dest: &mut Vec<AnnotationPoint>,
    src: &[AnnotationPoint],
    init: AnnotationRect,
    nx: f32,
    ny: f32,
    nw: f32,
    nh: f32,
) {
    dest.clear();
    dest.reserve(src.len());
    let iw = init.width.max(1.0);
    let ih = init.height.max(1.0);
    for p in src {
        dest.push(AnnotationPoint::new(
            nx + (p.x - init.x) / iw * nw,
            ny + (p.y - init.y) / ih * nh,
        ));
    }
}
