//! Windows multi-monitor HiDPI display work-area discovery, physical pointer geometry queries,
//! and RAII-guarded GDI 32-bit DIB screen pixel-grid sampling for the color picker magnifier.

#[cfg(any(target_os = "windows", test))]
use cbx_model::ScreenWindowRect;
use cbx_model::{ScreenPixelGrid, ScreenPoint, ScreenRect};
use cbx_platform_shared::DisplayBackend;

/// Windows native implementation of [`DisplayBackend`].
#[derive(Debug, Default, Clone, Copy)]
pub struct WinDisplayBackend;

impl WinDisplayBackend {
    pub const fn new() -> Self {
        Self
    }
}

#[cfg(any(target_os = "windows", test))]
fn append_snap_rects(
    out: &mut Vec<ScreenWindowRect>,
    window: ScreenWindowRect,
    children: Vec<ScreenRect>,
) {
    let (left, top, right, bottom) = window.bounds;
    let mut children: Vec<_> = children
        .into_iter()
        .filter_map(|(l, t, r, b)| {
            let rect = (l.max(left), t.max(top), r.min(right), b.min(bottom));
            let width = i64::from(rect.2) - i64::from(rect.0);
            let height = i64::from(rect.3) - i64::from(rect.1);
            (width >= 16 && height >= 16 && rect != window.bounds)
                .then(|| (width.saturating_mul(height), rect))
        })
        .collect();
    children.sort_unstable();
    children.dedup();
    for (_, bounds) in children {
        out.push(ScreenWindowRect {
            bounds,
            z_order: out.len() as u32,
            ..window.clone()
        });
    }
    out.push(ScreenWindowRect {
        z_order: out.len() as u32,
        ..window
    });
}

