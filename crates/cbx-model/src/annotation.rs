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
    pub const RED: Self = Self::rgb(0xEF, 0x44, 0x44);
    pub const AMBER: Self = Self::rgb(0xF5, 0x9E, 0x0B);
    pub const GREEN: Self = Self::rgb(0x10, 0xB9, 0x81);
    pub const BLUE: Self = Self::rgb(0x3B, 0x82, 0xF6);
    pub const PURPLE: Self = Self::rgb(0x8B, 0x5C, 0xF6);
    pub const WHITE: Self = Self::rgb(0xFF, 0xFF, 0xFF);
    pub const BLACK: Self = Self::rgb(0x11, 0x18, 0x27);

    pub const PALETTE: [Self; 7] = [
        Self::RED,
        Self::AMBER,
        Self::GREEN,
        Self::BLUE,
        Self::PURPLE,
        Self::WHITE,
        Self::BLACK,
    ];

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
    NumberedArrow,
    Pen,
    Highlighter,
    Mosaic,
    Blur,
    Text,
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
    },
    Ellipse {
        rect: AnnotationRect,
        color: AnnotationColor,
        stroke_width: f32,
    },
    Arrow {
        start: AnnotationPoint,
        end: AnnotationPoint,
        color: AnnotationColor,
        stroke_width: f32,
    },
    NumberedArrow {
        start: AnnotationPoint,
        end: AnnotationPoint,
        number: u32,
        color: AnnotationColor,
        stroke_width: f32,
        badge_radius: f32,
    },
    Freehand {
        points: Vec<AnnotationPoint>,
        color: AnnotationColor,
        stroke_width: f32,
        highlighter: bool,
    },
    Mosaic {
        rect: AnnotationRect,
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
    },
    Spotlight {
        rect: AnnotationRect,
        dim_alpha: u8,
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
            AnnotationKind::Arrow { .. } | AnnotationKind::NumberedArrow { .. }
        )
    }

    pub fn arrow_endpoints(&self) -> Option<(AnnotationPoint, AnnotationPoint)> {
        match self.kind {
            AnnotationKind::Arrow { start, end, .. }
            | AnnotationKind::NumberedArrow { start, end, .. } => Some((start, end)),
            _ => None,
        }
    }

    pub fn hit_test_arrow_endpoint(&self, p: AnnotationPoint) -> Option<ArrowEndpoint> {
        let (start, end, start_r, end_r) = match self.kind {
            AnnotationKind::Arrow {
                start,
                end,
                stroke_width,
                ..
            } => {
                let r = (stroke_width * 1.5 + 10.0).clamp(12.0, 26.0);
                (start, end, r, r)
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
                (start, end, start_r, end_r)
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

    pub fn scale_arrow(&mut self, factor: f32) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        match &mut self.kind {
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
            _ => false,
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
            AnnotationKind::Freehand { points, .. } => {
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
                let w = (text.chars().count().max(2) as f32 * font_size * 0.6).max(40.0);
                let h = (*font_size * 1.4).max(20.0);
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
        }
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
