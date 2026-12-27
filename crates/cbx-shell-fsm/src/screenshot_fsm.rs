//! Pure-functional screenshot overlay state machine driving window hover-snap targeting,
//! freeform and Shift-locked square region selection, 8-handle resizing, whole-rect dragging,
//! 1px keyboard nudging, double-click confirmation, and stepped Escape rollback.

use cbx_model::{ResizeHandle, ScreenPoint, ScreenRect, ScreenshotAction, SelectionRect};

/// Cardinal direction for 1px keyboard selection nudging or resizing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NudgeDirection {
    Up,
    Down,
    Left,
    Right,
}

/// Active pointer manipulation mode while in [`ScreenshotState::Selected`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionDragOp {
    Moving {
        pointer_start: ScreenPoint,
        initial_selection: SelectionRect,
    },
    Resizing {
        handle: ResizeHandle,
        pointer_start: ScreenPoint,
        initial_selection: SelectionRect,
        lock_square: bool,
    },
}

/// Lifecycle state of an interactive screenshot overlay session on a single display.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScreenshotState {
    #[default]
    Idle,
    HoverSnap {
        snapped_rect: Option<SelectionRect>,
    },
    DraggingNew {
        anchor: ScreenPoint,
        current: ScreenPoint,
        selection: SelectionRect,
        snap_candidate: Option<SelectionRect>,
        lock_square: bool,
    },
    Selected {
        selection: SelectionRect,
        drag: Option<SelectionDragOp>,
    },
}

/// Pure input events fed into [`ScreenshotFsm::transition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotInput {
    StartSession {
        display_bounds: ScreenRect,
    },
    PointerMove {
        pos: ScreenPoint,
        snapped_window: Option<ScreenRect>,
        shift_held: bool,
    },
    PointerDown {
        pos: ScreenPoint,
        hit_handle: Option<ResizeHandle>,
        shift_held: bool,
    },
    PointerUp {
        pos: ScreenPoint,
        shift_held: bool,
    },
    DoubleClick {
        pos: ScreenPoint,
    },
    ArrowNudge {
        direction: NudgeDirection,
        shift_held: bool,
    },
    /// Nudges the top/left edge of the active selection by `step_px` (Alt/Option + Arrow).
    FineEdgeNudge {
        direction: NudgeDirection,
        step_px: i32,
    },
    /// Translates the active selection by `step_px` (Cmd/Ctrl + Arrow fast step).
    FastMoveNudge {
        direction: NudgeDirection,
        step_px: i32,
    },
    /// Overrides the highlighted snap rectangle while in [`ScreenshotState::HoverSnap`]
    /// (used when cycling nested UI element / window snap candidates).
    SetHoverSnapOverride(Option<ScreenRect>),
    CommitAction(ScreenshotAction),
    EscapePressed,
}

/// Side-effect instruction emitted by [`ScreenshotFsm::transition`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotEffect {
    None,
    Commit {
        action: ScreenshotAction,
        selection: SelectionRect,
    },
    Dismissed,
}

/// Deterministic, zero-UI, zero-`unsafe` state machine for the screenshot selection overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenshotFsm {
    display_bounds: ScreenRect,
    state: ScreenshotState,
}

impl Default for ScreenshotFsm {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenshotFsm {
    /// Creates an idle screenshot state machine with empty bounds.
    pub const fn new() -> Self {
        Self {
            display_bounds: (0, 0, 0, 0),
            state: ScreenshotState::Idle,
        }
    }

    /// Returns the active display bounds `(left, top, right, bottom)` in physical pixels.
    pub const fn display_bounds(&self) -> ScreenRect {
        self.display_bounds
    }

    /// Returns the current lifecycle state.
    pub const fn state(&self) -> ScreenshotState {
        self.state
    }

    /// Returns the currently highlighted or committed selection rectangle, if any.
    pub const fn active_selection(&self) -> Option<SelectionRect> {
        match self.state {
            ScreenshotState::Idle => None,
            ScreenshotState::HoverSnap { snapped_rect } => snapped_rect,
            ScreenshotState::DraggingNew { selection, .. } => {
                if selection.is_empty() {
                    None
                } else {
                    Some(selection)
                }
            }
            ScreenshotState::Selected { selection, .. } => Some(selection),
        }
    }

    /// Restores the committed selection after an unsuccessful external side effect.
    pub fn restore_failed_commit(&mut self, selection: SelectionRect) -> bool {
        if self.state != ScreenshotState::Idle
            || selection.is_empty()
            || selection.clamp_to_bounds(self.display_bounds) != selection
        {
            return false;
        }
        self.state = ScreenshotState::Selected {
            selection,
            drag: None,
        };
        true
    }

