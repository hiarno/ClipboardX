//! Clipboard actions shared by history rows, context menus, and previews.

use std::sync::{Arc, atomic::Ordering};

use cbx_model::{AppConfig, ClipItemId, ClipKind, ClipboardXError};
use gpui_kit::Context;

use super::{HistoryPanel, PanelRequest};
use crate::runtime::paste_executor::prepare_history_paste;

#[derive(Clone, Copy)]
pub(super) enum ClipClipboardAction {
    Paste { shift: bool },
    PastePlain,
    CopyOnly { dismiss: bool },
}

impl ClipClipboardAction {
    const fn copy_only(self) -> bool {
        matches!(self, Self::CopyOnly { .. })
    }
}

impl HistoryPanel {
    pub(super) fn run_clipboard_action(
        &mut self,
        id: ClipItemId,
        kind: Option<ClipKind>,
        action: ClipClipboardAction,
        cx: &mut Context<'_, Self>,
    ) {
        let request = self.runtime.invalidate_history_paste();
        let cfg = self.runtime.snapshot_config();
        let effective_plain = match action {
            ClipClipboardAction::Paste { shift } => self
                .runtime
                .resolve_effective_paste_plain(&cfg, shift, false),
            ClipClipboardAction::PastePlain => true,
            ClipClipboardAction::CopyOnly { .. } => false,
        };
        if kind.is_none_or(|kind| kind == ClipKind::Image) {
            self.spawn_clipboard_action(id, action, request, effective_plain, cfg, cx);
            return;
        }
        match self
            .runtime
            .execute_paste_with_mode(id, effective_plain, action.copy_only())
        {
            Ok(()) => self.complete_clipboard_action(action, cx),
            Err(error) => self.report_clipboard_action_error(error, cx),
        }
    }

