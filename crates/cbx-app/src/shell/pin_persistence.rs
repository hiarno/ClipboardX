//! Persistent session storage for pinned desktop stickers (`pinned_stickers.json`) so pinned
//! screenshots and clips survive application restarts with their screen coordinates, scale, and
//! opacity intact. Also hosts pin gesture helpers (wheel classification, arrow-key nudge delta,
//! scale/opacity stepping) and the debounced persist scheduler that writes gesture results back
//! through the shell controller.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cbx_model::{ClipItemId, NativeWindowHandle, WindowRole};
use cbx_ui_primitives::ensure_embedded_fonts_registered;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, Entity, Focusable, Window, WindowBounds, WindowKind,
    WindowOptions,
};
use serde::{Deserialize, Serialize};

use crate::platform_bridge::{
    apply_borderless_window_chrome, extract_native_window_handle, mount_borderless_window_root,
    resolve_window_role_app_id,
};
use crate::shell::ShellController;
use crate::shell::effect_executor::schedule_pin_sticker_window_bind;
use crate::shell::pin_sticker::{
    PIN_OPACITY_MAX, PIN_OPACITY_MIN, PIN_OPACITY_PRESETS, PIN_OPACITY_STEP, PIN_SCALE_MAX,
    PIN_SCALE_MIN, PIN_SCALE_STEP, PinStickerPayload, PinStickerView,
};

const PINNED_STICKERS_FILE: &str = "pinned_stickers.json";
const MAX_PERSISTED_STICKERS: usize = 32;

/// Sentinel `sticker_id` routed through the pin close channel requesting a debounced
/// persistence snapshot instead of closing any sticker.
pub(super) const PIN_PERSIST_SIGNAL: u64 = u64::MAX - 1;

/// Debounce window coalescing rapid wheel/keyboard/drag gestures into one persisted snapshot.
const PIN_PERSIST_DEBOUNCE: Duration = Duration::from_millis(400);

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
    #[serde(default)]
    pub(super) rotation_quarter_turns: u8,
    #[serde(default)]
    pub(super) flip_h: bool,
    #[serde(default)]
    pub(super) flip_v: bool,
    #[serde(default)]
    pub(super) frameless: Option<bool>,
}

/// Computes aspect-preserving logical base dimensions `(w_pt, h_pt)` for a frameless image
/// sticker opened from history, dividing physical pixels by `display_scale` so Retina captures
/// open at 1:1 physical crispness rather than double size and extreme aspect ratios never stretch.
pub(super) fn compute_frameless_pin_base_size(
    orig_w: u32,
    orig_h: u32,
    display_scale: f32,
) -> (f32, f32) {
    let safe_scale = if display_scale.is_finite() {
        display_scale.clamp(1.0, 4.0)
    } else {
        1.0
    };
    let lw = (orig_w.max(1) as f32 / safe_scale).max(1.0);
    let lh = (orig_h.max(1) as f32 / safe_scale).max(1.0);
    let max_fit = (960.0 / lw).min(760.0 / lh).min(1.0);
    let mut w = lw * max_fit;
    let mut h = lh * max_fit;
    let longest = w.max(h);
    if longest < 48.0 {
        let up = (48.0 / longest).min(960.0 / w).min(760.0 / h);
        w *= up;
        h *= up;
    }
    (w.round().clamp(24.0, 960.0), h.round().clamp(24.0, 760.0))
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

/// Steps the sticker zoom scale smoothly within `[PIN_SCALE_MIN, PIN_SCALE_MAX]`.
pub(super) fn step_pin_scale(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_SCALE_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_SCALE_MIN, PIN_SCALE_MAX)
}

/// Steps the sticker opacity smoothly within `[PIN_OPACITY_MIN, PIN_OPACITY_MAX]`.
pub(super) fn step_pin_opacity(current: f32, delta_steps: f32) -> f32 {
    let raw = current + delta_steps * PIN_OPACITY_STEP;
    ((raw * 20.0).round() / 20.0).clamp(PIN_OPACITY_MIN, PIN_OPACITY_MAX)
}