    /// Applies one pure input event and returns any resulting terminal [`ScreenshotEffect`].
    pub fn transition(&mut self, input: ScreenshotInput) -> ScreenshotEffect {
        match input {
            ScreenshotInput::StartSession { display_bounds } => {
                self.display_bounds = normalize_display_bounds(display_bounds);
                if has_non_empty_bounds(self.display_bounds) {
                    self.state = ScreenshotState::HoverSnap { snapped_rect: None };
                } else {
                    self.state = ScreenshotState::Idle;
                }
                ScreenshotEffect::None
            }
            ScreenshotInput::PointerMove {
                pos,
                snapped_window,
                shift_held,
            } => {
                self.handle_pointer_move(pos, snapped_window, shift_held);
                ScreenshotEffect::None
            }
            ScreenshotInput::PointerDown {
                pos,
                hit_handle,
                shift_held,
            } => {
                self.handle_pointer_down(pos, hit_handle, shift_held);
                ScreenshotEffect::None
            }
            ScreenshotInput::PointerUp { pos, shift_held } => {
                self.handle_pointer_up(pos, shift_held);
                ScreenshotEffect::None
            }
            ScreenshotInput::DoubleClick { pos } => self.handle_double_click(pos),
            ScreenshotInput::ArrowNudge {
                direction,
                shift_held,
            } => {
                self.handle_arrow_nudge(direction, shift_held);
                ScreenshotEffect::None
            }
            ScreenshotInput::FineEdgeNudge { direction, step_px } => {
                self.handle_fine_edge_nudge(direction, step_px);
                ScreenshotEffect::None
            }
            ScreenshotInput::FastMoveNudge { direction, step_px } => {
                self.handle_fast_move_nudge(direction, step_px);
                ScreenshotEffect::None
            }
            ScreenshotInput::SetHoverSnapOverride(rect) => {
                self.handle_hover_snap_override(rect);
                ScreenshotEffect::None
            }
            ScreenshotInput::CommitAction(action) => self.handle_commit_action(action),
            ScreenshotInput::EscapePressed => self.handle_escape(),
        }
    }

    fn handle_pointer_move(
        &mut self,
        pos: ScreenPoint,
        snapped_window: Option<ScreenRect>,
        shift_held: bool,
    ) {
        if !has_non_empty_bounds(self.display_bounds) {
            return;
        }
        let clamped_pos = clamp_point_to_bounds(pos, self.display_bounds);
        match self.state {
            ScreenshotState::Idle => {}
            ScreenshotState::HoverSnap { .. } => {
                let snapped_rect = snapped_window
                    .and_then(SelectionRect::from_screen_rect)
                    .map(|r| r.clamp_to_bounds(self.display_bounds))
                    .filter(|r| !r.is_empty());
                self.state = ScreenshotState::HoverSnap { snapped_rect };
            }
            ScreenshotState::DraggingNew {
                anchor,
                snap_candidate,
                ..
            } => {
                let selection =
                    compute_drag_selection(anchor, clamped_pos, self.display_bounds, shift_held);
                self.state = ScreenshotState::DraggingNew {
                    anchor,
                    current: clamped_pos,
                    selection,
                    snap_candidate,
                    lock_square: shift_held,
                };
            }
            ScreenshotState::Selected {
                selection,
                drag: Some(op),
            } => {
                let next_selection = match op {
                    SelectionDragOp::Moving {
                        pointer_start,
                        initial_selection,
                    } => translate_selection_clamped(
                        initial_selection,
                        i64::from(pos.0) - i64::from(pointer_start.0),
                        i64::from(pos.1) - i64::from(pointer_start.1),
                        self.display_bounds,
                    ),
                    SelectionDragOp::Resizing {
                        handle,
                        pointer_start,
                        initial_selection,
                        ..
                    } => resize_selection_clamped(
                        initial_selection,
                        handle,
                        i64::from(pos.0) - i64::from(pointer_start.0),
                        i64::from(pos.1) - i64::from(pointer_start.1),
                        self.display_bounds,
                        shift_held,
                    ),
                };
                let next_op = match op {
                    SelectionDragOp::Moving { .. } => op,
                    SelectionDragOp::Resizing {
                        handle,
                        pointer_start,
                        initial_selection,
                        ..
                    } => SelectionDragOp::Resizing {
                        handle,
                        pointer_start,
                        initial_selection,
                        lock_square: shift_held,
                    },
                };
                let _ = selection;
                self.state = ScreenshotState::Selected {
                    selection: next_selection,
                    drag: Some(next_op),
                };
            }
            ScreenshotState::Selected { drag: None, .. } => {}
        }
    }

