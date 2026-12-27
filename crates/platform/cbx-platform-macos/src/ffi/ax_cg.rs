//! CoreFoundation RAII ownership (`CfGuard`), ApplicationServices Accessibility (`AXUIElement`),
//! and CoreGraphics display, window-list, input-state, and synthetic keyboard event FFI bindings.

use std::ffi::{CStr, CString, c_char, c_void};
use std::ptr::null;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU16, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use cbx_model::PlatformError;
use cbx_platform_shared::MACOS_VK_ANSI_V;

use super::appkit;
use super::objc::{CgPoint, CgRect, CgSize};

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_EVENT_SUPPRESSION_STATE_SUPPRESSION_INTERVAL: u32 = 0;
const K_CG_EVENT_SUPPRESSION_STATE_REMOTE_MOUSE_DRAG: u32 = 1;
const K_CG_EVENT_SOURCE_STATE_PRIVATE: i32 = -1;
const K_UC_KEY_ACTION_DOWN: u16 = 0;
const K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK: u32 = 1 << 0;
const K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY: isize = 4;
const KEYCODE_CACHE_UNSET: u16 = u16::MAX;
const SYNTHETIC_KEY_DOWN_UP_GAP: Duration = Duration::from_millis(3);

static CACHED_PASTE_V_KEYCODE: AtomicU16 = AtomicU16::new(KEYCODE_CACHE_UNSET);
static INPUT_SOURCE_OBSERVER_INSTALLED: OnceLock<()> = OnceLock::new();

pub(crate) const K_AX_VALUE_TYPE_CGPOINT: u32 = 1;
pub(crate) const K_AX_VALUE_TYPE_CGSIZE: u32 = 2;
pub(crate) const K_AX_VALUE_TYPE_CGRECT: u32 = 3;
pub(crate) const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
pub(crate) const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
pub(crate) const K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION: i32 = 0;

#[cfg_attr(
    target_vendor = "apple",
    link(name = "ApplicationServices", kind = "framework")
)]
unsafe extern "C" {
    static kAXTrustedCheckOptionPrompt: *const c_void;
    fn AXIsProcessTrusted() -> u8;
    fn AXIsProcessTrustedWithOptions(options: *const c_void) -> u8;
    pub(crate) fn AXUIElementCreateSystemWide() -> *mut c_void;
    pub(crate) fn AXUIElementCreateApplication(pid: i32) -> *mut c_void;
    pub(crate) fn AXUIElementGetPid(element: *const c_void, pid: *mut i32) -> i32;
    pub(crate) fn AXUIElementSetMessagingTimeout(
        element: *mut c_void,
        timeout_in_seconds: f32,
    ) -> i32;
    pub(crate) fn AXUIElementCopyAttributeValue(
        element: *mut c_void,
        attribute: *const c_void,
        value: *mut *mut c_void,
    ) -> i32;
    pub(crate) fn AXUIElementCopyParameterizedAttributeValue(
        element: *mut c_void,
        attribute: *const c_void,
        parameter: *const c_void,
        result: *mut *mut c_void,
    ) -> i32;
    fn AXValueGetValue(value: *const c_void, value_type: u32, value_ptr: *mut c_void) -> u8;
}

