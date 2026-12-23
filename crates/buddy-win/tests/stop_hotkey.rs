//! M0 acceptance: a stop press reaches waiting work within 100 ms while every
//! CPU core is saturated. Uses a real registered hotkey; the press itself is
//! posted to the hotkey thread, so no keys are sent to the desktop.

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use buddy_core::{Chord, StopReason, Supervisor};
use buddy_win::{HotkeyError, HotkeyThread};

// Unusual chords, so the tests don't collide with the user's own shortcuts.
fn chord(s: &str) -> Chord {
    s.parse().unwrap()
}

fn burn_all_cores(stop: Arc<AtomicBool>) -> Vec<std::thread::JoinHandle<()>> {
    let n = std::thread::available_parallelism().map_or(4, |n| n.get());
    (0..n)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                }
            })
        })
        .collect()
}

#[test]
fn stop_reaches_waiting_work_within_100ms_under_full_load() {
    let sup = Arc::new(Supervisor::new());
    let s = sup.clone();
    let hotkey = HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F24"), move |_| {
        s.stop(StopReason::Hotkey);
    })
    .expect("register test hotkey");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let burning = Arc::new(AtomicBool::new(false));
    let burners = burn_all_cores(burning.clone());
    std::thread::sleep(Duration::from_millis(200)); // let the load settle

    let mut worst = Duration::ZERO;
    let mut samples = Vec::new();
    for _ in 0..30 {
        let token = sup.token();
        let waiter = rt.spawn(async move {
            token.cancelled().await;
            Instant::now()
        });
        std::thread::sleep(Duration::from_millis(20));
        let pressed = Instant::now();
        hotkey.simulate_press().unwrap();
        let observed = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(2), waiter).await })
            .expect("work saw the stop")
            .unwrap();
        let latency = observed - pressed;
        worst = worst.max(latency);
        samples.push(latency);
    }
    burning.store(true, Ordering::Relaxed);
    for b in burners {
        b.join().unwrap();
    }
    samples.sort();
    eprintln!(
        "stop latency under load: median {:?}, worst {:?}",
        samples[samples.len() / 2],
        worst
    );
    assert!(worst < Duration::from_millis(100), "worst {worst:?}");
}

#[test]
fn a_taken_chord_is_reported_and_rebind_keeps_the_old_one() {
    let first = HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F23"), |_| {}).unwrap();
    let err = HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F23"), |_| {}).unwrap_err();
    assert!(matches!(err, HotkeyError::Taken(_)), "{err}");

    let second = HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F22"), |_| {}).unwrap();
    // F23 belongs to `first`, so `second` must keep F22.
    let err = second.rebind(chord("Ctrl+Alt+Shift+F23")).unwrap_err();
    assert!(matches!(err, HotkeyError::Taken(_)), "{err}");
    assert!(matches!(
        HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F22"), |_| {}),
        Err(HotkeyError::Taken(_))
    ));
    // A free chord works, and frees the old one.
    second.rebind(chord("Ctrl+Alt+Shift+F21")).unwrap();
    drop(HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F22"), |_| {}).unwrap());
    drop(first);
    drop(HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F23"), |_| {}).unwrap());
}

#[test]
fn a_panicking_handler_does_not_disable_the_hotkey() {
    use std::sync::atomic::AtomicUsize;
    let presses = Arc::new(AtomicUsize::new(0));
    let p = presses.clone();
    let hotkey = HotkeyThread::spawn(chord("Ctrl+Alt+Shift+F18"), move |_| {
        if p.fetch_add(1, Ordering::SeqCst) == 0 {
            panic!("first press fails");
        }
    })
    .unwrap();
    for _ in 0..3 {
        hotkey.simulate_press().unwrap();
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    while presses.load(Ordering::SeqCst) < 3 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(presses.load(Ordering::SeqCst), 3);
}
