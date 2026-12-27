//! Pure-safe platform contract for external foreground focus capture/restoration, target elevation
//! verification, caret geometry queries, fullscreen detection, and auxiliary popup coordination.

use std::thread;
use std::time::{Duration, Instant};

use cbx_model::{
    ActiveAppInfo, ActiveWindowInfo, ForegroundWindowToken, HoverPopupPlacement,
    NativeWindowHandle, PlatformCapabilities, PlatformError, ScreenRect, WindowRole,
};

/// Default foreground verification timing budget before emitting synthetic paste keystrokes.
#[derive(Debug, Clone, Copy)]
pub struct FocusVerifyTiming {
    pub max_wait: Duration,
    pub poll_interval: Duration,
    pub settle_delay: Duration,
}

impl FocusVerifyTiming {
    pub const DEFAULT: Self = Self {
        max_wait: Duration::from_millis(180),
        poll_interval: Duration::from_millis(15),
        settle_delay: Duration::from_millis(25),
    };
}

/// Fullscreen query prepared by the platform on the caller thread.
pub enum PreparedFullscreenProbe {
    Ready(bool),
    Background {
        target: ForegroundWindowToken,
        query: Box<dyn FnOnce() -> bool + Send>,
    },
}

/// Platform backend contract for foreground application tracking and auxiliary popup windows.
pub trait WindowFocusBackend: Send + Sync {
    /// Queries metadata about the currently focused foreground desktop application.
    fn query_active_window_info(&self) -> ActiveWindowInfo {
        ActiveWindowInfo::default()
    }

    /// Queries only foreground application identity, avoiding window title access where available.
    fn query_active_app_info(&self) -> ActiveAppInfo {
        let info = self.query_active_window_info();
        ActiveAppInfo {
            app_name: info.app_name,
            app_id: info.app_id,
        }
    }

    /// Captures an opaque token representing the currently focused external OS window.
    fn capture_foreground_window(&self) -> Option<ForegroundWindowToken> {
        None
    }

    /// Restores keyboard input focus back to a previously captured OS window token.
    fn restore_foreground_window(
        &self,
        _token: ForegroundWindowToken,
    ) -> Result<(), PlatformError> {
        Err(PlatformError::Unsupported(
            "compositor forbids external window focus restoration".to_owned(),
        ))
    }

    /// Verifies whether `token` is genuinely the current OS foreground window prior to pasting.
    fn is_foreground_window(&self, _token: ForegroundWindowToken) -> bool {
        false
    }

    /// Evaluates whether the external application context represented by `anchor` still owns the
    /// active desktop session for passive-overlay lifetime tracking (tolerating same-process
    /// browser omnibox child popups, same root-owner windows, and transient OS IME candidate hosts).
    fn is_anchor_context_foreground(&self, anchor: ForegroundWindowToken) -> bool {
        self.is_foreground_window(anchor)
    }

    /// Returns `true` when `token` belongs to a higher-privilege (UAC-elevated) process.
    fn is_foreground_target_elevated(&self, _token: ForegroundWindowToken) -> bool {
        false
    }

    /// Immediately relinquishes any key-window or foreground activation held by ClipboardX's own
    /// windows prior to restoring focus and emitting synthetic paste keystrokes into an external target.
    fn relinquish_own_window_focus(&self) {}

    /// Returns `true` when the currently focused OS foreground window belongs to this process.
    fn is_own_process_foreground(&self) -> bool {
        false
    }

    /// Records the PID of a companion dual-process UI worker (or `None` when exited) so the thin
    /// resident daemon treats its spawned UI worker as part of ClipboardX during foreground focus,
    /// paste-target readiness, and fullscreen checks.
    fn set_companion_ui_pid(&self, _pid: Option<u32>) {}

    /// Lists deduplicated display/executable names of currently running desktop applications.
    fn list_running_desktop_apps(&self) -> Vec<String> {
        Vec::new()
    }

    /// Allows the UI to resolve native caret geometry on its background executor.
    fn supports_background_caret_query(&self) -> bool {
        false
    }

    /// Queries the foreground native text caret rectangle in physical screen pixels, if available.
    fn foreground_caret_screen_rect(&self) -> Option<ScreenRect> {
        None
    }

    /// Returns `true` when another process currently owns a fullscreen window.
    fn is_fullscreen_app_active(&self) -> bool {
        false
    }