#[cfg_attr(
    target_vendor = "apple",
    link(name = "CoreFoundation", kind = "framework")
)]
unsafe extern "C" {
    static kCFBooleanTrue: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;
    fn CFRelease(cf: *const c_void);
    pub(crate) fn CFGetTypeID(cf: *const c_void) -> usize;
    pub(crate) fn CFBooleanGetTypeID() -> usize;
    fn CFBooleanGetValue(boolean: *const c_void) -> u8;
    fn CFStringGetTypeID() -> usize;
    fn CFStringGetLength(the_string: *const c_void) -> isize;
    fn CFStringGetCString(
        the_string: *const c_void,
        buffer: *mut c_char,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    pub(crate) fn CFArrayGetCount(the_array: *const c_void) -> isize;
    pub(crate) fn CFArrayGetValueAtIndex(the_array: *const c_void, idx: isize) -> *const c_void;
    pub(crate) fn CFDictionaryGetValue(
        the_dict: *const c_void,
        key: *const c_void,
    ) -> *const c_void;
    fn CFDictionaryCreate(
        allocator: *const c_void,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *const c_void;
    fn CFNumberGetTypeID() -> usize;
    fn CFNumberGetValue(number: *const c_void, the_type: isize, value_ptr: *mut c_void) -> u8;
    fn CFDataGetBytePtr(the_data: *const c_void) -> *const u8;
    fn CFNotificationCenterGetDistributedCenter() -> *const c_void;
    fn CFNotificationCenterAddObserver(
        center: *const c_void,
        observer: *const c_void,
        callback: unsafe extern "C" fn(
            *const c_void,
            *mut c_void,
            *const c_void,
            *const c_void,
            *const c_void,
        ),
        name: *const c_void,
        object: *const c_void,
        suspension_behavior: isize,
    );
}

#[cfg_attr(target_vendor = "apple", link(name = "Carbon", kind = "framework"))]
unsafe extern "C" {
    static kTISPropertyUnicodeKeyLayoutData: *const c_void;
    static kTISPropertyInputSourceID: *const c_void;
    static kTISNotifySelectedKeyboardInputSourceChanged: *const c_void;
    fn TISCopyCurrentKeyboardLayoutInputSource() -> *const c_void;
    fn TISGetInputSourceProperty(
        input_source: *const c_void,
        property_key: *const c_void,
    ) -> *const c_void;
    fn LMGetKbdType() -> u8;
    fn UCKeyTranslate(
        key_layout_ptr: *const c_void,
        virtual_key_code: u16,
        key_action: u16,
        modifier_key_state: u32,
        keyboard_type: u32,
        key_translate_options: u32,
        dead_key_state: *mut u32,
        max_string_length: usize,
        actual_string_length: *mut usize,
        unicode_string: *mut u16,
    ) -> i32;
}

#[cfg_attr(
    target_vendor = "apple",
    link(name = "CoreGraphics", kind = "framework")
)]
unsafe extern "C" {
    pub(crate) fn CGMainDisplayID() -> u32;
    pub(crate) fn CGDisplayBounds(display: u32) -> CgRect;
    pub(crate) fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32)
    -> *const c_void;
    fn CGRectMakeWithDictionaryRepresentation(dict: *const c_void, rect: *mut CgRect) -> u8;
    fn CGEventSourceCreate(state_id: i32) -> *const c_void;
    fn CGEventSourceSetLocalEventsSuppressionInterval(source: *const c_void, seconds: f64);
    fn CGEventSourceSetLocalEventsFilterDuringSuppressionState(
        source: *const c_void,
        filter: u32,
        state: u32,
    );
    pub(crate) fn CGEventSourceFlagsState(state_id: i32) -> u64;
    fn CGEventSourceKeyState(state_id: i32, key: u16) -> u8;
    fn CGEventSourceButtonState(state_id: i32, button: u32) -> u8;
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: u8,
    ) -> *mut c_void;
    fn CGEventSetFlags(event: *mut c_void, flags: u64);
    fn CGEventPost(tap: u32, event: *mut c_void);
}

pub(crate) unsafe fn ax_value_get_value(
    value: *const c_void,
    value_type: u32,
    value_ptr: *mut c_void,
) -> bool {
    // SAFETY: Caller guarantees `value` is a valid `AXValueRef` and `value_ptr` matches `value_type`.
    unsafe { AXValueGetValue(value, value_type, value_ptr) != 0 }
}

pub(crate) unsafe fn cf_boolean_get_value(boolean: *const c_void) -> bool {
    // SAFETY: Caller guarantees `boolean` is a valid `CFBooleanRef`.
    unsafe { CFBooleanGetValue(boolean) != 0 }
}

pub(crate) unsafe fn cg_rect_make_with_dict(dict: *const c_void, rect: *mut CgRect) -> bool {
    // SAFETY: Caller guarantees `dict` is a valid `CFDictionaryRef` and `rect` is writable.
    unsafe { CGRectMakeWithDictionaryRepresentation(dict, rect) != 0 }
}

pub(crate) unsafe fn cg_event_source_key_state(state_id: i32, key: u16) -> bool {
    // SAFETY: `CGEventSourceKeyState` is a read-only CoreGraphics query returning C `Boolean` (`u8`).
    unsafe { CGEventSourceKeyState(state_id, key) != 0 }
}

