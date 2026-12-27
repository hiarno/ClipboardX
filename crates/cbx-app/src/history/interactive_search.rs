//! Debounced history queries and filter-scoped keyboard activation.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use cbx_engine::{RenderSnapshot, ViewFilterState};
use cbx_model::{ClipItemId, ClipboardXError, FilterTab, StorageError};
use gpui_kit::{Context, Task};

use crate::platform_bridge::supports_trusted_vault_keyring;

use super::actions::search_debounce_delay_ms;
use super::{HistoryPanel, INITIAL_FETCH_LIMIT, PanelRequest};

pub(super) struct InFlightSearch {
    filter: ViewFilterState,
    cancelled: Arc<AtomicBool>,
    reset_scroll: bool,
    anchor: Option<ClipItemId>,
    _task: Task<()>,
}

impl Drop for InFlightSearch {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy)]
pub(super) enum SearchAction {
    PasteSelected { shift: bool },
    PasteSlot(usize),
    CopySelected { dismiss: bool },
}

impl HistoryPanel {
    /// Debounces non-empty edits and submits clear operations immediately.
    pub(super) fn schedule_search_query(&mut self, text: String, cx: &mut Context<'_, Self>) {
        if self.pending_search_query.as_deref() == Some(text.as_str())
            || (self.pending_search_query.is_none() && self.search_query == text)
        {
            return;
        }
        self.reset_search_selection(cx);
        let delay_ms = search_debounce_delay_ms(&text);
        self.pending_search_query = Some(text);
        if delay_ms == 0 {
            self.flush_pending_search(cx);
            return;
        }
        self.search_debounce_task = Some(cx.spawn(async move |weak, cx| {
            cx.background_executor()
                .timer(Duration::from_millis(delay_ms))
                .await;
            let _ = weak.update(cx, |panel, cx| {
                panel.flush_pending_search(cx);
            });
        }));
    }

    /// Starts the latest debounced query immediately without waiting for the engine.
    pub(crate) fn flush_pending_search(&mut self, cx: &mut Context<'_, Self>) -> bool {
        self.search_debounce_task = None;
        let next = if let Some(pending) = self.pending_search_query.take() {
            pending
        } else {
            let live_text = self.search_input.read(cx).value().to_string();
            if live_text == self.search_query {
                return false;
            }
            live_text
        };
        self.submit_text_search(next, cx);
        true
    }

    pub(super) fn submit_text_search(&mut self, next: String, cx: &mut Context<'_, Self>) {
        self.reset_search_selection(cx);
        self.pending_search_query = None;
        self.search_debounce_task = None;
        self.search_query = next;
        self.fetch_limit = INITIAL_FETCH_LIMIT;
        self.start_interactive_search(self.view_filter(), true, None, cx);
    }

    fn reset_search_selection(&mut self, cx: &mut Context<'_, Self>) {
        self.search_in_flight = None;
        self.deferred_search_action = None;
        self.list_query_error = None;
        self.list_invalid_regex = None;
        self.multi_selection.clear();
        if !self.rows.is_empty() {
            self.total_count = 0;
            self.replace_history_rows(Vec::new(), true, None, cx);
        }
        if self.external_context_anchor_row.take().is_some() {
            (self.on_request)(PanelRequest::CloseExternalContextMenu);
        }
        cx.notify();
    }

    pub(super) fn search_is_pending(&self) -> bool {
        self.pending_search_query.is_some() || self.search_in_flight.is_some()
    }

    pub(super) fn start_interactive_search(
        &mut self,
        filter: ViewFilterState,
        reset_scroll: bool,
        anchor: Option<ClipItemId>,
        cx: &mut Context<'_, Self>,
    ) {
        if let Some(current) = self.search_in_flight.as_mut()
            && current.filter == filter
        {
            if reset_scroll {
                current.reset_scroll = true;
                current.anchor = None;
            }
            return;
        }
        self.search_in_flight = None;
        self.deferred_search_action = None;
        if !filter.search_query.trim().is_empty() || filter.limit > 200 {
            self.runtime.expand_hot_index_if_needed();
        }
        let try_unlock_trusted = filter.active_tab == FilterTab::Accounts
            && supports_trusted_vault_keyring()
            && !self.runtime.render_snapshot().vault_unlocked;
        let cancelled = Arc::new(AtomicBool::new(false));
        let (reply, receiver) = async_channel::bounded(1);
        if let Err(err) = self.runtime.engine.search(
            filter.clone(),
            Arc::clone(&cancelled),
            try_unlock_trusted,
            move |result| {
                let _ = reply.try_send(result);
            },
        ) {
            self.apply_history_snapshot(
                &self.runtime.render_snapshot(),
                Some(err),
                reset_scroll,
                anchor,
                cx,
            );
            return;
        }

        let request = Arc::clone(&cancelled);
        let task = cx.spawn(async move |weak, cx| {
            let result = receiver.recv().await.unwrap_or_else(|_| {
                Err(ClipboardXError::Storage(StorageError::Database(
                    "history search actor disconnected".to_owned(),
                )))
            });
            let _ = weak.update(cx, |panel, cx| {
                panel.complete_interactive_search(&request, result, cx);
            });
        });
        self.search_in_flight = Some(InFlightSearch {
            filter,
            cancelled,
            reset_scroll,
            anchor,
            _task: task,
        });
        cx.notify();
    }