    /// Captures any UI-thread state needed for fullscreen detection. Backends with potentially
    /// blocking probes can return a background job bound to the captured foreground target.
    fn prepare_fullscreen_probe(&self) -> PreparedFullscreenProbe {
        PreparedFullscreenProbe::Ready(self.is_fullscreen_app_active())
    }

    /// Deterministically binds an auxiliary popup handle (`HoverPreview`, `TrayMenu`,
    /// `ContextPopup`, or `ColorLoupe`) without `EnumWindows` or toolkit active-window guessing.
    fn bind_popup_window_role(&self, _role: WindowRole, _handle: NativeWindowHandle) {}

    /// Conditionally unbinds an auxiliary popup handle (matching `expected` when provided) and
    /// clears associated popup hit-test state only when the active handle was removed.
    fn unbind_popup_window_role(&self, _role: WindowRole, _expected: Option<NativeWindowHandle>) {}

    /// Configures and positions a transient popup window (e.g. tray menu) beside an anchor point.
    fn configure_transient_popup_window(
        &self,
        _phys_anchor_x: i32,
        _phys_anchor_y: i32,
        _phys_visual_w: i32,
        _phys_visual_h: i32,
        _phys_shadow_margin: i32,
    ) {
    }

    /// Positions the registered transient popup window at an exact physical visual origin,
    /// optionally promoting it to the foreground and excluding it from OS screen capture.
    /// Returns `true` when OS screen-capture exclusion is confirmed active for the popup.
    #[expect(
        clippy::too_many_arguments,
        reason = "exact transient popup placement specifies physical bounds, shadow margin, activation, and capture affinity"
    )]
    fn place_transient_popup_exact(
        &self,
        _phys_vis_x: i32,
        _phys_vis_y: i32,
        _phys_vis_w: i32,
        _phys_vis_h: i32,
        _phys_shadow_margin: i32,
        _activate: bool,
        _exclude_from_capture: bool,
    ) -> bool {
        false
    }

    /// Configures and positions the non-activating hover preview popup beside the main panel.
    /// Returns `true` if placed on the left, `false` if placed on the right.
    fn position_hover_preview_popup(&self, _placement: HoverPopupPlacement) -> bool {
        false
    }

    /// Hides the cached hover preview popup immediately without destroying its OS window.
    fn hide_hover_preview_popup(&self) {}

    /// Activates the visible hover preview popup in-place when this process is foreground.
    fn activate_hover_preview_popup(&self) {}

    /// Smoothly restores OS foreground focus from the hover preview popup back to the main panel.
    fn restore_main_window_focus_from_hover_preview(&self) {}

    /// Returns whether the OS cursor currently lies inside the main floating window bounds.
    fn is_cursor_over_main_window(&self) -> Option<bool> {
        None
    }

    /// Returns whether the OS cursor currently lies inside the interactive hover preview card.
    fn is_cursor_over_hover_preview(&self) -> Option<bool> {
        None
    }

    /// Returns whether the OS cursor currently lies inside the visible custom tray menu card.
    fn is_cursor_over_tray_menu(&self) -> Option<bool> {
        None
    }
}

/// Verifies that an already-restored target window genuinely holds foreground focus and is not
/// UAC-elevated before synthetic input is dispatched.
pub fn verify_foreground_active(
    focus: &dyn WindowFocusBackend,
    caps: &PlatformCapabilities,
    target: ForegroundWindowToken,
    timing: FocusVerifyTiming,
) -> Result<(), PlatformError> {
    if caps.foreground_window_capture {
        let deadline = Instant::now() + timing.max_wait;
        let mut active = focus.is_foreground_window(target);
        while !active && Instant::now() < deadline {
            if !timing.poll_interval.is_zero() {
                thread::sleep(timing.poll_interval);
            }
            active = focus.is_foreground_window(target);
        }
        if !active {
            return Err(PlatformError::Window(
                "target foreground window did not become active".to_owned(),
            ));
        }
        if !timing.settle_delay.is_zero() {
            thread::sleep(timing.settle_delay);
        }
        if !focus.is_foreground_window(target) {
            return Err(PlatformError::Window(
                "target foreground window changed before paste".to_owned(),
            ));
        }
    } else if !timing.settle_delay.is_zero() {
        thread::sleep(timing.settle_delay);
    }

    if focus.is_foreground_target_elevated(target) {
        return Err(PlatformError::ElevatedTargetBlocked);
    }
    Ok(())
}

