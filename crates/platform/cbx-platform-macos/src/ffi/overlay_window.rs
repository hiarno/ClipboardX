//! macOS AppKit `NSWindow` / `NSPanel` FFI helpers for fullscreen borderless screenshot overlay
//! windows, pointer click-through (`setIgnoresMouseEvents:`), and handle-addressed visual move
//! and visibility toggling.

use cbx_model::ScreenRect;

use super::cocoa_display::{CocoaMultiDisplaySpace, top_left_to_cocoa_origin};

/// `NSWindowStyleMaskNonactivatingPanel` (`1 << 7`): preserved when stripping titlebar/border bits
/// from an `NSPanel` screenshot overlay while keeping standard `NSWindow`s pure borderless (`0`).
pub(crate) const NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL: usize = 1 << 7;

/// `NSScreenSaverWindowLevel` (`1000`): floats strictly above the macOS menu bar (`24`),
/// status bar (`25`), Dock (`20`), and pop-up menus (`101`).
pub(crate) const NS_SCREEN_SAVER_WINDOW_LEVEL: isize = 1000;

/// `NSWindowAnimationBehaviorNone` (`2`): disables AppKit open/close/resize animations.
pub(crate) const NS_WINDOW_ANIMATION_BEHAVIOR_NONE: isize = 2;

/// `NSWindowCollectionBehaviorCanJoinAllSpaces` (`1 << 0`).
const NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES: usize = 1 << 0;
/// `NSWindowCollectionBehaviorStationary` (`1 << 4`).
const NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY: usize = 1 << 4;
/// `NSWindowCollectionBehaviorIgnoresCycle` (`1 << 6`).
const NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE: usize = 1 << 6;
/// `NSWindowCollectionBehaviorFullScreenAuxiliary` (`1 << 8`).
const NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY: usize = 1 << 8;

/// Collection behavior placing a screenshot overlay across all Spaces and above full-screen apps.
pub(crate) const SCREENSHOT_OVERLAY_COLLECTION_BEHAVIOR: usize =
    NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
        | NS_WINDOW_COLLECTION_BEHAVIOR_STATIONARY
        | NS_WINDOW_COLLECTION_BEHAVIOR_IGNORES_CYCLE
        | NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY;

/// Computes the borderless style mask for a screenshot overlay window, stripping titled/resizable
/// chrome while preserving `NSWindowStyleMaskNonactivatingPanel` when already set.
pub(crate) const fn screenshot_overlay_style_mask(current_style_mask: usize) -> usize {
    current_style_mask & NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
}

/// Strips `Titled`, `Closable`, `Miniaturizable`, and `Resizable` bits from a borderless
/// floating `NSPanel` style mask while retaining `NonactivatingPanel`.
pub(crate) const fn borderless_panel_style_mask(current_style_mask: usize) -> usize {
    current_style_mask & NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
}

/// Converts a physical display rectangle `(left, top, right, bottom)` into the exact AppKit Cocoa
/// bottom-left frame `(x, y, width, height)` in logical points.
pub(crate) fn compute_overlay_cocoa_frame(
    primary_h: f64,
    space: &CocoaMultiDisplaySpace,
    phys_bounds: ScreenRect,
) -> Option<(f64, f64, f64, f64)> {
    let (l, t, r, b) = phys_bounds;
    if r <= l || b <= t || !primary_h.is_finite() {
        return None;
    }
    let w = r.saturating_sub(l);
    let h = b.saturating_sub(t);
    if let Some((cx, cy, cw, ch)) = space.rect_phys_to_cocoa_frame(primary_h, l, t, w, h)
        && cx.is_finite()
        && cy.is_finite()
        && cw.is_finite()
        && ch.is_finite()
        && cw > 0.0
        && ch > 0.0
    {
        return Some((cx, cy, cw, ch));
    }
    let (cx, cy) = top_left_to_cocoa_origin(primary_h, l, t, h);
    Some((cx, cy, f64::from(w), f64::from(h)))
}

