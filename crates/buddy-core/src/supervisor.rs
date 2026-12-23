//! The supervisor owns "stop". Every piece of work holds a token from
//! [`Supervisor::token`]; [`Supervisor::stop`] cancels all of them at once and
//! starts a fresh generation, so work started afterwards is unaffected.
//!
//! `stop` is synchronous and lock-light: it runs on the hotkey thread and must
//! return in microseconds.

use std::sync::Mutex;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Hotkey,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StopRecord {
    pub reason: StopReason,
    pub at: Instant,
    /// The generation that was cancelled.
    pub generation: u64,
}

#[derive(Debug)]
pub struct Supervisor {
    inner: Mutex<Inner>,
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
        }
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
        let mut inner = self.lock();
        let at = Instant::now();
        let old = std::mem::replace(&mut inner.current, CancellationToken::new());
        let record = StopRecord {
            reason,
            at,
            generation: inner.generation,
        };
        inner.generation += 1;
        inner.last_stop = Some(record);
        drop(inner);
        old.cancel();
        tracing::debug!(?reason, generation = record.generation, "stop");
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
