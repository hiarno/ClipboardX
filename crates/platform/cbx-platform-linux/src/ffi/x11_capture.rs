//! Linux X11 multi-monitor capture (`XShmGetImage` via `dlopen` `libXext.so.6` with automatic
//! `XGetImage` fallback) and EWMH `_NET_CLIENT_LIST_STACKING` visible window enumeration.
//!
//! Never invoked on Wayland sessions — Wayland capture routes exclusively through
//! `ffi::portal_screenshot` (`org.freedesktop.portal.Screenshot`).

use cbx_model::{ScreenRect, ScreenWindowRect};

/// Converts an EWMH `_NET_CLIENT_LIST_STACKING` bottom-to-top window list into top-down Z-order
/// [`ScreenWindowRect`] entries while filtering out tiny or owned windows.
pub fn reverse_ewmh_stacking_to_z_order(
    bottom_to_top: &[(u64, ScreenRect)],
    own_window_ids: &[u64],
) -> Vec<ScreenWindowRect> {
    let mut out = Vec::with_capacity(bottom_to_top.len());
    for &(win_id, bounds) in bottom_to_top.iter().rev() {
        if own_window_ids.contains(&win_id) {
            continue;
        }
        if bounds.2 - bounds.0 < 24 || bounds.3 - bounds.1 < 24 {
            continue;
        }
        let z = out.len() as u32;
        out.push(ScreenWindowRect {
            window_id: win_id,
            bounds,
            z_order: z,
            owner_app: None,
        });
    }
    out
}

/// Converts 32-bit XImage pixel words into packed BGRA8 with opaque alpha.
pub fn ximage_pixels_to_bgra(
    width: u32,
    height: u32,
    bytes_per_line: usize,
    bits_per_pixel: u32,
    data: &[u8],
) -> Vec<u8> {
    let w = width as usize;
    let h = height as usize;
    let mut bgra = vec![0u8; w.saturating_mul(h).saturating_mul(4)];
    let bpp_bytes = (bits_per_pixel / 8).max(3) as usize;
    for y in 0..h {
        let row_off = y.saturating_mul(bytes_per_line);
        for x in 0..w {
            let src = row_off.saturating_add(x.saturating_mul(bpp_bytes));
            let dst = (y * w + x) * 4;
            if let Some(px) = data.get(src..src + 3) {
                bgra[dst] = px[0];
                bgra[dst + 1] = px[1];
                bgra[dst + 2] = px[2];
                bgra[dst + 3] = 255;
            }
        }
    }
    bgra
}