/// Cycles clickable opacity presets `100% -> 80% -> 60% -> 40% -> 100%`.
pub(super) fn cycle_pin_opacity(current: f32) -> f32 {
    for preset in PIN_OPACITY_PRESETS {
        if current > preset + 0.03 {
            return preset;
        }
    }
    PIN_OPACITY_PRESETS[0]
}

/// Computes a staggered `(dx, dy)` pixel offset so simultaneous stickers never stack identically.
pub(super) fn next_cascade_offset(seq: u64) -> (f32, f32) {
    let slot = (seq % 6) as f32;
    (slot * 28.0, slot * 28.0)
}

/// Tracks instant screenshot stickers whose window `open_window` task is still in flight so a
/// faster background SQLite/CAS ingest can never drop its persisted [`ClipItemId`] or leak entries.
#[derive(Debug, Default)]
pub(crate) struct PendingStickerClipQueue {
    entries: HashMap<u64, Option<ClipItemId>>,
}

impl PendingStickerClipQueue {
    /// Marks `sticker_id` as currently opening before `cx.open_window` completes.
    pub(super) fn register_opening(&mut self, sticker_id: u64) {
        self.entries.insert(sticker_id, None);
    }

    /// Returns `true` while `sticker_id` is still waiting for its window to register.
    pub(super) fn is_opening(&self, sticker_id: u64) -> bool {
        self.entries.contains_key(&sticker_id)
    }

    /// Buffers `item_id` when `sticker_id` is still in flight; returns `false` if it was already
    /// registered, failed to open, or closed.
    pub(super) fn record_ingested_for_opening(
        &mut self,
        sticker_id: u64,
        item_id: ClipItemId,
    ) -> bool {
        if let Some(slot) = self.entries.get_mut(&sticker_id) {
            *slot = Some(item_id);
            true
        } else {
            false
        }
    }

    /// Removes `sticker_id` once registered and returns any buffered [`ClipItemId`].
    pub(super) fn take_on_registered(&mut self, sticker_id: u64) -> Option<ClipItemId> {
        self.entries.remove(&sticker_id).flatten()
    }

    /// Removes `sticker_id` on close or window-open failure to prevent stale entries.
    pub(super) fn cancel(&mut self, sticker_id: u64) {
        self.entries.remove(&sticker_id);
    }

    /// Drops all in-flight entries when closing every sticker at once.
    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }
}

/// Optional post-registration native placement executed outside GPUI `AppCell` borrows.
#[derive(Debug, Clone, Copy)]
pub(super) struct NativeStickerPosition {
    pub(super) origin_x: f32,
    pub(super) origin_y: f32,
    pub(super) fallback_phys_x: i32,
    pub(super) fallback_phys_y: i32,
}

/// Optional view initializer invoked inside `cx.open_window` after `PinStickerView::new`.
pub(super) type PinStickerInitFn =
    Box<dyn FnOnce(&mut PinStickerView, &mut Window, &mut Context<'_, PinStickerView>)>;

/// Optional shell callback invoked immediately after a sticker registers in `pin_stickers`.
pub(super) type PinStickerRegisteredFn =
    Box<dyn FnOnce(&mut ShellController, u64, &Entity<PinStickerView>, &mut App)>;

/// Optional shell callback invoked after a sticker window opens and completes native placement.
/// The `bool` is `opened_ok`: `true` only when the window was registered into `pin_stickers`.
pub(super) type PinStickerSettledFn = Box<dyn FnOnce(&mut ShellController, u64, bool, &mut App)>;

/// Shared launch specification for both clipboard-history and instant-screenshot pin stickers.
pub(super) struct PinStickerSpawnSpec {
    pub(super) sticker_id: u64,
    pub(super) payload: PinStickerPayload,
    pub(super) bounds: WindowBounds,
    pub(super) focus: bool,
    pub(super) error_context: &'static str,
    pub(super) init_view: Option<PinStickerInitFn>,
    pub(super) post_native_move: Option<NativeStickerPosition>,
    pub(super) on_registered: Option<PinStickerRegisteredFn>,
    pub(super) screenshot_session: Option<u64>,
    pub(super) on_settled: Option<PinStickerSettledFn>,
}

/// Transient gesture state for debounce scheduling and arrow-key nudging across async native moves.
#[derive(Debug, Default)]
pub(super) struct PinGestureState {
    pub(super) persist_gen: u64,
    pub(super) nudge_origin: Option<(f32, f32, Instant)>,
}

/// Snipaste-style interpretation of a scroll-wheel gesture over a pinned sticker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PinWheelAction {
    Annotation,
    Opacity,
    Zoom,
    Passthrough,
}

