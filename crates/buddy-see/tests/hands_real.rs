//! Buddy's hands on real system apps: every action goes through
//! `Eyes::act` (the element a look reported, re-checked, by UI Automation
//! pattern, then watched until the screen settles), and must report the
//! outcome the app actually shows. Opt-in: it opens and closes apps.
//!
//! cargo test --release -p buddy-see --test hands_real -- --ignored --nocapture --test-threads=1

use std::time::Duration;

use buddy_see::hands::{Expect, Outcome, Report};
use buddy_see::{Eyes, Observation, Options};
use buddy_win::Verb;

mod common;
use common::{bring_to_front, close, top_windows, wait_for};

fn gamma_id(obs: &Observation) -> u32 {
    obs.elements
        .iter()
        .find(|e| e.name == "gamma notes.md" || e.name == "gamma notes")
        .map(|e| e.id)
        .expect("gamma is listed")
}

/// The numbered element with this exact name.
fn find(obs: &Observation, name: &str) -> u32 {
    obs.elements
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no control named {name:?}"))
        .id
}

fn show(what: &str, r: &Report) {
    eprintln!(
        "  {what}: {:?} | method {:?} | act {:.0} ms, settle {:.0} ms",
        r.outcome, r.method, r.act_ms, r.settle_ms
    );
}

