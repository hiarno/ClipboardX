//! Single Source of Truth (SSOT) annotation model shared across screenshot overlays,
//! pin-sticker editors, `cbx-shell-fsm`, and off-screen raster composition.

use serde::{Deserialize, Serialize};

use crate::ResizeHandle;

/// RGBA8 color for annotation strokes, fills, and text labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct AnnotationColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl AnnotationColor {
    pub const RED: Self = Self::rgb(0xF4, 0x3F, 0x5E);
    pub const AMBER: Self = Self::rgb(0xFB, 0x92, 0x3C);
    pub const GREEN: Self = Self::rgb(0x14, 0xB8, 0xA6);
    pub const BLUE: Self = Self::rgb(0x3B, 0x82, 0xF6);
    pub const PURPLE: Self = Self::rgb(0xA8, 0x55, 0xF7);
    pub const WHITE: Self = Self::rgb(0xF8, 0xFA, 0xFC);
    pub const BLACK: Self = Self::rgb(0x0F, 0x17, 0x2A);

    pub const PALETTE: [Self; 7] = [
        Self::RED,
        Self::AMBER,
        Self::GREEN,
        Self::BLUE,
        Self::PURPLE,
        Self::WHITE,
        Self::BLACK,
    ];

    pub const GLOW_ROSE: Self = Self::rgb(0xFB, 0x71, 0x85);
    pub const GLOW_APRICOT: Self = Self::rgb(0xFD, 0xBA, 0x74);
    pub const GLOW_MINT: Self = Self::rgb(0x5E, 0xEA, 0xD4);
    pub const GLOW_SKY: Self = Self::rgb(0x60, 0xA5, 0xFA);
    pub const GLOW_LAVENDER: Self = Self::rgb(0xC0, 0x84, 0xFC);
    pub const GLOW_SLATE: Self = Self::rgb(0x94, 0xA3, 0xB8);

    /// Soft same-hue outer-glow swatches for wrapping vector strokes with a subtle diffused halo.
    pub const GLOW_PALETTE: [Self; 6] = [
        Self::GLOW_ROSE,
        Self::GLOW_APRICOT,
        Self::GLOW_MINT,
        Self::GLOW_SKY,
        Self::GLOW_LAVENDER,
        Self::GLOW_SLATE,
    ];

    /// Returns a restrained same-hue soft glow color paired with this primary stroke color.
    pub const fn default_glow_color(self) -> Self {
        match (self.r, self.g, self.b) {
            (0xF4, 0x3F, 0x5E) => Self::GLOW_ROSE,
            (0xFB, 0x92, 0x3C) => Self::GLOW_APRICOT,
            (0x14, 0xB8, 0xA6) => Self::GLOW_MINT,
            (0x3B, 0x82, 0xF6) => Self::GLOW_SKY,
            (0xA8, 0x55, 0xF7) => Self::GLOW_LAVENDER,
            (0xF8, 0xFA, 0xFC) => Self::GLOW_SLATE,
            (0x0F, 0x17, 0x2A) => Self::rgb(0x64, 0x74, 0x8B),
            _ => self,
        }
    }

    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: 255 }
    }

    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const fn to_hex_u32(self) -> u32 {
        ((self.r as u32) << 16) | ((self.g as u32) << 8) | (self.b as u32)
    }

    pub const fn from_hex_u32(hex: u32) -> Self {
        Self::rgb(
            ((hex >> 16) & 0xFF) as u8,
            ((hex >> 8) & 0xFF) as u8,
            (hex & 0xFF) as u8,
        )
    }
}

/// Active annotation tool in screenshot and pin-sticker editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AnnotationTool {
    #[default]
    Select,
    Rect,
    Ellipse,
    Arrow,
    NumberedArrow,
    Pen,
    Highlighter,
    Mosaic,
    MosaicBrush,
    Blur,
    Text,
    Eraser,
    CounterBubble,
    Spotlight,
}

/// 2D point in image pixel coordinates (origin top-left).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnnotationPoint {
    pub x: f32,
    pub y: f32,
}

impl AnnotationPoint {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
        }
    }
}

/// Axis-aligned rectangle in image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AnnotationRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl AnnotationRect {
    pub fn from_points(a: AnnotationPoint, b: AnnotationPoint) -> Self {
        let min_x = a.x.min(b.x);
        let min_y = a.y.min(b.y);
        let max_x = a.x.max(b.x);
        let max_y = a.y.max(b.y);
        Self {
            x: min_x,
            y: min_y,
            width: max_x - min_x,
            height: max_y - min_y,
        }
    }

    pub fn normalized(self) -> Self {
        let (x, w) = if self.width < 0.0 {
            (self.x + self.width, -self.width)
        } else {
            (self.x, self.width)
        };
        let (y, h) = if self.height < 0.0 {
            (self.y + self.height, -self.height)
        } else {
            (self.y, self.height)
        };
        Self {
            x,
            y,
            width: w,
            height: h,
        }
    }

    pub fn translated(self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            width: self.width,
            height: self.height,
        }
    }

    pub fn contains_with_padding(self, p: AnnotationPoint, pad: f32) -> bool {
        let r = self.normalized();
        p.x >= r.x - pad
            && p.x <= r.x + r.width + pad
            && p.y >= r.y - pad
            && p.y <= r.y + r.height + pad
    }
}

