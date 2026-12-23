//! M1 acceptance: Buddy's eyes measured against a window whose every control
//! position and text is known. It opens a small topmost window for about a
//! second and never takes the keyboard focus.
//!
//! - UI Automation rectangles equal the real window rectangles, to the pixel.
//! - In the captured frame, the 1 px ring just outside each control is the
//!   magenta background and the ring just inside is not: boxes are exact.
//! - Every capture shows the screen as it is now: reused capture items never
//!   hand back an old picture.
//! - OCR reads known 9 pt and 12 pt labels; accuracy per upscale is printed
//!   through the real capture path; `Prep::SCREEN` must reach 95 % of
//!   characters. (UI Automation reads the same labels exactly; see above.)

use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use buddy_core::{Point, Rect, Role};
use buddy_win::{Automation, Capturer, Frame, Handle, Reader, monitors};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush, DEFAULT_CHARSET,
    DeleteObject, FF_DONTCARE, FW_NORMAL, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS,
    UpdateWindow,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GCLP_HBRBACKGROUND, GetMessageW, GetWindowRect, MSG, PostThreadMessageW, RegisterClassW,
    SW_SHOWNOACTIVATE, SendMessageW, SetClassLongPtrW, ShowWindow, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_QUIT, WM_SETFONT, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{HSTRING, w};

/// Tests here share the screen area, so they run one at a time.
static SCREEN: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const BUTTONS: [&str; 3] = ["Alpha", "Bravo", "Charlie"];
const LABELS: [&str; 6] = [
    "Please verify critical facts before sending",
    "Invoice 2024-0917 total $1,284.50",
    "Open File Explorer",
    "Wi-Fi connected, secured",
    "Downloads (14 items)",
    "Last saved at 10:42 AM",
];

struct Control {
    text: String,
    hwnd: isize,
    rect: Rect,
}

struct TestWindow {
    hwnd: isize,
    rect: Rect,
    buttons: Vec<Control>,
    labels: Vec<Control>,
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

extern "system" fn wndproc(h: HWND, m: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: forwards a message Windows sent to this window procedure.
    unsafe { DefWindowProcW(h, m, wp, lp) }
}

fn window_rect(hwnd: isize) -> Rect {
    let mut r = RECT::default();
    // SAFETY: valid handle from CreateWindowExW; out-pointer is valid.
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r).unwrap() };
    Rect::from_ltrb(r.left, r.top, r.right, r.bottom)
}

/// Opens the test window at `origin` (physical pixels) on its own UI thread.
fn open(origin: Point, dpi: u32) -> TestWindow {
    let (tx, rx) = mpsc::channel();
    let thread = std::thread::spawn(move || {
        // SAFETY: plain window creation on this thread, which then pumps its
        // messages until WM_QUIT and destroys the window it created.
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let class = w!("BuddyKnownWindow");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                hbrBackground: CreateSolidBrush(COLORREF(0x00FF_00FF)), // magenta
                ..Default::default()
            };
            RegisterClassW(&wc); // 0 when already registered by an earlier test: fine.
            let scale = |v: i32| v * dpi as i32 / 96;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class,
                w!("Buddy known window"),
                WS_POPUP,
                origin.x,
                origin.y,
                scale(640),
                scale(400),
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            let child = |class: &HSTRING, text: &str, style: WINDOW_STYLE, x, y, w, h| {
                CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    class,
                    &HSTRING::from(text),
                    WS_CHILD | WS_VISIBLE | style,
                    scale(x),
                    scale(y),
                    scale(w),
                    scale(h),
                    Some(hwnd),
                    None,
                    Some(instance.into()),
                    None,
                )
                .unwrap()
                .0 as isize
            };
            let buttons: Vec<(String, isize)> = BUTTONS
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let h = child(
                        &HSTRING::from("BUTTON"),
                        t,
                        WINDOW_STYLE(BS_PUSHBUTTON as u32),
                        30 + i as i32 * 160,
                        30,
                        120,
                        36,
                    );
                    (t.to_string(), h)
                })
                .collect();
            let font = |points: i32| {
                CreateFontW(
                    -(points * dpi as i32 / 72),
                    0,
                    0,
                    0,
                    FW_NORMAL.0 as i32,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    FF_DONTCARE.0 as u32,
                    w!("Segoe UI"),
                )
            };
            let (small, large) = (font(9), font(12));
            let labels: Vec<(String, isize)> = LABELS
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let (f, y) = if i < 3 {
                        (small, 100 + i as i32 * 34)
                    } else {
                        (large, 100 + i as i32 * 44)
                    };
                    let h = child(&HSTRING::from("STATIC"), t, WINDOW_STYLE(0), 30, y, 560, 30);
                    SendMessageW(
                        HWND(h as *mut _),
                        WM_SETFONT,
                        Some(WPARAM(f.0 as usize)),
                        Some(LPARAM(1)),
                    );
                    (t.to_string(), h)
                })
                .collect();
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = UpdateWindow(hwnd);
            tx.send((hwnd.0 as isize, buttons, labels, GetCurrentThreadId()))
                .unwrap();
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            let _ = DestroyWindow(hwnd);
        }
    });
    let (hwnd, buttons, labels, thread_id) = rx.recv().unwrap();
    let controls = |list: Vec<(String, isize)>| {
        list.into_iter()
            .map(|(text, h)| Control {
                text,
                hwnd: h,
                rect: window_rect(h),
            })
            .collect()
    };
    TestWindow {
        hwnd,
        rect: window_rect(hwnd),
        buttons: controls(buttons),
        labels: controls(labels),
        thread_id,
        thread: Some(thread),
    }
}

