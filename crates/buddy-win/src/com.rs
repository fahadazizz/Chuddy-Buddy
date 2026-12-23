//! COM apartment membership for a worker thread.

use std::marker::PhantomData;

use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// This thread's membership of the multithreaded apartment. Dropping it calls
/// `CoUninitialize`, balancing `CoInitializeEx` as COM requires, so it must be
/// the last field of any state holding COM or WinRT objects (fields drop in
/// declaration order). Not `Send`: it belongs to the thread that entered.
pub(crate) struct Mta(PhantomData<*const ()>);

impl Mta {
    pub(crate) fn enter() -> windows::core::Result<Self> {
        // SAFETY: plain apartment initialisation for the calling thread. S_FALSE
        // (already a member) is success and is balanced like S_OK; on failure
        // nothing needs balancing.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Mta(PhantomData))
    }
}

impl Drop for Mta {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx in `enter` on the same
        // thread (`Mta` is not Send), after every COM object it covered is gone.
        unsafe { CoUninitialize() };
    }
}

impl std::fmt::Debug for Mta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Mta")
    }
}