#[cfg(target_os = "windows")]
mod win_impl {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use cbx_model::{CapturedDisplayFrame, ScreenPixelGrid, ScreenRect, ScreenWindowRect};
    use cbx_platform_shared::{
        clamp_color_picker_grid_radius, compute_virtual_desktop_clipped_grid_region,
        decode_bgra32_grid_to_rgb, global_window_roles,
    };
    use windows::Win32::Foundation::{HWND, LPARAM, RECT};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmFlush, DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC,
        CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush,
        GetDC, GetMonitorInfoW, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, ROP_CODE, ReleaseDC,
        SRCCOPY, SelectObject,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowRect,
        GetWindowThreadProcessId, IsIconic, IsWindowVisible, SM_CXVIRTUALSCREEN,
        SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetWindowDisplayAffinity,
        WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    };
    use windows::core::BOOL;

    use crate::ffi::win32_hwnd::{
        monitor_scale_factor_at_point, monitor_work_area_for_window, resolve_registered_main_hwnd,
    };

    #[cfg(test)]
    thread_local! {
        pub(super) static LIVE_GUARD_BALANCE: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    }

    #[cfg(test)]
    fn adjust_guard_balance(delta: isize) {
        LIVE_GUARD_BALANCE.with(|cell| cell.set(cell.get() + delta));
    }

    /// RAII guard releasing the desktop screen `HDC` acquired via `GetDC(None)`.
    pub(super) struct ScreenDcGuard(HDC);

    impl ScreenDcGuard {
        pub(super) fn acquire() -> Option<Self> {
            // SAFETY: `GetDC(None)` acquires a shared display DC for the entire virtual screen
            // (or returns a null/invalid handle in headless sessions without an interactive desktop).
            let hdc = unsafe { GetDC(None) };
            if hdc.is_invalid() || hdc.0.is_null() {
                None
            } else {
                #[cfg(test)]
                adjust_guard_balance(1);
                Some(Self(hdc))
            }
        }

        pub(super) const fn raw(&self) -> HDC {
            self.0
        }
    }

    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                // SAFETY: Balances the successful `GetDC(None)` call in `ScreenDcGuard::acquire`.
                let released = unsafe { ReleaseDC(None, self.0) };
                #[cfg(test)]
                if released == 1 {
                    adjust_guard_balance(-1);
                }
                let _ = released;
                self.0 = HDC(null_mut());
            }
        }
    }

    /// RAII guard deleting an off-screen memory `HDC` created via `CreateCompatibleDC`.
    pub(super) struct MemoryDcGuard(HDC);

    impl MemoryDcGuard {
        pub(super) fn create_compatible(ref_dc: Option<HDC>) -> Option<Self> {
            // SAFETY: Creates a memory DC compatible with `ref_dc` (or the system display when `None`).
            let hdc = unsafe { CreateCompatibleDC(ref_dc) };
            if hdc.is_invalid() || hdc.0.is_null() {
                None
            } else {
                #[cfg(test)]
                adjust_guard_balance(1);
                Some(Self(hdc))
            }
        }

        pub(super) const fn raw(&self) -> HDC {
            self.0
        }
    }

    impl Drop for MemoryDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                // SAFETY: Deletes the memory DC owned exclusively by this guard after any selected
                // GDI objects placed in inner scopes have already been deselected.
                let deleted = unsafe { DeleteDC(self.0).as_bool() };
                #[cfg(test)]
                if deleted {
                    adjust_guard_balance(-1);
                }
                let _ = deleted;
                self.0 = HDC(null_mut());
            }
        }
    }

    /// RAII guard owning a 32-bit top-down `BI_RGB` DIB section and its backing pixel slice.
    pub(super) struct DibSectionGuard {
        hbm: HBITMAP,
        bits: *mut u8,
        byte_len: usize,
    }

    impl DibSectionGuard {
        pub(super) fn create_top_down_32bpp(
            ref_dc: Option<HDC>,
            width: i32,
            height: i32,
        ) -> Option<Self> {
            if width <= 0 || height <= 0 {
                return None;
            }
            let byte_len = (width as usize)
                .checked_mul(height as usize)?
                .checked_mul(4)?;
            let neg_height = height.checked_neg()?;
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: neg_height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut c_void = null_mut();
            // SAFETY: Allocates a top-down 32-bit uncompressed DIB section; `bits` receives the
            // GDI-owned pixel plane valid until `DeleteObject(hbm)` runs in `Drop`.
            let hbm = unsafe { CreateDIBSection(ref_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
                .ok()?;
            if hbm.is_invalid() || hbm.0.is_null() || bits.is_null() {
                if !hbm.is_invalid() && !hbm.0.is_null() {
                    // SAFETY: Frees a non-null `HBITMAP` when `bits` unexpectedly came back null.
                    unsafe {
                        let _ = DeleteObject(hbm.into());
                    }
                }
                return None;
            }
            #[cfg(test)]
            adjust_guard_balance(1);
            Some(Self {
                hbm,
                bits: bits.cast::<u8>(),
                byte_len,
            })
        }

        pub(super) fn raw_gdi_obj(&self) -> HGDIOBJ {
            self.hbm.into()
        }

        pub(super) fn as_bytes(&self) -> &[u8] {
            // SAFETY: `self.bits` points to `self.byte_len` initialized bytes owned by `self.hbm`
            // for the lifetime of `&self`.
            unsafe { std::slice::from_raw_parts(self.bits, self.byte_len) }
        }

        #[cfg(test)]
        pub(super) fn as_bytes_mut(&mut self) -> &mut [u8] {
            // SAFETY: `self.bits` is uniquely borrowed through `&mut self` and spans `self.byte_len` bytes.
            unsafe { std::slice::from_raw_parts_mut(self.bits, self.byte_len) }
        }
    }

    impl Drop for DibSectionGuard {
        fn drop(&mut self) {
            if !self.hbm.is_invalid() && !self.hbm.0.is_null() {
                // SAFETY: Deletes the DIB section `HBITMAP` after `SelectedObjectGuard` has
                // restored the memory DC's original bitmap.
                let deleted = unsafe { DeleteObject(self.hbm.into()).as_bool() };
                #[cfg(test)]
                if deleted {
                    adjust_guard_balance(-1);
                }
                let _ = deleted;
                self.hbm = HBITMAP(null_mut());
                self.bits = null_mut();
                self.byte_len = 0;
            }
        }
    }

    /// RAII guard restoring the previous `HGDIOBJ` selected into a memory `HDC` prior to bitmap deletion.
    pub(super) struct SelectedObjectGuard {
        hdc: HDC,
        old_obj: HGDIOBJ,
    }

    impl SelectedObjectGuard {
        pub(super) fn select(hdc: HDC, obj: HGDIOBJ) -> Option<Self> {
            // SAFETY: Selects `obj` into `hdc` and records the replaced stock object for restoration.
            let old_obj = unsafe { SelectObject(hdc, obj) };
            if old_obj.is_invalid() || old_obj.0.is_null() || (old_obj.0 as isize) == -1 {
                None
            } else {
                Some(Self { hdc, old_obj })
            }
        }
    }

    impl Drop for SelectedObjectGuard {
        fn drop(&mut self) {
            if !self.old_obj.is_invalid() && !self.old_obj.0.is_null() {
                // SAFETY: Restores the original GDI object into `self.hdc` so the temporary bitmap
                // is unselected before `DeleteObject` executes.
                unsafe {
                    let _ = SelectObject(self.hdc, self.old_obj);
                }
                self.old_obj = HGDIOBJ(null_mut());
            }
        }
    }

    pub(super) fn supports_screen_color_picker() -> bool {
        let (probe_x, probe_y) = query_virtual_screen_bounds()
            .map(|(vx, vy, _, _)| (vx, vy))
            .unwrap_or((0, 0));
        sample_screen_pixel_grid(probe_x, probe_y, 0).is_some()
    }

    fn query_virtual_screen_bounds() -> Option<(i32, i32, i32, i32)> {
        // SAFETY: `GetSystemMetrics` queries signed virtual-desktop origin and pixel dimensions
        // across all attached monitors (preserving negative X/Y on left/top secondary monitors).
        let (vx, vy, vw, vh) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if vw > 0 && vh > 0 {
            Some((vx, vy, vw, vh))
        } else {
            None
        }
    }

    pub(super) fn sample_dc_pixel_grid(
        src_dc: HDC,
        center_x: i32,
        center_y: i32,
        radius: u32,
        rop: ROP_CODE,
        clip_bounds: Option<(i32, i32, i32, i32)>,
    ) -> Option<ScreenPixelGrid> {
        let clamped_radius = clamp_color_picker_grid_radius(radius);
        let side_u32 = clamped_radius * 2 + 1;
        let side = side_u32 as i32;

        // Preserve signed virtual-screen coordinates so secondary monitors left of or above
        // the primary display (negative X/Y) sample without clamping toward `(0, 0)`.
        let blit_plan = if let Some((bx, by, bw, bh)) = clip_bounds {
            let region = compute_virtual_desktop_clipped_grid_region(
                center_x,
                center_y,
                clamped_radius,
                bx,
                by,
                bw,
                bh,
            )?;
            region.root_subrect.map(|(sx, sy, sw, sh)| {
                (
                    region.dst_offset.0 as i32,
                    region.dst_offset.1 as i32,
                    sw as i32,
                    sh as i32,
                    sx,
                    sy,
                )
            })
        } else {
            let src_x = center_x.saturating_sub(clamped_radius as i32);
            let src_y = center_y.saturating_sub(clamped_radius as i32);
            Some((0, 0, side, side, src_x, src_y))
        };

        let mem_dc = MemoryDcGuard::create_compatible(Some(src_dc))?;
        let dib = DibSectionGuard::create_top_down_32bpp(Some(src_dc), side, side)?;
        let _selected = SelectedObjectGuard::select(mem_dc.raw(), dib.raw_gdi_obj())?;

        if let Some((dst_x, dst_y, copy_w, copy_h, src_x, src_y)) = blit_plan {
            // SAFETY: Blits the visible sub-rectangle at signed `(src_x, src_y)` into the zeroed
            // 32-bit top-down DIB selected into `mem_dc` (retrying without `CAPTUREBLT` when a
            // display driver or restricted desktop rejects layered-window capture), leaving any
            // off-screen border pixels initialized to black (`#000000`).
            unsafe {
                let primary_ok = BitBlt(
                    mem_dc.raw(),
                    dst_x,
                    dst_y,
                    copy_w,
                    copy_h,
                    Some(src_dc),
                    src_x,
                    src_y,
                    rop,
                )
                .is_ok();
                if !primary_ok {
                    if rop == SRCCOPY {
                        return None;
                    }
                    BitBlt(
                        mem_dc.raw(),
                        dst_x,
                        dst_y,
                        copy_w,
                        copy_h,
                        Some(src_dc),
                        src_x,
                        src_y,
                        SRCCOPY,
                    )
                    .ok()?;
                }
                let _ = GdiFlush();
            }
        }

        let row_stride = (side_u32 as usize) * 4;
        decode_bgra32_grid_to_rgb(
            center_x,
            center_y,
            clamped_radius,
            dib.as_bytes(),
            row_stride,
        )
    }

    pub(super) fn sample_screen_pixel_grid(
        center_x: i32,
        center_y: i32,
        radius: u32,
    ) -> Option<ScreenPixelGrid> {
        let screen_dc = ScreenDcGuard::acquire()?;
        let virtual_bounds = query_virtual_screen_bounds();
        sample_dc_pixel_grid(
            screen_dc.raw(),
            center_x,
            center_y,
            radius,
            SRCCOPY | CAPTUREBLT,
            virtual_bounds,
        )
    }

    pub(super) fn main_window_monitor_work_area() -> Option<ScreenRect> {
        let hwnd = resolve_registered_main_hwnd()?;
        monitor_work_area_for_window(hwnd)
    }

    pub(super) fn all_monitor_work_areas() -> Vec<ScreenRect> {
        unsafe extern "system" fn enum_monitors_cb(
            hmonitor: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            // SAFETY: `lparam` points to the stack-pinned `Vec` for the duration of `EnumDisplayMonitors`.
            let out = unsafe { &mut *(lparam.0 as *mut Vec<ScreenRect>) };
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: Read-only `GetMonitorInfoW` query on the enumerated `hmonitor`.
            if unsafe { GetMonitorInfoW(hmonitor, &mut info).as_bool() } {
                let w = info.rcWork;
                if w.right > w.left && w.bottom > w.top {
                    out.push((w.left, w.top, w.right, w.bottom));
                }
            }
            BOOL(1)
        }

        let mut areas: Vec<ScreenRect> = Vec::new();
        // SAFETY: `enum_monitors_cb` runs synchronously while `areas` stays pinned on stack.
        let _ = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(enum_monitors_cb),
                LPARAM(&mut areas as *mut Vec<ScreenRect> as isize),
            )
        };
        areas
    }

    static CAPTURE_EXCLUSION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn window_capture_affinity(hwnd: HWND) -> Option<u32> {
        let mut affinity = 0;
        // SAFETY: Query writes a single u32 for a live HWND.
        unsafe {
            GetWindowDisplayAffinity(hwnd, &mut affinity).ok()?;
        }
        Some(affinity)
    }

    /// Temporarily excludes visible own non-sticker windows without relaxing privacy protection.
    struct OwnWindowExclusions {
        changed: Vec<HWND>,
    }

    impl OwnWindowExclusions {
        fn acquire() -> Result<Self, String> {
            unsafe extern "system" fn collect(hwnd: HWND, lparam: LPARAM) -> BOOL {
                let mut pid = 0;
                // SAFETY: EnumWindows invokes this synchronously with the stack-pinned vector.
                unsafe {
                    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    if pid == std::process::id()
                        && IsWindowVisible(hwnd).as_bool()
                        && !IsIconic(hwnd).as_bool()
                    {
                        (&mut *(lparam.0 as *mut Vec<HWND>)).push(hwnd);
                    }
                }
                BOOL(1)
            }
            let mut hwnds = Vec::<HWND>::new();
            // SAFETY: Callback cannot outlive this vector.
            unsafe {
                EnumWindows(Some(collect), LPARAM(&mut hwnds as *mut _ as isize))
                    .map_err(|err| err.to_string())?;
            }
            let stickers = global_window_roles().pin_stickers();
            let mut guard = Self {
                changed: Vec::new(),
            };
            for hwnd in hwnds {
                if stickers.contains(&(hwnd.0 as usize)) {
                    continue;
                }
                // GetWindowDisplayAffinity can reject non-layered HWNDs. The process
                // owns the capture-protection policy; never clear a known protected affinity.
                if window_capture_affinity(hwnd).is_some_and(|value| value != WDA_NONE.0) {
                    continue;
                }
                // SAFETY: HWND is a visible top-level window owned by this process.
                unsafe {
                    SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)
                        .map_err(|err| err.to_string())?;
                }
                if !cbx_platform_shared::global_window_chrome().desired_capture_protection() {
                    guard.changed.push(hwnd);
                }
            }
            // SAFETY: Wait for DWM to acknowledge the exclusion before BitBlt.
            unsafe {
                DwmFlush().map_err(|err| err.to_string())?;
            }
            Ok(guard)
        }
    }

    impl Drop for OwnWindowExclusions {
        fn drop(&mut self) {
            if cbx_platform_shared::global_window_chrome().desired_capture_protection() {
                return;
            }
            for hwnd in self.changed.drain(..) {
                let mut pid = 0;
                // SAFETY: Restore only still-owned HWNDs whose temporary affinity remains installed.
                unsafe {
                    let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
                    if pid == std::process::id()
                        && window_capture_affinity(hwnd)
                            .is_none_or(|value| value == WDA_EXCLUDEFROMCAPTURE.0)
                        && let Err(err) = SetWindowDisplayAffinity(hwnd, WDA_NONE)
                    {
                        tracing::warn!(error = %err, "failed to restore screenshot window affinity");
                    }
                }
            }
        }
    }

    pub(super) fn capture_all_displays(
        exclude_own_windows: bool,
    ) -> Result<Vec<CapturedDisplayFrame>, String> {
        let _lock = CAPTURE_EXCLUSION_LOCK
            .lock()
            .map_err(|_| "capture exclusion lock poisoned".to_owned())?;
        let _exclusions = if exclude_own_windows {
            Some(OwnWindowExclusions::acquire()?)
        } else {
            None
        };
        unsafe extern "system" fn enum_monitor_rects_cb(
            hmonitor: HMONITOR,
            _hdc: HDC,
            _rect: *mut RECT,
            lparam: LPARAM,
        ) -> BOOL {
            // SAFETY: `lparam` points to the stack-pinned `Vec` for the duration of `EnumDisplayMonitors`.
            let out = unsafe { &mut *(lparam.0 as *mut Vec<(u32, ScreenRect)>) };
            let mut info = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            // SAFETY: Read-only `GetMonitorInfoW` query on the enumerated `hmonitor`.
            if unsafe { GetMonitorInfoW(hmonitor, &mut info).as_bool() } {
                let m = info.rcMonitor;
                if m.right > m.left && m.bottom > m.top {
                    let id = (hmonitor.0 as usize) as u32;
                    out.push((id, (m.left, m.top, m.right, m.bottom)));
                }
            }
            BOOL(1)
        }

        let mut monitors: Vec<(u32, ScreenRect)> = Vec::new();
        // SAFETY: `enum_monitor_rects_cb` runs synchronously while `monitors` stays pinned on stack.
        let _ = unsafe {
            EnumDisplayMonitors(
                None,
                None,
                Some(enum_monitor_rects_cb),
                LPARAM(&mut monitors as *mut Vec<(u32, ScreenRect)> as isize),
            )
        };
        if monitors.is_empty() {
            return Err("no active Win32 displays found for BitBlt capture".to_owned());
        }

        let screen_dc = ScreenDcGuard::acquire()
            .ok_or_else(|| "GetDC(None) failed for BitBlt screen capture".to_owned())?;
        let mem_dc = MemoryDcGuard::create_compatible(Some(screen_dc.raw()))
            .ok_or_else(|| "CreateCompatibleDC failed for BitBlt screen capture".to_owned())?;

        let mut frames = Vec::with_capacity(monitors.len());
        for (idx, (display_id, bounds)) in monitors.into_iter().enumerate() {
            let w = (bounds.2 - bounds.0).max(0) as u32;
            let h = (bounds.3 - bounds.1).max(0) as u32;
            if w == 0 || h == 0 {
                continue;
            }
            let dib =
                DibSectionGuard::create_top_down_32bpp(Some(screen_dc.raw()), w as i32, h as i32)
                    .ok_or_else(|| "CreateDIBSection failed for BitBlt capture".to_owned())?;
            let _selected = SelectedObjectGuard::select(mem_dc.raw(), dib.raw_gdi_obj())
                .ok_or_else(|| "SelectObject failed for BitBlt capture".to_owned())?;
            // SAFETY: Both `screen_dc` and `mem_dc` with `dib` selected are valid for the call.
            let blitted = unsafe {
                BitBlt(
                    mem_dc.raw(),
                    0,
                    0,
                    w as i32,
                    h as i32,
                    Some(screen_dc.raw()),
                    bounds.0,
                    bounds.1,
                    SRCCOPY | CAPTUREBLT,
                )
                .is_ok()
            };
            if !blitted {
                continue;
            }
            // SAFETY: Flushes GDI batch before reading `dib.as_bytes()`.
            unsafe {
                let _ = GdiFlush();
            }
            let mut bgra_bytes = dib.as_bytes().to_vec();
            let (pixels, _) = bgra_bytes.as_chunks_mut::<4>();
            for px in pixels {
                px[3] = 255;
            }
            let cx = bounds.0 + (bounds.2 - bounds.0) / 2;
            let cy = bounds.1 + (bounds.3 - bounds.1) / 2;
            let scale_factor = monitor_scale_factor_at_point(cx, cy).unwrap_or(1.0);
            frames.push(CapturedDisplayFrame {
                display_id: if display_id == 0 {
                    idx as u32 + 1
                } else {
                    display_id
                },
                bounds,
                scale_factor,
                logical_x: bounds.0 as f32 / scale_factor.max(0.5),
                logical_y: bounds.1 as f32 / scale_factor.max(0.5),
                logical_width: (w as f32 / scale_factor.max(0.5)).max(1.0),
                logical_height: (h as f32 / scale_factor.max(0.5)).max(1.0),
                width_px: w,
                height_px: h,
                bgra_bytes,
            });
        }
        if frames.is_empty() {
            return Err("Win32 BitBlt capture produced zero display frames".to_owned());
        }
        Ok(frames)
    }

    pub(super) fn list_visible_windows(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
        struct EnumCtx {
            exclude_own_windows: bool,
            own_pid: u32,
            stickers: Vec<usize>,
            out: Vec<ScreenWindowRect>,
        }

        unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            // SAFETY: `lparam` points to the stack-pinned `EnumCtx` for the duration of `EnumWindows`.
            let ctx = unsafe { &mut *(lparam.0 as *mut EnumCtx) };
            // SAFETY: Read-only Win32 window state checks.
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() };
            if !visible {
                return BOOL(1);
            }
            let mut pid = 0u32;
            // SAFETY: Queries owning PID for `hwnd`.
            unsafe {
                let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            if ctx.exclude_own_windows
                && pid == ctx.own_pid
                && (!ctx.stickers.contains(&(hwnd.0 as usize))
                    || cbx_platform_shared::global_window_chrome().desired_capture_protection()
                    || window_capture_affinity(hwnd).is_some_and(|value| value != WDA_NONE.0))
            {
                return BOOL(1);
            }
            let mut cloaked = 0u32;
            // SAFETY: Queries DWM cloaked attribute into stack `u32`.
            let dwm_cloaked = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_CLOAKED,
                    (&mut cloaked as *mut u32).cast::<c_void>(),
                    std::mem::size_of::<u32>() as u32,
                )
                .is_ok()
            };
            if dwm_cloaked && cloaked != 0 {
                return BOOL(1);
            }

            let mut rect = RECT::default();
            // SAFETY: Queries extended DWM frame bounds with `GetWindowRect` fallback.
            let has_rect = unsafe {
                DwmGetWindowAttribute(
                    hwnd,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut rect as *mut RECT).cast::<c_void>(),
                    std::mem::size_of::<RECT>() as u32,
                )
                .is_ok()
                    || GetWindowRect(hwnd, &mut rect).is_ok()
            };
            if has_rect && rect.right - rect.left >= 24 && rect.bottom - rect.top >= 24 {
                let z = ctx.out.len() as u32;
                ctx.out.push(ScreenWindowRect {
                    window_id: (hwnd.0 as usize) as u64,
                    bounds: (rect.left, rect.top, rect.right, rect.bottom),
                    z_order: z,
                    owner_app: None,
                });
            }
            BOOL(1)
        }

        let mut ctx = EnumCtx {
            exclude_own_windows,
            own_pid: std::process::id(),
            stickers: global_window_roles().pin_stickers(),
            out: Vec::new(),
        };
        // SAFETY: `enum_windows_cb` runs synchronously while `ctx` stays pinned on stack.
        let _ = unsafe {
            EnumWindows(
                Some(enum_windows_cb),
                LPARAM(&mut ctx as *mut EnumCtx as isize),
            )
        };
        ctx.out
    }
}

