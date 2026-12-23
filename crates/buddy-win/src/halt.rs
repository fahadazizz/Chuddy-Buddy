//! Stop for actions in progress. [`raise`] ends every action whose [`Mark`]
//! was taken before it, at the action's next check: the same points where
//! an action notices the person taking over the mouse or keyboard, so a stop
//! gets the same guarantees (every held button and key let go, a drag
//! cancelled, nothing half-pressed).
//!
//! The caller takes a mark when a task begins and passes it to every action
//! of the task: a stop between two actions then ends the task, not only the
//! action that happened to be running.
//!
//! Buddy's administrator copy is another process. [`Link`] gives it the
//! stops: a counting semaphore Buddy releases once per stop, and the copy's
//! own stop count ([`follow`]) rises once per release. Both sides count the
//! same stops, so a mark sent as a number ([`Link::count`]) means the same
//! thing in the copy.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE};
use windows::Win32::System::Threading::{
    CreateSemaphoreW, INFINITE, OpenSemaphoreW, ReleaseSemaphore, SYNCHRONIZATION_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::core::HSTRING;

use crate::elevate::{UserOnly, random_hex};

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Semaphores of linked copies, by link id. Held across a raise, so a link
/// can't be closed while a stop is released to it.
static LINKS: Mutex<Vec<(u64, isize)>> = Mutex::new(Vec::new());
static NEXT_LINK: AtomicU64 = AtomicU64::new(1);

/// Stops every action marked before now, here and in linked copies.
/// Returns within microseconds.
pub fn raise() {
    let links = LINKS.lock().unwrap_or_else(|p| p.into_inner());
    GENERATION.fetch_add(1, Ordering::SeqCst);
    for &(_, h) in links.iter() {
        // SAFETY: the handle stays open while it is in LINKS (see Drop).
        let _ = unsafe { ReleaseSemaphore(HANDLE(h as *mut _), 1, None) };
    }
}

/// When a task began, in stops.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mark(u64);

impl Mark {
    pub fn now() -> Self {
        Self(GENERATION.load(Ordering::SeqCst))
    }

    /// Whether a stop was raised since this mark.
    pub fn stopped(self) -> bool {
        GENERATION.load(Ordering::SeqCst) > self.0
    }

    /// In a copy that [`follow`]s Buddy: the mark Buddy sent as a count.
    pub fn from_count(n: u64) -> Self {
        Self(n)
    }
}

/// Buddy's end of the stop line to a copy. Closed on drop.
#[derive(Debug)]
pub struct Link {
    id: u64,
    handle: HANDLE,
    /// Buddy's stop count when the link was made: the copy counts from it.
    base: u64,
    name: String,
}

// SAFETY: a semaphore handle may be used from any thread.
unsafe impl Send for Link {}
// SAFETY: as above.
unsafe impl Sync for Link {}

impl Link {
    /// A new stop line, only for this user, under a fresh random name.
    pub fn new() -> std::io::Result<Self> {
        let name = format!(r"Local\buddy-halt-{}", random_hex(16));
        let mut sec = UserOnly::new().ok_or_else(|| std::io::Error::other("no user identity"))?;
        // SAFETY: the attributes and name outlive the call; the handle is
        // closed in Drop.
        let handle = unsafe {
            CreateSemaphoreW(
                Some(sec.as_raw().cast()),
                0,
                i32::MAX,
                &HSTRING::from(&name),
            )
        }
        .map_err(std::io::Error::other)?;
        // SAFETY: reads this thread's last error, set by the call above.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // Someone holds the name first: not ours to use.
            // SAFETY: our handle from the call above.
            let _ = unsafe { CloseHandle(handle) };
            return Err(std::io::Error::other("the stop line's name was taken"));
        }
        let id = NEXT_LINK.fetch_add(1, Ordering::SeqCst);
        let mut links = LINKS.lock().unwrap_or_else(|p| p.into_inner());
        // Read under the lock: no stop can come between the base and the
        // link joining, so the copy sees exactly the stops after `base`.
        let base = GENERATION.load(Ordering::SeqCst);
        links.push((id, handle.0 as isize));
        Ok(Self {
            id,
            handle,
            base,
            name,
        })
    }

    /// The name the copy opens with [`follow`].
    pub fn name(&self) -> &str {
        &self.name
    }

    /// `mark` as the copy counts stops; None if it is already stopped.
    pub fn count(&self, mark: Mark) -> Option<u64> {
        if mark.stopped() {
            return None;
        }
        // Not stopped: no stop since the mark, so mark.0 is at least base
        // unless a stop came after the mark and before the link (stopped).
        mark.0.checked_sub(self.base)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        LINKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|&(id, _)| id != self.id);
        // SAFETY: our handle, no longer in LINKS.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// In the copy: raises a stop here for every stop Buddy sends on `name`,
/// from a thread that lives as long as the process.
pub fn follow(name: &str) -> std::io::Result<()> {
    // SAFETY: opens a named object for waiting only.
    let h = unsafe { OpenSemaphoreW(SYNCHRONIZATION_SYNCHRONIZE, false, &HSTRING::from(name)) }
        .map_err(std::io::Error::other)?;
    let h = h.0 as isize;
    std::thread::Builder::new()
        .name("buddy-halt".into())
        .spawn(move || {
            // SAFETY: the handle is never closed: the thread lives as long as
            // the process.
            while unsafe { WaitForSingleObject(HANDLE(h as *mut _), INFINITE) }.0 == 0 {
                raise();
            }
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // One test: the stop count is process-wide, so parallel tests would see
    // each other's stops.
    #[test]
    fn stops_end_what_was_marked_before_them_here_and_down_the_line() {
        let running = Mark::now();
        assert!(!running.stopped());
        raise();
        assert!(running.stopped());
        let after = Mark::now();
        assert!(!after.stopped());

        // A link counts from its creation; a mark from before a stop that
        // came earlier is already stopped and has no count.
        let link = Link::new().unwrap();
        assert_eq!(link.count(running), None);
        assert_eq!(link.count(after), Some(0));

        // Every stop is one release: waiting on the line sees each of them.
        // SAFETY: test-only wait on our own semaphore, with no blocking.
        let wait = || unsafe { WaitForSingleObject(link.handle, 0) }.0 == 0;
        assert!(!wait(), "no stop yet");
        raise();
        raise();
        assert!(after.stopped());
        assert!(wait() && wait() && !wait(), "two stops, two releases");
        let later = Mark::now();
        assert_eq!(link.count(later), Some(2));

        // A dropped link is no longer released to.
        drop(link);
        raise();
        assert!(later.stopped());
    }
}
