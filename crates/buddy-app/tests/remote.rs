//! Buddy's administrator copy (`buddy hands`, buddy-see remote.rs): the pipe
//! between Buddy and the copy, its guards, and real work done through it.
//!
//! These run the copy as a normal program: the pipe, the guards and the
//! protocol are the same either way. As administrator, Windows asks the
//! person first, so that check is theirs to run: open Task Manager, then
//! `buddy admin-check --close` (see helper.rs).

use std::path::Path;
use std::time::{Duration, Instant};

use buddy_see::hands::{Expect, Gesture, Outcome, Report, Target};
use buddy_see::remote::{self, Launch, Limits, Remote, RemoteError, Request, Response};
use buddy_see::{Eyes, Observation};
use buddy_win::Verb;
use buddy_win::elevate;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const BUDDY: &str = env!("CARGO_BIN_EXE_buddy");

fn pipe_name() -> String {
    format!(r"\\.\pipe\buddy-hands-{}", elevate::random_hex(16))
}

// ------------------------------------------------------------------ guards

#[tokio::test]
async fn a_pipe_name_cannot_be_taken_twice() {
    let name = pipe_name();
    let _first = elevate::user_only_pipe(&name).unwrap();
    assert!(
        elevate::user_only_pipe(&name).is_err(),
        "a second server on the same name must fail"
    );
}

#[tokio::test]
async fn both_ends_see_the_process_on_the_other_end() {
    let name = pipe_name();
    let server = elevate::user_only_pipe(&name).unwrap();
    let client = tokio::net::windows::named_pipe::ClientOptions::new()
        .open(&name)
        .unwrap();
    server.connect().await.unwrap();
    let me = std::process::id();
    assert_eq!(elevate::pipe_client_pid(&server), Some(me));
    assert_eq!(elevate::pipe_server_pid(&client), Some(me));
}

#[tokio::test]
async fn the_copy_refuses_a_pipe_served_by_anyone_but_its_buddy() {
    // Served by this test, but the copy is told another process started it.
    let name = pipe_name();
    let _server = elevate::user_only_pipe(&name).unwrap();
    let e = remote::connect(&name, 4).await.unwrap_err();
    assert!(e.contains("not by Buddy"), "{e}");

    // Served by the right process, but it is not buddy.exe: the real copy
    // must refuse and exit with a failure.
    let name = pipe_name();
    let server = elevate::user_only_pipe(&name).unwrap();
    let mut copy = std::process::Command::new(BUDDY)
        .args(["hands", "--pipe", &name, "--parent"])
        .arg(std::process::id().to_string())
        .spawn()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), server.connect())
        .await
        .expect("the copy connects")
        .unwrap();
    let status = wait_exit(&mut copy, Duration::from_secs(10));
    assert_eq!(status, Some(false), "the copy must refuse this pipe");
}

#[test]
fn the_copy_refuses_a_pipe_that_is_not_buddys() {
    let status = std::process::Command::new(BUDDY)
        .args([
            "hands",
            "--pipe",
            r"\\.\pipe\something-else",
            "--parent",
            "4",
        ])
        .status()
        .unwrap();
    assert!(!status.success());
}

#[tokio::test]
async fn buddy_reports_a_copy_that_never_connects() {
    // A program that is not the copy: it ends at once and never connects.
    let whoami = Path::new(r"C:\Windows\System32\whoami.exe");
    let e = Remote::start(whoami, Launch::Normal, None, Duration::from_secs(10))
        .await
        .unwrap_err();
    assert!(
        matches!(&e, RemoteError::Pipe(m) if m.contains("ended before connecting")),
        "{e}"
    );
}

