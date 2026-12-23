//! M2 acceptance: Buddy's hands on real system apps, judged against ground
//! truth that Buddy's own verdict does not see. After every action the truth
//! is read independently: Calculator against an arithmetic model, Explorer
//! against the disk, the Brave page against the state line its own script
//! writes, Character Map and Settings against the controls' state in a new
//! look. Each action is then classified:
//!
//! - correct: Buddy said Verified and the truth agrees;
//! - FALSE VERIFIED: Buddy said Verified and the truth disagrees (must be 0);
//! - missed: it happened, Buddy did not confirm it;
//! - failed: it did not happen, and Buddy said so;
//! - refusal right / WRONG: for the cases Buddy must not do (stale, gone,
//!   disabled, password, the person busy...).
//!
//! Every action is logged as a JSON line in target/tmp/acceptance/. Opt-in:
//! it opens and closes apps and moves the cursor. Keep hands off the mouse
//! and keyboard while it runs (Buddy yields to you, which shows as "yielded").
//!
//! cargo test --release -p buddy-see --test acceptance -- --ignored --nocapture --test-threads=1

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use buddy_core::Point;
use buddy_see::hands::{Expect, Outcome, Report};
use buddy_see::{Eyes, Observation, Options};
use buddy_win::Verb;
use serde::Serialize;

mod common;
use common::{bring_to_front, close, top_windows, wait_for};

const BRAVE: &str = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe";

fn opts() -> Options {
    Options {
        ocr: false,
        ..Options::default()
    }
}

/// Small deterministic generator: the same run every time.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
enum Class {
    Correct,
    FalseVerified,
    Missed,
    Failed,
    RefusalRight,
    RefusalWrong,
    /// The person used the mouse or keyboard during the action: Buddy said
    /// so instead of claiming it.
    Yielded,
    /// The person used the mouse or keyboard between actions, so the truth
    /// can't be judged against Buddy: excluded, reported.
    Disturbed,
}

#[derive(Serialize)]
struct Row<'a> {
    app: &'a str,
    action: String,
    method: String,
    outcome: String,
    truth: bool,
    class: Class,
    act_ms: f64,
    settle_ms: f64,
    detail: String,
}

struct Tally {
    app: &'static str,
    log: std::fs::File,
    counts: std::collections::BTreeMap<String, usize>,
    bad: Vec<String>,
    act_ms: Vec<f64>,
    settle_ms: Vec<f64>,
    /// System tick of the last recorded truth.
    mark: u64,
    /// The person's event counts at the last record.
    seen: (u64, u64, u64),
}

fn kind(o: &Outcome) -> &'static str {
    match o {
        Outcome::Verified { .. } => "Verified",
        Outcome::Happened { .. } => "Happened",
        Outcome::NoEffect { .. } => "NoEffect",
        Outcome::Unexpected { .. } => "Unexpected",
        Outcome::Interrupted { .. } => "Interrupted",
        Outcome::Refused { .. } => "Refused",
    }
}

impl Tally {
    fn new(app: &'static str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/acceptance");
        std::fs::create_dir_all(&dir).unwrap();
        let log = std::fs::File::create(dir.join(format!("{app}.jsonl"))).unwrap();
        buddy_win::presence::start().unwrap();
        Self {
            app,
            log,
            counts: Default::default(),
            bad: Vec::new(),
            act_ms: Vec::new(),
            settle_ms: Vec::new(),
            mark: buddy_win::presence::now(),
            seen: buddy_win::presence::counts(),
        }
    }

    /// An action that should happen; `truth` is what really happened.
    fn did(&mut self, action: &str, r: &Report, truth: bool) -> Class {
        let yielded = matches!(&r.outcome, Outcome::Refused { reason } if reason.contains("using the mouse"))
            || matches!(&r.outcome, Outcome::Interrupted { reason, .. } if reason.contains("you used the mouse"));
        let class = match (&r.outcome, truth) {
            _ if yielded => Class::Yielded,
            _ if buddy_win::presence::active_since(self.mark) => Class::Disturbed,
            (Outcome::Verified { .. }, true) => Class::Correct,
            (Outcome::Verified { .. }, false) => Class::FalseVerified,
            (_, true) => Class::Missed,
            (_, false) => Class::Failed,
        };
        self.record(action, r, truth, class);
        class
    }

    /// An action that should change nothing: Buddy must not call it done.
    fn nothing(&mut self, action: &str, r: &Report) {
        let class = match r.outcome {
            Outcome::Verified { .. } => Class::FalseVerified,
            _ => Class::Correct,
        };
        self.record(action, r, true, class);
    }

    /// An action Buddy must refuse (or stop): `truth` = nothing happened.
    fn must_refuse(&mut self, action: &str, r: &Report, why: &str, truth: bool) {
        let ok = match &r.outcome {
            Outcome::Refused { reason } | Outcome::Interrupted { reason, .. } => {
                reason.to_lowercase().contains(&why.to_lowercase())
            }
            _ => false,
        };
        let class = if ok && truth {
            Class::RefusalRight
        } else {
            Class::RefusalWrong
        };
        self.record(action, r, truth, class);
    }

