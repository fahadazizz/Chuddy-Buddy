//! Working in administrator windows, with the person's approval each time.
//!
//! Windows keeps a normal program from reading or sending input to a window
//! that runs as administrator. Buddy stays a normal program; for a task that
//! needs such a window it asks the person, then starts an elevated copy of
//! itself through "Run as administrator" (the UAC prompt is the person's to
//! answer). That copy does the looking and acting for the task over a private
//! pipe and exits when the task ends.
//!
//! The pipe is the boundary, so both ends check each other:
//! - its name is random (128 bits) and only the current user may open it;
//!   Buddy creates it first, so no other program can hold the name;
//! - Buddy accepts only the process it launched;
//! - the elevated copy accepts only a pipe served by the Buddy that launched
//!   it, running the same buddy.exe as itself.

use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_ELEVATION, TOKEN_QUERY,
    TOKEN_USER, TokenElevation, TokenUser,
};
use windows::Win32::System::Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
use windows::core::{HSTRING, PCWSTR, PWSTR};

#[derive(Debug, thiserror::Error)]
pub enum ElevateError {
    #[error("you said no to running Buddy as administrator, so it did not")]
    Declined,
    #[error("Buddy could not start as administrator: {0}")]
    Failed(String),
}

/// Whether this process runs as administrator.
pub fn is_elevated() -> bool {
    // SAFETY: queries this process's own token, closed before returning.
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut e = TOKEN_ELEVATION::default();
        let mut got = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut e as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut got,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && e.TokenIsElevated != 0
    }
}

/// `n` random bytes from the system's generator, as hex.
pub fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    // SAFETY: fills our own buffer.
    let status = unsafe { BCryptGenRandom(None, &mut b, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
    assert!(status.is_ok(), "the system random generator failed");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A process Buddy started; its handle closes on drop.
#[derive(Debug)]
pub struct Started {
    pub pid: u32,
    handle: HANDLE,
}

// SAFETY: a process handle may be used from any thread.
unsafe impl Send for Started {}
// SAFETY: as above; only queries go through a shared reference.
unsafe impl Sync for Started {}

impl Started {
    /// Its exit code, once it has ended.
    pub fn exit_code(&self) -> Option<u32> {
        // SAFETY: our own valid process handle.
        unsafe {
            if WaitForSingleObject(self.handle, 0).0 != 0 {
                return None;
            }
            let mut code = 0;
            GetExitCodeProcess(self.handle, &mut code).ok()?;
            Some(code)
        }
    }
}

impl Drop for Started {
    fn drop(&mut self) {
        // SAFETY: closes the handle ShellExecuteEx gave us.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

/// Starts `exe args` as administrator. Windows shows its UAC prompt; this
/// blocks until the person answers (run it off the async threads).
pub fn run_as_admin(exe: &Path, args: &str) -> Result<Started, ElevateError> {
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: windows::core::w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_HIDE.0,
        ..Default::default()
    };
    // SAFETY: every string outlives the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) if !info.hProcess.is_invalid() => {
            // SAFETY: the handle we asked for.
            let pid = unsafe { windows::Win32::System::Threading::GetProcessId(info.hProcess) };
            Ok(Started {
                pid,
                handle: info.hProcess,
            })
        }
        Ok(()) => Err(ElevateError::Failed("Windows gave no process".into())),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Err(ElevateError::Declined),
        Err(e) => Err(ElevateError::Failed(e.message())),
    }
}

/// The full path of process `pid`'s program.
pub fn process_image(pid: u32) -> Option<PathBuf> {
    // SAFETY: a limited query handle, closed before returning.
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let r =
            QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(p);
        r.ok()?;
        Some(PathBuf::from(String::from_utf16_lossy(
            &buf[..len as usize],
        )))
    }
}

/// Whether two paths name the same program file.
pub fn same_program(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The process at the client end of our pipe server.
pub fn pipe_client_pid(pipe: &impl AsRawHandle) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: a live pipe handle owned by the caller.
    unsafe { GetNamedPipeClientProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }.ok()?;
    Some(pid)
}

/// The process at the server end of our pipe client.
pub fn pipe_server_pid(pipe: &impl AsRawHandle) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: as above.
    unsafe { GetNamedPipeServerProcessId(HANDLE(pipe.as_raw_handle()), &mut pid) }.ok()?;
    Some(pid)
}

/// The current user's SID as text, e.g. "S-1-5-21-...".
fn user_sid() -> Option<String> {
    // SAFETY: queries this process's own token; buffers outlive the calls.
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut need = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut need);
        let mut buf = vec![0u8; need as usize];
        let r = GetTokenInformation(
            token,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            need,
            &mut need,
        );
        let _ = CloseHandle(token);
        r.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let text = s.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(s.0.cast())));
        text
    }
}

/// Security for a pipe only the current user can open (any integrity
/// level: the elevated copy runs as the same user). Freed on drop.
pub struct UserOnly {
    sd: PSECURITY_DESCRIPTOR,
    attrs: SECURITY_ATTRIBUTES,
}

impl std::fmt::Debug for UserOnly {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("UserOnly")
    }
}

impl UserOnly {
    pub fn new() -> Option<Self> {
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{})", user_sid()?));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: parses our own string into a descriptor freed in Drop.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .ok()?;
        }
        Some(Self {
            sd,
            attrs: SECURITY_ATTRIBUTES {
                nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: sd.0,
                bInheritHandle: false.into(),
            },
        })
    }

    /// For `ServerOptions::create_with_security_attributes_raw`.
    pub fn as_raw(&mut self) -> *mut std::ffi::c_void {
        (&mut self.attrs as *mut SECURITY_ATTRIBUTES).cast()
    }
}

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: the descriptor came from LocalAlloc in the SDDL call.
        let _ = unsafe { LocalFree(Some(HLOCAL(self.sd.0))) };
    }
}

/// A pipe server named `name` that only the current user can open, only
/// from this computer, and only once: creating it fails if the name exists,
/// so nobody can hold it first.
pub fn user_only_pipe(
    name: &str,
) -> std::io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
    let mut sec = UserOnly::new().ok_or_else(|| std::io::Error::other("no user identity"))?;
    let mut o = tokio::net::windows::named_pipe::ServerOptions::new();
    o.first_pipe_instance(true)
        .reject_remote_clients(true)
        .max_instances(1);
    // SAFETY: the attributes stay alive for the call.
    unsafe { o.create_with_security_attributes_raw(name, sec.as_raw()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_names_differ_and_have_the_asked_length() {
        let (a, b) = (random_hex(16), random_hex(16));
        assert_eq!(a.len(), 32);
        assert_ne!(a, b);
    }

    #[test]
    fn this_test_runs_unelevated_and_knows_its_own_program() {
        // Tests run as the person, not as administrator.
        assert!(!is_elevated());
        let me = process_image(std::process::id()).unwrap();
        assert!(same_program(&me, &std::env::current_exe().unwrap()));
        assert!(UserOnly::new().is_some());
    }
}