    fn handle_pointer_down(
        &mut self,
        pos: ScreenPoint,
        hit_handle: Option<ResizeHandle>,
        shift_held: bool,
    ) {
        if !has_non_empty_bounds(self.display_bounds) {
            return;
        }
        let anchor = clamp_point_to_bounds(pos, self.display_bounds);
        match self.state {
            ScreenshotState::Idle => {}
            ScreenshotState::HoverSnap { snapped_rect } => {
                self.state = ScreenshotState::DraggingNew {
                    anchor,
                    current: anchor,
                    selection: SelectionRect::new(anchor.0, anchor.1, 0, 0),
                    snap_candidate: snapped_rect,
                    lock_square: shift_held,
                };
            }
            ScreenshotState::DraggingNew { .. } => {
                self.state = ScreenshotState::DraggingNew {
                    anchor,
                    current: anchor,
                    selection: SelectionRect::new(anchor.0, anchor.1, 0, 0),
                    snap_candidate: None,
                    lock_square: shift_held,
                };
            }
            ScreenshotState::Selected { selection, .. } => {
                if let Some(handle) = hit_handle {
                    self.state = ScreenshotState::Selected {
                        selection,
                        drag: Some(SelectionDragOp::Resizing {
                            handle,
                            pointer_start: pos,
                            initial_selection: selection,
                            lock_square: shift_held,
                        }),
                    };
                } else if selection.contains_point(pos.0, pos.1) {
                    self.state = ScreenshotState::Selected {
                        selection,
                        drag: Some(SelectionDragOp::Moving {
                            pointer_start: pos,
                            initial_selection: selection,
                        }),
                    };
                } else {
                    self.state = ScreenshotState::DraggingNew {
                        anchor,
                        current: anchor,
                        selection: SelectionRect::new(anchor.0, anchor.1, 0, 0),
                        snap_candidate: None,
                        lock_square: shift_held,
                    };
                }
            }
        }
    }

    fn handle_pointer_up(&mut self, pos: ScreenPoint, shift_held: bool) {
        if !has_non_empty_bounds(self.display_bounds) {
            return;
        }
        let clamped_pos = clamp_point_to_bounds(pos, self.display_bounds);
        match self.state {
            ScreenshotState::Idle | ScreenshotState::HoverSnap { .. } => {}
            ScreenshotState::DraggingNew {
                anchor,
                snap_candidate,
                ..
            } => {
                let selection =
                    compute_drag_selection(anchor, clamped_pos, self.display_bounds, shift_held);
                if !selection.is_empty() {
                    self.state = ScreenshotState::Selected {
                        selection,
                        drag: None,
                    };
                } else if let Some(snapped) = snap_candidate.filter(|r| !r.is_empty()) {
                    self.state = ScreenshotState::Selected {
                        selection: snapped.clamp_to_bounds(self.display_bounds),
                        drag: None,
                    };
                } else {
                    self.state = ScreenshotState::HoverSnap { snapped_rect: None };
                }
            }
            ScreenshotState::Selected {
                selection,
                drag: Some(op),
            } => {
                let settled = match op {
                    SelectionDragOp::Moving {
                        pointer_start,
                        initial_selection,
                    } => translate_selection_clamped(
                        initial_selection,
                        i64::from(pos.0) - i64::from(pointer_start.0),
                        i64::from(pos.1) - i64::from(pointer_start.1),
                        self.display_bounds,
                    ),
                    SelectionDragOp::Resizing {
                        handle,
                        pointer_start,
                        initial_selection,
                        ..
                    } => resize_selection_clamped(
                        initial_selection,
                        handle,
                        i64::from(pos.0) - i64::from(pointer_start.0),
                        i64::from(pos.1) - i64::from(pointer_start.1),
                        self.display_bounds,
                        shift_held,
                    ),
                };
                let _ = selection;
                self.state = ScreenshotState::Selected {
                    selection: settled,
                    drag: None,
                };
            }
            ScreenshotState::Selected { drag: None, .. } => {}
        }
    }

    fn handle_double_click(&mut self, pos: ScreenPoint) -> ScreenshotEffect {
        match self.state {
            ScreenshotState::Selected { selection, .. }
                if !selection.is_empty() && selection.contains_point(pos.0, pos.1) =>
            {
                self.state = ScreenshotState::Idle;
                ScreenshotEffect::Commit {
                    action: ScreenshotAction::Copy,
                    selection,
                }
            }
            ScreenshotState::HoverSnap {
                snapped_rect: Some(rect),
            } if !rect.is_empty() && rect.contains_point(pos.0, pos.1) => {
                self.state = ScreenshotState::Idle;
                ScreenshotEffect::Commit {
                    action: ScreenshotAction::Copy,
                    selection: rect,
                }
            }
            _ => ScreenshotEffect::None,
        }
    }

    fn handle_arrow_nudge(&mut self, direction: NudgeDirection, shift_held: bool) {
        let ScreenshotState::Selected {
            selection,
            drag: None,
        } = self.state
        else {
            return;
        };
        if !has_non_empty_bounds(self.display_bounds) || selection.is_empty() {
            return;
        }
        let next = if shift_held {
            nudge_resize_clamped(selection, direction, self.display_bounds)
        } else {
            let (dx, dy) = match direction {
                NudgeDirection::Up => (0, -1),
                NudgeDirection::Down => (0, 1),
                NudgeDirection::Left => (-1, 0),
                NudgeDirection::Right => (1, 0),
            };
            translate_selection_clamped(selection, dx, dy, self.display_bounds)
        };
        self.state = ScreenshotState::Selected {
            selection: next,
            drag: None,
        };
    }

