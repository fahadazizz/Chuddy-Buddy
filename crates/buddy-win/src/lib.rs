//! Every Win32 call Buddy makes lives in this crate, so `unsafe` stays in one
//! place and each block states why it is sound.

pub mod hotkey;

pub use hotkey::{HotkeyError, HotkeyThread, StopPress};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{
    AreDpiAwarenessContextsEqual, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    GetThreadDpiAwarenessContext,
};
use windows::core::w;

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
        // SAFETY: creates (or opens) a named mutex in this session's namespace.
        // GetLastError is read immediately, before any other API call.
        unsafe {
            let handle = CreateMutexW(None, false, w!("Local\\Buddy.SingleInstance"))?;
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
        let first = SingleInstance::acquire().expect("first");
        assert!(matches!(
            SingleInstance::acquire(),
            Err(InstanceError::AlreadyRunning)
        ));
        drop(first);
        SingleInstance::acquire().expect("again after release");
    }
}