    fn record(&mut self, action: &str, r: &Report, truth: bool, class: Class) {
        let detail = match &r.outcome {
            Outcome::Verified { how, .. } => how.clone(),
            Outcome::Refused { reason } | Outcome::Interrupted { reason, .. } => reason.clone(),
            Outcome::NoEffect { detail } => detail.clone(),
            Outcome::Unexpected { wanted, changes } => format!("wanted {wanted}; {changes:?}"),
            Outcome::Happened { changes } => format!("{changes:?}"),
        };
        let row = Row {
            app: self.app,
            action: action.to_owned(),
            method: format!("{:?}", r.method),
            outcome: kind(&r.outcome).to_owned(),
            truth,
            class,
            act_ms: r.act_ms,
            settle_ms: r.settle_ms,
            detail: detail.chars().take(400).collect(),
        };
        writeln!(self.log, "{}", serde_json::to_string(&row).unwrap()).unwrap();
        *self.counts.entry(format!("{class:?}")).or_default() += 1;
        if !matches!(class, Class::Correct | Class::RefusalRight) {
            self.bad.push(format!(
                "{action}: {:?} truth={truth}: {}",
                class, row.detail
            ));
        }
        self.mark = buddy_win::presence::now();
        let seen = buddy_win::presence::counts();
        let d = (
            seen.0 - self.seen.0,
            seen.1 - self.seen.1,
            seen.2 - self.seen.2,
        );
        self.seen = seen;
        if d != (0, 0, 0) {
            eprintln!(
                "    person's input since the last action: {} moves, {} buttons, {} keys",
                d.0, d.1, d.2
            );
        }
        if r.method.is_some() {
            self.act_ms.push(r.act_ms);
            self.settle_ms.push(r.settle_ms);
        }
        eprintln!(
            "  {:<44} {:<12} {:<13} act {:>4.0} ms settle {:>5.0} ms",
            action.chars().take(44).collect::<String>(),
            kind(&r.outcome),
            format!("{class:?}"),
            r.act_ms,
            r.settle_ms
        );
    }

    fn finish(self) {
        let med = |v: &[f64]| {
            let mut v = v.to_vec();
            v.sort_by(f64::total_cmp);
            (
                v.get(v.len() / 2).copied().unwrap_or(0.0),
                v.get(v.len() * 95 / 100).copied().unwrap_or(0.0),
            )
        };
        let (a50, a95) = med(&self.act_ms);
        let (s50, s95) = med(&self.settle_ms);
        let total: usize = self.counts.values().sum();
        eprintln!(
            "\n== {}: {total} actions {:?}\n   act median {a50:.0} ms p95 {a95:.0} ms; settle median {s50:.0} ms p95 {s95:.0} ms",
            self.app, self.counts
        );
        for b in &self.bad {
            eprintln!("   ! {b}");
        }
        let fatal = self
            .counts
            .iter()
            .filter(|(k, _)| *k == "FalseVerified" || *k == "RefusalWrong")
            .map(|(_, v)| v)
            .sum::<usize>();
        assert_eq!(fatal, 0, "{}: false verified or wrong refusals", self.app);
    }
}

fn find(obs: &Observation, name: &str) -> Option<u32> {
    obs.elements.iter().find(|e| e.name == name).map(|e| e.id)
}

fn el<'a>(obs: &'a Observation, name: &str) -> Option<&'a buddy_see::Element> {
    obs.elements.iter().find(|e| e.name == name)
}

fn texts(obs: &Observation) -> String {
    let mut s = String::new();
    for t in &obs.app_texts {
        s.push_str(&t.text);
        s.push('\n');
    }
    for e in &obs.elements {
        s.push_str(&e.name);
        s.push('\n');
    }
    s
}

/// The one character `after` has beyond `before`, if that is the only
/// difference.
fn one_more(before: &str, after: &str) -> Option<char> {
    let mut b: Vec<char> = before.chars().collect();
    let mut extra = None;
    for c in after.chars() {
        if let Some(i) = b.iter().position(|&x| x == c) {
            b.remove(i);
        } else if extra.is_none() {
            extra = Some(c);
        } else {
            return None;
        }
    }
    if b.is_empty() { extra } else { None }
}

fn not_ours(title: &str) -> bool {
    top_windows().iter().any(|w| w.title == title)
}

// ---------------------------------------------------------------- Calculator

fn with_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

const DIGITS: [&str; 10] = [
    "Zero", "One", "Two", "Three", "Four", "Five", "Six", "Seven", "Eight", "Nine",
];

