//! The stop hotkey, on its own high-priority thread.
//!
//! `RegisterHotKey` is used instead of a low-level keyboard hook on purpose:
//! Windows silently unhooks a low-level hook that answers too slowly
//! (`LowLevelHooksTimeout`), and a kill switch must never disappear without
//! notice. A registered hotkey keeps working while the rest of Buddy is busy.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use buddy_core::Chord;
use windows::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, LPARAM, WPARAM};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

const STOP_ID: i32 = 1;
const WM_REBIND: u32 = WM_APP + 1;

#[derive(Debug, thiserror::Error)]
pub enum HotkeyError {
    #[error("{0} is already taken by another program; choose another stop shortcut")]
    Taken(Chord),
    #[error("Windows refused {chord}: {source}")]
    Refused {
        chord: Chord,
        source: windows::core::Error,
    },
    #[error("the hotkey thread is not running")]
    Gone,
}

/// One press of the stop hotkey, as seen by the hotkey thread.
#[derive(Debug, Clone, Copy)]
pub struct StopPress {
    /// When the hotkey thread took the message off its queue.
    pub received: Instant,
    /// Time between Windows posting the message and the thread reading it.
    /// Windows stamps messages with a millisecond tick (about 16 ms resolution).
    pub queued: Duration,
}

type Reply = mpsc::SyncSender<Result<(), HotkeyError>>;

#[derive(Debug)]
pub struct HotkeyThread {
    thread_id: u32,
    rebind: mpsc::Sender<(Chord, Reply)>,
    join: Option<JoinHandle<()>>,
}

fn register(chord: Chord) -> Result<(), HotkeyError> {
    let modifiers = HOT_KEY_MODIFIERS(u32::from(chord.modifiers.bits())) | MOD_NOREPEAT;
    // SAFETY: registers a hotkey for the calling thread (no window handle).
    unsafe { RegisterHotKey(None, STOP_ID, modifiers, u32::from(chord.key.vk())) }.map_err(|e| {
        if e.code() == ERROR_HOTKEY_ALREADY_REGISTERED.to_hresult() {
            HotkeyError::Taken(chord)
        } else {
            HotkeyError::Refused { chord, source: e }
        }
    })
}

fn unregister() {
    // SAFETY: undoes `register` on the same thread; failing just means nothing was registered.
    let _ = unsafe { UnregisterHotKey(None, STOP_ID) };
}

impl HotkeyThread {
    /// Registers `stop` and calls `on_stop` on the hotkey thread for each press.
    /// `on_stop` must be quick (microseconds): it should only cancel work.
    /// Returns only once the hotkey is registered, or with the reason it can't be.
    pub fn spawn<F>(stop: Chord, on_stop: F) -> Result<Self, HotkeyError>
    where
        F: Fn(StopPress) + Send + 'static,
    {
        let (ready_tx, ready_rx) = mpsc::sync_channel(1);
        let (rebind_tx, rebind_rx) = mpsc::channel::<(Chord, Reply)>();
        let join = std::thread::Builder::new()
            .name("buddy-hotkey".into())
            .spawn(move || run(stop, on_stop, rebind_rx, ready_tx))
            .map_err(|_| HotkeyError::Gone)?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self {
                thread_id,
                rebind: rebind_tx,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => Err(HotkeyError::Gone),
        }
    }

    /// Replaces the stop chord. If the new one can't be registered, the old one
    /// stays active and the error is returned.
    pub fn rebind(&self, chord: Chord) -> Result<(), HotkeyError> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.rebind
            .send((chord, tx))
            .map_err(|_| HotkeyError::Gone)?;
        self.post(WM_REBIND, 0)?;
        rx.recv_timeout(Duration::from_secs(2))
            .map_err(|_| HotkeyError::Gone)?
    }

    /// Delivers a press exactly as Windows would, for latency tests.
    #[doc(hidden)]
    pub fn simulate_press(&self) -> Result<(), HotkeyError> {
        self.post(WM_HOTKEY, STOP_ID as usize)
    }

    fn post(&self, msg: u32, wparam: usize) -> Result<(), HotkeyError> {
        // SAFETY: posts to a thread whose queue exists (created before `spawn` returned).
        unsafe { PostThreadMessageW(self.thread_id, msg, WPARAM(wparam), LPARAM(0)) }
            .map_err(|_| HotkeyError::Gone)
    }
}

impl Drop for HotkeyThread {
    fn drop(&mut self) {
        let _ = self.post(WM_QUIT, 0);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn run<F: Fn(StopPress)>(
    mut chord: Chord,
    on_stop: F,
    rebind: mpsc::Receiver<(Chord, Reply)>,
    ready: mpsc::SyncSender<Result<u32, HotkeyError>>,
) {
    // SAFETY: plain calls on the current thread. PeekMessage creates the
    // message queue so that PostThreadMessage works as soon as we report ready.
    let thread_id = unsafe {
        if SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_TIME_CRITICAL).is_err() {
            tracing::warn!("could not raise the hotkey thread's priority");
        }
        let mut msg = MSG::default();
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
        GetCurrentThreadId()
    };
    if let Err(e) = register(chord) {
        let _ = ready.send(Err(e));
        return;
    }
    if ready.send(Ok(thread_id)).is_err() {
        unregister();
        return;
    }
    tracing::info!(%chord, "stop hotkey ready");

    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the hotkey.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        match msg.message {
            WM_HOTKEY if msg.wParam.0 == STOP_ID as usize => {
                let received = Instant::now();
                // SAFETY: GetTickCount has no preconditions.
                let now = unsafe { GetTickCount() };
                let queued = Duration::from_millis(u64::from(now.wrapping_sub(msg.time)));
                // A bug in the handler must not take the kill switch down with it.
                let press = StopPress { received, queued };
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| on_stop(press)))
                    .is_err()
                {
                    tracing::error!("the stop handler panicked; the hotkey stays active");
                }
            }
            WM_REBIND => {
                while let Ok((next, reply)) = rebind.try_recv() {
                    unregister();
                    let result = match register(next) {
                        Ok(()) => {
                            tracing::info!(from = %chord, to = %next, "stop hotkey changed");
                            chord = next;
                            Ok(())
                        }
                        Err(e) => {
                            if register(chord).is_err() {
                                tracing::error!(%chord, "lost the stop hotkey while changing it");
                            }
                            Err(e)
                        }
                    };
                    let _ = reply.send(result);
                }
            }
            _ => {}
        }
    }
    unregister();
    if msg.message != WM_QUIT {
        tracing::error!("the hotkey thread's message loop failed; stop is no longer available");
    }
}