pub(crate) unsafe fn cg_event_source_button_state(state_id: i32, button: u32) -> bool {
    // SAFETY: `CGEventSourceButtonState` is a read-only CoreGraphics query returning C `Boolean` (`u8`).
    unsafe { CGEventSourceButtonState(state_id, button) != 0 }
}

/// RAII ownership guard for CoreFoundation objects released via `CFRelease`.
pub(crate) struct CfGuard(*const c_void);

impl CfGuard {
    /// Wraps an owned CoreFoundation reference created under the Create or Copy Rule.
    pub(crate) unsafe fn from_owned(ptr: *const c_void) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }

    pub(crate) fn as_ptr(&self) -> *const c_void {
        self.0
    }
}

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the CoreFoundation object uniquely owned by this guard.
            unsafe {
                CFRelease(self.0);
            }
            self.0 = null();
        }
    }
}

pub(crate) fn cf_str(text: &str) -> Option<CfGuard> {
    let cleaned: String = if text.contains('\0') {
        text.chars().filter(|&c| c != '\0').collect()
    } else {
        text.to_owned()
    };
    let cstr = CString::new(cleaned).ok()?;
    // SAFETY: Creates an owned `CFStringRef` from a valid UTF-8 C string; released by `CfGuard`.
    unsafe {
        let raw = CFStringCreateWithCString(null(), cstr.as_ptr(), K_CF_STRING_ENCODING_UTF8);
        CfGuard::from_owned(raw)
    }
}

pub(crate) fn cfstring_to_rust(cf: *const c_void) -> Option<String> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: Verifies `cf` has `CFString` type ID before copying UTF-8 bytes into a stack buffer
    // (or dynamically sized heap buffer up to 64 KiB for long window titles).
    unsafe {
        if CFGetTypeID(cf) != CFStringGetTypeID() {
            return None;
        }
        let utf16_len = CFStringGetLength(cf);
        if utf16_len <= 0 {
            return None;
        }
        const STACK_BUF_LEN: usize = 1024;
        let mut stack_buf = [0u8; STACK_BUF_LEN];
        if CFStringGetCString(
            cf,
            stack_buf.as_mut_ptr().cast::<c_char>(),
            STACK_BUF_LEN as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) != 0
        {
            let s = CStr::from_ptr(stack_buf.as_ptr().cast::<c_char>())
                .to_string_lossy()
                .trim()
                .to_owned();
            return if s.is_empty() { None } else { Some(s) };
        }
        const MAX_HEAP_BUF_LEN: usize = 65_536;
        let needed = (utf16_len as usize)
            .saturating_mul(4)
            .saturating_add(1)
            .clamp(STACK_BUF_LEN + 1, MAX_HEAP_BUF_LEN);
        let mut heap_buf = vec![0u8; needed];
        if CFStringGetCString(
            cf,
            heap_buf.as_mut_ptr().cast::<c_char>(),
            heap_buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        ) == 0
        {
            return None;
        }
        let s = CStr::from_ptr(heap_buf.as_ptr().cast::<c_char>())
            .to_string_lossy()
            .trim()
            .to_owned();
        if s.is_empty() { None } else { Some(s) }
    }
}

pub(crate) fn cfnumber_to_i32(cf: *const c_void) -> Option<i32> {
    if cf.is_null() {
        return None;
    }
    // SAFETY: Verifies `cf` has `CFNumber` type ID before extracting a 32-bit signed integer.
    unsafe {
        if CFGetTypeID(cf) != CFNumberGetTypeID() {
            return None;
        }
        let mut out: i32 = 0;
        if CFNumberGetValue(
            cf,
            K_CF_NUMBER_SINT32_TYPE,
            (&mut out as *mut i32).cast::<c_void>(),
        ) != 0
        {
            Some(out)
        } else {
            None
        }
    }
}

