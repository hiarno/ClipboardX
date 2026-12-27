//! macOS screen-recording permission probes (`CGPreflightScreenCaptureAccess` /
//! `CGRequestScreenCaptureAccess`), multi-display BGRA8888 framebuffer capture (preferring
//! ScreenCaptureKit `SCScreenshotManager` on macOS 14+ with `CGDisplayCreateImage` RAII fallback),
//! and `CGWindowListCopyWindowInfo` visible window rectangle enumeration.

use cbx_model::{ScreenRect, ScreenWindowRect};

use super::cocoa_display::CocoaMultiDisplaySpace;

/// macOS System Settings deep link opening Privacy & Security -> Screen & System Audio Recording.
pub(crate) const MACOS_SCREEN_CAPTURE_PREFS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";

/// Minimum logical width and height (in Cocoa points) required for a window to participate in
/// hover-snap targeting.
pub(crate) const MIN_SNAP_WINDOW_DIM_PTS: f64 = 16.0;
/// Outer transparent shadow margin around macOS pin-sticker windows (logical points).
pub(crate) const PIN_STICKER_SNAP_INSET_PTS: f64 = 10.0;

pub(crate) fn should_reuse_sck_cache(
    cached_display_ids: &[u32],
    active_display_ids: &[u32],
    cached_sticker_ids: &[u64],
    active_sticker_ids: &[u64],
    exclude_own_windows: bool,
    cached_has_own_app: bool,
) -> bool {
    (!exclude_own_windows || cached_has_own_app)
        && cached_display_ids == active_display_ids
        && cached_sticker_ids == active_sticker_ids
}

/// Selected native macOS screen-capture backend strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScreenCaptureStrategy {
    ScreenCaptureKit,
    CoreGraphicsFallback,
}

/// Selects ScreenCaptureKit `SCScreenshotManager` when available (macOS 14+), otherwise falls back
/// to CoreGraphics `CGDisplayCreateImage`.
pub(crate) const fn select_capture_strategy(sc_manager_available: bool) -> ScreenCaptureStrategy {
    if sc_manager_available {
        ScreenCaptureStrategy::ScreenCaptureKit
    } else {
        ScreenCaptureStrategy::CoreGraphicsFallback
    }
}

/// Per-display geometry target derived from `snapshot_display_space()` and CoreGraphics display IDs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct DisplayCaptureTarget {
    pub(crate) display_id: u32,
    pub(crate) bounds_phys: ScreenRect,
    pub(crate) logical_x: f32,
    pub(crate) logical_y: f32,
    pub(crate) logical_width: f32,
    pub(crate) logical_height: f32,
    pub(crate) scale_factor: f32,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
}

/// Raw CoreGraphics window-list dictionary entry extracted prior to filtering and coordinate mapping.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RawCgWindowInfo {
    pub(crate) window_id: u64,
    pub(crate) owner_pid: i32,
    pub(crate) layer: i32,
    /// Global top-left logical point bounds `(x, y, width, height)`.
    pub(crate) bounds_pts: (f64, f64, f64, f64),
    /// Non-sensitive owner application name (`kCGWindowOwnerName`), never the window title.
    pub(crate) owner_app: Option<String>,
}

/// Raw CoreGraphics display entry pairing a `CGDirectDisplayID` with its global top-left logical bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct RawCgDisplayBounds {
    pub(crate) display_id: u32,
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// Pairs CoreGraphics active display bounds with the stitched [`CocoaMultiDisplaySpace`] from
/// `snapshot_display_space()` so heterogeneous Retina (2x) and external (1x) displays preserve
/// exact physical bounds, logical sizes, and backing scale factors.
pub(crate) fn build_display_capture_targets(
    space: &CocoaMultiDisplaySpace,
    cg_displays: &[RawCgDisplayBounds],
) -> Vec<DisplayCaptureTarget> {
    let mut targets = Vec::with_capacity(cg_displays.len());
    for &RawCgDisplayBounds {
        display_id,
        x,
        y,
        width: w,
        height: h,
    } in cg_displays
    {
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            continue;
        }
        if w <= 1.0 || h <= 1.0 {
            continue;
        }
        let frame_pts = (
            x.round() as i32,
            y.round() as i32,
            (x + w).round() as i32,
            (y + h).round() as i32,
        );
        let bounds_phys = space.rect_pts_to_phys(frame_pts).unwrap_or(frame_pts);
        let phys_w = bounds_phys.2.saturating_sub(bounds_phys.0);
        let phys_h = bounds_phys.3.saturating_sub(bounds_phys.1);
        let (Ok(width_px), Ok(height_px)) = (u32::try_from(phys_w), u32::try_from(phys_h)) else {
            continue;
        };
        if width_px == 0 || height_px == 0 {
            continue;
        }
        let scale_raw = space.scale_for_point_pts(x + w * 0.5, y + h * 0.5);
        let scale_factor = if scale_raw.is_finite() && (0.5..=8.0).contains(&scale_raw) {
            scale_raw as f32
        } else {
            1.0
        };
        targets.push(DisplayCaptureTarget {
            display_id,
            bounds_phys,
            logical_x: x as f32,
            logical_y: y as f32,
            logical_width: w as f32,
            logical_height: h as f32,
            scale_factor,
            width_px,
            height_px,
        });
    }
    targets
}