/// Geometry and styling payload for a single annotation mark.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum AnnotationKind {
    Rect {
        rect: AnnotationRect,
        color: AnnotationColor,
        stroke_width: f32,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    Ellipse {
        rect: AnnotationRect,
        color: AnnotationColor,
        stroke_width: f32,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    Arrow {
        start: AnnotationPoint,
        end: AnnotationPoint,
        color: AnnotationColor,
        stroke_width: f32,
        /// When `true`, the shaft tapers from a narrow start to a wide arrowhead.
        #[serde(default)]
        tapered: bool,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    NumberedArrow {
        start: AnnotationPoint,
        end: AnnotationPoint,
        number: u32,
        color: AnnotationColor,
        stroke_width: f32,
        badge_radius: f32,
        /// When `true`, the shaft tapers from a narrow start to a wide arrowhead.
        #[serde(default)]
        tapered: bool,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    Freehand {
        points: Vec<AnnotationPoint>,
        color: AnnotationColor,
        stroke_width: f32,
        highlighter: bool,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    Mosaic {
        rect: AnnotationRect,
        block_size: u32,
    },
    MosaicStroke {
        points: Vec<AnnotationPoint>,
        stroke_width: f32,
        block_size: u32,
    },
    Blur {
        rect: AnnotationRect,
        radius: u32,
    },
    Text {
        pos: AnnotationPoint,
        text: String,
        color: AnnotationColor,
        font_size: f32,
        /// Optional maximum line width in physical pixels for soft wrapping.
        #[serde(default)]
        max_width: Option<f32>,
    },
    CounterBubble {
        pos: AnnotationPoint,
        number: u32,
        color: AnnotationColor,
        radius: f32,
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    Spotlight {
        rect: AnnotationRect,
        dim_alpha: u8,
    },
    EraserStroke {
        points: Vec<AnnotationPoint>,
        stroke_width: f32,
    },
}

/// Selectable endpoint handle of an [`AnnotationKind::Arrow`] or [`AnnotationKind::NumberedArrow`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ArrowEndpoint {
    Start,
    End,
}

/// Pixel gap between a `NumberedArrow` start endpoint and the nearest edge of its step badge
/// so neither the arrow tail nor the selected start-endpoint drag handle obscures the numeral.
pub const NUMBERED_ARROW_BADGE_GAP: f32 = 4.5;

/// Step-badge radius derived from toolbar stroke width and display scale.
pub fn numbered_arrow_badge_radius(stroke_width: f32, display_scale: f32) -> f32 {
    let s = safe_hit_scale(display_scale);
    let w = if stroke_width.is_finite() {
        stroke_width.clamp(1.0, 24.0)
    } else {
        3.0
    };
    ((7.5 + w * 0.85) * s).clamp(9.0 * s, 18.0 * s)
}

/// Counter-bubble radius shares the numbered-arrow step-badge sizing curve.
pub fn counter_bubble_radius(stroke_width: f32, display_scale: f32) -> f32 {
    numbered_arrow_badge_radius(stroke_width, display_scale)
}

/// Numeral size inside a step badge; two-digit labels use a tighter ratio.
pub fn step_badge_font_size(rad: f32, label_len: usize) -> f32 {
    rad * if label_len > 1 { 0.86 } else { 1.08 }
}

/// Computes the step-badge center offset cleanly behind `start` along the inverse arrow axis,
/// scaling both minimum radius and gap by `coord_scale` so downsampled previews match full export.
pub fn numbered_arrow_badge_center_scaled(
    start: AnnotationPoint,
    end: AnnotationPoint,
    badge_radius: f32,
    coord_scale: f32,
) -> AnnotationPoint {
    let s = if coord_scale.is_finite() {
        coord_scale.clamp(0.1, 4.0)
    } else {
        1.0
    };
    let rad = badge_radius.max(8.0 * s);
    let offset = rad + NUMBERED_ARROW_BADGE_GAP * s;
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    let (ux, uy) = if len >= 1.0 && len.is_finite() {
        (dx / len, dy / len)
    } else {
        (1.0, 0.0)
    };
    AnnotationPoint::new(start.x - ux * offset, start.y - uy * offset)
}

/// Computes the step-badge center offset cleanly behind `start` along the inverse arrow axis.
pub fn numbered_arrow_badge_center(
    start: AnnotationPoint,
    end: AnnotationPoint,
    badge_radius: f32,
) -> AnnotationPoint {
    numbered_arrow_badge_center_scaled(start, end, badge_radius, 1.0)
}

/// Clamps a circular step-badge center so the full badge stays inside `(canvas_w, canvas_h)`.
pub fn clamp_badge_center_to_canvas(
    center: AnnotationPoint,
    rad: f32,
    canvas_w: f32,
    canvas_h: f32,
) -> AnnotationPoint {
    let cw = if canvas_w.is_finite() {
        canvas_w.max(0.0)
    } else {
        0.0
    };
    let ch = if canvas_h.is_finite() {
        canvas_h.max(0.0)
    } else {
        0.0
    };
    let r = if rad.is_finite() { rad.max(0.0) } else { 0.0 };
    let x = if cw >= r * 2.0 + 4.0 {
        center.x.clamp(r + 2.0, cw - r - 2.0)
    } else {
        center.x.clamp(0.0, cw)
    };
    let y = if ch >= r * 2.0 + 4.0 {
        center.y.clamp(r + 2.0, ch - r - 2.0)
    } else {
        center.y.clamp(0.0, ch)
    };
    AnnotationPoint::new(x, y)
}

/// Snaps `target` relative to `anchor` to the nearest multiple of 45° preserving segment length.
pub fn snap_arrow_endpoint_45_deg(
    anchor: AnnotationPoint,
    target: AnnotationPoint,
) -> AnnotationPoint {
    let dx = target.x - anchor.x;
    let dy = target.y - anchor.y;
    let len = dx.hypot(dy);
    if !len.is_finite() || len < 1.0 {
        return target;
    }
    let step = std::f32::consts::FRAC_PI_4;
    let snapped = (dy.atan2(dx) / step).round() * step;
    AnnotationPoint::new(
        anchor.x + len * snapped.cos(),
        anchor.y + len * snapped.sin(),
    )
}

/// Constrains a rectangle or ellipse drawn from `anchor` to `target` into a square/circle.
pub fn snap_rect_square_from_anchor(
    anchor: AnnotationPoint,
    target: AnnotationPoint,
) -> AnnotationRect {
    let dx = target.x - anchor.x;
    let dy = target.y - anchor.y;
    let side = dx.abs().max(dy.abs());
    let sx = if dx < 0.0 { -1.0 } else { 1.0 };
    let sy = if dy < 0.0 { -1.0 } else { 1.0 };
    let snapped = AnnotationPoint::new(anchor.x + sx * side, anchor.y + sy * side);
    AnnotationRect::from_points(anchor, snapped)
}

/// An identifiable annotation mark placed on a captured image.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationItem {
    pub id: u64,
    pub kind: AnnotationKind,
}

impl AnnotationItem {
    pub fn is_arrow(&self) -> bool {
        matches!(
            self.kind,
            AnnotationKind::Arrow { .. } | AnnotationKind::NumberedArrow { .. }
        )
    }

    pub fn arrow_endpoints(&self) -> Option<(AnnotationPoint, AnnotationPoint)> {
        match &self.kind {
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => Some((*start, *end)),
            _ => None,
        }
    }

    /// Computes the approximate bounding rectangle of a `Text` annotation in image pixels,
    /// accounting for wider CJK glyphs alongside narrower ASCII characters and optional soft wrapping.
    pub fn text_bounding_rect(&self) -> Option<AnnotationRect> {
        let AnnotationKind::Text {
            pos,
            text,
            font_size,
            max_width,
            ..
        } = &self.kind
        else {
            return None;
        };
        let wrap_w = max_width.filter(|w| w.is_finite() && *w > *font_size);
        let mut max_line_w = 2.0 * *font_size;
        let mut line_count = 0usize;
        for line in text.split('\n') {
            let units: f32 = line
                .chars()
                .map(|c| if c.is_ascii() { 0.65 } else { 1.05 })
                .sum();
            let raw_w = units * *font_size;
            if let Some(mw) = wrap_w {
                let wrapped_lines = (raw_w / mw).ceil().max(1.0) as usize;
                line_count += wrapped_lines;
                max_line_w = max_line_w.max(raw_w.min(mw));
            } else {
                line_count += 1;
                max_line_w = max_line_w.max(raw_w);
            }
        }
        let line_height = (*font_size * 1.35).max(*font_size + 4.0);
        let w = if let Some(mw) = wrap_w {
            max_line_w.min(mw).max(48.0)
        } else {
            max_line_w.max(48.0)
        };
        let h = (line_count.max(1) as f32 * line_height).max(22.0);
        Some(AnnotationRect {
            x: pos.x,
            y: pos.y,
            width: w,
            height: h,
        })
    }

    pub fn hit_test_arrow_endpoint(&self, p: AnnotationPoint) -> Option<ArrowEndpoint> {
        self.hit_test_arrow_endpoint_with_scale(p, 1.0)
    }

    /// Hit-tests arrow start/end drag handles with radii scaled for HiDPI displays.
    pub fn hit_test_arrow_endpoint_with_scale(
        &self,
        p: AnnotationPoint,
        scale: f32,
    ) -> Option<ArrowEndpoint> {
        let safe_scale = safe_hit_scale(scale);
        let (start, end, start_r, end_r) = match &self.kind {
            AnnotationKind::Arrow {
                start,
                end,
                stroke_width,
                ..
            }
            | AnnotationKind::NumberedArrow {
                start,
                end,
                stroke_width,
                ..
            } => {
                let r = (stroke_width * 1.5 + 10.0 * safe_scale)
                    .clamp(12.0 * safe_scale, 34.0 * safe_scale);
                (*start, *end, r, r)
            }
            _ => return None,
        };
        let end_dx = p.x - end.x;
        let end_dy = p.y - end.y;
        if end_dx * end_dx + end_dy * end_dy <= end_r * end_r {
            return Some(ArrowEndpoint::End);
        }
        let start_dx = p.x - start.x;
        let start_dy = p.y - start.y;
        if start_dx * start_dx + start_dy * start_dy <= start_r * start_r {
            return Some(ArrowEndpoint::Start);
        }
        None
    }

    pub fn set_arrow_endpoint(&mut self, endpoint: ArrowEndpoint, pos: AnnotationPoint) -> bool {
        match &mut self.kind {
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => {
                match endpoint {
                    ArrowEndpoint::Start => *start = pos,
                    ArrowEndpoint::End => *end = pos,
                }
                true
            }
            _ => false,
        }
    }

    /// Returns the normalized bounding rectangle for rect-based annotations.
    pub fn rect_bounds(&self) -> Option<AnnotationRect> {
        match &self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => Some(rect.normalized()),
            _ => None,
        }
    }

    /// Hit-tests the 8 resize handles around a rect-based annotation (corners before edges).
    pub fn hit_test_rect_handle(
        &self,
        p: AnnotationPoint,
        hit_radius: f32,
    ) -> Option<ResizeHandle> {
        self.hit_test_rect_handle_with_scale(p, hit_radius, 1.0)
    }

    /// Hit-tests the 8 resize handles around a rect-based annotation using logical radius scaled
    /// by `scale` for consistent HiDPI ergonomics.
    pub fn hit_test_rect_handle_with_scale(
        &self,
        p: AnnotationPoint,
        hit_radius_logical: f32,
        scale: f32,
    ) -> Option<ResizeHandle> {
        let r = self.rect_bounds()?;
        let rad = (hit_radius_logical * safe_hit_scale(scale)).max(6.0);
        let rad_sq = rad * rad;
        let mx = r.x + r.width * 0.5;
        let my = r.y + r.height * 0.5;
        let rx = r.x + r.width;
        let by = r.y + r.height;
        let candidates = [
            (ResizeHandle::TopLeft, r.x, r.y),
            (ResizeHandle::TopRight, rx, r.y),
            (ResizeHandle::BottomRight, rx, by),
            (ResizeHandle::BottomLeft, r.x, by),
            (ResizeHandle::Top, mx, r.y),
            (ResizeHandle::Right, rx, my),
            (ResizeHandle::Bottom, mx, by),
            (ResizeHandle::Left, r.x, my),
        ];
        for (handle, hx, hy) in candidates {
            let dx = p.x - hx;
            let dy = p.y - hy;
            if dx * dx + dy * dy <= rad_sq {
                return Some(handle);
            }
        }
        None
    }

    /// Moves the specified edge or corner handle of a rect-based annotation to `pos`, keeping
    /// the opposite edge(s) anchored and enforcing a minimum size of `4.0` pixels.
    pub fn resize_rect_handle(&mut self, handle: ResizeHandle, pos: AnnotationPoint) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        const MIN_DIM: f32 = 4.0;
        let target_rect = match &mut self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => rect,
            _ => return false,
        };
        let norm = target_rect.normalized();
        let mut l = norm.x;
        let mut t = norm.y;
        let mut r = norm.x + norm.width;
        let mut b = norm.y + norm.height;
        match handle {
            ResizeHandle::TopLeft => {
                l = pos.x.min(r - MIN_DIM);
                t = pos.y.min(b - MIN_DIM);
            }
            ResizeHandle::Top => {
                t = pos.y.min(b - MIN_DIM);
            }
            ResizeHandle::TopRight => {
                r = pos.x.max(l + MIN_DIM);
                t = pos.y.min(b - MIN_DIM);
            }
            ResizeHandle::Right => {
                r = pos.x.max(l + MIN_DIM);
            }
            ResizeHandle::BottomRight => {
                r = pos.x.max(l + MIN_DIM);
                b = pos.y.max(t + MIN_DIM);
            }
            ResizeHandle::Bottom => {
                b = pos.y.max(t + MIN_DIM);
            }
            ResizeHandle::BottomLeft => {
                l = pos.x.min(r - MIN_DIM);
                b = pos.y.max(t + MIN_DIM);
            }
            ResizeHandle::Left => {
                l = pos.x.min(r - MIN_DIM);
            }
        }
        *target_rect = AnnotationRect {
            x: l,
            y: t,
            width: r - l,
            height: b - t,
        };
        true
    }

    /// Bounding box of a freehand or mosaic stroke, expanded by half the stroke width.
    pub fn freehand_bounding_rect(&self) -> Option<AnnotationRect> {
        let (points, stroke_width) = match &self.kind {
            AnnotationKind::Freehand {
                points,
                stroke_width,
                ..
            }
            | AnnotationKind::MosaicStroke {
                points,
                stroke_width,
                ..
            } => (points, *stroke_width),
            _ => return None,
        };
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for p in points.iter().filter(|p| p.x.is_finite() && p.y.is_finite()) {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        if !min_x.is_finite() {
            return None;
        }
        let pad = if stroke_width.is_finite() {
            stroke_width.max(0.0) * 0.5
        } else {
            0.0
        };
        Some(AnnotationRect {
            x: min_x - pad,
            y: min_y - pad,
            width: (max_x - min_x + pad * 2.0).max(8.0),
            height: (max_y - min_y + pad * 2.0).max(8.0),
        })
    }

    /// Hit-tests text resize handles: corners first, then left/right mid-edge handles.
    pub fn hit_test_text_handle_with_scale(
        &self,
        p: AnnotationPoint,
        hit_radius_logical: f32,
        scale: f32,
    ) -> Option<ResizeHandle> {
        hit_test_box_handles(
            p,
            self.text_bounding_rect()?,
            hit_radius_logical,
            scale,
            false,
        )
    }

    /// Resizes a text mark from `handle` using the gesture-start snapshot in `initial`.
    pub fn resize_text_handle(
        &mut self,
        handle: ResizeHandle,
        pos: AnnotationPoint,
        initial: &AnnotationItem,
        display_scale: f32,
    ) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        let AnnotationKind::Text {
            pos: init_pos,
            font_size: init_fs,
            max_width: init_mw,
            ..
        } = &initial.kind
        else {
            return false;
        };
        let (init_pos, init_fs, init_mw) = (*init_pos, *init_fs, *init_mw);
        let Some(init_rect) = initial.text_bounding_rect() else {
            return false;
        };
        let min_w = (init_fs * 2.5).max(48.0 * safe_hit_scale(display_scale));
        match handle {
            ResizeHandle::Right | ResizeHandle::Left => {
                let AnnotationKind::Text {
                    pos: cur,
                    max_width,
                    ..
                } = &mut self.kind
                else {
                    return false;
                };
                if handle == ResizeHandle::Right {
                    cur.x = init_pos.x;
                    *max_width = Some((pos.x - init_pos.x).max(min_w));
                } else {
                    let right_edge = init_rect.x + init_rect.width;
                    let new_mw = (right_edge - pos.x).max(min_w);
                    *max_width = Some(new_mw);
                    cur.x = right_edge - new_mw;
                }
                true
            }
            ResizeHandle::TopLeft
            | ResizeHandle::TopRight
            | ResizeHandle::BottomRight
            | ResizeHandle::BottomLeft => {
                let right = init_rect.x + init_rect.width;
                let bottom = init_rect.y + init_rect.height;
                let (ax, ay, new_h) = match handle {
                    ResizeHandle::BottomRight => {
                        (init_rect.x, init_rect.y, (pos.y - init_rect.y).max(1.0))
                    }
                    ResizeHandle::BottomLeft => {
                        (right, init_rect.y, (pos.y - init_rect.y).max(1.0))
                    }
                    ResizeHandle::TopRight => (init_rect.x, bottom, (bottom - pos.y).max(1.0)),
                    _ => (right, bottom, (bottom - pos.y).max(1.0)),
                };
                let new_fs = (init_fs * (new_h / init_rect.height.max(1.0)).clamp(0.05, 20.0))
                    .clamp(10.0, 144.0);
                let applied = new_fs / init_fs.max(0.01);
                let AnnotationKind::Text {
                    font_size,
                    max_width,
                    ..
                } = &mut self.kind
                else {
                    return false;
                };
                *font_size = new_fs;
                if let Some(mw) = init_mw.filter(|w| w.is_finite() && *w > 0.0) {
                    *max_width = Some((mw * applied).max(min_w));
                }
                let Some(nr) = self.text_bounding_rect() else {
                    return false;
                };
                let AnnotationKind::Text { pos: cur, .. } = &mut self.kind else {
                    return false;
                };
                cur.x = if matches!(handle, ResizeHandle::BottomLeft | ResizeHandle::TopLeft) {
                    ax - nr.width
                } else {
                    ax
                };
                cur.y = if matches!(handle, ResizeHandle::TopLeft | ResizeHandle::TopRight) {
                    ay - nr.height
                } else {
                    ay
                };
                true
            }
            ResizeHandle::Top | ResizeHandle::Bottom => false,
        }
    }

    /// Hit-tests the four corner handles of a freehand or mosaic stroke bounding box.
    pub fn hit_test_freehand_handle_with_scale(
        &self,
        p: AnnotationPoint,
        hit_radius_logical: f32,
        scale: f32,
    ) -> Option<ResizeHandle> {
        hit_test_box_handles(
            p,
            self.freehand_bounding_rect()?,
            hit_radius_logical,
            scale,
            true,
        )
    }

    /// Scales freehand/mosaic-stroke points into the rectangle implied by `handle` and `pos`.
    pub fn resize_freehand_handle(
        &mut self,
        handle: ResizeHandle,
        pos: AnnotationPoint,
        initial: &AnnotationItem,
    ) -> bool {
        if !pos.x.is_finite() || !pos.y.is_finite() {
            return false;
        }
        let Some(init_rect) = initial.freehand_bounding_rect() else {
            return false;
        };
        let (init_points, init_stroke_width) = match &initial.kind {
            AnnotationKind::Freehand {
                points,
                stroke_width,
                ..
            }
            | AnnotationKind::MosaicStroke {
                points,
                stroke_width,
                ..
            } => (points.as_slice(), *stroke_width),
            _ => return false,
        };
        let (mut l, mut t) = (init_rect.x, init_rect.y);
        let (mut r, mut b) = (
            init_rect.x + init_rect.width,
            init_rect.y + init_rect.height,
        );
        match handle {
            ResizeHandle::TopLeft => {
                l = pos.x.min(r - 8.0);
                t = pos.y.min(b - 8.0);
            }
            ResizeHandle::TopRight => {
                r = pos.x.max(l + 8.0);
                t = pos.y.min(b - 8.0);
            }
            ResizeHandle::BottomRight => {
                r = pos.x.max(l + 8.0);
                b = pos.y.max(t + 8.0);
            }
            ResizeHandle::BottomLeft => {
                l = pos.x.min(r - 8.0);
                b = pos.y.max(t + 8.0);
            }
            _ => return false,
        }
        let (nw, nh) = ((r - l).max(8.0), (b - t).max(8.0));
        let stroke_scale =
            ((nw / init_rect.width.max(1.0)) * (nh / init_rect.height.max(1.0))).sqrt();
        match &mut self.kind {
            AnnotationKind::Freehand {
                points,
                stroke_width,
                highlighter,
                ..
            } => {
                map_points_into_rect(points, init_points, init_rect, l, t, nw, nh);
                let (min_w, max_w) = if *highlighter {
                    (6.0, 72.0)
                } else {
                    (1.0, 36.0)
                };
                *stroke_width = (init_stroke_width * stroke_scale).clamp(min_w, max_w);
                true
            }
            AnnotationKind::MosaicStroke {
                points,
                stroke_width,
                ..
            } => {
                map_points_into_rect(points, init_points, init_rect, l, t, nw, nh);
                *stroke_width = (init_stroke_width * stroke_scale).clamp(8.0, 96.0);
                true
            }
            _ => false,
        }
    }

    /// Returns the normalized toolbar stroke-width value (`1.0..=24.0`) for this annotation.
    pub fn stroke_width(&self) -> Option<f32> {
        self.stroke_width_with_scale(1.0)
    }

    /// Returns the normalized toolbar stroke-width, dividing `CounterBubble` radii by
    /// `display_scale` so HiDPI badges report the same logical width used at creation.
    pub fn stroke_width_with_scale(&self, display_scale: f32) -> Option<f32> {
        match self.kind {
            AnnotationKind::Rect { stroke_width, .. }
            | AnnotationKind::Ellipse { stroke_width, .. }
            | AnnotationKind::Arrow { stroke_width, .. }
            | AnnotationKind::NumberedArrow { stroke_width, .. }
            | AnnotationKind::Freehand {
                stroke_width,
                highlighter: false,
                ..
            } => Some(stroke_width),
            AnnotationKind::Freehand {
                stroke_width,
                highlighter: true,
                ..
            } => Some((stroke_width / 3.0).clamp(1.0, 24.0)),
            AnnotationKind::Mosaic { block_size, .. } => {
                Some((block_size as f32 / 3.0).clamp(1.0, 24.0))
            }
            AnnotationKind::MosaicStroke { stroke_width, .. } => {
                Some((stroke_width / 5.0).clamp(1.0, 24.0))
            }
            AnnotationKind::Blur { radius, .. } => Some((radius as f32 / 2.0).clamp(1.0, 24.0)),
            AnnotationKind::CounterBubble { radius, .. } => {
                let s = safe_hit_scale(display_scale);
                Some(((radius / s - 7.5) / 0.85).clamp(1.0, 24.0))
            }
            AnnotationKind::Text { .. }
            | AnnotationKind::Spotlight { .. }
            | AnnotationKind::EraserStroke { .. } => None,
        }
    }

    /// Sets the normalized toolbar stroke width (`1.0..=24.0`) without moving item coordinates.
    pub fn set_stroke_width(&mut self, width: f32) -> bool {
        self.set_stroke_width_with_scale(width, 1.0)
    }

    /// Sets the normalized toolbar stroke width (`1.0..=24.0`), scaling step-badge radii by
    /// `display_scale` so HiDPI displays render consistently proportioned badges.
    pub fn set_stroke_width_with_scale(&mut self, width: f32, display_scale: f32) -> bool {
        if !width.is_finite() {
            return false;
        }
        let w = width.clamp(1.0, 24.0);
        let s = safe_hit_scale(display_scale);
        match &mut self.kind {
            AnnotationKind::Rect { stroke_width, .. }
            | AnnotationKind::Ellipse { stroke_width, .. }
            | AnnotationKind::Arrow { stroke_width, .. }
            | AnnotationKind::Freehand {
                stroke_width,
                highlighter: false,
                ..
            } => {
                *stroke_width = w;
                true
            }
            AnnotationKind::NumberedArrow {
                stroke_width,
                badge_radius,
                ..
            } => {
                *stroke_width = w;
                *badge_radius = numbered_arrow_badge_radius(w, s);
                true
            }
            AnnotationKind::Freehand {
                stroke_width,
                highlighter: true,
                ..
            } => {
                *stroke_width = (w * 3.0).clamp(8.0, 72.0);
                true
            }
            AnnotationKind::Mosaic { block_size, .. } => {
                *block_size = (w.round() as u32 * 3).clamp(6, 40);
                true
            }
            AnnotationKind::MosaicStroke {
                stroke_width,
                block_size,
                ..
            } => {
                *stroke_width = (w * 5.0).clamp(14.0, 64.0);
                *block_size = (w.round() as u32 * 3).clamp(6, 40);
                true
            }
            AnnotationKind::Blur { radius, .. } => {
                *radius = (w.round() as u32 * 2).clamp(3, 24);
                true
            }
            AnnotationKind::CounterBubble { radius, .. } => {
                *radius = counter_bubble_radius(w, s);
                true
            }
            AnnotationKind::Text { .. }
            | AnnotationKind::Spotlight { .. }
            | AnnotationKind::EraserStroke { .. } => false,
        }
    }

    /// Returns the physical pixel font size for a `Text` annotation.
    pub fn font_size(&self) -> Option<f32> {
        match self.kind {
            AnnotationKind::Text { font_size, .. } => Some(font_size),
            _ => None,
        }
    }

    /// Updates the physical pixel font size (`10.0..=144.0`) for a `Text` annotation.
    pub fn set_font_size(&mut self, next_font_size: f32) -> bool {
        if !next_font_size.is_finite() {
            return false;
        }
        match &mut self.kind {
            AnnotationKind::Text { font_size, .. } => {
                *font_size = next_font_size.clamp(10.0, 144.0);
                true
            }
            _ => false,
        }
    }

    pub fn is_scalable(&self) -> bool {
        !matches!(self.kind, AnnotationKind::EraserStroke { .. })
    }

    /// Returns `true` when this draft mark has non-degenerate geometry worth committing.
    pub fn is_meaningful_draft(&self) -> bool {
        match &self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => rect.width >= 2.0 || rect.height >= 2.0,
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => {
                let dx = end.x - start.x;
                let dy = end.y - start.y;
                dx * dx + dy * dy >= 9.0
            }
            AnnotationKind::Freehand { points, .. }
            | AnnotationKind::MosaicStroke { points, .. }
            | AnnotationKind::EraserStroke { points, .. } => !points.is_empty(),
            AnnotationKind::Text { .. } | AnnotationKind::CounterBubble { .. } => true,
        }
    }

    pub fn scale_arrow(&mut self, factor: f32) -> bool {
        if !self.is_arrow() {
            return false;
        }
        self.scale_about_center(factor)
    }

    /// Uniformly scales this annotation about its geometric center by `factor`.
    pub fn scale_about_center(&mut self, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        match &mut self.kind {
            AnnotationKind::Rect {
                rect, stroke_width, ..
            }
            | AnnotationKind::Ellipse {
                rect, stroke_width, ..
            } => {
                scale_rect_about_center(rect, factor);
                *stroke_width = (*stroke_width * factor).clamp(1.0, 24.0);
                true
            }
            AnnotationKind::Spotlight { rect, .. } => {
                scale_rect_about_center(rect, factor);
                true
            }
            AnnotationKind::Mosaic { rect, block_size } => {
                scale_rect_about_center(rect, factor);
                *block_size = ((*block_size as f32) * factor).round().clamp(4.0, 64.0) as u32;
                true
            }
            AnnotationKind::MosaicStroke {
                points,
                stroke_width,
                block_size,
            } => {
                if points.is_empty() {
                    return false;
                }
                scale_points_about_bbox_center(points, factor);
                *stroke_width = (*stroke_width * factor).clamp(8.0, 96.0);
                *block_size = ((*block_size as f32) * factor).round().clamp(4.0, 64.0) as u32;
                true
            }
            AnnotationKind::Blur { rect, radius } => {
                scale_rect_about_center(rect, factor);
                *radius = ((*radius as f32) * factor).round().clamp(2.0, 24.0) as u32;
                true
            }
            AnnotationKind::Arrow {
                start,
                end,
                stroke_width,
                ..
            } => {
                scale_segment_about_midpoint(start, end, factor);
                *stroke_width = (*stroke_width * factor).clamp(1.0, 24.0);
                true
            }
            AnnotationKind::NumberedArrow {
                start,
                end,
                stroke_width,
                badge_radius,
                ..
            } => {
                scale_segment_about_midpoint(start, end, factor);
                *stroke_width = (*stroke_width * factor).clamp(1.0, 24.0);
                *badge_radius = (*badge_radius * factor).clamp(10.0, 48.0);
                true
            }
            AnnotationKind::Freehand {
                points,
                stroke_width,
                highlighter,
                ..
            } => {
                if points.is_empty() {
                    return false;
                }
                scale_points_about_bbox_center(points, factor);
                let (min_w, max_w) = if *highlighter {
                    (6.0, 72.0)
                } else {
                    (1.0, 36.0)
                };
                *stroke_width = (*stroke_width * factor).clamp(min_w, max_w);
                true
            }
            AnnotationKind::Text { font_size, .. } => {
                *font_size = (*font_size * factor).clamp(10.0, 144.0);
                true
            }
            AnnotationKind::CounterBubble { radius, .. } => {
                *radius = (*radius * factor).clamp(10.0, 48.0);
                true
            }
            AnnotationKind::EraserStroke { .. } => false,
        }
    }

    pub fn translate(&mut self, dx: f32, dy: f32) {
        match &mut self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => {
                *rect = rect.translated(dx, dy);
            }
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => {
                *start = start.translated(dx, dy);
                *end = end.translated(dx, dy);
            }
            AnnotationKind::Freehand { points, .. }
            | AnnotationKind::MosaicStroke { points, .. }
            | AnnotationKind::EraserStroke { points, .. } => {
                for p in points {
                    *p = p.translated(dx, dy);
                }
            }
            AnnotationKind::Text { pos, .. } | AnnotationKind::CounterBubble { pos, .. } => {
                *pos = pos.translated(dx, dy);
            }
        }
    }

    pub fn hit_test(&self, p: AnnotationPoint) -> bool {
        self.hit_test_with_scale(p, 1.0)
    }

    /// Hit-tests this annotation with padding scaled for HiDPI displays (fallback pass includes
    /// hollow `Rect` / `Ellipse` interiors).
    pub fn hit_test_with_scale(&self, p: AnnotationPoint, scale: f32) -> bool {
        self.hit_test_with_scale_in_canvas(p, scale, None)
    }

    /// Same as [`Self::hit_test_with_scale`], clamping `NumberedArrow` badges into `canvas_size`.
    pub fn hit_test_with_scale_in_canvas(
        &self,
        p: AnnotationPoint,
        scale: f32,
        canvas_size: Option<(f32, f32)>,
    ) -> bool {
        let pad = 8.0 * safe_hit_scale(scale);
        match &self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => rect.contains_with_padding(p, pad),
            _ => self.hit_test_precise_with_scale_in_canvas(p, scale, canvas_size),
        }
    }

    /// Precise HiDPI-aware hit-test: hollow `Rect` / `Ellipse` match only near their borders so
    /// annotations nested inside them stay directly selectable.
    pub fn hit_test_precise_with_scale(&self, p: AnnotationPoint, scale: f32) -> bool {
        self.hit_test_precise_with_scale_in_canvas(p, scale, None)
    }

    /// Same as [`Self::hit_test_precise_with_scale`], clamping `NumberedArrow` badges into
    /// `canvas_size` so edge-adjacent step marks stay selectable at their painted centers.
    pub fn hit_test_precise_with_scale_in_canvas(
        &self,
        p: AnnotationPoint,
        scale: f32,
        canvas_size: Option<(f32, f32)>,
    ) -> bool {
        let safe_scale = safe_hit_scale(scale);
        let pad = 8.0 * safe_scale;
        match &self.kind {
            AnnotationKind::Rect {
                rect, stroke_width, ..
            } => {
                let r = rect.normalized();
                let tol = stroke_width.max(1.0) * 0.5 + pad;
                let in_outer = r.contains_with_padding(p, tol);
                if !in_outer {
                    return false;
                }
                if r.width <= tol * 2.0 || r.height <= tol * 2.0 {
                    return true;
                }
                let in_inner = p.x > r.x + tol
                    && p.x < r.x + r.width - tol
                    && p.y > r.y + tol
                    && p.y < r.y + r.height - tol;
                !in_inner
            }
            AnnotationKind::Ellipse {
                rect, stroke_width, ..
            } => {
                let r = rect.normalized();
                let tol = stroke_width.max(1.0) * 0.5 + pad;
                let rx = r.width * 0.5;
                let ry = r.height * 0.5;
                if rx <= tol || ry <= tol {
                    return r.contains_with_padding(p, tol);
                }
                let cx = r.x + rx;
                let cy = r.y + ry;
                let dx = p.x - cx;
                let dy = p.y - cy;
                let outer = (dx / (rx + tol)).powi(2) + (dy / (ry + tol)).powi(2);
                if outer > 1.0 {
                    return false;
                }
                let inner_rx = (rx - tol).max(0.5);
                let inner_ry = (ry - tol).max(0.5);
                let inner = (dx / inner_rx).powi(2) + (dy / inner_ry).powi(2);
                inner >= 1.0
            }
            AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => rect.contains_with_padding(p, pad),
            AnnotationKind::Arrow {
                start,
                end,
                stroke_width,
                tapered,
                ..
            } => hit_test_arrow_body(p, *start, *end, *stroke_width, *tapered, pad, safe_scale),
            AnnotationKind::NumberedArrow {
                start,
                end,
                stroke_width,
                badge_radius,
                tapered,
                ..
            } => {
                let on_arrow =
                    hit_test_arrow_body(p, *start, *end, *stroke_width, *tapered, pad, safe_scale);
                let raw = numbered_arrow_badge_center(*start, *end, *badge_radius);
                let badge = match canvas_size {
                    Some((cw, ch)) => {
                        clamp_badge_center_to_canvas(raw, badge_radius.max(8.0), cw, ch)
                    }
                    None => raw,
                };
                let dx = p.x - badge.x;
                let dy = p.y - badge.y;
                let on_badge = dx * dx + dy * dy <= (badge_radius.max(8.0) + pad).powi(2);
                on_arrow || on_badge
            }
            AnnotationKind::Freehand {
                points,
                stroke_width,
                ..
            }
            | AnnotationKind::MosaicStroke {
                points,
                stroke_width,
                ..
            } => {
                let thresh = (stroke_width * 0.5 + pad).powi(2);
                if points.len() == 1 {
                    let dx = p.x - points[0].x;
                    let dy = p.y - points[0].y;
                    return dx * dx + dy * dy <= thresh;
                }
                points
                    .windows(2)
                    .any(|w| point_to_segment_dist_sq(p, w[0], w[1]) <= thresh)
            }
            AnnotationKind::Text { .. } => self
                .text_bounding_rect()
                .is_some_and(|rect| rect.contains_with_padding(p, pad)),
            AnnotationKind::CounterBubble { pos, radius, .. } => {
                let dx = p.x - pos.x;
                let dy = p.y - pos.y;
                dx * dx + dy * dy <= (*radius + pad).powi(2)
            }
            AnnotationKind::EraserStroke { .. } => false,
        }
    }
}