    fn handle_fine_edge_nudge(&mut self, direction: NudgeDirection, step_px: i32) {
        let ScreenshotState::Selected {
            selection,
            drag: None,
        } = self.state
        else {
            return;
        };
        if !has_non_empty_bounds(self.display_bounds) || selection.is_empty() {
            return;
        }
        let step = i64::from(step_px.max(1));
        let next = nudge_resize_top_left_clamped(selection, direction, step, self.display_bounds);
        self.state = ScreenshotState::Selected {
            selection: next,
            drag: None,
        };
    }

    fn handle_fast_move_nudge(&mut self, direction: NudgeDirection, step_px: i32) {
        let ScreenshotState::Selected {
            selection,
            drag: None,
        } = self.state
        else {
            return;
        };
        if !has_non_empty_bounds(self.display_bounds) || selection.is_empty() {
            return;
        }
        let step = i64::from(step_px.max(1));
        let (dx, dy) = match direction {
            NudgeDirection::Up => (0, -step),
            NudgeDirection::Down => (0, step),
            NudgeDirection::Left => (-step, 0),
            NudgeDirection::Right => (step, 0),
        };
        let next = translate_selection_clamped(selection, dx, dy, self.display_bounds);
        self.state = ScreenshotState::Selected {
            selection: next,
            drag: None,
        };
    }

    fn handle_hover_snap_override(&mut self, candidate: Option<ScreenRect>) {
        if !has_non_empty_bounds(self.display_bounds) {
            return;
        }
        if matches!(self.state, ScreenshotState::HoverSnap { .. }) {
            let snapped_rect = candidate
                .and_then(SelectionRect::from_screen_rect)
                .map(|r| r.clamp_to_bounds(self.display_bounds))
                .filter(|r| !r.is_empty());
            self.state = ScreenshotState::HoverSnap { snapped_rect };
        }
    }

    fn handle_commit_action(&mut self, action: ScreenshotAction) -> ScreenshotEffect {
        if action == ScreenshotAction::Cancel {
            if self.state == ScreenshotState::Idle {
                return ScreenshotEffect::None;
            }
            self.state = ScreenshotState::Idle;
            return ScreenshotEffect::Dismissed;
        }
        let selection = match self.state {
            ScreenshotState::Selected { selection, .. } if !selection.is_empty() => selection,
            ScreenshotState::HoverSnap {
                snapped_rect: Some(rect),
            } if !rect.is_empty() => rect,
            _ => return ScreenshotEffect::None,
        };
        self.state = ScreenshotState::Idle;
        ScreenshotEffect::Commit { action, selection }
    }

