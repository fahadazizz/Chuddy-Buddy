//! Keyboard input Buddy sends: text as Unicode characters, key presses as
//! virtual keys with their scan codes.
//!
//! Safety rules, enforced here so no caller can skip them:
//! - Before each chunk of input the expected window must still be in front.
//!   If anything else came to the front (a popup, the person clicking
//!   elsewhere), Buddy stops, so keystrokes never land in the wrong window.
//! - Every key pressed down is released, also on an early return or a panic
//!   (a guard sends the key-ups on drop): no stuck Ctrl or Shift.
//! - Windows may drop injected input (a window of an administrator app, the
//!   lock screen): that is reported, never ignored.
//! - The person comes first (presence.rs): if they touch the mouse or keyboard
//!   while Buddy is typing or clicking, Buddy stops at once, and it never
//!   pulls the cursor back from their hand. Input Buddy can't see itself
//!   sending means the hooks are gone: Buddy stops rather than act blind.

use crate::halt::Mark;
use std::time::Duration;

use buddy_core::{Chord, Modifiers};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
    KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, KEYEVENTF_UNICODE, MAPVK_VK_TO_VSC, MapVirtualKeyW,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

use crate::display::Handle;
use crate::presence;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InputError {
    #[error("another window came to the front after {typed} of {total} characters; Buddy stopped")]
    FrontChanged { typed: usize, total: usize },
    #[error(
        "you used the mouse or keyboard after {typed} of {total} characters; Buddy stopped and left it to you"
    )]
    PersonActive { typed: usize, total: usize },
    #[error("Windows dropped the input (an administrator window or the lock screen?)")]
    Blocked,
    #[error("Buddy could not confirm it can see your mouse and keyboard, so it stopped")]
    NotWatching,
    #[error(
        "something covers that spot, so the pointer would land on another window; Buddy did not press there"
    )]
    Covered,
    #[error(
        "you used the mouse or keyboard during the gesture; Buddy stopped, let go of every button and key, and left the pointer to you"
    )]
    TookOver,
    #[error("the window is no longer in front; Buddy did not start the gesture")]
    NotInFront,
    #[error("that point is off every screen")]
    OffScreen,
    #[error("Buddy was told to stop after {typed} of {total} characters")]
    StoppedTyping { typed: usize, total: usize },
    #[error("Buddy was told to stop; it let go of every button and key")]
    Stopped,
}

/// How long the hooks get to see input Buddy sent.
const SEEN_WITHIN: Duration = Duration::from_millis(250);

/// Sends `events`, then makes sure the hooks saw them: otherwise Buddy can't
/// tell the person's input from its own, and stops (reinstalling the hooks).
pub(crate) fn send_watched(events: &[INPUT]) -> Result<(), InputError> {
    let at = presence::now();
    send(events)?;
    if presence::confirm_seen(at, SEEN_WITHIN) {
        Ok(())
    } else {
        let _ = presence::restart();
        Err(InputError::NotWatching)
    }
}

/// Characters per chunk: the front window is re-checked between chunks.
const CHUNK: usize = 32;
/// Pause between chunks, so apps that read input slowly keep up.
const BETWEEN_CHUNKS: Duration = Duration::from_millis(4);

const VK_SHIFT: u16 = 0x10;
const VK_CONTROL: u16 = 0x11;
const VK_MENU: u16 = 0x12;
const VK_LWIN: u16 = 0x5B;
const VK_RETURN: u16 = 0x0D;
const VK_TAB: u16 = 0x09;

fn key(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: crate::presence::BUDDY_INPUT,
            },
        },
    }
}

/// Keys whose scan code needs the extended flag (arrows, Home, Delete...),
/// or the app sees the number-pad key instead.
fn extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90
    )
}

/// A key down or up event, by virtual key with its scan code.
pub(crate) fn key_event(vk: u16, up: bool) -> INPUT {
    vk_event(vk, up)
}

fn vk_event(vk: u16, up: bool) -> INPUT {
    // SAFETY: pure lookup in the current keyboard layout.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYEVENTF_SCANCODE;
    if extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    key(vk, scan, flags)
}

