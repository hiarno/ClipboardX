//! Pure domain types for multi-monitor screen capture, window hover-snap targeting,
//! normalized selection rectangles, resize handles, and terminal screenshot actions.

use crate::{ScreenPoint, ScreenRect};

/// Captured raw BGRA framebuffer of a single physical desktop display.
#[derive(Debug, Clone, PartialEq)]
pub struct CapturedDisplayFrame {
    /// Platform-defined stable display identifier (e.g. `CGDirectDisplayID`, X11 output ID, or Win32 monitor ID).
    pub display_id: u32,
    /// Global physical virtual-desktop rectangle `(left, top, right, bottom)` in pixels.
    pub bounds: ScreenRect,
    /// Display top-left origin X coordinate in logical desktop points / DIPs.
    pub logical_x: f32,
    /// Display top-left origin Y coordinate in logical desktop points / DIPs.
    pub logical_y: f32,
    /// Logical display width in points / DIPs.
    pub logical_width: f32,
    /// Logical display height in points / DIPs.
    pub logical_height: f32,
    /// Backing scale factor (`physical_px / logical_pt`, e.g. `2.0` on Retina displays).
    pub scale_factor: f32,
    /// Framebuffer width in physical pixels.
    pub width_px: u32,
    /// Framebuffer height in physical pixels.
    pub height_px: u32,
    /// Tightly packed top-down 32-bit `BGRA` (`[B, G, R, A]`) pixel buffer (`width_px * height_px * 4` bytes).
    pub bgra_bytes: Vec<u8>,
}

impl CapturedDisplayFrame {
    /// Computes the exact required byte length (`width_px * height_px * 4`) using checked arithmetic.
    pub fn expected_byte_len(&self) -> Option<usize> {
        let w = usize::try_from(self.width_px).ok()?;
        let h = usize::try_from(self.height_px).ok()?;
        w.checked_mul(h)?.checked_mul(4)
    }

    /// Returns `true` when dimensions are non-zero and `bgra_bytes` matches `width_px * height_px * 4`.
    pub fn is_valid(&self) -> bool {
        self.width_px > 0
            && self.height_px > 0
            && self.expected_byte_len() == Some(self.bgra_bytes.len())
    }
}

/// Visible external desktop window rectangle used for smart hover-snap targeting.
///
/// Intentionally omits window titles to preserve privacy invariants across logs and state machines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenWindowRect {
    /// Global physical screen rectangle `(left, top, right, bottom)`.
    pub bounds: ScreenRect,
    /// Front-to-back stacking order (`0` = topmost visible window).
    pub z_order: u32,
    /// Non-sensitive OS window identifier token.
    pub window_id: u64,
    /// Optional non-sensitive owner application name (never window title).
    pub owner_app: Option<String>,
}

/// Terminal user action committed from an active screenshot overlay session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenshotAction {
    Copy,
    Pin,
    Ocr,
    Save,
    Cancel,
}