/// Filters degenerate or whole-container caret rectangles so only genuine text insertion
/// carets are accepted.
pub fn is_valid_caret_size_pts(width_pts: f64, height_pts: f64) -> bool {
    width_pts.is_finite()
        && height_pts.is_finite()
        && height_pts > 0.0
        && height_pts <= 400.0
        && (0.0..=200.0).contains(&width_pts)
}

/// Filters compact/chat input-box frames (for Electron/Web/WeChat/Edit/RichEdit controls) so
/// form and compose boxes up to `360pt` tall are accepted while giant full-window editors are
/// rejected.
pub fn is_valid_input_box_size_pts(width_pts: f64, height_pts: f64) -> bool {
    width_pts.is_finite()
        && height_pts.is_finite()
        && width_pts > 0.0
        && width_pts <= 2000.0
        && (8.0..=360.0).contains(&height_pts)
}

/// Detects bogus `(0, 0)` thin caret origins emitted by frameworks when a selection range is
/// empty or unlayouted.
pub fn is_bogus_origin_caret_pts(x: f64, y: f64, w: f64) -> bool {
    x.abs() < 0.5 && y.abs() < 0.5 && w <= 2.0
}

fn is_valid_rect_pts(rect: (f64, f64, f64, f64)) -> bool {
    let (x, y, w, h) = rect;
    x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0
}

fn rects_near_pts(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64), tol: f64) -> bool {
    a.0 + a.2 >= b.0 - tol
        && a.0 <= b.0 + b.2 + tol
        && a.1 + a.3 >= b.1 - tol
        && a.1 <= b.1 + b.3 + tol
}

