//! A frozen app must never freeze Buddy. A test window's thread stops
//! answering messages (as a hung app does) while it is in front; then:
//! - reading it gives up in bounded time (an error or a partial tree);
//! - a healthy window reads normally right after;
//! - a whole look at the frozen window still returns, with a warning, and the
//!   screen picture (so OCR can stand in for the missing controls).
//!
//! Twice, so recovery works more than once; then once more with the hung app
//! in another process (tests/hung_app.ps1), the case Buddy meets in real use.
//! Shows small windows for about 40 seconds.

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use buddy_see::{Eyes, Options};
use buddy_win::{Automation, Handle};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{COLOR_WINDOW, HBRUSH};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetForegroundWindow, GetMessageW, MSG, PostMessageW, PostThreadMessageW, RegisterClassW,
    SW_SHOW, SetForegroundWindow, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_QUIT,
    WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

/// Both tests need the window in front: they take the screen in turn.
static SCREEN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How long the app stays frozen each time.
const FREEZE: Duration = Duration::from_secs(8);
const WM_FREEZE: u32 = WM_APP + 1;

/// UI Automation gives up on an unresponsive app after its own timeouts
/// (1.5 s to connect, 2.5 s per request) and Buddy's worker after 4 s.
const READ_BUDGET: Duration = Duration::from_millis(4500);
/// A whole look runs capture and UI Automation side by side.
const LOOK_BUDGET: Duration = Duration::from_millis(5500);

extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if m == WM_FREEZE {
        std::thread::sleep(FREEZE);
        return LRESULT(0);
    }
    // SAFETY: forwards a message Windows sent to this window procedure.
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

struct TestWindow {
    hwnd: isize,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Drop for TestWindow {
    fn drop(&mut self) {
        // SAFETY: posts WM_QUIT to our own UI thread, which then destroys the window.
        let _ = unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) };
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn open(title: &'static str, x: i32) -> TestWindow {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        // SAFETY: plain window creation on this thread, which then pumps its
        // messages until WM_QUIT and destroys the window it created.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = w!("BuddyFrozenAppTest");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                hbrBackground: HBRUSH((COLOR_WINDOW.0 + 1) as usize as *mut _),
                ..Default::default()
            };
            RegisterClassW(&wc); // 0 when already registered: fine.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                class,
                &HSTRING::from(title),
                WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                x,
                80,
                480,
                260,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                w!("STATIC"),
                w!("Order total 4821 is due on Friday"),
                WS_CHILD | WS_VISIBLE,
                20,
                20,
                400,
                24,
                Some(hwnd),
                None,
                Some(instance.into()),
                None,
            );
            let _ = ShowWindow(hwnd, SW_SHOW);
            tx.send((hwnd.0 as isize, GetCurrentThreadId())).unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        }
    });
    let (hwnd, thread_id) = rx.recv().unwrap();
    TestWindow {
        hwnd,
        thread_id,
        thread: Some(thread),
    }
}

async fn to_front(window: &TestWindow) {
    to_front_hwnd(window.hwnd).await;
}