#[cfg(target_os = "windows")]
impl DisplayBackend for WinDisplayBackend {
    fn cursor_screen_pos(&self) -> Option<ScreenPoint> {
        crate::ffi::win32_hwnd::cursor_screen_pos()
    }

    fn main_window_monitor_work_area(&self) -> Option<ScreenRect> {
        win_impl::main_window_monitor_work_area()
    }

    fn monitor_work_area_at(&self, phys_x: i32, phys_y: i32) -> Option<ScreenRect> {
        crate::ffi::win32_hwnd::monitor_work_area_at_point(phys_x, phys_y)
    }

    fn monitor_scale_factor_at(&self, phys_x: i32, phys_y: i32) -> Option<f32> {
        crate::ffi::win32_hwnd::monitor_scale_factor_at_point(phys_x, phys_y)
    }

    fn all_monitor_work_areas(&self) -> Vec<ScreenRect> {
        win_impl::all_monitor_work_areas()
    }

    fn supports_screen_color_picker(&self) -> bool {
        win_impl::supports_screen_color_picker()
    }

    fn sample_screen_pixel_grid(
        &self,
        center_x: i32,
        center_y: i32,
        radius: u32,
    ) -> Option<ScreenPixelGrid> {
        win_impl::sample_screen_pixel_grid(center_x, center_y, radius)
    }