/// Converts a target top-left physical origin `(phys_x, phys_y)` into the Cocoa bottom-left
/// window frame origin `(cocoa_x, cocoa_y)` preserving `window_height_pts`.
pub(crate) fn compute_moved_cocoa_origin(
    primary_h: f64,
    space: &CocoaMultiDisplaySpace,
    phys_x: i32,
    phys_y: i32,
    window_height_pts: f64,
) -> Option<(f64, f64)> {
    if !primary_h.is_finite() || !window_height_pts.is_finite() || window_height_pts < 0.0 {
        return None;
    }
    let (pt_x, pt_y) = space
        .point_phys_to_pts(phys_x, phys_y)
        .unwrap_or((f64::from(phys_x), f64::from(phys_y)));
    if !pt_x.is_finite() || !pt_y.is_finite() {
        return None;
    }
    let cocoa_y = primary_h - (pt_y + window_height_pts);
    Some((pt_x, cocoa_y))
}

/// Converts a global top-left logical point origin `(logical_x, logical_y)` into the Cocoa
/// bottom-left window frame origin `(cocoa_x, cocoa_y)` preserving `window_height_pts`.
pub(crate) fn compute_logical_cocoa_origin(
    primary_h: f64,
    logical_x: f32,
    logical_y: f32,
    window_height_pts: f64,
) -> Option<(f64, f64)> {
    if !primary_h.is_finite()
        || !logical_x.is_finite()
        || !logical_y.is_finite()
        || !window_height_pts.is_finite()
        || window_height_pts < 0.0
    {
        return None;
    }
    Some((
        f64::from(logical_x),
        primary_h - (f64::from(logical_y) + window_height_pts),
    ))
}

