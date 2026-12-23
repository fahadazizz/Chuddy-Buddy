//! The supervisor owns "stop". Every piece of work holds a token from
//! [`Supervisor::token`]; [`Supervisor::stop`] cancels all of them at once and
//! starts a fresh generation, so work started afterwards is unaffected.
//!
//! `stop` is synchronous and lock-light: it runs on the hotkey thread and must
//! return in microseconds. Parts that hold things a token can't reach (the
//! speaker's queued sound, actions mid-gesture) register a listener with
//! [`Supervisor::on_stop`]; listeners run inside `stop`, after the tokens
//! are cancelled, and must return as fast.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Hotkey,
    /// The spoken stop word, heard offline.
    Word,
    /// The voice model asked to stop (its `stop` tool).
    Tool,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopRecord {
    pub reason: StopReason,
    pub at: Instant,
    /// The generation that was cancelled.
    pub generation: u64,
    /// From `stop` being called to every listener having returned.
    pub took: Duration,
}

type Listener = Arc<dyn Fn(StopReason) + Send + Sync>;

pub struct Supervisor {
    inner: Mutex<Inner>,
    listeners: Mutex<Vec<(&'static str, Listener)>>,
}

impl std::fmt::Debug for Supervisor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Supervisor")
            .field("inner", &self.inner)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
struct Inner {
    current: CancellationToken,
    generation: u64,
    last_stop: Option<StopRecord>,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                current: CancellationToken::new(),
                generation: 0,
                last_stop: None,
            }),
            listeners: Mutex::new(Vec::new()),
        }
    }

    /// Runs `f` on every stop, named `name` in the log. It must return in
    /// microseconds (flag, flush, signal), never block.
    pub fn on_stop(&self, name: &'static str, f: impl Fn(StopReason) + Send + Sync + 'static) {
        self.listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push((name, Arc::new(f)));
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        // A panic elsewhere must never disable stop: recover the data.
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A token for new work. It is cancelled by the next [`stop`](Self::stop).
    pub fn token(&self) -> CancellationToken {
        self.lock().current.child_token()
    }

    pub fn generation(&self) -> u64 {
        self.lock().generation
    }

    /// Cancels all current work and returns what was recorded.
    pub fn stop(&self, reason: StopReason) -> StopRecord {
        let at = Instant::now();
        let mut inner = self.lock();
        let old = std::mem::replace(&mut inner.current, CancellationToken::new());
        let generation = inner.generation;
        inner.generation += 1;
        drop(inner);
        old.cancel();
        // A copy, so a listener may register another without deadlocking.
        let listeners: Vec<(&'static str, Listener)> = self
            .listeners
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        for (name, f) in listeners {
            // One failing listener must not keep stop from the others.
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(reason))).is_err() {
                tracing::error!(listener = name, "a stop listener panicked");
            }
        }
        let record = StopRecord {
            reason,
            at,
            generation,
            took: at.elapsed(),
        };
        self.lock().last_stop = Some(record);
        tracing::debug!(
            ?reason,
            generation,
            took_us = record.took.as_micros(),
            "stop"
        );
        record
    }

    pub fn last_stop(&self) -> Option<StopRecord> {
        self.lock().last_stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn stop_cancels_existing_work_only() {
        let sup = Supervisor::new();
        let before = sup.token();
        let child = before.child_token();
        assert_eq!(sup.generation(), 0);
        let rec = sup.stop(StopReason::Hotkey);
        assert!(before.is_cancelled() && child.is_cancelled());
        assert_eq!(rec.generation, 0);
        assert_eq!(sup.generation(), 1);
        assert_eq!(sup.last_stop(), Some(rec));
        let after = sup.token();
        assert!(!after.is_cancelled());
        sup.stop(StopReason::Shutdown);
        assert!(after.is_cancelled());
    }

    #[test]
    fn stop_survives_a_poisoned_lock() {
        let sup = Arc::new(Supervisor::new());
        let s = sup.clone();
        let _ = std::thread::spawn(move || {
            let _guard = s.inner.lock().unwrap();
            panic!("poison");
        })
        .join();
        let t = sup.token();
        sup.stop(StopReason::Hotkey);
        assert!(t.is_cancelled());
    }

    #[test]
    fn every_listener_hears_every_stop_even_if_one_panics() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let sup = Supervisor::new();
        let heard = Arc::new(AtomicU32::new(0));
        let h = heard.clone();
        sup.on_stop("panics", |_| panic!("broken listener"));
        sup.on_stop("counts", move |r| {
            assert_eq!(r, StopReason::Word);
            h.fetch_add(1, Ordering::SeqCst);
        });
        let t = sup.token();
        let rec = sup.stop(StopReason::Word);
        assert!(
            t.is_cancelled(),
            "tokens are cancelled before listeners run"
        );
        assert_eq!(heard.load(Ordering::SeqCst), 1);
        assert_eq!(rec.reason, StopReason::Word);
        sup.stop(StopReason::Word);
        assert_eq!(heard.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_listener_may_register_another_during_stop() {
        let sup = Arc::new(Supervisor::new());
        let s = sup.clone();
        sup.on_stop("registers", move |_| s.on_stop("late", |_| {}));
        sup.stop(StopReason::Hotkey);
        sup.stop(StopReason::Hotkey);
    }

    #[tokio::test]
    async fn waiting_work_wakes_on_stop() {
        let sup = Arc::new(Supervisor::new());
        let token = sup.token();
        let waiter = tokio::spawn(async move { token.cancelled().await });
        tokio::time::sleep(Duration::from_millis(10)).await;
        sup.stop(StopReason::Hotkey);
        tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("woke")
            .unwrap();
    }
}