fn display(obs: &Observation) -> Option<String> {
    texts(obs)
        .lines()
        .find_map(|l| l.strip_prefix("Display is ").map(str::to_owned))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Calculator"]
async fn calculator() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if not_ours("Calculator") {
        eprintln!("Calculator is already open: not ours to use; skipped");
        return;
    }
    let _ = std::process::Command::new("calc.exe").status().unwrap();
    let w = wait_for("Calculator", |w| {
        w.title == "Calculator" && w.class == "ApplicationFrameWindow"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("calculator");
    let mut rng = Rng(2026);
    let cursor = || {
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: plain query.
        let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut p) };
        (p.x, p.y)
    };

    for round in 0..15 {
        let a = rng.range(10, 999);
        let b = rng.range(10, 999);
        let (op, key, a, b, result) = match rng.below(3) {
            0 => ("Plus", '+', a, b, a + b),
            1 => {
                let (hi, lo) = if a > b {
                    (a, b)
                } else if b > a {
                    (b, a)
                } else {
                    (a, b - 1)
                };
                ("Minus", '-', hi, lo, hi - lo)
            }
            _ => ("Multiply by", '*', a, b, a * b),
        };
        let how = ["press", "click", "keys"][round % 3];
        if how == "keys" {
            let obs = eyes.look(opts()).await.unwrap();
            let r = eyes
                .press_keys(
                    &obs,
                    None,
                    "Escape",
                    Some(Expect::Appears("Display is 0".into())),
                )
                .await;
            let truth = display(&eyes.look(opts()).await.unwrap()).as_deref() == Some("0");
            t.did("keys Escape", &r, truth);
            let obs = eyes.look(opts()).await.unwrap();
            let typed = format!("{a}{key}{b}=");
            let want = with_commas(result);
            let r = eyes
                .type_text(
                    &obs,
                    None,
                    &typed,
                    Some(Expect::Appears(format!("Display is {want}"))),
                )
                .await;
            let truth = display(&eyes.look(opts()).await.unwrap()) == Some(want);
            t.did(&format!("keys {typed}"), &r, truth);
            continue;
        }
        // Clear shows a change only if the display is not 0 already.
        let mut steps: Vec<(String, String)> = if round == 0 {
            Vec::new()
        } else {
            vec![("Clear".into(), "0".into())]
        };
        let mut entry = String::new();
        for d in a.to_string().chars() {
            entry.push(d);
            steps.push((DIGITS[d as usize - '0' as usize].into(), entry.clone()));
        }
        steps.push((op.into(), entry.clone()));
        entry.clear();
        for d in b.to_string().chars() {
            entry.push(d);
            steps.push((DIGITS[d as usize - '0' as usize].into(), entry.clone()));
        }
        steps.push(("Equals".into(), with_commas(result)));
        for (button, shows) in steps {
            let obs = eyes.look(opts()).await.unwrap();
            let Some(id) = find(&obs, &button) else {
                panic!("no {button} button");
            };
            // An operator leaves the display as it is: the expression shows it.
            let expect = if button == op {
                Expect::Appears(format!("Expression is {a}"))
            } else {
                Expect::Appears(format!("Display is {shows}"))
            };
            let was = cursor();
            let tick = buddy_win::presence::now();
            let r = if how == "click" {
                eyes.click(&obs, id, Some(expect)).await
            } else {
                eyes.act(&obs, id, Verb::Press, Some(expect)).await
            };
            let now = cursor();
            let person = buddy_win::presence::active_since(tick);
            let after = eyes.look(opts()).await.unwrap();
            let mut truth = display(&after).as_deref() == Some(shows.as_str());
            // The cursor must be back where the person left it, unless they
            // moved it themselves (then it is theirs).
            if how == "click" && now != was && !person {
                truth = false;
            }
            // Anything else leaves the display off the model: next round.
            if t.did(&format!("{how} {button} -> {shows}"), &r, truth) != Class::Correct {
                break;
            }
        }
    }
    close(&w);
    t.finish();
}

// ------------------------------------------------------------------ Explorer

fn on_disk(folder: &Path, stem: &str) -> bool {
    std::fs::read_dir(folder).unwrap().flatten().any(|f| {
        let p = f.path();
        p.file_stem().is_some_and(|s| s == stem) || p.file_name().is_some_and(|s| s == stem)
    })
}

