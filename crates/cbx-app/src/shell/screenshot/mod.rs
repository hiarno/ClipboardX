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
mod text_box;
#[cfg(test)]
mod text_tests;
mod toolbar;
pub(crate) mod vector_canvas;

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use cbx_model::{
    CapabilityBlockReason, CapabilityDegradeReason, CapabilityState, CapturedDisplayFrame,
    ClipboardPayload, NativeWindowHandle, ScreenshotAction, WindowRole,
};
use cbx_platform_shared::ScreenshotOverlayLayout;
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
    initial_cursor_phys: Option<cbx_model::ScreenPoint>,
    compositor: &'static str,
    session_gen: u64,
    pending_count: Rc<Cell<usize>>,
    enriched_window_rects: Rc<RefCell<Option<Vec<cbx_model::ScreenWindowRect>>>>,
}

/// Parameters for instantaneously opening a desktop pin sticker from a cropped screenshot region.
pub(crate) struct ScreenshotPinRequest {
    pub(crate) selection: cbx_model::ScreenRect,
    pub(crate) logical_origin: (f32, f32),
    pub(crate) logical_w: f32,
    pub(crate) logical_h: f32,
    pub(crate) width_px: u32,
    pub(crate) height_px: u32,
    pub(crate) image: CachedGpuImage,
}

/// Active fullscreen screenshot overlay window tracked on [`ShellController`].
pub(crate) struct OpenScreenshotOverlay {
    pub(crate) handle: AnyWindowHandle,
    pub(crate) native: Option<NativeWindowHandle>,
    pub(crate) view: Entity<ScreenshotOverlayView>,
}

fn set_capture_scale(frame: &mut CapturedDisplayFrame, scale: f32) {
    if !scale.is_finite() || scale <= 0.25 {
        return;
    }
    frame.scale_factor = scale;
    frame.logical_x = frame.bounds.0 as f32 / scale;
    frame.logical_y = frame.bounds.1 as f32 / scale;
    frame.logical_width = frame.width_px as f32 / scale;
    frame.logical_height = frame.height_px as f32 / scale;
}