fn is_magenta(p: [u8; 4]) -> bool {
    // BGRA
    p[2] > 230 && p[1] < 30 && p[0] > 230
}

/// The 1 px ring around `r`, grown by `grow` (negative shrinks).
fn ring(r: Rect, grow: i32) -> Vec<Point> {
    let (l, t, rt, b) = (
        r.x - grow,
        r.y - grow,
        r.right() - 1 + grow,
        r.bottom() - 1 + grow,
    );
    let mut pts = Vec::new();
    for x in l..=rt {
        pts.push(Point { x, y: t });
        pts.push(Point { x, y: b });
    }
    for y in t..=b {
        pts.push(Point { x: l, y });
        pts.push(Point { x: rt, y });
    }
    pts
}

/// Captures until the test window has been composed (its background shows).
async fn frame_showing(capturer: &Capturer, window: &TestWindow) -> Frame {
    let monitor = monitors()
        .into_iter()
        .find(|m| m.rect.contains_rect(window.rect))
        .unwrap();
    let probe = Point {
        x: window.rect.x + 5,
        y: window.rect.bottom() - 5,
    };
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let frame = capturer.monitor(&monitor).await.unwrap();
        if frame.pixel_at(probe).is_some_and(is_magenta) || Instant::now() > deadline {
            return frame;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn place() -> (Point, u32) {
    let m = monitors().into_iter().next().unwrap();
    (
        Point {
            x: m.work.x + 40,
            y: m.work.y + 40,
        },
        m.dpi,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn uia_boxes_and_pixels_agree_exactly() {
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let (origin, dpi) = place();
    let window = open(origin, dpi);
    let capturer = Capturer::new();
    let frame = frame_showing(&capturer, &window).await;
    let tree = Automation::new()
        .snapshot(Handle(window.hwnd))
        .await
        .unwrap();

    let mut worst_uia = 0;
    for c in window.buttons.iter().chain(&window.labels) {
        let role = if BUTTONS.contains(&c.text.as_str()) {
            Role::Button
        } else {
            Role::Text
        };
        let node = tree
            .nodes
            .iter()
            .find(|n| n.role == role && n.name == c.text)
            .unwrap_or_else(|| panic!("UI Automation has no {role:?} named {:?}", c.text));
        let off = [
            (node.rect.x - c.rect.x),
            (node.rect.y - c.rect.y),
            (node.rect.right() - c.rect.right()),
            (node.rect.bottom() - c.rect.bottom()),
        ]
        .into_iter()
        .map(i32::abs)
        .max()
        .unwrap();
        worst_uia = worst_uia.max(off);
        assert_eq!(
            node.rect, c.rect,
            "{:?}: UI Automation {:?} vs window {:?} ({})",
            c.text, node.rect, c.rect, c.hwnd
        );
    }

    for b in &window.buttons {
        let outside: Vec<_> = ring(b.rect, 1)
            .into_iter()
            .filter(|p| !frame.pixel_at(*p).is_some_and(is_magenta))
            .collect();
        let inside: Vec<_> = ring(b.rect, 0)
            .into_iter()
            .filter(|p| frame.pixel_at(*p).is_some_and(is_magenta))
            .collect();
        assert!(
            outside.is_empty(),
            "{}: {} px of the outer ring are not background, e.g. {:?}",
            b.text,
            outside.len(),
            &outside[..outside.len().min(3)]
        );
        assert!(
            inside.is_empty(),
            "{}: {} px of the inner ring are background, e.g. {:?}",
            b.text,
            inside.len(),
            &inside[..inside.len().min(3)]
        );
    }
    eprintln!(
        "alignment at {dpi} dpi: {} controls, UI Automation off by {worst_uia} px, {} button edges exact in the frame",
        window.buttons.len() + window.labels.len(),
        window.buttons.len()
    );
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb))
                .min(row[j] + 1)
                .min(row[j + 1] + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

#[tokio::test(flavor = "multi_thread")]
async fn ocr_reads_known_labels() {
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let (origin, dpi) = place();
    let window = open(origin, dpi);
    let capturer = Capturer::new();
    let frame = frame_showing(&capturer, &window).await;
    let reader = Reader::new();
    let mut accuracy_of = Vec::new();
    for (name, prep) in [
        ("raw", buddy_win::Prep::RAW),
        ("screen", buddy_win::Prep::SCREEN),
    ] {
        let t = Instant::now();
        let lines = reader.read(frame.clone(), prep).await.unwrap();
        let elapsed = t.elapsed();
        let (mut errors, mut chars) = (0, 0);
        for label in &window.labels {
            let read: Vec<&str> = lines
                .iter()
                .filter(|l| label.rect.contains(l.rect.center()))
                .map(|l| l.text.as_str())
                .collect();
            let read = read.join(" ");
            let e = edit_distance(&read, &label.text);
            if e > 0 {
                eprintln!("  {name}: {:?} read as {:?}", label.text, read);
            }
            errors += e;
            chars += label.text.chars().count();
        }
        let accuracy = 1.0 - errors as f64 / chars as f64;
        eprintln!(
            "ocr {name}: {:.1} % of {chars} characters right in {elapsed:?}",
            accuracy * 100.0
        );
        accuracy_of.push(accuracy);
    }
    // Only the floor is asserted here. Six labels are too few to rank the
    // preparations (one character decides it); that comparison is made on 192
    // lines by ocr_bench::screen_preparation_keeps_its_measured_accuracy.
    let screen = accuracy_of[1];
    assert!(
        screen >= 0.95,
        "Prep::SCREEN read only {:.1} %",
        screen * 100.0
    );
}

/// Reusing capture items must never return an old picture. After each change
/// of the window's colour is on screen (painted, then DwmFlush), the very next
/// capture must show it: no retries, so a stale frame can't hide.
#[tokio::test(flavor = "multi_thread")]
async fn every_capture_shows_the_screen_as_it_is_now() {
    let _screen = SCREEN.lock().await;
    assert!(buddy_win::ensure_per_monitor_v2());
    let (origin, dpi) = place();
    let window = open(origin, dpi);
    let capturer = Capturer::new();
    frame_showing(&capturer, &window).await;
    let monitor = monitors()
        .into_iter()
        .find(|m| m.rect.contains_rect(window.rect))
        .unwrap();
    let probe = Point {
        x: window.rect.x + 5,
        y: window.rect.bottom() - 5,
    };
    let h = HWND(window.hwnd as *mut _);
    // COLORREF is 0x00BBGGRR; frames are BGRA. Ends on magenta, which the
    // other tests in this file expect.
    let colours = [
        (0x0000_FF00u32, [0u8, 255, 0]),
        (0x00FF_00FF, [255, 0, 255]),
    ];
    let mut times = Vec::new();
    for round in 0..20 {
        let (colour, bgr) = colours[round % 2];
        // SAFETY: plain calls on our own test window; the window's thread does
        // the painting (UpdateWindow sends it WM_PAINT and waits).
        unsafe {
            let brush = CreateSolidBrush(COLORREF(colour));
            let old = SetClassLongPtrW(h, GCLP_HBRBACKGROUND, brush.0 as isize);
            let _ = DeleteObject(HGDIOBJ(old as *mut _));
            let _ = InvalidateRect(Some(h), None, true);
            let _ = UpdateWindow(h);
            DwmFlush().unwrap();
        }
        let t = Instant::now();
        let frame = capturer.monitor(&monitor).await.unwrap();
        times.push(t.elapsed());
        let p = frame.pixel_at(probe).unwrap();
        let same = p[..3].iter().zip(bgr).all(|(a, b)| a.abs_diff(b) <= 8);
        assert!(
            same,
            "round {round}: the capture showed {p:?}, the screen showed {bgr:?}"
        );
    }
    times.sort();
    eprintln!(
        "20 captures, each fresh; median {:?}, slowest {:?}",
        times[10], times[19]
    );
}
