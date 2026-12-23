//! Pure-Rust `zbus` XDG Desktop Portal Screenshot backend for Wayland sessions.
//!
//! Calls `org.freedesktop.portal.Screenshot.Screenshot` over D-Bus without ever touching X11
//! or `XGetImage`, preserving Wayland compositor isolation and surfacing
//! `CapabilityState::Degraded { RequiresPortalPermission }`.

use std::path::PathBuf;

use cbx_model::CapturedDisplayFrame;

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
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            decoded.push(val);
            i += 3;
            continue;
        }
        decoded.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(decoded).ok().map(PathBuf::from)
}

/// Decodes portal screenshot PNG bytes into a [`CapturedDisplayFrame`] (BGRA8).
pub fn decode_portal_png_to_frame(png_bytes: &[u8]) -> Result<CapturedDisplayFrame, String> {
    let rgba = image::load_from_memory(png_bytes)
        .map_err(|err| format!("portal screenshot PNG decode failed: {err}"))?
        .into_rgba8();
    let (w, h) = rgba.dimensions();
    if w == 0 || h == 0 {
        return Err("portal screenshot returned empty image".to_owned());
    }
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
    use std::time::{SystemTime, UNIX_EPOCH};

    use cbx_model::CapturedDisplayFrame;
    use zbus::blocking::{Connection, MessageIterator, Proxy};
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    use super::{
        PORTAL_SCREENSHOT_IFACE, decode_portal_png_to_frame, is_portal_screenshot_supported,
        parse_portal_file_uri,
    };

    const PORTAL_BUS_NAME: &str = "org.freedesktop.portal.Desktop";
    const PORTAL_OBJECT_PATH: &str = "/org/freedesktop/portal/desktop";

    /// Probes `org.freedesktop.portal.Screenshot.version` over the session D-Bus.
    pub(crate) fn probe_portal_screenshot() -> bool {
        let Ok(conn) = Connection::session() else {
            return false;
        };
        let Ok(proxy) = Proxy::new(
            &conn,
            PORTAL_BUS_NAME,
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
        let conn = Connection::session()
            .map_err(|err| String::from(format!("Wayland portal D-Bus session failed: {err}")))?;
        let proxy = Proxy::new(
            &conn,
            PORTAL_BUS_NAME,
            PORTAL_OBJECT_PATH,
            PORTAL_SCREENSHOT_IFACE,
        )
        .map_err(|err| String::from(format!("Wayland Screenshot portal proxy failed: {err}")))?;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let token = format!("cbx_ss_{nonce}");
        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("handle_token", Value::from(token.as_str()));
        options.insert("interactive", Value::from(false));

        let req_path: OwnedObjectPath = proxy
            .call("Screenshot", &("", options))
            .map_err(|err| String::from(format!("Wayland portal Screenshot RPC failed: {err}")))?;

        let stream = MessageIterator::from(&conn);
        for msg in stream {
            let Ok(msg) = msg else {
                continue;
            };
            let hdr = msg.header();
            if hdr.path().map(|p| p.as_str()) != Some(req_path.as_str()) {
                continue;
            }
            if hdr.member().map(|m| m.as_str()) != Some("Response") {
                continue;
            }
            let (code, results): (u32, HashMap<String, OwnedValue>) =
                msg.body().deserialize().map_err(|err| {
                    String::from(format!(
                        "Wayland portal Screenshot response decode failed: {err}"
                    ))
                })?;
            if code != 0 {
                return Err(String::from(format!(
                    "Wayland portal Screenshot declined or cancelled (code {code})"
                )));
            }
            let uri_val = results.get("uri").ok_or_else(|| {
                String::from("Wayland portal Screenshot response missing uri".to_owned())
            })?;
            let uri_str: String = uri_val.clone().try_into().map_err(|err| {
                String::from(format!("Wayland portal Screenshot uri invalid: {err}"))
            })?;
            let path = parse_portal_file_uri(&uri_str)
                .ok_or_else(|| String::from(format!("invalid portal screenshot URI: {uri_str}")))?;
            let png_bytes = std::fs::read(&path).map_err(|err| {
                String::from(format!("failed to read portal screenshot file: {err}"))
            })?;
            let _ = std::fs::remove_file(&path);
            let frame = decode_portal_png_to_frame(&png_bytes)?;
            return Ok(vec![frame]);
        }

        Err(String::from(
            "Wayland portal Screenshot closed before Response signal".to_owned(),
        ))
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
        let frame = decode_portal_png_to_frame(&png).unwrap();
        assert_eq!((frame.width_px, frame.height_px), (2, 1));
        assert_eq!(&frame.bgra_bytes[0..4], &[30, 120, 250, 255]);
        assert_eq!(&frame.bgra_bytes[4..8], &[200, 20, 10, 255]);
    }
}