/// Classifies a wheel event: annotation editing wins, then `Shift`/`Ctrl`/`Cmd` adjusts opacity,
/// then plain wheel zooms directly-zoomable stickers, otherwise the event passes/scrolls through.
pub(super) const fn classify_pin_wheel(
    editing_annotations: bool,
    shift_held: bool,
    ctrl_or_cmd_held: bool,
    directly_zoomable: bool,
) -> PinWheelAction {
    if editing_annotations {
        PinWheelAction::Annotation
    } else if shift_held || ctrl_or_cmd_held {
        PinWheelAction::Opacity
    } else if directly_zoomable {
        PinWheelAction::Zoom
    } else {
        PinWheelAction::Passthrough
    }
}

/// Logical-point delta for arrow-key pin nudging (`1px`, or `10px` with `Shift` held).
pub(super) fn pin_nudge_delta(key: &str, shift_held: bool) -> Option<(f32, f32)> {
    let step = if shift_held { 10.0 } else { 1.0 };
    match key {
        "up" => Some((0.0, -step)),
        "down" => Some((0.0, step)),
        "left" => Some((-step, 0.0)),
        "right" => Some((step, 0.0)),
        _ => None,
    }
}

/// Attaches a bounds/scale observer on `window` so native macOS drags persist updated origins
/// and moving a sticker across 1x <-> 2x displays refreshes its GPU texture resolution.
pub(super) fn attach_sticker_bounds_observer(
    window: &mut Window,
    cx: &mut Context<'_, PinStickerView>,
) -> gpui_kit::Subscription {
    cx.observe_window_bounds(window, |this, window, cx| {
        let next_scale = window.scale_factor();
        let scale_changed = (next_scale - this.last_observed_scale).abs() > 0.05;
        if scale_changed {
            this.last_observed_scale = next_scale;
        }
        let weak = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            let _ = weak.update(cx, |this, cx| {
                if this.payload.item.summary.id.0 > 0 {
                    this.schedule_pin_persist(cx);
                }
                if scale_changed {
                    this.maybe_sync_gpu_resolution_for_scale(window, cx);
                }
            });
        });
    })
}

