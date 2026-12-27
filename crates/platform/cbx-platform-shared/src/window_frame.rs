//! Pure-safe platform contract for borderless window framing, rounded corners, custom drop shadows,
//! screen-capture exclusion, native move/resize, and zero-tear atomic window transitions.

use std::sync::Arc;

use cbx_model::{NativeWindowHandle, ScreenPoint, ScreenRect, WindowResizeEdge, WindowRole};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotOverlayLayout {
    /// The capture's logical coordinates already match the toolkit.
    CaptureBounds,
    /// The backend positions the window in physical pixels and the toolkit supplies its scale.
    NativePixelBounds,
    /// The capture is a portal image without global placement metadata.
    FitDisplay,
}

/// Optional extension for zero-tear atomic window reposition/resize transitions
/// (for example Windows DWM cloaking and macOS/X11 freeze curtains).
pub trait AtomicCurtainOps: Send + Sync {
    fn begin_transition(
        &self,
        phys_vis_x: i32,
        phys_vis_y: i32,
        phys_vis_w: i32,
        phys_vis_h: i32,
        flush_before_capture: bool,
    ) -> bool;

    fn finish_transition(&self, wait_vsync: bool);
}

/// Platform backend contract for main floating panel and pin-sticker native window chrome.
///
/// Compositors without client-driven global placement (such as native Wayland) inherit the
/// honest no-op / `None` / `false` default implementations instead of duplicating stubs.
pub trait WindowFrameBackend: Send + Sync {
    /// Returns the optional atomic freeze-curtain transition extension when supported.
    fn atomic_curtain_ops(&self) -> Option<&dyn AtomicCurtainOps> {
        None
    }

    /// Deterministically binds an explicit `NativeWindowHandle` to `role` (`WindowRole::Main` or
    /// `WindowRole::PinSticker`), applying native borderless chrome and role exclusivity in O(1).
    fn bind_window_role(&self, _role: WindowRole, _handle: NativeWindowHandle) {}

    /// Unbinds `role` (conditionally matching `expected` when provided so delayed teardown of a
    /// superseded window never clears a newer handle).
    fn unbind_window_role(&self, _role: WindowRole, _expected: Option<NativeWindowHandle>) {}

    /// Updates the always-on-top z-order of the main floating window without stealing focus.
    fn set_main_window_topmost(&self, _topmost: bool) {}

    /// Shows or hides the resident main window without destroying its backing surface when supported.
    fn set_main_window_visible(&self, _visible: bool) -> bool {
        false
    }

    /// Enables or disables OS-level screen-capture / screen-sharing exclusion on the main window.
    fn set_main_window_capture_protection(&self, _enabled: bool) -> bool {
        false
    }

    /// Raises the main floating window to the visual front and requests foreground activation.
    fn bring_main_window_to_front(&self, _keep_topmost: bool) {}

    /// Shows and raises the main floating window at the visual front without stealing OS
    /// foreground activation (`SW_SHOWNOACTIVATE` + `SWP_NOACTIVATE`).
    fn show_main_window_no_activate(&self, keep_topmost: bool) {
        let _ = self.set_main_window_visible(true);
        self.set_main_window_topmost(keep_topmost);
    }

    /// Shows the main floating panel ready for passive keyboard navigation without activating
    /// the ClipboardX application process (`NonactivatingPanel` key window on macOS; non-activating
    /// `SW_SHOWNOACTIVATE` paired with low-level key routing on Windows).
    fn show_main_window_passive_key(&self, keep_topmost: bool) {
        self.show_main_window_no_activate(keep_topmost);
    }

    /// Controls whether mouse clicks on the main floating window suppress automatic OS foreground
    /// activation (`WM_MOUSEACTIVATE -> MA_NOACTIVATE`) so transient external popups stay open.
    fn set_main_window_no_activate_click(&self, _enabled: bool) {}

    /// Configures custom transparent shadow margins and rounded-corner hit-test pass-through.
    fn configure_custom_shadow_window(&self, _phys_shadow_margin: i32, _phys_corner_radius: i32) {}

    /// Updates the stage-aware minimum logical visual dimensions `(min_logical_w, min_logical_h)`
    /// enforced by the OS native resize loop (`WM_GETMINMAXINFO` / `NSWindow.contentMinSize`).
    fn set_main_window_min_visual_size(&self, min_logical_w: f32, min_logical_h: f32) {
        crate::global_window_chrome()
            .set_main_min_visual_size_logical(min_logical_w, min_logical_h);
    }

    /// Updates the stage-aware maximum logical visual dimensions `(max_logical_w, max_logical_h)`
    /// enforced during interactive borderless resizing.
    fn set_main_window_max_visual_size(&self, max_logical_w: f32, max_logical_h: f32) {
        crate::global_window_chrome()
            .set_main_max_visual_size_logical(max_logical_w, max_logical_h);
    }