fn safe_hit_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(1.0, 4.0)
    } else {
        1.0
    }
}

fn hit_test_arrow_body(
    p: AnnotationPoint,
    start: AnnotationPoint,
    end: AnnotationPoint,
    stroke_width: f32,
    tapered: bool,
    pad: f32,
    safe_scale: f32,
) -> bool {
    let sw = stroke_width.max(1.5);
    let shaft_thresh = (sw * 0.65 + pad + 4.0 * safe_scale).powi(2);
    if point_to_segment_dist_sq(p, start, end) <= shaft_thresh {
        return true;
    }
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return false;
    }
    let ux = dx / len;
    let uy = dy / len;
    let (head_len, head_half) = if tapered {
        let hl = (sw * 4.6).clamp(10.0, 72.0).min(len * 0.48);
        let nh = (sw * 1.05).clamp(1.6, 14.0).min(len * 0.16);
        let hh = (hl * 0.58).max(nh + 1.5).min(len * 0.42);
        (hl, hh)
    } else {
        let hl = (sw * 4.0).clamp(10.0, 64.0).min(len * 0.65);
        let hh = (hl * 0.52).min(len * 0.45);
        (hl, hh)
    };
    let base = AnnotationPoint::new(end.x - ux * head_len, end.y - uy * head_len);
    let px = -uy * head_half;
    let py = ux * head_half;
    let w1 = AnnotationPoint::new(base.x + px, base.y + py);
    let w2 = AnnotationPoint::new(base.x - px, base.y - py);
    let head_pad_sq = (pad * 0.85).powi(2);
    point_in_triangle(p, end, w1, w2)
        || point_to_segment_dist_sq(p, end, w1) <= head_pad_sq
        || point_to_segment_dist_sq(p, end, w2) <= head_pad_sq
        || point_to_segment_dist_sq(p, w1, w2) <= head_pad_sq
}