    fn handle_escape(&mut self) -> ScreenshotEffect {
        match self.state {
            ScreenshotState::Idle => ScreenshotEffect::None,
            ScreenshotState::HoverSnap { .. } => {
                self.state = ScreenshotState::Idle;
                ScreenshotEffect::Dismissed
            }
            ScreenshotState::DraggingNew { .. } | ScreenshotState::Selected { .. } => {
                self.state = ScreenshotState::HoverSnap { snapped_rect: None };
                ScreenshotEffect::None
            }
        }
    }
}

const fn normalize_display_bounds(bounds: ScreenRect) -> ScreenRect {
    let (l, t, r, b) = bounds;
    let nr = if r < l { l } else { r };
    let nb = if b < t { t } else { b };
    (l, t, nr, nb)
}

const fn has_non_empty_bounds(bounds: ScreenRect) -> bool {
    bounds.2 > bounds.0 && bounds.3 > bounds.1
}

fn clamp_point_to_bounds(pos: ScreenPoint, bounds: ScreenRect) -> ScreenPoint {
    (
        pos.0.clamp(bounds.0, bounds.2),
        pos.1.clamp(bounds.1, bounds.3),
    )
}

fn compute_drag_selection(
    anchor: ScreenPoint,
    current: ScreenPoint,
    bounds: ScreenRect,
    lock_square: bool,
) -> SelectionRect {
    let (dl, dt, dr, db) = bounds;
    let ax = i64::from(anchor.0).clamp(i64::from(dl), i64::from(dr));
    let ay = i64::from(anchor.1).clamp(i64::from(dt), i64::from(db));
    let cx = i64::from(current.0).clamp(i64::from(dl), i64::from(dr));
    let cy = i64::from(current.1).clamp(i64::from(dt), i64::from(db));

    if !lock_square {
        return SelectionRect::from_points((ax as i32, ay as i32), (cx as i32, cy as i32))
            .clamp_to_bounds(bounds);
    }

    let dx = cx - ax;
    let dy = cy - ay;
    let max_x = if dx >= 0 {
        i64::from(dr) - ax
    } else {
        ax - i64::from(dl)
    };
    let max_y = if dy >= 0 {
        i64::from(db) - ay
    } else {
        ay - i64::from(dt)
    };
    let side = dx.abs().max(dy.abs()).min(max_x).min(max_y).max(0);
    let ex = if dx >= 0 { ax + side } else { ax - side };
    let ey = if dy >= 0 { ay + side } else { ay - side };

    SelectionRect::from_points((ax as i32, ay as i32), (ex as i32, ey as i32))
        .clamp_to_bounds(bounds)
}

fn translate_selection_clamped(
    selection: SelectionRect,
    dx: i64,
    dy: i64,
    bounds: ScreenRect,
) -> SelectionRect {
    let (dl, dt, dr, db) = bounds;
    let dl64 = i64::from(dl);
    let dt64 = i64::from(dt);
    let dr64 = i64::from(dr);
    let db64 = i64::from(db);

    let max_w = (dr64 - dl64).max(0);
    let max_h = (db64 - dt64).max(0);
    let w = i64::from(selection.width).min(max_w);
    let h = i64::from(selection.height).min(max_h);

    let min_x = dl64;
    let max_x = (dr64 - w).max(min_x);
    let min_y = dt64;
    let max_y = (db64 - h).max(min_y);

    let nx = (i64::from(selection.x) + dx).clamp(min_x, max_x);
    let ny = (i64::from(selection.y) + dy).clamp(min_y, max_y);

    SelectionRect {
        x: nx as i32,
        y: ny as i32,
        width: u32::try_from(w).unwrap_or(u32::MAX),
        height: u32::try_from(h).unwrap_or(u32::MAX),
    }
}

fn resize_selection_clamped(
    initial: SelectionRect,
    handle: ResizeHandle,
    dx: i64,
    dy: i64,
    bounds: ScreenRect,
    lock_square: bool,
) -> SelectionRect {
    let clamped_init = initial.clamp_to_bounds(bounds);
    if clamped_init.is_empty() {
        return clamped_init;
    }

    let dl = i64::from(bounds.0);
    let dt = i64::from(bounds.1);
    let dr = i64::from(bounds.2);
    let db = i64::from(bounds.3);

    let l = i64::from(clamped_init.x);
    let t = i64::from(clamped_init.y);
    let r = l + i64::from(clamped_init.width);
    let b = t + i64::from(clamped_init.height);

    let (nl, nt, nr, nb) = if lock_square && handle.is_corner() {
        match handle {
            ResizeHandle::BottomRight => {
                let max_side = (dr - l).min(db - t).max(1);
                let side = ((r + dx - l).max(b + dy - t)).clamp(1, max_side);
                (l, t, l + side, t + side)
            }
            ResizeHandle::TopLeft => {
                let max_side = (r - dl).min(b - dt).max(1);
                let side = ((r - (l + dx)).max(b - (t + dy))).clamp(1, max_side);
                (r - side, b - side, r, b)
            }
            ResizeHandle::TopRight => {
                let max_side = (dr - l).min(b - dt).max(1);
                let side = ((r + dx - l).max(b - (t + dy))).clamp(1, max_side);
                (l, b - side, l + side, b)
            }
            ResizeHandle::BottomLeft => {
                let max_side = (r - dl).min(db - t).max(1);
                let side = ((r - (l + dx)).max(b + dy - t)).clamp(1, max_side);
                (r - side, t, r, t + side)
            }
            _ => (l, t, r, b),
        }
    } else {
        match handle {
            ResizeHandle::TopLeft => {
                let nl = (l + dx).clamp(dl, r - 1);
                let nt = (t + dy).clamp(dt, b - 1);
                (nl, nt, r, b)
            }
            ResizeHandle::Top => {
                let nt = (t + dy).clamp(dt, b - 1);
                (l, nt, r, b)
            }
            ResizeHandle::TopRight => {
                let nr = (r + dx).clamp(l + 1, dr);
                let nt = (t + dy).clamp(dt, b - 1);
                (l, nt, nr, b)
            }
            ResizeHandle::Right => {
                let nr = (r + dx).clamp(l + 1, dr);
                (l, t, nr, b)
            }
            ResizeHandle::BottomRight => {
                let nr = (r + dx).clamp(l + 1, dr);
                let nb = (b + dy).clamp(t + 1, db);
                (l, t, nr, nb)
            }
            ResizeHandle::Bottom => {
                let nb = (b + dy).clamp(t + 1, db);
                (l, t, r, nb)
            }
            ResizeHandle::BottomLeft => {
                let nl = (l + dx).clamp(dl, r - 1);
                let nb = (b + dy).clamp(t + 1, db);
                (nl, t, r, nb)
            }
            ResizeHandle::Left => {
                let nl = (l + dx).clamp(dl, r - 1);
                (nl, t, r, b)
            }
        }
    };

    SelectionRect {
        x: nl as i32,
        y: nt as i32,
        width: u32::try_from((nr - nl).max(1)).unwrap_or(u32::MAX),
        height: u32::try_from((nb - nt).max(1)).unwrap_or(u32::MAX),
    }
}

fn nudge_resize_clamped(
    selection: SelectionRect,
    direction: NudgeDirection,
    bounds: ScreenRect,
) -> SelectionRect {
    let clamped = selection.clamp_to_bounds(bounds);
    if clamped.is_empty() {
        return clamped;
    }
    let dr = i64::from(bounds.2);
    let db = i64::from(bounds.3);
    let x = i64::from(clamped.x);
    let y = i64::from(clamped.y);
    let mut w = i64::from(clamped.width);
    let mut h = i64::from(clamped.height);

    match direction {
        NudgeDirection::Right => {
            w = (w + 1).min((dr - x).max(1));
        }
        NudgeDirection::Left => {
            w = (w - 1).max(1);
        }
        NudgeDirection::Down => {
            h = (h + 1).min((db - y).max(1));
        }
        NudgeDirection::Up => {
            h = (h - 1).max(1);
        }
    }

    SelectionRect {
        x: clamped.x,
        y: clamped.y,
        width: u32::try_from(w).unwrap_or(u32::MAX),
        height: u32::try_from(h).unwrap_or(u32::MAX),
    }
}

fn nudge_resize_top_left_clamped(
    selection: SelectionRect,
    direction: NudgeDirection,
    step: i64,
    bounds: ScreenRect,
) -> SelectionRect {
    let clamped = selection.clamp_to_bounds(bounds);
    if clamped.is_empty() {
        return clamped;
    }
    let dl = i64::from(bounds.0);
    let dt = i64::from(bounds.1);
    let mut l = i64::from(clamped.x);
    let mut t = i64::from(clamped.y);
    let r = l + i64::from(clamped.width);
    let b = t + i64::from(clamped.height);

    match direction {
        NudgeDirection::Left => {
            l = (l - step).max(dl);
        }
        NudgeDirection::Right => {
            l = (l + step).min(r - 1);
        }
        NudgeDirection::Up => {
            t = (t - step).max(dt);
        }
        NudgeDirection::Down => {
            t = (t + step).min(b - 1);
        }
    }

    SelectionRect {
        x: l as i32,
        y: t as i32,
        width: u32::try_from((r - l).max(1)).unwrap_or(u32::MAX),
        height: u32::try_from((b - t).max(1)).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn assert_inside_bounds(rect: SelectionRect, bounds: ScreenRect) {
        assert!(rect.x >= bounds.0, "left {} < {}", rect.x, bounds.0);
        assert!(rect.y >= bounds.1, "top {} < {}", rect.y, bounds.1);
        assert!(
            i64::from(rect.x) + i64::from(rect.width) <= i64::from(bounds.2),
            "right {} > {}",
            i64::from(rect.x) + i64::from(rect.width),
            bounds.2
        );
        assert!(
            i64::from(rect.y) + i64::from(rect.height) <= i64::from(bounds.3),
            "bottom {} > {}",
            i64::from(rect.y) + i64::from(rect.height),
            bounds.3
        );
    }

    #[test]
    fn full_lifecycle_hover_snap_drag_nudge_double_click_and_escape_rollback() {
        let bounds = (0, 0, 1920, 1080);
        let mut fsm = ScreenshotFsm::new();
        assert_eq!(fsm.state(), ScreenshotState::Idle);

        // 1. Start session -> HoverSnap.
        assert_eq!(
            fsm.transition(ScreenshotInput::StartSession {
                display_bounds: bounds
            }),
            ScreenshotEffect::None
        );
        assert_eq!(
            fsm.state(),
            ScreenshotState::HoverSnap { snapped_rect: None }
        );

        // 2. Hover snaps to window clipped to display bounds.
        fsm.transition(ScreenshotInput::PointerMove {
            pos: (200, 200),
            snapped_window: Some((-20, 100, 600, 500)),
            shift_held: false,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(0, 100, 600, 400))
        );

        // 3. Click without dragging selects the snapped window.
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (200, 200),
            hit_handle: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (200, 200),
            shift_held: false,
        });
        assert_eq!(
            fsm.state(),
            ScreenshotState::Selected {
                selection: SelectionRect::new(0, 100, 600, 400),
                drag: None,
            }
        );

        // 4. First Escape rolls back from Selected -> HoverSnap; second Escape dismisses -> Idle.
        assert_eq!(
            fsm.transition(ScreenshotInput::EscapePressed),
            ScreenshotEffect::None
        );
        assert_eq!(
            fsm.state(),
            ScreenshotState::HoverSnap { snapped_rect: None }
        );
        assert_eq!(
            fsm.transition(ScreenshotInput::EscapePressed),
            ScreenshotEffect::Dismissed
        );
        assert_eq!(fsm.state(), ScreenshotState::Idle);
    }