    /// Initiates an OS-native borderless window drag on the currently active window.
    fn begin_native_window_drag(&self) {}

    /// Initiates a safe native window drag for an arbitrary live native window handle outside
    /// toolkit mutexes (e.g. macOS pin stickers). Returns `true` if handled natively.
    fn begin_native_window_drag_for(&self, _handle: NativeWindowHandle) -> bool {
        false
    }

    /// Initiates an OS-native borderless window resize from the specified edge or corner.
    fn begin_native_window_resize(&self, _edge: WindowResizeEdge) {}

    /// Returns the physical screen visual rect `(l, t, r, b)` of the main floating window.
    fn main_window_visual_rect(&self) -> Option<ScreenRect> {
        None
    }

    /// Returns the physical screen visual top-left origin `(x, y)` of the main floating window.
    fn main_window_visual_origin(&self) -> Option<ScreenPoint> {
        self.main_window_visual_rect().map(|(l, t, _, _)| (l, t))
    }

    /// Moves the main floating window's visual top-left corner directly to `(phys_visual_x, phys_visual_y)`.
    fn move_main_window_visual_to(&self, _phys_visual_x: i32, _phys_visual_y: i32) -> bool {
        false
    }

    /// Atomically applies exact physical visual bounds and optional topmost state without stealing focus.
    fn apply_main_window_visual_bounds(
        &self,
        _phys_vis_x: i32,
        _phys_vis_y: i32,
        _phys_vis_w: i32,
        _phys_vis_h: i32,
        _topmost: Option<bool>,
    ) -> bool {
        false
    }

    /// Predicts the settled clamped visual origin for a resize without mutating the native window.
    fn predict_clamped_visual_origin(
        &self,
        _phys_visual_width: i32,
        _phys_visual_height: i32,
        _preferred_visual_origin: Option<ScreenPoint>,
        _phys_edge_margin: i32,
    ) -> Option<ScreenPoint> {
        None
    }

    /// Atomically resizes the main floating window while clamping its visual box inside the monitor work area.
    fn resize_main_window_clamped(
        &self,
        _phys_visual_width: i32,
        _phys_visual_height: i32,
        _preferred_visual_origin: Option<ScreenPoint>,
        _phys_edge_margin: i32,
    ) -> Option<ScreenPoint> {
        None
    }

    /// Forces an immediate synchronous paint of the main window when supported by the OS.
    fn flush_main_window_paint(&self) {}

    /// Begins a zero-tear atomic window reposition/resize transition (e.g. DWM cloak + freeze curtain).
    fn begin_atomic_window_transition(
        &self,
        phys_vis_x: i32,
        phys_vis_y: i32,
        phys_vis_w: i32,
        phys_vis_h: i32,
        flush_before_capture: bool,
    ) -> bool {
        self.atomic_curtain_ops().is_some_and(|ops| {
            ops.begin_transition(
                phys_vis_x,
                phys_vis_y,
                phys_vis_w,
                phys_vis_h,
                flush_before_capture,
            )
        })
    }

    /// Finishes an active atomic window transition, optionally waiting for compositor vsync latch.
    fn finish_atomic_window_transition(&self, wait_vsync: bool) {
        if let Some(ops) = self.atomic_curtain_ops() {
            ops.finish_transition(wait_vsync);
        }
    }

    /// Whether the overlay needs a different size or coordinate space than the captured frame.
    fn screenshot_overlay_layout(&self) -> ScreenshotOverlayLayout {
        ScreenshotOverlayLayout::CaptureBounds
    }

    /// Returns `true` when screenshot overlay windows should open hidden (`show: false`) and be
    /// atomically painted and revealed by [`Self::configure_screenshot_overlay_window`] to avoid
    /// compositor open-animation or pre-borderless frame-resize flashes.
    fn defers_screenshot_overlay_show(&self) -> bool {
        false
    }

    /// Supports opening a screenshot sticker hidden and revealing its first painted frame in place.
    fn supports_positioned_sticker_show(&self) -> bool {
        false
    }

    /// Positions, paints, and reveals a hidden screenshot sticker outside any UI borrows.
    fn show_positioned_sticker(
        &self,
        _handle: NativeWindowHandle,
        _x: f32,
        _y: f32,
        _physical: ScreenPoint,
    ) -> bool {
        false
    }

    /// Configures a native window as a borderless full-display screenshot overlay covering `phys_bounds`.
    fn configure_screenshot_overlay_window(
        &self,
        _handle: NativeWindowHandle,
        _phys_bounds: ScreenRect,
    ) {
    }

