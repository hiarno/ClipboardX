//! Pure-Rust `zbus` XDG Desktop Portal Screenshot backend for Wayland sessions.
//!
//! Calls `org.freedesktop.portal.Screenshot.Screenshot` over D-Bus without ever touching X11
//! or `XGetImage`, preserving Wayland compositor isolation and surfacing
//! `CapabilityState::Degraded { RequiresPortalPermission }`.

use std::io::Cursor;
use std::path::PathBuf;

use cbx_model::CapturedDisplayFrame;
use image::{DynamicImage, ImageDecoder, ImageReader, Limits};

pub const PORTAL_SCREENSHOT_IFACE: &str = "org.freedesktop.portal.Screenshot";

/// Evaluates a typed `org.freedesktop.portal.Screenshot.version` property query.
pub const fn is_portal_screenshot_supported(version_property: Option<u32>) -> bool {
    matches!(version_property, Some(v) if v >= 1)
}

/// Parses a `file://` URI returned by `org.freedesktop.portal.Screenshot` into a local path.
pub fn parse_portal_file_uri(uri: &str) -> Option<PathBuf> {
    let stripped = uri.trim().strip_prefix("file://")?;
    let path_part = stripped.strip_prefix("localhost").unwrap_or(stripped);
    if !path_part.starts_with('/') {
        return None;
    }
    let bytes = path_part.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            decoded.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    if decoded.contains(&0) || decoded.starts_with(b"//") {
        return None;
    }
    String::from_utf8(decoded).ok().map(PathBuf::from)
}

/// Decodes the portal's image without exceeding the capture buffer budget.
pub fn decode_portal_image(bytes: &[u8]) -> Result<CapturedDisplayFrame, String> {
    const MAX_FRAME_BYTES: u64 = 256 * 1024 * 1024;
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| format!("portal screenshot format probe failed: {err}"))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(MAX_FRAME_BYTES);
    reader.limits(limits);
    let decoder = reader
        .into_decoder()
        .map_err(|err| format!("portal screenshot header failed: {err}"))?;
    let (w, h) = decoder.dimensions();
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) * 4 > MAX_FRAME_BYTES {
        return Err("portal screenshot dimensions exceed the capture budget".to_owned());
    }
    let rgba = DynamicImage::from_decoder(decoder)
        .map_err(|err| format!("portal screenshot decode failed: {err}"))?
        .into_rgba8();
    let mut bgra_bytes = rgba.into_raw();
    let (pixels, _) = bgra_bytes.as_chunks_mut::<4>();
    for px in pixels {
        px.swap(0, 2);
    }
    Ok(CapturedDisplayFrame {
        display_id: 1,
        bounds: (0, 0, w as i32, h as i32),
        scale_factor: 1.0,
        logical_x: 0.0,
        logical_y: 0.0,
        logical_width: w as f32,
        logical_height: h as f32,
        width_px: w,
        height_px: h,
        bgra_bytes,
    })
}

#[cfg(target_os = "linux")]
pub(crate) mod linux_impl {
    use std::collections::HashMap;
    use std::fs::File;
    use std::io::Read;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    use cbx_model::CapturedDisplayFrame;
    use zbus::blocking::{Proxy, connection::Builder};
    use zbus::zvariant::{OwnedObjectPath, Value};

    use super::{
        PORTAL_SCREENSHOT_IFACE, decode_portal_image, is_portal_screenshot_supported,
        parse_portal_file_uri,
    };
    use crate::ffi::portal::{
        PORTAL_DEST, PORTAL_OBJECT_PATH, PORTAL_REQUEST_IFACE, next_portal_token,
        subscribe_portal_signals, wait_for_portal_response,
    };

    const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(45);
    const MAX_PORTAL_FILE_BYTES: u64 = 96 * 1024 * 1024;

    /// Probes `org.freedesktop.portal.Screenshot.version` over the session D-Bus.
    pub(crate) fn probe_portal_screenshot() -> bool {
        let Ok(conn) = Builder::session()
            .and_then(|builder| builder.method_timeout(Duration::from_secs(2)).build())
        else {
            return false;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            PORTAL_DEST,
            PORTAL_OBJECT_PATH,
            PORTAL_SCREENSHOT_IFACE,
        ) else {
            return false;
        };
        let version: Option<u32> = proxy.get_property("version").ok();
        is_portal_screenshot_supported(version)
    }

