//! Multi-display screenshot overlay session coordinator, permission gate, and sticker helpers.

pub mod actions;
#[cfg(test)]
mod detail_tests;
pub(crate) mod ocr_overlay;
mod ocr_panel;
mod overlay_input;
mod overlay_render;
pub mod overlay_view;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod text_tests;
mod toolbar;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use cbx_model::{
    CapabilityBlockReason, CapabilityState, CapturedDisplayFrame, ClipboardPayload,
    NativeWindowHandle, ScreenshotAction, WindowRole,
};
use cbx_ui_primitives::ensure_embedded_fonts_registered;
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Bounds, Entity, WindowBounds, WindowKind, WindowOptions,
    point, px, size,
};

use crate::image_registry::CachedGpuImage;
use crate::platform_bridge::{
    apply_borderless_window_chrome, extract_native_window_handle, live_capabilities,
    mount_borderless_window_root, resolve_window_role_app_id,
};
use crate::shell::{ShellAction, ShellController};

use self::actions::{
    execute_copy_action, execute_ocr_action, execute_pin_action, execute_save_action,
};
pub(crate) use self::overlay_view::{ScreenshotOutcome, ScreenshotOverlayView};

/// Shared launch parameters across all per-display screenshot overlay windows in one session.
#[derive(Clone)]
struct OverlayLaunchContext {
    window_rects: Vec<cbx_model::ScreenWindowRect>,
    compositor: &'static str,
    session_gen: u64,
    pending_count: Rc<Cell<usize>>,
}

/// Parameters for instantaneously opening a desktop pin sticker from a cropped screenshot region.
pub(crate) struct ScreenshotPinRequest {
    pub(crate) selection: cbx_model::ScreenRect,
    pub(crate) logical_origin: (f32, f32),
    pub(crate) logical_w: f32,
    pub(crate) logical_h: f32,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) bgra_bytes: Vec<u8>,
}

/// Active fullscreen screenshot overlay window tracked on [`ShellController`].
pub(crate) struct OpenScreenshotOverlay {
    pub(crate) handle: AnyWindowHandle,
    pub(crate) native: Option<NativeWindowHandle>,
    pub(crate) view: Entity<ScreenshotOverlayView>,
}

