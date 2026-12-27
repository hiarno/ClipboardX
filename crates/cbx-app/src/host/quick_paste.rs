//! Zero-GUI headless quick-paste service shared by both `clipboardx-daemon` and `clipboardx`.
//!
//! Resolves 1-based clipboard history slots (`1..=9`, strictly excluding encrypted vault entries),
//! honors per-application plain-text rules and optional dual-channel image staging, writes under
//! self-write loop suppression, records usage, emits optional sound cues, and dispatches verified
//! native paste without spawning any UI window or GPU context.

use std::path::Path;
use std::sync::Arc;

use cbx_engine::{CoreEngineActor, ImagePasteStaging};
use cbx_model::{
    AppConfig, AppPasteFormatMode, ClipboardPayload, ClipboardWriteBatch, ClipboardXError,
    ForegroundWindowToken, PasteActionMode, PlatformCapabilities, SoundCue,
    is_valid_quick_paste_slot,
};
use cbx_platform::{PasteShortcut, PlatformBundle, wait_for_paste_clipboard_read};

use crate::daemon::paste_worker::PasteExecutor;

/// Outcome of a zero-GUI out-of-panel quick-paste slot invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HeadlessQuickPasteOutcome {
    /// Slot was out of `1..=9` range or history currently holds fewer than `slot` items.
    SlotEmpty,
    /// Clipboard was written; synthetic paste skipped (`CopyOnly` mode or unsupported display).
    CopiedOnly,
    /// Clipboard was written; synthetic paste skipped because OS Accessibility permission is absent.
    CopiedMissingAccessibility,
    /// Clipboard write and synthetic paste were enqueued as a single serial task.
    PasteQueued,
}

/// Pure dispatch decision for Stage-2 synthetic auto-paste after Stage-1 clipboard write succeeds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AutoPasteDispatch {
    /// Explicit copy-only invocation or user selected `CopyOnly` paste mode.
    SkipCopyOnly,
    /// Platform supports auto-paste right now; enqueue focus verification and keystroke emission.
    EnqueueVerifyAndPaste,
    /// Auto-paste is blocked solely because OS Accessibility permission has not been granted yet.
    BlockedMissingAccessibility,
    /// Auto-paste is unsupported by the display server (for example pure Wayland without EIS).
    DegradeSilentUnsupported,
}

/// Resolves which [`SoundCue`], if any, should play for an explicit clipboard copy or paste
/// invocation across keyboard shortcuts, mouse clicks, sequential queues, and drag-out actions.
pub(crate) const fn resolve_sound_cue_for_action(
    copy_only: bool,
    paste_mode: PasteActionMode,
    sound_on_copy: bool,
    sound_on_paste: bool,
) -> Option<SoundCue> {
    if copy_only || matches!(paste_mode, PasteActionMode::CopyOnly) {
        if sound_on_copy {
            Some(SoundCue::CopyCaptured)
        } else {
            None
        }
    } else if sound_on_paste {
        Some(SoundCue::PasteDispatched)
    } else {
        None
    }
}

/// Classifies how Stage-2 auto-paste should proceed without hiding missing Accessibility trust.
pub(crate) const fn classify_auto_paste_dispatch(
    copy_only: bool,
    paste_mode: PasteActionMode,
    caps: &PlatformCapabilities,
) -> AutoPasteDispatch {
    if copy_only || !matches!(paste_mode, PasteActionMode::AutoPaste) {
        AutoPasteDispatch::SkipCopyOnly
    } else if caps.auto_paste {
        AutoPasteDispatch::EnqueueVerifyAndPaste
    } else if caps.requires_accessibility_permission() {
        AutoPasteDispatch::BlockedMissingAccessibility
    } else {
        AutoPasteDispatch::DegradeSilentUnsupported
    }
}

/// Combines a matched per-application [`AppPasteFormatMode`] with the global plain-text default
/// and applies `shift_held` as an XOR temporary inversion override.
pub(crate) const fn resolve_app_rule_paste_plain_mode(
    app_format_mode: AppPasteFormatMode,
    global_plain_by_default: bool,
    shift_held: bool,
) -> bool {
    let base_plain = match app_format_mode {
        AppPasteFormatMode::FollowDefault => global_plain_by_default,
        AppPasteFormatMode::ForcePlainText => true,
        AppPasteFormatMode::PreferRichAndNative => false,
    };
    base_plain ^ shift_held
}

