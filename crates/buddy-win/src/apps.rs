//! Opening things the way a person does: an app by the name the Start menu
//! shows (Windows' own Apps folder: desktop and Store apps alike, so nothing
//! is listed by hand), or a file, folder or web address with its default
//! app.

use windows::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, IEnumShellItems, IShellItem, KF_FLAG_DEFAULT,
    SHGetKnownFolderItem, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows_core::{HSTRING, PCWSTR, PWSTR};

/// An app as the Start menu lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// What the Start menu shows, e.g. "Calculator".
    pub name: String,
    /// What opens it (an app ID or a program path).
    pub id: String,
}

/// Runs `f` on a fresh single-threaded apartment thread, as the shell's
/// objects and ShellExecute expect.
fn on_sta<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T, String> {
    std::thread::Builder::new()
        .name("shell".into())
        .spawn(move || {
            // SAFETY: plain apartment initialisation for this new thread,
            // balanced below when it succeeded.
            let ok =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
                    .is_ok();
            let r = f();
            if ok {
                // SAFETY: balances the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            r
        })
        .map_err(|e| e.to_string())?
        .join()
        .map_err(|_| "the shell thread panicked".to_string())
}

fn take(p: PWSTR) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: the shell returned a valid, NUL-terminated string it allocated
    // with CoTaskMemAlloc; it is read once, then freed exactly once.
    let s = unsafe { p.to_string() }.unwrap_or_default();
    // SAFETY: as above.
    unsafe { CoTaskMemFree(Some(p.0 as *const _)) };
    s
}

/// Every app in the Start menu's list.
pub fn list() -> Result<Vec<App>, String> {
    on_sta(|| -> windows::core::Result<Vec<App>> {
        // SAFETY: plain shell calls on this STA thread; every object is
        // released when dropped and every string freed by `take`.
        unsafe {
            let folder: IShellItem =
                SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None)?;
            let items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            let mut out = Vec::new();
            loop {
                let mut got = [None];
                let mut n = 0;
                if items.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                    break;
                }
                let Some(item) = got[0].take() else { break };
                let name = item
                    .GetDisplayName(SIGDN_NORMALDISPLAY)
                    .map(take)
                    .unwrap_or_default();
                let id = item
                    .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                    .map(take)
                    .unwrap_or_default();
                if !name.is_empty() && !id.is_empty() {
                    out.push(App { name, id });
                }
            }
            Ok(out)
        }
    })?
    .map_err(|e| e.message().to_string())
}

/// The app a person means by `wanted`: the same name (ignoring case), else
/// the one whose name holds it as whole words, shortest first ("Word" picks
/// "Word", not "WordPad Help"). None: no such app.
pub fn find<'a>(apps: &'a [App], wanted: &str) -> Option<&'a App> {
    let w = wanted.trim().to_lowercase();
    if w.is_empty() {
        return None;
    }
    if let Some(a) = apps.iter().find(|a| a.name.to_lowercase() == w) {
        return Some(a);
    }
    let words = |s: &str| -> Vec<String> {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|x| !x.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let ww = words(&w);
    apps.iter()
        .filter(|a| {
            let aw = words(&a.name);
            aw.windows(ww.len()).any(|win| win == ww.as_slice())
        })
        .min_by_key(|a| a.name.len())
}

/// Opens `target` (an app ID from [`list`], a path or a web address) with
/// Windows' shell, as double-clicking it would.
pub fn shell_open(target: &str) -> Result<(), String> {
    let target = target.to_owned();
    on_sta(move || {
        let file = HSTRING::from(target.as_str());
        // SAFETY: plain shell call; the strings outlive it.
        let r = unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &file,
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecute returns a value above 32 on success.
        if r.0 as isize > 32 {
            Ok(())
        } else {
            Err(format!("Windows could not open it (code {})", r.0 as isize))
        }
    })?
}

/// Opens an app from [`list`].
pub fn launch(app: &App) -> Result<(), String> {
    shell_open(&format!("shell:AppsFolder\\{}", app.id))
}

/// Whether Windows shows file names without their extensions (Explorer's
/// "hide extensions for known file types", on by default). Read only.
pub fn hides_file_extensions() -> bool {
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    use windows::core::w;
    let mut v: u32 = 1;
    let mut n = std::mem::size_of::<u32>() as u32;
    // SAFETY: the out-pointers live through the call and fit a DWORD.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced"),
            w!("HideFileExt"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut v).cast()),
            Some(&raw mut n),
        )
    };
    // Absent: Windows' default, hidden.
    r.is_err() || v != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(n: &str) -> App {
        App {
            name: n.into(),
            id: n.into(),
        }
    }

    #[test]
    fn finds_the_app_a_person_means() {
        let apps = vec![
            app("WordPad"),
            app("Word"),
            app("Calculator"),
            app("Paint 3D"),
            app("Paint"),
        ];
        assert_eq!(find(&apps, "word").unwrap().name, "Word");
        assert_eq!(find(&apps, "calculator").unwrap().name, "Calculator");
        assert_eq!(find(&apps, "paint").unwrap().name, "Paint");
        assert_eq!(find(&apps, "3d").unwrap().name, "Paint 3D");
        assert!(
            find(&apps, "calc").is_none(),
            "part of a word is not a name"
        );
        assert!(find(&apps, "").is_none());
    }

    #[test]
    fn the_start_menu_lists_this_pcs_apps() {
        let apps = list().unwrap();
        assert!(apps.len() > 5, "{} apps", apps.len());
        // Every Windows 11 has these (Notepad can be removed, and was on
        // the PC this was written on). The list itself stays out of the
        // message: it is the person's.
        for a in ["Calculator", "Settings", "File Explorer"] {
            assert!(find(&apps, a).is_some(), "no {a} among {} apps", apps.len());
        }
    }
}