pub(crate) fn is_accessibility_trusted() -> bool {
    // SAFETY: `AXIsProcessTrusted` is a thread-safe read-only ApplicationServices query.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Queries `(caret_rect_pts, focused_element_rect_pts, compact_container_rect_pts)` from macOS
/// Accessibility in global top-left logical points, filtering out ClipboardX's own process and
/// walking up to 3 `AXParent` hops to capture compact scroll/input containers.
#[cfg(target_os = "macos")]
#[expect(
    clippy::type_complexity,
    reason = "returns raw optional caret, focused element, and enclosing container rects in logical points"
)]
pub(crate) fn query_focused_ax_caret_and_input_rects_pts(
    self_pid: i32,
    companion_pid: Option<i32>,
    frontmost_pid: Option<i32>,
) -> Option<(
    Option<(f64, f64, f64, f64)>,
    Option<(f64, f64, f64, f64)>,
    Option<(f64, f64, f64, f64)>,
)> {
    const QUERY_BUDGET: Duration = Duration::from_millis(50);
    let deadline = Instant::now() + QUERY_BUDGET;
    const MAX_PARENT_HOPS: usize = 3;

    if !is_accessibility_trusted() {
        return None;
    }
    let attr_focused = cf_str("AXFocusedUIElement")?;
    let attr_range = cf_str("AXSelectedTextRange")?;
    let attr_bounds = cf_str("AXBoundsForRange")?;
    let attr_marker_range = cf_str("AXSelectedTextMarkerRange")?;
    let attr_marker_bounds = cf_str("AXBoundsForTextMarkerRange")?;
    let attr_pos = cf_str("AXPosition")?;
    let attr_size = cf_str("AXSize")?;
    let attr_role = cf_str("AXRole")?;
    let attr_parent = cf_str("AXParent")?;

    let is_own_pid =
        |pid: i32| pid <= 0 || pid == self_pid || matches!(companion_pid, Some(cp) if cp == pid);

    fn apply_remaining_budget(element: *mut c_void, deadline: Instant) -> Option<()> {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        if remaining.is_zero() {
            return None;
        }
        // SAFETY: All callers hold the AX element for the duration of this query.
        let status = unsafe { AXUIElementSetMessagingTimeout(element, remaining.as_secs_f32()) };
        (status == 0).then_some(())
    }

    unsafe fn copy_ax_attr(
        element: *mut c_void,
        attr: *const c_void,
        deadline: Instant,
    ) -> Option<CfGuard> {
        apply_remaining_budget(element, deadline)?;
        let mut raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: Caller guarantees `element` and `attr` are valid AX/CF references.
        let err = unsafe { AXUIElementCopyAttributeValue(element, attr, &mut raw) };
        // SAFETY: Immediately wrap any returned ref under the Copy Rule so even error paths release.
        let guard = unsafe { CfGuard::from_owned(raw.cast_const()) };
        if err == 0 { guard } else { None }
    }

    unsafe fn copy_ax_bounds_for_range_attr(
        element: *mut c_void,
        range_attr: *const c_void,
        bounds_attr: *const c_void,
        deadline: Instant,
    ) -> Option<(f64, f64, f64, f64)> {
        // SAFETY: Caller guarantees `element`, `range_attr`, and `bounds_attr` are valid.
        let range_guard = unsafe { copy_ax_attr(element, range_attr, deadline) }?;
        apply_remaining_budget(element, deadline)?;
        let mut bounds_raw: *mut c_void = std::ptr::null_mut();
        // SAFETY: Parameterized query with owned `range_guard`.
        let err = unsafe {
            AXUIElementCopyParameterizedAttributeValue(
                element,
                bounds_attr,
                range_guard.as_ptr(),
                &mut bounds_raw,
            )
        };
        // SAFETY: Immediately wrap any returned ref under the Copy Rule so even error paths release.
        let bounds_guard = unsafe { CfGuard::from_owned(bounds_raw.cast_const()) }?;
        if err != 0 {
            return None;
        }
        let mut candidate = CgRect::default();
        // SAFETY: `candidate` matches `K_AX_VALUE_TYPE_CGRECT`.
        let ok = unsafe {
            ax_value_get_value(
                bounds_guard.as_ptr(),
                K_AX_VALUE_TYPE_CGRECT,
                (&mut candidate as *mut CgRect).cast::<c_void>(),
            )
        };
        if ok
            && candidate.origin.x.is_finite()
            && candidate.origin.y.is_finite()
            && cbx_platform_shared::is_valid_caret_size_pts(
                candidate.size.width,
                candidate.size.height,
            )
            && !cbx_platform_shared::is_bogus_origin_caret_pts(
                candidate.origin.x,
                candidate.origin.y,
                candidate.size.width,
            )
        {
            Some((
                candidate.origin.x,
                candidate.origin.y,
                candidate.size.width,
                candidate.size.height,
            ))
        } else {
            None
        }
    }

    unsafe fn copy_ax_rect_pts(
        element: *mut c_void,
        pos_attr: *const c_void,
        size_attr: *const c_void,
        deadline: Instant,
    ) -> Option<(f64, f64, f64, f64)> {
        // SAFETY: Caller guarantees `element`, `pos_attr`, and `size_attr` are valid.
        let pos_guard = unsafe { copy_ax_attr(element, pos_attr, deadline) }?;
        let size_guard = unsafe { copy_ax_attr(element, size_attr, deadline) }?;
        let mut pos = CgPoint::default();
        let mut size = CgSize::default();
        // SAFETY: `pos` and `size` match `K_AX_VALUE_TYPE_CGPOINT` / `K_AX_VALUE_TYPE_CGSIZE`.
        let ok = unsafe {
            ax_value_get_value(
                pos_guard.as_ptr(),
                K_AX_VALUE_TYPE_CGPOINT,
                (&mut pos as *mut CgPoint).cast::<c_void>(),
            ) && ax_value_get_value(
                size_guard.as_ptr(),
                K_AX_VALUE_TYPE_CGSIZE,
                (&mut size as *mut CgSize).cast::<c_void>(),
            )
        };
        if ok {
            Some((pos.x, pos.y, size.width, size.height))
        } else {
            None
        }
    }

    // SAFETY: Queries Accessibility attributes with bounded IPC timeouts and wraps every owned
    // CoreFoundation object in `CfGuard` immediately upon creation.
    unsafe {
        let sys_guard = CfGuard::from_owned(AXUIElementCreateSystemWide().cast_const())?;

        let focused_guard = copy_ax_attr(
            sys_guard.as_ptr().cast_mut(),
            attr_focused.as_ptr(),
            deadline,
        )
        .or_else(|| {
            let fp = frontmost_pid?;
            if is_own_pid(fp) {
                return None;
            }
            let app_guard = CfGuard::from_owned(AXUIElementCreateApplication(fp).cast_const())?;
            copy_ax_attr(
                app_guard.as_ptr().cast_mut(),
                attr_focused.as_ptr(),
                deadline,
            )
        })?;

        let mut focused_pid: i32 = 0;
        if AXUIElementGetPid(focused_guard.as_ptr(), &mut focused_pid) == 0
            && is_own_pid(focused_pid)
        {
            return None;
        }
        let focused_ptr = focused_guard.as_ptr().cast_mut();

        let caret_rect = copy_ax_bounds_for_range_attr(
            focused_ptr,
            attr_range.as_ptr(),
            attr_bounds.as_ptr(),
            deadline,
        )
        .or_else(|| {
            copy_ax_bounds_for_range_attr(
                focused_ptr,
                attr_marker_range.as_ptr(),
                attr_marker_bounds.as_ptr(),
                deadline,
            )
        });

        let elem_rect =
            copy_ax_rect_pts(focused_ptr, attr_pos.as_ptr(), attr_size.as_ptr(), deadline);

        let mut container_rect: Option<(f64, f64, f64, f64)> = None;
        let mut current = copy_ax_attr(focused_ptr, attr_parent.as_ptr(), deadline);
        for _ in 0..MAX_PARENT_HOPS {
            let Some(parent_guard) = current else {
                break;
            };
            let parent_ptr = parent_guard.as_ptr().cast_mut();
            let role = copy_ax_attr(parent_ptr, attr_role.as_ptr(), deadline)
                .and_then(|role_guard| cfstring_to_rust(role_guard.as_ptr()));
            if let Some(role_name) = role.as_deref() {
                if matches!(
                    role_name,
                    "AXWindow" | "AXApplication" | "AXWebArea" | "AXSplitGroup" | "AXSheet"
                ) {
                    break;
                }
                if matches!(
                    role_name,
                    "AXScrollArea" | "AXTextField" | "AXSearchField" | "AXComboBox" | "AXTextArea"
                ) && let Some(rect) =
                    copy_ax_rect_pts(parent_ptr, attr_pos.as_ptr(), attr_size.as_ptr(), deadline)
                    && cbx_platform_shared::is_valid_input_box_size_pts(rect.2, rect.3)
                {
                    container_rect = Some(rect);
                    if role_name == "AXScrollArea" {
                        break;
                    }
                }
            }
            current = copy_ax_attr(parent_ptr, attr_parent.as_ptr(), deadline);
        }

        Some((caret_rect, elem_rect, container_rect))
    }
}