pub(crate) fn send(events: &[INPUT]) -> Result<(), InputError> {
    if events.is_empty() {
        return Ok(());
    }
    // SAFETY: a valid slice of fully initialised INPUT structures.
    let sent = unsafe { SendInput(events, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == events.len() {
        Ok(())
    } else {
        Err(InputError::Blocked)
    }
}

fn in_front(window: Handle) -> bool {
    // SAFETY: plain query.
    unsafe { GetForegroundWindow() }.0 as isize == window.0
}

/// Keys held down by Buddy; released on drop, in reverse order.
struct Held(Vec<u16>);

impl Held {
    fn press(&mut self, vk: u16) -> Result<(), InputError> {
        send(&[vk_event(vk, false)])?;
        self.0.push(vk);
        Ok(())
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let ups: Vec<INPUT> = self
            .0
            .drain(..)
            .rev()
            .map(|vk| vk_event(vk, true))
            .collect();
        let _ = send(&ups);
    }
}

/// Types `text` into whatever has the focus in `window`, which must stay in
/// front. Newlines and tabs are sent as the Enter and Tab keys.
pub fn type_text(window: Handle, text: &str, halt: Mark) -> Result<(), InputError> {
    let started = presence::now();
    let chars: Vec<char> = text.chars().filter(|&c| c != '\r').collect();
    let total = chars.len();
    for (n, chunk) in chars.chunks(CHUNK).enumerate() {
        let typed = (n * CHUNK).min(total);
        if halt.stopped() {
            return Err(InputError::StoppedTyping { typed, total });
        }
        if presence::active_since(started) {
            return Err(InputError::PersonActive { typed, total });
        }
        if !in_front(window) {
            return Err(InputError::FrontChanged { typed, total });
        }
        let mut events = Vec::with_capacity(chunk.len() * 4);
        for &c in chunk {
            match c {
                '\n' => events.extend([vk_event(VK_RETURN, false), vk_event(VK_RETURN, true)]),
                '\t' => events.extend([vk_event(VK_TAB, false), vk_event(VK_TAB, true)]),
                _ => {
                    let mut units = [0u16; 2];
                    for &u in c.encode_utf16(&mut units).iter() {
                        events.push(key(0, u, KEYEVENTF_UNICODE));
                        events.push(key(0, u, KEYEVENTF_UNICODE | KEYEVENTF_KEYUP));
                    }
                }
            }
        }
        send_watched(&events)?;
        std::thread::sleep(BETWEEN_CHUNKS);
    }
    Ok(())
}

/// Presses `chord` (e.g. Ctrl+S) in `window`, which must be in front.
pub fn press(window: Handle, chord: Chord, halt: Mark) -> Result<(), InputError> {
    if halt.stopped() {
        return Err(InputError::Stopped);
    }
    if !in_front(window) {
        return Err(InputError::FrontChanged { typed: 0, total: 1 });
    }
    let at = presence::now();
    let mut held = Held(Vec::new());
    for (m, vk) in [
        (Modifiers::CTRL, VK_CONTROL),
        (Modifiers::ALT, VK_MENU),
        (Modifiers::SHIFT, VK_SHIFT),
        (Modifiers::WIN, VK_LWIN),
    ] {
        if chord.modifiers.contains(m) {
            held.press(vk)?;
        }
    }
    held.press(chord.key.vk())?;
    drop(held); // key-ups, key first, then the modifiers
    if presence::confirm_seen(at, SEEN_WITHIN) {
        Ok(())
    } else {
        let _ = presence::restart();
        Err(InputError::NotWatching)
    }
}

/// Clicks the left button at `at` (physical pixels) in `window`, borrowing
/// the person's cursor: it is put back afterwards, unless they moved the
/// mouse meanwhile (then it is theirs, and stays where they put it). The
/// spot must show `window` itself, not something on top of it.
pub fn click(window: Handle, at: buddy_core::Point, halt: Mark) -> Result<(), InputError> {
    use crate::pointer::{Button, click_steps, gesture};
    gesture(window, &[], &click_steps(at, Button::Left, 1, &[]), halt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn navigation_keys_are_extended_and_letters_are_not() {
        for vk in [0x25, 0x26, 0x27, 0x28, 0x24, 0x23, 0x2E, 0x2D, 0x21, 0x22] {
            assert!(extended(vk), "{vk:#x}");
        }
        for vk in [0x41, 0x0D, 0x09, 0x1B, 0x70, VK_SHIFT, VK_CONTROL] {
            assert!(!extended(vk), "{vk:#x}");
        }
    }
}