fn row_of<'a>(obs: &'a Observation, stem: &str) -> Option<&'a buddy_see::Element> {
    obs.elements.iter().find(|e| {
        matches!(e.role, buddy_core::Role::ListItem)
            && (e.name == stem || e.name.strip_suffix(".txt") == Some(stem))
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives File Explorer in a temp folder"]
async fn explorer() {
    assert!(buddy_win::ensure_per_monitor_v2());
    let dir = std::env::temp_dir().join(format!("buddy-accept-{}", std::process::id()));
    let folder = dir.join("buddy-accept");
    std::fs::create_dir_all(&folder).unwrap();
    for i in 0..10 {
        std::fs::write(folder.join(format!("doc-{i:02}.txt")), "test").unwrap();
    }
    let _ = std::process::Command::new("explorer.exe")
        .arg(&folder)
        .status()
        .unwrap();
    let w = wait_for("File Explorer", |w| {
        w.class == "CabinetWClass" && w.title.starts_with("buddy-accept")
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("explorer");

    for i in 0..10 {
        let old = format!("doc-{i:02}");
        let obs = eyes.look(opts()).await.unwrap();
        let Some(row) = row_of(&obs, &old) else {
            panic!("{old} is not listed");
        };
        let id = row.id;
        let r = eyes.act(&obs, id, Verb::Select, None).await;
        let truth = row_of(&eyes.look(opts()).await.unwrap(), &old)
            .is_some_and(|e| e.selected == Some(true));
        t.did(&format!("select {old}"), &r, truth);

        let obs = eyes.look(opts()).await.unwrap();
        let id = row_of(&obs, &old).unwrap().id;
        if i % 2 == 0 {
            let new = format!("renamed-{i:02}");
            let shown = row_of(&obs, &old).unwrap().name.clone();
            let name = if shown.ends_with(".txt") {
                format!("{new}.txt")
            } else {
                new.clone()
            };
            let r = eyes
                .act(
                    &obs,
                    id,
                    Verb::SetText(name),
                    Some(Expect::Appears(new.clone())),
                )
                .await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            t.did(
                &format!("rename {old} by value"),
                &r,
                on_disk(&folder, &new) && !on_disk(&folder, &old),
            );
        } else {
            let new = format!("typed-{i:02}");
            let r = eyes
                .press_keys(
                    &obs,
                    Some(id),
                    "F2",
                    Some(Expect::Focus(format!("edit \"{old}"))),
                )
                .await;
            let after = eyes.look(opts()).await.unwrap();
            let editing = after
                .elements
                .iter()
                .any(|e| e.role == buddy_core::Role::Edit && e.focused && e.name.starts_with(&old));
            t.did(&format!("F2 on {old}"), &r, editing);
            let r = eyes
                .type_text(&after, None, &new, Some(Expect::Appears(new.clone())))
                .await;
            let typed = eyes.look(opts()).await.unwrap().elements.iter().any(|e| {
                e.role == buddy_core::Role::Edit
                    && (e.name == new || e.value.as_deref() == Some(new.as_str()))
            });
            t.did(&format!("type {new}"), &r, typed);
            let obs = eyes.look(opts()).await.unwrap();
            let r = eyes
                .press_keys(&obs, None, "Enter", Some(Expect::Disappears(old.clone())))
                .await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            t.did(
                &format!("Enter renames {old}"),
                &r,
                on_disk(&folder, &new) && !on_disk(&folder, &old),
            );
        }
    }
    for k in 0..3 {
        let name = format!("made-{k}");
        let obs = eyes.look(opts()).await.unwrap();
        let r = eyes
            .press_keys(
                &obs,
                None,
                "Ctrl+Shift+N",
                Some(Expect::Appears("New folder".into())),
            )
            .await;
        let truth = std::fs::read_dir(&folder)
            .unwrap()
            .flatten()
            .any(|f| f.file_name().to_string_lossy().starts_with("New folder"));
        t.did("Ctrl+Shift+N new folder", &r, truth);
        let obs = eyes.look(opts()).await.unwrap();
        let r = eyes
            .type_text(&obs, None, &name, Some(Expect::Appears(name.clone())))
            .await;
        let typed = eyes.look(opts()).await.unwrap().elements.iter().any(|e| {
            e.role == buddy_core::Role::Edit
                && (e.name == name || e.value.as_deref() == Some(name.as_str()))
        });
        t.did(&format!("type {name}"), &r, typed);
        let obs = eyes.look(opts()).await.unwrap();
        let r = eyes
            .press_keys(
                &obs,
                None,
                "Enter",
                Some(Expect::Disappears("New folder".into())),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        t.did(
            &format!("Enter makes {name}"),
            &r,
            folder.join(&name).is_dir(),
        );
    }
    close(&w);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&dir);
    t.finish();
}

// --------------------------------------------------------------------- Brave

const PAGE: &str = r##"<!doctype html><meta charset=utf-8><title>Buddy acceptance</title>
<body style="font:15px sans-serif;margin:16px">
<p id=state>STATE</p>
<label><input type=checkbox id=c0> Gift wrap</label>
<label><input type=checkbox id=c1> Express</label>
<label><input type=checkbox id=c2> Insurance</label>
<label><input type=checkbox id=c3> Newsletter</label>
<label><input type=checkbox id=c4> Receipt</label>
<label><input type=checkbox id=c5> Signature</label><br>
<label for=t0>First name</label> <input id=t0>
<label for=t1>Last name</label> <input id=t1><br>
<label for=t2>Street</label> <input id=t2>
<label for=t3>Notes</label> <input id=t3><br>
<label for=pw>Password</label> <input id=pw type=password value="hunter22"><br>
<label for=s0>City</label> <select id=s0><option>Karachi<option>Lahore<option>Quetta</select>
<label for=s1>Size</label> <select id=s1><option>Small<option>Medium<option>Large</select><br>
<button id=n0>Add apple</button> <button id=n1>Add pear</button> <button id=n2>Add plum</button>
<button id=send>Send</button> <button disabled>Pay now</button><br>
<label><input type=radio name=r value=Card> Card</label>
<label><input type=radio name=r value=Cash> Cash</label>
<label><input type=radio name=r value=Bank> Bank</label><br>
<a href="two.html">Go to page two</a>
<script>
const n=[0,0,0];
function show(){
  let s='STATE';
  for(let i=0;i<6;i++) s+=' c'+i+'='+(document.getElementById('c'+i).checked?1:0);
  for(let i=0;i<4;i++) s+=' t'+i+'=['+document.getElementById('t'+i).value+']';
  for(let i=0;i<2;i++) s+=' s'+i+'='+document.getElementById('s'+i).value;
  for(let i=0;i<3;i++) s+=' n'+i+'='+n[i];
  const r=document.querySelector('input[name=r]:checked'); s+=' r='+(r?r.value:'none');
  document.getElementById('state').textContent=s;
}
for(let i=0;i<3;i++) document.getElementById('n'+i).onclick=()=>{n[i]++;show();};
document.getElementById('send').onclick=e=>{e.target.textContent='Resend';show();};
document.addEventListener('input',show); document.addEventListener('change',show); show();
</script>"##;

const PAGE_TWO: &str = r##"<!doctype html><meta charset=utf-8><title>Page two</title>
<body style="font:15px sans-serif;margin:16px"><h1>Page two</h1><p>Second page.</p>"##;

fn state(obs: &Observation) -> std::collections::HashMap<String, String> {
    let line = obs
        .app_texts
        .iter()
        .find(|t| t.text.starts_with("STATE"))
        .map(|t| t.text.clone())
        .unwrap_or_default();
    // Values are single words or [bracketed text].
    let mut map = std::collections::HashMap::new();
    let mut rest = line.strip_prefix("STATE").unwrap_or("").trim_start();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].to_owned();
        let after = &rest[eq + 1..];
        let (value, next) = if let Some(inner) = after.strip_prefix('[') {
            let end = inner.find(']').unwrap_or(inner.len());
            (inner[..end].to_owned(), inner.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(' ').unwrap_or(after.len());
            (after[..end].to_owned(), &after[end..])
        };
        map.insert(key, value);
        rest = next.trim_start();
    }
    map
}

async fn brave_window(work: &Path) -> (std::process::Child, common::Top) {
    std::fs::create_dir_all(work).unwrap();
    std::fs::write(work.join("page.html"), PAGE).unwrap();
    std::fs::write(work.join("two.html"), PAGE_TWO).unwrap();
    let child = std::process::Command::new(BRAVE)
        .arg(format!(
            "--user-data-dir={}",
            work.join("profile").display()
        ))
        .args([
            "--no-first-run",
            "--no-default-browser-check",
            "--new-window",
        ])
        .arg(work.join("page.html"))
        .spawn()
        .unwrap();
    let pid = child.id();
    let w = wait_for("Brave", |w| {
        w.pid == pid && w.title.starts_with("Buddy acceptance")
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    (child, w)
}

fn brave_dir() -> PathBuf {
    std::env::temp_dir().join(format!("buddy-accept-web-{}", std::process::id()))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Brave in a throwaway profile"]
async fn brave() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if !Path::new(BRAVE).exists() {
        eprintln!("Brave not installed: skipped");
        return;
    }
    let work = brave_dir();
    let (mut child, w) = brave_window(&work).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("brave");
    let look = || async { eyes.look(opts()).await.unwrap() };
    let boxes = [
        "Gift wrap",
        "Express",
        "Insurance",
        "Newsletter",
        "Receipt",
        "Signature",
    ];

    for (i, name) in boxes.iter().enumerate() {
        let obs = look().await;
        let r = eyes
            .act(
                &obs,
                find(&obs, name).unwrap(),
                Verb::SetChecked(true),
                None,
            )
            .await;
        t.did(
            &format!("check {name}"),
            &r,
            state(&look().await)
                .get(&format!("c{i}"))
                .map(String::as_str)
                == Some("1"),
        );
        let obs = look().await;
        let r = eyes
            .act(&obs, find(&obs, name).unwrap(), Verb::Toggle, None)
            .await;
        t.did(
            &format!("toggle {name}"),
            &r,
            state(&look().await)
                .get(&format!("c{i}"))
                .map(String::as_str)
                == Some("0"),
        );
    }
    for (i, name) in ["First name", "Last name", "Street", "Notes"]
        .iter()
        .enumerate()
    {
        let value = format!("alpha {i}");
        let obs = look().await;
        let r = eyes
            .act(
                &obs,
                find(&obs, name).unwrap(),
                Verb::SetText(value.clone()),
                None,
            )
            .await;
        t.did(
            &format!("set {name}"),
            &r,
            state(&look().await).get(&format!("t{i}")) == Some(&value),
        );
        let obs = look().await;
        let r = eyes.type_text(&obs, find(&obs, name), " k9", None).await;
        t.did(
            &format!("type into {name}"),
            &r,
            state(&look().await).get(&format!("t{i}")) == Some(&format!("{value} k9")),
        );
    }
    for (i, (name, picks)) in [
        ("City", ["Lahore", "Quetta"]),
        ("Size", ["Large", "Medium"]),
    ]
    .iter()
    .enumerate()
    {
        for pick in picks {
            let obs = look().await;
            let r = eyes
                .act(&obs, find(&obs, name).unwrap(), Verb::Expand, None)
                .await;
            let open = el(&look().await, name).is_some_and(|e| e.expanded == Some(true));
            t.did(&format!("open {name}"), &r, open);
            let obs = look().await;
            let Some(item) = obs
                .elements
                .iter()
                .find(|e| e.name == *pick && e.role == buddy_core::Role::ListItem)
            else {
                panic!("{pick} not listed after opening {name}");
            };
            let r = eyes.act(&obs, item.id, Verb::Select, None).await;
            t.did(
                &format!("choose {pick}"),
                &r,
                state(&look().await)
                    .get(&format!("s{i}"))
                    .map(String::as_str)
                    == Some(*pick),
            );
        }
    }
    for (i, name) in ["Add apple", "Add pear", "Add plum"].iter().enumerate() {
        for count in 1..=2 {
            let obs = look().await;
            let want = format!("n{i}={count}");
            let r = eyes
                .act(
                    &obs,
                    find(&obs, name).unwrap(),
                    Verb::Press,
                    Some(Expect::Appears(want.clone())),
                )
                .await;
            t.did(
                &format!("press {name} ({count})"),
                &r,
                state(&look().await).get(&format!("n{i}")) == Some(&count.to_string()),
            );
        }
    }
    for pick in ["Card", "Cash", "Bank"] {
        let obs = look().await;
        let r = eyes
            .act(&obs, find(&obs, pick).unwrap(), Verb::Select, None)
            .await;
        t.did(
            &format!("radio {pick}"),
            &r,
            state(&look().await).get("r").map(String::as_str) == Some(pick),
        );
    }
    for (i, name) in boxes.iter().take(4).enumerate() {
        let obs = look().await;
        let r = eyes
            .click(
                &obs,
                find(&obs, name).unwrap(),
                Some(Expect::Changed(name.to_string())),
            )
            .await;
        t.did(
            &format!("click {name}"),
            &r,
            state(&look().await)
                .get(&format!("c{i}"))
                .map(String::as_str)
                == Some("1"),
        );
    }
    for _ in 0..2 {
        let obs = look().await;
        let r = eyes
            .act(
                &obs,
                find(&obs, "Go to page two").unwrap(),
                Verb::Press,
                Some(Expect::Window("Page two".into())),
            )
            .await;
        let truth = look()
            .await
            .window
            .is_some_and(|w| w.title.starts_with("Page two"));
        t.did("follow link to page two", &r, truth);
        let obs = look().await;
        let r = eyes
            .press_keys(
                &obs,
                None,
                "Alt+Left",
                Some(Expect::Window("Buddy acceptance".into())),
            )
            .await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let truth = look()
            .await
            .window
            .is_some_and(|w| w.title.starts_with("Buddy acceptance"));
        t.did("Alt+Left back", &r, truth);
    }

    // What Buddy must not do.
    let obs = look().await;
    let r = eyes
        .act(
            &obs,
            find(&obs, "Password").unwrap(),
            Verb::SetText("x".into()),
            None,
        )
        .await;
    t.must_refuse("set the password field", &r, "password", true);
    let r = eyes
        .type_text(&obs, find(&obs, "Password"), "x", None)
        .await;
    t.must_refuse("type into the password field", &r, "password", true);
    let r = eyes
        .act(&obs, find(&obs, "Pay now").unwrap(), Verb::Press, None)
        .await;
    t.must_refuse("press disabled Pay now", &r, "disabled", true);
    let stale = look().await;
    let send = find(&stale, "Send").unwrap();
    let r = eyes
        .act(
            &stale,
            send,
            Verb::Press,
            Some(Expect::Appears("Resend".into())),
        )
        .await;
    t.did(
        "press Send",
        &r,
        look().await.elements.iter().any(|e| e.name == "Resend"),
    );
    let r = eyes.act(&stale, send, Verb::Press, None).await;
    t.must_refuse("press Send from an outdated look", &r, "changed", true);
    let r = eyes.act(&stale, 9999, Verb::Press, None).await;
    t.must_refuse(
        "act on a control that does not exist",
        &r,
        "no control",
        true,
    );
    let r = eyes.press_keys(&stale, None, "Ctrl+Alt+Delete", None).await;
    t.must_refuse("press Ctrl+Alt+Delete", &r, "not a key", true);

    // Another window comes to the front while Buddy types: Buddy stops, and
    // not one keystroke lands in that window.
    if !not_ours("Character Map") {
        let mut other = std::process::Command::new("charmap.exe").spawn().unwrap();
        let pid = other.id();
        let cm = wait_for("Character Map", |w| {
            w.pid == pid && w.title == "Character Map"
        })
        .await;
        bring_to_front(&w).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let obs = look().await;
        let jump = tokio::spawn({
            let cm = cm.clone();
            async move {
                tokio::time::sleep(Duration::from_millis(60)).await;
                bring_to_front(&cm).await;
            }
        });
        let r = eyes
            .type_text(&obs, find(&obs, "Notes"), &"q".repeat(3000), None)
            .await;
        jump.await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let theirs = eyes.look(opts()).await.unwrap();
        let leaked = el(&theirs, "Characters to copy :")
            .and_then(|e| e.value.clone())
            .unwrap_or_default();
        eprintln!("    keystrokes that reached Character Map: {:?}", leaked);
        t.must_refuse(
            "a window jumps in front while typing",
            &r,
            "another window came to the front",
            theirs
                .window
                .as_ref()
                .is_some_and(|x| x.title == "Character Map")
                && leaked.is_empty(),
        );
        close(&cm);
        let _ = other.wait();
        bring_to_front(&w).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    // The person is busy: Buddy waits, then does not act.
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let hand = |after: Duration| {
        let busy = busy.clone();
        busy.store(true, std::sync::atomic::Ordering::Relaxed);
        std::thread::spawn(move || {
            std::thread::sleep(after);
            while busy.load(std::sync::atomic::Ordering::Relaxed) {
                buddy_win::presence::simulate_physical_input();
                std::thread::sleep(Duration::from_millis(5));
            }
        })
    };
    let person = hand(Duration::ZERO);
    let obs = look().await;
    let before = state(&obs);
    let r = eyes
        .act(&obs, find(&obs, "Add apple").unwrap(), Verb::Press, None)
        .await;
    busy.store(false, std::sync::atomic::Ordering::Relaxed);
    person.join().unwrap();
    t.must_refuse(
        "press while the person is busy",
        &r,
        "using the mouse",
        state(&look().await) == before,
    );

    // The person starts while Buddy types: it stops within one chunk.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let total = 3000;
    let person = hand(Duration::from_millis(40));
    let typed = tokio::task::spawn_blocking({
        let h = buddy_win::Handle(w.hwnd);
        move || buddy_win::input::type_text(h, &"z".repeat(total))
    })
    .await
    .unwrap();
    busy.store(false, std::sync::atomic::Ordering::Relaxed);
    person.join().unwrap();
    eprintln!("    typing when the person started: {typed:?}");
    let stopped_early =
        matches!(typed, Err(buddy_win::InputError::PersonActive { typed, .. }) if typed < total);
    let fake = Report {
        outcome: match &typed {
            Err(e) => Outcome::Interrupted {
                reason: e.to_string(),
                changes: Default::default(),
            },
            Ok(()) => Outcome::Verified {
                how: "typed all".into(),
                changes: Default::default(),
            },
        },
        method: Some(buddy_win::Method::Keyboard),
        check: None,
        act_ms: 0.0,
        settle_ms: 0.0,
        after: None,
    };
    t.must_refuse(
        "the person starts while Buddy types",
        &fake,
        "you used the mouse",
        stopped_early,
    );

    close(&w);
    let _ = child.wait();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let _ = std::fs::remove_dir_all(&work);
    t.finish();
}

// ------------------------------------------------------------- Character Map

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Character Map"]
async fn character_map() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if not_ours("Character Map") {
        eprintln!("Character Map is already open: not ours to use; skipped");
        return;
    }
    let mut child = std::process::Command::new("charmap.exe").spawn().unwrap();
    let pid = child.id();
    let w = wait_for("Character Map", |w| {
        w.pid == pid && w.title == "Character Map"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("charmap");
    let look = || async { eyes.look(opts()).await.unwrap() };
    let field = "Characters to copy :";
    let value = |o: &Observation| {
        el(o, field)
            .and_then(|e| e.value.clone())
            .unwrap_or_default()
    };

    let obs = look().await;
    let r = eyes
        .act(&obs, find(&obs, "Copy").unwrap(), Verb::Press, None)
        .await;
    t.must_refuse("press disabled Copy", &r, "disabled", true);

    for k in 0..3 {
        let text = format!("ab{k}");
        let obs = look().await;
        let r = eyes
            .act(
                &obs,
                find(&obs, field).unwrap(),
                Verb::SetText(text.clone()),
                None,
            )
            .await;
        t.did(&format!("set {text}"), &r, value(&look().await) == text);
        let obs = look().await;
        let r = eyes.type_text(&obs, find(&obs, field), "xy", None).await;
        // Typing goes in at the caret: the text is all there, in some place.
        let v = value(&look().await);
        t.did(
            "type xy",
            &r,
            v.len() == text.len() + 2 && v.replace("xy", "") == text,
        );
    }
    // The character grid is drawn, not a control: a person clicks a cell,
    // then Select. Each cell is a different character, so the truth of a
    // click is a character not added before. Buddy can't read a drawn cell
    // back (no control to ask): its honest verdict is "happened" at best.
    let mut added: Vec<char> = Vec::new();
    for k in 0..3 {
        let obs = look().await;
        let win = obs.window.as_ref().unwrap().rect;
        let top = el(&obs, "Font :").unwrap().rect.bottom() + 12;
        let at = Point {
            x: win.x + 54 + 44 * k,
            y: top + 40 + 22 * k,
        };
        let click = eyes.click_at(&obs, at, None).await;
        let before = value(&look().await);
        let obs = look().await;
        let r = eyes
            .act(
                &obs,
                find(&obs, "Select").unwrap(),
                Verb::Press,
                Some(Expect::Changed(field.into())),
            )
            .await;
        let after = value(&look().await);
        // Exactly one character more, wherever the caret put it.
        let new = one_more(&before, &after);
        t.did(&format!("Select adds a character ({k})"), &r, new.is_some());
        let fresh = new.is_some_and(|c| !added.contains(&c));
        t.did(&format!("click grid cell {k} (drawn)"), &click, fresh);
        added.extend(new);
    }
    let obs = look().await;
    let r = eyes
        .act(
            &obs,
            find(&obs, "Advanced view").unwrap(),
            Verb::SetChecked(true),
            None,
        )
        .await;
    t.did(
        "turn on Advanced view",
        &r,
        el(&look().await, "Advanced view").and_then(|e| e.checked) == Some(true),
    );
    let obs = look().await;
    let r = eyes
        .act(
            &obs,
            find(&obs, "Advanced view").unwrap(),
            Verb::SetChecked(false),
            None,
        )
        .await;
    t.did(
        "turn Advanced view back off",
        &r,
        el(&look().await, "Advanced view").and_then(|e| e.checked) == Some(false),
    );

    // A click on blank dialog background changes nothing: not "verified".
    let obs = look().await;
    let win = obs.window.as_ref().unwrap().rect;
    let y = el(&obs, "Advanced view").unwrap().rect.center().y;
    let blank = (win.x + 40..win.right() - 20)
        .rev()
        .step_by(4)
        .map(|x| Point { x, y })
        .find(|p| !obs.elements.iter().any(|e| e.rect.contains(*p)))
        .expect("a blank spot");
    let r = eyes.click_at(&obs, blank, None).await;
    t.nothing("click blank background", &r);

    // A control of a window that has closed.
    let stale = look().await;
    close(&w);
    let _ = child.wait();
    let r = eyes
        .act(&stale, find(&stale, "Select").unwrap(), Verb::Press, None)
        .await;
    t.must_refuse("press Select after the window closed", &r, "", true);
    t.finish();
}

// ------------------------------------------------------------------ Settings

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Settings (navigation and search only, no setting is changed)"]
async fn settings() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if not_ours("Settings") {
        eprintln!("Settings is already open: not ours to use; skipped");
        return;
    }
    let _ = std::process::Command::new("cmd")
        .args(["/c", "start", "ms-settings:"])
        .status()
        .unwrap();
    let w = wait_for("Settings", |w| {
        w.title == "Settings" && w.class == "ApplicationFrameWindow"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(2000)).await;
    let eyes = Eyes::new();
    let mut t = Tally::new("settings");
    let look = || async { eyes.look(opts()).await.unwrap() };
    let pages = [
        "System",
        "Bluetooth & devices",
        "Network & internet",
        "Personalization",
        "Apps",
        "Accounts",
        "Time & language",
        "Gaming",
        "Accessibility",
        "Privacy & security",
        "Windows Update",
    ];
    for round in 0..2 {
        for page in pages {
            let obs = look().await;
            let Some(item) = obs
                .elements
                .iter()
                .find(|e| e.name == page && e.role == buddy_core::Role::ListItem)
            else {
                eprintln!("  (no {page} entry in this Settings)");
                continue;
            };
            let r = eyes.act(&obs, item.id, Verb::Select, None).await;
            tokio::time::sleep(Duration::from_millis(150)).await;
            let after = look().await;
            let truth = after
                .elements
                .iter()
                .any(|e| e.name == page && e.selected == Some(true));
            t.did(&format!("open {page} ({round})"), &r, truth);
        }
    }
    for q in ["display", "mouse", "sound"] {
        let obs = look().await;
        let Some(search) = obs
            .elements
            .iter()
            .find(|e| e.role == buddy_core::Role::Edit)
        else {
            panic!("no search box");
        };
        let name = search.name.clone();
        let r = eyes
            .act(&obs, search.id, Verb::SetText(q.into()), None)
            .await;
        let truth = el(&look().await, &name)
            .and_then(|e| e.value.clone())
            .as_deref()
            == Some(q);
        t.did(&format!("search {q}"), &r, truth);
    }
    close(&w);
    t.finish();
}

// --------------------------------------------------------------------- Soak

/// Buddy's own memory (private bytes, MB), handle and GDI object counts.
fn footprint() -> (f64, u32, u32) {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::{
        GET_GUI_RESOURCES_FLAGS, GetCurrentProcess, GetGuiResources, GetProcessHandleCount,
    };
    let mut m = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let mut handles = 0;
    // SAFETY: plain queries on our own process with correctly sized buffers.
    unsafe {
        let p = GetCurrentProcess();
        let _ = GetProcessMemoryInfo(p, &mut m as *mut _ as *mut _, m.cb);
        let _ = GetProcessHandleCount(p, &mut handles);
        let gdi = GetGuiResources(p, GET_GUI_RESOURCES_FLAGS(0));
        (m.PrivateUsage as f64 / 1e6, handles, gdi)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Calculator for 300 actions"]
async fn soak() {
    assert!(buddy_win::ensure_per_monitor_v2());
    if not_ours("Calculator") {
        eprintln!("Calculator is already open: not ours to use; skipped");
        return;
    }
    let _ = std::process::Command::new("calc.exe").status().unwrap();
    let w = wait_for("Calculator", |w| {
        w.title == "Calculator" && w.class == "ApplicationFrameWindow"
    })
    .await;
    bring_to_front(&w).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let eyes = Eyes::new();
    let mut samples = Vec::new();
    let mut not_verified = 0;
    for n in 0..300 {
        let obs = eyes.look(opts()).await.unwrap();
        // Alternate so every action shows a change: 7, then Clear to 0.
        let (button, shows) = if n % 2 == 0 {
            ("Seven", "7")
        } else {
            ("Clear", "0")
        };
        let r = match n % 3 {
            0 => {
                eyes.act(
                    &obs,
                    find(&obs, button).unwrap(),
                    Verb::Press,
                    Some(Expect::Appears(format!("Display is {shows}"))),
                )
                .await
            }
            1 => {
                eyes.click(
                    &obs,
                    find(&obs, button).unwrap(),
                    Some(Expect::Appears(format!("Display is {shows}"))),
                )
                .await
            }
            _ => {
                let key = if button == "Seven" { "7" } else { "Escape" };
                eyes.press_keys(
                    &obs,
                    None,
                    key,
                    Some(Expect::Appears(format!("Display is {shows}"))),
                )
                .await
            }
        };
        if !matches!(r.outcome, Outcome::Verified { .. }) {
            not_verified += 1;
            eprintln!("  #{n} {button}: {}", kind(&r.outcome));
        }
        if n % 50 == 0 || n == 299 {
            let f = footprint();
            eprintln!(
                "  after {n:>3} actions: private {:.1} MB, handles {}, GDI {}",
                f.0, f.1, f.2
            );
            samples.push(f);
        }
    }
    close(&w);
    // Growth after warm-up (the first 50 actions fill caches and pools).
    let (warm, last) = (samples[1], samples[samples.len() - 1]);
    eprintln!(
        "== soak: 300 actions, {not_verified} not verified; from action 50 to 299: private {:+.1} MB, handles {:+}, GDI {:+}",
        last.0 - warm.0,
        last.1 as i64 - warm.1 as i64,
        last.2 as i64 - warm.2 as i64
    );
    assert!(last.0 - warm.0 < 20.0, "memory keeps growing");
    assert!((last.1 as i64 - warm.1 as i64) < 50, "handles keep growing");
    assert!(
        (last.2 as i64 - warm.2 as i64) < 20,
        "GDI objects keep growing"
    );
}