impl ShellController {
    /// Starts a multi-display screenshot session:
    /// 1. Checks [`cbx_model::PlatformCapabilities::screen_capture_state()`] — when blocked,
    ///    shows a clear permission prompt toast and requests permission instead of failing silently.
    /// 2. Captures all displays via `capture_all_displays(true)` and visible window bounds via
    ///    `visible_window_rects(true)`.
    /// 3. Opens one `WindowRole::ScreenshotOverlay` borderless window per display.
    pub(crate) fn start_screenshot_session(&mut self, cx: &mut App) {
        if !self.screenshot_overlays.is_empty() || self.screenshot_opening {
            self.close_all_screenshot_overlays(cx);
            return;
        }

        let caps = live_capabilities();
        match caps.screen_capture_state() {
            CapabilityState::Supported => {}
            CapabilityState::Degraded { reason } => {
                if !self.ensure_screen_recording_permission(reason.locale_key()) {
                    return;
                }
            }
            CapabilityState::Unsupported {
                reason: CapabilityBlockReason::MissingScreenRecordingPermission,
            } => {
                if !self.ensure_screen_recording_permission(
                    CapabilityBlockReason::MissingScreenRecordingPermission.locale_key(),
                ) {
                    return;
                }
            }
            CapabilityState::Unsupported { reason } => {
                let detail = crate::i18n::translate(reason.locale_key());
                self.runtime.push_toast(
                    crate::t!("screenshot.unsupported_toast", reason = detail).into_owned(),
                );
                return;
            }
        }

        self.delayed_screenshot_gen
            .set(self.delayed_screenshot_gen.get().wrapping_add(1));
        self.close_hover_preview(cx);
        self.close_external_context_menu(cx);
        self.close_tray_menu(cx);

        self.screenshot_prev_foreground = self
            .runtime
            .platform
            .window_focus
            .capture_foreground_window();
        self.screenshot_opening = true;
        let session_gen = self.screenshot_session_gen.get().wrapping_add(1);
        self.screenshot_session_gen.set(session_gen);
        ensure_embedded_fonts_registered(cx);
        let compositor = cx.compositor_name();
        let display = Arc::clone(&self.runtime.platform.display);
        let weak_ctrl = self.weak_self.clone();
        cx.spawn(async move |cx| {
            let (mut frames, window_rects, cursor_pos) = cx
                .background_executor()
                .spawn(async move {
                    let (captured, rects) = std::thread::scope(|scope| {
                        let rects_handle = scope.spawn(|| display.visible_window_rects(true));
                        let captured = display.capture_all_displays(true);
                        let rects = rects_handle.join().unwrap_or_default();
                        (captured, rects)
                    });
                    let cursor = display.cursor_screen_pos();
                    (captured, rects, cursor)
                })
                .await;
            cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    return;
                };
                let mut shell = ctrl.borrow_mut();
                if shell.screenshot_session_gen.get() != session_gen {
                    return;
                }
                if frames.is_empty() {
                    shell.screenshot_opening = false;
                    shell.screenshot_prev_foreground = None;
                    tracing::warn!("capture_all_displays returned zero frames");
                    shell
                        .runtime
                        .push_toast(crate::t!("screenshot.capture_empty_toast").into_owned());
                    return;
                }

                let pending_count = Rc::new(Cell::new(frames.len()));
                let focus_idx = cursor_pos
                    .and_then(|pt| {
                        frames.iter().position(|f| {
                            pt.0 >= f.bounds.0
                                && pt.0 < f.bounds.2
                                && pt.1 >= f.bounds.1
                                && pt.1 < f.bounds.3
                        })
                    })
                    .unwrap_or(0);
                if focus_idx > 0 && focus_idx < frames.len() {
                    frames.swap(0, focus_idx);
                }

                let launch = OverlayLaunchContext {
                    window_rects,
                    compositor,
                    session_gen,
                    pending_count,
                };
                let mut frame_iter = frames.into_iter();
                if let Some(primary_frame) = frame_iter.next() {
                    shell.open_single_display_overlay(primary_frame, &launch, true, cx);
                }
                let secondary_frames: Vec<CapturedDisplayFrame> = frame_iter.collect();
                if !secondary_frames.is_empty() {
                    let weak_inner = shell.weak_self.clone();
                    let deferred_launch = launch.clone();
                    cx.defer(move |cx| {
                        let Some(ctrl) = weak_inner.upgrade() else {
                            return;
                        };
                        let mut shell = ctrl.borrow_mut();
                        if shell.screenshot_session_gen.get() != deferred_launch.session_gen {
                            let remaining = deferred_launch
                                .pending_count
                                .get()
                                .saturating_sub(secondary_frames.len());
                            deferred_launch.pending_count.set(remaining);
                            if remaining == 0 {
                                shell.screenshot_opening = false;
                            }
                            return;
                        }
                        for raw_frame in secondary_frames {
                            shell.open_single_display_overlay(
                                raw_frame,
                                &deferred_launch,
                                false,
                                cx,
                            );
                        }
                    });
                }
            });
        })
        .detach();
    }

    fn open_single_display_overlay(
        &mut self,
        mut raw_frame: CapturedDisplayFrame,
        launch: &OverlayLaunchContext,
        focus_this_display: bool,
        cx: &mut App,
    ) {
        let bgra = std::mem::take(&mut raw_frame.bgra_bytes);
        let gpu_image = if bgra.is_empty() {
            None
        } else {
            CachedGpuImage::from_bgra_image(raw_frame.width_px, raw_frame.height_px, bgra)
        };
        let frame = Arc::new(raw_frame);
        let window_rects = launch.window_rects.clone();
        let compositor = launch.compositor;
        let session_gen = launch.session_gen;
        let pending_count = Rc::clone(&launch.pending_count);
        let defer_show = self
            .runtime
            .platform
            .window_frame
            .defers_screenshot_overlay_show();
        let logical_bounds = Bounds::new(
            point(px(frame.logical_x), px(frame.logical_y)),
            size(
                px(frame.logical_width.max(1.0)),
                px(frame.logical_height.max(1.0)),
            ),
        );

        let options = apply_borderless_window_chrome(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(logical_bounds)),
                app_id: resolve_window_role_app_id(compositor, WindowRole::ScreenshotOverlay),
                focus: focus_this_display && !defer_show,
                show: !defer_show,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            compositor,
        );

        let runtime = Rc::clone(&self.runtime);
        let platform = Arc::clone(&self.runtime.platform);
        let action_tx = self.action_tx.clone();
        let action_tx_sel = self.action_tx.clone();
        let wake = Rc::clone(&self.wake_drain);
        let wake_sel = Rc::clone(&self.wake_drain);
        let frame_bounds = frame.bounds;
        let built_view_slot: Rc<RefCell<Option<Entity<ScreenshotOverlayView>>>> =
            Rc::new(RefCell::new(None));
        let built_view_writer = Rc::clone(&built_view_slot);
        let native_slot: Rc<Cell<Option<NativeWindowHandle>>> = Rc::new(Cell::new(None));
        let native_writer = Rc::clone(&native_slot);

        let open_task = cx.open_window(options, move |window, cx| {
            let native = extract_native_window_handle(window);
            native_writer.set(native);
            let on_outcome: Rc<dyn Fn(ScreenshotOutcome)> = Rc::new(move |outcome| {
                let _ = action_tx.send(ShellAction::ScreenshotFinished(outcome));
                wake();
            });
            let on_selection_started: Rc<dyn Fn(u32)> = Rc::new(move |display_id| {
                let _ = action_tx_sel.send(ShellAction::ScreenshotSelectionStarted(display_id));
                wake_sel();
            });
            let view = cx.new(|cx| {
                let mut ov = ScreenshotOverlayView::new_with_gpu_image(
                    runtime,
                    frame,
                    gpu_image,
                    window_rects,
                    on_outcome,
                    window,
                    cx,
                );
                ov.set_on_selection_started(on_selection_started);
                ov
            });
            *built_view_writer.borrow_mut() = Some(view.clone());
            mount_borderless_window_root(view, 0.0, window, cx)
        });

        let weak_ctrl = self.weak_self.clone();
        cx.spawn(async move |cx| {
            let opened = open_task.await;
            let built_view = built_view_slot.borrow_mut().take();
            let opened_native = native_slot.get();
            cx.update(|cx| {
                let remaining = pending_count.get().saturating_sub(1);
                pending_count.set(remaining);

                let Some(ctrl) = weak_ctrl.upgrade() else {
                    if let Ok(handle) = opened {
                        let any: AnyWindowHandle = handle.into();
                        let _ = any.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some(h) = opened_native {
                        platform
                            .window_frame
                            .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                    }
                    return;
                };
                let mut shell = ctrl.borrow_mut();
                if remaining == 0 {
                    shell.screenshot_opening = false;
                }
                if shell.screenshot_session_gen.get() != session_gen {
                    if let Ok(handle) = opened {
                        let any: AnyWindowHandle = handle.into();
                        let _ = any.update(cx, |_, window, cx| {
                            if let Some(v) = &built_view {
                                v.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
                            }
                            window.remove_window();
                        });
                    }
                    if let Some(h) = opened_native {
                        platform
                            .window_frame
                            .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                    }
                    return;
                }

                match (opened, built_view) {
                    (Ok(handle), Some(view)) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .configure_screenshot_overlay_window(h, frame_bounds);
                        }
                        shell.screenshot_overlays.push(OpenScreenshotOverlay {
                            handle: handle.into(),
                            native: opened_native,
                            view,
                        });
                    }
                    (Err(err), _) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                        }
                        tracing::warn!(error = %err, "failed to open screenshot overlay window");
                    }
                    (Ok(_), None) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                        }
                    }
                }
            });
        })
        .detach();
    }

    fn ensure_screen_recording_permission(&self, reason_locale_key: &str) -> bool {
        if self
            .runtime
            .platform
            .display
            .request_screen_recording_permission()
        {
            return true;
        }
        let detail = crate::i18n::translate(reason_locale_key);
        self.runtime.push_toast(
            crate::t!("screenshot.permission_required_toast", reason = detail).into_owned(),
        );
        false
    }

    /// Closes every active screenshot overlay window and explicitly releases all frozen GPU
    /// textures via `release_gpu_image`.
    pub(crate) fn close_all_screenshot_overlays(&mut self, cx: &mut App) {
        self.screenshot_session_gen
            .set(self.screenshot_session_gen.get().wrapping_add(1));
        self.screenshot_opening = false;
        let overlays = std::mem::take(&mut self.screenshot_overlays);
        for overlay in overlays {
            let view = overlay.view.clone();
            let _ = overlay.handle.update(cx, |_, window, cx| {
                view.update(cx, |ov, cx| ov.release_gpu_resources(window, cx));
                window.remove_window();
            });
            if let Some(native) = overlay.native {
                self.runtime
                    .platform
                    .window_frame
                    .unbind_window_role(WindowRole::ScreenshotOverlay, Some(native));
            }
        }
    }

    /// Schedules a screenshot session after `delay_secs` seconds (e.g., 3s / 5s) so users can
    /// open transient OS menus, tooltips, or hover popups before capture freezes the screen.
    pub(crate) fn start_delayed_screenshot_session(&mut self, delay_secs: u8, cx: &mut App) {
        let secs = delay_secs.clamp(1, 15);
        self.close_all_screenshot_overlays(cx);
        self.close_hover_preview(cx);
        self.close_external_context_menu(cx);
        self.close_tray_menu(cx);

        let delay_gen = self.delayed_screenshot_gen.get().wrapping_add(1);
        self.delayed_screenshot_gen.set(delay_gen);
        self.runtime
            .push_toast(crate::t!("screenshot.delayed_toast", secs = secs).into_owned());

        let weak_ctrl = self.weak_self.clone();
        cx.spawn(async move |cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(u64::from(secs)))
                .await;
            cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    return;
                };
                let mut shell = ctrl.borrow_mut();
                if shell.delayed_screenshot_gen.get() != delay_gen {
                    return;
                }
                shell.start_screenshot_session(cx);
            });
        })
        .detach();
    }

    /// Clears selection state on every screenshot overlay except `active_display_id` so
    /// multi-display capture sessions maintain at most one active selection.
    pub(crate) fn clear_sibling_screenshot_selections(
        &mut self,
        active_display_id: u32,
        cx: &mut App,
    ) {
        for overlay in &self.screenshot_overlays {
            let view = overlay.view.clone();
            let _ = overlay.handle.update(cx, |_, window, cx| {
                view.update(cx, |ov, cx| {
                    if ov.frame.display_id != active_display_id {
                        ov.reset_selection_from_sibling(window, cx);
                    }
                });
            });
        }
    }

    fn restore_focus_after_screenshot(&mut self, cx: &mut App) {
        let prev_fg = self.screenshot_prev_foreground.take();
        let platform = Arc::clone(&self.runtime.platform);
        cx.spawn(async move |_| {
            platform.window_frame.relinquish_screenshot_overlay_focus();
            if let Some(token) = prev_fg {
                let _ = platform.window_focus.restore_foreground_window(token);
            }
        })
        .detach();
    }

    /// Handles the terminal outcome from any per-display screenshot overlay.
    pub(crate) fn handle_screenshot_outcome(&mut self, outcome: ScreenshotOutcome, cx: &mut App) {
        self.close_all_screenshot_overlays(cx);
        match outcome {
            ScreenshotOutcome::Cancelled => {
                self.restore_focus_after_screenshot(cx);
            }
            ScreenshotOutcome::DelayRecapture { delay_secs } => {
                self.screenshot_prev_foreground = None;
                self.start_delayed_screenshot_session(delay_secs, cx);
            }
            ScreenshotOutcome::ColorPicked { text } => {
                let payload = ClipboardPayload::Text {
                    plain: text.clone(),
                };
                if let Err(err) = self.runtime.write_clipboard_payload_checked(&payload) {
                    tracing::warn!(error = %err, "screenshot loupe color copy failed");
                    self.runtime.push_toast(
                        crate::t!("screenshot.copy_failed", error = err.to_string()).into_owned(),
                    );
                } else {
                    self.runtime.push_toast(
                        crate::t!("screenshot.color_copied_toast", color = text).into_owned(),
                    );
                }
                self.restore_focus_after_screenshot(cx);
            }
            ScreenshotOutcome::Commit {
                action,
                selection,
                frame,
                annotations,
            } => match action {
                ScreenshotAction::Copy => {
                    execute_copy_action(&self.runtime, frame, selection, annotations);
                    self.restore_focus_after_screenshot(cx);
                }
                ScreenshotAction::Ocr => {
                    execute_ocr_action(&self.runtime, frame, selection, annotations);
                    self.restore_focus_after_screenshot(cx);
                }
                ScreenshotAction::Save => {
                    let has_direct_dir = self
                        .runtime
                        .snapshot_config()
                        .portable
                        .screenshot_save_dir
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty());
                    execute_save_action(&self.runtime, frame, selection, annotations, cx);
                    if has_direct_dir {
                        self.restore_focus_after_screenshot(cx);
                    } else {
                        self.screenshot_prev_foreground = None;
                    }
                }
                ScreenshotAction::Pin => {
                    self.screenshot_prev_foreground = None;
                    execute_pin_action(self, frame, selection, annotations, cx);
                }
                ScreenshotAction::Cancel => {
                    self.restore_focus_after_screenshot(cx);
                }
            },
        }
    }

    /// Pins the most recent clipboard history item as a desktop sticker using the existing
    /// `open_pin_sticker` pipeline.
    pub(crate) fn pin_latest_clipboard(&mut self, cx: &mut App) {
        let snap = self.runtime.render_snapshot();
        if let Some(latest) = snap.clips.first() {
            self.open_pin_sticker(latest.id, cx);
        } else {
            self.runtime
                .push_toast(crate::t!("screenshot.pin_latest_empty_toast").into_owned());
        }
    }

    /// Toggles OS visibility for all open desktop pin-sticker windows via
    /// [`cbx_platform::WindowFrameBackend::set_window_visible`], releasing GPU textures and
    /// unbinding window roles while hidden.
    pub(crate) fn toggle_all_stickers_hidden(&mut self, cx: &mut App) {
        use crate::shell::effect_executor::schedule_pin_sticker_window_bind;

        if self.pin_stickers.is_empty() {
            return;
        }
        self.stickers_hidden = !self.stickers_hidden;
        let visible = !self.stickers_hidden;
        for (_, handle, native, view) in &self.pin_stickers {
            if visible {
                schedule_pin_sticker_window_bind(*native, cx);
                let view = view.clone();
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| v.restore_gpu_resources(window, cx));
                });
                if let Some(h) = *native {
                    let _ = self
                        .runtime
                        .platform
                        .window_frame
                        .set_window_visible(h, true);
                }
            } else {
                let view = view.clone();
                let _ = handle.update(cx, |_, window, cx| {
                    view.update(cx, |v, cx| {
                        v.release_gpu_resources_for_hide(Some(window), cx)
                    });
                });
                if let Some(h) = *native {
                    self.runtime
                        .platform
                        .window_frame
                        .unbind_window_role(WindowRole::PinSticker, Some(h));
                    let _ = self
                        .runtime
                        .platform
                        .window_frame
                        .set_window_visible(h, false);
                }
            }
        }
    }

    /// Releases ghost click-through mode on every open desktop pin-sticker window.
    pub(crate) fn release_all_stickers_click_through(&mut self, cx: &mut App) {
        for (_, handle, native, view) in &self.pin_stickers {
            if let Some(h) = *native {
                let _ = self
                    .runtime
                    .platform
                    .window_frame
                    .set_window_click_through(h, false);
            }
            let view = view.clone();
            let _ = handle.update(cx, |_, _, cx| {
                view.update(cx, |v, cx| v.set_click_through(false, cx));
            });
        }
    }

    /// Opens the existing `PinStickerView` window immediately from a cropped BGRA screenshot
    /// buffer (zero wait for PNG encoding or SQLite/CAS ingest), anchoring the inner 1:1 image
    /// rectangle at the captured physical [`cbx_model::ScreenRect`]. Returns the assigned
    /// `sticker_id` so the background ingest worker can bind the persisted [`cbx_model::ClipItemId`]
    /// asynchronously via [`Self::attach_ingested_clip_to_sticker`].
    pub(crate) fn open_pin_sticker_from_screenshot(
        &mut self,
        req: ScreenshotPinRequest,
        cx: &mut App,
    ) -> u64 {
        let ScreenshotPinRequest {
            selection,
            logical_origin,
            logical_w,
            logical_h,
            width_px,
            height_px,
            bgra_bytes,
        } = req;
        use crate::history::preview::PreparedPreview;
        use crate::shell::effect_executor::schedule_pin_sticker_window_bind;
        use crate::shell::pin_sticker::{
            PIN_WINDOW_MARGIN, PinStickerMode, PinStickerPayload, PinStickerView,
            pin_window_total_size,
        };

        self.close_hover_preview(cx);
        let placeholder_item = cbx_model::ClipItem {
            summary: cbx_model::ClipSummary {
                id: cbx_model::ClipItemId(0),
                content_hash: String::new(),
                kind: cbx_model::ClipKind::Image,
                subtype: cbx_model::SmartSubtype::Plain,
                detected_lang: None,
                preview_text: format!("{width_px}x{height_px}"),
                alias: String::new(),
                ocr_text: String::new(),
                thumb_ref: None,
                source_app_name: Some("ClipboardX".to_owned()),
                is_favorite: false,
                pin_order: None,
                group_id: None,
                use_count: 0,
                byte_size: bgra_bytes.len() as u64,
                meta_json: format!(r#"{{"width":{width_px},"height":{height_px}}}"#),
                created_at_ms: 0,
                updated_at_ms: 0,
                sync_uuid: String::new(),
                derived_text: None,
                has_native_formats: false,
                tags: Vec::new(),
                match_snippet: None,
            },
            full_text: String::new(),
            formats: Vec::new(),
        };
        let prepared = PreparedPreview::from_item(&placeholder_item);
        let source_dims = Some((width_px, height_px));
        let image = CachedGpuImage::from_bgra_image(width_px, height_px, bgra_bytes);

        let base_w = logical_w.max(24.0);
        let base_h = logical_h.max(24.0);
        let (total_w, total_h) = pin_window_total_size(base_w, base_h);
        let scale = if logical_w > 0.5 {
            (selection.2.saturating_sub(selection.0) as f32 / logical_w).clamp(0.5, 4.0)
        } else {
            1.0
        };
        let origin_x = logical_origin.0 - PIN_WINDOW_MARGIN;
        let origin_y = logical_origin.1 - PIN_WINDOW_MARGIN;
        let bounds = WindowBounds::Windowed(Bounds::new(
            point(px(origin_x), px(origin_y)),
            size(total_w, total_h),
        ));

        let sticker_id = self.pin_sticker_seq;
        self.pin_sticker_seq = self.pin_sticker_seq.wrapping_add(1);
        let compositor = cx.compositor_name();
        let options = apply_borderless_window_chrome(
            WindowOptions {
                window_bounds: Some(bounds),
                app_id: resolve_window_role_app_id(compositor, WindowRole::PinSticker),
                focus: true,
                show: true,
                kind: WindowKind::PopUp,
                is_movable: true,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            compositor,
        );

        let mut payload = PinStickerPayload {
            sticker_id,
            item: Rc::new(placeholder_item),
            prepared: Rc::new(prepared),
            image,
            source_dims,
            edited_png: None,
            mode: PinStickerMode::FramelessCapture,
            native_handle: None,
            base_w,
            base_h,
        };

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
            schedule_pin_sticker_window_bind(native, cx);
            let on_close = Rc::new(move |sid: u64, _cx: &mut App| {
                let _ = close_tx.send(sid);
                wake();
            });
            let on_close_all = Rc::new(move |_cx: &mut App| {
                let _ = close_all_tx.send(u64::MAX);
                wake_all();
            });
            let view = cx.new(|cx| {
                PinStickerView::new(runtime, payload, on_close, on_close_all, window, cx)
            });
            *built_view_capture.borrow_mut() = Some(view.clone());
            mount_borderless_window_root(view, cbx_model::LayoutSpec::WINDOW_RADIUS, window, cx)
        });

        let weak_ctrl = self.weak_self.clone();
        cx.spawn(async move |cx| {
            let opened = open_task.await;
            let built_view = built_view_slot.borrow_mut().take();
            let opened_native = opened_native_slot.get();
            cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    if let Ok(handle) = opened {
                        let any: AnyWindowHandle = handle.into();
                        let _ = any.update(cx, |_, window, _| window.remove_window());
                    }
                    if let Some(h) = opened_native {
                        platform
                            .window_frame
                            .unbind_window_role(WindowRole::PinSticker, Some(h));
                    }
                    return;
                };
                let mut shell = ctrl.borrow_mut();
                match (opened, built_view) {
                    (Ok(handle), Some(view)) => {
                        if let Some(h) = opened_native {
                            let moved_logical = platform
                                .window_frame
                                .move_window_logical_origin_to(h, origin_x, origin_y);
                            if !moved_logical {
                                let margin_phys = (PIN_WINDOW_MARGIN * scale).round() as i32;
                                let _ = platform.window_frame.move_window_visual_to(
                                    h,
                                    selection.0.saturating_sub(margin_phys),
                                    selection.1.saturating_sub(margin_phys),
                                );
                            }
                        }
                        shell
                            .pin_stickers
                            .push((sticker_id, handle.into(), opened_native, view));
                        schedule_pin_sticker_window_bind(opened_native, cx);
                    }
                    (Err(err), _) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::PinSticker, Some(h));
                        }
                        tracing::warn!(error = %err, "failed to open pinned screenshot sticker");
                    }
                    (Ok(_), None) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::PinSticker, Some(h));
                        }
                    }
                }
            });
        })
        .detach();
        sticker_id
    }

    /// Binds a newly persisted [`cbx_model::ClipItemId`] to an already-open screenshot sticker.
    /// Returns `true` when the target sticker was found (or the clip could not be loaded), and
    /// `false` if the sticker window open task has not yet finished registering.
    pub(crate) fn attach_ingested_clip_to_sticker(
        &mut self,
        sticker_id: u64,
        item_id: cbx_model::ClipItemId,
        cx: &mut App,
    ) -> bool {
        let Ok(item) = self.runtime.engine.load_cold_clip(item_id) else {
            return true;
        };
        if let Some((_, _, _, view)) = self
            .pin_stickers
            .iter()
            .find(|(sid, _, _, _)| *sid == sticker_id)
        {
            view.update(cx, |sticker, cx| sticker.attach_ingested_item(item, cx));
            self.persist_pin_stickers(cx);
            return true;
        }
        false
    }
}
