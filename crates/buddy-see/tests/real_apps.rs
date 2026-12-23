//! Buddy's eyes on real apps with known content. Opt-in: it opens and closes
//! Character Map, Calculator, a File Explorer window, a WinForms and a WPF
//! form (tests/*.ps1) and Brave (throwaway profile), so the desktop is busy
//! for about a minute. For each app it checks
//! that what Buddy reports matches what is known to be on screen, and times
//! every stage over repeated looks.
//!
//! cargo test --release -p buddy-see --test real_apps -- --ignored --nocapture --test-threads=1
//!
//! Pictures of what was seen go to target/tmp/real_apps (git-ignored).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use buddy_see::{Eyes, Observation, Options, marks};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, PostMessageW, SetForegroundWindow, WM_CLOSE,
};
use windows::core::BOOL;

#[derive(Debug, Clone)]
struct Top {
    hwnd: isize,
    title: String,
    class: String,
    pid: u32,
}

fn top_windows() -> Vec<Top> {
    unsafe extern "system" fn each(h: HWND, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the Vec below, alive for the whole enumeration.
        let list = unsafe { &mut *(data.0 as *mut Vec<Top>) };
        // SAFETY: plain queries on a window Windows just handed us.
        if unsafe { IsWindowVisible(h) }.as_bool() {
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

async fn wait_for(what: &str, pick: impl Fn(&Top) -> bool) -> Top {
    let t = Instant::now();
    loop {
        if let Some(w) = top_windows().into_iter().find(|w| pick(w)) {
            return w;
        }
        assert!(t.elapsed() < Duration::from_secs(20), "{what}: no window");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn bring_to_front(w: &Top) {
    let h = HWND(w.hwnd as *mut _);
    let t = Instant::now();
    loop {
        // SAFETY: plain calls on a live top-level window.
        unsafe {
            let _ = SetForegroundWindow(h);
            if GetForegroundWindow() == h {
                return;
            }
        }
        assert!(
            t.elapsed() < Duration::from_secs(3),
            "\"{}\" could not be brought to the front",
            w.title
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn close(w: &Top) {
    // SAFETY: asks the window to close, as its close button would.
    let _ = unsafe { PostMessageW(Some(HWND(w.hwnd as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
}

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut prev = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let cur = row[j + 1];
            row[j + 1] = (prev + usize::from(ca != cb)).min(row[j] + 1).min(cur + 1);
            prev = cur;
        }
    }
    row[b.len()]
}

/// What is known to be on screen, from looking at the app, not at Buddy.
struct Expect {
    /// Controls a person sees, by visible name (exact).
    controls: &'static [&'static str],
    /// Text that must reach the model exactly, from the app itself.
    exact_text: &'static [&'static str],
    /// Text only pixels show (canvas, image); OCR may be slightly off.
    ocr_text: &'static [&'static str],
    /// Text the model must be told, wherever it comes from (a grid cell, a
    /// field's value): checked in describe(), the model's actual input.
    told: &'static [&'static str],
}

#[derive(Default)]
struct Report {
    missing: Vec<String>,
    outside: usize,
}

fn check(obs: &Observation, window: &Top, expect: &Expect) -> Report {
    let mut r = Report::default();
    for &name in expect.controls {
        if !obs.elements.iter().any(|e| e.name == name) {
            r.missing.push(format!("control {name:?}"));
        }
    }
    for &text in expect.exact_text {
        let found = obs.app_texts.iter().any(|t| t.text.contains(text))
            || obs.elements.iter().any(|e| {
                e.name.contains(text) || e.value.as_deref().is_some_and(|v| v.contains(text))
            });
        if !found {
            r.missing.push(format!("exact text {text:?}"));
        }
        // Text the app gives exactly must not also come back as OCR guesses.
        if let Some(dup) = obs.ocr_texts.iter().find(|l| l.text.contains(text)) {
            r.missing
                .push(format!("{text:?} repeated by OCR as {:?}", dup.text));
        }
    }
    let told = obs.describe();
    for &text in expect.told {
        if !told.contains(text) {
            r.missing.push(format!("the model is not told {text:?}"));
        }
    }
    for &text in expect.ocr_text {
        let best = obs
            .ocr_texts
            .iter()
            .map(|l| (edit_distance(&l.text, text), &l.text))
            .min();
        match best {
            Some((d, _)) if d * 5 <= text.chars().count() => {}
            other => r.missing.push(format!(
                "OCR text {text:?} (closest: {:?})",
                other.map(|(_, t)| t)
            )),
        }
    }
    let win = obs.window.as_ref().map(|w| w.rect);
    assert_eq!(
        obs.window.as_ref().map(|w| w.handle.0),
        Some(window.hwnd),
        "Buddy looked at a different window than the one in front"
    );
    if let Some(win) = win {
        r.outside = obs
            .elements
            .iter()
            .filter(|e| win.intersect(e.rect) != Some(e.rect))
            .count();
        // OCR reads only the active window by default.
        for l in &obs.ocr_texts {
            if !win.contains(l.rect.center()) {
                r.missing
                    .push(format!("OCR line from outside the window: {:?}", l.text));
            }
        }
    }
    r
}

#[derive(Clone, Copy, Default)]
struct Sample {
    capture: f64,
    uia: f64,
    ocr: f64,
    total: f64,
}

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

async fn look_at(
    eyes: &Eyes,
    name: &str,
    window: &Top,
    expect: &Expect,
    out: &Path,
    all: &mut Vec<Sample>,
) -> Vec<String> {
    bring_to_front(window).await;
    tokio::time::sleep(Duration::from_millis(800)).await; // let it draw
    let mut last = None;
    let mut samples = Vec::new();
    let mut problems_seen: Vec<String> = Vec::new();
    for i in 0..6 {
        let obs = eyes.look(Options::default()).await.expect("look");
        let t = &obs.timings;
        eprintln!(
            "  look {}: capture {:>5.0} | uia {:>5.0} | ocr {:>5.0} | total {:>5.0} ms | {:>3} controls, {:>3} app texts, {:>3} OCR lines, {:>5} chars for the model{}",
            i + 1,
            t.capture_ms,
            t.uia_ms,
            t.ocr_ms,
            t.total_ms,
            obs.elements.len(),
            obs.app_texts.len(),
            obs.ocr_texts.len(),
            obs.describe().chars().count(),
            if obs.warnings.is_empty() {
                String::new()
            } else {
                format!(" | warnings: {:?}", obs.warnings)
            }
        );
        for p in buddy_see::check::problems(&obs) {
            problems_seen.push(format!("look {}: {p}", i + 1));
        }
        let s = Sample {
            capture: t.capture_ms,
            uia: t.uia_ms,
            ocr: t.ocr_ms,
            total: t.total_ms,
        };
        if i > 0 {
            samples.push(s);
        }
        last = Some(obs);
    }
    all.extend(samples.iter().copied());
    let obs = last.unwrap();
    let r = check(&obs, window, expect);

    let dir = out.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    marks::render(&obs.frame, &obs.elements, obs.monitor.scale())
        .save(dir.join("marks.png"))
        .unwrap();
    std::fs::write(dir.join("describe.txt"), obs.describe()).unwrap();
    std::fs::write(
        dir.join("observation.json"),
        serde_json::to_vec_pretty(&obs).unwrap(),
    )
    .unwrap();

    eprintln!(
        "  warm medians: capture {:.0} | uia {:.0} | ocr {:.0} | total {:.0} ms",
        median(samples.iter().map(|s| s.capture).collect()),
        median(samples.iter().map(|s| s.uia).collect()),
        median(samples.iter().map(|s| s.ocr).collect()),
        median(samples.iter().map(|s| s.total).collect()),
    );
    eprintln!(
        "  expected: {} controls, {} exact texts, {} OCR texts; missing {}; controls outside the window {}",
        expect.controls.len(),
        expect.exact_text.len(),
        expect.ocr_text.len(),
        r.missing.len(),
        r.outside
    );
    for m in &r.missing {
        eprintln!("    MISSING {m}");
    }
    for p in &problems_seen {
        eprintln!("    RULE BROKEN {p}");
    }
    let mut problems: Vec<String> = r
        .missing
        .iter()
        .chain(&problems_seen)
        .map(|m| format!("{name}: {m}"))
        .collect();
    if r.outside > 0 {
        problems.push(format!("{name}: {} controls outside the window", r.outside));
    }
    if !problems.is_empty() {
        // Everything UI Automation reported, to tell "not exposed" from "dropped".
        let tree = buddy_win::Automation::new()
            .snapshot(buddy_win::Handle(window.hwnd))
            .await
            .expect("snapshot");
        std::fs::write(
            dir.join("uia_tree.json"),
            serde_json::to_vec_pretty(&tree.nodes).unwrap(),
        )
        .unwrap();
        eprintln!(
            "  full UI Automation tree ({} nodes) saved",
            tree.nodes.len()
        );
    }
    problems
}

fn already_running(title: &str) -> bool {
    top_windows().iter().any(|w| w.title == title)
}

const NO_EXPECTATIONS: Expect = Expect {
    controls: &[],
    exact_text: &[],
    ocr_text: &[],
    told: &[],
};

const CHARMAP: Expect = Expect {
    controls: &["Select", "Copy", "Advanced view"],
    exact_text: &["Font :", "Characters to copy :"],
    ocr_text: &[],
    told: &[],
};

const CALCULATOR: Expect = Expect {
    controls: &[
        "Zero",
        "One",
        "Two",
        "Three",
        "Four",
        "Five",
        "Six",
        "Seven",
        "Eight",
        "Nine",
        "Plus",
        "Minus",
        "Multiply by",
        "Divide by",
        "Equals",
        "Clear",
        "Backspace",
        "Decimal separator",
    ],
    exact_text: &["Display is 0"],
    ocr_text: &[],
    told: &[],
};

const EXPLORER_FILES: [&str; 3] = ["alpha report 2024.txt", "beta-budget.csv", "gamma notes.md"];

const PAGE: &str = r##"<!doctype html><meta charset=utf-8><title>Buddy real page</title>
<body style="font:16px 'Segoe UI';margin:24px">
<h1>Order 2024-0917</h1>
<p>Total due: $1,284.50 by 10:42 AM</p>
<p><label><input type=checkbox> Remember me</label></p>
<p><input aria-label="Search orders" placeholder="Search orders"></p>
<p><button>Save draft</button> <button>Send</button> <a href="#r">Open report</a></p>
<canvas id=c width=460 height=70></canvas>
<script>const x=document.getElementById('c').getContext('2d');x.font='28px Segoe UI';x.fillText('Canvas total 77.25 EUR',10,45)</script>
</body>"##;

const BRAVE_PAGE: Expect = Expect {
    controls: &[
        "Remember me",
        "Search orders",
        "Save draft",
        "Send",
        "Open report",
    ],
    exact_text: &["Order 2024-0917", "Total due: $1,284.50 by 10:42 AM"],
    ocr_text: &["Canvas total 77.25 EUR"],
    told: &[],
};

/// The same known form built with two .NET UI frameworks (tests/*.ps1);
/// PowerShell 5.1 and .NET Framework ship with Windows. WinForms names a text
/// box after the label before it; WPF gives a text box no name unless the app
/// sets one (its label is reported as window text next to the box).
const WINFORMS_FORM: Expect = Expect {
    controls: &[
        "Customer name:",
        "PIN:",
        "Express shipping",
        "Save draft",
        "Send",
    ],
    ..WPF_FORM
};

const WPF_FORM: Expect = Expect {
    controls: &["Express shipping", "Save draft", "Send"],
    exact_text: &["Invoice total: 1,284.50", "Customer name:", "PIN:"],
    ocr_text: &[],
    told: &[
        "Ada Lovelace",
        "Lahore",
        "Blue pen",
        "Notebook A5",
        "Stapler",
        "15.00",
    ],
};

/// Opens a known .NET form from `script` and checks it; the password box must
/// be reported as one, and its content never read.
#[allow(clippy::too_many_arguments)]
async fn dotnet_form(
    eyes: &Eyes,
    name: &str,
    title: &str,
    script: &str,
    expect: &Expect,
    work: &Path,
    out: &Path,
    warm: &mut Vec<Sample>,
) -> Vec<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let file = work.join(format!("{name}.ps1"));
    std::fs::write(&file, script).unwrap();
    let mut child = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
        .arg(&file)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .unwrap();
    let pid = child.id();
    let w = wait_for(title, |w| w.pid == pid && w.title == title).await;
    let mut found = look_at(eyes, name, &w, expect, out, warm).await;
    let obs = eyes.look(Options::default()).await.expect("look");
    let passwords: Vec<_> = obs.elements.iter().filter(|e| e.password).collect();
    if passwords.len() != 1 || passwords[0].value.is_some() {
        found.push(format!(
            "{name}: expected one password box with no value read, got {passwords:?}"
        ));
    }
    if obs.describe().contains("secret42") {
        found.push(format!("{name}: the password reached the model"));
    }
    close(&w);
    let _ = child.wait();
    found
}

const BRAVE: &str = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens real apps on the desktop"]
async fn eyes_on_real_apps() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/real_apps");
    let work = std::env::temp_dir().join(format!("buddy-real-apps-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    let mut problems = Vec::new();
    let mut warm = Vec::new();

    let t = Instant::now();
    let eyes = Eyes::new();
    eprintln!("Eyes::new took {:?}", t.elapsed());

    // Classic Win32.
    if already_running("Character Map") {
        eprintln!("== Character Map: already open, skipped (not ours to close)");
    } else {
        eprintln!("== Character Map");
        let mut child = std::process::Command::new("charmap.exe").spawn().unwrap();
        let pid = child.id();
        let w = wait_for("Character Map", |w| {
            w.pid == pid && w.title == "Character Map"
        })
        .await;
        problems.extend(look_at(&eyes, "charmap", &w, &CHARMAP, &out, &mut warm).await);
        close(&w);
        let _ = child.wait();
    }

    // UWP / XAML.
    if already_running("Calculator") {
        eprintln!("== Calculator: already open, skipped (not ours to close)");
    } else {
        eprintln!("== Calculator");
        // calc.exe only asks Windows to start Calculator, then exits.
        let _ = std::process::Command::new("calc.exe").status().unwrap();
        let w = wait_for("Calculator", |w| {
            w.title == "Calculator" && w.class == "ApplicationFrameWindow"
        })
        .await;
        problems.extend(look_at(&eyes, "calculator", &w, &CALCULATOR, &out, &mut warm).await);
        close(&w);
    }

    // The shell.
    {
        eprintln!("== File Explorer");
        let dir = work.join("buddy-files");
        std::fs::create_dir_all(&dir).unwrap();
        for f in EXPLORER_FILES {
            std::fs::write(dir.join(f), "test").unwrap();
        }
        // Hands the folder to the running shell and exits (with code 1).
        let _ = std::process::Command::new("explorer.exe")
            .arg(&dir)
            .status()
            .unwrap();
        let w = wait_for("File Explorer", |w| {
            w.class == "CabinetWClass" && w.title.starts_with("buddy-files")
        })
        .await;
        tokio::time::sleep(Duration::from_millis(1000)).await; // let the list fill
        let mut found = look_at(&eyes, "explorer", &w, &NO_EXPECTATIONS, &out, &mut warm).await;
        // Each file must be listed as a control, named with or without its
        // extension (Explorer hides known extensions by default).
        let obs = eyes.look(Options::default()).await.expect("look");
        for f in EXPLORER_FILES {
            let stem = f.rsplit_once('.').unwrap().0;
            if !obs.elements.iter().any(|e| e.name == f || e.name == stem) {
                found.push(format!("explorer: file {f:?} not listed as a control"));
            }
        }
        if found.iter().any(|m| m.contains("not listed")) {
            let tree = buddy_win::Automation::new()
                .snapshot(buddy_win::Handle(w.hwnd))
                .await
                .expect("snapshot");
            std::fs::write(
                out.join("explorer/uia_tree.json"),
                serde_json::to_vec_pretty(&tree.nodes).unwrap(),
            )
            .unwrap();
            eprintln!(
                "  full UI Automation tree ({} nodes) saved",
                tree.nodes.len()
            );
        }
        for m in found.iter().filter(|m| m.contains("not listed")) {
            eprintln!("    MISSING {m}");
        }
        problems.extend(found);
        close(&w);
    }

    // .NET: WinForms (Win32 controls underneath) and WPF (its own UI Automation).
    for (name, title, script, expect) in [
        (
            "winforms",
            "Buddy WinForms test",
            include_str!("winforms.ps1"),
            &WINFORMS_FORM,
        ),
        ("wpf", "Buddy WPF test", include_str!("wpf.ps1"), &WPF_FORM),
    ] {
        eprintln!("== {title}");
        let found = dotnet_form(&eyes, name, title, script, expect, &work, &out, &mut warm);
        problems.extend(found.await);
    }

    // Chromium.
    if Path::new(BRAVE).exists() {
        eprintln!("== Brave (throwaway profile)");
        let page = work.join("page.html");
        std::fs::write(&page, PAGE).unwrap();
        let profile = work.join("brave-profile");
        let mut child = std::process::Command::new(BRAVE)
            .arg(format!("--user-data-dir={}", profile.display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--new-window",
            ])
            .arg(&page)
            .spawn()
            .unwrap();
        let pid = child.id();
        let w = wait_for("Brave", |w| {
            w.pid == pid && w.title.starts_with("Buddy real page")
        })
        .await;
        problems.extend(look_at(&eyes, "brave", &w, &BRAVE_PAGE, &out, &mut warm).await);
        let _ = std::process::Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .output();
        let _ = child.wait();
    } else {
        eprintln!("== Brave: not installed, skipped");
    }

    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&work);

    eprintln!(
        "\nall warm looks ({}): median capture {:.0} | uia {:.0} | ocr {:.0} | total {:.0} ms",
        warm.len(),
        median(warm.iter().map(|s| s.capture).collect()),
        median(warm.iter().map(|s| s.uia).collect()),
        median(warm.iter().map(|s| s.ocr).collect()),
        median(warm.iter().map(|s| s.total).collect()),
    );
    eprintln!("pictures in {}", out.display());
    assert!(problems.is_empty(), "problems:\n{}", problems.join("\n"));
}

/// Every window the person has open, checked against the rules that hold for
/// any app (buddy_see::check). Brings each to the front in turn and puts the
/// original front window back at the end. What was seen stays in
/// target/tmp/sweep (git-ignored).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "brings every open window to the front in turn"]
async fn every_open_window_passes_the_universal_checks() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let out = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/sweep");
    let _ = std::fs::remove_dir_all(&out);
    let before = buddy_win::foreground_window();
    let windows: Vec<Top> = top_windows()
        .into_iter()
        .filter(|w| {
            let info = buddy_win::window_info(buddy_win::Handle(w.hwnd));
            !w.title.is_empty()
                && info.visible
                && !info.minimized
                && !info.cloaked
                && info.rect.w >= 120
                && info.rect.h >= 80
                && !matches!(w.class.as_str(), "Progman" | "Shell_TrayWnd" | "WorkerW")
        })
        .collect();
    eprintln!("{} windows to check", windows.len());
    let eyes = Eyes::new();
    let mut failures = Vec::new();
    for (n, w) in windows.iter().enumerate() {
        let info = buddy_win::window_info(buddy_win::Handle(w.hwnd));
        let process = info.process.clone().unwrap_or_default();
        let front = {
            let h = HWND(w.hwnd as *mut _);
            let t = Instant::now();
            loop {
                // SAFETY: plain calls on a live top-level window.
                let ok = unsafe {
                    let _ = SetForegroundWindow(h);
                    GetForegroundWindow() == h
                };
                if ok || t.elapsed() > Duration::from_secs(2) {
                    break ok;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        if !front {
            eprintln!(
                "[{n}] {process} ({}): could not be brought to the front, skipped",
                w.class
            );
            continue;
        }
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut worst = Vec::new();
        let mut last = None;
        for _ in 0..2 {
            let obs = eyes.look(Options::default()).await.expect("look");
            worst.extend(buddy_see::check::problems(&obs));
            last = Some(obs);
        }
        let obs = last.unwrap();
        let t = &obs.timings;
        eprintln!(
            "[{n}] {process} ({}, {}): {} controls, {} app texts, {} OCR lines, look {:.0} ms (uia {:.0}){}",
            w.class,
            obs.window
                .as_ref()
                .map(|w| format!("{}x{}", w.rect.w, w.rect.h))
                .unwrap_or_default(),
            obs.elements.len(),
            obs.app_texts.len(),
            obs.ocr_texts.len(),
            t.total_ms,
            t.uia_ms,
            if obs.warnings.is_empty() {
                String::new()
            } else {
                format!(" | warnings: {:?}", obs.warnings)
            }
        );
        worst.sort();
        worst.dedup();
        for p in &worst {
            eprintln!("    RULE BROKEN {p}");
            failures.push(format!("{process} ({}): {p}", w.class));
        }
        let dir = out.join(format!("{n:02}-{}", process.replace(".exe", "")));
        std::fs::create_dir_all(&dir).unwrap();
        marks::render(&obs.frame, &obs.elements, obs.monitor.scale())
            .save(dir.join("marks.png"))
            .unwrap();
        std::fs::write(dir.join("describe.txt"), obs.describe()).unwrap();
    }
    if let Some(b) = before {
        // SAFETY: as above.
        let _ = unsafe { SetForegroundWindow(HWND(b.handle.0 as *mut _)) };
    }
    assert!(
        failures.is_empty(),
        "rules broken:\n{}",
        failures.join("\n")
    );
}