fn point_in_triangle(
    p: AnnotationPoint,
    a: AnnotationPoint,
    b: AnnotationPoint,
    c: AnnotationPoint,
) -> bool {
    let cross = |o: AnnotationPoint, u: AnnotationPoint, v: AnnotationPoint| {
        (u.x - o.x) * (v.y - o.y) - (u.y - o.y) * (v.x - o.x)
    };
    let d1 = cross(p, a, b);
    let d2 = cross(p, b, c);
    let d3 = cross(p, c, a);
    let has_neg = d1 < 0.0 || d2 < 0.0 || d3 < 0.0;
    let has_pos = d1 > 0.0 || d2 > 0.0 || d3 > 0.0;
    !(has_neg && has_pos)
}

fn scale_rect_about_center(rect: &mut AnnotationRect, factor: f32) {
    let r = rect.normalized();
    let cx = r.x + r.width * 0.5;
    let cy = r.y + r.height * 0.5;
    let nw = (r.width * factor).clamp(8.0, 4000.0);
    let nh = (r.height * factor).clamp(8.0, 4000.0);
    *rect = AnnotationRect {
        x: cx - nw * 0.5,
        y: cy - nh * 0.5,
        width: nw,
        height: nh,
    };
}

fn scale_points_about_bbox_center(points: &mut [AnnotationPoint], factor: f32) {
    if points.len() < 2 {
        return;
    }
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for p in points.iter() {
        min_x = min_x.min(p.x);
        min_y = min_y.min(p.y);
        max_x = max_x.max(p.x);
        max_y = max_y.max(p.y);
    }
    let span = (max_x - min_x).hypot(max_y - min_y);
    if span < 1.0 {
        return;
    }
    let target_span = (span * factor).clamp(8.0, 3200.0);
    let ratio = target_span / span;
    let cx = (min_x + max_x) * 0.5;
    let cy = (min_y + max_y) * 0.5;
    for p in points.iter_mut() {
        p.x = cx + (p.x - cx) * ratio;
        p.y = cy + (p.y - cy) * ratio;
    }
}

