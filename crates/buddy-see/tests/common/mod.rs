//! Window helpers shared by the tests that drive real apps.
#![allow(dead_code)]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

#[derive(Debug, Clone)]
pub struct Top {
    pub hwnd: isize,
    pub title: String,
    pub class: String,
    pub pid: u32,
}

/// Shown windows. A cloaked one (a closed Store app kept suspended, a
/// window on another virtual desktop) is not on screen, so it is left out.
pub fn top_windows() -> Vec<Top> {
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec below, alive for the whole enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<Top>) };
        // SAFETY: plain queries on a window Windows just handed us.
        let mut cloaked = 0u32;
        // SAFETY: as above; DWMWA_CLOAKED writes a u32.
        let _ = unsafe {
            windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
                h,
                windows::Win32::Graphics::Dwm::DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                4,
            )
        };
        // SAFETY: as above.
        if unsafe { IsWindowVisible(h) }.as_bool() && cloaked == 0 {
            let mut buf = [0u16; 512];
            // SAFETY: as above; the buffer outlives the call.
            let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
            let title = String::from_utf16_lossy(&buf[..n]);
            // SAFETY: as above.
            let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
            let class = String::from_utf16_lossy(&buf[..n]);
            let mut pid = 0;
            // SAFETY: as above.
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            list.push(Top {
                hwnd: h.0 as isize,
                title,
                class,
                pid,
            });
        }
        true.into()
    }
    let mut list = Vec::new();
    // SAFETY: the callback only writes into `list`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize)) };
    list
}

pub async fn wait_for(what: &str, pick: impl Fn(&Top) -> bool) -> Top {
    let t = Instant::now();
    loop {
        if let Some(w) = top_windows().into_iter().find(|w| pick(w)) {
            return w;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "{what}: no window");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Brings `w` to the front the way Buddy does (UI Automation SetFocus).
pub async fn bring_to_front(w: &Top) {
    let automation = buddy_win::Automation::new();
    automation
        .bring_to_front(buddy_win::Handle(w.hwnd))
        .await
        .unwrap_or_else(|e| panic!("\"{}\" could not be brought to the front: {e}", w.title));
}

pub fn close(w: &Top) {
    // SAFETY: asks the window to close, as its close button would.
    let _ = unsafe { PostMessageW(Some(HWND(w.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}
