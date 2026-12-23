//! Which keys reach Windows at all? Prints the virtual-key and scan code of
//! every key press for 15 s (meant for checking a key such as Fn; press only
//! the keys you are testing, since every press is printed).
//!
//! `cargo test --release -p buddy-win --test key_probe -- --ignored --nocapture`

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, MSG,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_KEYUP, WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let what = match wp.0 as u32 {
            WM_KEYDOWN | WM_SYSKEYDOWN => "down",
            WM_KEYUP | WM_SYSKEYUP => "up  ",
            _ => "?   ",
        };
        eprintln!(
            "  {what} vk 0x{:02X} scan 0x{:02X}{}",
            k.vkCode,
            k.scanCode,
            if k.flags.0 & LLKHF_EXTENDED.0 != 0 {
                " extended"
            } else {
                ""
            }
        );
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[test]
#[ignore = "prints every key pressed for 15 s"]
fn which_keys_reach_windows() {
    let (tx, rx) = std::sync::mpsc::channel();
    let t = std::thread::spawn(move || {
        // SAFETY: a low-level hook served by this thread's message loop.
        let hk = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) }.unwrap();
        // SAFETY: plain call.
        tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        let mut msg = MSG::default();
        // SAFETY: standard message loop on the hook's thread.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
        // SAFETY: removes the hook installed above.
        let _ = unsafe { UnhookWindowsHookEx(hk) };
    });
    let id = rx.recv().unwrap();
    eprintln!("READY: press Fn alone 3 times, then Ctrl+Fn 3 times (15 s)");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(15) {
        std::thread::sleep(Duration::from_millis(100));
    }
    // SAFETY: ends the hook thread's loop.
    let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    t.join().unwrap();
    eprintln!("DONE");
}
