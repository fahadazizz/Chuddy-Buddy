//! Monitors and windows, in physical pixels.

use buddy_core::Rect;
use serde::Serialize;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MONITORINFOEXW, MonitorFromWindow,
};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation};
use windows::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowRect,
    GetWindowThreadProcessId, InternalGetWindowText, IsIconic, IsWindowVisible,
};
use windows::core::BOOL;

/// A raw window or monitor handle. Plain data so it can cross threads; it is
/// only turned back into a handle inside this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, serde::Deserialize)]
#[serde(transparent)]
pub struct Handle(pub isize);

impl Handle {
    pub(crate) fn hwnd(self) -> HWND {
        HWND(self.0 as *mut _)
    }
    pub(crate) fn hmonitor(self) -> HMONITOR {
        HMONITOR(self.0 as *mut _)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct Monitor {
    pub handle: Handle,
    /// e.g. `\\.\DISPLAY1`
    pub device: String,
    /// The whole monitor.
    pub rect: Rect,
    /// Without the taskbar.
    pub work: Rect,
    pub dpi: u32,
    pub primary: bool,
}

impl Monitor {
    /// 1.0 at 100 %, 1.5 at 150 %.
    pub fn scale(&self) -> f32 {
        self.dpi as f32 / 96.0
    }
}

fn rect(r: RECT) -> Rect {
    Rect::from_ltrb(r.left, r.top, r.right, r.bottom)
}

fn monitor_info(handle: HMONITOR) -> Option<Monitor> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `info` is a correctly sized MONITORINFOEXW.
    let ok = unsafe { GetMonitorInfoW(handle, &mut info as *mut _ as *mut MONITORINFO) };
    if !ok.as_bool() {
        return None;
    }
    let (mut dx, mut dy) = (96, 96);
    // SAFETY: valid monitor handle and out-pointers.
    let dpi = unsafe { GetDpiForMonitor(handle, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) }
        .map(|_| dx)
        .unwrap_or(96);
    let name_len = info
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.szDevice.len());
    Some(Monitor {
        handle: Handle(handle.0 as isize),
        device: String::from_utf16_lossy(&info.szDevice[..name_len]),
        rect: rect(info.monitorInfo.rcMonitor),
        work: rect(info.monitorInfo.rcWork),
        dpi,
        primary: info.monitorInfo.dwFlags & 1 != 0, // MONITORINFOF_PRIMARY
    })
}

/// Every active monitor, primary first.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec passed below, alive for the whole enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(m);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let _ = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut handles as *mut _ as isize),
        )
    };
    let mut list: Vec<Monitor> = handles.into_iter().filter_map(monitor_info).collect();
    list.sort_by_key(|m| (!m.primary, m.rect.x, m.rect.y));
    list
}

/// What Buddy needs to know about a top-level window.
#[derive(Debug, Clone, PartialEq, Serialize, serde::Deserialize)]
pub struct WindowInfo {
    pub handle: Handle,
    pub title: String,
    pub class: String,
    pub pid: u32,
    /// Executable file name, e.g. `notepad.exe`; None if Windows won't say.
    pub process: Option<String>,
    /// The visible frame, without the invisible resize border.
    pub rect: Rect,
    pub monitor: Handle,
    pub minimized: bool,
    pub visible: bool,
    /// Hidden by the shell (another virtual desktop, a suspended app).
    pub cloaked: bool,
    /// The process runs as administrator. Buddy can't read or control such a
    /// window without being elevated itself. None when that can't be determined.
    pub elevated: Option<bool>,
}

/// The window that has the keyboard, if any.
pub fn foreground_window() -> Option<WindowInfo> {
    // SAFETY: no preconditions.
    let hwnd = unsafe { GetForegroundWindow() };
    (!hwnd.is_invalid()).then(|| window_info(Handle(hwnd.0 as isize)))
}

/// The app windows a person could switch to, front to back: visible, not
/// hidden by the shell, not owned by another window, with a title.
pub fn app_windows() -> Vec<WindowInfo> {
    top_windows()
        .into_iter()
        .filter(|(w, owned)| !owned && !w.title.is_empty())
        .map(|(w, _)| w)
        .collect()
}

/// Every top-level window on screen, front to back, dialogs and pop-ups
/// included: visible and not hidden by the shell.
pub fn visible_windows() -> Vec<WindowInfo> {
    top_windows().into_iter().map(|(w, _)| w).collect()
}