impl PinStickerView {
    /// Applies persisted scale, opacity, orientation, and mode before triggering initial GPU
    /// texture sizing so restored zoomed/rotated stickers render crisp on the first rebuild.
    #[expect(
        clippy::too_many_arguments,
        reason = "restores all persisted sticker presentation fields atomically before GPU sync"
    )]
    pub(super) fn apply_restored_state(
        &mut self,
        restored_scale: Option<f32>,
        restored_opacity: Option<f32>,
        rotation_quarter_turns: u8,
        flip_h: bool,
        flip_v: bool,
        frameless: Option<bool>,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(s) = restored_scale {
            self.scale = s;
        }
        if let Some(o) = restored_opacity {
            self.opacity = o;
            self.pre_ghost_opacity = o;
        }
        self.rotation_quarter_turns = rotation_quarter_turns % 4;
        self.flip_h = flip_h;
        self.flip_v = flip_v;
        if self.payload.item.summary.kind == cbx_model::ClipKind::Image
            && let Some(is_frameless) = frameless
        {
            self.payload.mode = if is_frameless {
                crate::shell::pin_sticker::PinStickerMode::FramelessCapture
            } else {
                crate::shell::pin_sticker::PinStickerMode::Card
            };
        }
        if self.rotation_quarter_turns != 0 || self.flip_h || self.flip_v {
            self.rebuild_transformed_gpu_image_async(window, cx);
        } else {
            self.sync_initial_gpu_resolution(window, cx);
        }
    }

    /// Schedules a debounced persistence snapshot: rapid wheel zoom, opacity steps, arrow nudges,
    /// and drag-end updates collapse into a single shell-side write 400ms after the last gesture.
    pub(super) fn schedule_pin_persist(&mut self, cx: &mut Context<'_, Self>) {
        self.gesture_state.persist_gen = self.gesture_state.persist_gen.wrapping_add(1);
        let generation = self.gesture_state.persist_gen;
        let on_close = Rc::clone(&self.on_close);
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(PIN_PERSIST_DEBOUNCE).await;
            let _ = weak.update(cx, |this, cx| {
                if this.gesture_state.persist_gen == generation {
                    on_close(PIN_PERSIST_SIGNAL, cx);
                }
            });
        })
        .detach();
    }

    /// Moves the pinned window by one arrow-key step via the platform native handle.
    ///
    /// Guarded off while editing annotations, while a context menu or OCR overlay is open, while
    /// the note textarea owns caret focus, or when command/control modifiers are held.
    pub(super) fn nudge_pin_by_key(
        &mut self,
        key: &str,
        shift_held: bool,
        modifiers_blocked: bool,
        window: &mut Window,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        let note_focused = self
            .note_textarea
            .as_ref()
            .is_some_and(|ta| ta.read(cx).focus_handle(cx).is_focused(window));
        if modifiers_blocked
            || self.editing_annotations
            || self.ocr_overlay.active
            || self.context_menu_window.is_some()
            || note_focused
        {
            return false;
        }
        let Some((dx, dy)) = pin_nudge_delta(key, shift_held) else {
            return false;
        };
        let Some(handle) = self.payload.native_handle else {
            return false;
        };
        let logical_origin = match self.gesture_state.nudge_origin {
            Some((x, y, at)) if at.elapsed() < Duration::from_millis(300) => (x, y),
            _ => {
                let b = window.bounds();
                (f32::from(b.origin.x), f32::from(b.origin.y))
            }
        };
        let next_origin = (logical_origin.0 + dx, logical_origin.1 + dy);
        if self
            .runtime
            .platform
            .window_frame
            .nudge_window_by_logical_delta(handle, dx, dy)
        {
            self.gesture_state.nudge_origin = Some((next_origin.0, next_origin.1, Instant::now()));
            self.schedule_pin_persist(cx);
            cx.notify();
            return true;
        }
        let scale_factor = window.scale_factor();
        let scale = if scale_factor.is_finite() && scale_factor > 0.25 {
            scale_factor
        } else {
            1.0
        };
        let phys_x = (next_origin.0 * scale).round() as i32;
        let phys_y = (next_origin.1 * scale).round() as i32;
        let platform = Arc::clone(&self.runtime.platform);
        cx.spawn(async move |_, _| {
            if !platform
                .window_frame
                .move_window_visual_to(handle, phys_x, phys_y)
            {
                tracing::warn!("failed to move pin sticker");
            }
        })
        .detach();
        self.gesture_state.nudge_origin = Some((next_origin.0, next_origin.1, Instant::now()));
        self.schedule_pin_persist(cx);
        cx.notify();
        true
    }
}

