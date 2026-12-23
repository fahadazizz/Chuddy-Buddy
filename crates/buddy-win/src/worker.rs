//! A dedicated thread per OS service (capture, UI Automation, OCR), with a
//! watchdog. COM and Direct3D objects are created on the thread and never leave
//! it. If a call doesn't finish in time, the caller gets `Timeout` and the next
//! call starts a fresh thread, so one frozen app can't freeze Buddy. A stuck
//! thread exits by itself once its call returns.
//!
//! Dropping a worker shuts its threads down and waits (briefly) until they
//! have released their OS objects. Without that wait the process can exit
//! while a thread is still releasing COM objects, which crashed or hung the
//! process at exit (tests/clean_exit.rs).

use std::fmt;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorkerError {
    #[error("{name} didn't answer within {after:?}")]
    Timeout { name: &'static str, after: Duration },
    #[error("{name} couldn't start: {reason}")]
    Init { name: &'static str, reason: String },
    #[error("{name} failed unexpectedly")]
    Crashed { name: &'static str },
}

type Job<S> = Box<dyn FnOnce(Result<&mut S, &str>) + Send>;
type Init<S> = Arc<dyn Fn() -> Result<S, String> + Send + Sync>;

/// Longest a dropped worker waits for its threads to release their state.
/// Only a thread stuck inside a frozen OS call takes this long.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// A running thread: its job queue, and a channel that closes once the thread
/// has dropped its state and is about to end.
struct Thread<S> {
    jobs: mpsc::Sender<Job<S>>,
    done: mpsc::Receiver<()>,
}

struct Threads<S> {
    /// Tagged with a generation so a retired thread can't knock out its replacement.
    generation: u64,
    live: Option<Thread<S>>,
    /// Threads replaced after a timeout, panic or failed start; still waited
    /// for (briefly) when the worker is dropped.
    retired: Vec<mpsc::Receiver<()>>,
}

pub struct Worker<S> {
    name: &'static str,
    init: Init<S>,
    threads: Mutex<Threads<S>>,
}

impl<S> fmt::Debug for Worker<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Worker").field("name", &self.name).finish()
    }
}

impl<S: 'static> Worker<S> {
    /// `init` runs on the new thread each time one starts.
    pub fn new(
        name: &'static str,
        init: impl Fn() -> Result<S, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            name,
            init: Arc::new(init),
            threads: Mutex::new(Threads {
                generation: 0,
                live: None,
                retired: Vec::new(),
            }),
        }
    }

    fn sender(&self) -> Result<(u64, mpsc::Sender<Job<S>>), WorkerError> {
        let mut t = self.threads.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(live) = t.live.as_ref() {
            return Ok((t.generation, live.jobs.clone()));
        }
        let (jobs, queue) = mpsc::channel::<Job<S>>();
        let (finished, done) = mpsc::channel::<()>();
        let init = self.init.clone();
        std::thread::Builder::new()
            .name(format!("buddy-{}", self.name))
            .spawn(move || {
                let mut state = init();
                // Ends when every sender is gone: the worker was replaced or dropped.
                for job in queue {
                    match &mut state {
                        Ok(s) => job(Ok(s)),
                        Err(e) => job(Err(e)),
                    }
                }
                // Release the OS objects here, on their own thread, and only
                // then report that this thread is done.
                drop(state);
                drop(finished);
            })
            .map_err(|_| WorkerError::Crashed { name: self.name })?;
        t.generation += 1;
        t.live = Some(Thread {
            jobs: jobs.clone(),
            done,
        });
        Ok((t.generation, jobs))
    }

    /// Forget the current thread; the next call starts a new one.
    fn retire(&self, generation: u64) {
        let mut t = self.threads.lock().unwrap_or_else(|p| p.into_inner());
        if t.generation == generation
            && let Some(old) = t.live.take()
        {
            t.retired.push(old.done);
        }
    }

    /// Runs `f` on the worker thread and waits at most `timeout` for it.
    pub async fn run<T: Send + 'static>(
        &self,
        timeout: Duration,
        f: impl FnOnce(&mut S) -> T + Send + 'static,
    ) -> Result<T, WorkerError> {
        let name = self.name;
        let (generation, tx) = self.sender()?;
        let (reply, answer) = oneshot::channel();
        let job: Job<S> = Box::new(move |state| {
            let result = match state {
                Ok(s) => catch_unwind(AssertUnwindSafe(|| f(s)))
                    .map_err(|_| WorkerError::Crashed { name }),
                Err(reason) => Err(WorkerError::Init {
                    name,
                    reason: reason.to_owned(),
                }),
            };
            let _ = reply.send(result);
        });
        if tx.send(job).is_err() {
            self.retire(generation);
            return Err(WorkerError::Crashed { name });
        }
        let outcome = match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(WorkerError::Crashed { name }),
            Err(_) => Err(WorkerError::Timeout {
                name,
                after: timeout,
            }),
        };
        // A hang, a panic or a failed start means the thread's state can't be
        // trusted (or never existed): start over next time.
        if outcome.is_err() {
            tracing::warn!(
                worker = name,
                "restarting after: {:?}",
                outcome.as_ref().err()
            );
            self.retire(generation);
        }
        outcome
    }
}

