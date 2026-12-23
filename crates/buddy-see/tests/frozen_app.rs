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
    SW_SHOW, ShowWindow, TranslateMessage, WINDOW_EX_STYLE, WM_APP, WM_QUIT, WNDCLASSW, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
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

/// Brings the window to the front the way Buddy does (UI Automation focus):
/// SetForegroundWindow is refused to a background process by Windows'
/// foreground lock, which made these tests fail whenever they ran second.
async fn to_front_hwnd(hwnd: isize) {
    let h = HWND(hwnd as *mut _);
    let automation = Automation::new();
    let t = Instant::now();
    // SAFETY: plain query.
    while unsafe { GetForegroundWindow() } != h {
        assert!(
            t.elapsed() < Duration::from_secs(5),
            "could not bring the window to the front"
        );
        let _ = automation.bring_to_front(Handle(hwnd)).await;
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

/// The hung app in its own process (tests/hung_app.ps1). Closed on drop,
/// whatever the test found.
struct HungApp {
    child: std::process::Child,
    hwnd: isize,
    dir: std::path::PathBuf,
    flag: std::path::PathBuf,
}

impl HungApp {
    async fn start() -> Self {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let dir = std::env::temp_dir().join(format!("buddy-hung-app-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("hung_app.ps1");
        std::fs::write(&script, include_str!("hung_app.ps1")).unwrap();
        let flag = dir.join("freeze.flag");
        let child = std::process::Command::new("powershell.exe")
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
        Self {
            child,
            hwnd,
            dir,
            flag,
        }
    }

    /// Hangs it for 8 s (hung_app.ps1); returns once it really does not answer.
    async fn freeze(&self) -> Instant {
        std::fs::write(&self.flag, "").unwrap();
        let t = Instant::now();
        while self.flag.exists() {
            assert!(t.elapsed() < Duration::from_secs(5), "the app never froze");
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let since = Instant::now();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!answers(self.hwnd), "the app must really be frozen");
        since
    }

    async fn wait_awake(&self, max: Duration) {
        let t = Instant::now();
        while !answers(self.hwnd) {
            assert!(t.elapsed() < max, "the app never woke");
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }
}

impl Drop for HungApp {
    fn drop(&mut self) {
        // SAFETY: asks our own child app's window to close.
        let _ = unsafe {
            PostMessageW(
                Some(HWND(self.hwnd as *mut _)),
                windows::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                WPARAM(0),
                LPARAM(0),
            )
        };
        let t = Instant::now();
        while self.child.try_wait().ok().flatten().is_none() {
            if t.elapsed() > Duration::from_secs(20) {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes the screen for about 15 s"]
async fn a_hung_app_in_another_process_never_freezes_buddy() {
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let app = HungApp::start().await;
    let hwnd = app.hwnd;
    let eyes = Eyes::new();
    to_front_hwnd(hwnd).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let awake = eyes.look(Options::default()).await.unwrap();
    assert!(
        awake.elements.iter().any(|e| e.name == "Approve"),
        "the app reads normally while awake"
    );
    assert!(!awake.not_responding);

    app.freeze().await;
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
    assert!(
        obs.not_responding,
        "the look says the app is not responding"
    );
    app.wait_awake(Duration::from_secs(15)).await;
}

/// A person used the PC during the action (physical input counted since
/// `c0`), so Buddy rightly did not count it: the case is not judged.
/// Interrupted with no physical input at all would be Buddy's fault.
fn disturbed(o: &buddy_see::hands::Outcome, c0: (u64, u64, u64)) -> bool {
    let c = buddy_win::presence::counts();
    let moved = (c.0 - c0.0, c.1 - c0.1, c.2 - c0.2);
    let interrupted = matches!(o, buddy_see::hands::Outcome::Interrupted { .. });
    if interrupted {
        eprintln!("  interrupted; physical input since: {moved:?} (moves, buttons, keys)");
        assert!(
            moved != (0, 0, 0),
            "interrupted though nobody touched the mouse or keyboard"
        );
        eprintln!("  DISTURBED by a person: not judged");
    }
    interrupted
}

/// Buddy sends nothing to an app that is not answering (it would land
/// whenever the app wakes), and an app that hangs during an action is
/// reported as such: not done, not nothing, not repeated.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "takes the screen for about 50 s"]
async fn a_hung_app_gets_no_input_and_a_hang_during_an_action_is_reported() {
    use buddy_see::hands::{Expect, Gesture, Outcome, Target};
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let app = HungApp::start().await;
    let eyes = Eyes::new();
    to_front_hwnd(app.hwnd).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let awake = eyes.look(Options::default()).await.unwrap();
    let id = |o: &buddy_see::Observation, name: &str| {
        o.elements
            .iter()
            .find(|e| e.name == name)
            .unwrap_or_else(|| panic!("no {name:?}: {:?}", o.elements))
            .id
    };
    let (note, approve) = (id(&awake, "Note"), id(&awake, "Approve"));

    // 1. Hung before Buddy acts, on a look taken while it was awake.
    app.freeze().await;
    let refused = |what: &str, r: &buddy_see::hands::Report, took: Duration| {
        eprintln!("  hung, {what}: {:?} in {took:?}", r.outcome);
        assert!(
            matches!(&r.outcome, Outcome::Refused { reason } if reason.contains("not responding")),
            "{what} into a hung app must be refused: {:?}",
            r.outcome
        );
        assert!(took < Duration::from_millis(1500), "{what} took {took:?}");
    };
    let t = Instant::now();
    let r = eyes
        .type_text(
            &awake,
            Some(note),
            "should never arrive",
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    refused("type", &r, t.elapsed());
    let t = Instant::now();
    let r = eyes
        .pointer(
            &awake,
            Gesture::click(Target::Element(note)),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    refused("click", &r, t.elapsed());
    let t = Instant::now();
    let r = eyes
        .act(
            &awake,
            approve,
            buddy_win::Verb::Press,
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    refused("press", &r, t.elapsed());
    let t = Instant::now();
    let r = eyes
        .press_keys(&awake, None, "Enter", None, buddy_win::halt::Mark::now())
        .await;
    refused("keys", &r, t.elapsed());
    app.wait_awake(Duration::from_secs(15)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let o = eyes.look(Options::default()).await.unwrap();
    let field = o.elements.iter().find(|e| e.name == "Note").unwrap();
    assert_eq!(
        field.value.as_deref().unwrap_or(""),
        "",
        "nothing reached the field after it woke"
    );
    assert!(
        !o.app_texts.iter().any(|t| t.text.starts_with("Approved")),
        "no press reached the app after it woke"
    );

    // 2. Busy for 3 s after the action (Save): a wait, not a hang. Buddy
    // waits it out and verifies.
    let o = eyes.look(Options::default()).await.unwrap();
    let c0 = buddy_win::presence::counts();
    let t = Instant::now();
    let r = eyes
        .act(
            &o,
            id(&o, "Save"),
            buddy_win::Verb::Press,
            Some(Expect::Appears("Saved 1".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    eprintln!(
        "  press that keeps the app busy 3 s: {:?} in {:?}",
        r.outcome,
        t.elapsed()
    );
    if !disturbed(&r.outcome, c0) {
        assert!(
            matches!(r.outcome, Outcome::Verified { .. }),
            "a short busy spell is waited out: {:?}",
            r.outcome
        );
    }

    // 3. Hangs because of the action itself (Approve freezes it for 15 s).
    let o = eyes.look(Options::default()).await.unwrap();
    let t = Instant::now();
    let r = eyes
        .act(
            &o,
            id(&o, "Approve"),
            buddy_win::Verb::Press,
            Some(Expect::Appears("Approved 1".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    let took = t.elapsed();
    eprintln!(
        "  press that hangs the app: {:?} ({:?}) in {took:?}",
        r.outcome, r.check
    );
    assert!(
        matches!(r.outcome, Outcome::StoppedResponding { .. }),
        "a press that hangs the app must be reported as such: {:?}",
        r.outcome
    );
    assert!(took < Duration::from_secs(15), "Buddy waited {took:?}");
    app.wait_awake(Duration::from_secs(25)).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    // Read the app's own window, not whatever is in front: after a hang of
    // over 5 s Windows shows a "Not Responding" ghost in its place, and the
    // front may not come back to the app when it wakes.
    let tree = Automation::new()
        .snapshot(Handle(app.hwnd))
        .await
        .expect("the woken app reads");
    let shown: Vec<_> = tree
        .nodes
        .iter()
        .map(|n| n.name.clone())
        .filter(|t| t.starts_with("Approved"))
        .collect();
    eprintln!("  after it woke: {shown:?}");
    assert_eq!(shown, ["Approved 1"], "pressed exactly once, not repeated");
}