/// Visible, uncloaked top-level windows front to back, with whether each is
/// owned by another window.
fn top_windows() -> Vec<(WindowInfo, bool)> {
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec below, alive for the whole enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<(Handle, bool)>) };
        // SAFETY: plain queries on a window Windows just handed us.
        let owned = unsafe { GetWindow(h, GW_OWNER) }.is_ok_and(|o| !o.is_invalid());
        // SAFETY: as above.
        if unsafe { IsWindowVisible(h) }.as_bool() {
            list.push((Handle(h.0 as isize), owned));
        }
        true.into()
    }
    let mut handles: Vec<(Handle, bool)> = Vec::new();
    // SAFETY: the callback only touches `handles`, which outlives the call.
    let _ = unsafe {
        EnumWindows(
            Some(each),
            LPARAM(&mut handles as *mut Vec<(Handle, bool)> as isize),
        )
    };
    handles
        .into_iter()
        .map(|(h, owned)| (window_info(h), owned))
        .filter(|(w, _)| !w.cloaked)
        .collect()
}

/// Whether the window's thread answers a message that does nothing within
/// `within`. A hung app does not; input sent to it waits in its queue and
/// lands whenever it wakes. Blocks up to `within`.
pub fn responds(window: Handle, within: std::time::Duration) -> bool {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
    // SAFETY: WM_NULL does nothing; the call gives up after the timeout.
    unsafe {
        SendMessageTimeoutW(
            window.hwnd(),
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            within.as_millis().min(u32::MAX as u128) as u32,
            None,
        )
    }
    .0 != 0
}

pub fn window_info(handle: Handle) -> WindowInfo {
    let hwnd = handle.hwnd();
    // SAFETY: every call below only reads properties of `hwnd`; Windows
    // validates the handle and fails cleanly if it is stale.
    unsafe {
        // InternalGetWindowText never sends the window a message. GetWindowText
        // sends WM_GETTEXT to windows of this process and waits with no limit,
        // so a hung window of Buddy's own would hang every look
        // (tests/frozen_app.rs in buddy-see).
        let mut title = vec![0u16; 1024];
        let n = InternalGetWindowText(hwnd, &mut title).max(0) as usize;
        let mut class = [0u16; 256];
        let c = GetClassNameW(hwnd, &mut class).max(0) as usize;
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));

        let mut frame = RECT::default();
        let r = if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut frame as *mut _ as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            rect(frame)
        } else {
            let mut outer = RECT::default();
            let _ = GetWindowRect(hwnd, &mut outer);
            rect(outer)
        };
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut _ as *mut _,
            std::mem::size_of::<u32>() as u32,
        );
        let (process, elevated) = process_facts(pid);
        WindowInfo {
            handle,
            title: String::from_utf16_lossy(&title[..n]),
            class: String::from_utf16_lossy(&class[..c]),
            pid,
            process,
            rect: r,
            monitor: Handle(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST).0 as isize),
            minimized: IsIconic(hwnd).as_bool(),
            visible: IsWindowVisible(hwnd).as_bool(),
            cloaked: cloaked != 0,
            elevated,
        }
    }
}

fn process_facts(pid: u32) -> (Option<String>, Option<bool>) {
    // SAFETY: the process handle is checked, used only for queries and closed.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, None);
        };
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let name = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(path.as_mut_ptr()),
            &mut len,
        )
        .ok()
        .map(|_| {
            let full = String::from_utf16_lossy(&path[..len as usize]);
            full.rsplit('\\').next().unwrap_or(&full).to_owned()
        });
        let mut token = Default::default();
        // A medium-integrity process can't open an elevated process's token.
        let elevated = match OpenProcessToken(process, TOKEN_QUERY, &mut token) {
            Ok(()) => {
                let mut e = TOKEN_ELEVATION::default();
                let mut got = 0;
                let r = GetTokenInformation(
                    token,
                    TokenElevation,
                    Some(&mut e as *mut _ as *mut _),
                    std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                    &mut got,
                );
                let _ = CloseHandle(token);
                r.ok().map(|_| e.TokenIsElevated != 0)
            }
            Err(_) => Some(true),
        };
        let _ = CloseHandle(process);
        (name, elevated)
    }
}

/// The clipboard's change count: it moves when anything is cut or copied
/// (no clipboard content is read).
pub fn clipboard_seq() -> u32 {
    // SAFETY: plain query.
    unsafe { windows::Win32::System::DataExchange::GetClipboardSequenceNumber() }
}

/// Asks a window to close, as its close button would (WM_CLOSE). The app
/// may still ask to save first.
pub fn close_window(window: Handle) {
    use windows::Win32::Foundation::WPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    // SAFETY: posting a message to a window handle is harmless even if the
    // window is gone (the call just fails).
    let _ = unsafe {
        PostMessageW(
            Some(HWND(window.0 as *mut _)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_is_one_primary_monitor_and_it_comes_first() {
        let list = monitors();
        assert!(!list.is_empty());
        assert!(list[0].primary);
        assert_eq!(list.iter().filter(|m| m.primary).count(), 1);
        for m in &list {
            assert!(!m.rect.is_empty() && m.rect.contains_rect(m.work), "{m:?}");
            assert!(m.dpi >= 96, "{m:?}");
        }
    }
}
