//! API keys: typed without echo, kept in Windows Credential Manager (per user,
//! this PC), never in a file, a log or the console.

use windows::Win32::Foundation::{ERROR_NOT_FOUND, FILETIME};
use windows::Win32::Security::Credentials::{
    CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
    CredReadW, CredWriteW,
};
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_ECHO_INPUT, GetConsoleMode, GetStdHandle, STD_INPUT_HANDLE, SetConsoleMode,
};
use windows::core::{HSTRING, PWSTR};

/// A secret string: never printed, and its bytes are overwritten when dropped.
pub struct Secret(String);

impl Secret {
    pub fn new(s: String) -> Self {
        Self(s)
    }

    /// The secret itself; keep the borrow short and never log it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zeros are valid UTF-8, so the String stays well formed.
        unsafe { self.0.as_mut_vec() }.fill(0);
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    #[error("the console can't hide typing here ({0}); run this in a normal terminal")]
    NoConsole(windows::core::Error),
    #[error("nothing was typed")]
    Empty,
    #[error("Windows Credential Manager refused: {0}")]
    Store(windows::core::Error),
    #[error("reading the console failed: {0}")]
    Read(std::io::Error),
}

/// The Credential Manager entry for a service, e.g. `Buddy/gemini`.
fn target(service: &str) -> HSTRING {
    HSTRING::from(format!("Buddy/{service}"))
}

/// Prints `prompt`, then reads one line with echo off, so the key never
/// appears on screen or in the console's history.
pub fn read_hidden(prompt: &str) -> Result<Secret, SecretError> {
    use std::io::Write;
    // SAFETY: plain query of this process's standard input handle.
    let input = unsafe { GetStdHandle(STD_INPUT_HANDLE) }.map_err(SecretError::NoConsole)?;
    let mut mode = CONSOLE_MODE::default();
    // SAFETY: `input` is this process's own handle; `mode` outlives the call.
    unsafe { GetConsoleMode(input, &mut mode) }.map_err(SecretError::NoConsole)?;
    // SAFETY: same handle; echo is restored below on every path.
    unsafe { SetConsoleMode(input, mode & !ENABLE_ECHO_INPUT) }.map_err(SecretError::NoConsole)?;
    print!("{prompt}");
    let _ = std::io::stdout().flush();
    let mut line = String::new();
    let read = std::io::stdin().read_line(&mut line);
    // SAFETY: puts back the mode read above.
    let _ = unsafe { SetConsoleMode(input, mode) };
    println!();
    let line = Secret::new(line);
    read.map_err(SecretError::Read)?;
    let trimmed = line.expose().trim();
    if trimmed.is_empty() {
        return Err(SecretError::Empty);
    }
    Ok(Secret::new(trimmed.to_owned()))
}

/// Stores (or replaces) the secret for `service`.
pub fn store(service: &str, secret: &Secret) -> Result<(), SecretError> {
    let target = target(service);
    let user = HSTRING::from("buddy");
    let blob = secret.expose().as_bytes();
    let cred = CREDENTIALW {
        Flags: CRED_FLAGS(0),
        Type: CRED_TYPE_GENERIC,
        TargetName: PWSTR(target.as_ptr() as *mut u16),
        Comment: PWSTR::null(),
        LastWritten: FILETIME::default(),
        CredentialBlobSize: blob.len() as u32,
        CredentialBlob: blob.as_ptr() as *mut u8,
        Persist: CRED_PERSIST_LOCAL_MACHINE,
        AttributeCount: 0,
        Attributes: std::ptr::null_mut(),
        TargetAlias: PWSTR::null(),
        UserName: PWSTR(user.as_ptr() as *mut u16),
    };
    // SAFETY: every pointer in `cred` points into `target`, `user` and `blob`,
    // which outlive the call; Windows copies them and does not write to them.
    unsafe { CredWriteW(&cred, 0) }.map_err(SecretError::Store)
}

/// The secret for `service`, or `None` if none is stored.
pub fn load(service: &str) -> Result<Option<Secret>, SecretError> {
    let target = target(service);
    let mut found: *mut CREDENTIALW = std::ptr::null_mut();
    // SAFETY: `found` receives a buffer Windows allocates; freed below.
    match unsafe { CredReadW(&target, CRED_TYPE_GENERIC, None, &mut found) } {
        Ok(()) => {}
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => return Ok(None),
        Err(e) => return Err(SecretError::Store(e)),
    }
    // SAFETY: on success `found` is a valid CREDENTIALW whose blob holds
    // `CredentialBlobSize` bytes; both stay valid until CredFree.
    let bytes = unsafe {
        let c = &*found;
        std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
    };
    // SAFETY: frees the buffer CredReadW allocated, once.
    unsafe { CredFree(found as *const _) };
    let text = String::from_utf8(bytes).map_err(|_| {
        SecretError::Store(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_UNEXPECTED,
        ))
    })?;
    Ok(Some(Secret::new(text)))
}

/// Removes the secret for `service`; `false` if there was none.
pub fn delete(service: &str) -> Result<bool, SecretError> {
    let target = target(service);
    // SAFETY: plain call with a valid wide string.
    match unsafe { CredDeleteW(&target, CRED_TYPE_GENERIC, None) } {
        Ok(()) => Ok(true),
        Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(false),
        Err(e) => Err(SecretError::Store(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_round_trips_through_credential_manager_and_is_never_printed() {
        let service = format!("test-{}", crate::elevate::random_hex(8));
        assert!(load(&service).unwrap().is_none());
        store(&service, &Secret::new("not-a-real-key-123".into())).unwrap();
        let back = load(&service).unwrap().expect("stored");
        assert_eq!(back.expose(), "not-a-real-key-123");
        assert_eq!(format!("{back:?}"), "Secret(***)");
        store(&service, &Secret::new("replaced".into())).unwrap();
        assert_eq!(load(&service).unwrap().unwrap().expose(), "replaced");
        assert!(delete(&service).unwrap());
        assert!(!delete(&service).unwrap());
        assert!(load(&service).unwrap().is_none());
    }
}
