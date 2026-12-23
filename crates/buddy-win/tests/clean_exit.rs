//! Every OS worker must shut down before the process exits. A worker that is
//! still releasing COM objects while Windows tears the process down crashes it
//! (seen as STATUS_ACCESS_VIOLATION after all tests had passed). Each test
//! here uses a service and then returns; the harness checks the exit code.

use std::time::Instant;

use buddy_core::Point;
use buddy_win::{Automation, Capturer, Frame, Handle, Prep, Reader, foreground_window, monitors};

#[tokio::test(flavor = "multi_thread")]
async fn ocr_worker_exits_cleanly() {
    let frame = Frame {
        width: 64,
        height: 32,
        bgra: vec![255; 64 * 32 * 4],
        origin: Point { x: 0, y: 0 },
        captured_at: Instant::now(),
    };
    let reader = Reader::new();
    reader.read(frame.clone(), Prep::RAW).await.unwrap();
    reader.read(frame, Prep::SCREEN).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn capture_and_uia_workers_exit_cleanly() {
    buddy_win::ensure_per_monitor_v2();
    let m = monitors().remove(0);
    Capturer::new().monitor(&m).await.unwrap();
    if let Some(w) = foreground_window() {
        let _ = Automation::new().snapshot(Handle(w.handle.0)).await;
    }
}