/// Applies a logical top-left delta `(dx_pts, dy_pts)` directly to a Cocoa bottom-left window
/// frame origin `(cocoa_x, cocoa_y)` (flipping the Y sign for AppKit's upward axis).
pub(crate) fn compute_nudged_cocoa_origin(
    cocoa_x: f64,
    cocoa_y: f64,
    dx_pts: f32,
    dy_pts: f32,
) -> Option<(f64, f64)> {
    if !cocoa_x.is_finite() || !cocoa_y.is_finite() || !dx_pts.is_finite() || !dy_pts.is_finite() {
        return None;
    }
    Some((cocoa_x + f64::from(dx_pts), cocoa_y - f64::from(dy_pts)))
}

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use cbx_model::{NativeWindowHandle, ScreenRect, WindowRole};

    use super::{
        NS_SCREEN_SAVER_WINDOW_LEVEL, NS_WINDOW_ANIMATION_BEHAVIOR_NONE,
        SCREENSHOT_OVERLAY_COLLECTION_BEHAVIOR, compute_logical_cocoa_origin,
        compute_moved_cocoa_origin, compute_overlay_cocoa_frame, screenshot_overlay_style_mask,
    };
    use crate::ffi::appkit::{
        apply_transparent_custom_shadow_chrome, bind_role_handle, cursor_screen_pos_phys,
        dispatch_main_async, display_window_content_layers_sync,
        ensure_accessory_activation_policy, flush_ca_transaction, order_panel_front_and_make_key,
        relinquish_all_own_key_windows, resolve_live_nswindow_from_handle,
        restore_window_first_responder_from_handle, set_window_becomes_key_only_if_needed,
        shared_application, snapshot_display_space,
    };
    use crate::ffi::objc::{
        AutoreleasePool, CgPoint, CgRect, CgSize, cls, msg_bool0, msg_rect0, msg_usize0,
        msg_void_set_frame, msg_void0, msg_void1_bool, msg_void1_isize, msg_void1_point,
        msg_void1_ptr, msg_void1_usize, sel,
    };

    struct ConfigureOverlayTask {
        handle: NativeWindowHandle,
        phys_bounds: ScreenRect,
    }

    struct MoveWindowTask {
        handle: NativeWindowHandle,
        phys_x: i32,
        phys_y: i32,
    }

    struct MoveWindowLogicalTask {
        handle: NativeWindowHandle,
        logical_x: f32,
        logical_y: f32,
    }

    struct FocusOverlayTask {
        handle: NativeWindowHandle,
    }

    struct NudgeWindowTask {
        handle: NativeWindowHandle,
        dx_pts: f32,
        dy_pts: f32,
    }

    struct SetWindowVisibleTask {
        handle: NativeWindowHandle,
        visible: bool,
    }

    struct StripChromeTask {
        handle: NativeWindowHandle,
    }

    fn point_in_rect(pt: (i32, i32), rect: ScreenRect) -> bool {
        pt.0 >= rect.0 && pt.0 < rect.2 && pt.1 >= rect.1 && pt.1 < rect.3
    }

    unsafe extern "C" fn apply_configure_overlay_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `configure_screenshot_overlay_window`.
        let task = unsafe { Box::from_raw(ctx.cast::<ConfigureOverlayTask>()) };
        let (primary_h, space) = snapshot_display_space();
        let Some((cx, cy, cw, ch)) =
            compute_overlay_cocoa_frame(primary_h, &space, task.phys_bounds)
        else {
            return;
        };
        let target_frame = CgRect {
            origin: CgPoint { x: cx, y: cy },
            size: CgSize {
                width: cw,
                height: ch,
            },
        };
        let cursor_on_this_display = cursor_screen_pos_phys()
            .map(|pt| point_in_rect(pt, task.phys_bounds))
            .unwrap_or(task.phys_bounds.0 == 0 && task.phys_bounds.1 == 0);

        // SAFETY: Runs asynchronously on the main GCD queue outside any GPUI `App` borrow so
        // synchronous AppKit `windowDidResize`/`windowDidMove` delegate callbacks never hit
        // `RefCell already borrowed`. Validates `handle` against live `[NSApp windows]`.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            bind_role_handle(WindowRole::ScreenshotOverlay, task.handle);
            ensure_accessory_activation_policy();
            msg_void1_isize(
                win,
                sel(c"setAnimationBehavior:"),
                NS_WINDOW_ANIMATION_BEHAVIOR_NONE,
            );
            let cur_style = msg_usize0(win, sel(c"styleMask"));
            msg_void1_usize(
                win,
                sel(c"setStyleMask:"),
                screenshot_overlay_style_mask(cur_style),
            );
            apply_transparent_custom_shadow_chrome(win);
            msg_void1_isize(win, sel(c"setLevel:"), NS_SCREEN_SAVER_WINDOW_LEVEL);
            msg_void1_usize(
                win,
                sel(c"setCollectionBehavior:"),
                SCREENSHOT_OVERLAY_COLLECTION_BEHAVIOR,
            );
            msg_void1_bool(win, sel(c"setHidesOnDeactivate:"), false);
            msg_void1_bool(win, sel(c"setMovable:"), false);
            msg_void1_bool(win, sel(c"setMovableByWindowBackground:"), false);
            msg_void1_bool(win, sel(c"setIgnoresMouseEvents:"), false);
            msg_void1_bool(win, sel(c"setAcceptsMouseMovedEvents:"), true);
            set_window_becomes_key_only_if_needed(win, false);

            let ca_tx = cls(c"CATransaction");
            if !ca_tx.is_null() {
                msg_void0(ca_tx, sel(c"begin"));
                msg_void1_bool(ca_tx, sel(c"setDisableActions:"), true);
            }
            msg_void_set_frame(win, target_frame, false, false);
            // Synchronously render GPUI's frozen display frame into CAMetalLayer before ordering
            // front so WindowServer reveals a completed borderless surface with zero flash.
            display_window_content_layers_sync(win);
            if cursor_on_this_display {
                let app = shared_application();
                if !app.is_null() {
                    msg_void1_bool(app, sel(c"activateIgnoringOtherApps:"), true);
                }
                order_panel_front_and_make_key(win);
            } else {
                msg_void0(win, sel(c"orderFrontRegardless"));
            }
            // `setStyleMask:` resets AppKit's responder chain; restore GPUIView as firstResponder
            // so keyboard events and NSTextInputClient (text annotation + IME) work immediately.
            restore_window_first_responder_from_handle(win, task.handle);
            if !ca_tx.is_null() {
                msg_void0(ca_tx, sel(c"commit"));
            }
            flush_ca_transaction();
        }
    }

    unsafe extern "C" fn apply_move_window_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `move_window_visual_to`.
        let task = unsafe { Box::from_raw(ctx.cast::<MoveWindowTask>()) };
        let (primary_h, space) = snapshot_display_space();
        // SAFETY: Runs asynchronously on the main GCD queue outside any GPUI `App` borrow so
        // AppKit `windowDidMove` delegate callbacks never hit `RefCell already borrowed`.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            let frame = msg_rect0(win, sel(c"frame"));
            let Some((cocoa_x, cocoa_y)) = compute_moved_cocoa_origin(
                primary_h,
                &space,
                task.phys_x,
                task.phys_y,
                frame.size.height,
            ) else {
                return;
            };
            msg_void1_point(
                win,
                sel(c"setFrameOrigin:"),
                CgPoint {
                    x: cocoa_x,
                    y: cocoa_y,
                },
            );
        }
    }

    pub(super) fn configure_screenshot_overlay_window(
        handle: NativeWindowHandle,
        phys_bounds: ScreenRect,
    ) {
        let boxed = Box::new(ConfigureOverlayTask {
            handle,
            phys_bounds,
        });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_configure_overlay_trampoline,
        );
    }

    unsafe extern "C" fn apply_focus_overlay_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `focus_screenshot_overlay_window`.
        let task = unsafe { Box::from_raw(ctx.cast::<FocusOverlayTask>()) };
        // SAFETY: Runs on the main GCD queue outside GPUI `App` borrows; validates live window.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            if !msg_bool0(win, sel(c"isKeyWindow")) {
                order_panel_front_and_make_key(win);
                restore_window_first_responder_from_handle(win, task.handle);
            }
        }
    }

    pub(super) fn focus_screenshot_overlay_window(handle: NativeWindowHandle) {
        let boxed = Box::new(FocusOverlayTask { handle });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_focus_overlay_trampoline,
        );
    }

    unsafe extern "C" fn apply_relinquish_overlay_focus_trampoline(_ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        relinquish_all_own_key_windows();
    }

    pub(super) fn relinquish_screenshot_overlay_focus() {
        dispatch_main_async(null_mut(), apply_relinquish_overlay_focus_trampoline);
    }

    unsafe extern "C" fn apply_move_window_logical_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `move_window_logical_origin_to`.
        let task = unsafe { Box::from_raw(ctx.cast::<MoveWindowLogicalTask>()) };
        position_logical_window(task.handle, task.logical_x, task.logical_y, false);
    }

    fn position_logical_window(handle: NativeWindowHandle, x: f32, y: f32, reveal: bool) -> bool {
        let _pool = AutoreleasePool::new();
        let (primary_h, _) = snapshot_display_space();
        // SAFETY: Runs on the main GCD queue outside GPUI App borrows and resolves a live window.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(handle) else {
                return false;
            };
            let frame = msg_rect0(win, sel(c"frame"));
            let Some((x, y)) = compute_logical_cocoa_origin(primary_h, x, y, frame.size.height)
            else {
                return false;
            };
            msg_void1_point(win, sel(c"setFrameOrigin:"), CgPoint { x, y });
            if reveal {
                msg_void1_isize(
                    win,
                    sel(c"setAnimationBehavior:"),
                    NS_WINDOW_ANIMATION_BEHAVIOR_NONE,
                );
                display_window_content_layers_sync(win);
                order_panel_front_and_make_key(win);
                flush_ca_transaction();
            }
        }
        true
    }

    pub(super) fn show_positioned_sticker(handle: NativeWindowHandle, x: f32, y: f32) -> bool {
        crate::ffi::appkit::run_on_main_thread_sync(move || {
            position_logical_window(handle, x, y, true)
        })
    }

    pub(super) fn move_window_logical_origin_to(
        handle: NativeWindowHandle,
        logical_x: f32,
        logical_y: f32,
    ) -> bool {
        let boxed = Box::new(MoveWindowLogicalTask {
            handle,
            logical_x,
            logical_y,
        });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_move_window_logical_trampoline,
        );
        true
    }

    pub(super) fn set_window_click_through(handle: NativeWindowHandle, enabled: bool) -> bool {
        let _pool = AutoreleasePool::new();
        // SAFETY: Resolves `handle` against live `[NSApp windows]` and toggles mouse pass-through.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(handle) else {
                return false;
            };
            msg_void1_bool(win, sel(c"setIgnoresMouseEvents:"), enabled);
            true
        }
    }

    pub(super) fn move_window_visual_to(
        handle: NativeWindowHandle,
        phys_x: i32,
        phys_y: i32,
    ) -> bool {
        let boxed = Box::new(MoveWindowTask {
            handle,
            phys_x,
            phys_y,
        });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_move_window_trampoline,
        );
        true
    }

    unsafe extern "C" fn apply_nudge_window_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `nudge_window_by_logical_delta`.
        let task = unsafe { Box::from_raw(ctx.cast::<NudgeWindowTask>()) };
        // SAFETY: Runs asynchronously on the main GCD queue outside any GPUI `App` borrow so
        // AppKit `windowDidMove` delegate callbacks never hit `RefCell already borrowed`.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            let frame = msg_rect0(win, sel(c"frame"));
            let Some((next_x, next_y)) = super::compute_nudged_cocoa_origin(
                frame.origin.x,
                frame.origin.y,
                task.dx_pts,
                task.dy_pts,
            ) else {
                return;
            };
            msg_void1_point(
                win,
                sel(c"setFrameOrigin:"),
                CgPoint {
                    x: next_x,
                    y: next_y,
                },
            );
        }
    }

    pub(super) fn nudge_window_by_logical_delta(
        handle: NativeWindowHandle,
        dx_pts: f32,
        dy_pts: f32,
    ) -> bool {
        let boxed = Box::new(NudgeWindowTask {
            handle,
            dx_pts,
            dy_pts,
        });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_nudge_window_trampoline,
        );
        true
    }

    unsafe extern "C" fn apply_set_window_visible_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `set_window_visible`.
        let task = unsafe { Box::from_raw(ctx.cast::<SetWindowVisibleTask>()) };
        // SAFETY: Runs asynchronously on the main GCD queue outside any GPUI `App` borrow so
        // AppKit visibility callbacks never re-enter a borrowed `App` cell.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            crate::ffi::appkit::set_pin_sticker_window_visible(win as usize, task.visible);
            ensure_accessory_activation_policy();
            if task.visible {
                msg_void0(win, sel(c"orderFrontRegardless"));
            } else {
                msg_void1_ptr(win, sel(c"orderOut:"), null_mut());
                ensure_accessory_activation_policy();
            }
        }
    }

    pub(super) fn set_window_visible(handle: NativeWindowHandle, visible: bool) -> bool {
        let boxed = Box::new(SetWindowVisibleTask { handle, visible });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_set_window_visible_trampoline,
        );
        true
    }

    unsafe extern "C" fn apply_strip_borderless_panel_chrome_trampoline(ctx: *mut c_void) {
        let _pool = AutoreleasePool::new();
        // SAFETY: `ctx` was allocated via `Box::into_raw` in `dispatch_strip_borderless_panel_chrome`.
        let task = unsafe { Box::from_raw(ctx.cast::<StripChromeTask>()) };
        // SAFETY: Runs on the main GCD queue outside GPUI borrows; re-resolves a live NSWindow.
        unsafe {
            let Some(win) = resolve_live_nswindow_from_handle(task.handle) else {
                return;
            };
            let cur_style = msg_usize0(win, sel(c"styleMask"));
            let next_style = super::borderless_panel_style_mask(cur_style);
            if next_style != cur_style {
                msg_void1_usize(win, sel(c"setStyleMask:"), next_style);
                apply_transparent_custom_shadow_chrome(win);
                restore_window_first_responder_from_handle(win, task.handle);
            }
        }
    }

    pub(super) fn dispatch_strip_borderless_panel_chrome(
        _win: *mut c_void,
        handle: NativeWindowHandle,
    ) {
        let boxed = Box::new(StripChromeTask { handle });
        dispatch_main_async(
            Box::into_raw(boxed).cast::<c_void>(),
            apply_strip_borderless_panel_chrome_trampoline,
        );
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn dispatch_strip_borderless_panel_chrome(
    win: *mut std::ffi::c_void,
    handle: cbx_model::NativeWindowHandle,
) {
    native::dispatch_strip_borderless_panel_chrome(win, handle);
}

#[cfg(target_os = "macos")]
pub(crate) fn configure_screenshot_overlay_window(
    handle: cbx_model::NativeWindowHandle,
    phys_bounds: ScreenRect,
) {
    native::configure_screenshot_overlay_window(handle, phys_bounds);
}

#[cfg(target_os = "macos")]
pub(crate) fn focus_screenshot_overlay_window(handle: cbx_model::NativeWindowHandle) {
    native::focus_screenshot_overlay_window(handle);
}

#[cfg(target_os = "macos")]
pub(crate) fn relinquish_screenshot_overlay_focus() {
    native::relinquish_screenshot_overlay_focus();
}

#[cfg(target_os = "macos")]
pub(crate) fn show_positioned_sticker(
    handle: cbx_model::NativeWindowHandle,
    x: f32,
    y: f32,
) -> bool {
    native::show_positioned_sticker(handle, x, y)
}

#[cfg(target_os = "macos")]
pub(crate) fn move_window_logical_origin_to(
    handle: cbx_model::NativeWindowHandle,
    logical_x: f32,
    logical_y: f32,
) -> bool {
    native::move_window_logical_origin_to(handle, logical_x, logical_y)
}

#[cfg(target_os = "macos")]
pub(crate) fn set_window_click_through(
    handle: cbx_model::NativeWindowHandle,
    enabled: bool,
) -> bool {
    native::set_window_click_through(handle, enabled)
}

#[cfg(target_os = "macos")]
pub(crate) fn move_window_visual_to(
    handle: cbx_model::NativeWindowHandle,
    phys_x: i32,
    phys_y: i32,
) -> bool {
    native::move_window_visual_to(handle, phys_x, phys_y)
}

#[cfg(target_os = "macos")]
pub(crate) fn nudge_window_by_logical_delta(
    handle: cbx_model::NativeWindowHandle,
    dx_pts: f32,
    dy_pts: f32,
) -> bool {
    native::nudge_window_by_logical_delta(handle, dx_pts, dy_pts)
}

#[cfg(target_os = "macos")]
pub(crate) fn set_window_visible(handle: cbx_model::NativeWindowHandle, visible: bool) -> bool {
    native::set_window_visible(handle, visible)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ffi::cocoa_display::CocoaScreenMetrics;

    fn make_heterogeneous_space() -> (f64, CocoaMultiDisplaySpace) {
        let primary_h = 900.0;
        let primary = CocoaScreenMetrics::from_cocoa_frames(
            primary_h,
            (0.0, 0.0, 1440.0, 900.0),
            (0.0, 55.0, 1440.0, 820.0),
            2.0,
        );
        let external = CocoaScreenMetrics::from_cocoa_frames(
            primary_h,
            (1440.0, 0.0, 1920.0, 1080.0),
            (1440.0, 0.0, 1920.0, 1055.0),
            1.0,
        );
        (primary_h, CocoaMultiDisplaySpace::new(&[primary, external]))
    }

    #[test]
    fn overlay_style_mask_level_and_collection_behavior_enforce_fullscreen_borderless_contract() {
        assert_eq!(screenshot_overlay_style_mask(0), 0);
        // Titled (1) | Closable (2) | Miniaturizable (4) | Resizable (8) => stripped to 0
        assert_eq!(screenshot_overlay_style_mask(1 | 2 | 4 | 8), 0);
        // Nonactivating panel bit is preserved while titled/resizable bits are stripped
        assert_eq!(
            screenshot_overlay_style_mask(1 | 8 | NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL),
            NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
        );
        assert_eq!(
            borderless_panel_style_mask(0x8081),
            NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
        );
        assert_eq!(
            borderless_panel_style_mask(0x8089),
            NS_WINDOW_STYLE_MASK_NONACTIVATING_PANEL
        );

        // Strictly above menu bar (24), status bar (25), Dock (20), and popups (101)
        const {
            assert!(NS_SCREEN_SAVER_WINDOW_LEVEL > 101);
            assert!(NS_WINDOW_ANIMATION_BEHAVIOR_NONE == 2);
            assert!(
                SCREENSHOT_OVERLAY_COLLECTION_BEHAVIOR
                    & NS_WINDOW_COLLECTION_BEHAVIOR_CAN_JOIN_ALL_SPACES
                    != 0
            );
            assert!(
                SCREENSHOT_OVERLAY_COLLECTION_BEHAVIOR
                    & NS_WINDOW_COLLECTION_BEHAVIOR_FULL_SCREEN_AUXILIARY
                    != 0
            );
        }
    }

    #[test]
    fn overlay_cocoa_frame_and_move_origin_map_heterogeneous_retina_and_external_displays() {
        let (primary_h, space) = make_heterogeneous_space();

        // Primary 2x Retina display full physical bounds (0, 0, 2880, 1800) -> Cocoa (0, 0, 1440, 900)
        assert_eq!(
            compute_overlay_cocoa_frame(primary_h, &space, (0, 0, 2880, 1800)),
            Some((0.0, 0.0, 1440.0, 900.0))
        );
        // External 1x display full physical bounds (2880, -360, 4800, 720) -> Cocoa (1440, 0, 1920, 1080)
        assert_eq!(
            compute_overlay_cocoa_frame(primary_h, &space, (2880, -360, 4800, 720)),
            Some((1440.0, 0.0, 1920.0, 1080.0))
        );
        // Empty / inverted bounds rejected
        assert_eq!(
            compute_overlay_cocoa_frame(primary_h, &space, (100, 100, 100, 200)),
            None
        );

        // Moving a 300pt-tall sticker to physical (200, 100) on 2x Retina -> top-left (100, 50) -> cocoa_y = 900 - 350 = 550
        assert_eq!(
            compute_moved_cocoa_origin(primary_h, &space, 200, 100, 300.0),
            Some((100.0, 550.0))
        );
        // Moving a 200pt-tall sticker to physical (3080, 20) on 1x external -> top-left (1640, 200) -> cocoa_y = 900 - 400 = 500
        assert_eq!(
            compute_moved_cocoa_origin(primary_h, &space, 3080, 20, 200.0),
            Some((1640.0, 500.0))
        );
    }

    #[test]
    fn compute_logical_cocoa_origin_avoids_cross_dpi_seam_jump() {
        // Primary 2x (0..1440, h=900) + right external 1x bottom-aligned (1440..3360, top=-180).
        // Pinning near the external left edge yields outer origin (1432.0, 270.0) after -10pt
        // shadow margin, which crosses x=1440 in logical space; direct logical mapping keeps Y exact.
        assert_eq!(
            compute_logical_cocoa_origin(900.0, 1432.0, 270.0, 200.0),
            Some((1432.0, 430.0))
        );
        assert_eq!(
            compute_logical_cocoa_origin(900.0, f32::NAN, 0.0, 200.0),
            None
        );
        assert_eq!(compute_logical_cocoa_origin(900.0, 0.0, 0.0, -1.0), None);
    }

    #[test]
    fn compute_nudged_cocoa_origin_applies_logical_delta_with_flipped_y() {
        assert_eq!(
            compute_nudged_cocoa_origin(1640.0, 500.0, 10.0, -1.0),
            Some((1650.0, 501.0))
        );
        assert_eq!(
            compute_nudged_cocoa_origin(100.0, 200.0, -5.0, 12.0),
            Some((95.0, 188.0))
        );
        assert_eq!(compute_nudged_cocoa_origin(f64::NAN, 0.0, 1.0, 0.0), None);
    }
}