fn wait_exit(child: &mut std::process::Child, max: Duration) -> Option<bool> {
    let t = Instant::now();
    while t.elapsed() < max {
        if let Some(s) = child.try_wait().unwrap() {
            return Some(s.success());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    None
}

// ---------------------------------------------------------------- protocol

async fn next<R: AsyncBufReadExt + Unpin>(r: &mut R) -> Response {
    let mut line = String::new();
    r.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

/// The serving side over an in-memory pipe: hello, an unknown look, the end.
#[tokio::test(flavor = "multi_thread")]
async fn the_copy_answers_and_ends_when_told_or_left_idle() {
    let eyes = Eyes::new();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let limits = Limits {
        idle: Duration::from_secs(5),
        total: Duration::from_secs(60),
        only: None,
    };
    let serving = tokio::spawn(async move {
        let eyes = eyes;
        remote::serve(theirs, &eyes, limits).await.unwrap()
    });
    let (r, mut w) = tokio::io::split(ours);
    let mut r = BufReader::new(r);

    let Response::Hello { pid, elevated } = next(&mut r).await else {
        panic!("hello first")
    };
    assert_eq!(pid, std::process::id());
    assert!(!elevated);
    let ask = |req: Request| {
        let mut l = serde_json::to_vec(&req).unwrap();
        l.push(b'\n');
        l
    };
    w.write_all(&ask(Request::Keys {
        look: 99,
        target: None,
        keys: "Escape".into(),
        expect: None,
    }))
    .await
    .unwrap();
    match next(&mut r).await {
        Response::Error { message } => assert!(message.contains("too old"), "{message}"),
        other => panic!("an action on an unknown look must fail: {other:?}"),
    }
    w.write_all(&ask(Request::Done)).await.unwrap();
    assert_eq!(serving.await.unwrap(), "the task is done");

    // Left idle.
    let eyes = Eyes::new();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    let t = Instant::now();
    let why = remote::serve(
        theirs,
        &eyes,
        Limits {
            idle: Duration::from_millis(300),
            total: Duration::from_secs(60),
            only: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(why, "no request for a while");
    assert!(t.elapsed() < Duration::from_secs(3));
    drop(ours);

    // Buddy hangs up.
    let eyes = Eyes::new();
    let (ours, theirs) = tokio::io::duplex(1 << 20);
    drop(ours);
    let why = remote::serve(theirs, &eyes, Limits::default()).await;
    // The hello cannot be written, or the read sees the end: either ends it.
    assert!(matches!(why, Err(_) | Ok("Buddy hung up")), "{why:?}");
}

// --------------------------------------------------------------- real work

/// buddy.exe as Buddy's side of the pipe (`buddy hands-relay`), with its copy
/// as a normal program: the copy serves only buddy.exe, so the test talks to
/// the copy through it.
struct Relay {
    child: std::process::Child,
    input: std::process::ChildStdin,
    output: std::io::BufReader<std::process::ChildStdout>,
}

impl Relay {
    fn start() -> Self {
        let mut child = std::process::Command::new(BUDDY)
            .arg("hands-relay")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = std::io::BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            input,
            output,
        }
    }

    fn ask(&mut self, req: &Request) -> Response {
        use std::io::{BufRead, Write};
        writeln!(self.input, "{}", serde_json::to_string(req).unwrap()).unwrap();
        self.input.flush().unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "the relay ended");
        serde_json::from_str(&line).unwrap()
    }

    fn look(&mut self) -> Observation {
        match self.ask(&Request::Look { ocr: false }) {
            Response::Look { look } => *look,
            other => panic!("a look: {other:?}"),
        }
    }

    fn report(&mut self, req: Request) -> Report {
        match self.ask(&req) {
            Response::Report { report, after } => {
                let mut r = *report;
                r.after = after.map(|a| *a);
                r
            }
            other => panic!("a report: {other:?}"),
        }
    }

    fn done(mut self) -> Option<bool> {
        use std::io::Write;
        let _ = writeln!(
            self.input,
            "{}",
            serde_json::to_string(&Request::Done).unwrap()
        );
        let _ = self.input.flush();
        wait_exit(&mut self.child, Duration::from_secs(10))
    }
}

/// What Calculator's display reads: its name is "Display is ...".
fn display(o: &Observation) -> Option<String> {
    o.app_texts
        .iter()
        .map(|t| t.text.as_str())
        .chain(o.elements.iter().map(|e| e.name.as_str()))
        .find_map(|t| t.strip_prefix("Display is ").map(str::to_owned))
}

fn id(o: &Observation, name: &str) -> u32 {
    o.elements
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no {name:?} in the look"))
        .id
}

fn verified(what: &str, r: &Report) {
    eprintln!("  {what}: {:?}", r.outcome);
    assert!(
        matches!(r.outcome, Outcome::Verified { .. }),
        "{what} must be verified: {:?}",
        r.outcome
    );
}

fn running(image: &str) -> bool {
    let out = std::process::Command::new("tasklist")
        .args(["/FI", &format!("IMAGENAME eq {image}"), "/NH"])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).contains(image)
}

/// Calculator, worked only through the copy: looks, a UI Automation press,
/// a pointer click, typing, keys, and the guard on old looks.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "drives Calculator"]
async fn calculator_through_the_copy() {
    if running("CalculatorApp.exe") {
        eprintln!("Calculator is already open: not ours to use; skipped");
        return;
    }
    let started = Instant::now();
    let mut relay = Relay::start();
    let _ = std::process::Command::new("calc.exe").status().unwrap();
    // A test in the background may not take the foreground; bring it the
    // way Buddy does.
    let t = Instant::now();
    let calc = loop {
        if let Some(w) = buddy_win::app_windows()
            .into_iter()
            .find(|w| w.title == "Calculator" && w.class == "ApplicationFrameWindow")
        {
            break w;
        }
        assert!(
            t.elapsed() < Duration::from_secs(20),
            "Calculator did not open"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    std::thread::sleep(Duration::from_millis(1500));
    buddy_win::Automation::new()
        .bring_to_front(calc.handle)
        .await
        .expect("Calculator comes to the front");
    let t = Instant::now();
    let o = loop {
        let o = relay.look();
        if o.window.as_ref().is_some_and(|w| w.title == "Calculator") && display(&o).is_some() {
            break o;
        }
        assert!(
            t.elapsed() < Duration::from_secs(15),
            "Calculator never came to the front; the last look: window {:?}, {} controls, texts {:?}",
            o.window.as_ref().map(|w| (&w.title, &w.class)),
            o.elements.len(),
            o.app_texts
                .iter()
                .map(|t| &t.text)
                .take(8)
                .collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(300));
    };
    eprintln!("first look through the copy after {:?}", started.elapsed());
    assert!(o.remote.is_some(), "a look through the copy is numbered");
    assert_eq!(o.frame.width, 0, "pixels stay with the copy");
    assert!(
        o.tree.is_none(),
        "the controls snapshot stays with the copy"
    );

    let o = relay.look();
    let r = relay.report(Request::Act {
        look: o.remote.unwrap(),
        id: id(&o, "Seven"),
        verb: Verb::Press,
        expect: Some(Expect::Appears("Display is 7".into())),
    });
    verified("press Seven", &r);
    let after = r.after.expect("the report brings the look after");
    assert!(after.remote > o.remote, "the look after is numbered too");

    // The look after can be acted on directly.
    let r = relay.report(Request::Pointer {
        look: after.remote.unwrap(),
        gesture: Gesture::click(Target::Element(id(&after, "Plus"))),
        expect: Some(Expect::Appears("Expression is 7 +".into())),
    });
    verified("click Plus", &r);

    let o = relay.look();
    let r = relay.report(Request::Type {
        look: o.remote.unwrap(),
        target: None,
        text: "5=".into(),
        expect: Some(Expect::Appears("Display is 12".into())),
    });
    verified("type 5=", &r);
    let truth = display(&relay.look());
    assert_eq!(truth.as_deref(), Some("12"), "Calculator itself shows 12");

    // Escape clears 12 to 0 (on 0 it changes nothing: honestly NoEffect).
    let o = relay.look();
    let r = relay.report(Request::Keys {
        look: o.remote.unwrap(),
        target: None,
        keys: "Escape".into(),
        expect: Some(Expect::Appears("Display is 0".into())),
    });
    verified("keys Escape", &r);

    // A look the copy no longer keeps is refused, not acted on.
    for _ in 0..5 {
        relay.look();
    }
    match relay.ask(&Request::Keys {
        look: o.remote.unwrap(),
        target: None,
        keys: "Escape".into(),
        expect: None,
    }) {
        Response::Error { message } => assert!(message.contains("too old"), "{message}"),
        other => panic!("an old look must be refused: {other:?}"),
    }

    // Close Calculator through the copy, then end the task.
    let o = relay.look();
    let r = relay.report(Request::Keys {
        look: o.remote.unwrap(),
        target: None,
        keys: "Alt+F4".into(),
        expect: None,
    });
    eprintln!("  Alt+F4: {:?}", r.outcome);
    let t = Instant::now();
    while running("CalculatorApp.exe") && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(!running("CalculatorApp.exe"), "Calculator must be closed");
    assert_eq!(
        relay.done(),
        Some(true),
        "the relay and its copy end cleanly"
    );
    assert!(!running_copies(), "no copy is left running");
}

fn running_copies() -> bool {
    let out = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "(Get-CimInstance Win32_Process -Filter \"Name='buddy.exe'\").CommandLine",
        ])
        .output();
    out.is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("hands --pipe"))
}