    /// Promotes a screenshot overlay window to key-window focus when the pointer moves across
    /// displays so single-key shortcuts continue targeting the display under the cursor.
    fn focus_screenshot_overlay_window(&self, _handle: NativeWindowHandle) {}

    /// Relinquishes screenshot overlay key-window focus and deactivates the app when a capture
    /// session exits without opening a new sticker or modal save dialog.
    fn relinquish_screenshot_overlay_focus(&self) {}

    /// Toggles OS pointer click-through on an arbitrary native window handle (e.g. pinned stickers).
    fn set_window_click_through(&self, _handle: NativeWindowHandle, _enabled: bool) -> bool {
        false
    }

    /// Moves an arbitrary native window handle's visual top-left corner to `(phys_x, phys_y)`.
    fn move_window_visual_to(
        &self,
        _handle: NativeWindowHandle,
        _phys_x: i32,
        _phys_y: i32,
    ) -> bool {
        false
    }

    /// Moves an arbitrary native window handle's outer top-left origin directly to global
    /// logical coordinates `(logical_x, logical_y)` without physical-pixel round-tripping across
    /// heterogeneous DPI monitor boundaries.
    fn move_window_logical_origin_to(
        &self,
        _handle: NativeWindowHandle,
        _logical_x: f32,
        _logical_y: f32,
    ) -> bool {
        false
    }

    /// Nudges an arbitrary native window handle by `(dx_pts, dy_pts)` in logical points relative
    /// to its current OS frame origin (avoiding cross-DPI physical coordinate round-trip drift).
    fn nudge_window_by_logical_delta(
        &self,
        _handle: NativeWindowHandle,
        _dx_pts: f32,
        _dy_pts: f32,
    ) -> bool {
        false
    }

    /// Shows or hides an arbitrary native window handle without destroying its surface.
    fn set_window_visible(&self, _handle: NativeWindowHandle, _visible: bool) -> bool {
        false
    }
}

/// RAII guard guaranteeing that an active atomic window transition always uncloaks on drop.
pub struct AtomicWindowTransitionGuard {
    backend: Arc<dyn WindowFrameBackend>,
    active: bool,
}

impl AtomicWindowTransitionGuard {
    pub fn enter(
        backend: Arc<dyn WindowFrameBackend>,
        phys_vis_x: i32,
        phys_vis_y: i32,
        phys_vis_w: i32,
        phys_vis_h: i32,
        flush_before_capture: bool,
    ) -> Self {
        let active = backend.begin_atomic_window_transition(
            phys_vis_x,
            phys_vis_y,
            phys_vis_w,
            phys_vis_h,
            flush_before_capture,
        );
        Self { backend, active }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub fn finish_after_paint(mut self) {
        if self.active {
            self.active = false;
            self.backend.finish_atomic_window_transition(true);
        }
    }
}

impl Drop for AtomicWindowTransitionGuard {
    fn drop(&mut self) {
        if self.active {
            self.active = false;
            self.backend.finish_atomic_window_transition(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    struct MockFrame {
        finish_vsync: AtomicUsize,
        finish_drop: AtomicUsize,
    }

    impl AtomicCurtainOps for MockFrame {
        fn begin_transition(&self, _: i32, _: i32, _: i32, _: i32, _: bool) -> bool {
            true
        }
        fn finish_transition(&self, wait_vsync: bool) {
            if wait_vsync {
                self.finish_vsync.fetch_add(1, Ordering::AcqRel);
            } else {
                self.finish_drop.fetch_add(1, Ordering::AcqRel);
            }
        }
    }

    impl WindowFrameBackend for MockFrame {
        fn atomic_curtain_ops(&self) -> Option<&dyn AtomicCurtainOps> {
            Some(self)
        }
        fn main_window_visual_rect(&self) -> Option<ScreenRect> {
            Some((10, 20, 310, 420))
        }
    }

    #[test]
    fn atomic_transition_guard_uncloaks_once_on_finish_or_drop() {
        let mock = Arc::new(MockFrame {
            finish_vsync: AtomicUsize::new(0),
            finish_drop: AtomicUsize::new(0),
        });
        let dyn_frame: Arc<dyn WindowFrameBackend> = mock.clone();
        assert_eq!(dyn_frame.main_window_visual_origin(), Some((10, 20)));

        let g1 = AtomicWindowTransitionGuard::enter(dyn_frame.clone(), 0, 0, 100, 100, true);
        assert!(g1.is_active());
        g1.finish_after_paint();
        assert_eq!(mock.finish_vsync.load(Ordering::Acquire), 1);
        assert_eq!(mock.finish_drop.load(Ordering::Acquire), 0);

        let g2 = AtomicWindowTransitionGuard::enter(dyn_frame, 0, 0, 100, 100, false);
        drop(g2);
        assert_eq!(mock.finish_drop.load(Ordering::Acquire), 1);
    }
}
