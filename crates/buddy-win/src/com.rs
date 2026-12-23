//! COM apartment membership for a worker thread.

use std::marker::PhantomData;
use std::sync::OnceLock;

use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize,
};

/// Keeps the process's multithreaded apartment up for the life of the process.
///
/// The `windows` crate caches WinRT activation factories in process-wide
/// statics. When the last thread leaves the MTA, COM tears it down and unloads
/// the DLLs those cached factories live in; the next call through the cache
/// then reads unloaded memory. That crashed a capture worker started after the
/// previous one had ended (tests/com_lifetime.rs; in Buddy it would happen
/// whenever the watchdog replaces the only worker thread). CoIncrementMTAUsage
/// is the API for this: the apartment stays up even with no MTA thread. Its
/// cookie is deliberately never released, matching the cache's lifetime.
fn keep_mta_for_process() -> windows::core::Result<()> {
    static KEPT: OnceLock<Result<(), windows::core::Error>> = OnceLock::new();
    KEPT.get_or_init(|| {
        // SAFETY: plain COM call with no arguments; the cookie is kept forever.
        unsafe { CoIncrementMTAUsage() }.map(|_cookie| ())
    })
    .clone()
}

/// This thread's membership of the multithreaded apartment. Dropping it calls
/// `CoUninitialize`, balancing `CoInitializeEx` as COM requires, so it must be
/// the last field of any state holding COM or WinRT objects (fields drop in
/// declaration order). Not `Send`: it belongs to the thread that entered.
pub(crate) struct Mta(PhantomData<*const ()>);

impl Mta {
    pub(crate) fn enter() -> windows::core::Result<Self> {
        keep_mta_for_process()?;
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
