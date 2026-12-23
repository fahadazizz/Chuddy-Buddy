//! Whether the person is using the mouse or keyboard: Buddy shares the one
//! pointer and keyboard with them and must never act under their hands.
//!
//! Low-level hooks see every mouse and keyboard event, and Windows marks the
//! ones a program injected (`LLMHF_INJECTED`, `LLKHF_INJECTED`), so the
//! person's own input is told apart from Buddy's exactly. The hook procedures
//! only store a time: Windows silently removes a low-level hook that answers
//! too slowly, so they do nothing else. That removal is still possible, so
//! liveness is checked: every time Buddy sends input, the hook must see it
//! (`confirm_seen`); if it does not, Buddy stops and the hooks are
//! reinstalled, rather than act blind.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount64;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_MOUSEMOVE, WM_QUIT,
};

/// System tick (ms) of the person's last mouse or keyboard event.
static LAST_PHYSICAL: AtomicU64 = AtomicU64::new(0);
/// System tick of the last injected event the hooks saw (Buddy's own).
static LAST_INJECTED: AtomicU64 = AtomicU64::new(0);

/// Counts of the person's events by kind, for diagnosis (never which keys).
static MOVES: AtomicU64 = AtomicU64::new(0);
static BUTTONS: AtomicU64 = AtomicU64::new(0);
static KEYS: AtomicU64 = AtomicU64::new(0);

/// The person's events seen so far: (mouse moves, mouse buttons and wheel,
/// keys).
pub fn counts() -> (u64, u64, u64) {
    (
        MOVES.load(Ordering::Relaxed),
        BUTTONS.load(Ordering::Relaxed),
        KEYS.load(Ordering::Relaxed),
    )
}

static HOOKS: Mutex<Option<Hooks>> = Mutex::new(None);

struct Hooks {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Hooks {
    fn drop(&mut self) {
        // SAFETY: posts WM_QUIT to our own hook thread, which then unhooks.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PresenceError {
    #[error("Windows refused the input hooks: {0}")]
    Hook(String),
}

/// The system tick now, in ms.
pub fn now() -> u64 {
    // SAFETY: no preconditions.
    unsafe { GetTickCount64() }
}

fn note(injected: bool) {
    let t = now();
    if injected {
        LAST_INJECTED.store(t, Ordering::Relaxed);
    } else {
        LAST_PHYSICAL.store(t, Ordering::Relaxed);
    }
}

extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let injected = k.flags.0 & LLKHF_INJECTED.0 != 0;
        if !injected {
            KEYS.fetch_add(1, Ordering::Relaxed);
        }
        note(injected);
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        let injected = m.flags & LLMHF_INJECTED != 0;
        if !injected {
            if wp.0 as u32 == WM_MOUSEMOVE {
                MOVES.fetch_add(1, Ordering::Relaxed);
            } else {
                BUTTONS.fetch_add(1, Ordering::Relaxed);
            }
        }
        note(injected);
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn install() -> Result<Hooks, PresenceError> {
    let (tx, rx) = std::sync::mpsc::channel();
    let thread = std::thread::Builder::new()
        .name("buddy-presence".into())
        .spawn(move || {
            // SAFETY: hooks are set and removed on this thread, which pumps
            // messages (low-level hooks are called through its queue).
            unsafe {
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL);
                let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), None, 0);
                let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), None, 0);
                let ok = match (&kb, &ms) {
                    (Ok(_), Ok(_)) => Ok(GetCurrentThreadId()),
                    (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
                };
                let failed = ok.is_err();
                let _ = tx.send(ok);
                if !failed {
                    let mut msg = MSG::default();
                    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        DispatchMessageW(&msg);
                    }
                }
                if let Ok(h) = kb {
                    let _ = UnhookWindowsHookEx(h);
                }
                if let Ok(h) = ms {
                    let _ = UnhookWindowsHookEx(h);
                }
            }
        })
        .map_err(|e| PresenceError::Hook(e.to_string()))?;
    match rx.recv() {
        Ok(Ok(thread_id)) => Ok(Hooks {
            thread_id,
            thread: Some(thread),
        }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(PresenceError::Hook(e))
        }
        Err(_) => Err(PresenceError::Hook("the hook thread ended".into())),
    }
}

/// Starts watching the mouse and keyboard, once per process. Input from
/// before the hooks existed is taken from Windows' last-input time, which
/// can't tell whose it was: counted as the person's, to be safe.
pub fn start() -> Result<(), PresenceError> {
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    let mut hooks = HOOKS.lock().unwrap_or_else(|p| p.into_inner());
    if hooks.is_none() {
        *hooks = Some(install()?);
        let mut info = LASTINPUTINFO {
            cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
            dwTime: 0,
        };
        // SAFETY: a correctly sized LASTINPUTINFO.
        if unsafe { GetLastInputInfo(&mut info) }.as_bool() {
            // dwTime is the 32-bit tick: step back from the 64-bit one.
            let t = now();
            let ago = (t as u32).wrapping_sub(info.dwTime);
            LAST_PHYSICAL.fetch_max(t.saturating_sub(u64::from(ago)), Ordering::Relaxed);
        }
    }
    Ok(())
}

/// Reinstalls the hooks (after `confirm_seen` found them gone).
pub fn restart() -> Result<(), PresenceError> {
    let mut hooks = HOOKS.lock().unwrap_or_else(|p| p.into_inner());
    *hooks = None; // unhooks and ends the old thread
    *hooks = Some(install()?);
    Ok(())
}

/// How long the person's hands have been still.
pub fn idle() -> Duration {
    Duration::from_millis(now().saturating_sub(LAST_PHYSICAL.load(Ordering::Relaxed)))
}

/// Whether the person used the mouse or keyboard at or after tick `since`.
pub fn active_since(since: u64) -> bool {
    LAST_PHYSICAL.load(Ordering::Relaxed) >= since
}

/// Whether the hooks saw input Buddy sent at tick `sent`, waiting up to
/// `wait`: false means the hooks are gone and the person can't be seen.
pub fn confirm_seen(sent: u64, wait: Duration) -> bool {
    let until = Instant::now() + wait;
    loop {
        if LAST_INJECTED.load(Ordering::Relaxed) >= sent {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// For tests: records a physical event now, as the hook would.
#[doc(hidden)]
pub fn simulate_physical_input() {
    note(false);
}
