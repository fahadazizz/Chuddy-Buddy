//! The talk key: hold it alone to talk to Buddy, release to send.
//!
//! Talking starts once the key (Right Ctrl by default) has been held for the
//! hold time (300 ms) with no other key or mouse button. Any other key or
//! button while it is held means the person is using a shortcut (Ctrl+C,
//! Ctrl+click, Ctrl+wheel): Buddy does nothing, or cancels a turn that had
//! started. The key is never swallowed: shortcuts keep working, and a lone
//! Ctrl press does nothing in apps.
//!
//! Keys a program injected (`LLKHF_INJECTED`), Buddy's own hands included,
//! never count. A key release Windows doesn't deliver (secure desktop, lock
//! screen) can't leave Buddy listening: while the key is held, its real state
//! is checked every 10 ms.
//!
//! The hook procedure only forwards the event; the timing logic runs on its
//! own thread (`Detector`), so the hook always answers at once.

use std::sync::Mutex;
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_RCONTROL, VK_RSHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED,
    LLMHF_INJECTED, MSG, MSLLHOOKSTRUCT, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_MOUSEMOVE, WM_QUIT,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Keys that can be the talk key: ones that do nothing when pressed alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TalkKey {
    RightCtrl,
    RightShift,
}

impl TalkKey {
    pub fn vk(self) -> u32 {
        match self {
            Self::RightCtrl => u32::from(VK_RCONTROL.0),
            Self::RightShift => u32::from(VK_RSHIFT.0),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct TalkConfig {
    pub key: TalkKey,
    /// How long the key is held alone before talking starts.
    pub hold: Duration,
    /// A turn ends by itself after this long (a key held by accident).
    pub longest: Duration,
}

impl Default for TalkConfig {
    fn default() -> Self {
        Self {
            key: TalkKey::RightCtrl,
            hold: Duration::from_millis(300),
            longest: Duration::from_secs(120),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TalkEvent {
    /// Talking started; the person pressed the key at `pressed_at` (earlier
    /// by the hold time), and what they said since then counts.
    Start { pressed_at: Instant },
    /// The key was released: send.
    End { released_at: Instant },
    /// Another key or button came while talking: it was a shortcut. Discard.
    Cancel,
}

/// One input event, as the hooks saw it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Input {
    Key {
        vk: u32,
        down: bool,
    },
    /// A mouse button or the wheel (not a move).
    Button,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// The key is down; it becomes talking once held long enough alone.
    Armed {
        down: Instant,
    },
    /// The key is part of a shortcut; nothing until it is released.
    Shortcut,
    Talking {
        down: Instant,
    },
}

/// The talk-key rules, independent of Windows (unit-tested).
#[derive(Debug)]
pub struct Detector {
    cfg: TalkConfig,
    state: State,
    /// The last event of the talk key (auto-repeat included).
    last_key: Option<Instant>,
}

/// Windows calls the hook before it updates the key state `tick` is given,
/// so that state is trusted only this long after the talk key's last event.
/// While the key is held, auto-repeat refreshes it every ~33 ms.
const POLL_GRACE: Duration = Duration::from_millis(100);

impl Detector {
    pub fn new(cfg: TalkConfig) -> Self {
        Self {
            cfg,
            state: State::Idle,
            last_key: None,
        }
    }

    /// The key is held (armed or talking): the caller should tick often.
    pub fn busy(&self) -> bool {
        matches!(self.state, State::Armed { .. } | State::Talking { .. })
    }

    /// A physical (not injected) input event at `t`.
    pub fn input(&mut self, input: Input, t: Instant) -> Option<TalkEvent> {
        let talk = self.cfg.key.vk();
        if matches!(input, Input::Key { vk, .. } if vk == talk) {
            self.last_key = Some(t);
        }
        match (input, self.state) {
            (Input::Key { vk, down: true }, State::Idle) if vk == talk => {
                self.state = State::Armed { down: t };
                None
            }
            (Input::Key { vk, down: false }, State::Talking { .. }) if vk == talk => {
                self.state = State::Idle;
                Some(TalkEvent::End { released_at: t })
            }
            (Input::Key { vk, down: false }, _) if vk == talk => {
                self.state = State::Idle;
                None
            }
            // Auto-repeat of the talk key, and releases of other keys.
            (Input::Key { vk, .. }, _) if vk == talk => None,
            (Input::Key { down: false, .. }, _) => None,
            // Anything else while the key is held: a shortcut.
            (_, State::Armed { .. }) => {
                self.state = State::Shortcut;
                None
            }
            (_, State::Talking { .. }) => {
                self.state = State::Shortcut;
                Some(TalkEvent::Cancel)
            }
            _ => None,
        }
    }

    /// Time passing: `held` is whether the key is physically down right now.
    pub fn tick(&mut self, now: Instant, held: bool) -> Option<TalkEvent> {
        let recent = self
            .last_key
            .is_some_and(|k| now.saturating_duration_since(k) < POLL_GRACE);
        let held = held || recent;
        match self.state {
            State::Armed { .. } | State::Shortcut if !held => {
                self.state = State::Idle;
                None
            }
            State::Armed { down } if now.duration_since(down) >= self.cfg.hold => {
                self.state = State::Talking { down };
                Some(TalkEvent::Start { pressed_at: down })
            }
            State::Talking { .. } if !held => {
                // The release never arrived (secure desktop, lock screen).
                self.state = State::Idle;
                Some(TalkEvent::End { released_at: now })
            }
            State::Talking { down } if now.duration_since(down) >= self.cfg.longest => {
                self.state = State::Shortcut;
                Some(TalkEvent::End { released_at: now })
            }
            _ => None,
        }
    }
}

/// Where the hook procedures send events; one talk-key thread at a time.
static SINK: Mutex<Option<Sender<(Input, Instant)>>> = Mutex::new(None);

fn forward(input: Input) {
    let t = Instant::now();
    if let Some(tx) = SINK.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send((input, t));
    }
}

extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let msg = wp.0 as u32;
            if msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN {
                forward(Input::Key {
                    vk: k.vkCode,
                    down: true,
                });
            } else if msg == WM_KEYUP || msg == WM_SYSKEYUP {
                forward(Input::Key {
                    vk: k.vkCode,
                    down: false,
                });
            }
        }
    }
    // SAFETY: passes the event on unchanged (the key is never swallowed).
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

extern "system" fn mouse(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lParam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lp.0 as *const MSLLHOOKSTRUCT) };
        if m.flags & LLMHF_INJECTED == 0 && wp.0 as u32 != WM_MOUSEMOVE {
            forward(Input::Button);
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TalkError {
    #[error("Windows refused the input hooks: {0}")]
    Hook(String),
    #[error("the talk key is already being watched")]
    Busy,
}

/// Watches the talk key until dropped.
pub struct TalkKeyThread {
    hook_thread_id: u32,
    hook: Option<JoinHandle<()>>,
    logic: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TalkKeyThread {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TalkKeyThread")
    }
}

fn physically_down(vk: u32) -> bool {
    // SAFETY: reads the asynchronous key state; no preconditions.
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

impl TalkKeyThread {
    /// Starts watching; `on_event` runs on the talk-key thread and must return quickly.
    pub fn start(
        cfg: TalkConfig,
        mut on_event: impl FnMut(TalkEvent) + Send + 'static,
    ) -> Result<Self, TalkError> {
        let (tx, rx) = std::sync::mpsc::channel::<(Input, Instant)>();
        {
            let mut sink = SINK.lock().unwrap_or_else(|e| e.into_inner());
            if sink.is_some() {
                return Err(TalkError::Busy);
            }
            *sink = Some(tx);
        }
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let hook = std::thread::Builder::new()
            .name("buddy-talk-hook".into())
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
                    let _ = ready_tx.send(ok);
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
            .map_err(|e| TalkError::Hook(e.to_string()))?;
        let hook_thread_id = match ready_rx.recv() {
            Ok(Ok(id)) => id,
            Ok(Err(e)) => {
                let _ = hook.join();
                *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(TalkError::Hook(e));
            }
            Err(_) => {
                let _ = hook.join();
                *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
                return Err(TalkError::Hook("the hook thread ended".into()));
            }
        };
        let vk = cfg.key.vk();
        let logic = std::thread::Builder::new()
            .name("buddy-talk".into())
            .spawn(move || {
                let mut d = Detector::new(cfg);
                loop {
                    // Idle: sleep until an event. Held: check every 10 ms.
                    let next = if d.busy() {
                        rx.recv_timeout(Duration::from_millis(10))
                    } else {
                        rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                    };
                    match next {
                        Ok((input, t)) => {
                            if let Some(e) = d.input(input, t) {
                                on_event(e);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => break,
                    }
                    if let Some(e) = d.tick(Instant::now(), physically_down(vk)) {
                        on_event(e);
                    }
                }
            })
            .map_err(|e| TalkError::Hook(e.to_string()))?;
        Ok(Self {
            hook_thread_id,
            hook: Some(hook),
            logic: Some(logic),
        })
    }
}

impl Drop for TalkKeyThread {
    fn drop(&mut self) {
        // SAFETY: posts WM_QUIT to our own hook thread, which then unhooks.
        let _ = unsafe { PostThreadMessageW(self.hook_thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.hook.take() {
            let _ = t.join();
        }
        // Dropping the sender ends the logic thread.
        *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(t) = self.logic.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RCTRL: u32 = 0xA3;
    const C: u32 = 0x43;

    fn key(vk: u32, down: bool) -> Input {
        Input::Key { vk, down }
    }

    struct Run {
        d: Detector,
        t0: Instant,
        held: bool,
        events: Vec<(u64, TalkEvent)>,
    }

    impl Run {
        fn new() -> Self {
            Self {
                d: Detector::new(TalkConfig::default()),
                t0: Instant::now(),
                held: false,
                events: Vec::new(),
            }
        }
        fn at(&self, ms: u64) -> Instant {
            self.t0 + Duration::from_millis(ms)
        }
        /// An input at `ms`, then ticks every 10 ms up to `until`.
        fn input(&mut self, ms: u64, i: Input) {
            if let Input::Key { vk: RCTRL, down } = i {
                self.held = down;
            }
            if let Some(e) = self.d.input(i, self.at(ms)) {
                self.events.push((ms, e));
            }
        }
        fn ticks(&mut self, from: u64, until: u64) {
            let mut ms = from;
            while ms <= until {
                if let Some(e) = self.d.tick(self.at(ms), self.held) {
                    self.events.push((ms, e));
                }
                ms += 10;
            }
        }
    }

    #[test]
    fn holding_the_key_alone_starts_and_releasing_sends() {
        let mut r = Run::new();
        r.input(0, key(RCTRL, true));
        r.ticks(0, 290);
        assert!(r.events.is_empty(), "not before the hold time");
        r.ticks(300, 300);
        // Auto-repeat while held changes nothing.
        r.input(600, key(RCTRL, true));
        r.ticks(310, 2000);
        r.input(2000, key(RCTRL, false));
        r.ticks(2010, 2100);
        let (t0, start, end) = (r.t0, r.at(0), r.at(2000));
        assert_eq!(
            r.events,
            vec![
                (300, TalkEvent::Start { pressed_at: start }),
                (2000, TalkEvent::End { released_at: end }),
            ],
            "{t0:?}"
        );
    }

    #[test]
    fn a_tap_or_a_shortcut_does_nothing() {
        let mut r = Run::new();
        // A short tap.
        r.input(0, key(RCTRL, true));
        r.ticks(0, 200);
        r.input(200, key(RCTRL, false));
        r.ticks(210, 600);
        // Ctrl+C, slowly: C comes after 250 ms, Ctrl is held for 2 s.
        r.input(1000, key(RCTRL, true));
        r.ticks(1000, 1250);
        r.input(1250, key(C, true));
        r.input(1300, key(C, false));
        r.ticks(1260, 3000);
        r.input(3000, key(RCTRL, false));
        // Ctrl+click.
        r.input(4000, key(RCTRL, true));
        r.input(4100, Input::Button);
        r.ticks(4000, 5000);
        r.input(5000, key(RCTRL, false));
        r.ticks(5000, 5500);
        assert!(r.events.is_empty(), "{:?}", r.events);
        // And the next real hold still works.
        r.input(6000, key(RCTRL, true));
        r.ticks(6000, 6300);
        assert_eq!(r.events.len(), 1);
    }

    #[test]
    fn a_shortcut_after_talking_started_cancels() {
        let mut r = Run::new();
        r.input(0, key(RCTRL, true));
        r.ticks(0, 600);
        r.input(600, key(C, true));
        r.ticks(610, 900);
        r.input(900, key(RCTRL, false));
        r.ticks(910, 1000);
        let kinds: Vec<_> = r.events.iter().map(|(ms, e)| (*ms, *e)).collect();
        assert_eq!(kinds.len(), 2, "{kinds:?}");
        assert!(matches!(kinds[0].1, TalkEvent::Start { .. }));
        assert_eq!(kinds[1], (600, TalkEvent::Cancel));
    }

    #[test]
    fn a_lost_release_or_a_stuck_key_cannot_keep_buddy_listening() {
        let mut r = Run::new();
        r.input(0, key(RCTRL, true));
        r.ticks(0, 500);
        // The release went to the secure desktop: the hook never sees it.
        r.held = false;
        r.ticks(510, 520);
        assert!(matches!(
            r.events.last(),
            Some((510, TalkEvent::End { .. }))
        ));
        // Held far too long: ends by itself, once.
        let mut r = Run::new();
        r.input(0, key(RCTRL, true));
        r.ticks(0, 125_000);
        let ends = r
            .events
            .iter()
            .filter(|(_, e)| matches!(e, TalkEvent::End { .. }))
            .count();
        assert_eq!(ends, 1);
        assert!(matches!(
            r.events.last(),
            Some((120_000, TalkEvent::End { .. }))
        ));
    }

    #[test]
    fn the_key_state_lagging_behind_the_hook_is_not_a_release() {
        let mut r = Run::new();
        r.input(0, key(RCTRL, true));
        // Windows hasn't updated the key state yet when the logic runs.
        r.held = false;
        r.ticks(0, 90);
        r.held = true;
        r.ticks(100, 300);
        assert!(
            matches!(r.events[..], [(300, TalkEvent::Start { .. })]),
            "{:?}",
            r.events
        );
    }

    #[test]
    fn another_talk_key_can_be_chosen() {
        let mut d = Detector::new(TalkConfig {
            key: TalkKey::RightShift,
            ..TalkConfig::default()
        });
        let t = Instant::now();
        assert_eq!(d.input(key(RCTRL, true), t), None);
        assert_eq!(d.tick(t + Duration::from_millis(400), true), None);
        d.input(key(0xA1, true), t);
        assert!(d.tick(t + Duration::from_millis(300), true).is_some());
    }
}
