//! Persistent session storage for pinned desktop stickers (`pinned_stickers.json`) so pinned
//! screenshots and clips survive application restarts with their screen coordinates, scale, and
//! opacity intact.

use std::path::Path;

use cbx_model::ClipItemId;
use serde::{Deserialize, Serialize};

use crate::shell::ShellController;

const PINNED_STICKERS_FILE: &str = "pinned_stickers.json";
const MAX_PERSISTED_STICKERS: usize = 32;

/// Serializable snapshot of one open [`crate::shell::pin_sticker::PinStickerView`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub(super) struct PersistedPinSticker {
    pub(super) item_id: ClipItemId,
    #[serde(default)]
    pub(super) origin_x: Option<f32>,
    #[serde(default)]
    pub(super) origin_y: Option<f32>,
    #[serde(default)]
    pub(super) base_w: Option<f32>,
    #[serde(default)]
    pub(super) base_h: Option<f32>,
    #[serde(default)]
    pub(super) scale: Option<f32>,
    #[serde(default)]
    pub(super) opacity: Option<f32>,
}

/// Loads persisted pin stickers from `<data_dir>/pinned_stickers.json`, returning an empty list
/// when absent or malformed.
pub(super) fn load_persisted_pin_stickers(data_dir: &Path) -> Vec<PersistedPinSticker> {
    let path = data_dir.join(PINNED_STICKERS_FILE);
    let Ok(bytes) = std::fs::read(&path) else {
        return Vec::new();
    };
    let mut parsed: Vec<PersistedPinSticker> = serde_json::from_slice(&bytes).unwrap_or_default();
    parsed.truncate(MAX_PERSISTED_STICKERS);
    parsed
}

/// Atomically persists the active pin sticker list under `<data_dir>/pinned_stickers.json`,
/// removing the file when no stickers remain open.
pub(super) fn save_persisted_pin_stickers(data_dir: &Path, stickers: &[PersistedPinSticker]) {
    let path = data_dir.join(PINNED_STICKERS_FILE);
    if stickers.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let bounded = &stickers[..stickers.len().min(MAX_PERSISTED_STICKERS)];
    let Ok(bytes) = serde_json::to_vec_pretty(bounded) else {
        return;
    };
    if let Err(err) = cbx_engine::write_bytes_atomic(&path, &bytes) {
        tracing::warn!(error = %err, "failed to persist pinned stickers");
    }
}

/// Ensures a restored sticker's logical window origin remains visible across multi-monitor
/// topology changes (e.g. an external display unplugged between restarts).
///
/// When the saved rect already intersects any connected monitor work area (scaled to logical
/// points), the exact multi-monitor origin is preserved; otherwise it is clamped into the nearest
/// connected monitor's work area.
pub(super) fn clamp_restored_sticker_origin(
    origin_x: f32,
    origin_y: f32,
    total_w: f32,
    total_h: f32,
    logical_work_areas: &[(f32, f32, f32, f32)],
) -> (f32, f32) {
    if logical_work_areas.is_empty() {
        return (origin_x, origin_y);
    }
    let min_visible = 36.0_f32;
    let visible_on_any = logical_work_areas.iter().any(|&(l, t, r, b)| {
        let overlap_w = (origin_x + total_w).min(r) - origin_x.max(l);
        let overlap_h = (origin_y + total_h).min(b) - origin_y.max(t);
        overlap_w >= min_visible && overlap_h >= min_visible
    });
    if visible_on_any {
        return (origin_x, origin_y);
    }
    let cx = origin_x + total_w * 0.5;
    let cy = origin_y + total_h * 0.5;
    let nearest = logical_work_areas
        .iter()
        .copied()
        .min_by(|&(al, at, ar, ab), &(bl, bt, br, bb)| {
            let adx = (cx - cx.clamp(al, ar)).abs();
            let ady = (cy - cy.clamp(at, ab)).abs();
            let bdx = (cx - cx.clamp(bl, br)).abs();
            let bdy = (cy - cy.clamp(bt, bb)).abs();
            (adx * adx + ady * ady).total_cmp(&(bdx * bdx + bdy * bdy))
        })
        .unwrap_or(logical_work_areas[0]);
    let (l, t, r, b) = nearest;
    let max_x = (r - total_w).max(l);
    let max_y = (b - total_h).max(t);
    (origin_x.clamp(l, max_x), origin_y.clamp(t, max_y))
}

impl ShellController {
    /// Snapshots all currently open pin stickers (including latest window origins, scale, and
    /// opacity) to `<data_dir>/pinned_stickers.json`.
    pub(super) fn persist_pin_stickers(&self, cx: &mut gpui_kit::App) {
        let mut entries = Vec::with_capacity(self.pin_stickers.len());
        for (_, handle, _, view) in &self.pin_stickers {
            let origin = handle
                .update(cx, |_, window, _| {
                    let b = window.bounds();
                    (f32::from(b.origin.x), f32::from(b.origin.y))
                })
                .ok();
            let v = view.read(cx);
            entries.push(PersistedPinSticker {
                item_id: v.payload.item.summary.id,
                origin_x: origin.map(|(x, _)| x),
                origin_y: origin.map(|(_, y)| y),
                base_w: Some(v.payload.base_w),
                base_h: Some(v.payload.base_h),
                scale: Some(v.scale),
                opacity: Some(v.opacity),
            });
        }
        save_persisted_pin_stickers(self.runtime.data_dir(), &entries);
    }

    /// Reopens any pin stickers persisted from the previous session.
    pub(super) fn restore_persisted_pin_stickers(&mut self, cx: &mut gpui_kit::App) {
        let saved = load_persisted_pin_stickers(self.runtime.data_dir());
        for entry in saved {
            self.open_pin_sticker_with_restore(entry, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_pin_stickers_roundtrip_and_clear_on_empty() {
        let dir =
            std::env::temp_dir().join(format!("cbx_pin_persist_test_{}", std::process::id(),));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&dir);

        let sample = vec![PersistedPinSticker {
            item_id: ClipItemId(42),
            origin_x: Some(120.5),
            origin_y: Some(240.0),
            base_w: Some(320.0),
            base_h: Some(200.0),
            scale: Some(1.25),
            opacity: Some(0.9),
        }];
        save_persisted_pin_stickers(&dir, &sample);
        assert_eq!(load_persisted_pin_stickers(&dir), sample);

        save_persisted_pin_stickers(&dir, &[]);
        assert!(load_persisted_pin_stickers(&dir).is_empty());
        assert!(!dir.join(PINNED_STICKERS_FILE).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_sticker_origin_preserves_connected_secondary_monitor_and_clamps_unplugged() {
        let dual = [(0.0, 25.0, 1440.0, 900.0), (1440.0, 0.0, 3360.0, 1080.0)];
        // Still connected: keep exact coordinates on secondary monitor.
        assert_eq!(
            clamp_restored_sticker_origin(1800.0, 120.0, 300.0, 200.0, &dual),
            (1800.0, 120.0)
        );
        // External monitor unplugged: clamp cleanly into primary monitor.
        let single = [(0.0, 25.0, 1440.0, 900.0)];
        assert_eq!(
            clamp_restored_sticker_origin(1800.0, 120.0, 300.0, 200.0, &single),
            (1140.0, 120.0)
        );
    }
}