    fn spawn_clipboard_action(
        &self,
        id: ClipItemId,
        action: ClipClipboardAction,
        request: u64,
        effective_plain: bool,
        cfg: Arc<AppConfig>,
        cx: &mut Context<'_, Self>,
    ) {
        let os = self.runtime.capabilities().os_kind();
        let data_dir = self.runtime.data_dir().to_path_buf();
        let dual_channel = cfg.portable.dual_channel_image_paste;
        let engine = self.runtime.engine.clone();
        let host = Arc::clone(&self.runtime.host);
        let generation = Arc::clone(&self.runtime.history_paste_gen);
        let sequence = self.runtime.platform.clipboard.sequence_number();
        let target = self.runtime.current_foreground_target();
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let is_current = || generation.load(Ordering::Acquire) == request;
                    if !is_current() {
                        return Ok(false);
                    }
                    let batch = prepare_history_paste(
                        &engine,
                        id,
                        effective_plain,
                        os,
                        dual_channel,
                        &data_dir,
                    )?;
                    if !is_current() {
                        return Ok(false);
                    }
                    host.write_clipboard_batch_if_current(&batch, sequence, &is_current)
                        .map_err(ClipboardXError::from)
                })
                .await;
            let _ = weak.update(cx, |panel, cx| {
                if panel.runtime.history_paste_gen.load(Ordering::Acquire) != request
                    || (!action.copy_only() && panel.runtime.current_foreground_target() != target)
                {
                    return;
                }
                match result {
                    Ok(true) => {
                        panel
                            .runtime
                            .finish_history_paste(id, &cfg, action.copy_only());
                        panel.complete_clipboard_action(action, cx);
                    }
                    Ok(false) => {}
                    Err(error) => panel.report_clipboard_action_error(error, cx),
                }
            });
        })
        .detach();
    }

    fn complete_clipboard_action(
        &mut self,
        action: ClipClipboardAction,
        cx: &mut Context<'_, Self>,
    ) {
        if let ClipClipboardAction::CopyOnly { dismiss } = action {
            self.record_copied_feedback("clip".to_owned(), cx);
            if !dismiss {
                return;
            }
        }
        (self.on_request)(PanelRequest::AfterPaste);
    }

    fn report_clipboard_action_error(
        &mut self,
        error: ClipboardXError,
        cx: &mut Context<'_, Self>,
    ) {
        tracing::warn!(%error, "history clipboard action failed");
        self.show_toast(
            crate::t!("preview.copy_failed_toast", error = error.to_string()).into_owned(),
            cx,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use cbx_model::{CapturedClipboardEvent, ClipboardPayload, PasteActionMode};
    use gpui_kit::{AppContext, TestAppContext, VisualTestContext, px, size};

    use super::super::overlays::ContextMenuSection;
    use super::*;
    use crate::headless_ui_tests::{
        IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime, redraw_headless,
    };

    #[gpui_kit::test]
    fn image_context_menu_defers_clipboard_write_and_preserves_copy_or_paste_feedback(
        cx: &mut TestAppContext,
    ) {
        let _serial_guard = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("image_context_menu_clipboard");
        let runtime = build_test_runtime(&dir).expect("isolated runtime");
        runtime.update_config(|cfg| {
            cfg.window.is_compact_mode = true;
            cfg.portable.paste_mode = PasteActionMode::CopyOnly;
            cfg.portable.paste_plain_text_by_default = false;
            cfg.portable.dual_channel_image_paste = true;
        });
        let (png_bytes, width, height) =
            cbx_platform::encode_rgba8_to_png(2, 2, vec![255; 16]).expect("test PNG");
        runtime
            .engine
            .ingest_event(CapturedClipboardEvent {
                payload: ClipboardPayload::Image {
                    png_bytes,
                    width,
                    height,
                },
                native_formats: Vec::new(),
                source_app_name: None,
                source_app_id: None,
                source_window_title: None,
                captured_at_ms: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .expect("test clock")
                    .as_millis() as i64,
            })
            .expect("ingest image")
            .expect("image clip ID");

        cx.update(gpui_kit::init);
        let after_paste = Rc::new(Cell::new(0));
        let after_paste_sink = Rc::clone(&after_paste);
        let panel_slot = Rc::new(RefCell::new(None));
        let panel_capture = Rc::clone(&panel_slot);
        let rt = Rc::clone(&runtime);
        let handle = cx.open_window(size(px(360.0), px(480.0)), move |window, cx| {
            let view = cx.new(|cx| {
                HistoryPanel::new(
                    rt,
                    Rc::new(move |req| {
                        if matches!(req, PanelRequest::AfterPaste) {
                            after_paste_sink.set(after_paste_sink.get() + 1);
                        }
                    }),
                    window,
                    cx,
                )
            });
            *panel_capture.borrow_mut() = Some(view.clone());
            cbx_ui_primitives::BorderlessWindowRoot::new(view, window, cx)
        });
        let history = panel_slot.borrow_mut().take().expect("history panel");
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        redraw_headless(&mut vcx);

        for (menu_id, after_paste_count) in [("ctx-copy-only", 0), ("ctx-paste", 1)] {
            let prior = ClipboardPayload::Text {
                plain: format!("before {menu_id}"),
            };
            runtime
                .platform
                .write_clipboard(&prior)
                .expect("test write");
            vcx.update(|window, cx| {
                history.update(cx, |panel, cx| {
                    let menu = panel.build_context_menu_for_row(0).expect("image menu");
                    let action = menu
                        .sections
                        .into_iter()
                        .find_map(|section| match section {
                            ContextMenuSection::Item(item) if item.id == menu_id => {
                                Some(item.action)
                            }
                            _ => None,
                        })
                        .expect("clipboard menu action");
                    panel.execute_external_context_action(action, window, cx);
                    assert_eq!(
                        runtime
                            .platform
                            .read_clipboard_snapshot()
                            .expect("test read"),
                        Some(prior.clone()),
                        "image clipboard writes must run after the menu handler returns"
                    );
                    assert_eq!(after_paste.get(), 0);
                });
            });

            vcx.run_until_parked();
            let batch = runtime
                .platform
                .read_clipboard_batch_snapshot()
                .expect("test batch read")
                .expect("image written");
            assert!(matches!(
                batch.primary,
                ClipboardPayload::Image {
                    width: 2,
                    height: 2,
                    ..
                }
            ));
            assert!(
                batch
                    .staged_file_paths
                    .iter()
                    .any(|path| std::path::Path::new(path).is_file())
            );
            assert_eq!(after_paste.get(), after_paste_count);
            if after_paste_count == 0 {
                assert!(vcx.read(|cx| history.read(cx).copied_feedback.is_some()));
            }
        }
        runtime.shutdown_gracefully();
        runtime.engine.shutdown();
    }
}