impl<S> Drop for Worker<S> {
    fn drop(&mut self) {
        let t = self.threads.get_mut().unwrap_or_else(|p| p.into_inner());
        let mut waiting = std::mem::take(&mut t.retired);
        if let Some(live) = t.live.take() {
            // Closing the queue ends the thread's loop.
            drop(live.jobs);
            waiting.push(live.done);
        }
        let deadline = Instant::now() + SHUTDOWN_WAIT;
        let mut stuck = 0;
        for done in waiting {
            let left = deadline.saturating_duration_since(Instant::now());
            // Disconnected means the thread has released its state.
            if let Err(mpsc::RecvTimeoutError::Timeout) = done.recv_timeout(left) {
                stuck += 1;
            }
        }
        if stuck > 0 {
            tracing::warn!(
                worker = self.name,
                stuck,
                "threads still busy at shutdown (inside a frozen OS call)"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn counting() -> (Worker<u32>, Arc<AtomicUsize>) {
        let starts = Arc::new(AtomicUsize::new(0));
        let s = starts.clone();
        let w = Worker::new("test", move || {
            s.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        });
        (w, starts)
    }

    #[tokio::test]
    async fn state_lives_on_one_thread_between_calls() {
        let (w, starts) = counting();
        let ms = Duration::from_secs(1);
        assert_eq!(
            w.run(ms, |n| {
                *n += 1;
                *n
            })
            .await,
            Ok(1)
        );
        assert_eq!(
            w.run(ms, |n| {
                *n += 1;
                *n
            })
            .await,
            Ok(2)
        );
        let t1 = w.run(ms, |_| std::thread::current().id()).await.unwrap();
        let t2 = w.run(ms, |_| std::thread::current().id()).await.unwrap();
        assert_eq!(t1, t2);
        assert_eq!(starts.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_hung_call_times_out_and_the_next_call_gets_a_fresh_thread() {
        let (w, starts) = counting();
        let err = w
            .run(Duration::from_millis(50), |_| {
                std::thread::sleep(Duration::from_millis(400))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, WorkerError::Timeout { .. }));
        // Answers immediately, while the old thread is still stuck.
        let answer = w.run(Duration::from_millis(100), |n| *n).await;
        assert_eq!(answer, Ok(0));
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_panic_is_reported_and_recovered() {
        let (w, starts) = counting();
        let err = w
            .run(Duration::from_secs(1), |_| -> u32 { panic!("boom") })
            .await;
        assert!(matches!(err, Err(WorkerError::Crashed { .. })));
        assert_eq!(w.run(Duration::from_secs(1), |n| *n).await, Ok(0));
        assert_eq!(starts.load(Ordering::SeqCst), 2);
    }

    /// State that takes a while to release, like a COM object graph.
    struct SlowToRelease(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for SlowToRelease {
        fn drop(&mut self) {
            std::thread::sleep(Duration::from_millis(200));
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_a_worker_waits_until_its_state_is_released() {
        let released = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let r = released.clone();
        let w = Worker::new("slow", move || Ok(SlowToRelease(r.clone())));
        w.run(Duration::from_secs(1), |_| ()).await.unwrap();
        drop(w);
        assert!(
            released.load(Ordering::SeqCst),
            "drop returned before the state was released"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn dropping_a_worker_with_a_stuck_thread_gives_up_after_the_wait() {
        let (w, _) = counting();
        let err = w
            .run(Duration::from_millis(50), |_| {
                std::thread::sleep(Duration::from_secs(10))
            })
            .await
            .unwrap_err();
        assert!(matches!(err, WorkerError::Timeout { .. }));
        let t = Instant::now();
        drop(w);
        let took = t.elapsed();
        assert!(
            took >= SHUTDOWN_WAIT && took < SHUTDOWN_WAIT + Duration::from_millis(500),
            "{took:?}"
        );
    }

    #[tokio::test]
    async fn a_failed_start_is_reported_and_retried() {
        let attempts = Arc::new(AtomicUsize::new(0));
        let a = attempts.clone();
        let w: Worker<()> = Worker::new("flaky", move || {
            if a.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("not yet".into())
            } else {
                Ok(())
            }
        });
        let err = w.run(Duration::from_secs(1), |_| ()).await.unwrap_err();
        assert_eq!(
            err,
            WorkerError::Init {
                name: "flaky",
                reason: "not yet".into()
            }
        );
        assert_eq!(w.run(Duration::from_secs(1), |_| 7).await, Ok(7));
    }
}
