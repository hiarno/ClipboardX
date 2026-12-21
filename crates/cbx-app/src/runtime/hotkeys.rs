//! Global hotkey slot mutation, OS shortcut re-registration with atomic rollback, and
//! default-binding reset helpers for [`AppRuntime`].

use cbx_model::{AppConfig, HotkeyEventKind, QuickPasteHotkeyPrefix};
use cbx_platform::{GlobalHotkeySlots, is_reserved_system_hotkey, parse_hotkey};

use super::{AppRuntime, HotkeySlot, UiEvent};

impl AppRuntime {
    /// Updates one global hotkey binding, re-registering OS shortcuts immediately and
    /// rolling back to the previous OS registration if the target shortcut is already claimed.
    pub fn update_hotkey(&self, slot: HotkeySlot, new_spec: String) -> Result<(), String> {
        let trimmed = new_spec.trim().to_owned();
        let allow_empty = matches!(slot, HotkeySlot::Screenshot | HotkeySlot::PinClipboard);
        if !(allow_empty && trimmed.is_empty()) {
            parse_hotkey(&trimmed).map_err(|err| err.to_string())?;
            if is_reserved_system_hotkey(&trimmed) {
                return Err(format!(
                    "reserved system security shortcut '{trimmed}' cannot be overridden"
                ));
            }
        }
        let prev = self.snapshot_config();
        let mut next_cfg = (*prev).clone();
        match slot {
            HotkeySlot::Toggle => next_cfg.portable.toggle_hotkey = trimmed,
            HotkeySlot::Compact => next_cfg.portable.compact_hotkey = trimmed,
            HotkeySlot::Pause => next_cfg.portable.pause_hotkey = trimmed,
            HotkeySlot::QueueAdvance => next_cfg.portable.queue_paste_hotkey = trimmed,
            HotkeySlot::Screenshot => next_cfg.portable.screenshot_hotkey = trimmed,
            HotkeySlot::PinClipboard => next_cfg.portable.pin_clipboard_hotkey = trimmed,
        }
        let next_slots = GlobalHotkeySlots::from_config(&next_cfg);
        let prev_slots = GlobalHotkeySlots::from_config(&prev);

        let slot_token = match slot {
            HotkeySlot::Toggle => "toggle",
            HotkeySlot::Compact => "compact",
            HotkeySlot::Pause => "pause",
            HotkeySlot::QueueAdvance => "queue_advance",
            HotkeySlot::Screenshot => "screenshot",
            HotkeySlot::PinClipboard => "pin_clipboard",
        };
        let is_clearing_optional = allow_empty
            && match slot {
                HotkeySlot::Screenshot => next_cfg.portable.screenshot_hotkey.is_empty(),
                HotkeySlot::PinClipboard => next_cfg.portable.pin_clipboard_hotkey.is_empty(),
                _ => false,
            };

        if !self.host.is_remote_daemon() {
            let mut guard = self
                .hotkey_sub
                .lock()
                .map_err(|_| "hotkey mutex poisoned".to_owned())?;
            let required_event = if is_clearing_optional {
                None
            } else {
                Some(match slot {
                    HotkeySlot::Toggle => HotkeyEventKind::TogglePanelPressed,
                    HotkeySlot::Compact => HotkeyEventKind::ToggleCompactPressed,
                    HotkeySlot::Pause => HotkeyEventKind::TogglePausePressed,
                    HotkeySlot::QueueAdvance => HotkeyEventKind::AdvancePasteQueuePressed,
                    HotkeySlot::Screenshot => HotkeyEventKind::ScreenshotPressed,
                    HotkeySlot::PinClipboard => HotkeyEventKind::PinClipboardPressed,
                })
            };
            *guard = None;
            match self.register_hotkeys_with_slot(&next_slots, required_event) {
                Ok(sub) => {
                    *guard = Some(sub);
                }
                Err(err) => {
                    *guard = self.register_hotkeys_with_slot(&prev_slots, None).ok();
                    return Err(err.to_string());
                }
            }
            self.update_config(|c| {
                c.portable.toggle_hotkey = next_cfg.portable.toggle_hotkey;
                c.portable.compact_hotkey = next_cfg.portable.compact_hotkey;
                c.portable.pause_hotkey = next_cfg.portable.pause_hotkey;
                c.portable.queue_paste_hotkey = next_cfg.portable.queue_paste_hotkey;
                c.portable.screenshot_hotkey = next_cfg.portable.screenshot_hotkey;
                c.portable.pin_clipboard_hotkey = next_cfg.portable.pin_clipboard_hotkey;
            });
            return Ok(());
        }

        let _ = self.mutate_config_locked(|c| {
            c.portable.toggle_hotkey = next_cfg.portable.toggle_hotkey.clone();
            c.portable.compact_hotkey = next_cfg.portable.compact_hotkey.clone();
            c.portable.pause_hotkey = next_cfg.portable.pause_hotkey.clone();
            c.portable.queue_paste_hotkey = next_cfg.portable.queue_paste_hotkey.clone();
            c.portable.screenshot_hotkey = next_cfg.portable.screenshot_hotkey.clone();
            c.portable.pin_clipboard_hotkey = next_cfg.portable.pin_clipboard_hotkey.clone();
        });
        let required_token = (!is_clearing_optional).then_some(slot_token);
        if let Err(err) = self.save_config_and_sync_daemon_checked(None, required_token) {
            let _ = self.mutate_config_locked(|c| {
                c.portable.toggle_hotkey = prev.portable.toggle_hotkey.clone();
                c.portable.compact_hotkey = prev.portable.compact_hotkey.clone();
                c.portable.pause_hotkey = prev.portable.pause_hotkey.clone();
                c.portable.queue_paste_hotkey = prev.portable.queue_paste_hotkey.clone();
                c.portable.screenshot_hotkey = prev.portable.screenshot_hotkey.clone();
                c.portable.pin_clipboard_hotkey = prev.portable.pin_clipboard_hotkey.clone();
            });
            self.notify_ui(UiEvent::ConfigUpdated);
            return Err(err);
        }
        let _ = self.engine.update_config((*self.snapshot_config()).clone());
        self.notify_ui(UiEvent::ConfigUpdated);
        Ok(())
    }