fn look_options() -> Options {
    Options {
        ocr: false,
        ..Options::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Calculator and presses its buttons"]
async fn calculator_adds_through_buddys_hands() {
    assert!(buddy_win::ensure_per_monitor_v2());
    assert!(
        !top_windows().iter().any(|w| w.title == "Calculator"),
        "Calculator is already open: not ours to use"
    );
    let _ = std::process::Command::new("calc.exe").status().unwrap();
    let w = wait_for("Calculator", |w| {
        w.title == "Calculator" && w.class == "ApplicationFrameWindow"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let eyes = Eyes::new();

    let mut obs = eyes.look(look_options()).await.unwrap();
    let mut failures = Vec::new();
    for (button, shows) in [
        ("Seven", "Display is 7"),
        ("Plus", "Expression is 7 +"),
        ("Two", "Display is 2"),
        ("Equals", "Display is 9"),
        ("Clear", "Display is 0"),
    ] {
        let r = eyes
            .act(
                &obs,
                find(&obs, button),
                Verb::Press,
                Some(Expect::Appears(shows.into())),
                buddy_win::halt::Mark::now(),
            )
            .await;
        show(button, &r);
        if !matches!(r.outcome, Outcome::Verified { .. }) {
            failures.push(format!("{button}: {:?}", r.outcome));
        }
        obs = r.after.unwrap_or(eyes.look(look_options()).await.unwrap());
    }
    // The pointer, borrowed: a click lands, and the cursor goes back.
    let cursor = || {
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: plain query.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
        (p.x, p.y)
    };
    let obs = eyes.look(look_options()).await.unwrap();
    let was = cursor();
    let r = eyes
        .click(
            &obs,
            find(&obs, "Five"),
            Some(Expect::Appears("Display is 5".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("click Five", &r);
    let now = cursor();
    eprintln!("  cursor before {was:?}, after {now:?}");
    if !matches!(r.outcome, Outcome::Verified { .. }) || was != now {
        failures.push(format!(
            "click Five: cursor {was:?} -> {now:?}, {:?}",
            r.outcome
        ));
    }
    // Buddy's own clicks and cursor restore are not the person's input.
    let idle = buddy_win::presence::idle();
    eprintln!("  person idle for {idle:?} after Buddy's click");
    if idle < Duration::from_millis(200) {
        failures.push(format!(
            "Buddy's own input counted as the person's: idle {idle:?}"
        ));
    }

    // The person is using the computer: Buddy waits, then does not act.
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let hand = {
        let busy = busy.clone();
        std::thread::spawn(move || {
            while busy.load(std::sync::atomic::Ordering::Relaxed) {
                buddy_win::presence::simulate_physical_input();
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .press_keys(&obs, None, "Escape", None, buddy_win::halt::Mark::now())
        .await;
    show("press Escape while the person is busy", &r);
    if !matches!(&r.outcome, Outcome::Refused { reason } if reason.contains("using the mouse")) {
        failures.push(format!("did not yield to the person: {:?}", r.outcome));
    }
    // The person starts while Buddy is typing: Buddy stops at once.
    let typed = buddy_win::input::type_text(
        buddy_win::Handle(w.hwnd),
        &"1".repeat(400),
        buddy_win::halt::Mark::now(),
    );
    eprintln!("  typing while the person is busy: {typed:?}");
    if !matches!(typed, Err(buddy_win::InputError::PersonActive { .. })) {
        failures.push(format!("typing did not stop for the person: {typed:?}"));
    }
    busy.store(false, std::sync::atomic::Ordering::Relaxed);
    hand.join().unwrap();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let obs = eyes.look(look_options()).await.unwrap();
    let _ = eyes
        .press_keys(&obs, None, "Escape", None, buddy_win::halt::Mark::now())
        .await;

    // The keyboard, as a person types into Calculator.
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .type_text(
            &obs,
            None,
            "12+30=",
            Some(Expect::Appears("Display is 42".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("type 12+30=", &r);
    if !matches!(r.outcome, Outcome::Verified { .. }) {
        failures.push(format!("type 12+30=: {:?}", r.outcome));
    }
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .press_keys(
            &obs,
            None,
            "Escape",
            Some(Expect::Appears("Display is 0".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("press Escape", &r);
    if !matches!(r.outcome, Outcome::Verified { .. }) {
        failures.push(format!("Escape: {:?}", r.outcome));
    }
    close(&w);
    assert!(failures.is_empty(), "{failures:#?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens File Explorer on a temp folder"]
async fn explorer_selects_and_renames_a_file_through_buddys_hands() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let dir = std::env::temp_dir().join(format!("buddy-hands-{}", std::process::id()));
    let folder = dir.join("buddy-hands");
    std::fs::create_dir_all(&folder).unwrap();
    for f in ["alpha report.txt", "beta-budget.csv", "gamma notes.md"] {
        std::fs::write(folder.join(f), "test").unwrap();
    }
    let _ = std::process::Command::new("explorer.exe")
        .arg(&folder)
        .status()
        .unwrap();
    let w = wait_for("File Explorer", |w| {
        w.class == "CabinetWClass" && w.title.starts_with("buddy-hands")
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let eyes = Eyes::new();
    let mut failures = Vec::new();

    // Explorer hides known extensions by default: the row may be either.
    let obs = eyes.look(look_options()).await.unwrap();
    let row = |o: &Observation| {
        o.elements
            .iter()
            .find(|e| e.name == "beta-budget.csv" || e.name == "beta-budget")
            .map(|e| (e.id, e.name.clone()))
    };
    let (id, shown) = row(&obs).expect("the file is listed");
    let r = eyes
        .act(&obs, id, Verb::Select, None, buddy_win::halt::Mark::now())
        .await;
    show("select the file", &r);
    if !matches!(r.outcome, Outcome::Verified { .. }) {
        failures.push(format!("select: {:?}", r.outcome));
    }

    // Rename through the row's editable Name cell, as a person would type it.
    let obs = eyes.look(look_options()).await.unwrap();
    let new = if shown.ends_with(".csv") {
        "beta-renamed.csv"
    } else {
        "beta-renamed"
    };
    let (id, _) = row(&obs).expect("the file is still listed");
    // The edited cell is replaced once the file is renamed, so there is
    // nothing to read back: the expected change decides.
    let r = eyes
        .act(
            &obs,
            id,
            Verb::SetText(new.into()),
            Some(Expect::Appears("beta-renamed".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("rename", &r);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let on_disk =
        folder.join("beta-renamed.csv").exists() && !folder.join("beta-budget.csv").exists();
    eprintln!("  on disk: renamed = {on_disk}");
    if !on_disk || !matches!(r.outcome, Outcome::Verified { .. }) {
        failures.push(format!("rename: on disk {on_disk}, {:?}", r.outcome));
    }

    // Rename the way a person does: select, F2, type the name, Enter.
    let obs = eyes.look(look_options()).await.unwrap();
    let gamma = obs
        .elements
        .iter()
        .find(|e| e.name == "gamma notes.md" || e.name == "gamma notes")
        .map(|e| e.id)
        .expect("gamma is listed");
    let r = eyes
        .act(
            &obs,
            gamma,
            Verb::Select,
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("select gamma", &r);
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .press_keys(
            &obs,
            Some(gamma_id(&obs)),
            "F2",
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("press F2", &r);
    let obs = eyes.look(look_options()).await.unwrap();
    // F2 selects the name (without the extension) in an edit box: typing
    // replaces it.
    let r = eyes
        .type_text(
            &obs,
            None,
            "gamma typed",
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("type the new name", &r);
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .press_keys(
            &obs,
            None,
            "Enter",
            // "gamma typed" is already on screen in the edit box: the old
            // name leaving the list is the change Enter makes.
            Some(Expect::Disappears("gamma notes".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    show("press Enter", &r);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let on_disk = folder.join("gamma typed.md").exists();
    eprintln!("  on disk: gamma typed.md exists = {on_disk}");
    if !on_disk || !matches!(r.outcome, Outcome::Verified { .. }) {
        failures.push(format!(
            "keyboard rename: on disk {on_disk}, {:?}",
            r.outcome
        ));
    }

    close(&w);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{failures:#?}");
}

const FORM_PAGE: &str = r##"<!doctype html><meta charset=utf-8><title>Buddy hands page</title>
<body style="font:16px sans-serif;margin:24px">
<h1>Order 2024-0917</h1>
<label><input type=checkbox id=express> Express shipping</label><br><br>
<label for=q>Search</label> <input id=q type=text value=""><br><br>
<label for=pin>PIN</label> <input id=pin type=password value="secret42"><br><br>
<label for=city>City</label>
<select id=city><option>Karachi</option><option>Lahore</option><option>Islamabad</option></select><br><br>
<button onclick="document.getElementById('status').textContent='Draft saved at 10:42';document.getElementById('send').textContent='Resend'">Save draft</button>
<button disabled>Submit order</button>
<button id=send>Send</button>
<p id=status></p>
<a href="report.html">Open report</a>
</body>"##;

const REPORT_PAGE: &str = r##"<!doctype html><meta charset=utf-8><title>Buddy report</title>
<body><h1>Report</h1><p>Total due 1,284.50</p></body>"##;

const BRAVE: &str = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "opens Brave with a throwaway profile"]
async fn brave_form_through_buddys_hands() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if !std::path::Path::new(BRAVE).exists() {
        eprintln!("Brave not installed: skipped");
        return;
    }
    let work = std::env::temp_dir().join(format!("buddy-hands-web-{}", std::process::id()));
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("form.html"), FORM_PAGE).unwrap();
    std::fs::write(work.join("report.html"), REPORT_PAGE).unwrap();
    let mut child = std::process::Command::new(BRAVE)
        .arg(format!(
            "--user-data-dir={}",
            work.join("profile").display()
        ))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
        ])
        .arg(work.join("form.html"))
        .spawn()
        .unwrap();
    let pid = child.id();
    let w = wait_for("Brave", |w| {
        w.pid == pid && w.title.starts_with("Buddy hands page")
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1000)).await;
    let eyes = Eyes::new();
    let mut failures = Vec::new();
    let mut check = |what: &str, r: &Report, ok: bool| {
        show(what, r);
        if !ok {
            failures.push(format!("{what}: {:?}", r.outcome));
        }
    };
    let verified = |r: &Report| matches!(r.outcome, Outcome::Verified { .. });
    let refused = |r: &Report, why: &str| matches!(&r.outcome, Outcome::Refused { reason } if reason.contains(why));

    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "Express shipping"),
            Verb::SetChecked(true),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("check Express shipping", &r, verified(&r));

    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "Search"),
            Verb::SetText("wireless mouse".into()),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("type into Search", &r, verified(&r));
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .type_text(
            &obs,
            Some(find(&obs, "Search")),
            " pad",
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("keyboard into Search", &r, verified(&r));

    // Saving the draft also renames "Send" to "Resend" (the page does it).
    let before_save = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &before_save,
            find(&before_save, "Save draft"),
            Verb::Press,
            Some(Expect::Appears("Draft saved".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("press Save draft", &r, verified(&r));
    // Acting on the look from before the change must be refused: "Send" is
    // now "Resend" (or that look is too old to act on).
    let r = eyes
        .act(
            &before_save,
            find(&before_save, "Send"),
            Verb::Press,
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check(
        "press Send from an outdated look",
        &r,
        refused(&r, "changed") || refused(&r, "too old"),
    );

    // Choose from a drop-down: open it, then select the option.
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "City"),
            Verb::Expand,
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("open City", &r, verified(&r));
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "Lahore"),
            Verb::Select,
            Some(Expect::Value {
                of: "City".into(),
                is: "Lahore".into(),
            }),
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("choose Lahore", &r, verified(&r));

    // Refusals: Buddy must not act, and must say why.
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "Submit order"),
            Verb::Press,
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("press disabled Submit order", &r, refused(&r, "disabled"));
    let r = eyes
        .act(
            &obs,
            find(&obs, "PIN"),
            Verb::SetText("0000".into()),
            None,
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("type into the PIN", &r, refused(&r, "password"));

    // Follow a link to another page.
    let obs = eyes.look(look_options()).await.unwrap();
    let r = eyes
        .act(
            &obs,
            find(&obs, "Open report"),
            Verb::Press,
            Some(Expect::Window("Buddy report".into())),
            buddy_win::halt::Mark::now(),
        )
        .await;
    check("follow Open report", &r, verified(&r));

    let _ = std::process::Command::new("taskkill")
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .output();
    let _ = child.wait();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&work);
    assert!(failures.is_empty(), "{failures:#?}");
}