    fn capture_all_displays(
        &self,
        exclude_own_windows: bool,
    ) -> Vec<cbx_model::CapturedDisplayFrame> {
        win_impl::capture_all_displays(exclude_own_windows).unwrap_or_else(|err| {
            tracing::warn!(error = %err, "Windows screenshot capture failed");
            Vec::new()
        })
    }

    fn visible_window_rects(&self, exclude_own_windows: bool) -> Vec<cbx_model::ScreenWindowRect> {
        win_impl::list_visible_windows(exclude_own_windows)
    }

    fn enrich_window_rects_with_ui_elements(
        &self,
        exclude_own_windows: bool,
    ) -> Option<Vec<ScreenWindowRect>> {
        use cbx_model::point_in_rect;
        use cbx_platform_shared::global_window_roles;

        let windows = win_impl::list_visible_windows(exclude_own_windows);
        let stickers = global_window_roles().pin_stickers();
        let mut targets: Vec<_> = windows
            .iter()
            .enumerate()
            .filter(|(_, window)| !stickers.contains(&(window.window_id as usize)))
            .collect();
        if let Some((x, y)) = self.cursor_screen_pos()
            && let Some(index) = targets
                .iter()
                .position(|(_, window)| point_in_rect(window.bounds, x, y))
        {
            targets[..=index].rotate_right(1);
        }
        let handles: Vec<usize> = targets
            .iter()
            .map(|(_, window)| window.window_id as usize)
            .collect();
        let rects = crate::ffi::ui_automation::element_rects_for_windows(&handles)?;
        let mut by_window = vec![Vec::new(); windows.len()];
        for ((index, _), children) in targets.into_iter().zip(rects) {
            by_window[index] = children;
        }
        let mut out = Vec::with_capacity(windows.len());
        for (window, children) in windows.into_iter().zip(by_window) {
            append_snap_rects(&mut out, window, children);
        }
        Some(out)
    }
}