    #[test]
    fn reverse_drag_from_bottom_right_to_top_left_normalizes_and_supports_double_click_copy() {
        let bounds = (-1920, 0, 0, 1080);
        let mut fsm = ScreenshotFsm::new();
        fsm.transition(ScreenshotInput::StartSession {
            display_bounds: bounds,
        });
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (-400, 700),
            hit_handle: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerMove {
            pos: (-1000, 200),
            snapped_window: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (-1000, 200),
            shift_held: false,
        });

        let expected = SelectionRect::new(-1000, 200, 600, 500);
        assert_eq!(fsm.active_selection(), Some(expected));

        // Double-click inside selection commits Copy and resets to Idle.
        assert_eq!(
            fsm.transition(ScreenshotInput::DoubleClick { pos: (-700, 400) }),
            ScreenshotEffect::Commit {
                action: ScreenshotAction::Copy,
                selection: expected,
            }
        );
        assert_eq!(fsm.state(), ScreenshotState::Idle);
    }

    #[test]
    fn arrow_nudge_and_shift_resize_never_cross_display_edges() {
        let bounds = (10, 20, 110, 120);
        let mut fsm = ScreenshotFsm::new();
        fsm.transition(ScreenshotInput::StartSession {
            display_bounds: bounds,
        });
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (10, 20),
            hit_handle: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (11, 21),
            shift_held: false,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(10, 20, 1, 1))
        );

        // Nudging Up/Left at top-left boundary keeps origin pinned at (10, 20).
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Left,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Up,
            shift_held: false,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(10, 20, 1, 1))
        );

        // Shift+Left / Shift+Up on a 1x1 selection never shrinks below 1x1.
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Left,
            shift_held: true,
        });
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Up,
            shift_held: true,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(10, 20, 1, 1))
        );

        // Shift+Right / Shift+Down expands by 1px each.
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Right,
            shift_held: true,
        });
        fsm.transition(ScreenshotInput::ArrowNudge {
            direction: NudgeDirection::Down,
            shift_held: true,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(10, 20, 2, 2))
        );
    }

    #[test]
    fn move_and_all_eight_resize_handles_and_shift_square_lock_respect_bounds() {
        let bounds = (0, 0, 200, 150);
        let mut fsm = ScreenshotFsm::new();
        fsm.transition(ScreenshotInput::StartSession {
            display_bounds: bounds,
        });
        // Shift-locked drag from (150, 100) toward (195, 145) -> clamped square.
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (150, 100),
            hit_handle: None,
            shift_held: true,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (250, 120),
            shift_held: true,
        });
        let sq = fsm.active_selection();
        assert_eq!(sq, Some(SelectionRect::new(150, 100, 50, 50)));

        // Move selection far past top-left; size stays 50x50 and origin clamps to (0, 0).
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (170, 120),
            hit_handle: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (-300, -300),
            shift_held: false,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(0, 0, 50, 50))
        );

        // Exercise all 8 resize handles with extreme offsets.
        for &handle in ResizeHandle::ALL {
            fsm.transition(ScreenshotInput::PointerDown {
                pos: (25, 25),
                hit_handle: Some(handle),
                shift_held: false,
            });
            fsm.transition(ScreenshotInput::PointerMove {
                pos: (500, -500),
                snapped_window: None,
                shift_held: true,
            });
            fsm.transition(ScreenshotInput::PointerUp {
                pos: (-500, 500),
                shift_held: true,
            });
            if let Some(sel) = fsm.active_selection() {
                assert!(!sel.is_empty());
                assert_inside_bounds(sel, bounds);
            }
        }
    }

    proptest! {
        #[test]
        fn prop_reverse_drag_normalizes_equivalently_and_stays_in_bounds(
            dl in -2000i32..=2000,
            dt in -2000i32..=2000,
            dw in 1i32..=2000,
            dh in 1i32..=2000,
            x0 in -3000i32..=5000,
            y0 in -3000i32..=5000,
            x1 in -3000i32..=5000,
            y1 in -3000i32..=5000,
        ) {
            let bounds = (dl, dt, dl + dw, dt + dh);
            let mut f1 = ScreenshotFsm::new();
            f1.transition(ScreenshotInput::StartSession { display_bounds: bounds });
            f1.transition(ScreenshotInput::PointerDown { pos: (x0, y0), hit_handle: None, shift_held: false });
            f1.transition(ScreenshotInput::PointerUp { pos: (x1, y1), shift_held: false });

            let mut f2 = ScreenshotFsm::new();
            f2.transition(ScreenshotInput::StartSession { display_bounds: bounds });
            f2.transition(ScreenshotInput::PointerDown { pos: (x1, y1), hit_handle: None, shift_held: false });
            f2.transition(ScreenshotInput::PointerUp { pos: (x0, y0), shift_held: false });

            prop_assert_eq!(f1.active_selection(), f2.active_selection());
            if let Some(sel) = f1.active_selection() {
                assert_inside_bounds(sel, bounds);
            }
        }

        #[test]
        fn prop_shift_locked_drag_is_always_square_and_within_display_bounds(
            dl in -1000i32..=1000,
            dt in -1000i32..=1000,
            dw in 1i32..=1920,
            dh in 1i32..=1080,
            x0 in -1500i32..=3000,
            y0 in -1500i32..=2500,
            x1 in -1500i32..=3000,
            y1 in -1500i32..=2500,
        ) {
            let bounds = (dl, dt, dl + dw, dt + dh);
            let mut fsm = ScreenshotFsm::new();
            fsm.transition(ScreenshotInput::StartSession { display_bounds: bounds });
            fsm.transition(ScreenshotInput::PointerDown { pos: (x0, y0), hit_handle: None, shift_held: true });
            fsm.transition(ScreenshotInput::PointerUp { pos: (x1, y1), shift_held: true });
            if let Some(sel) = fsm.active_selection() {
                prop_assert_eq!(sel.width, sel.height);
                assert_inside_bounds(sel, bounds);
            }
        }

        #[test]
        fn prop_arbitrary_nudge_and_resize_sequence_never_escapes_display_bounds(
            dl in -500i32..=500,
            dt in -500i32..=500,
            dw in 2i32..=800,
            dh in 2i32..=600,
            steps in prop::collection::vec((0u8..=7, any::<bool>(), -400i32..=400, -400i32..=400), 1..=40),
        ) {
            let bounds = (dl, dt, dl + dw, dt + dh);
            let mut fsm = ScreenshotFsm::new();
            fsm.transition(ScreenshotInput::StartSession { display_bounds: bounds });
            fsm.transition(ScreenshotInput::PointerDown { pos: (dl, dt), hit_handle: None, shift_held: false });
            fsm.transition(ScreenshotInput::PointerUp { pos: (dl + dw / 2, dt + dh / 2), shift_held: false });

            for (op, shift, dx, dy) in steps {
                match op {
                    0..=3 => {
                        let dir = match op {
                            0 => NudgeDirection::Up,
                            1 => NudgeDirection::Down,
                            2 => NudgeDirection::Left,
                            _ => NudgeDirection::Right,
                        };
                        fsm.transition(ScreenshotInput::ArrowNudge { direction: dir, shift_held: shift });
                    }
                    4..=6 => {
                        let handle = ResizeHandle::ALL[(op as usize + dx.unsigned_abs() as usize) % 8];
                        fsm.transition(ScreenshotInput::PointerDown {
                            pos: (dl + 1, dt + 1),
                            hit_handle: Some(handle),
                            shift_held: shift,
                        });
                        fsm.transition(ScreenshotInput::PointerUp {
                            pos: (dl.saturating_add(dx), dt.saturating_add(dy)),
                            shift_held: shift,
                        });
                    }
                    _ => {
                        if let Some(sel) = fsm.active_selection() {
                            fsm.transition(ScreenshotInput::PointerDown {
                                pos: (sel.x, sel.y),
                                hit_handle: None,
                                shift_held: false,
                            });
                            fsm.transition(ScreenshotInput::PointerUp {
                                pos: (sel.x.saturating_add(dx), sel.y.saturating_add(dy)),
                                shift_held: false,
                            });
                        }
                    }
                }
                if let Some(sel) = fsm.active_selection() {
                    prop_assert!(sel.width >= 1 && sel.height >= 1);
                    assert_inside_bounds(sel, bounds);
                }
            }
        }
    }

    #[test]
    fn fine_edge_fast_move_and_hover_snap_override_respect_display_bounds() {
        let mut fsm = ScreenshotFsm::new();
        fsm.transition(ScreenshotInput::StartSession {
            display_bounds: (0, 0, 800, 600),
        });
        fsm.transition(ScreenshotInput::SetHoverSnapOverride(Some((
            100, 100, 300, 260,
        ))));
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(100, 100, 200, 160))
        );

        // Commit snap via click (down + up at same point) -> Selected
        fsm.transition(ScreenshotInput::PointerDown {
            pos: (150, 150),
            hit_handle: None,
            shift_held: false,
        });
        fsm.transition(ScreenshotInput::PointerUp {
            pos: (150, 150),
            shift_held: false,
        });

        // Alt+Left expands left edge by 1px; Alt+Up expands top edge by 1px
        fsm.transition(ScreenshotInput::FineEdgeNudge {
            direction: NudgeDirection::Left,
            step_px: 1,
        });
        fsm.transition(ScreenshotInput::FineEdgeNudge {
            direction: NudgeDirection::Up,
            step_px: 1,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(99, 99, 201, 161))
        );

        // Cmd+Right translates whole selection right by 10px
        fsm.transition(ScreenshotInput::FastMoveNudge {
            direction: NudgeDirection::Right,
            step_px: 10,
        });
        assert_eq!(
            fsm.active_selection(),
            Some(SelectionRect::new(109, 99, 201, 161))
        );
    }
}
