//! Where does a stop press get lost? Watches only Ctrl, Alt and Backspace
//! (no other key is recorded) through a low-level keyboard hook, next to the
//! stop hotkey Windows delivers, for 60 s with every core busy. Each fresh
//! Backspace press with Ctrl and Alt down must be followed by a hotkey; a
//! held key's auto-repeat is one press (the hotkey is registered NOREPEAT).
//!
//! `cargo test --release -p buddy-win --test hotkey_probe -- --ignored --nocapture`

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use buddy_core::Chord;
use buddy_win::HotkeyThread;
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_BACK, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_MENU, VK_RCONTROL, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, HC_ACTION,
    KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};

static START: OnceLock<Instant> = OnceLock::new();
static CTRL: AtomicBool = AtomicBool::new(false);
static ALT: AtomicBool = AtomicBool::new(false);
static CHORDS: AtomicU32 = AtomicU32::new(0);
static BACK: AtomicBool = AtomicBool::new(false);
/// Presses and stops count only while both are watched.
static WATCHING: AtomicBool = AtomicBool::new(false);

fn t() -> f64 {
    START.get().unwrap().elapsed().as_secs_f64()
}

fn front_pid() -> u32 {
    let mut pid = 0;
    // SAFETY: plain queries.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), Some(&mut pid)) };
    pid
}

extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let down = wp.0 as u32 == WM_KEYDOWN || wp.0 as u32 == WM_SYSKEYDOWN;
        let vk = k.vkCode as u16;
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        if [VK_CONTROL.0, VK_LCONTROL.0, VK_RCONTROL.0].contains(&vk) {
            CTRL.store(down, Ordering::SeqCst);
        } else if [VK_MENU.0, VK_LMENU.0, VK_RMENU.0].contains(&vk) {
            ALT.store(down, Ordering::SeqCst);
        } else if vk == VK_BACK.0 && !down {
            BACK.store(false, Ordering::SeqCst);
        } else if vk == VK_BACK.0 && BACK.swap(true, Ordering::SeqCst) {
            // Held down: Windows' auto-repeat, not a new press.
        } else if vk == VK_BACK.0 {
            let ctrl = CTRL.load(Ordering::SeqCst);
            let alt = ALT.load(Ordering::SeqCst);
            if ctrl && alt && WATCHING.load(Ordering::SeqCst) {
                CHORDS.fetch_add(1, Ordering::SeqCst);
            }
            eprintln!(
                "{:7.2} s  KEYS   Backspace down, Ctrl {} Alt {}{}  (front window pid {})",
                t(),
                if ctrl { "down" } else { "up" },
                if alt { "down" } else { "up" },
                if injected { ", injected" } else { "" },
                front_pid()
            );
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[test]
#[ignore = "watches the chord keys for 60 s with every core busy"]
fn every_chord_press_becomes_a_stop() {
    START.set(Instant::now()).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let load: Vec<_> = (0..std::thread::available_parallelism().map_or(4, |n| n.get()))
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = x.wrapping_mul(6364136223846793005).wrapping_add(1);
                    std::hint::black_box(x);
                }
            })
        })
        .collect();

    let hotkeys = Arc::new(AtomicU32::new(0));
    let h = hotkeys.clone();
    let chord: Chord = "Ctrl+Alt+Backspace".parse().unwrap();
    let _hotkey = HotkeyThread::spawn(chord, move |p| {
        if WATCHING.load(Ordering::SeqCst) {
            h.fetch_add(1, Ordering::SeqCst);
        }
        eprintln!("{:7.2} s  HOTKEY stop (queued {:?})", t(), p.queued);
    })
    .expect("the stop hotkey registers");

    let (tx, rx) = std::sync::mpsc::channel();
    let watcher = std::thread::spawn(move || {
        // SAFETY: installs a low-level hook served by this thread's message loop.
        let hk = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) }.unwrap();
        // SAFETY: plain call.
        tx.send(unsafe { GetCurrentThreadId() }).unwrap();
        let mut msg = MSG::default();
        // SAFETY: standard message loop on the hook's thread.
        while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
        // SAFETY: removes the hook installed above.
        let _ = unsafe { UnhookWindowsHookEx(hk) };
    });
    let watcher_id = rx.recv().unwrap();
    WATCHING.store(true, Ordering::SeqCst);

    eprintln!(
        "{:7.2} s  READY: press Ctrl+Alt+Backspace now, as you would, for 60 s",
        t()
    );
    std::thread::sleep(Duration::from_secs(60));
    WATCHING.store(false, Ordering::SeqCst);
    eprintln!("{:7.2} s  DONE: stop pressing", t());

    // SAFETY: ends the watcher's message loop.
    let _ = unsafe { PostThreadMessageW(watcher_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    watcher.join().unwrap();
    stop.store(true, Ordering::Relaxed);
    for l in load {
        l.join().unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));
    let (c, k) = (
        CHORDS.load(Ordering::SeqCst),
        hotkeys.load(Ordering::SeqCst),
    );
    eprintln!("chord presses seen {c}, stops delivered {k}");
    assert!(c > 0, "no chord press was seen");
    assert_eq!(c, k, "every chord press must become a stop");
}
