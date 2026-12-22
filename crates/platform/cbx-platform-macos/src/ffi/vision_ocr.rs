//! Direct Objective-C FFI bridge to Apple's native `Vision.framework` (`VNRecognizeTextRequest` +
//! `VNImageRequestHandler`) for zero-subprocess, zero-CLT-dependency macOS text recognition, plus
//! deterministic reading-order line grouping and sorting.

/// Single recognized text observation in Vision's normalized bottom-left coordinate space (`[0, 1]`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct VisionLineObservation {
    pub(crate) text: String,
    pub(crate) min_x: f64,
    pub(crate) mid_y: f64,
    pub(crate) height: f64,
}

/// Groups Vision observations into visual lines from top to bottom (`mid_y` descending) and orders
/// fragments within each line from left to right (`min_x` ascending), joining lines with `\n`.
pub(crate) fn sort_and_join_vision_observations(observations: &[VisionLineObservation]) -> String {
    let mut items: Vec<&VisionLineObservation> = observations
        .iter()
        .filter(|o| !o.text.trim().is_empty())
        .collect();
    if items.is_empty() {
        return String::new();
    }

    // Sort top-to-bottom first (Vision origin is bottom-left, so larger `mid_y` is higher on screen).
    items.sort_by(|a, b| {
        b.mid_y
            .total_cmp(&a.mid_y)
            .then_with(|| a.min_x.total_cmp(&b.min_x))
    });

    struct VisualRow<'a> {
        avg_mid_y: f64,
        max_height: f64,
        parts: Vec<&'a VisionLineObservation>,
    }

    let mut rows: Vec<VisualRow<'_>> = Vec::new();
    for obs in items {
        let mut placed = false;
        for row in &mut rows {
            let line_tol = (row.max_height.max(obs.height) * 0.55).max(0.015);
            if (row.avg_mid_y - obs.mid_y).abs() <= line_tol {
                let n = row.parts.len() as f64;
                row.avg_mid_y = (row.avg_mid_y * n + obs.mid_y) / (n + 1.0);
                row.max_height = row.max_height.max(obs.height);
                row.parts.push(obs);
                placed = true;
                break;
            }
        }
        if !placed {
            rows.push(VisualRow {
                avg_mid_y: obs.mid_y,
                max_height: obs.height,
                parts: vec![obs],
            });
        }
    }

    rows.sort_by(|a, b| b.avg_mid_y.total_cmp(&a.avg_mid_y));

    let mut lines = Vec::with_capacity(rows.len());
    for mut row in rows {
        row.parts.sort_by(|a, b| a.min_x.total_cmp(&b.min_x));
        let joined = row
            .parts
            .iter()
            .map(|p| p.text.trim())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if !joined.is_empty() {
            lines.push(joined);
        }
    }
    lines.join("\n")
}

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use cbx_model::OcrError;

    use super::{VisionLineObservation, sort_and_join_vision_observations};
    use crate::ffi::objc::{
        AutoreleasePool, cls, is_nsarray_instance, msg_bool1_ptr, msg_ptr0, msg_ptr1_ptr,
        msg_ptr1_usize, msg_rect0, msg_usize0, msg_void0, msg_void1_bool, msg_void1_isize,
        msg_void1_ptr, nsstring_to_rust_trimmed, rust_to_nsstring, sel, slice_to_nsdata,
    };
    use crate::ffi::objc_abi::ObjcBool;

    const VN_REQUEST_TEXT_RECOGNITION_LEVEL_ACCURATE: isize = 0;

    #[cfg_attr(target_vendor = "apple", link(name = "Vision", kind = "framework"))]
    unsafe extern "C" {}

    #[cfg_attr(target_vendor = "apple", link(name = "objc"))]
    unsafe extern "C" {
        fn objc_msgSend();
    }

    struct OwnedObjc(*mut c_void);

    impl Drop for OwnedObjc {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Releases the owned `+1` retained Objective-C object created via `alloc/init`.
                unsafe {
                    msg_void0(self.0, sel(c"release"));
                }
                self.0 = null_mut();
            }
        }
    }

    unsafe fn msg_init_with_data_options(
        obj: *mut c_void,
        data: *mut c_void,
        options: *mut c_void,
    ) -> *mut c_void {
        if obj.is_null() {
            return null_mut();
        }
        type InitFn =
            unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
        // SAFETY: Exact non-variadic signature for `-[VNImageRequestHandler initWithData:options:]`.
        let f: InitFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller guarantees `obj` is an allocated `VNImageRequestHandler`, `data` is `NSData*`,
        // and `options` is `NSDictionary*`.
        unsafe { f(obj, sel(c"initWithData:options:"), data, options) }
    }

    unsafe fn msg_perform_requests(
        handler: *mut c_void,
        requests: *mut c_void,
        error_out: *mut *mut c_void,
    ) -> bool {
        if handler.is_null() {
            return false;
        }
        type PerformFn = unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *mut c_void,
            *mut *mut c_void,
        ) -> ObjcBool;
        // SAFETY: Exact non-variadic signature for `-[VNImageRequestHandler performRequests:error:]`.
        let f: PerformFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller passes a valid `VNImageRequestHandler`, `NSArray<VNRequest*>*`, and writable
        // `NSError**` out pointer within an active autorelease pool.
        unsafe { f(handler, sel(c"performRequests:error:"), requests, error_out).into_bool() }
    }

    pub(crate) fn is_vision_framework_available() -> bool {
        // SAFETY: `cls` queries the Objective-C runtime class table for linked `Vision.framework`.
        unsafe {
            !cls(c"VNRecognizeTextRequest").is_null() && !cls(c"VNImageRequestHandler").is_null()
        }
    }

    pub(crate) fn recognize_png_native(
        png_bytes: &[u8],
        lang_arg: &str,
    ) -> Result<String, OcrError> {
        let _pool = AutoreleasePool::new();
        if !is_vision_framework_available() {
            return Err(OcrError::Unavailable(
                "macOS Vision.framework classes are unavailable".to_owned(),
            ));
        }

        // SAFETY: All Objective-C calls below execute inside `AutoreleasePool`, check null pointers,
        // and release owned `alloc/init` objects deterministically via `OwnedObjc`.
        unsafe {
            let ns_data = slice_to_nsdata(png_bytes).ok_or_else(|| {
                OcrError::Inference("failed to allocate NSData for PNG bytes".to_owned())
            })?;

            let req_alloc = msg_ptr0(cls(c"VNRecognizeTextRequest"), sel(c"alloc"));
            let req_raw = msg_ptr0(req_alloc, sel(c"init"));
            if req_raw.is_null() {
                return Err(OcrError::Inference(
                    "failed to initialize VNRecognizeTextRequest".to_owned(),
                ));
            }
            let req = OwnedObjc(req_raw);

            msg_void1_isize(
                req.0,
                sel(c"setRecognitionLevel:"),
                VN_REQUEST_TEXT_RECOGNITION_LEVEL_ACCURATE,
            );
            msg_void1_bool(req.0, sel(c"setUsesLanguageCorrection:"), true);

            let auto_sel = sel(c"setAutomaticallyDetectsLanguage:");
            if lang_arg == "auto" && msg_bool1_ptr(req.0, sel(c"respondsToSelector:"), auto_sel) {
                msg_void1_bool(req.0, auto_sel, true);
            } else {
                let langs_csv = if lang_arg == "auto" || lang_arg.trim().is_empty() {
                    "zh-Hans,zh-Hant,en-US"
                } else {
                    lang_arg
                };
                let mut_arr = msg_ptr0(cls(c"NSMutableArray"), sel(c"array"));
                if !mut_arr.is_null() {
                    let add_sel = sel(c"addObject:");
                    for lang in langs_csv
                        .split(',')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if let Some(ns_lang) = rust_to_nsstring(lang) {
                            msg_void1_ptr(mut_arr, add_sel, ns_lang);
                        }
                    }
                    if msg_usize0(mut_arr, sel(c"count")) > 0 {
                        msg_void1_ptr(req.0, sel(c"setRecognitionLanguages:"), mut_arr);
                    }
                }
            }

            let empty_dict = msg_ptr0(cls(c"NSDictionary"), sel(c"dictionary"));
            let handler_alloc = msg_ptr0(cls(c"VNImageRequestHandler"), sel(c"alloc"));
            let handler_raw = msg_init_with_data_options(handler_alloc, ns_data, empty_dict);
            if handler_raw.is_null() {
                return Err(OcrError::Inference(
                    "failed to initialize VNImageRequestHandler".to_owned(),
                ));
            }
            let handler = OwnedObjc(handler_raw);

            let requests = msg_ptr1_ptr(cls(c"NSArray"), sel(c"arrayWithObject:"), req.0);
            if requests.is_null() {
                return Err(OcrError::Inference(
                    "failed to build Vision request NSArray".to_owned(),
                ));
            }

            let mut err_ptr: *mut c_void = null_mut();
            let ok = msg_perform_requests(handler.0, requests, &mut err_ptr);
            if !ok {
                let desc = if !err_ptr.is_null() {
                    nsstring_to_rust_trimmed(msg_ptr0(err_ptr, sel(c"localizedDescription")))
                        .unwrap_or_else(|| "unknown Vision error".to_owned())
                } else {
                    "Vision performRequests returned NO".to_owned()
                };
                return Err(OcrError::Inference(format!("Vision OCR failed: {desc}")));
            }

            let results = msg_ptr0(req.0, sel(c"results"));
            if !is_nsarray_instance(results) {
                return Ok(String::new());
            }

            let count = msg_usize0(results, sel(c"count"));
            let obj_at_sel = sel(c"objectAtIndex:");
            let top_cand_sel = sel(c"topCandidates:");
            let string_sel = sel(c"string");
            let bbox_sel = sel(c"boundingBox");

            let mut observations = Vec::with_capacity(count);
            for idx in 0..count {
                let obs = msg_ptr1_usize(results, obj_at_sel, idx);
                if obs.is_null() {
                    continue;
                }
                let candidates = msg_ptr1_usize(obs, top_cand_sel, 1);
                if !is_nsarray_instance(candidates) || msg_usize0(candidates, sel(c"count")) == 0 {
                    continue;
                }
                let top = msg_ptr1_usize(candidates, obj_at_sel, 0);
                if top.is_null() {
                    continue;
                }
                let ns_text = msg_ptr0(top, string_sel);
                let Some(text) = nsstring_to_rust_trimmed(ns_text) else {
                    continue;
                };
                let bbox = msg_rect0(obs, bbox_sel);
                observations.push(VisionLineObservation {
                    text,
                    min_x: bbox.origin.x,
                    mid_y: bbox.origin.y + bbox.size.height * 0.5,
                    height: bbox.size.height,
                });
            }

            Ok(sort_and_join_vision_observations(&observations))
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{is_vision_framework_available, recognize_png_native};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sorts_vision_observations_top_to_bottom_and_left_to_right_with_line_breaks() {
        let observations = vec![
            VisionLineObservation {
                text: "World".to_owned(),
                min_x: 0.45,
                mid_y: 0.80,
                height: 0.06,
            },
            VisionLineObservation {
                text: "Second line".to_owned(),
                min_x: 0.10,
                mid_y: 0.50,
                height: 0.06,
            },
            VisionLineObservation {
                text: "Hello".to_owned(),
                min_x: 0.10,
                mid_y: 0.81,
                height: 0.06,
            },
            VisionLineObservation {
                text: "Third".to_owned(),
                min_x: 0.10,
                mid_y: 0.20,
                height: 0.06,
            },
        ];
        assert_eq!(
            sort_and_join_vision_observations(&observations),
            "Hello World\nSecond line\nThird"
        );
    }
}