#[cfg(not(target_os = "windows"))]
impl DisplayBackend for WinDisplayBackend {
    fn cursor_screen_pos(&self) -> Option<ScreenPoint> {
        None
    }

    fn main_window_monitor_work_area(&self) -> Option<ScreenRect> {
        None
    }

    fn monitor_work_area_at(&self, _phys_x: i32, _phys_y: i32) -> Option<ScreenRect> {
        None
    }

    fn all_monitor_work_areas(&self) -> Vec<ScreenRect> {
        Vec::new()
    }

    fn supports_screen_color_picker(&self) -> bool {
        false
    }

    fn sample_screen_pixel_grid(
        &self,
        _center_x: i32,
        _center_y: i32,
        _radius: u32,
    ) -> Option<ScreenPixelGrid> {
        None
    }
}

#[cfg(test)]
mod snap_tests {
    use super::*;
    use cbx_platform_shared::screenshot_ops::collect_snap_candidates_at;

    #[test]
    fn windows_snap_preserves_occlusion_and_cycles_from_control_to_window() {
        let mut windows = Vec::new();
        append_snap_rects(
            &mut windows,
            ScreenWindowRect {
                window_id: 1,
                bounds: (-800, -300, -300, 400),
                z_order: 0,
                owner_app: None,
            },
            vec![
                (-900, -100, -500, 400),
                (-780, -90, -730, -30),
                (-780, -90, -730, -30),
            ],
        );
        append_snap_rects(
            &mut windows,
            ScreenWindowRect {
                window_id: 2,
                bounds: (-1000, -300, -200, 400),
                z_order: 1,
                owner_app: None,
            },
            vec![(-760, -65, -740, -45)],
        );
        assert_eq!(windows.len(), 5);
        assert_eq!(
            collect_snap_candidates_at(&windows, (-750, -55), (-850, -300, 0, 500)),
            [
                (-780, -90, -730, -30),
                (-800, -100, -500, 400),
                (-800, -300, -300, 400),
                (-760, -65, -740, -45),
                (-850, -300, -200, 400)
            ],
        );
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use cbx_model::{DEFAULT_COLOR_PICKER_GRID_RADIUS, MAX_COLOR_PICKER_GRID_RADIUS, RgbColor};
    use windows::Win32::Graphics::Gdi::{GdiFlush, SRCCOPY, SetWindowOrgEx};
    use windows::Win32::System::Threading::{GR_GDIOBJECTS, GetCurrentProcess, GetGuiResources};

    use super::win_impl::{
        DibSectionGuard, LIVE_GUARD_BALANCE, MemoryDcGuard, SelectedObjectGuard,
        sample_dc_pixel_grid,
    };
    use super::*;

    fn current_thread_guard_balance() -> isize {
        LIVE_GUARD_BALANCE.with(std::cell::Cell::get)
    }

    fn current_process_gdi_object_count() -> u32 {
        // SAFETY: Queries the current process's live GDI handle count for leak detection.
        unsafe { GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS) }
    }