    /// Captures the Wayland desktop exclusively via `org.freedesktop.portal.Screenshot`.
    pub(crate) fn capture_via_xdg_portal_screenshot() -> Result<Vec<CapturedDisplayFrame>, String> {
        let conn = Builder::session()
            .and_then(|builder| builder.method_timeout(Duration::from_secs(5)).build())
            .map_err(|err| format!("Wayland portal D-Bus session failed: {err}"))?;
        let proxy = Proxy::new(
            &conn,
            PORTAL_DEST,
            PORTAL_OBJECT_PATH,
            PORTAL_SCREENSHOT_IFACE,
        )
        .map_err(|err| format!("Wayland Screenshot portal proxy failed: {err}"))?;

        let token = next_portal_token("screenshot");
        let options: HashMap<&str, Value<'_>> = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("interactive", Value::from(false)),
        ]);
        // Subscribe before the method call. Some portals respond before the method reply is read.
        let mut responses = subscribe_portal_signals(&conn, PORTAL_REQUEST_IFACE)
            .map_err(|err| format!("Wayland Screenshot portal subscription failed: {err}"))?;

        let req_path: OwnedObjectPath = proxy
            .call("Screenshot", &("", options))
            .map_err(|err| format!("Wayland portal Screenshot RPC failed: {err}"))?;
        let (code, results) = wait_for_portal_response(
            &conn,
            &mut responses,
            req_path.as_str(),
            &AtomicBool::new(false),
            SCREENSHOT_TIMEOUT,
        )?;
        if code != 0 {
            return Err(format!(
                "Wayland portal Screenshot declined or cancelled (code {code})"
            ));
        }
        let uri = results
            .get("uri")
            .and_then(|value| <&str>::try_from(value).ok())
            .ok_or_else(|| "Wayland portal Screenshot response missing its image URI".to_owned())?;
        let path = parse_portal_file_uri(uri)
            .ok_or_else(|| "Invalid portal screenshot file URI".to_owned())?;
        if !path.is_file() {
            return Err("Portal screenshot URI does not refer to a regular file".to_owned());
        }
        let file =
            File::open(&path).map_err(|err| format!("Failed to open portal screenshot: {err}"))?;
        let mut bytes = Vec::new();
        file.take(MAX_PORTAL_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|err| format!("Failed to read portal screenshot: {err}"))?;
        if bytes.len() as u64 > MAX_PORTAL_FILE_BYTES {
            return Err("Portal screenshot file exceeds the capture budget".to_owned());
        }
        Ok(vec![decode_portal_image(&bytes)?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_portal_file_uri_decodes_percent_escapes() {
        assert_eq!(
            parse_portal_file_uri("file:///tmp/ClipboardX%20Shot.png"),
            Some(PathBuf::from("/tmp/ClipboardX Shot.png"))
        );
        assert_eq!(parse_portal_file_uri("https://example.com/a.png"), None);
        assert_eq!(parse_portal_file_uri("file://elsewhere/tmp/shot.png"), None);
        assert_eq!(parse_portal_file_uri("file:///tmp/%zz.png"), None);
        assert_eq!(parse_portal_file_uri("file:///tmp/%00.png"), None);
    }

    #[test]
    fn decode_portal_png_to_frame_converts_rgba_to_bgra() {
        let mut img = image::RgbaImage::new(2, 1);
        img.put_pixel(0, 0, image::Rgba([250, 120, 30, 255]));
        img.put_pixel(1, 0, image::Rgba([10, 20, 200, 255]));
        let mut png = Vec::new();
        image::DynamicImage::ImageRgba8(img)
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .unwrap();
        let frame = decode_portal_image(&png).unwrap();
        assert_eq!((frame.width_px, frame.height_px), (2, 1));
        assert_eq!(&frame.bgra_bytes[0..4], &[30, 120, 250, 255]);
        assert_eq!(&frame.bgra_bytes[4..8], &[200, 20, 10, 255]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires an isolated dbus-run-session"]
    fn receives_portal_screenshot_response_emitted_before_method_reply()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::ffi::portal::{
            PORTAL_DEST, PORTAL_OBJECT_PATH, PORTAL_REQUEST_IFACE, sanitize_dbus_sender_token,
        };
        use std::collections::HashMap;
        use zbus::{
            Connection, fdo,
            message::Header,
            zvariant::{OwnedObjectPath, OwnedValue, Value},
        };

        struct ScreenshotService(String);

        #[zbus::interface(name = "org.freedesktop.portal.Screenshot")]
        impl ScreenshotService {
            async fn screenshot(
                &self,
                _parent: &str,
                options: HashMap<String, OwnedValue>,
                #[zbus(header)] header: Header<'_>,
                #[zbus(connection)] conn: &Connection,
            ) -> fdo::Result<OwnedObjectPath> {
                let invalid =
                    || fdo::Error::InvalidArgs("missing sender or request token".to_owned());
                let sender = header.sender().ok_or_else(invalid)?;
                let token = options
                    .get("handle_token")
                    .and_then(|value| <&str>::try_from(value).ok())
                    .ok_or_else(invalid)?;
                let sender_token = sanitize_dbus_sender_token(sender.as_str());
                let request = format!("{PORTAL_OBJECT_PATH}/request/{sender_token}/{token}");
                let results = HashMap::from([("uri", Value::from(self.0.as_str()))]);
                conn.emit_signal(
                    Some(sender.as_str()),
                    request.as_str(),
                    PORTAL_REQUEST_IFACE,
                    "Response",
                    &(0_u32, results),
                )
                .await?;
                OwnedObjectPath::try_from(request)
                    .map_err(|err| fdo::Error::InvalidArgs(err.to_string()))
            }
        }

        let path = std::env::temp_dir().join(format!("cbx-portal-test-{}.png", std::process::id()));
        let image = image::RgbaImage::from_pixel(2, 1, image::Rgba([1, 2, 3, 255]));
        image.save(&path)?;
        let result = (|| -> Result<(), Box<dyn std::error::Error>> {
            let _portal = zbus::blocking::connection::Builder::session()?
                .name(PORTAL_DEST)?
                .serve_at(
                    PORTAL_OBJECT_PATH,
                    ScreenshotService(format!("file://{}", path.display())),
                )?
                .build()?;
            let frames = linux_impl::capture_via_xdg_portal_screenshot()?;
            assert_eq!(frames.len(), 1);
            assert_eq!(frames[0].bgra_bytes, [3, 2, 1, 255, 3, 2, 1, 255]);
            assert!(path.is_file());
            Ok(())
        })();
        let _ = std::fs::remove_file(path);
        result
    }
}
