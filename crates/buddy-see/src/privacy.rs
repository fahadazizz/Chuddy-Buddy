//! Windows Buddy never looks at or acts in: password managers, Windows'
//! credential prompt, and any the person lists. Such a window is blacked out
//! in every frame before anything reads it (OCR, the model, a saved
//! screenshot), its controls and text are never read, and no action goes to
//! it. A wrong match only hides a window; a missed one could leak a secret,
//! so title matches are broad.

use buddy_win::WindowInfo;

/// Programs whose windows are always private (file names, any case).
const PROGRAMS: &[&str] = &[
    "1password.exe",
    "bitwarden.exe",
    "credentialuibroker.exe",
    "dashlane.exe",
    "enpass.exe",
    "keepass.exe",
    "keepassxc.exe",
    "keeperpasswordmanager.exe",
    "lastpass.exe",
    "nordpass.exe",
    "proton pass.exe",
    "roboform.exe",
];

/// Words in a window title that make it private (any case): a browser's or
/// the system's password store.
const TITLES: &[&str] = &["password manager", "credential manager", "passwords"];

#[derive(Debug, Clone)]
pub struct Privacy {
    programs: Vec<String>,
    titles: Vec<String>,
}

impl Default for Privacy {
    fn default() -> Self {
        Self::new(&[])
    }
}

impl Privacy {
    /// The built-in list plus the person's: entries ending in ".exe" are
    /// programs, others are words in a window title.
    pub fn new(listed: &[String]) -> Self {
        let mut programs: Vec<String> = PROGRAMS.iter().map(|s| (*s).to_owned()).collect();
        let mut titles: Vec<String> = TITLES.iter().map(|s| (*s).to_owned()).collect();
        for entry in listed {
            let e = entry.trim().to_lowercase();
            if e.is_empty() {
                continue;
            }
            if e.ends_with(".exe") {
                programs.push(e);
            } else {
                titles.push(e);
            }
        }
        Self { programs, titles }
    }

    pub fn is_private(&self, w: &WindowInfo) -> bool {
        let program = w.process.as_deref().map(str::to_lowercase);
        let title = w.title.to_lowercase();
        program.is_some_and(|p| self.programs.contains(&p))
            || self.titles.iter().any(|t| title.contains(t.as_str()))
    }
}

/// What a private window shows in place of its title.
pub const PRIVATE_TITLE: &str = "[private window]";

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_core::Rect;
    use buddy_win::Handle;

    fn window(process: &str, title: &str) -> WindowInfo {
        WindowInfo {
            handle: Handle(1),
            title: title.into(),
            class: String::new(),
            pid: 1,
            process: Some(process.into()),
            rect: Rect::new(0, 0, 10, 10),
            monitor: Handle(1),
            minimized: false,
            visible: true,
            cloaked: false,
            elevated: Some(false),
        }
    }

    #[test]
    fn password_managers_and_listed_windows_are_private_and_others_not() {
        let p = Privacy::new(&["MyBank.EXE".into(), "Online Banking".into(), " ".into()]);
        for (process, title) in [
            ("KeePassXC.exe", "Database.kdbx - KeePassXC"),
            ("brave.exe", "Password Manager - Brave"),
            ("explorer.exe", "Credential Manager"),
            ("brave.exe", "Settings - Passwords"),
            ("mybank.exe", "Accounts"),
            ("brave.exe", "Online banking | Example Bank - Brave"),
        ] {
            assert!(p.is_private(&window(process, title)), "{process} {title}");
        }
        for (process, title) in [
            ("brave.exe", "Order 2024-0917 - Brave"),
            ("CalculatorApp.exe", "Calculator"),
            ("explorer.exe", "Documents"),
        ] {
            assert!(!p.is_private(&window(process, title)), "{process} {title}");
        }
        // Built-ins hold with nothing listed.
        assert!(Privacy::default().is_private(&window("Bitwarden.exe", "Vault")));
    }
}
