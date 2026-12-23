//! A window that runs as administrator, in front of non-elevated Buddy:
//! Windows keeps Buddy from reading its controls or acting in it, so a look
//! must say so up front (not fail later on a click) and still return quickly
//! with the picture.
//!
//! Opt-in: it opens Task Manager, which elevates itself without a prompt for
//! an administrator account under the default UAC policy. Windows also stops
//! a non-elevated process from closing an elevated window, so Task Manager may
//! stay open for you to close.
//!
//! cargo test --release -p buddy-see --test elevated_app -- --ignored --nocapture

use std::time::{Duration, Instant};

use buddy_see::{Eyes, Options};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetForegroundWindow, IsWindow, PostMessageW, SetForegroundWindow, WM_CLOSE,
};
use windows::core::w;

fn task_manager() -> Option<isize> {
    // SAFETY: plain lookup by window class.
    let h = unsafe { FindWindowW(w!("TaskManagerWindow"), None) }.ok()?;
    (!h.is_invalid()).then_some(h.0 as isize)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Task Manager (elevated), which you may need to close"]
async fn an_elevated_window_is_reported_up_front() {
    assert!(buddy_win::ensure_per_monitor_v2());
    assert!(
        task_manager().is_none(),
        "Task Manager is already open: not ours to use or close"
    );
    // Through the shell: CreateProcess refuses programs that must elevate.
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", "taskmgr.exe"])
        .status()
        .unwrap();
    let t = Instant::now();
    let hwnd = loop {
        if let Some(h) = task_manager() {
            break h;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "Task Manager did not open"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let h = HWND(hwnd as *mut _);
    let t = Instant::now();
    // SAFETY: plain calls on a live top-level window.
    while unsafe { GetForegroundWindow() } != h && t.elapsed() < Duration::from_secs(3) {
        // SAFETY: as above.
        let _ = unsafe { SetForegroundWindow(h) };
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // Windows may keep a background test from bringing it forward: then the
    // person does. Nothing is sent anywhere until Task Manager is in front.
    // SAFETY: plain query.
    if unsafe { GetForegroundWindow() } != h {
        eprintln!(">>> Click on Task Manager now (30 s).");
        let t = Instant::now();
        // SAFETY: plain query.
        while unsafe { GetForegroundWindow() } != h {
            assert!(
                t.elapsed() < Duration::from_secs(30),
                "Task Manager never came to the front; nothing was sent"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    tokio::time::sleep(Duration::from_millis(1500)).await; // let it draw

    let eyes = Eyes::new();
    let mut slowest = Duration::ZERO;
    let mut last = None;
    for _ in 0..3 {
        let t = Instant::now();
        let obs = eyes
            .look(Options::default())
            .await
            .expect("a look must return");
        slowest = slowest.max(t.elapsed());
        last = Some(obs);
    }
    let obs = last.unwrap();
    // Before any action: the look must be at Task Manager, or the actions
    // below would go to whatever window is in front.
    assert_eq!(
        obs.window.as_ref().map(|w| w.handle.0),
        Some(hwnd),
        "the look is not at Task Manager; stopped before acting"
    );
    eprintln!(
        "looked at {:?} (elevated {:?}); slowest look {slowest:?}; {} controls, {} OCR lines; warnings {:?}",
        obs.window.as_ref().map(|w| &w.title),
        obs.window.as_ref().map(|w| w.elevated),
        obs.elements.len(),
        obs.ocr_texts.len(),
        obs.warnings
    );

    // Buddy's hands refuse up front, with the real reason, on every path.
    let center = obs.window.as_ref().map(|w| w.rect.center()).unwrap();
    let refusals = [
        (
            "press",
            eyes.act(
                &obs,
                1,
                buddy_win::Verb::Press,
                None,
                buddy_win::halt::Mark::now(),
            )
            .await,
        ),
        (
            "keys",
            eyes.press_keys(&obs, None, "Escape", None, buddy_win::halt::Mark::now())
                .await,
        ),
        (
            "type",
            eyes.type_text(&obs, None, "x", None, buddy_win::halt::Mark::now())
                .await,
        ),
        (
            "click",
            eyes.click_at(&obs, center, None, buddy_win::halt::Mark::now())
                .await,
        ),
    ];

    // With it in front, Buddy can't switch to another window: it must say
    // that is Windows' rule for administrator windows, not just fail.
    if let Some(other) = buddy_win::app_windows()
        .into_iter()
        .find(|w| w.elevated == Some(false) && w.handle.0 != hwnd)
    {
        let r = buddy_win::Automation::new()
            .bring_to_front(other.handle)
            .await;
        eprintln!("switching to {:?}: {r:?}", other.title);
        assert!(
            matches!(
                r,
                Err(buddy_win::ActError::Refused(
                    buddy_win::Refusal::AdminInFront { .. }
                ))
            ),
            "switching away from an administrator window must say why: {r:?}"
        );
    }
    // SAFETY: asks the window to close; Windows may refuse (see above).
    let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    tokio::time::sleep(Duration::from_secs(2)).await;
    // SAFETY: plain query.
    if unsafe { IsWindow(Some(h)) }.as_bool() {
        eprintln!("Task Manager is still open: Windows does not let this test close it");
    }

    for (what, r) in &refusals {
        eprintln!("  {what}: {:?}", r.outcome);
        assert!(
            matches!(&r.outcome, buddy_see::hands::Outcome::NeedsAdmin { window } if window == "Task Manager"),
            "{what} must be refused as an administrator window: {:?}",
            r.outcome
        );
    }
    assert_eq!(
        obs.window.as_ref().map(|w| w.handle.0),
        Some(hwnd),
        "the look must be at Task Manager"
    );
    assert_eq!(obs.window.as_ref().and_then(|w| w.elevated), Some(true));
    assert!(
        obs.warnings.iter().any(|w| w.contains("administrator")),
        "the warning must say up front that Buddy can't act in it"
    );
    assert!(slowest < Duration::from_secs(3), "a look took {slowest:?}");
    assert!(obs.frame.width > 0, "the picture is still taken");
}
