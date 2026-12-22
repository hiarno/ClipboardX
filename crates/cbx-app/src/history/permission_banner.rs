//! Main-panel permission banner: live capability probe, one-click OS authorization jump,
//! and session-local dismiss for missing screen-recording or Accessibility grants.

use std::time::{Duration, Instant};

use cbx_model::{CapabilityBlockReason, CapabilityState, PlatformCapabilities};
use cbx_ui_primitives::{AppIcon, ThemePalette, app_icon, spx};
use gpui_kit::prelude::*;
use gpui_kit::{AnyElement, Context, FontWeight, MouseButton, div, px};

use super::HistoryPanel;

const PERMISSION_CAPABILITY_REFRESH: Duration = Duration::from_secs(2);

/// Missing OS grants that should surface on the main history panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) struct MissingPermissionFlags {
    pub(crate) screen_recording: bool,
    pub(crate) accessibility: bool,
}

impl MissingPermissionFlags {
    pub(crate) const fn any(self) -> bool {
        self.screen_recording || self.accessibility
    }
}

/// Derives which permission banners to show from live [`PlatformCapabilities`].
pub(crate) fn missing_permission_flags(caps: &PlatformCapabilities) -> MissingPermissionFlags {
    let screen_recording = matches!(
        caps.screen_capture_state(),
        CapabilityState::Unsupported {
            reason: CapabilityBlockReason::MissingScreenRecordingPermission
        } | CapabilityState::Degraded { .. }
    ) && !caps.screen_recording_granted;
    MissingPermissionFlags {
        screen_recording,
        accessibility: caps.requires_accessibility_permission(),
    }
}

impl HistoryPanel {
    pub(super) fn refresh_permission_capabilities_if_stale(&mut self) {
        if self.capabilities_checked_at.elapsed() < PERMISSION_CAPABILITY_REFRESH {
            return;
        }
        self.cached_capabilities = crate::platform_bridge::live_capabilities();
        self.capabilities_checked_at = Instant::now();
    }

    pub(super) fn render_permission_banner(
        &self,
        slim_visual: bool,
        ui_scale: f32,
        palette: &ThemePalette,
        cx: &mut Context<'_, Self>,
    ) -> Option<AnyElement> {
        if self.permission_banner_dismissed {
            return None;
        }
        let missing = missing_permission_flags(&self.cached_capabilities);
        if !missing.any() {
            return None;
        }

        let message = match (missing.screen_recording, missing.accessibility) {
            (true, true) => crate::t!("permission.banner_both").into_owned(),
            (true, false) => crate::t!("permission.banner_screen").into_owned(),
            (false, true) => crate::t!("permission.banner_accessibility").into_owned(),
            (false, false) => return None,
        };

        let mut actions = div()
            .flex()
            .items_center()
            .gap(px(spx(ui_scale, 6.0)))
            .flex_shrink_0();

        if missing.screen_recording {
            actions = actions.child(permission_action_btn(
                "main-permission-grant-screen",
                crate::t!("permission.grant_screen").into_owned(),
                ui_scale,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.grant_screen_recording_permission(cx);
                }),
            ));
        }
        if missing.accessibility {
            actions = actions.child(permission_action_btn(
                "main-permission-grant-accessibility",
                crate::t!("permission.grant_accessibility").into_owned(),
                ui_scale,
                palette,
                cx.listener(|this, _, _, cx| {
                    this.grant_accessibility_permission(cx);
                }),
            ));
        }

        Some(
            div()
                .id("main-permission-banner")
                .debug_selector(|| "main-permission-banner".to_owned())
                .w_full()
                .min_h(px(spx(ui_scale, if slim_visual { 28.0 } else { 32.0 })))
                .flex_shrink_0()
                .px(px(spx(ui_scale, 10.0)))
                .py(px(spx(ui_scale, 4.0)))
                .rounded(px(spx(ui_scale, 8.0)))
                .bg(palette.accent_amber_soft)
                .flex()
                .items_center()
                .justify_between()
                .gap(px(spx(ui_scale, 8.0)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(spx(ui_scale, 10.5)))
                        .line_height(px(spx(ui_scale, 14.0)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(palette.accent_amber_ink)
                        .child(message),
                )
                .child(actions)
                .child(
                    div()
                        .id("main-permission-banner-dismiss")
                        .debug_selector(|| "main-permission-banner-dismiss".to_owned())
                        .occlude()
                        .cursor_pointer()
                        .size(px(spx(ui_scale, 18.0)))
                        .rounded(px(spx(ui_scale, 4.0)))
                        .hover(|s| s.bg(palette.bg_surface))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.permission_banner_dismissed = true;
                            cx.notify();
                            cx.stop_propagation();
                        }))
                        .child(app_icon(
                            AppIcon::Close,
                            spx(ui_scale, 10.0),
                            palette.accent_amber_ink,
                        )),
                )
                .into_any_element(),
        )
    }

    fn grant_screen_recording_permission(&mut self, cx: &mut Context<'_, Self>) {
        let granted = self
            .runtime
            .platform
            .display
            .request_screen_recording_permission();
        self.cached_capabilities = crate::platform_bridge::live_capabilities();
        self.capabilities_checked_at = Instant::now();
        if !granted {
            self.runtime
                .push_toast(crate::t!("permission.screen_requested_toast").into_owned());
        }
        cx.notify();
    }

    fn grant_accessibility_permission(&mut self, cx: &mut Context<'_, Self>) {
        let granted = self
            .runtime
            .platform
            .input
            .open_accessibility_permission_settings();
        self.cached_capabilities = crate::platform_bridge::live_capabilities();
        self.capabilities_checked_at = Instant::now();
        if !granted {
            self.runtime
                .push_toast(crate::t!("permission.accessibility_requested_toast").into_owned());
        }
        cx.notify();
    }
}

fn permission_action_btn(
    id: &'static str,
    label: String,
    ui_scale: f32,
    palette: &ThemePalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut gpui_kit::App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .occlude()
        .cursor_pointer()
        .h(px(spx(ui_scale, 20.0)))
        .px(px(spx(ui_scale, 8.0)))
        .rounded(px(spx(ui_scale, 5.0)))
        .bg(palette.accent_amber)
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |ev, window, cx| {
            cx.stop_propagation();
            on_click(ev, window, cx);
        })
        .child(
            div()
                .text_size(px(spx(ui_scale, 10.5)))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(palette.accent_amber_ink)
                .child(label),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_screen_recording_and_accessibility_are_detected_independently() {
        let granted = PlatformCapabilities::macos_cocoa(true);
        assert_eq!(
            missing_permission_flags(&granted),
            MissingPermissionFlags::default()
        );

        let no_screen =
            PlatformCapabilities::macos_cocoa(true).with_screen_recording_granted(false);
        assert_eq!(
            missing_permission_flags(&no_screen),
            MissingPermissionFlags {
                screen_recording: true,
                accessibility: false,
            }
        );

        let no_ax = PlatformCapabilities::macos_cocoa(false);
        assert_eq!(
            missing_permission_flags(&no_ax),
            MissingPermissionFlags {
                screen_recording: false,
                accessibility: true,
            }
        );

        let neither = PlatformCapabilities::macos_cocoa(false).with_screen_recording_granted(false);
        assert_eq!(
            missing_permission_flags(&neither),
            MissingPermissionFlags {
                screen_recording: true,
                accessibility: true,
            }
        );
    }

    #[test]
    fn windows_desktop_never_requests_macos_permission_banner() {
        assert_eq!(
            missing_permission_flags(&PlatformCapabilities::windows_desktop()),
            MissingPermissionFlags::default()
        );
    }
}