/// Filters raw `CGWindowListCopyWindowInfo` entries (front-to-back order) and maps surviving
/// normal-layer windows through [`CocoaMultiDisplaySpace`] into stitched physical [`ScreenRect`]s.
///
/// Drops any entry with `layer != 0`, logical width or height under `16pt`, non-finite bounds,
/// or matching `own_pid` when `exclude_own_windows` is `true`.
pub(crate) fn filter_and_map_cg_windows(
    raw_windows: &[RawCgWindowInfo],
    space: &CocoaMultiDisplaySpace,
    own_pid: i32,
    exclude_own_windows: bool,
    included_own_window_ids: &[u64],
) -> Vec<ScreenWindowRect> {
    let mut out = Vec::new();
    let mut next_z: u32 = 0;

    for win in raw_windows {
        let is_included_sticker = own_pid > 0
            && win.owner_pid == own_pid
            && included_own_window_ids.contains(&win.window_id);
        if !is_included_sticker {
            if win.layer != 0 {
                continue;
            }
            if exclude_own_windows && own_pid > 0 && win.owner_pid == own_pid {
                continue;
            }
        }
        let (mut x, mut y, mut w, mut h) = win.bounds_pts;
        if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() {
            continue;
        }
        if is_included_sticker
            && w - 2.0 * PIN_STICKER_SNAP_INSET_PTS >= MIN_SNAP_WINDOW_DIM_PTS
            && h - 2.0 * PIN_STICKER_SNAP_INSET_PTS >= MIN_SNAP_WINDOW_DIM_PTS
        {
            x += PIN_STICKER_SNAP_INSET_PTS;
            y += PIN_STICKER_SNAP_INSET_PTS;
            w -= 2.0 * PIN_STICKER_SNAP_INSET_PTS;
            h -= 2.0 * PIN_STICKER_SNAP_INSET_PTS;
        }
        if w < MIN_SNAP_WINDOW_DIM_PTS || h < MIN_SNAP_WINDOW_DIM_PTS {
            continue;
        }
        let mapped = space.top_left_float_rect_to_phys(x, y, w, h).or_else(|| {
            let l = x.round() as i32;
            let t = y.round() as i32;
            let r = (x + w).round() as i32;
            let b = (y + h).round() as i32;
            (r > l && b > t).then_some((l, t, r, b))
        });
        let Some(bounds) = mapped else {
            continue;
        };
        if bounds.2 <= bounds.0 || bounds.3 <= bounds.1 {
            continue;
        }
        out.push(ScreenWindowRect {
            bounds,
            z_order: next_z,
            window_id: win.window_id,
            owner_app: win.owner_app.clone(),
        });
        next_z = next_z.saturating_add(1);
    }

    out
}

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::{c_char, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};
    use std::time::{Duration, Instant};

    use cbx_model::{CapturedDisplayFrame, ScreenWindowRect};

    use super::{
        DisplayCaptureTarget, RawCgDisplayBounds, RawCgWindowInfo, ScreenCaptureStrategy,
        build_display_capture_targets, filter_and_map_cg_windows, select_capture_strategy,
    };
    use crate::ffi::appkit;
    use crate::ffi::ax_cg::{
        CFArrayGetCount, CFArrayGetValueAtIndex, CFDictionaryGetValue, CFGetTypeID,
        CGDisplayBounds, CGWindowListCopyWindowInfo, CfGuard,
        K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS, K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY, cf_str,
        cfnumber_to_i32, cfstring_to_rust, cg_rect_make_with_dict,
    };
    use crate::ffi::objc::{
        AutoreleasePool, CgPoint, CgRect, CgSize, ObjcBool, cls, msg_bool1_ptr, msg_i32_0,
        msg_ptr0, msg_ptr1_ptr, msg_ptr1_usize, msg_ptr3_ptr, msg_usize0, msg_void0,
        msg_void1_bool, msg_void1_ptr, msg_void1_usize, sel,
    };

    const RTLD_LAZY: i32 = 0x1;
    const RTLD_LOCAL: i32 = 0x4;
    const MAX_ACTIVE_DISPLAYS: u32 = 32;
    const K_CG_NULL_WINDOW_ID: u32 = 0;
    const K_CF_NUMBER_SINT64_TYPE: isize = 4;
    const K_CG_BITMAP_ALPHA_INFO_MASK: u32 = 0x1F;
    const K_CG_BITMAP_BYTE_ORDER_MASK: u32 = 0x7000;
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST: u32 = 2;
    const K_CG_IMAGE_ALPHA_FIRST: u32 = 4;
    const K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST: u32 = 6;
    const K_CG_BITMAP_BYTE_ORDER_32_LITTLE: u32 = 2 << 12;
    const K_CV_PIXEL_FORMAT_TYPE_32_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;
    const SCK_COMPLETION_TIMEOUT: Duration = Duration::from_secs(4);
    const SCK_CONTENT_CACHE_TTL: Duration = Duration::from_secs(30);

    struct CachedSckContent {
        content: ObjcOwnedGuard,
        display_ids: Vec<u32>,
        pin_sticker_window_ids: Vec<u64>,
        has_own_app: bool,
        fetched_at: Instant,
    }

    static SCK_FRAMEWORK_LOADED: OnceLock<bool> = OnceLock::new();
    static SCK_CONTENT_CACHE: OnceLock<Mutex<Option<CachedSckContent>>> = OnceLock::new();

    #[cfg_attr(target_vendor = "apple", link(name = "System"))]
    unsafe extern "C" {
        static _NSConcreteStackBlock: *const c_void;
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
    }

    #[cfg_attr(target_vendor = "apple", link(name = "objc"))]
    unsafe extern "C" {
        fn objc_msgSend();
    }

    #[cfg_attr(
        target_vendor = "apple",
        link(name = "CoreFoundation", kind = "framework")
    )]
    unsafe extern "C" {
        fn CFNumberGetTypeID() -> usize;
        fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
        fn CFDataGetLength(the_data: *const c_void) -> isize;
        fn CFDataGetBytePtr(the_data: *const c_void) -> *const u8;
    }

    #[cfg_attr(
        target_vendor = "apple",
        link(name = "CoreGraphics", kind = "framework")
    )]
    unsafe extern "C" {
        static kCGColorSpaceSRGB: *const c_void;
        fn CGPreflightScreenCaptureAccess() -> bool;
        fn CGRequestScreenCaptureAccess() -> bool;
        fn CGGetActiveDisplayList(
            max_displays: u32,
            active_displays: *mut u32,
            display_count: *mut u32,
        ) -> i32;
        fn CGDisplayCreateImage(display: u32) -> *mut c_void;
        fn CGImageRetain(image: *mut c_void) -> *mut c_void;
        fn CGImageRelease(image: *mut c_void);
        fn CGImageGetWidth(image: *const c_void) -> usize;
        fn CGImageGetHeight(image: *const c_void) -> usize;
        fn CGImageGetBitsPerComponent(image: *const c_void) -> usize;
        fn CGImageGetBitsPerPixel(image: *const c_void) -> usize;
        fn CGImageGetBytesPerRow(image: *const c_void) -> usize;
        fn CGImageGetBitmapInfo(image: *const c_void) -> u32;
        fn CGImageGetColorSpace(image: *const c_void) -> *const c_void;
        fn CGImageGetDataProvider(image: *const c_void) -> *const c_void;
        fn CGDataProviderCopyData(provider: *const c_void) -> *const c_void;
        fn CGColorSpaceCopyName(space: *const c_void) -> *const c_void;
        fn CGColorSpaceCreateWithName(name: *const c_void) -> *mut c_void;
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        fn CGColorSpaceRelease(space: *mut c_void);
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: *const c_void,
            bitmap_info: u32,
        ) -> *mut c_void;
        fn CGContextDrawImage(context: *mut c_void, rect: CgRect, image: *const c_void);
        fn CGContextRelease(context: *mut c_void);
    }

    /// RAII ownership guard for an owned `CGImageRef`.
    pub(super) struct CgImageGuard(*mut c_void);

    // SAFETY: `CGImageRef` is immutable and safe to transfer across threads once retained.
    unsafe impl Send for CgImageGuard {}

    impl CgImageGuard {
        fn from_owned(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn retain(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() {
                return None;
            }
            // SAFETY: Increments the CoreGraphics reference count on a valid `CGImageRef`.
            Self::from_owned(unsafe { CGImageRetain(ptr) })
        }

        const fn as_ptr(&self) -> *const c_void {
            self.0.cast_const()
        }
    }

    impl Drop for CgImageGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the `CGImageRef` uniquely owned by this guard.
                unsafe {
                    CGImageRelease(self.0);
                }
                self.0 = null_mut();
            }
        }
    }

    /// RAII ownership guard for an owned `CGColorSpaceRef`.
    struct CgColorSpaceGuard(*mut c_void);

    impl CgColorSpaceGuard {
        fn from_owned(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        const fn as_ptr(&self) -> *const c_void {
            self.0.cast_const()
        }
    }

    impl Drop for CgColorSpaceGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the `CGColorSpaceRef` uniquely owned by this guard.
                unsafe {
                    CGColorSpaceRelease(self.0);
                }
                self.0 = null_mut();
            }
        }
    }

    /// RAII ownership guard for an owned `CGContextRef`.
    struct CgContextGuard(*mut c_void);

    impl CgContextGuard {
        fn from_owned(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        const fn as_mut_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for CgContextGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the `CGContextRef` uniquely owned by this guard.
                unsafe {
                    CGContextRelease(self.0);
                }
                self.0 = null_mut();
            }
        }
    }

    /// RAII ownership guard for a retained or `alloc/init`-owned Objective-C object (`id`).
    struct ObjcOwnedGuard(*mut c_void);

    // SAFETY: Used strictly to transfer immutable ScreenCaptureKit snapshot handles across the
    // completion handler thread boundary back to the waiting capture caller.
    unsafe impl Send for ObjcOwnedGuard {}

    impl ObjcOwnedGuard {
        fn from_owned(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }

        fn retain(ptr: *mut c_void) -> Option<Self> {
            if ptr.is_null() {
                return None;
            }
            // SAFETY: Sends `retain` to a live Objective-C object inside the callback scope.
            let retained = unsafe { msg_ptr0(ptr, sel(c"retain")) };
            Self::from_owned(retained)
        }

        const fn as_ptr(&self) -> *mut c_void {
            self.0
        }
    }

    impl Drop for ObjcOwnedGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Balances the `alloc/init` or `retain` owned by this guard.
                unsafe {
                    msg_void0(self.0, sel(c"release"));
                }
                self.0 = null_mut();
            }
        }
    }

    unsafe fn msg_u32_0(obj: *mut c_void, s: *mut c_void) -> u32 {
        if obj.is_null() {
            return 0;
        }
        // SAFETY: Exact non-variadic Objective-C message send returning `CGDirectDisplayID` (`u32`).
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32 =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller guarantees `obj` and `s` return `u32`.
        unsafe { f(obj, s) }
    }

    unsafe fn msg_void1_u32(obj: *mut c_void, s: *mut c_void, a1: u32) {
        if obj.is_null() {
            return;
        }
        // SAFETY: Exact non-variadic Objective-C message send `(OSType / u32) -> void`.
        let f: unsafe extern "C" fn(*mut c_void, *mut c_void, u32) =
            unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller guarantees `obj` and `s` accept one `u32`.
        unsafe { f(obj, s, a1) };
    }

    unsafe fn msg_get_shareable_content(
        cls_ptr: *mut c_void,
        exclude_desktop_windows: bool,
        on_screen_only: bool,
        block: *mut c_void,
    ) {
        type GetContentFn =
            unsafe extern "C" fn(*mut c_void, *mut c_void, ObjcBool, ObjcBool, *mut c_void);
        // SAFETY: Exact non-variadic signature for
        // `+[SCShareableContent getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:]`.
        let f: GetContentFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller verified `cls_ptr` is `SCShareableContent` and `block` is a valid ObjC block.
        unsafe {
            f(
                cls_ptr,
                sel(c"getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:"),
                ObjcBool::from_bool(exclude_desktop_windows),
                ObjcBool::from_bool(on_screen_only),
                block,
            );
        }
    }

    unsafe fn msg_capture_image_with_filter(
        cls_ptr: *mut c_void,
        filter: *mut c_void,
        config: *mut c_void,
        block: *mut c_void,
    ) {
        type CaptureImageFn =
            unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void);
        // SAFETY: Exact non-variadic signature for
        // `+[SCScreenshotManager captureImageWithFilter:configuration:completionHandler:]`.
        let f: CaptureImageFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller verified `cls_ptr` is `SCScreenshotManager` and arguments are valid.
        unsafe {
            f(
                cls_ptr,
                sel(c"captureImageWithFilter:configuration:completionHandler:"),
                filter,
                config,
                block,
            );
        }
    }

    struct CompletionSlot<T> {
        state: Mutex<(bool, Option<T>)>,
        cv: Condvar,
    }

    impl<T> CompletionSlot<T> {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                state: Mutex::new((false, None)),
                cv: Condvar::new(),
            })
        }

        fn complete(&self, value: Option<T>) {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.0 = true;
            guard.1 = value;
            self.cv.notify_all();
        }

        fn wait_timeout(&self, timeout: Duration) -> Option<T> {
            let mut guard = match self.state.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if !guard.0 {
                let (next_guard, _) = match self.cv.wait_timeout_while(guard, timeout, |s| !s.0) {
                    Ok(pair) => pair,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard = next_guard;
            }
            guard.1.take()
        }

        fn wait_until(&self, deadline: Instant) -> Option<T> {
            self.wait_timeout(deadline.saturating_duration_since(Instant::now()))
        }
    }

    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
        copy_helper: unsafe extern "C" fn(*mut c_void, *const c_void),
        dispose_helper: unsafe extern "C" fn(*mut c_void),
    }

    #[repr(C)]
    struct CompletionBlock<T> {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: unsafe extern "C" fn(*mut Self, *mut c_void, *mut c_void),
        descriptor: *const BlockDescriptor,
        slot: *const CompletionSlot<T>,
    }

    unsafe extern "C" fn copy_block_slot<T>(dst: *mut c_void, src: *const c_void) {
        // SAFETY: `Block_copy` passes pointers to source and destination `CompletionBlock<T>`.
        unsafe {
            let src_block = &*src.cast::<CompletionBlock<T>>();
            let dst_block = &mut *dst.cast::<CompletionBlock<T>>();
            dst_block.slot = src_block.slot;
            if !dst_block.slot.is_null() {
                Arc::increment_strong_count(dst_block.slot);
            }
        }
    }

    unsafe extern "C" fn dispose_block_slot<T>(src: *mut c_void) {
        // SAFETY: `Block_release` calls `dispose_helper` once for each copied block owning a strong Arc.
        unsafe {
            let block = &mut *src.cast::<CompletionBlock<T>>();
            if !block.slot.is_null() {
                let ptr = block.slot;
                block.slot = null();
                Arc::decrement_strong_count(ptr);
            }
        }
    }

    unsafe extern "C" fn invoke_shareable_content_block(
        block: *mut CompletionBlock<ObjcOwnedGuard>,
        content: *mut c_void,
        error: *mut c_void,
    ) {
        // SAFETY: Invoked by ScreenCaptureKit with a valid `CompletionBlock` and nullable ObjC args.
        unsafe {
            let slot_ptr = (*block).slot;
            if slot_ptr.is_null() {
                return;
            }
            let value = if error.is_null() && !content.is_null() {
                ObjcOwnedGuard::retain(content)
            } else {
                None
            };
            (*slot_ptr).complete(value);
        }
    }

    unsafe extern "C" fn invoke_screenshot_image_block(
        block: *mut CompletionBlock<CgImageGuard>,
        image: *mut c_void,
        error: *mut c_void,
    ) {
        // SAFETY: Invoked by ScreenCaptureKit with a valid `CompletionBlock` and nullable `CGImageRef`.
        unsafe {
            let slot_ptr = (*block).slot;
            if slot_ptr.is_null() {
                return;
            }
            let value = if error.is_null() && !image.is_null() {
                CgImageGuard::retain(image)
            } else {
                None
            };
            (*slot_ptr).complete(value);
        }
    }

    static SHAREABLE_CONTENT_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<CompletionBlock<ObjcOwnedGuard>>(),
        copy_helper: copy_block_slot::<ObjcOwnedGuard>,
        dispose_helper: dispose_block_slot::<ObjcOwnedGuard>,
    };

    static SCREENSHOT_IMAGE_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<CompletionBlock<CgImageGuard>>(),
        copy_helper: copy_block_slot::<CgImageGuard>,
        dispose_helper: dispose_block_slot::<CgImageGuard>,
    };

    fn ensure_screen_capture_kit_loaded() -> bool {
        *SCK_FRAMEWORK_LOADED.get_or_init(|| {
            // SAFETY: Dynamically loads macOS ScreenCaptureKit framework if present (macOS 12.3+);
            // returns null cleanly on older systems without aborting process startup.
            let handle = unsafe {
                dlopen(
                    c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit"
                        .as_ptr(),
                    RTLD_LAZY | RTLD_LOCAL,
                )
            };
            !handle.is_null()
        })
    }

    fn is_sc_screenshot_manager_available() -> bool {
        if !ensure_screen_capture_kit_loaded() {
            return false;
        }
        // SAFETY: Probes Objective-C classes and class-method selectors after loading ScreenCaptureKit.
        unsafe {
            let mgr = cls(c"SCScreenshotManager");
            let content = cls(c"SCShareableContent");
            let filter = cls(c"SCContentFilter");
            let config = cls(c"SCStreamConfiguration");
            if mgr.is_null() || content.is_null() || filter.is_null() || config.is_null() {
                return false;
            }
            msg_bool1_ptr(
                mgr,
                sel(c"respondsToSelector:"),
                sel(c"captureImageWithFilter:configuration:completionHandler:"),
            ) && msg_bool1_ptr(
                content,
                sel(c"respondsToSelector:"),
                sel(c"getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:"),
            )
        }
    }

    pub(super) fn preflight_screen_capture_access() -> bool {
        // SAFETY: `CGPreflightScreenCaptureAccess` is a read-only macOS CoreGraphics permission probe.
        unsafe { CGPreflightScreenCaptureAccess() }
    }

    pub(super) fn request_screen_capture_access() -> bool {
        // SAFETY: `CGRequestScreenCaptureAccess` registers the app in macOS TCC Screen Recording
        // and displays the native system prompt when first requested.
        let granted = unsafe { CGRequestScreenCaptureAccess() };
        if !granted {
            let mut cmd = std::process::Command::new("/usr/bin/open");
            cmd.arg(super::MACOS_SCREEN_CAPTURE_PREFS_URL);
            let _ = cbx_platform_shared::spawn_detached_shell_command(&mut cmd);
        }
        granted
    }

    fn cg_image_is_srgb(image: &CgImageGuard) -> bool {
        // SAFETY: Queries the borrowed `CGColorSpaceRef` and copies its name into an owned
        // `CFStringRef` released via `CfGuard`. Returns `false` for Display P3 / unknown spaces
        // so `cg_image_to_bgra8888` color-matches into sRGB through CoreGraphics.
        unsafe {
            let cs = CGImageGetColorSpace(image.as_ptr());
            if cs.is_null() {
                return false;
            }
            let Some(name_cf) = CfGuard::from_owned(CGColorSpaceCopyName(cs).cast_mut()) else {
                return false;
            };
            cfstring_to_rust(name_cf.as_ptr()).as_deref() == Some("kCGColorSpaceSRGB")
        }
    }

    /// Fast-path direct row copy from a native 32-bit `BGRA8888` sRGB `CGImageRef` via
    /// `CGDataProviderCopyData`, avoiding `CGBitmapContextCreate` zero-fill and CPU redraw.
    fn try_direct_cg_image_bgra8888(
        image: &CgImageGuard,
        width: usize,
        height: usize,
        row_bytes: usize,
    ) -> Option<Vec<u8>> {
        if !cg_image_is_srgb(image) {
            return None;
        }
        // SAFETY: Read-only CoreGraphics queries on a live `CGImageRef`.
        let (src_w, src_h, bpc, bpp, src_bpr, bitmap_info, provider) = unsafe {
            let ptr = image.as_ptr();
            (
                CGImageGetWidth(ptr),
                CGImageGetHeight(ptr),
                CGImageGetBitsPerComponent(ptr),
                CGImageGetBitsPerPixel(ptr),
                CGImageGetBytesPerRow(ptr),
                CGImageGetBitmapInfo(ptr),
                CGImageGetDataProvider(ptr),
            )
        };
        if src_w != width || src_h != height || bpc != 8 || bpp != 32 || src_bpr < row_bytes {
            return None;
        }
        if (bitmap_info & K_CG_BITMAP_BYTE_ORDER_MASK) != K_CG_BITMAP_BYTE_ORDER_32_LITTLE {
            return None;
        }
        let alpha_info = bitmap_info & K_CG_BITMAP_ALPHA_INFO_MASK;
        let force_opaque = match alpha_info {
            K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST | K_CG_IMAGE_ALPHA_FIRST => false,
            K_CG_IMAGE_ALPHA_NONE_SKIP_FIRST => true,
            _ => return None,
        };
        if provider.is_null() {
            return None;
        }
        // SAFETY: `CGDataProviderCopyData` returns an owned `CFDataRef` released by `CfGuard`.
        let data_guard = unsafe { CfGuard::from_owned(CGDataProviderCopyData(provider)) }?;
        // SAFETY: Queries byte length and pointer on a live `CFDataRef`.
        let (len, ptr) = unsafe {
            (
                CFDataGetLength(data_guard.as_ptr()),
                CFDataGetBytePtr(data_guard.as_ptr()),
            )
        };
        if ptr.is_null() || len <= 0 {
            return None;
        }
        let needed = src_bpr
            .checked_mul(height.saturating_sub(1))?
            .checked_add(row_bytes)?;
        let len_usize = usize::try_from(len).ok()?;
        if len_usize < needed {
            return None;
        }
        // SAFETY: `ptr` points to `len_usize >= needed` immutable bytes owned by `data_guard`.
        let src = unsafe { std::slice::from_raw_parts(ptr, len_usize) };
        let total_bytes = row_bytes.checked_mul(height)?;
        let mut out = if src_bpr == row_bytes {
            src[..total_bytes].to_vec()
        } else {
            let mut buf = Vec::with_capacity(total_bytes);
            for y in 0..height {
                let start = y * src_bpr;
                buf.extend_from_slice(&src[start..start + row_bytes]);
            }
            buf
        };
        if force_opaque {
            let (pixels, _) = out.as_chunks_mut::<4>();
            for px in pixels {
                px[3] = 0xFF;
            }
        }
        Some(out)
    }

    /// Converts a `CGImageRef` into tightly packed top-down 32-bit `BGRA8888` (`[B, G, R, A]`)
    /// bytes with exact physical pixel dimensions `(width_px, height_px)`.
    pub(super) fn cg_image_to_bgra8888(
        image: &CgImageGuard,
        width_px: u32,
        height_px: u32,
    ) -> Option<Vec<u8>> {
        let width = usize::try_from(width_px).ok()?;
        let height = usize::try_from(height_px).ok()?;
        if width == 0 || height == 0 {
            return None;
        }
        let row_bytes = width.checked_mul(4)?;
        if let Some(direct) = try_direct_cg_image_bgra8888(image, width, height, row_bytes) {
            return Some(direct);
        }

        // SAFETY: Queries dimensions of a live `CGImageRef`.
        let (src_w, src_h) = unsafe {
            (
                CGImageGetWidth(image.as_ptr()),
                CGImageGetHeight(image.as_ptr()),
            )
        };
        if src_w == 0 || src_h == 0 {
            return None;
        }
        let total_bytes = row_bytes.checked_mul(height)?;
        let mut bgra_buf = vec![0u8; total_bytes];

        // SAFETY: Prefers an explicit sRGB target `CGColorSpaceRef` so wide-gamut Display P3
        // frames convert accurately into sRGB before encoding untagged PNGs.
        let color_space = CgColorSpaceGuard::from_owned(unsafe {
            let srgb = if !kCGColorSpaceSRGB.is_null() {
                CGColorSpaceCreateWithName(kCGColorSpaceSRGB)
            } else {
                null_mut()
            };
            if !srgb.is_null() {
                srgb
            } else {
                CGColorSpaceCreateDeviceRGB()
            }
        })?;
        let bitmap_info = K_CG_BITMAP_BYTE_ORDER_32_LITTLE | K_CG_IMAGE_ALPHA_PREMULTIPLIED_FIRST;

        // SAFETY: `bgra_buf` provides `total_bytes` writable bytes and outlives `ctx`, which is
        // dropped before `bgra_buf` is returned.
        let ctx = CgContextGuard::from_owned(unsafe {
            CGBitmapContextCreate(
                bgra_buf.as_mut_ptr().cast::<c_void>(),
                width,
                height,
                8,
                row_bytes,
                color_space.as_ptr(),
                bitmap_info,
            )
        })?;

        let dst_rect = CgRect {
            origin: CgPoint { x: 0.0, y: 0.0 },
            size: CgSize {
                width: width as f64,
                height: height as f64,
            },
        };
        // SAFETY: Draws the live `CGImageRef` upright into the top-down `BGRA8888` bitmap context.
        unsafe {
            CGContextDrawImage(ctx.as_mut_ptr(), dst_rect, image.as_ptr());
        }
        drop(ctx);
        Some(bgra_buf)
    }

    fn fetch_shareable_content() -> Option<ObjcOwnedGuard> {
        let slot = CompletionSlot::<ObjcOwnedGuard>::new();
        let slot_raw = Arc::into_raw(Arc::clone(&slot));
        let mut block = CompletionBlock {
            isa: (&raw const _NSConcreteStackBlock).cast::<c_void>(),
            flags: BLOCK_HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: invoke_shareable_content_block,
            descriptor: &raw const SHAREABLE_CONTENT_DESCRIPTOR,
            slot: slot_raw,
        };
        // SAFETY: Invokes `SCShareableContent` async lookup; ScreenCaptureKit copies `block`
        // (incrementing the `Arc` refcount) and invokes it on an internal queue.
        unsafe {
            let content_cls = cls(c"SCShareableContent");
            if content_cls.is_null() {
                Arc::decrement_strong_count(slot_raw);
                return None;
            }
            msg_get_shareable_content(content_cls, false, true, (&raw mut block).cast::<c_void>());
        }
        // SAFETY: Drops the stack block's own strong reference; any heap copy made by
        // ScreenCaptureKit retains its own strong count until `dispose_block_slot` runs.
        unsafe {
            Arc::decrement_strong_count(slot_raw);
        }
        slot.wait_timeout(SCK_COMPLETION_TIMEOUT)
    }

    fn sck_content_cache() -> &'static Mutex<Option<CachedSckContent>> {
        SCK_CONTENT_CACHE.get_or_init(|| Mutex::new(None))
    }

    fn invalidate_sck_content_cache() {
        let mut guard = match sck_content_cache().lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        *guard = None;
    }

    fn sck_content_contains_pid(content: &ObjcOwnedGuard, target_pid: i32) -> bool {
        if target_pid <= 0 {
            return false;
        }
        // SAFETY: Scans `SCShareableContent.applications` for a matching `processID`.
        unsafe {
            let apps = msg_ptr0(content.as_ptr(), sel(c"applications"));
            if apps.is_null() {
                return false;
            }
            let count = msg_usize0(apps, sel(c"count"));
            let obj_at = sel(c"objectAtIndex:");
            let pid_sel = sel(c"processID");
            for i in 0..count {
                let app = msg_ptr1_usize(apps, obj_at, i);
                if !app.is_null() && msg_i32_0(app, pid_sel) == target_pid {
                    return true;
                }
            }
            false
        }
    }

    fn fetch_shareable_content_cached(
        active_display_ids: &[u32],
        pin_sticker_ids: &[u64],
        own_pid: i32,
        exclude_own_windows: bool,
    ) -> (Option<ObjcOwnedGuard>, bool) {
        {
            let guard = match sck_content_cache().lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            if let Some(ref cached) = *guard
                && cached.fetched_at.elapsed() < SCK_CONTENT_CACHE_TTL
                && super::should_reuse_sck_cache(
                    &cached.display_ids,
                    active_display_ids,
                    &cached.pin_sticker_window_ids,
                    pin_sticker_ids,
                    exclude_own_windows,
                    cached.has_own_app,
                )
                && let Some(retained) = ObjcOwnedGuard::retain(cached.content.as_ptr())
            {
                return (Some(retained), true);
            }
        }

        let Some(fresh) = fetch_shareable_content() else {
            return (None, false);
        };
        let has_own_app = sck_content_contains_pid(&fresh, own_pid);
        let all_stickers_present = pin_sticker_ids.is_empty()
            || collect_sck_excepting_windows(&fresh, pin_sticker_ids).1 == pin_sticker_ids.len();
        let can_cache_own_app = !exclude_own_windows || own_pid <= 0 || has_own_app;
        if all_stickers_present
            && can_cache_own_app
            && let Some(for_cache) = ObjcOwnedGuard::retain(fresh.as_ptr())
        {
            let mut guard = match sck_content_cache().lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            *guard = Some(CachedSckContent {
                content: for_cache,
                display_ids: active_display_ids.to_vec(),
                pin_sticker_window_ids: pin_sticker_ids.to_vec(),
                has_own_app,
                fetched_at: Instant::now(),
            });
        }
        (Some(fresh), false)
    }

    fn collect_sck_excepting_windows(
        content: &ObjcOwnedGuard,
        pin_sticker_ids: &[u64],
    ) -> (*mut c_void, usize) {
        // SAFETY: Reads `SCShareableContent.windows` and builds an autoreleased `NSMutableArray`
        // of matching `SCWindow` objects for `SCContentFilter`.
        unsafe {
            let out = msg_ptr0(cls(c"NSMutableArray"), sel(c"array"));
            if pin_sticker_ids.is_empty() || out.is_null() {
                return (out, 0);
            }
            let windows = msg_ptr0(content.as_ptr(), sel(c"windows"));
            if windows.is_null() {
                return (out, 0);
            }
            let count = msg_usize0(windows, sel(c"count"));
            let obj_at = sel(c"objectAtIndex:");
            let wid_sel = sel(c"windowID");
            let add_sel = sel(c"addObject:");
            let mut matched = 0usize;
            for i in 0..count {
                let win = msg_ptr1_usize(windows, obj_at, i);
                if !win.is_null() && pin_sticker_ids.contains(&u64::from(msg_u32_0(win, wid_sel))) {
                    msg_void1_ptr(out, add_sel, win);
                    matched += 1;
                }
            }
            (out, matched)
        }
    }

    fn start_capture_display_with_sck(
        content: &ObjcOwnedGuard,
        target: &DisplayCaptureTarget,
        excluded_apps: *mut c_void,
        empty_windows: *mut c_void,
    ) -> Option<Arc<CompletionSlot<CgImageGuard>>> {
        let _pool = AutoreleasePool::new();
        // SAFETY: Reads `SCShareableContent.displays`, matches `displayID`, creates an
        // `SCContentFilter` and `SCStreamConfiguration` owned by `ObjcOwnedGuard`, and invokes
        // `+[SCScreenshotManager captureImageWithFilter:configuration:completionHandler:]`.
        let (filter, config) = unsafe {
            let displays = msg_ptr0(content.as_ptr(), sel(c"displays"));
            if displays.is_null() {
                return None;
            }
            let count = msg_usize0(displays, sel(c"count"));
            let obj_at = sel(c"objectAtIndex:");
            let display_id_sel = sel(c"displayID");
            let mut matched_display = null_mut();
            for i in 0..count {
                let d = msg_ptr1_usize(displays, obj_at, i);
                if !d.is_null() && msg_u32_0(d, display_id_sel) == target.display_id {
                    matched_display = d;
                    break;
                }
            }
            if matched_display.is_null() {
                return None;
            }

            let filter_alloc = msg_ptr0(cls(c"SCContentFilter"), sel(c"alloc"));
            let filter_raw = msg_ptr3_ptr(
                filter_alloc,
                sel(c"initWithDisplay:excludingApplications:exceptingWindows:"),
                matched_display,
                excluded_apps,
                empty_windows,
            );
            let filter = ObjcOwnedGuard::from_owned(filter_raw)?;

            let cfg_alloc = msg_ptr0(cls(c"SCStreamConfiguration"), sel(c"alloc"));
            let cfg_raw = msg_ptr0(cfg_alloc, sel(c"init"));
            let config = ObjcOwnedGuard::from_owned(cfg_raw)?;
            msg_void1_usize(config.as_ptr(), sel(c"setWidth:"), target.width_px as usize);
            msg_void1_usize(
                config.as_ptr(),
                sel(c"setHeight:"),
                target.height_px as usize,
            );
            msg_void1_u32(
                config.as_ptr(),
                sel(c"setPixelFormat:"),
                K_CV_PIXEL_FORMAT_TYPE_32_BGRA,
            );
            msg_void1_bool(config.as_ptr(), sel(c"setShowsCursor:"), false);
            (filter, config)
        };

        let slot = CompletionSlot::<CgImageGuard>::new();
        let slot_raw = Arc::into_raw(Arc::clone(&slot));
        let mut block = CompletionBlock {
            isa: (&raw const _NSConcreteStackBlock).cast::<c_void>(),
            flags: BLOCK_HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: invoke_screenshot_image_block,
            descriptor: &raw const SCREENSHOT_IMAGE_DESCRIPTOR,
            slot: slot_raw,
        };
        // SAFETY: Invokes `SCScreenshotManager` with live `filter`, `config`, and completion block.
        unsafe {
            let mgr_cls = cls(c"SCScreenshotManager");
            if mgr_cls.is_null() {
                Arc::decrement_strong_count(slot_raw);
                return None;
            }
            msg_capture_image_with_filter(
                mgr_cls,
                filter.as_ptr(),
                config.as_ptr(),
                (&raw mut block).cast::<c_void>(),
            );
        }
        // SAFETY: Balances `Arc::into_raw` for the stack block frame.
        unsafe {
            Arc::decrement_strong_count(slot_raw);
        }
        Some(slot)
    }

    fn capture_display_with_cg_fallback(display_id: u32) -> Option<CgImageGuard> {
        // SAFETY: `CGDisplayCreateImage` returns an owned `CGImageRef` released by `CgImageGuard`.
        CgImageGuard::from_owned(unsafe { CGDisplayCreateImage(display_id) })
    }

    fn query_active_cg_displays() -> Vec<RawCgDisplayBounds> {
        let mut ids = [0u32; MAX_ACTIVE_DISPLAYS as usize];
        let mut count: u32 = 0;
        // SAFETY: `CGGetActiveDisplayList` writes up to `MAX_ACTIVE_DISPLAYS` active display IDs
        // into `ids` and stores the actual count in `count`.
        let status =
            unsafe { CGGetActiveDisplayList(MAX_ACTIVE_DISPLAYS, ids.as_mut_ptr(), &mut count) };
        if status != 0 || count == 0 {
            return Vec::new();
        }
        let n = (count as usize).min(ids.len());
        let mut out = Vec::with_capacity(n);
        for &display_id in &ids[..n] {
            // SAFETY: `CGDisplayBounds` is a read-only CoreGraphics query for an active display ID.
            let rect = unsafe { CGDisplayBounds(display_id) };
            out.push(RawCgDisplayBounds {
                display_id,
                x: rect.origin.x,
                y: rect.origin.y,
                width: rect.size.width,
                height: rect.size.height,
            });
        }
        out
    }

    pub(super) fn capture_all_displays(exclude_own_windows: bool) -> Vec<CapturedDisplayFrame> {
        let _pool = AutoreleasePool::new();
        let (_, space) = appkit::snapshot_display_space();
        let cg_displays = query_active_cg_displays();
        let targets = build_display_capture_targets(&space, &cg_displays);
        if targets.is_empty() {
            return Vec::new();
        }

        let own_pid = i32::try_from(std::process::id()).unwrap_or(0);
        let strategy = select_capture_strategy(is_sc_screenshot_manager_available());
        let active_display_ids: Vec<u32> = targets.iter().map(|t| t.display_id).collect();
        let pin_sticker_ids = appkit::visible_pin_sticker_window_ids();
        let (sck_content, used_cached_sck) = if strategy == ScreenCaptureStrategy::ScreenCaptureKit
        {
            fetch_shareable_content_cached(
                &active_display_ids,
                &pin_sticker_ids,
                own_pid,
                exclude_own_windows,
            )
        } else {
            (None, false)
        };
        // SAFETY: Builds autoreleased `NSArray` instances for `SCContentFilter` exclusions when
        // ScreenCaptureKit content is available, excepting visible pin stickers.
        let (excluded_apps, excepting_windows) = unsafe {
            let empty = msg_ptr0(cls(c"NSArray"), sel(c"array"));
            let mut excluded = empty;
            let mut excepting = empty;
            if exclude_own_windows
                && own_pid > 0
                && let Some(ref content) = sck_content
            {
                excepting = collect_sck_excepting_windows(content, &pin_sticker_ids).0;
                if excepting.is_null() {
                    excepting = empty;
                }
                let apps = msg_ptr0(content.as_ptr(), sel(c"applications"));
                if !apps.is_null() {
                    let count = msg_usize0(apps, sel(c"count"));
                    let obj_at = sel(c"objectAtIndex:");
                    let pid_sel = sel(c"processID");
                    for i in 0..count {
                        let app = msg_ptr1_usize(apps, obj_at, i);
                        if !app.is_null() && msg_i32_0(app, pid_sel) == own_pid {
                            let arr = msg_ptr1_ptr(
                                cls(c"NSArray"),
                                sel(c"arrayWithObject:"),
                                app.cast_const(),
                            );
                            if !arr.is_null() {
                                excluded = arr;
                            }
                            break;
                        }
                    }
                }
            }
            (excluded, excepting)
        };

        // Launch ScreenCaptureKit requests for every display concurrently so multi-monitor
        // captures overlap on `screencapturekitd` instead of serializing XPC roundtrips.
        let deadline = Instant::now() + SCK_COMPLETION_TIMEOUT;
        let pending_slots: Vec<Option<Arc<CompletionSlot<CgImageGuard>>>> = targets
            .iter()
            .map(|target| {
                sck_content.as_ref().and_then(|content| {
                    start_capture_display_with_sck(
                        content,
                        target,
                        excluded_apps,
                        excepting_windows,
                    )
                })
            })
            .collect();

        // Resolve every slot before synchronous fallbacks can delay observation of other results.
        let sck_images: Vec<_> = pending_slots
            .into_iter()
            .map(|slot| slot.and_then(|s| s.wait_until(deadline)))
            .collect();
        let target_count = targets.len();
        let mut sck_succeeded = 0usize;
        let captured_images: Vec<(DisplayCaptureTarget, CgImageGuard)> = targets
            .into_iter()
            .zip(sck_images)
            .filter_map(|(target, image)| {
                let image = match image {
                    Some(img) => {
                        sck_succeeded += 1;
                        img
                    }
                    None => capture_display_with_cg_fallback(target.display_id)?,
                };
                Some((target, image))
            })
            .collect();
        if used_cached_sck && sck_succeeded < target_count {
            invalidate_sck_content_cache();
        }

        if captured_images.len() <= 1 {
            return captured_images
                .into_iter()
                .filter_map(|(target, image)| build_captured_frame(target, &image))
                .collect();
        }

        std::thread::scope(|scope| {
            let handles: Vec<_> = captured_images
                .into_iter()
                .map(|(target, image)| scope.spawn(move || build_captured_frame(target, &image)))
                .collect();
            handles
                .into_iter()
                .filter_map(|h| h.join().ok().flatten())
                .collect()
        })
    }

    fn build_captured_frame(
        target: DisplayCaptureTarget,
        image: &CgImageGuard,
    ) -> Option<CapturedDisplayFrame> {
        let bgra_bytes = cg_image_to_bgra8888(image, target.width_px, target.height_px)?;
        let frame = CapturedDisplayFrame {
            display_id: target.display_id,
            bounds: target.bounds_phys,
            logical_x: target.logical_x,
            logical_y: target.logical_y,
            logical_width: target.logical_width,
            logical_height: target.logical_height,
            scale_factor: target.scale_factor,
            width_px: target.width_px,
            height_px: target.height_px,
            bgra_bytes,
        };
        frame.is_valid().then_some(frame)
    }

    fn cfnumber_to_u64(cf: *const c_void) -> Option<u64> {
        if cf.is_null() {
            return None;
        }
        // SAFETY: Verifies `cf` has `CFNumber` type ID before extracting a 64-bit signed integer.
        unsafe {
            if CFGetTypeID(cf) != CFNumberGetTypeID() {
                return None;
            }
            let mut out: i64 = 0;
            if CFNumberGetValue(
                cf,
                K_CF_NUMBER_SINT64_TYPE,
                (&mut out as *mut i64).cast::<c_void>(),
            ) != 0
            {
                u64::try_from(out).ok()
            } else {
                None
            }
        }
    }

    fn collect_fast_cg_windows(
        exclude_own_windows: bool,
    ) -> (
        super::CocoaMultiDisplaySpace,
        Vec<ScreenWindowRect>,
        Vec<i32>,
    ) {
        let (_, space) = appkit::snapshot_display_space();
        let (
            Some(key_number),
            Some(key_pid),
            Some(key_layer),
            Some(key_bounds),
            Some(key_owner_name),
        ) = (
            cf_str("kCGWindowNumber"),
            cf_str("kCGWindowOwnerPID"),
            cf_str("kCGWindowLayer"),
            cf_str("kCGWindowBounds"),
            cf_str("kCGWindowOwnerName"),
        )
        else {
            return (space, Vec::new(), Vec::new());
        };

        let opts =
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS;
        let mut raw_windows = Vec::new();

        // SAFETY: `CGWindowListCopyWindowInfo` returns an owned `CFArrayRef` of `CFDictionaryRef`s
        // wrapped in `CfGuard`; dictionary values follow the Get Rule while `list_guard` is alive.
        unsafe {
            let raw_list = CGWindowListCopyWindowInfo(opts, K_CG_NULL_WINDOW_ID);
            let Some(list_guard) = CfGuard::from_owned(raw_list) else {
                return (space, Vec::new(), Vec::new());
            };
            let count = CFArrayGetCount(list_guard.as_ptr());
            for idx in 0..count {
                let dict = CFArrayGetValueAtIndex(list_guard.as_ptr(), idx);
                if dict.is_null() {
                    continue;
                }
                let layer =
                    cfnumber_to_i32(CFDictionaryGetValue(dict, key_layer.as_ptr())).unwrap_or(-1);
                let owner_pid =
                    cfnumber_to_i32(CFDictionaryGetValue(dict, key_pid.as_ptr())).unwrap_or(0);
                let window_id =
                    cfnumber_to_u64(CFDictionaryGetValue(dict, key_number.as_ptr())).unwrap_or(0);
                let bounds_dict = CFDictionaryGetValue(dict, key_bounds.as_ptr());
                if bounds_dict.is_null() {
                    continue;
                }
                let mut cg_rect = CgRect::default();
                if !cg_rect_make_with_dict(bounds_dict, &mut cg_rect) {
                    continue;
                }
                let owner_app =
                    cfstring_to_rust(CFDictionaryGetValue(dict, key_owner_name.as_ptr()));
                raw_windows.push(RawCgWindowInfo {
                    window_id,
                    owner_pid,
                    layer,
                    bounds_pts: (
                        cg_rect.origin.x,
                        cg_rect.origin.y,
                        cg_rect.size.width,
                        cg_rect.size.height,
                    ),
                    owner_app,
                });
            }
        }

        let own_pid = i32::try_from(std::process::id()).unwrap_or(0);
        let pin_sticker_ids = appkit::visible_pin_sticker_window_ids();
        let windows = filter_and_map_cg_windows(
            &raw_windows,
            &space,
            own_pid,
            exclude_own_windows,
            &pin_sticker_ids,
        );
        // Never query AX IPC against our own PID from the worker thread while main thread joins.
        let window_pids: Vec<i32> = windows
            .iter()
            .map(|w| {
                raw_windows
                    .iter()
                    .find(|raw| raw.window_id == w.window_id)
                    .map_or(0, |raw| {
                        if own_pid > 0 && raw.owner_pid == own_pid {
                            0
                        } else {
                            raw.owner_pid
                        }
                    })
            })
            .collect();
        (space, windows, window_pids)
    }

    pub(super) fn fast_visible_window_rects(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
        collect_fast_cg_windows(exclude_own_windows).1
    }

    pub(super) fn visible_window_rects(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
        let (space, windows, window_pids) = collect_fast_cg_windows(exclude_own_windows);
        let elements_by_window = crate::ffi::ax_ui_snap::collect_ax_ui_element_rects_for_windows(
            &windows,
            &window_pids,
            &space,
        );
        crate::ffi::ax_ui_snap::merge_window_and_ui_element_rects(&windows, &elements_by_window)
    }

    #[cfg(test)]
    mod tests {
        use super::{CompletionSlot, Duration, Instant};

        #[test]
        fn expired_burst_keeps_completed_later_slots_without_restarting_waits() {
            let slots = [
                CompletionSlot::new(),
                CompletionSlot::new(),
                CompletionSlot::new(),
            ];
            slots[2].complete(Some(42));
            let deadline = Instant::now() - Duration::from_secs(1);
            let started = Instant::now();
            let results: Vec<_> = slots.iter().map(|slot| slot.wait_until(deadline)).collect();
            assert_eq!(results, [None, None, Some(42)]);
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn preflight_screen_capture_access() -> bool {
    native::preflight_screen_capture_access()
}

#[cfg(target_os = "macos")]
pub(crate) fn request_screen_capture_access() -> bool {
    native::request_screen_capture_access()
}

#[cfg(target_os = "macos")]
pub(crate) fn capture_all_displays(
    exclude_own_windows: bool,
) -> Vec<cbx_model::CapturedDisplayFrame> {
    native::capture_all_displays(exclude_own_windows)
}

#[cfg(target_os = "macos")]
pub(crate) fn fast_visible_window_rects(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
    native::fast_visible_window_rects(exclude_own_windows)
}

#[cfg(target_os = "macos")]
pub(crate) fn visible_window_rects(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
    native::visible_window_rects(exclude_own_windows)
}

#[cfg(test)]
#[path = "screen_capture_tests.rs"]
mod tests;