impl ShellController {
    /// Unified window launcher shared by clipboard-history and screenshot pin stickers.
    ///
    /// Handles window chrome, `WindowRole::PinSticker` binding/unbinding, close callbacks,
    /// deterministic binding of any buffered [`PendingStickerClipQueue`] clip ID, and deferred
    /// native positioning outside GPUI `AppCell` borrows.
    pub(super) fn spawn_pin_sticker_window(&mut self, spec: PinStickerSpawnSpec, cx: &mut App) {
        let PinStickerSpawnSpec {
            sticker_id,
            mut payload,
            bounds,
            focus,
            error_context,
            init_view,
            post_native_move,
            on_registered,
            screenshot_session,
            on_settled,
        } = spec;

        self.pending_sticker_clips.register_opening(sticker_id);

        let defer_show = screenshot_session.is_some()
            && self
                .runtime
                .platform
                .window_frame
                .supports_positioned_sticker_show();
        let compositor = cx.compositor_name();
        let options = apply_borderless_window_chrome(
            WindowOptions {
                window_bounds: Some(bounds),
                app_id: resolve_window_role_app_id(compositor, WindowRole::PinSticker),
                focus: focus && !defer_show,
                show: !defer_show,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            compositor,
        );

        let runtime = Rc::clone(&self.runtime);
        let platform = Arc::clone(&self.runtime.platform);
        let close_tx = self.pin_close_tx.clone();
        let close_all_tx = self.pin_close_tx.clone();
        let wake = Rc::clone(&self.wake_drain);
        let wake_all = Rc::clone(&self.wake_drain);
        let built_view_slot: Rc<RefCell<Option<Entity<PinStickerView>>>> =
            Rc::new(RefCell::new(None));
        let built_view_capture = Rc::clone(&built_view_slot);
        let opened_native_slot: Rc<Cell<Option<NativeWindowHandle>>> = Rc::new(Cell::new(None));
        let opened_native_writer = Rc::clone(&opened_native_slot);

        ensure_embedded_fonts_registered(cx);
        let open_task = cx.open_window(options, move |window, cx| {
            let native = extract_native_window_handle(window);
            opened_native_writer.set(native);
            payload.native_handle = native;
            if !defer_show {
                schedule_pin_sticker_window_bind(native, cx);
            }
            let on_close = Rc::new(move |sid: u64, _cx: &mut App| {
                let _ = close_tx.send(sid);
                wake();
            });
            let on_close_all = Rc::new(move |_cx: &mut App| {
                let _ = close_all_tx.send(u64::MAX);
                wake_all();
            });
            let view = cx.new(|cx| {
                let mut v =
                    PinStickerView::new(runtime, payload, on_close, on_close_all, window, cx);
                if let Some(init) = init_view {
                    init(&mut v, window, cx);
                }
                v
            });
            *built_view_capture.borrow_mut() = Some(view.clone());
            mount_borderless_window_root(view, cbx_model::LayoutSpec::WINDOW_RADIUS, window, cx)
        });

        let weak_ctrl = self.weak_self.clone();
        cx.spawn(async move |cx| {
            let opened = open_task.await;
            let built_view = built_view_slot.borrow_mut().take();
            let opened_native = opened_native_slot.get();
            let (registered_native, opened_ok) = cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    if let Ok(handle) = opened {
                        let any: AnyWindowHandle = handle.into();
                        let _ = any.update(cx, |_, window, _| {
                            window.remove_window();
                        });
                    }
                    if let Some(h) = opened_native {
                        platform
                            .window_frame
                            .unbind_window_role(WindowRole::PinSticker, Some(h));
                    }
                    return (None, false);
                };
                let mut shell = ctrl.borrow_mut();
                match (opened, built_view) {
                    (Ok(handle), Some(view)) => {
                        let cancelled = screenshot_session.is_some_and(|session| {
                            shell
                                .screenshot_session_gen
                                .load(std::sync::atomic::Ordering::Acquire)
                                != session
                        });
                        if cancelled || !shell.pending_sticker_clips.is_opening(sticker_id) {
                            shell.pending_sticker_clips.cancel(sticker_id);
                            let any: AnyWindowHandle = handle.into();
                            let _ = any.update(cx, |_, window, _| {
                                window.remove_window();
                            });
                            if let Some(h) = opened_native {
                                platform
                                    .window_frame
                                    .unbind_window_role(WindowRole::PinSticker, Some(h));
                            }
                            tracing::warn!(
                                sticker_id,
                                "pin sticker window closed before registration completed"
                            );
                            return (None, false);
                        }
                        if shell.stickers_hidden {
                            shell.toggle_all_stickers_hidden(cx);
                            shell.stickers_hidden = false;
                        }
                        shell.pin_stickers.push((
                            sticker_id,
                            handle.into(),
                            opened_native,
                            view.clone(),
                        ));
                        if !defer_show {
                            schedule_pin_sticker_window_bind(opened_native, cx);
                        }
                        if let Some(cb) = on_registered {
                            cb(&mut shell, sticker_id, &view, cx);
                        }
                        if let Some(item_id) =
                            shell.pending_sticker_clips.take_on_registered(sticker_id)
                            && let Ok(item) = shell.runtime.engine.load_cold_clip(item_id)
                        {
                            view.update(cx, |sticker, cx| {
                                if sticker.payload.edited_png.is_none()
                                    && sticker.payload.item.summary.id.0 == 0
                                {
                                    sticker.attach_ingested_item(item, cx);
                                }
                            });
                            shell.persist_pin_stickers(cx);
                        }
                        (opened_native, true)
                    }
                    (Err(err), _) => {
                        shell.pending_sticker_clips.cancel(sticker_id);
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::PinSticker, Some(h));
                        }
                        tracing::warn!(error = %err, "{error_context}");
                        (None, false)
                    }
                    (Ok(_), None) => {
                        shell.pending_sticker_clips.cancel(sticker_id);
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::PinSticker, Some(h));
                        }
                        (None, false)
                    }
                }
            });
            // Run native positioning outside GPUI `AppCell` borrows to avoid Win32 synchronous
            // `WM_MOVE`/`WM_SIZE` re-borrow panics (LESSONS.md #14).
            let mut opened_ok = opened_ok;
            if opened_ok && defer_show {
                opened_ok = registered_native
                    .zip(post_native_move)
                    .is_some_and(|(handle, pos)| {
                        platform
                            .window_frame
                            .bind_window_role(WindowRole::PinSticker, handle);
                        platform.window_frame.show_positioned_sticker(
                            handle,
                            pos.origin_x,
                            pos.origin_y,
                            (pos.fallback_phys_x, pos.fallback_phys_y),
                        )
                    });
                if !opened_ok {
                    cx.update(|cx| {
                        if let Some(ctrl) = weak_ctrl.upgrade() {
                            let mut shell = ctrl.borrow_mut();
                            if let Some(index) = shell
                                .pin_stickers
                                .iter()
                                .position(|pin| pin.0 == sticker_id)
                            {
                                let (_, handle, native, _) = shell.pin_stickers.remove(index);
                                let _ = handle.update(cx, |_, window, _| window.remove_window());
                                if let Some(native) = native {
                                    platform
                                        .window_frame
                                        .unbind_window_role(WindowRole::PinSticker, Some(native));
                                }
                            }
                        }
                    });
                }
            } else if let (Some(h), Some(pos)) = (registered_native, post_native_move) {
                let moved_logical = platform.window_frame.move_window_logical_origin_to(
                    h,
                    pos.origin_x,
                    pos.origin_y,
                );
                if !moved_logical {
                    let _ = platform.window_frame.move_window_visual_to(
                        h,
                        pos.fallback_phys_x,
                        pos.fallback_phys_y,
                    );
                }
            }
            if let Some(settled) = on_settled {
                cx.update(|cx| {
                    if let Some(ctrl) = weak_ctrl.upgrade() {
                        settled(&mut ctrl.borrow_mut(), sticker_id, opened_ok, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Snapshots all currently open persisted pin stickers (including latest window origins,
    /// scale, and opacity) to `<data_dir>/pinned_stickers.json`.
    pub(super) fn persist_pin_stickers(&self, cx: &mut gpui_kit::App) {
        let mut entries = Vec::with_capacity(self.pin_stickers.len());
        for (_, handle, _, view) in &self.pin_stickers {
            let v = view.read(cx);
            // Skip instant-pin placeholder stickers whose background SQLite/CAS ingest has not
            // assigned a real `ClipItemId` yet; `attach_ingested_clip_to_sticker` persists them
            // as soon as the item ID arrives.
            if v.payload.item.summary.id.0 <= 0 {
                continue;
            }
            let item_id = v.payload.item.summary.id;
            let base_w = v.payload.base_w;
            let base_h = v.payload.base_h;
            let scale = v.scale;
            let opacity = if v.click_through {
                v.pre_ghost_opacity
            } else {
                v.opacity
            };
            let rotation_quarter_turns = v.rotation_quarter_turns % 4;
            let flip_h = v.flip_h;
            let flip_v = v.flip_v;
            let frameless = (v.payload.item.summary.kind == cbx_model::ClipKind::Image).then_some(
                v.payload.mode == crate::shell::pin_sticker::PinStickerMode::FramelessCapture,
            );
            let origin = handle
                .update(cx, |_, window, _| {
                    let b = window.bounds();
                    (f32::from(b.origin.x), f32::from(b.origin.y))
                })
                .ok();
            entries.push(PersistedPinSticker {
                item_id,
                origin_x: origin.map(|(x, _)| x),
                origin_y: origin.map(|(_, y)| y),
                base_w: Some(base_w),
                base_h: Some(base_h),
                scale: Some(scale),
                opacity: Some(opacity),
                rotation_quarter_turns,
                flip_h,
                flip_v,
                frameless,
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

    /// Drains close, close-all, and debounced persist signals emitted by open pin stickers.
    pub(super) fn drain_pin_sticker_signals(&mut self, cx: &mut gpui_kit::App) {
        while let Ok(closed_sid) = self.pin_close_rx.try_recv() {
            if closed_sid == PIN_PERSIST_SIGNAL {
                self.persist_pin_stickers(cx);
                continue;
            }
            if closed_sid == u64::MAX {
                self.close_all_pin_stickers(cx);
                self.persist_pin_stickers(cx);
                continue;
            }
            self.pending_sticker_clips.cancel(closed_sid);
            let platform = std::sync::Arc::clone(&self.runtime.platform);
            self.pin_stickers.retain(|(sid, _, native, _)| {
                if *sid == closed_sid {
                    if let Some(h) = *native {
                        platform
                            .window_frame
                            .unbind_window_role(cbx_model::WindowRole::PinSticker, Some(h));
                    }
                    false
                } else {
                    true
                }
            });
            if self.pin_stickers.is_empty() {
                self.stickers_hidden = false;
            }
            self.persist_pin_stickers(cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persisted_pin_stickers_roundtrip_and_clear_on_empty() {
        let dir = std::env::temp_dir().join(format!("cbx_pin_persist_test_{}", std::process::id()));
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
            rotation_quarter_turns: 1,
            flip_h: true,
            flip_v: false,
            frameless: Some(true),
        }];
        save_persisted_pin_stickers(&dir, &sample);
        assert_eq!(load_persisted_pin_stickers(&dir), sample);

        let legacy_json = br#"[{"item_id":7,"origin_x":10.0,"origin_y":20.0}]"#;
        let legacy: Vec<PersistedPinSticker> =
            serde_json::from_slice(legacy_json).unwrap_or_default();
        assert_eq!(legacy.len(), 1);
        assert_eq!(legacy[0].rotation_quarter_turns, 0);
        assert!(!legacy[0].flip_h && !legacy[0].flip_v);
        assert_eq!(legacy[0].frameless, None);

        save_persisted_pin_stickers(&dir, &[]);
        assert!(load_persisted_pin_stickers(&dir).is_empty());
        assert!(!dir.join(PINNED_STICKERS_FILE).exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn frameless_pin_base_size_preserves_aspect_ratio_and_divides_retina_scale() {
        // 2x Retina 600x400 capture opens at 300x200pt (not 600x400pt).
        assert_eq!(
            compute_frameless_pin_base_size(600, 400, 2.0),
            (300.0, 200.0)
        );
        // Wide banner preserves aspect ratio instead of clamping width/height independently.
        let (ww, wh) = compute_frameless_pin_base_size(2000, 400, 1.0);
        assert_eq!(ww, 960.0);
        assert!((wh - 192.0).abs() <= 1.0);
        // Tall strip preserves aspect ratio.
        let (tw, th) = compute_frameless_pin_base_size(400, 1800, 1.0);
        assert_eq!(th, 760.0);
        assert!((tw - 169.0).abs() <= 1.0);
        // Tiny image scales up proportionally.
        let (sw, sh) = compute_frameless_pin_base_size(12, 6, 1.0);
        assert_eq!((sw, sh), (48.0, 24.0));
    }

    #[test]
    fn restored_sticker_origin_preserves_connected_secondary_monitor_and_clamps_unplugged() {
        let dual = [(0.0, 25.0, 1440.0, 900.0), (1440.0, 0.0, 3360.0, 1080.0)];
        assert_eq!(
            clamp_restored_sticker_origin(1800.0, 120.0, 300.0, 200.0, &dual),
            (1800.0, 120.0)
        );
        let single = [(0.0, 25.0, 1440.0, 900.0)];
        assert_eq!(
            clamp_restored_sticker_origin(1800.0, 120.0, 300.0, 200.0, &single),
            (1140.0, 120.0)
        );
    }

    #[test]
    fn pin_nudge_delta_and_wheel_classification_follow_snipaste_habits() {
        assert_eq!(pin_nudge_delta("up", false), Some((0.0, -1.0)));
        assert_eq!(pin_nudge_delta("right", false), Some((1.0, 0.0)));
        assert_eq!(pin_nudge_delta("down", true), Some((0.0, 10.0)));
        assert_eq!(pin_nudge_delta("left", true), Some((-10.0, 0.0)));
        assert_eq!(pin_nudge_delta("a", false), None);

        assert_eq!(
            classify_pin_wheel(true, true, false, true),
            PinWheelAction::Annotation
        );
        assert_eq!(
            classify_pin_wheel(false, true, false, true),
            PinWheelAction::Opacity
        );
        assert_eq!(
            classify_pin_wheel(false, false, true, false),
            PinWheelAction::Opacity
        );
        assert_eq!(
            classify_pin_wheel(false, false, false, true),
            PinWheelAction::Zoom
        );
        assert_eq!(
            classify_pin_wheel(false, false, false, false),
            PinWheelAction::Passthrough
        );
    }

    #[test]
    fn pending_sticker_clip_queue_handles_all_race_interleavings_without_leaks() {
        // 1. Ingest finishes before window open registers.
        let mut q = PendingStickerClipQueue::default();
        q.register_opening(1);
        assert!(q.record_ingested_for_opening(1, ClipItemId(99)));
        assert_eq!(q.take_on_registered(1), Some(ClipItemId(99)));
        assert_eq!(q.len(), 0);

        // 2. Window open registers before ingest finishes.
        q.register_opening(2);
        assert_eq!(q.take_on_registered(2), None);
        assert_eq!(q.len(), 0);
        assert!(!q.record_ingested_for_opening(2, ClipItemId(100)));
        assert_eq!(q.len(), 0);

        // 3. Window open fails or sticker closes before ingest finishes.
        q.register_opening(3);
        assert!(q.is_opening(3));
        q.cancel(3);
        assert!(!q.is_opening(3));
        assert!(!q.record_ingested_for_opening(3, ClipItemId(101)));
        assert_eq!(q.len(), 0);

        // 4. Close-all clears all in-flight entries.
        q.register_opening(4);
        q.register_opening(5);
        assert_eq!(q.len(), 2);
        q.clear();
        assert_eq!(q.len(), 0);
    }
}

#[cfg(test)]
#[path = "interrupt_matrix_tests.rs"]
mod interrupt_matrix_tests;
