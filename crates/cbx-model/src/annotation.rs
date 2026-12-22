//! Single Source of Truth (SSOT) annotation model shared across screenshot overlays,
//! pin-sticker editors, `cbx-shell-fsm`, and off-screen raster composition.

use serde::{Deserialize, Serialize};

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
}

/// Active annotation tool in screenshot and pin-sticker editors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum AnnotationTool {
    #[default]
    Select,
    Rect,
    Ellipse,
    Arrow,
    PolylineArrow,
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
        #[serde(default)]
        glow_color: Option<AnnotationColor>,
    },
    PolylineArrow {
        points: Vec<AnnotationPoint>,
        color: AnnotationColor,
        stroke_width: f32,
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
            AnnotationKind::Arrow { .. }
                | AnnotationKind::PolylineArrow { .. }
                | AnnotationKind::NumberedArrow { .. }
        )
    }

    pub fn arrow_endpoints(&self) -> Option<(AnnotationPoint, AnnotationPoint)> {
        match &self.kind {
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => Some((*start, *end)),
            AnnotationKind::PolylineArrow { points, .. } => {
                let first = *points.first()?;
                let last = *points.last()?;
                Some((first, last))
            }
            _ => None,
        }
    }

    pub fn hit_test_arrow_endpoint(&self, p: AnnotationPoint) -> Option<ArrowEndpoint> {
        let (start, end, start_r, end_r) = match &self.kind {
            AnnotationKind::Arrow {
                start,
                end,
                stroke_width,
                ..
            } => {
                let r = (stroke_width * 1.5 + 10.0).clamp(12.0, 26.0);
                (*start, *end, r, r)
            }
            AnnotationKind::PolylineArrow {
                points,
                stroke_width,
                ..
            } => {
                let first = *points.first()?;
                let last = *points.last()?;
                let r = (stroke_width * 1.5 + 10.0).clamp(12.0, 26.0);
                (first, last, r, r)
            }
            AnnotationKind::NumberedArrow {
                start,
                end,
                stroke_width,
                badge_radius,
                ..
            } => {
                let end_r = (stroke_width * 1.5 + 10.0).clamp(12.0, 26.0);
                let start_r = (badge_radius + 8.0).max(16.0);
                (*start, *end, start_r, end_r)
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
            AnnotationKind::PolylineArrow { points, .. } => {
                if points.is_empty() {
                    return false;
                }
                match endpoint {
                    ArrowEndpoint::Start => {
                        if let Some(first) = points.first_mut() {
                            *first = pos;
                        }
                    }
                    ArrowEndpoint::End => {
                        if let Some(last) = points.last_mut() {
                            *last = pos;
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }

    pub fn is_scalable(&self) -> bool {
        !matches!(self.kind, AnnotationKind::EraserStroke { .. })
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
            AnnotationKind::PolylineArrow {
                points,
                stroke_width,
                ..
            } => {
                if points.len() < 2 {
                    return false;
                }
                scale_points_about_bbox_center(points, factor);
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
                *font_size = (*font_size * factor).clamp(10.0, 96.0);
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
            AnnotationKind::PolylineArrow { points, .. }
            | AnnotationKind::Freehand { points, .. }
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
        const PAD: f32 = 8.0;
        match &self.kind {
            AnnotationKind::Rect { rect, .. }
            | AnnotationKind::Ellipse { rect, .. }
            | AnnotationKind::Mosaic { rect, .. }
            | AnnotationKind::Blur { rect, .. }
            | AnnotationKind::Spotlight { rect, .. } => rect.contains_with_padding(p, PAD),
            AnnotationKind::Arrow { start, end, .. } => {
                point_to_segment_dist_sq(p, *start, *end) <= (PAD + 4.0).powi(2)
            }
            AnnotationKind::PolylineArrow {
                points,
                stroke_width,
                ..
            } => {
                let thresh = (stroke_width * 0.5 + PAD + 4.0).powi(2);
                if points.len() == 1 {
                    let dx = p.x - points[0].x;
                    let dy = p.y - points[0].y;
                    return dx * dx + dy * dy <= thresh;
                }
                points
                    .windows(2)
                    .any(|w| point_to_segment_dist_sq(p, w[0], w[1]) <= thresh)
            }
            AnnotationKind::NumberedArrow {
                start,
                end,
                badge_radius,
                ..
            } => {
                let on_shaft = point_to_segment_dist_sq(p, *start, *end) <= (PAD + 4.0).powi(2);
                let dx = p.x - start.x;
                let dy = p.y - start.y;
                let on_badge = dx * dx + dy * dy <= (*badge_radius + PAD).powi(2);
                on_shaft || on_badge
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
                let thresh = (stroke_width * 0.5 + PAD).powi(2);
                if points.len() == 1 {
                    let dx = p.x - points[0].x;
                    let dy = p.y - points[0].y;
                    return dx * dx + dy * dy <= thresh;
                }
                points
                    .windows(2)
                    .any(|w| point_to_segment_dist_sq(p, w[0], w[1]) <= thresh)
            }
            AnnotationKind::Text {
                pos,
                text,
                font_size,
                ..
            } => {
                let w = (text.chars().count().max(2) as f32 * font_size * 0.65).max(48.0);
                let h = (*font_size * 1.45).max(22.0);
                AnnotationRect {
                    x: pos.x,
                    y: pos.y,
                    width: w,
                    height: h,
                }
                .contains_with_padding(p, PAD)
            }
            AnnotationKind::CounterBubble { pos, radius, .. } => {
                let dx = p.x - pos.x;
                let dy = p.y - pos.y;
                dx * dx + dy * dy <= (*radius + PAD).powi(2)
            }
            AnnotationKind::EraserStroke { .. } => false,
        }
    }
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
