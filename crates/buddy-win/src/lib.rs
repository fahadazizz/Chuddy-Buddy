//! Every Win32 call Buddy makes lives in this crate, so `unsafe` stays in one
//! place and each block states why it is sound.

pub mod act;
pub mod apps;
pub mod audio;
pub mod capture;
pub mod clock;
mod com;
pub mod display;
pub mod elevate;
pub mod halt;
pub mod hotkey;
pub mod http;
pub mod input;
pub mod ocr;
pub mod pointer;
pub mod presence;
pub mod secret;
pub mod stopword;
pub mod talk;
pub mod touch;
pub mod uia;
pub mod worker;

pub use act::{ActError, Check, Done, Method, Refusal, Verb};
pub use capture::{CaptureError, Capturer, Frame};
pub use display::{
    Handle, Monitor, WindowInfo, app_windows, foreground_window, monitors, responds,
    visible_windows, window_info,
};
pub use hotkey::{HotkeyError, HotkeyThread, StopPress};
pub use input::InputError;
pub use ocr::{Filter, OcrError, OcrLine, OcrWord, Prep, Reader};
pub use uia::{Actions, Automation, UiNode, UiTree, UiaError, is_format_mark};
pub use worker::WorkerError;

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext, SetProcessDpiAwarenessContext,
};
use windows::core::{PCWSTR, w};

/// True when this thread works in physical pixels on every monitor
/// (Per-Monitor-V2). Buddy's coordinate model depends on it, and it comes from
/// the manifest embedded in `buddy.exe`.
pub fn per_monitor_v2() -> bool {
    // SAFETY: both calls only read the calling thread's DPI context.
    unsafe {
        AreDpiAwarenessContextsEqual(
            GetThreadDpiAwarenessContext(),
            DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        )
        .as_bool()
    }
}

/// Makes the process Per-Monitor-V2 aware if nothing has set its awareness yet.
/// For test binaries and tools without Buddy's manifest; `buddy.exe` gets it
/// from the manifest. Returns whether Per-Monitor-V2 is now active.
pub fn ensure_per_monitor_v2() -> bool {
    if !per_monitor_v2() {
        // SAFETY: process-wide setting; fails harmlessly if already set.
        let _ =
            unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    }
    per_monitor_v2()
}

/// Held for the life of the process so that only one Buddy runs per session.
#[derive(Debug)]
pub struct SingleInstance(HANDLE);

// SAFETY: a mutex handle is a kernel object reference, usable from any thread.
unsafe impl Send for SingleInstance {}

#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("Buddy is already running")]
    AlreadyRunning,
    #[error("can't create the single-instance lock: {0}")]
    Os(#[from] windows::core::Error),
}

impl SingleInstance {
    pub fn acquire() -> Result<Self, InstanceError> {
        Self::named(w!("Local\\Buddy.SingleInstance"))
    }

    fn named(name: PCWSTR) -> Result<Self, InstanceError> {
        // SAFETY: creates (or opens) a named mutex in this session's namespace.
        // GetLastError is read immediately, before any other API call.
        unsafe {
            let handle = CreateMutexW(None, false, name)?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(handle);
                return Err(InstanceError::AlreadyRunning);
            }
            Ok(Self(handle))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: we own this handle and close it once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_instance_is_refused_until_first_is_dropped() {
        // Its own lock: a Buddy running on this PC holds the real one.
        let name = w!("Local\\Buddy.SingleInstance.Test");
        let first = SingleInstance::named(name).expect("first");
        assert!(matches!(
            SingleInstance::named(name),
            Err(InstanceError::AlreadyRunning)
        ));
        drop(first);
        SingleInstance::named(name).expect("again after release");
    }
}