    #[test]
    fn monitor_work_areas_and_point_lookup_agree_on_live_desktop() {
        let backend = WinDisplayBackend::new();
        let areas = backend.all_monitor_work_areas();
        if areas.is_empty() {
            return;
        }
        for &(l, t, r, b) in &areas {
            assert!(r > l);
            assert!(b > t);
            let cx = l + (r - l) / 2;
            let cy = t + (b - t) / 2;
            assert_eq!(backend.monitor_work_area_at(cx, cy), Some((l, t, r, b)));
        }
    }

    #[test]
    fn offscreen_memory_dc_negative_coords_and_200_samples_leak_zero_gdi_handles() {
        const SRC_SIDE: usize = 32;
        const ORIGIN_X: i32 = -1920;
        const ORIGIN_Y: i32 = -400;

        let src_dc = MemoryDcGuard::create_compatible(None);
        let mut src_dib =
            DibSectionGuard::create_top_down_32bpp(None, SRC_SIDE as i32, SRC_SIDE as i32);
        assert!(src_dc.is_some() && src_dib.is_some());
        let (Some(src_dc), Some(mut src_dib)) = (src_dc, src_dib.take()) else {
            return;
        };

        {
            let buf = src_dib.as_bytes_mut();
            for row in 0..SRC_SIDE {
                for col in 0..SRC_SIDE {
                    let r = ((row * 7 + col * 3 + 19) & 0xFF) as u8;
                    let g = ((row * 11 + col * 5 + 43) & 0xFF) as u8;
                    let b = ((row * 13 + col * 17 + 89) & 0xFF) as u8;
                    let off = (row * SRC_SIDE + col) * 4;
                    buf[off..off + 4].copy_from_slice(&[b, g, r, 0xFF]);
                }
            }
        }

        let _src_sel = SelectedObjectGuard::select(src_dc.raw(), src_dib.raw_gdi_obj());
        assert!(_src_sel.is_some());

        // Shift logical origin to negative virtual-desktop coordinates `(-1920, -400)` so
        // logical `(ORIGIN_X + col, ORIGIN_Y + row)` maps to bitmap `(col, row)`.
        // SAFETY: `src_dc` is a valid memory DC owned by `MemoryDcGuard`; `GdiFlush` commits pixels.
        unsafe {
            let _ = SetWindowOrgEx(src_dc.raw(), ORIGIN_X, ORIGIN_Y, None);
            let _ = GdiFlush();
        }

        let center_col = 16i32;
        let center_row = 14i32;
        let cx = ORIGIN_X + center_col;
        let cy = ORIGIN_Y + center_row;

        // Warm up once before capturing baseline GDI handle count.
        let warmup = sample_dc_pixel_grid(
            src_dc.raw(),
            cx,
            cy,
            DEFAULT_COLOR_PICKER_GRID_RADIUS,
            SRCCOPY,
            None,
        );
        assert!(warmup.is_some());
        if let Some(grid) = warmup {
            assert_eq!((grid.center_x, grid.center_y), (cx, cy));
            assert_eq!(grid.side_len, 9);
            for dy in -4i32..=4 {
                for dx in -4i32..=4 {
                    let col = (center_col + dx) as usize;
                    let row = (center_row + dy) as usize;
                    let expected = RgbColor::new(
                        ((row * 7 + col * 3 + 19) & 0xFF) as u8,
                        ((row * 11 + col * 5 + 43) & 0xFF) as u8,
                        ((row * 13 + col * 17 + 89) & 0xFF) as u8,
                    );
                    assert_eq!(grid.pixel_at(dx, dy), Some(expected));
                }
            }
        }

        // Verify signed negative-origin perimeter clipping (`(-1920, -400)` corner) pads exterior
        // pixels black while preserving signed negative center coordinates and interior pixels.
        let corner_clipped = sample_dc_pixel_grid(
            src_dc.raw(),
            ORIGIN_X,
            ORIGIN_Y,
            1,
            SRCCOPY,
            Some((ORIGIN_X, ORIGIN_Y, SRC_SIDE as i32, SRC_SIDE as i32)),
        );
        assert!(corner_clipped.is_some());
        if let Some(grid) = corner_clipped {
            assert_eq!((grid.center_x, grid.center_y), (ORIGIN_X, ORIGIN_Y));
            assert_eq!(grid.pixel_at(-1, -1), Some(RgbColor::new(0, 0, 0)));
            assert_eq!(grid.pixel_at(0, -1), Some(RgbColor::new(0, 0, 0)));
            assert_eq!(grid.pixel_at(-1, 0), Some(RgbColor::new(0, 0, 0)));
            assert_eq!(grid.center_color(), Some(RgbColor::new(19, 43, 89)));
        }

        let balance_before = current_thread_guard_balance();
        let gdi_before = current_process_gdi_object_count();
        for idx in 0..200u32 {
            let requested_radius = match idx % 4 {
                0 => 0,
                1 => DEFAULT_COLOR_PICKER_GRID_RADIUS,
                2 => MAX_COLOR_PICKER_GRID_RADIUS,
                _ => MAX_COLOR_PICKER_GRID_RADIUS + 12,
            };
            let grid = sample_dc_pixel_grid(src_dc.raw(), cx, cy, requested_radius, SRCCOPY, None);
            assert!(grid.is_some());
            if let Some(g) = grid {
                assert!(g.radius <= MAX_COLOR_PICKER_GRID_RADIUS);
            }
        }
        assert_eq!(
            current_thread_guard_balance(),
            balance_before,
            "every GDI DC and DIB section must be confirmed deleted by Win32 on scope exit"
        );
        // `LIVE_GUARD_BALANCE` enforces an exact zero-delta per-thread Win32 deletion invariant;
        // the process-wide `GetGuiResources` check allows one-time `user32` stock GDI initialization
        // (~35-45 objects when sibling tests first call `CreateWindowExW` in parallel) while still
        // catching any per-iteration handle leak across 200 iterations (>= 200 leaked handles).
        let gdi_after = current_process_gdi_object_count();
        assert!(
            gdi_after <= gdi_before.saturating_add(96),
            "200 GDI DIB sampling iterations must not leak GDI handles (before={gdi_before}, after={gdi_after})"
        );
    }