    /// Updates the out-of-panel global quick-paste `1..=9` modifier prefix and re-registers OS
    /// shortcuts immediately (rolling back if re-registration fails).
    pub fn update_quick_paste_hotkey_prefix(
        &self,
        next_prefix: QuickPasteHotkeyPrefix,
    ) -> Result<(), String> {
        let prev = self.snapshot_config();
        if prev.portable.quick_paste_hotkey_prefix == next_prefix {
            return Ok(());
        }
        let mut next_cfg = (*prev).clone();
        next_cfg.portable.quick_paste_hotkey_prefix = next_prefix;
        let next_slots = GlobalHotkeySlots::from_config(&next_cfg);
        let prev_slots = GlobalHotkeySlots::from_config(&prev);

        if !self.host.is_remote_daemon() {
            let mut guard = self
                .hotkey_sub
                .lock()
                .map_err(|_| "hotkey mutex poisoned".to_owned())?;
            *guard = None;
            match self.register_hotkeys_with_slot(&next_slots, None) {
                Ok(sub) => *guard = Some(sub),
                Err(err) => {
                    *guard = self.register_hotkeys_with_slot(&prev_slots, None).ok();
                    return Err(err.to_string());
                }
            }
        }

        self.update_config(|c| {
            c.portable.quick_paste_hotkey_prefix = next_prefix;
        });
        Ok(())
    }

    /// Resets all global hotkeys back to platform defaults and re-registers them.
    pub fn reset_default_hotkeys(&self) -> Result<(), String> {
        let defaults = AppConfig::default_for_capabilities(&self.capabilities());
        let prev = self.snapshot_config();
        let default_slots = GlobalHotkeySlots::from_config(&defaults);
        let prev_slots = GlobalHotkeySlots::from_config(&prev);
        if !self.host.is_remote_daemon() {
            let mut guard = self
                .hotkey_sub
                .lock()
                .map_err(|_| "hotkey mutex poisoned".to_owned())?;
            *guard = None;
            match self.register_hotkeys_with_slot(&default_slots, None) {
                Ok(sub) => *guard = Some(sub),
                Err(err) => {
                    *guard = self.register_hotkeys_with_slot(&prev_slots, None).ok();
                    return Err(err.to_string());
                }
            }
        }
        self.update_config(|c| {
            c.portable.toggle_hotkey = defaults.portable.toggle_hotkey;
            c.portable.compact_hotkey = defaults.portable.compact_hotkey;
            c.portable.pause_hotkey = defaults.portable.pause_hotkey;
            c.portable.queue_paste_hotkey = defaults.portable.queue_paste_hotkey;
            c.portable.screenshot_hotkey = defaults.portable.screenshot_hotkey;
            c.portable.pin_clipboard_hotkey = defaults.portable.pin_clipboard_hotkey;
            c.portable.quick_paste_hotkey_prefix = defaults.portable.quick_paste_hotkey_prefix;
        });
        Ok(())
    }
}
