//! Direct Objective-C FFI bridge to Apple's native `Vision.framework` (`VNRecognizeTextRequest` +
//! `VNImageRequestHandler`) for zero-subprocess, zero-CLT-dependency macOS text recognition,
//! returning structured normalized top-left [`OcrTextBlock`] detections plus layout-aware text.

use cbx_model::{OcrLayoutMode, OcrTextBlock};
use cbx_platform_shared::{format_ocr_blocks, ocr_block_from_bottom_left};

/// Default explicit Vision language priority order used when the caller requests `"auto"`.
///
/// Explicit `["zh-Hans", "en-US", "zh-Hant"]` avoids Vision's `automaticallyDetectsLanguage`
/// misclassifying short Chinese/English mixed UI snippets as Japanese or Latin gibberish.
const DEFAULT_VISION_AUTO_LANGUAGES: &str = "zh-Hans,en-US,zh-Hant";

/// Resolves the ordered BCP-47 language list passed to `-[VNRecognizeTextRequest setRecognitionLanguages:]`.
pub(crate) fn resolve_vision_recognition_languages(lang_arg: &str) -> Vec<String> {
    let trimmed = lang_arg.trim();
    let csv = if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("auto") {
        DEFAULT_VISION_AUTO_LANGUAGES
    } else {
        trimmed
    };
    csv.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Converts raw Vision bottom-left observations into normalized top-left [`OcrTextBlock`] items
/// and formats them with [`format_ocr_blocks`].
pub(crate) fn finalize_vision_blocks(blocks: Vec<OcrTextBlock>) -> (String, Vec<OcrTextBlock>) {
    let cleaned: Vec<OcrTextBlock> = blocks
        .into_iter()
        .filter(|b| !b.text.trim().is_empty())
        .collect();
    let full_text = format_ocr_blocks(&cleaned, OcrLayoutMode::SmartParagraph);
    (full_text, cleaned)
}

/// Appends detected barcode / QR code observations into `text_blocks`, skipping empty payloads
/// and payloads already verbatim present in an existing recognized text block.
pub(crate) fn merge_barcode_blocks(
    mut text_blocks: Vec<OcrTextBlock>,
    barcode_blocks: Vec<OcrTextBlock>,
) -> Vec<OcrTextBlock> {
    for barcode in barcode_blocks {
        let payload = barcode.text.trim();
        if payload.is_empty() {
            continue;
        }
        let already_present = text_blocks.iter().any(|existing| {
            let existing_trimmed = existing.text.trim();
            existing_trimmed == payload || existing_trimmed.contains(payload)
        });
        if !already_present {
            text_blocks.push(barcode);
        }
    }
    text_blocks
}

#[cfg(target_os = "macos")]
mod native {
    use std::ffi::c_void;
    use std::ptr::null_mut;

    use cbx_model::{OcrError, OcrRecognitionOptions, OcrTextBlock};

    use super::{
        finalize_vision_blocks, merge_barcode_blocks, ocr_block_from_bottom_left,
        resolve_vision_recognition_languages,
    };
    use crate::ffi::objc::{
        AutoreleasePool, cls, is_nsarray_instance, msg_ptr0, msg_ptr1_usize, msg_rect0, msg_usize0,
        msg_void0, msg_void1_bool, msg_void1_isize, msg_void1_ptr, nsstring_to_rust_trimmed,
        rust_to_nsstring, sel, slice_to_nsdata,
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

    unsafe fn msg_void1_f32(obj: *mut c_void, s: *mut c_void, val: f32) {
        if obj.is_null() {
            return;
        }
        type FloatSetterFn = unsafe extern "C" fn(*mut c_void, *mut c_void, f32);
        // SAFETY: Exact non-variadic `(id, SEL, float)` ABI signature on arm64/x86_64 macOS.
        let f: FloatSetterFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller guarantees `obj` accepts selector `s` taking a single `float`.
        unsafe { f(obj, s, val) };
    }

    unsafe fn msg_f32_0(obj: *mut c_void, s: *mut c_void) -> f32 {
        if obj.is_null() {
            return 0.0;
        }
        type FloatGetterFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> f32;
        // SAFETY: Exact non-variadic `(id, SEL) -> float` ABI signature on arm64/x86_64 macOS.
        let f: FloatGetterFn = unsafe { std::mem::transmute(objc_msgSend as *const c_void) };
        // SAFETY: Caller guarantees `obj` responds to selector `s` returning `float`.
        unsafe { f(obj, s) }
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
        options: OcrRecognitionOptions,
    ) -> Result<(String, Vec<OcrTextBlock>), OcrError> {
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
            msg_void1_bool(
                req.0,
                sel(c"setUsesLanguageCorrection:"),
                !options.disable_language_correction,
            );
            msg_void1_f32(req.0, sel(c"setMinimumTextHeight:"), 0.0);

            let languages = resolve_vision_recognition_languages(lang_arg);
            let mut_arr = msg_ptr0(cls(c"NSMutableArray"), sel(c"array"));
            if !mut_arr.is_null() {
                let add_sel = sel(c"addObject:");
                for lang in &languages {
                    if let Some(ns_lang) = rust_to_nsstring(lang) {
                        msg_void1_ptr(mut_arr, add_sel, ns_lang);
                    }
                }
                if msg_usize0(mut_arr, sel(c"count")) > 0 {
                    msg_void1_ptr(req.0, sel(c"setRecognitionLanguages:"), mut_arr);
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

            let barcode_req_cls = cls(c"VNDetectBarcodesRequest");
            let barcode_req = if !barcode_req_cls.is_null() {
                let raw = msg_ptr0(msg_ptr0(barcode_req_cls, sel(c"alloc")), sel(c"init"));
                (!raw.is_null()).then_some(OwnedObjc(raw))
            } else {
                None
            };

            let requests = msg_ptr0(cls(c"NSMutableArray"), sel(c"array"));
            if requests.is_null() {
                return Err(OcrError::Inference(
                    "failed to build Vision request NSArray".to_owned(),
                ));
            }
            msg_void1_ptr(requests, sel(c"addObject:"), req.0);
            if let Some(ref b_req) = barcode_req {
                msg_void1_ptr(requests, sel(c"addObject:"), b_req.0);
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

            let obj_at_sel = sel(c"objectAtIndex:");
            let top_cand_sel = sel(c"topCandidates:");
            let string_sel = sel(c"string");
            let conf_sel = sel(c"confidence");
            let bbox_sel = sel(c"boundingBox");

            let mut blocks = Vec::new();
            let results = msg_ptr0(req.0, sel(c"results"));
            if is_nsarray_instance(results) {
                let count = msg_usize0(results, sel(c"count"));
                blocks.reserve(count);
                for idx in 0..count {
                    let obs = msg_ptr1_usize(results, obj_at_sel, idx);
                    if obs.is_null() {
                        continue;
                    }
                    let candidates = msg_ptr1_usize(obs, top_cand_sel, 1);
                    if !is_nsarray_instance(candidates)
                        || msg_usize0(candidates, sel(c"count")) == 0
                    {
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
                    let confidence = msg_f32_0(top, conf_sel);
                    let bbox = msg_rect0(obs, bbox_sel);
                    blocks.push(ocr_block_from_bottom_left(
                        text,
                        bbox.origin.x,
                        bbox.origin.y,
                        bbox.size.width,
                        bbox.size.height,
                        confidence,
                    ));
                }
            }

            let mut barcode_blocks = Vec::new();
            if let Some(ref b_req) = barcode_req {
                let b_results = msg_ptr0(b_req.0, sel(c"results"));
                if is_nsarray_instance(b_results) {
                    let b_count = msg_usize0(b_results, sel(c"count"));
                    let payload_sel = sel(c"payloadStringValue");
                    for idx in 0..b_count {
                        let obs = msg_ptr1_usize(b_results, obj_at_sel, idx);
                        if obs.is_null() {
                            continue;
                        }
                        let Some(payload) = nsstring_to_rust_trimmed(msg_ptr0(obs, payload_sel))
                        else {
                            continue;
                        };
                        if payload.is_empty() {
                            continue;
                        }
                        let confidence = msg_f32_0(obs, conf_sel);
                        let bbox = msg_rect0(obs, bbox_sel);
                        barcode_blocks.push(ocr_block_from_bottom_left(
                            payload,
                            bbox.origin.x,
                            bbox.origin.y,
                            bbox.size.width,
                            bbox.size.height,
                            confidence,
                        ));
                    }
                }
            }

            let merged = merge_barcode_blocks(blocks, barcode_blocks);
            Ok(finalize_vision_blocks(merged))
        }
    }
}

#[cfg(target_os = "macos")]
pub(crate) use native::{is_vision_framework_available, recognize_png_native};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_vision_languages_uses_explicit_zh_en_priority_for_auto() {
        assert_eq!(
            resolve_vision_recognition_languages("auto"),
            vec!["zh-Hans", "en-US", "zh-Hant"]
        );
        assert_eq!(
            resolve_vision_recognition_languages(""),
            vec!["zh-Hans", "en-US", "zh-Hant"]
        );
        assert_eq!(resolve_vision_recognition_languages("en-US"), vec!["en-US"]);
    }

    #[test]
    fn finalize_vision_blocks_converts_bottom_left_coords_and_formats_reading_order() {
        let blocks = vec![
            ocr_block_from_bottom_left("World".to_owned(), 0.33, 0.77, 0.20, 0.06, 0.98),
            ocr_block_from_bottom_left("Second line".to_owned(), 0.10, 0.47, 0.35, 0.06, 0.95),
            ocr_block_from_bottom_left("Hello".to_owned(), 0.10, 0.78, 0.20, 0.06, 0.99),
            ocr_block_from_bottom_left("Third".to_owned(), 0.10, 0.17, 0.20, 0.06, 0.96),
        ];
        let (text, cleaned) = finalize_vision_blocks(blocks);
        assert_eq!(cleaned.len(), 4);
        assert_eq!(text, "Hello World\n\nSecond line\n\nThird");
    }

    #[test]
    fn merge_barcode_blocks_appends_unique_qr_payloads_and_deduplicates_existing_text() {
        let text_blocks = vec![ocr_block_from_bottom_left(
            "Order 123456".to_owned(),
            0.10,
            0.80,
            0.40,
            0.05,
            0.98,
        )];
        let barcode_blocks = vec![
            ocr_block_from_bottom_left("123456".to_owned(), 0.10, 0.50, 0.25, 0.25, 1.0),
            ocr_block_from_bottom_left(
                "https://clipboardx.dev/qr".to_owned(),
                0.50,
                0.20,
                0.30,
                0.30,
                1.0,
            ),
            ocr_block_from_bottom_left("   ".to_owned(), 0.0, 0.0, 0.1, 0.1, 0.9),
        ];
        let merged = merge_barcode_blocks(text_blocks, barcode_blocks);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[1].text, "https://clipboardx.dev/qr");
    }
}