async fn to_front_hwnd(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    let t = Instant::now();
    // SAFETY: plain calls on our own live window.
    while unsafe { GetForegroundWindow() } != h {
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "could not bring the window to the front"
        );
        // SAFETY: as above.
        let _ = unsafe { SetForegroundWindow(h) };
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes the screen for about 20 s"]
async fn a_frozen_app_never_freezes_buddy() {
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let frozen = open("Buddy frozen app test", 60);
    let healthy = open("Buddy healthy app test", 600);
    let automation = Automation::new();
    let eyes = Eyes::new();
    let before = automation.snapshot(Handle(frozen.hwnd)).await.unwrap();
    assert!(before.nodes.len() >= 2, "the window and its label");

    for round in 1..=2 {
        to_front(&frozen).await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        // SAFETY: posts to our own window; its procedure then stops answering.
        unsafe {
            PostMessageW(
                Some(HWND(frozen.hwnd as *mut _)),
                WM_FREEZE,
                WPARAM(0),
                LPARAM(0),
            )
        }
        .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let frozen_since = Instant::now();

        let t = Instant::now();
        let read = automation.snapshot(Handle(frozen.hwnd)).await;
        let took = t.elapsed();
        eprintln!(
            "round {round}: frozen window read in {took:?}: {}",
            match &read {
                Ok(tree) => format!("{} nodes", tree.nodes.len()),
                Err(e) => e.to_string(),
            }
        );
        assert!(took < READ_BUDGET, "reading a frozen app took {took:?}");

        let t = Instant::now();
        let tree = automation
            .snapshot(Handle(healthy.hwnd))
            .await
            .expect("a healthy window must read right after a frozen one");
        eprintln!("round {round}: healthy window read in {:?}", t.elapsed());
        assert!(t.elapsed() < Duration::from_secs(2));
        assert!(tree.nodes.len() >= 2);

        let t = Instant::now();
        let obs = eyes
            .look(Options::default())
            .await
            .expect("a look must return while the app in front is frozen");
        let took = t.elapsed();
        eprintln!(
            "round {round}: look at {:?} in {took:?} ({:?}); {} controls, {} OCR lines, warnings {:?}",
            obs.window.as_ref().map(|w| &w.title),
            obs.timings,
            obs.elements.len(),
            obs.ocr_texts.len(),
            obs.warnings
        );
        assert!(took < LOOK_BUDGET, "a look took {took:?}");
        assert!(obs.frame.width > 0, "the screen picture is always taken");

        // Wait for the app to wake, then check it reads fully again.
        tokio::time::sleep(
            FREEZE.saturating_sub(frozen_since.elapsed()) + Duration::from_millis(500),
        )
        .await;
        let after = automation
            .snapshot(Handle(frozen.hwnd))
            .await
            .expect("the app answers again once it wakes");
        assert!(after.nodes.len() >= 2);
    }
}

/// Whether the window's thread answers a harmless message within 1 s.
fn answers(hwnd: isize) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_NULL};
    // SAFETY: WM_NULL does nothing; the call gives up after the timeout.
    unsafe {
        SendMessageTimeoutW(
            HWND(hwnd as *mut _),
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            1000,
            None,
        )
    }
    .0 != 0
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes the screen for about 15 s"]
async fn a_hung_app_in_another_process_never_freezes_buddy() {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let dir = std::env::temp_dir().join(format!("buddy-hung-app-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("hung_app.ps1");
    std::fs::write(&script, include_str!("hung_app.ps1")).unwrap();
    let flag = dir.join("freeze.flag");
    let mut app = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&script)
        .arg(&flag)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let t = Instant::now();
    let hwnd = loop {
        // SAFETY: plain lookup by exact title.
        let h = unsafe { FindWindowW(None, w!("Buddy hung app test")) };
        if let Some(h) = h.ok().filter(|h| !h.is_invalid()) {
            break h.0 as isize;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "the app did not open"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let eyes = Eyes::new();
    to_front_hwnd(hwnd).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let awake = eyes.look(Options::default()).await.unwrap();
    assert!(
        awake.elements.iter().any(|e| e.name == "Approve"),
        "the app reads normally while awake"
    );

    std::fs::write(&flag, "").unwrap();
    let t = Instant::now();
    while flag.exists() {
        assert!(t.elapsed() < Duration::from_secs(5), "the app never froze");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !answers(hwnd),
        "the app must really be frozen before the look"
    );
    let t = Instant::now();
    let obs = eyes
        .look(Options::default())
        .await
        .expect("a look must return");
    let took = t.elapsed();
    assert!(
        !answers(hwnd),
        "the app must still be frozen after the look"
    );
    eprintln!(
        "hung app in another process: look at {:?} in {took:?}; {} controls, {} OCR lines, warnings {:?}",
        obs.window.as_ref().map(|w| &w.title),
        obs.elements.len(),
        obs.ocr_texts.len(),
        obs.warnings
    );
    assert!(took < LOOK_BUDGET, "a look took {took:?}");

    // SAFETY: asks our own child app's window to close.
    let _ = unsafe {
        PostMessageW(
            Some(HWND(hwnd as *mut _)),
            windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    };
    let t = Instant::now();
    while app.try_wait().unwrap().is_none() {
        if t.elapsed() > Duration::from_secs(15) {
            let _ = app.kill();
            let _ = app.wait();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
}
