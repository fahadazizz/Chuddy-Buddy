//! How long a freshly started Chromium app takes to expose its controls to UI
//! Automation. Chromium builds its accessibility tree only once a client asks,
//! so the first snapshot can be nearly empty. Opt-in, opens a browser window:
//!
//! `BUDDY_CHROMIUM=<path to chrome/brave/msedge.exe> cargo test -p buddy-win --test chromium_cold -- --ignored --nocapture`

use std::time::{Duration, Instant};

use buddy_win::{Automation, Handle};
use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::BOOL;

fn windows_of(pid: u32) -> Vec<isize> {
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the (pid, Vec) below, alive for the whole enumeration.
        let (pid, list) = unsafe { &mut *(data.0 as *mut (u32, Vec<isize>)) };
        let mut owner = 0;
        // SAFETY: reads properties of a window Windows just handed us.
        unsafe { GetWindowThreadProcessId(h, Some(&mut owner)) };
        // SAFETY: same window, same reason.
        if owner == *pid && unsafe { IsWindowVisible(h) }.as_bool() {
            list.push(h.0 as isize);
        }
        true.into()
    }
    let mut data = (pid, Vec::new());
    // SAFETY: the callback only writes into `data`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut data as *mut _ as isize)) };
    data.1
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "launches a browser"]
async fn first_snapshots_of_a_cold_chromium_window() {
    buddy_win::ensure_per_monitor_v2();
    let exe = std::env::var("BUDDY_CHROMIUM").expect("set BUDDY_CHROMIUM to a Chromium browser");
    let profile = std::env::temp_dir().join(format!("buddy-chromium-{}", std::process::id()));
    let page = "data:text/html,<title>Buddy probe</title>\
        <button>One</button><button>Two</button><button>Three</button><a href=%23>Four</a><input placeholder=Five>";
    let mut child = std::process::Command::new(exe)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
            page,
        ])
        .spawn()
        .unwrap();
    let pid = child.id();

    let launched = Instant::now();
    let hwnd = loop {
        if let Some(&h) = windows_of(pid).first() {
            break h;
        }
        assert!(
            launched.elapsed() < Duration::from_secs(15),
            "no window appeared"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    eprintln!("window after {:?}", launched.elapsed());
    tokio::time::sleep(Duration::from_millis(1500)).await; // let the page load

    let automation = Automation::new();
    let asked = Instant::now();
    let mut complete_after = None;
    while asked.elapsed() < Duration::from_secs(5) {
        let t = Instant::now();
        let tree = automation.snapshot(Handle(hwnd)).await.unwrap();
        let found = ["One", "Two", "Three", "Four"]
            .iter()
            .filter(|n| tree.nodes.iter().any(|x| x.name == **n))
            .count();
        eprintln!(
            "t={:>4} ms  nodes={:>4}  page controls={found}/4  took {:?}",
            asked.elapsed().as_millis(),
            tree.nodes.len(),
            t.elapsed()
        );
        if found == 4 && complete_after.is_none() {
            complete_after = Some(asked.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .output();
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&profile);
    eprintln!("page controls complete after {complete_after:?} from the first request");
    assert!(complete_after.is_some(), "page controls never appeared");
}