#[cfg(target_os = "linux")]
pub(crate) mod linux_impl {
    use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void};
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;

    use cbx_model::{CapturedDisplayFrame, ScreenRect, ScreenWindowRect};

    use super::{reverse_ewmh_stacking_to_z_order, ximage_pixels_to_bgra};
    use crate::ffi::x11::{X11_ZPIXMAP, XImage, with_x11};

    const IPC_PRIVATE: c_int = 0;
    const IPC_CREAT: c_int = 0o1000;
    const IPC_RMID: c_int = 0;

    #[repr(C)]
    struct XShmSegmentInfo {
        shmseg: c_ulong,
        shmid: c_int,
        shmaddr: *mut c_char,
        read_only: c_int,
    }

    type FnXShmQueryExtension = unsafe extern "C" fn(*mut c_void) -> c_int;
    type FnXShmCreateImage = unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        c_uint,
        c_int,
        *mut c_char,
        *mut XShmSegmentInfo,
        c_uint,
        c_uint,
    ) -> *mut XImage;
    type FnXShmAttach = unsafe extern "C" fn(*mut c_void, *mut XShmSegmentInfo) -> c_int;
    type FnXShmDetach = unsafe extern "C" fn(*mut c_void, *mut XShmSegmentInfo) -> c_int;
    type FnXShmGetImage =
        unsafe extern "C" fn(*mut c_void, c_ulong, *mut XImage, c_int, c_int, c_ulong) -> c_int;

    struct XShmLib {
        query_extension: FnXShmQueryExtension,
        create_image: FnXShmCreateImage,
        attach: FnXShmAttach,
        detach: FnXShmDetach,
        get_image: FnXShmGetImage,
    }

    // SAFETY: `XShmLib` holds immutable function pointers resolved once via `dlopen(RTLD_NOW)`.
    unsafe impl Send for XShmLib {}
    // SAFETY: Function pointers are stateless and safe to invoke across threads.
    unsafe impl Sync for XShmLib {}

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn shmget(key: c_int, size: usize, shmflg: c_int) -> c_int;
        fn shmat(shmid: c_int, shmaddr: *const c_void, shmflg: c_int) -> *mut c_void;
        fn shmdt(shmaddr: *const c_void) -> c_int;
        fn shmctl(shmid: c_int, cmd: c_int, buf: *mut c_void) -> c_int;
    }

    fn load_xshm_lib() -> Option<&'static XShmLib> {
        static LIB: OnceLock<Option<XShmLib>> = OnceLock::new();
        LIB.get_or_init(|| {
            const RTLD_NOW: c_int = 2;
            // SAFETY: Static NUL-terminated library name passed to `dlopen`.
            let handle = unsafe { dlopen(c"libXext.so.6".as_ptr(), RTLD_NOW) };
            if handle.is_null() {
                return None;
            }
            // SAFETY: Resolves standard MIT-SHM symbols from the loaded `libXext.so.6`.
            unsafe {
                let q = dlsym(handle, c"XShmQueryExtension".as_ptr());
                let c = dlsym(handle, c"XShmCreateImage".as_ptr());
                let a = dlsym(handle, c"XShmAttach".as_ptr());
                let d = dlsym(handle, c"XShmDetach".as_ptr());
                let g = dlsym(handle, c"XShmGetImage".as_ptr());
                if q.is_null() || c.is_null() || a.is_null() || d.is_null() || g.is_null() {
                    return None;
                }
                Some(XShmLib {
                    query_extension: std::mem::transmute::<*mut c_void, FnXShmQueryExtension>(q),
                    create_image: std::mem::transmute::<*mut c_void, FnXShmCreateImage>(c),
                    attach: std::mem::transmute::<*mut c_void, FnXShmAttach>(a),
                    detach: std::mem::transmute::<*mut c_void, FnXShmDetach>(d),
                    get_image: std::mem::transmute::<*mut c_void, FnXShmGetImage>(g),
                })
            }
        })
        .as_ref()
    }

    struct ShmGuard {
        shmid: c_int,
        addr: *mut c_void,
    }

    impl Drop for ShmGuard {
        fn drop(&mut self) {
            if !self.addr.is_null() && (self.addr as isize) != -1 {
                // SAFETY: Detaches the SysV shared memory segment acquired via `shmat`.
                unsafe {
                    let _ = shmdt(self.addr);
                }
            }
            if self.shmid >= 0 {
                // SAFETY: Marks the SysV shared memory segment for removal once detached.
                unsafe {
                    let _ = shmctl(self.shmid, IPC_RMID, null_mut());
                }
            }
        }
    }

    fn try_capture_rect_xshm(
        display: *mut c_void,
        root: c_ulong,
        visual: *mut c_void,
        depth: c_uint,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        destroy_image: unsafe extern "C" fn(*mut XImage) -> c_int,
    ) -> Option<Vec<u8>> {
        let shm = load_xshm_lib()?;
        // SAFETY: Queries MIT-SHM availability on the open X11 display connection.
        if unsafe { (shm.query_extension)(display) } == 0 {
            return None;
        }
        let mut info = XShmSegmentInfo {
            shmseg: 0,
            shmid: -1,
            shmaddr: null_mut(),
            read_only: 0,
        };
        // SAFETY: Creates an XShm image header for the target monitor dimensions.
        let ximg = unsafe {
            (shm.create_image)(
                display,
                visual,
                depth,
                X11_ZPIXMAP,
                null_mut(),
                &mut info,
                w,
                h,
            )
        };
        if ximg.is_null() {
            return None;
        }
        // SAFETY: `ximg` is non-null and initialized by `XShmCreateImage`.
        let (bytes_per_line, bpp) = unsafe { ((*ximg).bytes_per_line, (*ximg).bits_per_pixel) };
        let byte_len = (bytes_per_line.max(0) as usize).checked_mul(h as usize)?;
        if byte_len == 0 {
            // SAFETY: Destroys `ximg` created above.
            unsafe {
                let _ = destroy_image(ximg);
            }
            return None;
        }
        // SAFETY: Allocates private SysV shared memory segment for MIT-SHM capture.
        let shmid = unsafe { shmget(IPC_PRIVATE, byte_len, IPC_CREAT | 0o600) };
        if shmid < 0 {
            // SAFETY: Destroys `ximg` created above.
            unsafe {
                let _ = destroy_image(ximg);
            }
            return None;
        }
        // SAFETY: Attaches the newly allocated shared memory segment.
        let addr = unsafe { shmat(shmid, null(), 0) };
        let _guard = ShmGuard { shmid, addr };
        if addr.is_null() || (addr as isize) == -1 {
            // SAFETY: Destroys `ximg` created above.
            unsafe {
                let _ = destroy_image(ximg);
            }
            return None;
        }
        info.shmid = shmid;
        info.shmaddr = addr.cast::<c_char>();
        // SAFETY: Assigns backing shared memory pointer into `ximg` before `XShmAttach`.
        unsafe {
            (*ximg).data = info.shmaddr;
        }
        // SAFETY: Attaches `info` to the X server.
        let attached = unsafe { (shm.attach)(display, &mut info) } != 0;
        if !attached {
            // SAFETY: Destroys `ximg` created above.
            unsafe {
                let _ = destroy_image(ximg);
            }
            return None;
        }
        // SAFETY: Captures root window region into shared memory via `XShmGetImage`.
        let ok = unsafe { (shm.get_image)(display, root, ximg, x, y, !0u64 as c_ulong) } != 0;
        let out = if ok {
            // SAFETY: `addr` spans `byte_len` readable bytes filled by `XShmGetImage`.
            let slice = unsafe { std::slice::from_raw_parts(addr.cast::<u8>(), byte_len) };
            Some(ximage_pixels_to_bgra(
                w,
                h,
                bytes_per_line as usize,
                bpp as u32,
                slice,
            ))
        } else {
            None
        };
        // SAFETY: Detaches shared memory segment from the X server and frees `ximg`.
        unsafe {
            let _ = (shm.detach)(display, &mut info);
            let _ = destroy_image(ximg);
        }
        out
    }

    /// Captures all X11 monitors using `XShmGetImage` with automatic `XGetImage` fallback.
    pub(crate) fn capture_all_x11_displays() -> Result<Vec<CapturedDisplayFrame>, String> {
        let frames = with_x11(|conn| {
            let monitors = conn.query_all_monitor_work_areas();
            let rects: Vec<ScreenRect> = if monitors.is_empty() {
                conn.default_screen_size()
                    .map(|(w, h)| vec![(0, 0, w, h)])
                    .unwrap_or_default()
            } else {
                monitors
            };
            let mut out = Vec::with_capacity(rects.len());
            for (idx, bounds) in rects.into_iter().enumerate() {
                let w = (bounds.2 - bounds.0).max(0) as u32;
                let h = (bounds.3 - bounds.1).max(0) as u32;
                if w == 0 || h == 0 {
                    continue;
                }
                let bgra = conn
                    .capture_root_region_xshm_or_fallback(
                        bounds.0,
                        bounds.1,
                        w,
                        h,
                        try_capture_rect_xshm,
                    )
                    .or_else(|| {
                        conn.capture_root_region_xgetimage(bounds.0, bounds.1, w, h)
                            .map(|(bpl, bpp, raw)| ximage_pixels_to_bgra(w, h, bpl, bpp, &raw))
                    });
                if let Some(bgra_bytes) = bgra {
                    out.push(CapturedDisplayFrame {
                        display_id: idx as u32 + 1,
                        bounds,
                        scale_factor: 1.0,
                        logical_x: bounds.0 as f32,
                        logical_y: bounds.1 as f32,
                        logical_width: w as f32,
                        logical_height: h as f32,
                        width_px: w,
                        height_px: h,
                        bgra_bytes,
                    });
                }
            }
            out
        })
        .unwrap_or_default();

        if frames.is_empty() {
            Err("X11 capture (XShmGetImage / XGetImage) produced zero display frames".to_owned())
        } else {
            Ok(frames)
        }
    }

    /// Enumerates visible X11 top-level windows from EWMH `_NET_CLIENT_LIST_STACKING`.
    pub(crate) fn list_x11_visible_windows(exclude_own_windows: bool) -> Vec<ScreenWindowRect> {
        let _ = CStr::from_bytes_with_nul(b"_NET_CLIENT_LIST_STACKING\0");
        with_x11(|conn| {
            let stacking = conn.query_net_client_list_stacking();
            let own: Vec<u64> = if exclude_own_windows {
                cbx_platform_shared::global_window_roles()
                    .all_registered_raw_handles()
                    .into_iter()
                    .map(|raw| raw as u64)
                    .collect()
            } else {
                Vec::new()
            };
            let mut pairs = Vec::with_capacity(stacking.len());
            for win_id in stacking {
                if let Some(rect) = conn.window_rect(win_id as c_ulong) {
                    pairs.push((win_id, rect));
                }
            }
            reverse_ewmh_stacking_to_z_order(&pairs, &own)
        })
        .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ewmh_stacking_reverses_to_top_down_z_order_and_skips_own_windows() {
        let stacking = vec![
            (10, (0, 0, 800, 600)),
            (20, (100, 100, 500, 400)),
            (30, (200, 200, 600, 500)),
            (40, (0, 0, 10, 10)),
        ];
        let res = reverse_ewmh_stacking_to_z_order(&stacking, &[20]);
        assert_eq!(res.len(), 2);
        assert_eq!(res[0].window_id, 30);
        assert_eq!(res[0].z_order, 0);
        assert_eq!(res[1].window_id, 10);
        assert_eq!(res[1].z_order, 1);
    }

    #[test]
    fn ximage_pixels_to_bgra_sets_opaque_alpha() {
        let raw = vec![10, 20, 30, 0, 40, 50, 60, 0];
        let bgra = ximage_pixels_to_bgra(2, 1, 8, 32, &raw);
        assert_eq!(bgra, vec![10, 20, 30, 255, 40, 50, 60, 255]);
    }
}