/// Stages a PNG file alongside an image clipboard batch when dual-channel image paste is enabled.
pub(crate) fn attach_dual_channel_staged_image(
    batch: &mut ClipboardWriteBatch,
    dual_channel_enabled: bool,
    effective_plain: bool,
    staging_dir: &Path,
) {
    if !dual_channel_enabled || effective_plain {
        return;
    }
    let ClipboardPayload::Image { ref png_bytes, .. } = batch.primary else {
        return;
    };
    match ImagePasteStaging::stage_png(staging_dir, png_bytes) {
        Ok(staged_path) => {
            batch
                .staged_file_paths
                .push(staged_path.to_string_lossy().into_owned());
        }
        Err(err) => {
            tracing::warn!(
                error = %err,
                "dual-channel image paste staging failed; continuing with image-only clipboard write"
            );
        }
    }
}

/// Optional target window/app context supplied when the GUI panel was open and just dismissed.
#[derive(Debug, Clone, Default)]
pub(crate) struct QuickPasteTargetOverride {
    pub(crate) window: Option<ForegroundWindowToken>,
    pub(crate) app_name: Option<String>,
}

/// Executes an out-of-panel `1..=9` history slot paste completely headless (zero GPU/UI).
pub(crate) fn execute_headless_quick_paste_slot(
    engine: &CoreEngineActor,
    platform: &Arc<PlatformBundle>,
    paste_executor: &PasteExecutor,
    cfg: &AppConfig,
    paste_staging_dir: &Path,
    slot: u8,
    target_override: Option<QuickPasteTargetOverride>,
) -> Result<HeadlessQuickPasteOutcome, ClipboardXError> {
    if !is_valid_quick_paste_slot(slot) {
        return Ok(HeadlessQuickPasteOutcome::SlotEmpty);
    }
    let Some(clip_id) = engine.resolve_quick_paste_slot_clip_id(slot)? else {
        return Ok(HeadlessQuickPasteOutcome::SlotEmpty);
    };

    let caps = platform.capabilities();
    let (target_window, active_app) = match target_override {
        Some(ov) => (ov.window, ov.app_name),
        None => {
            if platform.window_focus.is_own_process_foreground() {
                (None, None)
            } else {
                let win = platform.window_focus.capture_foreground_window();
                let app = platform
                    .foreground_app_name()
                    .filter(|name| !name.trim().is_empty());
                (win, app)
            }
        }
    };

    let app_format = platform
        .resolve_foreground_app_paste_format(&cfg.portable.app_paste_rules, active_app.as_deref());
    let effective_plain = resolve_app_rule_paste_plain_mode(
        app_format,
        cfg.portable.paste_plain_text_by_default,
        false,
    );

    let dispatch = classify_auto_paste_dispatch(false, cfg.portable.paste_mode, &caps);
    let cue = resolve_sound_cue_for_action(
        false,
        cfg.portable.paste_mode,
        cfg.portable.sound_on_copy,
        cfg.portable.sound_on_paste,
    );
    let engine = engine.clone();
    let destination_os = caps.os_kind();
    let dual_channel = cfg.portable.dual_channel_image_paste;
    let staging_dir = paste_staging_dir.to_path_buf();
    let move_to_top = cfg.portable.move_to_top_on_use;
    let write_clipboard = move |platform: &PlatformBundle| -> Result<(), ClipboardXError> {
        let mut batch = engine.load_write_batch(clip_id, effective_plain, Some(destination_os))?;
        attach_dual_channel_staged_image(&mut batch, dual_channel, effective_plain, &staging_dir);
        platform.write_clipboard_batch(&batch)?;
        if let Err(error) = engine.enqueue_paste_usage(clip_id, active_app, move_to_top) {
            tracing::warn!(%error, slot, "failed to enqueue quick-paste usage");
        }
        if let Some(cue) = cue {
            platform.system.play_sound_cue(cue);
        }
        Ok(())
    };

    if dispatch == AutoPasteDispatch::EnqueueVerifyAndPaste {
        if target_window.is_some() || !caps.foreground_window_capture {
            let plat = Arc::clone(platform);
            let write = write_clipboard.clone();
            match paste_executor.enqueue(move || {
                if let Err(error) = write(&plat) {
                    tracing::warn!(slot, %error, "quick-paste clipboard write failed");
                    return;
                }
                let result = match target_window {
                    Some(target) => plat.verify_and_paste(target),
                    // Pure Wayland can send a paste chord without an opaque foreground token.
                    None => plat.simulate_paste_with_shortcut(PasteShortcut::PrimaryV),
                };
                match result {
                    Ok(()) => wait_for_paste_clipboard_read(),
                    Err(error) => tracing::warn!(
                        slot,
                        %error,
                        "quick-paste dispatch failed; clipboard remains updated"
                    ),
                }
            }) {
                Ok(()) => return Ok(HeadlessQuickPasteOutcome::PasteQueued),
                Err(error) => tracing::warn!(slot, %error, "failed to enqueue quick-paste worker"),
            }
        } else {
            tracing::debug!(
                slot,
                "quick-paste skipped simulated keystrokes: no external foreground window"
            );
        }
    }

    write_clipboard(platform)?;
    if dispatch == AutoPasteDispatch::BlockedMissingAccessibility {
        Ok(HeadlessQuickPasteOutcome::CopiedMissingAccessibility)
    } else {
        Ok(HeadlessQuickPasteOutcome::CopiedOnly)
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;

    use cbx_model::{
        ClipboardEventHandler, ClipboardWatchMode, HotkeyEventKind, PlatformError, SimulatedKey,
        VaultEntryDraft,
    };
    use cbx_platform::{
        CaptureGate, ClipboardBackend, ClipboardWatchSubscription, ForegroundWindowProbe,
        GlobalHotkeySlots, HotkeyRegistrationIssueCallback, HotkeySubscription, InputBackend,
        SelfWriteSuppressor, SystemBackend, WindowFocusBackend,
    };

    use super::*;

    fn test_temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "cbx_quick_paste_{tag}_{}_{nanos}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&dir);
        dir
    }

    struct SlotPasteFixture {
        clipboard: Mutex<Option<ClipboardPayload>>,
        pasted: mpsc::Sender<Option<ClipboardPayload>>,
    }

    impl ClipboardBackend for SlotPasteFixture {
        fn sequence_number(&self) -> Option<u64> {
            None
        }

        fn has_confidential_marker(&self) -> bool {
            false
        }

        fn native_png_format_name(&self) -> &'static str {
            "PNG"
        }

        fn read_snapshot(&self) -> Result<Option<ClipboardPayload>, PlatformError> {
            Ok(self.clipboard.lock().expect("test clipboard lock").clone())
        }

        fn write_payload(
            &self,
            payload: &ClipboardPayload,
            _: &SelfWriteSuppressor,
        ) -> Result<(), PlatformError> {
            *self.clipboard.lock().expect("test clipboard lock") = Some(payload.clone());
            Ok(())
        }

        fn clear(&self, _: &SelfWriteSuppressor) -> Result<(), PlatformError> {
            *self.clipboard.lock().expect("test clipboard lock") = None;
            Ok(())
        }

        fn start_watcher(
            &self,
            _: CaptureGate,
            _: SelfWriteSuppressor,
            _: ForegroundWindowProbe,
            _: ClipboardEventHandler,
        ) -> Result<Box<dyn ClipboardWatchSubscription>, PlatformError> {
            Err(PlatformError::Unsupported("test clipboard".to_owned()))
        }
    }

    impl InputBackend for SlotPasteFixture {
        fn is_hotkey_modifier_held(&self, _: &str) -> bool {
            false
        }

        fn is_hotkey_main_key_held(&self, _: &str) -> bool {
            false
        }

        fn are_any_modifiers_held(&self) -> bool {
            false
        }

        fn is_left_mouse_button_down(&self) -> bool {
            false
        }

        fn is_any_mouse_button_down(&self) -> bool {
            false
        }

        fn is_accessibility_trusted(&self) -> bool {
            true
        }

        fn send_native_paste_with_shortcut(
            &self,
            _: PasteShortcut,
        ) -> Option<Result<(), PlatformError>> {
            Some(self.read_snapshot().and_then(|payload| {
                self.pasted
                    .send(payload)
                    .map_err(|error| PlatformError::InputSimulation(error.to_string()))
            }))
        }

        fn send_native_key_tap(&self, _: SimulatedKey) -> Option<Result<(), PlatformError>> {
            None
        }

        fn register_global_hotkeys(
            &self,
            _: &GlobalHotkeySlots,
            _: Option<HotkeyEventKind>,
            _: HotkeyRegistrationIssueCallback,
        ) -> Result<Box<dyn HotkeySubscription>, PlatformError> {
            Err(PlatformError::Unsupported("test input".to_owned()))
        }
    }

    impl WindowFocusBackend for SlotPasteFixture {
        fn capture_foreground_window(&self) -> Option<ForegroundWindowToken> {
            Some(ForegroundWindowToken(42))
        }

        fn is_foreground_window(&self, target: ForegroundWindowToken) -> bool {
            self.capture_foreground_window() == Some(target)
        }
    }

    impl SystemBackend for SlotPasteFixture {
        fn detect_capabilities(&self) -> PlatformCapabilities {
            PlatformCapabilities::macos_cocoa(true)
        }

        fn local_utc_offset_seconds(&self) -> i32 {
            0
        }

        fn trim_process_working_set(&self) {}

        fn show_native_confirm_dialog(&self, _: &str, _: &str, _: &str) -> io::Result<bool> {
            Ok(false)
        }

        fn open_external_url(&self, _: &str) -> Result<(), PlatformError> {
            Err(PlatformError::Unsupported("test system".to_owned()))
        }

        fn reveal_file_in_os(&self, _: &str) -> Result<(), PlatformError> {
            Err(PlatformError::Unsupported("test system".to_owned()))
        }
    }

    #[test]
    fn counterexample_rapid_quick_paste_slots_inject_with_their_own_clipboard_contents()
    -> Result<(), Box<dyn std::error::Error>> {
        let (dir, _cleanup) = crate::daemon::launch::smoke_dir(None, "cbx_rapid_slots");
        let paths = cbx_engine::AppPaths::from_root(dir.clone());
        let mut cfg = AppConfig::default();
        cfg.portable.paste_mode = PasteActionMode::AutoPaste;
        cfg.portable.move_to_top_on_use = false;
        let (engine, _creds) = crate::host::storage_worker::spawn_isolated_engine_actor_with_cap(
            &paths,
            cfg.clone(),
            &PlatformCapabilities::macos_cocoa(true),
            true,
            None,
            None,
            || Ok(()),
        )?;
        let first_id = engine.create_text_item("slot-1", "", None)?;
        let second_id = engine.create_text_item("slot-2", "", None)?;
        engine.pin_item(first_id)?;
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(1)?, Some(first_id));
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(2)?, Some(second_id));

        let (pasted, samples) = mpsc::channel();
        let fixture = Arc::new(SlotPasteFixture {
            clipboard: Mutex::new(None),
            pasted,
        });
        let mut platform = PlatformBundle::detect();
        platform.clipboard = fixture.clone();
        platform.input = fixture.clone();
        platform.window_focus = fixture.clone();
        platform.system = fixture;
        let platform = Arc::new(platform);

        let executor = PasteExecutor::new();
        let (release, barrier) = mpsc::channel();
        executor.enqueue(move || {
            let _ = barrier.recv();
        })?;
        for slot in [1, 2] {
            assert_eq!(
                execute_headless_quick_paste_slot(
                    &engine, &platform, &executor, &cfg, &dir, slot, None,
                )?,
                HeadlessQuickPasteOutcome::PasteQueued,
            );
        }
        // The selected ID survives reordering while the worker has not loaded either payload.
        let later_id = engine.create_text_item("later clip", "", None)?;
        engine.pin_item(later_id)?;
        assert_ne!(engine.resolve_quick_paste_slot_clip_id(2)?, Some(second_id));
        engine.set_derived_text(second_id, Some("slot-2 edited while queued".to_owned()))?;
        let (finish, completed) = mpsc::channel();
        executor.enqueue(move || {
            let _ = finish.send(());
        })?;
        drop(executor);
        release.send(())?;

        completed.recv_timeout(Duration::from_secs(5))?;
        let first = samples.try_recv();
        let second = samples.try_recv();
        engine.shutdown();
        assert_eq!(
            [first?, second?],
            ["slot-1", "slot-2 edited while queued"].map(|plain| Some(ClipboardPayload::Text {
                plain: plain.to_owned(),
            })),
        );
        Ok(())
    }

    #[test]
    fn counterexample_quick_paste_slot_resolution_honors_pin_order_and_never_exposes_vault()
    -> Result<(), ClipboardXError> {
        let dir = test_temp_dir("order_vault");
        let paths = cbx_engine::AppPaths::from_root(dir.clone());
        let cfg = AppConfig::default();
        let (engine, _creds) = crate::host::storage_worker::spawn_isolated_engine_actor_with_cap(
            &paths,
            cfg,
            &PlatformCapabilities::windows_desktop(),
            true,
            None,
            None,
            || Ok(()),
        )?;

        // Populate encrypted vault first; quick-paste must strictly ignore vault entries.
        engine.init_vault_with_passphrase(b"test-vault-pass", false)?;
        let _ = engine.create_vault_entry(VaultEntryDraft {
            title: "Production Root".to_owned(),
            username: "root".to_owned(),
            password: "super-secret-password".to_owned(),
            login_url: String::new(),
            category: cbx_model::VaultCategory::default(),
            note: String::new(),
            totp_secret: String::new(),
            auto_submit: false,
        })?;
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(1)?, None);

        // Insert three clips and pin the oldest one so it must take slot 1.
        let id1 = engine.create_text_item("oldest-pinned", "", None)?;
        std::thread::sleep(std::time::Duration::from_millis(2));
        let id2 = engine.create_text_item("middle-item", "", None)?;
        std::thread::sleep(std::time::Duration::from_millis(2));
        let id3 = engine.create_text_item("newest-item", "", None)?;
        let _ = engine.pin_item(id1)?;

        assert_eq!(engine.resolve_quick_paste_slot_clip_id(1)?, Some(id1));
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(2)?, Some(id3));
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(3)?, Some(id2));
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(4)?, None);
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(0)?, None);
        assert_eq!(engine.resolve_quick_paste_slot_clip_id(10)?, None);

        engine.shutdown();
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn property_classify_auto_paste_dispatch_matches_capabilities_and_mode() {
        let caps_matrix = [
            PlatformCapabilities::windows_desktop(),
            PlatformCapabilities::macos_cocoa(true),
            PlatformCapabilities::macos_cocoa(false),
            PlatformCapabilities::linux_x11(),
            PlatformCapabilities::linux_wayland(
                true,
                ClipboardWatchMode::WaylandDataControlEventStream,
            ),
            PlatformCapabilities::linux_wayland(
                false,
                ClipboardWatchMode::WaylandDataControlEventStream,
            )
            .with_wayland_portal_auto_paste(true),
        ];

        for caps in &caps_matrix {
            for mode in [PasteActionMode::AutoPaste, PasteActionMode::CopyOnly] {
                for copy_only in [false, true] {
                    let decision = classify_auto_paste_dispatch(copy_only, mode, caps);
                    if copy_only || mode == PasteActionMode::CopyOnly {
                        assert_eq!(decision, AutoPasteDispatch::SkipCopyOnly);
                    } else if caps.auto_paste {
                        assert_eq!(decision, AutoPasteDispatch::EnqueueVerifyAndPaste);
                    } else if caps.requires_accessibility_permission() {
                        assert_eq!(decision, AutoPasteDispatch::BlockedMissingAccessibility);
                    } else {
                        assert_eq!(decision, AutoPasteDispatch::DegradeSilentUnsupported);
                    }
                }
            }
        }
    }
}
