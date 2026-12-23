//! Window helpers shared by the tests that drive real apps.
#![allow(dead_code)]

use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, WM_CLOSE,
};
use windows::core::BOOL;

#[derive(Debug, Clone)]
pub struct Top {
    pub hwnd: isize,
    pub title: String,
    pub class: String,
    pub pid: u32,
}

/// Shown windows. A cloaked one (a closed Store app kept suspended, a
/// window on another virtual desktop) is not on screen, so it is left out.
pub fn top_windows() -> Vec<Top> {
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec below, alive for the whole enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<Top>) };
        // SAFETY: plain queries on a window Windows just handed us.
        let mut cloaked = 0u32;
        // SAFETY: as above; DWMWA_CLOAKED writes a u32.
        let _ = unsafe {
            windows::Win32::Graphics::Dwm::DwmGetWindowAttribute(
                h,
                windows::Win32::Graphics::Dwm::DWMWA_CLOAKED,
                &mut cloaked as *mut u32 as *mut _,
                4,
            )
        };
        // SAFETY: as above.
        if unsafe { IsWindowVisible(h) }.as_bool() && cloaked == 0 {
            let mut buf = [0u16; 512];
            // SAFETY: as above; the buffer outlives the call.
            let n = unsafe { GetWindowTextW(h, &mut buf) }.max(0) as usize;
            let title = String::from_utf16_lossy(&buf[..n]);
            // SAFETY: as above.
            let n = unsafe { GetClassNameW(h, &mut buf) }.max(0) as usize;
            let class = String::from_utf16_lossy(&buf[..n]);
            let mut pid = 0;
            // SAFETY: as above.
            unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
            list.push(Top {
                hwnd: h.0 as isize,
                title,
                class,
                pid,
            });
        }
        true.into()
    }
    let mut list = Vec::new();
    // SAFETY: the callback only writes into `list`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut list as *mut _ as isize)) };
    list
}

pub async fn wait_for(what: &str, pick: impl Fn(&Top) -> bool) -> Top {
    let t = Instant::now();
    loop {
        if let Some(w) = top_windows().into_iter().find(|w| pick(w)) {
            return w;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "{what}: no window");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Brings `w` to the front the way Buddy does (UI Automation SetFocus).
pub async fn bring_to_front(w: &Top) {
    let automation = buddy_win::Automation::new();
    automation
        .bring_to_front(buddy_win::Handle(w.hwnd))
        .await
        .unwrap_or_else(|e| panic!("\"{}\" could not be brought to the front: {e}", w.title));
}

pub fn close(w: &Top) {
    // SAFETY: asks the window to close, as its close button would.
    let _ = unsafe { PostMessageW(Some(HWND(w.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

/// A small always-on-top window of the test's own, like another program's
/// floating window over the app (a player, a notification). Removed on drop.
pub struct Cover {
    pub hwnd: isize,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Cover {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::Graphics::Gdi::{GetStockObject, HBRUSH, WHITE_BRUSH};
        use windows::Win32::System::LibraryLoader::GetModuleHandleW;
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG, PostQuitMessage,
            RegisterClassW, TranslateMessage, WM_DESTROY, WNDCLASSW, WS_EX_NOACTIVATE,
            WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        use windows::core::w;

        unsafe extern "system" fn proc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if m == WM_DESTROY {
                // SAFETY: ends this thread's message loop.
                unsafe { PostQuitMessage(0) };
                return LRESULT(0);
            }
            // SAFETY: default handling for everything else.
            unsafe { DefWindowProcW(h, m, wp, lp) }
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            // SAFETY: a window class and window owned by this thread, with
            // its own message loop until the window is destroyed.
            unsafe {
                let inst = GetModuleHandleW(None).unwrap();
                let class = w!("BuddyTestCover");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(proc),
                    hInstance: inst.into(),
                    lpszClassName: class,
                    hbrBackground: HBRUSH(GetStockObject(WHITE_BRUSH).0),
                    ..Default::default()
                };
                RegisterClassW(&wc);
                let h = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    class,
                    w!("Test cover"),
                    WS_POPUP | WS_VISIBLE,
                    x,
                    y,
                    w,
                    h,
                    None,
                    None,
                    Some(inst.into()),
                    None,
                )
                .unwrap();
                tx.send(h.0 as isize).unwrap();
                let mut msg = MSG::default();
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        });
        let hwnd = rx.recv().unwrap();
        std::thread::sleep(Duration::from_millis(300));
        Self {
            hwnd,
            thread: Some(thread),
        }
    }
}

impl Drop for Cover {
    fn drop(&mut self) {
        // SAFETY: asks our own window to close; its thread then ends.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