fn union_rect_pts(a: (f64, f64, f64, f64), b: (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
    let left = a.0.min(b.0);
    let top = a.1.min(b.1);
    let right = (a.0 + a.2).max(b.0 + b.2);
    let bottom = (a.1 + a.3).max(b.1 + b.3);
    (left, top, right - left, bottom - top)
}

/// Resolves the best input-box avoidance rectangle `(x, y, width, height)` in global top-left
/// logical points from an optional caret rect, the focused element's frame, and an optional
/// enclosing compact container frame (such as an `AXScrollArea` around a chat compose box).
///
/// - Rejects bogus `(0, 0)` thin caret origins unconditionally (even inside maximized web areas).
/// - Prefers a compact enclosing container so both 1-line text views inside taller compose boxes
///   and scrolled `> 360pt` text areas clipped inside compact containers avoid occluding the box.
/// - Preserves the exact caret rect inside large full-window editors (`height > 360pt`).
pub fn resolve_input_box_avoidance_rect_pts(
    caret: Option<(f64, f64, f64, f64)>,
    element: Option<(f64, f64, f64, f64)>,
    container: Option<(f64, f64, f64, f64)>,
) -> Option<(f64, f64, f64, f64)> {
    const TOL: f64 = 32.0;

    let valid_caret = caret.filter(|&(x, y, w, h)| {
        x.is_finite()
            && y.is_finite()
            && is_valid_caret_size_pts(w, h)
            && !is_bogus_origin_caret_pts(x, y, w)
    });
    let valid_elem = element.filter(|&r| is_valid_rect_pts(r));
    let compact_elem = valid_elem.filter(|&(_, _, w, h)| is_valid_input_box_size_pts(w, h));
    let compact_container =
        container.filter(|&r| is_valid_rect_pts(r) && is_valid_input_box_size_pts(r.2, r.3));

    let compact_box = match (compact_container, compact_elem) {
        (Some(cont), Some(el)) if rects_near_pts(el, cont, TOL) => {
            let merged = union_rect_pts(el, cont);
            if merged.3 <= 360.0 {
                Some(merged)
            } else {
                Some(cont)
            }
        }
        (Some(cont), _) => Some(cont),
        (None, compact) => compact,
    };

    match (valid_caret, compact_box) {
        (Some(c), Some(box_rect)) => {
            let near_box = rects_near_pts(c, box_rect, TOL);
            let near_elem = valid_elem.is_some_and(|el| rects_near_pts(c, el, TOL));
            if near_box || near_elem {
                Some(union_rect_pts(c, box_rect))
            } else {
                Some(box_rect)
            }
        }
        (Some(c), None) => match valid_elem {
            Some(el) if rects_near_pts(c, el, TOL) => Some(c),
            Some(_) => None,
            None => Some(c),
        },
        (None, compact) => compact,
    }
}

/// Restores focus to `target` and verifies foreground activation and elevation safety.
pub fn restore_and_verify_foreground(
    focus: &dyn WindowFocusBackend,
    caps: &PlatformCapabilities,
    target: ForegroundWindowToken,
    timing: FocusVerifyTiming,
) -> Result<(), PlatformError> {
    focus.restore_foreground_window(target)?;
    verify_foreground_active(focus, caps, target, timing)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    struct MockFocus {
        checks: Mutex<VecDeque<bool>>,
        elevated: bool,
    }

    impl WindowFocusBackend for MockFocus {
        fn restore_foreground_window(&self, _: ForegroundWindowToken) -> Result<(), PlatformError> {
            Ok(())
        }
        fn is_foreground_window(&self, _: ForegroundWindowToken) -> bool {
            self.checks
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front())
                .unwrap_or(false)
        }
        fn is_foreground_target_elevated(&self, _: ForegroundWindowToken) -> bool {
            self.elevated
        }
    }

    fn fast_timing() -> FocusVerifyTiming {
        FocusVerifyTiming {
            max_wait: Duration::from_millis(20),
            poll_interval: Duration::from_millis(1),
            settle_delay: Duration::from_millis(1),
        }
    }

    #[test]
    fn restore_and_verify_blocks_elevated_or_switched_windows() {
        let caps = PlatformCapabilities::windows_desktop();
        let ok_focus = MockFocus {
            checks: Mutex::new(VecDeque::from([false, true, true])),
            elevated: false,
        };
        assert!(
            restore_and_verify_foreground(
                &ok_focus,
                &caps,
                ForegroundWindowToken(1),
                fast_timing()
            )
            .is_ok()
        );

        let elevated_focus = MockFocus {
            checks: Mutex::new(VecDeque::from([true, true])),
            elevated: true,
        };
        assert_eq!(
            restore_and_verify_foreground(
                &elevated_focus,
                &caps,
                ForegroundWindowToken(2),
                fast_timing()
            ),
            Err(PlatformError::ElevatedTargetBlocked)
        );

        let switched_focus = MockFocus {
            checks: Mutex::new(VecDeque::from([true, false])),
            elevated: false,
        };
        assert!(matches!(
            restore_and_verify_foreground(
                &switched_focus,
                &caps,
                ForegroundWindowToken(3),
                fast_timing()
            ),
            Err(PlatformError::Window(_))
        ));
    }

    #[test]
    fn input_box_avoidance_handles_containers_bogus_origin_and_full_window_editors() {
        // Compact chat compose box: union caret + input bounds.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(
                Some((400.0, 720.0, 2.0, 20.0)),
                Some((380.0, 700.0, 700.0, 180.0)),
                None,
            ),
            Some((380.0, 700.0, 700.0, 180.0))
        );

        // 1-line text view inside a taller compact AXScrollArea avoids the entire scroll area.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(
                Some((410.0, 712.0, 2.0, 20.0)),
                Some((400.0, 708.0, 680.0, 28.0)),
                Some((390.0, 700.0, 700.0, 160.0)),
            ),
            Some((390.0, 700.0, 700.0, 160.0))
        );

        // Scrolled multi-line AXTextArea (>360pt) clipped inside compact AXScrollArea avoids container.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(
                Some((410.0, 780.0, 2.0, 20.0)),
                Some((400.0, 420.0, 680.0, 440.0)),
                Some((390.0, 680.0, 700.0, 180.0)),
            ),
            Some((390.0, 680.0, 700.0, 180.0))
        );

        // Bogus (0,0) thin caret inside maximized (0,0,1440,900) web area must be rejected.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(
                Some((0.0, 0.0, 1.0, 18.0)),
                Some((0.0, 0.0, 1440.0, 900.0)),
                None,
            ),
            None
        );

        // Full-window editor (>360pt) with real caret keeps exact caret rect.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(
                Some((500.0, 300.0, 2.0, 20.0)),
                Some((0.0, 40.0, 1440.0, 820.0)),
                None,
            ),
            Some((500.0, 300.0, 2.0, 20.0))
        );

        // Missing caret falls back to compact input element or container.
        assert_eq!(
            resolve_input_box_avoidance_rect_pts(None, Some((380.0, 700.0, 700.0, 120.0)), None,),
            Some((380.0, 700.0, 700.0, 120.0))
        );
    }
}
