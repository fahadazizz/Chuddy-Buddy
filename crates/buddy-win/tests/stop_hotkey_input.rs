//! The stop hotkey fired by key presses that go through Windows' real keyboard
//! input path (SendInput → raw input thread → hotkey dispatch), not a message
//! posted to Buddy. Opt-in because it sends keys to the desktop:
//!
//! `cargo test -p buddy-win --test stop_hotkey_input -- --ignored --nocapture`
//!
//! The chord is Ctrl+Alt+Shift+F20: almost no keyboard has F20 and no app
//! reacts to it, and each press is one atomic SendInput batch, so the user's
//! own typing can't interleave with it. Only the physical keyboard itself is
//! not covered; pressing the real chord once by hand covers that.

use std::sync::mpsc;
use std::time::{Duration, Instant};

use buddy_core::Chord;
use buddy_win::HotkeyThread;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_F20, VK_MENU, VK_SHIFT,
};

fn key(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if up {
                    KEYEVENTF_KEYUP
                } else {
                    KEYBD_EVENT_FLAGS(0)
                },
                ..Default::default()
            },
        },
    }
}

/// Presses and releases Ctrl+Alt+Shift+F20 in one batch.
fn press_chord() -> u32 {
    let mods = [VK_CONTROL, VK_MENU, VK_SHIFT];
    let mut inputs: Vec<INPUT> = mods.iter().map(|&m| key(m, false)).collect();
    inputs.push(key(VK_F20, false));
    inputs.push(key(VK_F20, true));
    inputs.extend(mods.iter().rev().map(|&m| key(m, true)));
    // SAFETY: a valid array of keyboard INPUTs with the correct element size.
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) }
}

#[test]
#[ignore = "sends key presses to the desktop"]
fn real_key_presses_fire_the_stop_hotkey() {
    let chord: Chord = "Ctrl+Alt+Shift+F20".parse().unwrap();
    let (tx, rx) = mpsc::channel();
    let _hotkey = HotkeyThread::spawn(chord, move |_| {
        let _ = tx.send(Instant::now());
    })
    .expect("register Ctrl+Alt+Shift+F20");

    let mut latencies = Vec::new();
    for _ in 0..20 {
        let sent = Instant::now();
        let n = press_chord();
        assert_eq!(n, 8, "Windows accepted {n} of 8 key events");
        let fired = rx
            .recv_timeout(Duration::from_secs(1))
            .expect("the hotkey did not fire within 1 s of the key presses");
        latencies.push(fired - sent);
        std::thread::sleep(Duration::from_millis(30));
    }
    // Exactly one stop per press: no repeats, no presses lost.
    assert!(
        rx.recv_timeout(Duration::from_millis(200)).is_err(),
        "extra stop events"
    );
    latencies.sort();
    eprintln!(
        "20 of 20 key presses fired the stop hotkey; median {:?}, worst {:?}",
        latencies[latencies.len() / 2],
        latencies[latencies.len() - 1]
    );
}