/// Checks macOS Accessibility trust and asks `ApplicationServices` to display the system
/// Accessibility permission guidance dialog when the process is not yet trusted.
pub(crate) fn request_accessibility_trust_prompt() -> bool {
    if is_accessibility_trusted() {
        return true;
    }
    let fallback_key = cf_str("AXTrustedCheckOptionPrompt");
    // SAFETY: Reads exported CoreFoundation/ApplicationServices constants, builds a 1-entry
    // `CFDictionary` wrapped in `CfGuard` for automatic `CFRelease`, and invokes thread-safe
    // `AXIsProcessTrustedWithOptions` to trigger the native macOS Accessibility prompt.
    unsafe {
        let prompt_key = if !kAXTrustedCheckOptionPrompt.is_null() {
            kAXTrustedCheckOptionPrompt
        } else if let Some(ref fb) = fallback_key {
            fb.as_ptr()
        } else {
            return false;
        };
        if kCFBooleanTrue.is_null() {
            return false;
        }
        let keys = [prompt_key];
        let values = [kCFBooleanTrue];
        let dict_raw = CFDictionaryCreate(
            null(),
            keys.as_ptr(),
            values.as_ptr(),
            1,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast::<c_void>(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast::<c_void>(),
        );
        let Some(dict) = CfGuard::from_owned(dict_raw) else {
            return false;
        };
        AXIsProcessTrustedWithOptions(dict.as_ptr()) != 0
    }
}

pub(crate) fn is_left_mouse_button_down() -> bool {
    // SAFETY: Read-only CoreGraphics primary mouse button query (`0` = left button).
    unsafe { cg_event_source_button_state(K_CG_EVENT_SOURCE_STATE_COMBINED_SESSION, 0) }
}

unsafe extern "C" fn on_input_source_changed(
    _center: *const c_void,
    _observer: *mut c_void,
    _name: *const c_void,
    _object: *const c_void,
    _user_info: *const c_void,
) {
    CACHED_PASTE_V_KEYCODE.store(KEYCODE_CACHE_UNSET, Ordering::Release);
}

fn ensure_input_source_change_observer() {
    INPUT_SOURCE_OBSERVER_INSTALLED.get_or_init(|| {
        // SAFETY: Registers a process-lifetime distributed notification observer on
        // `kTISNotifySelectedKeyboardInputSourceChanged` so layout switches invalidate the cached
        // `'v'` virtual keycode immediately.
        unsafe {
            let center = CFNotificationCenterGetDistributedCenter();
            let notif_name = kTISNotifySelectedKeyboardInputSourceChanged;
            if !center.is_null() && !notif_name.is_null() {
                CFNotificationCenterAddObserver(
                    center,
                    null(),
                    on_input_source_changed,
                    notif_name,
                    null(),
                    K_CF_NOTIFICATION_SUSPENSION_BEHAVIOR_DELIVER_IMMEDIATELY,
                );
            }
        }
    });
}

/// Returns `true` when the macOS TIS input-source identifier uses QWERTY positions while the
/// Command modifier is held (e.g. `com.apple.keylayout.DVORAK-QWERTYCMD`).
pub(crate) fn is_macos_qwerty_command_layout(input_source_id: &str) -> bool {
    let lower = input_source_id.to_ascii_lowercase();
    lower.contains("qwertycmd") || lower.contains("dvorak-qwerty")
}

fn query_paste_v_keycode_on_main_thread() -> Option<u16> {
    ensure_input_source_change_observer();
    // SAFETY: Executes strictly on the macOS main thread as required by Carbon Text Input Services;
    // `TISCopyCurrentKeyboardLayoutInputSource` returns an owned `TISInputSourceRef` released via
    // `CfGuard`, and `TISGetInputSourceProperty` follows the Get Rule.
    unsafe {
        let source_raw = TISCopyCurrentKeyboardLayoutInputSource();
        let source = CfGuard::from_owned(source_raw)?;

        let id_key = kTISPropertyInputSourceID;
        if !id_key.is_null() {
            let id_cf = TISGetInputSourceProperty(source.as_ptr(), id_key);
            if let Some(id_str) = cfstring_to_rust(id_cf)
                && is_macos_qwerty_command_layout(&id_str)
            {
                return Some(MACOS_VK_ANSI_V);
            }
        }

        let layout_key = kTISPropertyUnicodeKeyLayoutData;
        if layout_key.is_null() {
            return None;
        }
        let layout_data = TISGetInputSourceProperty(source.as_ptr(), layout_key);
        if layout_data.is_null() {
            return None;
        }
        let layout_ptr = CFDataGetBytePtr(layout_data).cast::<c_void>();
        if layout_ptr.is_null() {
            return None;
        }

        let kbd_type = u32::from(LMGetKbdType());
        for vk in 0u16..128u16 {
            let mut dead_key_state: u32 = 0;
            let mut actual_len: usize = 0;
            let mut chars = [0u16; 4];
            let status = UCKeyTranslate(
                layout_ptr,
                vk,
                K_UC_KEY_ACTION_DOWN,
                0,
                kbd_type,
                K_UC_KEY_TRANSLATE_NO_DEAD_KEYS_MASK,
                &mut dead_key_state,
                chars.len(),
                &mut actual_len,
                chars.as_mut_ptr(),
            );
            if status == 0
                && actual_len == 1
                && (chars[0] == u16::from(b'v') || chars[0] == u16::from(b'V'))
            {
                return Some(vk);
            }
        }
        Some(MACOS_VK_ANSI_V)
    }
}

fn paste_v_keycode_or_resolve(cache: &AtomicU16, resolve: impl FnOnce() -> u16) -> u16 {
    let cached = cache.load(Ordering::Acquire);
    if cached != KEYCODE_CACHE_UNSET {
        cached
    } else {
        resolve()
    }
}

fn populate_paste_v_keycode_cache(cache: &AtomicU16, query: impl FnOnce() -> Option<u16>) -> u16 {
    paste_v_keycode_or_resolve(cache, || {
        // A layout that is unavailable at startup should be retried at paste time.
        let Some(resolved) = query() else {
            return MACOS_VK_ANSI_V;
        };
        cache.store(resolved, Ordering::Release);
        resolved
    })
}

/// Loads the keyboard layout while startup is already on the AppKit main thread.
pub(crate) fn preload_paste_v_keycode() {
    if appkit::is_main_thread() {
        resolve_paste_v_keycode();
    }
}

/// Resolves the macOS virtual keycode for `'v'` under the active keyboard layout (supporting
/// Dvorak, Colemak, AZERTY, and `Dvorak - QWERTY ⌘`), caching the result atomically and
/// invalidating automatically on input-source changes.
pub(crate) fn resolve_paste_v_keycode() -> u16 {
    paste_v_keycode_or_resolve(&CACHED_PASTE_V_KEYCODE, || {
        // Publish on the main thread so a delayed paste worker cannot overwrite a layout change.
        appkit::run_on_main_thread_sync(|| {
            populate_paste_v_keycode_cache(
                &CACHED_PASTE_V_KEYCODE,
                query_paste_v_keycode_on_main_thread,
            )
        })
    })
}

pub(crate) fn post_key_event(
    keycode: u16,
    flags: u64,
    local_filter_mask: u32,
) -> Result<(), PlatformError> {
    // SAFETY: Creates a private owned `CGEventSourceRef` with zero suppression interval (avoiding
    // CoreGraphics's default 250ms hardware-keystroke swallowing window) and paired owned
    // `CGEventRef`s for key-down and key-up; every reference is released via `CfGuard`.
    unsafe {
        let source_raw = CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_PRIVATE);
        let source = CfGuard::from_owned(source_raw);
        let source_ptr = if let Some(ref src) = source {
            CGEventSourceSetLocalEventsSuppressionInterval(src.as_ptr(), 0.0);
            CGEventSourceSetLocalEventsFilterDuringSuppressionState(
                src.as_ptr(),
                local_filter_mask,
                K_CG_EVENT_SUPPRESSION_STATE_SUPPRESSION_INTERVAL,
            );
            CGEventSourceSetLocalEventsFilterDuringSuppressionState(
                src.as_ptr(),
                local_filter_mask,
                K_CG_EVENT_SUPPRESSION_STATE_REMOTE_MOUSE_DRAG,
            );
            src.as_ptr()
        } else {
            null()
        };

        let down_raw = CGEventCreateKeyboardEvent(source_ptr, keycode, 1);
        let down = CfGuard::from_owned(down_raw.cast());
        let up_raw = CGEventCreateKeyboardEvent(source_ptr, keycode, 0);
        let up = CfGuard::from_owned(up_raw.cast());

        let (Some(down), Some(up)) = (down, up) else {
            return Err(PlatformError::InputSimulation(
                "CGEventCreateKeyboardEvent returned null".to_owned(),
            ));
        };

        CGEventSetFlags(down.as_ptr().cast_mut(), flags);
        CGEventSetFlags(up.as_ptr().cast_mut(), flags);
        CGEventPost(K_CG_HID_EVENT_TAP, down.as_ptr().cast_mut());
        thread::sleep(SYNTHETIC_KEY_DOWN_UP_GAP);
        CGEventPost(K_CG_HID_EVENT_TAP, up.as_ptr().cast_mut());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_paste_reuses_preloaded_keycode_until_the_layout_changes() {
        let cache = AtomicU16::new(KEYCODE_CACHE_UNSET);
        assert_eq!(populate_paste_v_keycode_cache(&cache, || Some(9)), 9);
        assert_eq!(paste_v_keycode_or_resolve(&cache, || 42), 9);

        cache.store(KEYCODE_CACHE_UNSET, Ordering::Release);
        let refreshed = paste_v_keycode_or_resolve(&cache, || {
            populate_paste_v_keycode_cache(&cache, || Some(42))
        });
        assert_eq!(refreshed, 42);
        assert_eq!(paste_v_keycode_or_resolve(&cache, || 9), 42);
    }

    #[test]
    fn unavailable_layout_at_startup_is_retried_when_pasting() {
        let cache = AtomicU16::new(KEYCODE_CACHE_UNSET);
        assert_eq!(
            populate_paste_v_keycode_cache(&cache, || None),
            MACOS_VK_ANSI_V
        );
        let resolved = paste_v_keycode_or_resolve(&cache, || {
            populate_paste_v_keycode_cache(&cache, || Some(42))
        });
        assert_eq!(resolved, 42);
    }

    #[test]
    fn paste_worker_does_not_recache_after_a_layout_change() {
        let cache = AtomicU16::new(KEYCODE_CACHE_UNSET);
        let resolved = paste_v_keycode_or_resolve(&cache, || {
            let keycode = populate_paste_v_keycode_cache(&cache, || Some(9));
            // A main-thread notification arrives before dispatch returns to the paste worker.
            cache.store(KEYCODE_CACHE_UNSET, Ordering::Release);
            keycode
        });

        assert_eq!(resolved, 9);
        assert_eq!(cache.load(Ordering::Acquire), KEYCODE_CACHE_UNSET);
    }

    #[test]
    fn counterexample_dvorak_qwerty_cmd_keeps_ansi_v_while_pure_dvorak_maps_dynamically() {
        assert!(is_macos_qwerty_command_layout(
            "com.apple.keylayout.DVORAK-QWERTYCMD"
        ));
        assert!(is_macos_qwerty_command_layout(
            "com.apple.keylayout.Dvorak-Qwerty"
        ));
        assert!(!is_macos_qwerty_command_layout(
            "com.apple.keylayout.Dvorak"
        ));
        assert!(!is_macos_qwerty_command_layout(
            "com.apple.keylayout.Colemak"
        ));
        assert!(!is_macos_qwerty_command_layout("com.apple.keylayout.US"));
    }
}