/// Normalized non-negative half-open selection rectangle `[x, x + width) × [y, y + height)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct SelectionRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl SelectionRect {
    /// Constructs a selection rectangle from origin `(x, y)` and non-negative `(width, height)`.
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` when either dimension is zero.
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the exclusive right edge `x + width` clamped to `i32::MAX`.
    pub fn right(self) -> i32 {
        (i64::from(self.x) + i64::from(self.width)).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
            as i32
    }

    /// Returns the exclusive bottom edge `y + height` clamped to `i32::MAX`.
    pub fn bottom(self) -> i32 {
        (i64::from(self.y) + i64::from(self.height)).clamp(i64::from(i32::MIN), i64::from(i32::MAX))
            as i32
    }

    /// Normalizes two arbitrary screen corner points (in any drag direction, including bottom-right
    /// to top-left) into a non-negative [`SelectionRect`].
    pub fn from_points(p0: ScreenPoint, p1: ScreenPoint) -> Self {
        let min_x = p0.0.min(p1.0);
        let max_x = p0.0.max(p1.0);
        let min_y = p0.1.min(p1.1);
        let max_y = p0.1.max(p1.1);
        let width = u32::try_from(i64::from(max_x) - i64::from(min_x)).unwrap_or(u32::MAX);
        let height = u32::try_from(i64::from(max_y) - i64::from(min_y)).unwrap_or(u32::MAX);
        Self {
            x: min_x,
            y: min_y,
            width,
            height,
        }
    }

    /// Converts a non-empty half-open [`ScreenRect`] `(l, t, r, b)` into a [`SelectionRect`].
    pub fn from_screen_rect(rect: ScreenRect) -> Option<Self> {
        let (l, t, r, b) = rect;
        if r <= l || b <= t {
            return None;
        }
        let width = u32::try_from(i64::from(r) - i64::from(l)).ok()?;
        let height = u32::try_from(i64::from(b) - i64::from(t)).ok()?;
        Some(Self {
            x: l,
            y: t,
            width,
            height,
        })
    }

    /// Converts this selection into a half-open [`ScreenRect`] `(left, top, right, bottom)`.
    pub fn to_screen_rect(self) -> ScreenRect {
        (self.x, self.y, self.right(), self.bottom())
    }

    /// Clips this selection strictly inside `bounds` `(l, t, r, b)`, returning an empty rect at
    /// `(l, t)` when there is no intersection.
    pub fn clamp_to_bounds(self, bounds: ScreenRect) -> Self {
        let (bl, bt, br, bb) = bounds;
        if br <= bl || bb <= bt {
            return Self::new(bl, bt, 0, 0);
        }
        let sl = i64::from(self.x);
        let st = i64::from(self.y);
        let sr = sl + i64::from(self.width);
        let sb = st + i64::from(self.height);

        let cl = sl.max(i64::from(bl));
        let ct = st.max(i64::from(bt));
        let cr = sr.min(i64::from(br));
        let cb = sb.min(i64::from(bb));

        if cr <= cl || cb <= ct {
            return Self::new(bl, bt, 0, 0);
        }
        Self {
            x: cl as i32,
            y: ct as i32,
            width: u32::try_from(cr - cl).unwrap_or(u32::MAX),
            height: u32::try_from(cb - ct).unwrap_or(u32::MAX),
        }
    }

    /// Returns `true` when `(px, py)` lies within `[x, x + width) × [y, y + height)`.
    pub fn contains_point(self, px: i32, py: i32) -> bool {
        if self.is_empty() {
            return false;
        }
        let px64 = i64::from(px);
        let py64 = i64::from(py);
        let x0 = i64::from(self.x);
        let y0 = i64::from(self.y);
        px64 >= x0
            && px64 < x0 + i64::from(self.width)
            && py64 >= y0
            && py64 < y0 + i64::from(self.height)
    }
}

/// Eight-directional resize control handles on an active screenshot selection rectangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

impl ResizeHandle {
    /// All eight resize handles in clockwise order starting at `TopLeft`.
    pub const ALL: &'static [Self] = &[
        Self::TopLeft,
        Self::Top,
        Self::TopRight,
        Self::Right,
        Self::BottomRight,
        Self::Bottom,
        Self::BottomLeft,
        Self::Left,
    ];

    /// Returns `true` for the four diagonal corner handles.
    pub const fn is_corner(self) -> bool {
        matches!(
            self,
            Self::TopLeft | Self::TopRight | Self::BottomRight | Self::BottomLeft
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_rect_normalizes_reverse_drag_and_clamps_to_display_bounds() {
        let rev = SelectionRect::from_points((420, 310), (120, 60));
        assert_eq!(rev, SelectionRect::new(120, 60, 300, 250));
        assert!(!rev.is_empty());
        assert_eq!(rev.right(), 420);
        assert_eq!(rev.bottom(), 310);
        assert!(rev.contains_point(120, 60));
        assert!(rev.contains_point(419, 309));
        assert!(!rev.contains_point(420, 309));

        let clipped = SelectionRect::new(-50, -20, 200, 120).clamp_to_bounds((0, 0, 100, 80));
        assert_eq!(clipped, SelectionRect::new(0, 0, 100, 80));

        let outside = SelectionRect::new(500, 500, 40, 40).clamp_to_bounds((0, 0, 100, 80));
        assert!(outside.is_empty());
    }

    #[test]
    fn captured_display_frame_validates_byte_length_and_handles_handles() {
        let valid = CapturedDisplayFrame {
            display_id: 1,
            bounds: (0, 0, 4, 2),
            logical_x: 0.0,
            logical_y: 0.0,
            logical_width: 2.0,
            logical_height: 1.0,
            scale_factor: 2.0,
            width_px: 4,
            height_px: 2,
            bgra_bytes: vec![0u8; 4 * 2 * 4],
        };
        assert!(valid.is_valid());
        assert_eq!(valid.expected_byte_len(), Some(32));

        let invalid = CapturedDisplayFrame {
            bgra_bytes: vec![0u8; 31],
            ..valid
        };
        assert!(!invalid.is_valid());

        assert_eq!(ResizeHandle::ALL.len(), 8);
        assert_eq!(
            ResizeHandle::ALL.iter().filter(|h| h.is_corner()).count(),
            4
        );
    }
}
