//! Coordinates fullscreen detection for both the GPUI and native standby capsules.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use cbx_model::ForegroundWindowToken;
use cbx_platform::{PreparedFullscreenProbe, WindowFocusBackend};

pub(crate) struct FullscreenCapsuleProbe {
    interval: Duration,
    last_started: Option<Instant>,
    pending: Option<PendingProbe>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

struct PendingProbe {
    target: Option<ForegroundWindowToken>,
    result: Receiver<bool>,
}

impl FullscreenCapsuleProbe {
    pub(crate) fn new(interval: Duration) -> Self {
        Self {
            interval,
            last_started: None,
            pending: None,
            wake: None,
        }
    }

    pub(crate) fn set_wakeup(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        self.wake = Some(wake);
    }

    pub(crate) fn invalidate(&mut self) {
        self.last_started = None;
        // Keep the slot occupied until the obsolete query finishes.
        if let Some(pending) = self.pending.as_mut() {
            pending.target = None;
        }
    }

    /// Returns a fresh observation once available. Disabled suppression clears the current state
    /// immediately and invalidates any outstanding observation.
    pub(crate) fn poll(
        &mut self,
        now: Instant,
        enabled: bool,
        focus: &dyn WindowFocusBackend,
    ) -> Option<bool> {
        if !enabled {
            self.invalidate();
            return Some(false);
        }
        if let Some(pending) = &self.pending {
            match pending.result.try_recv() {
                Ok(fullscreen) => {
                    let target = pending.target;
                    self.pending = None;
                    if target.is_some() && target == focus.capture_foreground_window() {
                        return Some(fullscreen);
                    }
                    self.last_started = None;
                }
                Err(TryRecvError::Empty) => return None,
                Err(TryRecvError::Disconnected) => self.pending = None,
            }
        }
        if self
            .last_started
            .is_some_and(|last| now.saturating_duration_since(last) < self.interval)
        {
            return None;
        }
        self.last_started = Some(now);
        match focus.prepare_fullscreen_probe() {
            PreparedFullscreenProbe::Ready(fullscreen) => Some(fullscreen),
            PreparedFullscreenProbe::Background { target, query } => {
                let (tx, result) = mpsc::sync_channel(1);
                let wake = self.wake.clone();
                match thread::Builder::new()
                    .name("clipboardx-fullscreen-probe".to_owned())
                    .spawn(move || {
                        if tx.send(query()).is_ok()
                            && let Some(wake) = wake
                        {
                            wake();
                        }
                    }) {
                    Ok(_) => {
                        self.pending = Some(PendingProbe {
                            target: Some(target),
                            result,
                        });
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "failed to spawn fullscreen probe");
                    }
                }
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

    use super::*;

    struct ProbeFocus {
        target: AtomicIsize,
        prepared: AtomicUsize,
        release_first: Mutex<Option<Receiver<()>>>,
    }

    impl WindowFocusBackend for ProbeFocus {
        fn capture_foreground_window(&self) -> Option<ForegroundWindowToken> {
            Some(ForegroundWindowToken(self.target.load(Ordering::Relaxed)))
        }

        fn prepare_fullscreen_probe(&self) -> PreparedFullscreenProbe {
            if self.prepared.fetch_add(1, Ordering::Relaxed) == 0 {
                let release = self
                    .release_first
                    .lock()
                    .expect("probe lock")
                    .take()
                    .expect("gate");
                PreparedFullscreenProbe::Background {
                    target: self.capture_foreground_window().expect("target"),
                    query: Box::new(move || {
                        release
                            .recv_timeout(Duration::from_secs(3))
                            .expect("release probe");
                        true
                    }),
                }
            } else {
                PreparedFullscreenProbe::Ready(false)
            }
        }
    }

    fn assert_discards_stale_probe(invalidate_config: bool) {
        let (release, gate) = mpsc::channel();
        let (woke, wake_rx) = mpsc::channel();
        let focus = ProbeFocus {
            target: AtomicIsize::new(1),
            prepared: AtomicUsize::new(0),
            release_first: Mutex::new(Some(gate)),
        };
        let interval = Duration::from_millis(500);
        let mut probe = FullscreenCapsuleProbe::new(interval);
        probe.set_wakeup(Arc::new(move || {
            let _ = woke.send(());
        }));
        let now = Instant::now();

        assert_eq!(probe.poll(now, true, &focus), None);
        if invalidate_config {
            assert_eq!(probe.poll(now, false, &focus), Some(false));
        } else {
            focus.target.store(2, Ordering::Relaxed);
        }
        assert_eq!(probe.poll(now + interval, true, &focus), None);
        assert_eq!(focus.prepared.load(Ordering::Relaxed), 1);

        release.send(()).expect("release blocked probe");
        wake_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("wake with result");
        assert_eq!(probe.poll(now + interval, true, &focus), Some(false));
        assert_eq!(focus.prepared.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn fullscreen_probe_stays_nonblocking_and_rejects_a_previous_foreground_target() {
        assert_discards_stale_probe(false);
    }

    #[test]
    fn fullscreen_probe_ignores_results_from_before_suppression_was_disabled() {
        assert_discards_stale_probe(true);
    }
}