fn scale_segment_about_midpoint(
    start: &mut AnnotationPoint,
    end: &mut AnnotationPoint,
    factor: f32,
) {
    let mx = (start.x + end.x) * 0.5;
    let my = (start.y + end.y) * 0.5;
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1.0 {
        return;
    }
    let new_len = (len * factor).clamp(16.0, 2400.0);
    let ratio = new_len / len;
    start.x = mx - dx * 0.5 * ratio;
    start.y = my - dy * 0.5 * ratio;
    end.x = mx + dx * 0.5 * ratio;
    end.y = my + dy * 0.5 * ratio;
}

include!("annotation_xform.rs");

fn point_to_segment_dist_sq(p: AnnotationPoint, a: AnnotationPoint, b: AnnotationPoint) -> f32 {
    let abx = b.x - a.x;
    let aby = b.y - a.y;
    let len_sq = abx * abx + aby * aby;
    if len_sq <= f32::EPSILON {
        let dx = p.x - a.x;
        let dy = p.y - a.y;
        return dx * dx + dy * dy;
    }
    let t = (((p.x - a.x) * abx + (p.y - a.y) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = a.x + t * abx;
    let proj_y = a.y + t * aby;
    let dx = p.x - proj_x;
    let dy = p.y - proj_y;
    dx * dx + dy * dy
}