fn fit_capture_to_display(frame: &mut CapturedDisplayFrame, width: f32, height: f32) {
    if width <= 0.0 || height <= 0.0 {
        return;
    }
    let scale = frame
        .scale_factor
        .max(frame.width_px as f32 / width)
        .max(frame.height_px as f32 / height);
    set_capture_scale(frame, scale);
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
            self.restore_focus_after_screenshot(cx);
            return;
        }

        let caps = live_capabilities();
        match caps.screen_capture_state() {
            CapabilityState::Supported
            | CapabilityState::Degraded {
                reason: CapabilityDegradeReason::RequiresPortalPermission,
            } => {}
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
        let session_gen = self
            .screenshot_session_gen
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        ensure_embedded_fonts_registered(cx);
        let compositor = cx.compositor_name();
        let display = Arc::clone(&self.runtime.platform.display);
        let display_enrich = Arc::clone(&self.runtime.platform.display);
        let weak_ctrl = self.weak_self.clone();
        let enriched_window_rects: Rc<RefCell<Option<Vec<cbx_model::ScreenWindowRect>>>> =
            Rc::new(RefCell::new(None));
        let enriched_slot_for_apply = Rc::clone(&enriched_window_rects);
        cx.spawn(async move |cx| {
            let (mut frames, window_rects, cursor_pos) = cx
                .background_executor()
                .spawn(async move {
                    let (captured, rects) = std::thread::scope(|scope| {
                        let rects_handle = scope.spawn(|| display.fast_visible_window_rects(true));
                        let captured = display.capture_all_displays(true);
                        let rects = rects_handle.join().unwrap_or_default();
                        (captured, rects)
                    });
                    let cursor = display.cursor_screen_pos();
                    (captured, rects, cursor)
                })
                .await;
            let should_enrich = cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    return false;
                };
                let mut shell = ctrl.borrow_mut();
                if shell.screenshot_session_gen.load(Ordering::Acquire) != session_gen {
                    return false;
                }
                if frames.is_empty() {
                    shell.screenshot_opening = false;
                    shell.screenshot_prev_foreground = None;
                    tracing::warn!("capture_all_displays returned zero frames");
                    shell
                        .runtime
                        .push_toast(crate::t!("screenshot.capture_empty_toast").into_owned());
                    return false;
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
                    initial_cursor_phys: cursor_pos,
                    compositor,
                    session_gen,
                    pending_count,
                    enriched_window_rects: Rc::clone(&enriched_window_rects),
                };
                for (idx, raw_frame) in frames.into_iter().enumerate() {
                    shell.open_single_display_overlay(raw_frame, &launch, idx == 0, cx);
                }
                true
            });
            if !should_enrich {
                return;
            }
            let enriched = cx
                .background_executor()
                .spawn(async move { display_enrich.enrich_window_rects_with_ui_elements(true) })
                .await;
            let Some(enriched_rects) = enriched else {
                return;
            };
            cx.update(|cx| {
                let Some(ctrl) = weak_ctrl.upgrade() else {
                    return;
                };
                let shell = ctrl.borrow();
                if shell.screenshot_session_gen.load(Ordering::Acquire) != session_gen {
                    return;
                }
                *enriched_slot_for_apply.borrow_mut() = Some(enriched_rects.clone());
                for overlay in &shell.screenshot_overlays {
                    let rects = enriched_rects.clone();
                    overlay
                        .view
                        .update(cx, |ov, cx| ov.update_window_rects(rects, cx));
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
        let placement = self
            .runtime
            .platform
            .window_frame
            .screenshot_overlay_layout();
        if placement == ScreenshotOverlayLayout::FitDisplay
            && let Some(display) = cx.primary_display()
        {
            let size = display.visible_bounds().size;
            fit_capture_to_display(
                &mut raw_frame,
                f32::from(size.width),
                f32::from(size.height),
            );
        }

        let bgra = std::mem::take(&mut raw_frame.bgra_bytes);
        let gpu_image = if bgra.is_empty() {
            None
        } else {
            CachedGpuImage::from_bgra_image(raw_frame.width_px, raw_frame.height_px, bgra)
        };
        let window_rects = launch.window_rects.clone();
        let initial_cursor_phys = launch.initial_cursor_phys;
        let compositor = launch.compositor;
        let session_gen = launch.session_gen;
        let pending_count = Rc::clone(&launch.pending_count);
        let enriched_slot = Rc::clone(&launch.enriched_window_rects);
        let defer_show = self
            .runtime
            .platform
            .window_frame
            .defers_screenshot_overlay_show();
        let logical_bounds = Bounds::new(
            point(px(raw_frame.logical_x), px(raw_frame.logical_y)),
            size(
                px(raw_frame.logical_width.max(1.0)),
                px(raw_frame.logical_height.max(1.0)),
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
        let frame_bounds = raw_frame.bounds;
        let built_view_slot: Rc<RefCell<Option<Entity<ScreenshotOverlayView>>>> =
            Rc::new(RefCell::new(None));
        let built_view_writer = Rc::clone(&built_view_slot);
        let native_slot: Rc<Cell<Option<NativeWindowHandle>>> = Rc::new(Cell::new(None));
        let native_writer = Rc::clone(&native_slot);

        let open_task = cx.open_window(options, move |window, cx| {
            if placement == ScreenshotOverlayLayout::NativePixelBounds {
                set_capture_scale(&mut raw_frame, window.scale_factor());
            }
            let frame = Arc::new(raw_frame);
            let native = extract_native_window_handle(window);
            native_writer.set(native);
            let on_outcome: Rc<dyn Fn(ScreenshotOutcome)> = Rc::new(move |outcome| {
                let _ = action_tx.send(ShellAction::ScreenshotFinished(session_gen, outcome));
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
                    initial_cursor_phys,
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
            let registered_native = cx.update(|cx| {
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
                    return None;
                };
                let mut shell = ctrl.borrow_mut();
                if shell.screenshot_session_gen.load(Ordering::Acquire) != session_gen {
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
                    return None;
                }

                if remaining == 0 {
                    shell.screenshot_opening = false;
                }
                match (opened, built_view) {
                    (Ok(handle), Some(view)) => {
                        let view_for_enrich = view.clone();
                        shell.screenshot_overlays.push(OpenScreenshotOverlay {
                            handle: handle.into(),
                            native: opened_native,
                            view,
                        });
                        if let Some(rects) = enriched_slot.borrow().as_ref() {
                            let rects = rects.clone();
                            view_for_enrich.update(cx, |ov, cx| ov.update_window_rects(rects, cx));
                        }
                        opened_native
                    }
                    (Err(err), _) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                        }
                        tracing::warn!(error = %err, "failed to open screenshot overlay window");
                        None
                    }
                    (Ok(_), None) => {
                        if let Some(h) = opened_native {
                            platform
                                .window_frame
                                .unbind_window_role(WindowRole::ScreenshotOverlay, Some(h));
                        }
                        None
                    }
                }
            });
            // Configure native overlay geometry/level outside GPUI `AppCell` borrows to avoid
            // Win32 synchronous `WM_MOVE`/`WM_SIZE` re-borrow panics (LESSONS.md #14).
            if let Some(h) = registered_native {
                platform
                    .window_frame
                    .configure_screenshot_overlay_window(h, frame_bounds);
            }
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
        self.screenshot_session_gen.fetch_add(1, Ordering::AcqRel);
        self.screenshot_commit_pending = false;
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
            if let Some(token) = prev_fg {
                // `restore_foreground_window` synchronously relinquishes own key windows before
                // activating `token`; firing async `relinquish_screenshot_overlay_focus` first
                // can race on the main GCD queue and deactivate after restore.
                let _ = platform.window_focus.restore_foreground_window(token);
            } else {
                platform.window_frame.relinquish_screenshot_overlay_focus();
            }
        })
        .detach();
    }

    /// Reopens the committed selection after its requested side effect fails.
    pub(super) fn restore_failed_screenshot_commit(&mut self, cx: &mut App) {
        self.screenshot_commit_pending = false;
        for overlay in &self.screenshot_overlays {
            if overlay
                .view
                .update(cx, |view, cx| view.restore_failed_commit(cx))
                && let Some(native) = overlay.native
            {
                self.runtime
                    .platform
                    .window_frame
                    .focus_screenshot_overlay_window(native);
            }
        }
    }

    /// Handles the terminal outcome from any per-display screenshot overlay.
    pub(crate) fn handle_screenshot_outcome(&mut self, outcome: ScreenshotOutcome, cx: &mut App) {
        if self.screenshot_commit_pending && !matches!(outcome, ScreenshotOutcome::Cancelled) {
            return;
        }
        match outcome {
            ScreenshotOutcome::Cancelled => {
                self.close_all_screenshot_overlays(cx);
                self.restore_focus_after_screenshot(cx);
            }
            ScreenshotOutcome::DelayRecapture { delay_secs } => {
                self.close_all_screenshot_overlays(cx);
                self.screenshot_prev_foreground = None;
                self.start_delayed_screenshot_session(delay_secs, cx);
            }
            ScreenshotOutcome::ColorPicked { text } => {
                self.close_all_screenshot_overlays(cx);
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
                    self.screenshot_commit_pending = true;
                    execute_copy_action(self, frame, selection, annotations, cx);
                }
                ScreenshotAction::Ocr => {
                    self.close_all_screenshot_overlays(cx);
                    execute_ocr_action(&self.runtime, frame, selection, annotations);
                    self.restore_focus_after_screenshot(cx);
                }
                ScreenshotAction::Save => {
                    self.screenshot_commit_pending = true;
                    execute_save_action(self, frame, selection, annotations, cx);
                }
                ScreenshotAction::Pin => {
                    self.screenshot_commit_pending = true;
                    execute_pin_action(self, frame, selection, annotations, cx);
                }
                ScreenshotAction::Cancel => {
                    self.close_all_screenshot_overlays(cx);
                    self.restore_focus_after_screenshot(cx);
                }
            },
        }
    }

    /// Pins the most recent clipboard history item as a desktop sticker using the existing
    /// `open_pin_sticker` pipeline.
    pub(crate) fn pin_latest_clipboard(&mut self, cx: &mut App) {
        match self.runtime.engine.latest_active_clip_id() {
            Ok(Some(id)) => self.open_pin_sticker(id, cx),
            Ok(None) => self
                .runtime
                .push_toast(crate::t!("screenshot.pin_latest_empty_toast").into_owned()),
            Err(err) => {
                tracing::warn!(error = %err, "failed to resolve latest clipboard history item");
                self.runtime.push_toast(
                    crate::t!("screenshot.pin_failed", error = err.to_string()).into_owned(),
                );
            }
        }
    }

    /// Toggles OS visibility for all open desktop pin-sticker windows via
    /// [`cbx_platform::WindowFrameBackend::set_window_visible`], releasing GPU textures and
    /// unbinding window roles while hidden.
    pub(crate) fn toggle_all_stickers_hidden(&mut self, cx: &mut App) {
        use crate::shell::effect_executor::schedule_pin_sticker_window_bind;

        if self.pin_stickers.is_empty() {
            self.stickers_hidden = false;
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
        session_gen: u64,
        on_settled: crate::shell::pin_persistence::PinStickerSettledFn,
        cx: &mut App,
    ) -> u64 {
        let ScreenshotPinRequest {
            selection,
            logical_origin,
            logical_w,
            logical_h,
            width_px,
            height_px,
            image,
        } = req;
        use crate::history::preview::PreparedPreview;
        use crate::shell::pin_persistence::{NativeStickerPosition, PinStickerSpawnSpec};
        use crate::shell::pin_sticker::{
            PIN_WINDOW_MARGIN, PinStickerMode, PinStickerPayload, pin_window_total_size,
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
                byte_size: image
                    .as_bgra_bytes()
                    .map_or(0, |pixels| pixels.len() as u64),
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
        self.pending_sticker_clips.register_opening(sticker_id);

        let payload = PinStickerPayload {
            sticker_id,
            item: Rc::new(placeholder_item),
            prepared: Rc::new(prepared),
            image: Some(image),
            source_dims,
            edited_png: None,
            mode: PinStickerMode::FramelessCapture,
            native_handle: None,
            base_w,
            base_h,
        };

        let margin_phys = (PIN_WINDOW_MARGIN * scale).round() as i32;
        self.spawn_pin_sticker_window(
            PinStickerSpawnSpec {
                sticker_id,
                payload,
                bounds,
                focus: true,
                error_context: "failed to open pinned screenshot sticker",
                init_view: None,
                post_native_move: Some(NativeStickerPosition {
                    origin_x,
                    origin_y,
                    fallback_phys_x: selection.0.saturating_sub(margin_phys),
                    fallback_phys_y: selection.1.saturating_sub(margin_phys),
                }),
                on_registered: None,
                screenshot_session: Some(session_gen),
                on_settled: Some(on_settled),
            },
            cx,
        );
        sticker_id
    }

    /// Binds a newly persisted [`cbx_model::ClipItemId`] to a screenshot sticker.
    ///
    /// If the sticker window is already registered, binds immediately and persists; if its
    /// `cx.open_window` task is still in flight, buffers the ID in `pending_sticker_clips` so
    /// [`ShellController::spawn_pin_sticker_window`] consumes it deterministically on arrival.
    pub(crate) fn attach_ingested_clip_to_sticker(
        &mut self,
        sticker_id: u64,
        item_id: cbx_model::ClipItemId,
        cx: &mut App,
    ) {
        if let Some((_, _, _, view)) = self
            .pin_stickers
            .iter()
            .find(|(sid, _, _, _)| *sid == sticker_id)
        {
            if let Ok(item) = self.runtime.engine.load_cold_clip(item_id) {
                view.update(cx, |sticker, cx| {
                    if sticker.payload.edited_png.is_none()
                        && sticker.payload.item.summary.id.0 == 0
                    {
                        sticker.attach_ingested_item(item, cx);
                    }
                });
                self.persist_pin_stickers(cx);
            }
            return;
        }
        let _ = self
            .pending_sticker_clips
            .record_ingested_for_opening(sticker_id, item_id);
    }
}
