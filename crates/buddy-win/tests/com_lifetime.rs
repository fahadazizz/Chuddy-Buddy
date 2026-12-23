//! Each worker thread joins and leaves COM's multithreaded apartment (MTA).
//! The `windows` crate caches WinRT activation factories for the life of the
//! process, so COM itself must stay up after the last worker thread leaves:
//! otherwise Windows tears the apartment down, unloads the DLLs the cached
//! factories live in, and the next worker crashes calling through the cache
//! (seen as an access violation in GraphicsCaptureSession::IsSupported). In
//! Buddy that happens whenever the watchdog replaces the only worker thread.
//!
//! One test in its own binary, so no other thread keeps the apartment alive
//! and hides the problem. Reads the real screen; takes about a second.

use std::time::{Duration, Instant};

use buddy_core::Point;
use buddy_win::{Capturer, Frame, Reader, monitors};

/// Lets any apartment teardown after the last thread left finish.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn workers_still_work_after_every_com_thread_has_ended() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let monitor = monitors().remove(0);
    // Capture alone: its thread is the only one in the apartment, then ends.
    for round in 0..3 {
        let capturer = Capturer::new();
        capturer
            .monitor(&monitor)
            .await
            .unwrap_or_else(|e| panic!("capture round {round}: {e}"));
        drop(capturer);
        settle().await;
    }
    // OCR alone, on a plain white image (no capture thread involved).
    for round in 0..3 {
        let frame = Frame {
            width: 200,
            height: 60,
            bgra: vec![255; 200 * 60 * 4],
            origin: Point { x: 0, y: 0 },
            captured_at: Instant::now(),
        };
        let reader = Reader::new();
        reader
            .read(frame, buddy_win::Prep::RAW)
            .await
            .unwrap_or_else(|e| panic!("OCR round {round}: {e}"));
        drop(reader);
        settle().await;
    }
}