    fn complete_interactive_search(
        &mut self,
        request: &Arc<AtomicBool>,
        result: Result<Option<Arc<RenderSnapshot>>, ClipboardXError>,
        cx: &mut Context<'_, Self>,
    ) {
        if !self
            .search_in_flight
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(&current.cancelled, request))
        {
            return;
        }
        let Some(search) = self.search_in_flight.take() else {
            return;
        };
        let action = self.deferred_search_action.take();
        let latest = self.runtime.render_snapshot();
        let (snapshot, error) = match result {
            Ok(None) => return,
            Ok(Some(snapshot)) => {
                // Mutations queued behind the search can publish a newer snapshot before GPUI wakes.
                let snapshot = if latest.revision > snapshot.revision
                    && latest.matches_view_filter(&search.filter)
                {
                    latest
                } else {
                    snapshot
                };
                (snapshot, None)
            }
            Err(err) => (latest, Some(err)),
        };
        self.apply_history_snapshot(&snapshot, error, search.reset_scroll, search.anchor, cx);
        if let Some(action) = action
            && snapshot.matches_view_filter(&self.view_filter())
            && self.list_query_error.is_none()
        {
            self.perform_search_action(action, cx);
        }
    }

    pub(super) fn run_search_action(
        &mut self,
        action: SearchAction,
        cx: &mut Context<'_, Self>,
    ) -> bool {
        self.flush_pending_search(cx);
        if self.search_is_pending() {
            self.deferred_search_action = Some(action);
            return true;
        }
        self.perform_search_action(action, cx)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use cbx_engine::EngineCommand;
    use cbx_model::{ClipboardPayload, PasteActionMode};
    use gpui_kit::{TestAppContext, VisualTestContext, px, size};

    use super::*;
    use crate::headless_ui_tests::{
        IsolatedTestDir, acquire_headless_ui_test_lock, build_test_runtime, redraw_headless,
    };

    #[gpui_kit::test]
    fn search_keeps_the_ui_responsive_and_enter_uses_only_the_latest_results(
        cx: &mut TestAppContext,
    ) {
        let _serial = acquire_headless_ui_test_lock();
        let dir = IsolatedTestDir::new("async_latest_search");
        let runtime = build_test_runtime(&dir).expect("isolated runtime");
        runtime.update_config(|cfg| cfg.portable.paste_mode = PasteActionMode::CopyOnly);
        let latest = "winning-search-text";
        for text in ["superseded-search-text", latest, "unrelated text"] {
            runtime
                .engine
                .create_text_item(text, "", None)
                .expect("seed clip");
        }
        let original = ClipboardPayload::Text {
            plain: "original clipboard".to_owned(),
        };
        runtime
            .platform
            .write_clipboard(&original)
            .expect("fixture clipboard");
        cx.update(gpui_kit::init);
        let rt = std::rc::Rc::clone(&runtime);
        let handle = cx.open_window(size(px(760.0), px(520.0)), move |window, cx| {
            HistoryPanel::new(rt, std::rc::Rc::new(|_| {}), window, cx)
        });
        let mut vcx = VisualTestContext::from_window(handle.into(), cx);
        redraw_headless(&mut vcx);
        let panel = handle.root(&mut vcx).expect("history root");

        let held = Arc::new(AtomicBool::new(true));
        let held_in_actor = Arc::clone(&held);
        let (release, gate) = mpsc::channel();
        runtime
            .engine
            .send(EngineCommand::Task(Box::new(move |_| {
                let _ = gate.recv_timeout(Duration::from_secs(2));
                held_in_actor.store(false, Ordering::Release);
            })))
            .expect("hold search worker");

        vcx.update(|_, cx| {
            panel.update(cx, |view, cx| {
                view.schedule_search_query("superseded-search".to_owned(), cx);
                view.activate_selected(false, cx);
                view.schedule_search_query("winning-search".to_owned(), cx);
                view.activate_selected(false, cx);
                assert!(view.search_is_pending());
            });
        });
        assert!(
            held.load(Ordering::Acquire),
            "the UI waited on the search worker"
        );
        assert_eq!(
            runtime
                .platform
                .read_clipboard_snapshot()
                .expect("original clipboard"),
            Some(original)
        );
        release.send(()).expect("release search worker");
        runtime.engine.sync_barrier().expect("search result ready");
        vcx.run_until_parked();
        assert_eq!(
            runtime
                .platform
                .read_clipboard_snapshot()
                .expect("latest clipboard"),
            Some(ClipboardPayload::Text {
                plain: latest.to_owned()
            })
        );
        assert!(vcx.read(|cx| !panel.read(cx).search_is_pending()));
        runtime.shutdown_gracefully();
        runtime.engine.shutdown();
    }
}
