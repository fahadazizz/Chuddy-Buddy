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
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering};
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

/// For acceptance checks: every input event the hooks see, when recording
/// is on (off by default; the hook then only reads one flag). Each entry is
/// the tick shifted left once, with the low bit set for an injected event;
/// beside it, the window in front when the event came.
const LOG_LEN: usize = 1 << 15;
static LOG_ON: AtomicBool = AtomicBool::new(false);
static LOG_NEXT: AtomicUsize = AtomicUsize::new(0);
static LOG: [AtomicU64; LOG_LEN] = [const { AtomicU64::new(0) }; LOG_LEN];
static LOG_FRONT: [AtomicIsize; LOG_LEN] = [const { AtomicIsize::new(0) }; LOG_LEN];

/// Starts (or keeps) recording input events; returns the position to read
/// from with [`events_since`].
#[doc(hidden)]
pub fn record_events() -> usize {
    LOG_ON.store(true, Ordering::SeqCst);
    LOG_NEXT.load(Ordering::SeqCst)
}

/// Marks the input Buddy itself sends (the events' extra info), so the
/// hook tells it apart from other programs' injected input (dictation,
/// paste and remote-control tools inject too).
pub const BUDDY_INPUT: usize = 0x4255_4459;

/// One recorded input event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    /// The system tick, in ms.
    pub at: u64,
    /// Sent by a program (Buddy's input is), not by a person's hand.
    pub injected: bool,
    /// Sent by Buddy (marked with [`BUDDY_INPUT`]).
    pub buddy: bool,
    /// The window in front when the event came: where keys go.
    pub front: isize,
}

/// The events recorded since `from`. Only the last `LOG_LEN` are kept.
#[doc(hidden)]
pub fn events_since(from: usize) -> Vec<Event> {
    let next = LOG_NEXT.load(Ordering::SeqCst);
    let start = from.max(next.saturating_sub(LOG_LEN));
    (start..next)
        .filter_map(|i| {
            let e = LOG[i % LOG_LEN].load(Ordering::Relaxed);
            (e != 0).then(|| Event {
                at: e >> 2,
                injected: e & 1 == 1,
                buddy: e & 2 == 2,
                front: LOG_FRONT[i % LOG_LEN].load(Ordering::Relaxed),
            })
        })
        .collect()
}

fn note(injected: bool, buddy: bool) {
    let t = now();
    if LOG_ON.load(Ordering::Relaxed) {
        let i = LOG_NEXT.fetch_add(1, Ordering::Relaxed);
        // SAFETY: plain query.
        let front = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        LOG_FRONT[i % LOG_LEN].store(front.0 as isize, Ordering::Relaxed);
        LOG[i % LOG_LEN].store(
            (t << 2) | (u64::from(buddy) << 1) | u64::from(injected),
            Ordering::Relaxed,
        );
    }
    // Only Buddy's own input is Buddy: input another program injects (a
    // dictation, paste or remote-control tool) is someone using the PC, so
    // Buddy waits for it as for a hand on the keyboard.
    if buddy {
        LAST_INJECTED.store(t, Ordering::Relaxed);
    } else {
        let _ = injected;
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
        note(injected, injected && k.dwExtraInfo == BUDDY_INPUT);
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
        note(injected, injected && m.dwExtraInfo == BUDDY_INPUT);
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
    note(false, false);
}