    #[test]
    fn live_screen_sampling_respects_headless_capability_and_leaks_zero_gdi_handles() {
        let backend = WinDisplayBackend::new();
        if !backend.supports_screen_color_picker() {
            assert_eq!(
                backend.sample_screen_pixel_grid(0, 0, DEFAULT_COLOR_PICKER_GRID_RADIUS),
                None
            );
            return;
        }

        // Sample right at `(0, 0)` where half the `9x9` square crosses the outer desktop edge
        // on single-monitor setups, ensuring clipped perimeter sampling succeeds cleanly.
        let corner = backend.sample_screen_pixel_grid(0, 0, DEFAULT_COLOR_PICKER_GRID_RADIUS);
        assert!(corner.is_some());
        if let Some(grid) = corner {
            assert_eq!((grid.center_x, grid.center_y), (0, 0));
            assert_eq!(grid.side_len, 9);
            assert!(grid.center_color().is_some());
        }

        let balance_before = current_thread_guard_balance();
        let gdi_before = current_process_gdi_object_count();
        for _ in 0..200 {
            let sampled =
                backend.sample_screen_pixel_grid(16, 16, DEFAULT_COLOR_PICKER_GRID_RADIUS);
            assert!(sampled.is_some());
        }
        assert_eq!(
            current_thread_guard_balance(),
            balance_before,
            "every live screen DC, memory DC, and DIB section must be released cleanly"
        );
        let gdi_after = current_process_gdi_object_count();
        assert!(
            gdi_after <= gdi_before.saturating_add(96),
            "200 live screen sampling iterations must not leak GDI handles (before={gdi_before}, after={gdi_after})"
        );
    }
}
