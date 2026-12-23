//! `buddy hands`: Buddy's copy that works in administrator windows. Buddy
//! starts it through "Run as administrator" for a task the person approved;
//! it serves Buddy's eyes and hands over a private pipe and exits when the
//! task ends (buddy-see remote.rs).

use std::process::ExitCode;

use buddy_see::Eyes;
use buddy_see::remote::{self, Limits};

pub fn run(pipe: &str, parent: u32, only: Option<u32>, halt: &str, private: &[String]) -> ExitCode {
    if !pipe.starts_with(r"\\.\pipe\buddy-hands-") {
        tracing::error!("hands: {pipe:?} is not a Buddy pipe");
        return ExitCode::FAILURE;
    }
    // A copy that can't be stopped must not act.
    if !halt.starts_with(r"Local\buddy-halt-") {
        tracing::error!("hands: {halt:?} is not a Buddy stop line");
        return ExitCode::FAILURE;
    }
    if let Err(e) = buddy_win::halt::follow(halt) {
        tracing::error!("hands: can't follow Buddy's stop line: {e}");
        return ExitCode::FAILURE;
    }
    if !buddy_win::per_monitor_v2() {
        tracing::error!("hands: Per-Monitor-V2 DPI awareness is not active");
        return ExitCode::FAILURE;
    }
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("hands: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async {
        let client = match remote::connect(pipe, parent).await {
            Ok(c) => c,
            Err(e) => {
                tracing::error!("hands: {e}");
                return ExitCode::FAILURE;
            }
        };
        tracing::info!(
            elevated = buddy_win::elevate::is_elevated(),
            "hands: serving Buddy (process {parent})"
        );
        let eyes = Eyes::with_privacy(private);
        let limits = Limits {
            only,
            ..Limits::default()
        };
        match remote::serve(client, &eyes, limits).await {
            Ok(why) => {
                tracing::info!("hands: stopped: {why}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                tracing::error!("hands: the pipe failed: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
}

/// `buddy hands-relay`: Buddy's side of the pipe for tests. Starts the copy
/// as a normal program (never as administrator, so it opens no way around
/// the person's approval) and relays requests, one JSON line each, from
/// stdin to the copy and its answers to stdout.
pub fn relay() -> ExitCode {
    use std::io::{BufRead, Write};
    use std::time::Duration;

    use buddy_see::remote::{Launch, Remote, Request};

    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("buddy relay: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async {
        let me = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("buddy relay: {e}");
                return ExitCode::FAILURE;
            }
        };
        let mut remote =
            match Remote::start(&me, Launch::Normal, None, Duration::from_secs(20)).await {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("buddy relay: {e}");
                    return ExitCode::FAILURE;
                }
            };
        // Lines are read on their own thread, so a stop ("halt") is raised
        // at once, even while an action is in flight; the rest are relayed
        // in order.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if line.trim() == "halt" {
                    // Tests: a stop raised in Buddy, as the stop key does.
                    buddy_win::halt::raise();
                } else if tx.send(line).is_err() {
                    break;
                }
            }
        });
        let mut out = std::io::stdout();
        while let Some(line) = rx.recv().await {
            let req: Request = match serde_json::from_str(&line) {
                Ok(r) => r,
                Err(e) => {
                    eprintln!("buddy relay: {e}");
                    return ExitCode::FAILURE;
                }
            };
            if matches!(req, Request::Done) {
                break;
            }
            let answer = match remote.ask(&req).await {
                Ok(a) => a,
                Err(e) => {
                    eprintln!("buddy relay: {e}");
                    return ExitCode::FAILURE;
                }
            };
            let Ok(text) = serde_json::to_string(&answer) else {
                return ExitCode::FAILURE;
            };
            if writeln!(out, "{text}").and_then(|()| out.flush()).is_err() {
                break;
            }
        }
        match remote.done().await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("buddy relay: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

/// `buddy admin-check`: tries working in the administrator window in front,
/// the way Buddy will for a task: it asks first, then Windows asks (UAC).
/// The copy looks at the window and, with `close`, closes it (Alt+F4) to show
/// that it can act there.
pub fn admin_check(close: bool) -> ExitCode {
    use std::io::Write;
    use std::time::Duration;

    use buddy_see::remote::{Launch, Remote};

    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async {
        // Buddy finds the administrator window itself; the person only answers.
        let admin: Vec<_> = buddy_win::app_windows()
            .into_iter()
            .filter(|w| w.elevated == Some(true) && !w.cloaked && !w.minimized)
            .collect();
        let window = match admin.as_slice() {
            [w] => w.clone(),
            [] => {
                println!(
                    "No administrator window is open. Open Task Manager (Ctrl+Shift+Esc) and run this again."
                );
                return ExitCode::SUCCESS;
            }
            many => {
                let names: Vec<_> = many.iter().map(|w| w.title.as_str()).collect();
                println!(
                    "{} administrator windows are open ({names:?}); leave only the one to test open and run this again.",
                    many.len()
                );
                return ExitCode::SUCCESS;
            }
        };
        println!(
            "Found {:?}: it runs as administrator, so Buddy as itself can't read or act in it.",
            window.title
        );
        print!("Let Buddy work in it as administrator for this check? [y/N] ");
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        let _ = std::io::stdin().read_line(&mut answer);
        if !answer.trim().eq_ignore_ascii_case("y") {
            println!("Not approved; nothing was done.");
            return ExitCode::SUCCESS;
        }
        let me = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => {
                eprintln!("buddy: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!("Windows will ask now.");
        let mut remote = match Remote::start(
            &me,
            Launch::Elevated,
            Some(window.pid),
            Duration::from_secs(120),
        )
        .await
        {
            Ok(r) => r,
            Err(e) => {
                eprintln!("buddy: {e}");
                return ExitCode::FAILURE;
            }
        };
        let result = async {
            // One task: a stop from here on ends it.
            let task = buddy_win::halt::Mark::now();
            // The copy brings the approved window forward itself.
            remote.front(window.handle).await?;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let o = remote.look(false).await?;
            if o.window.as_ref().map(|w| w.handle) != Some(window.handle) {
                println!(
                    "The window in front is not {:?}; the copy did nothing. Run the check again.",
                    window.title
                );
                return Ok(());
            }
            let title = o
                .window
                .as_ref()
                .map(|w| w.title.clone())
                .unwrap_or_default();
            println!(
                "The administrator copy sees {} controls in {title:?}.",
                o.elements.len()
            );
            if close {
                let r = remote.press_keys(&o, None, "Alt+F4", None, task).await?;
                tokio::time::sleep(Duration::from_millis(1000)).await;
                let gone = buddy_win::foreground_window().is_none_or(|w| w.handle != window.handle);
                println!(
                    "Alt+F4 through the copy: {:?}; the window is {}.",
                    r.outcome,
                    if gone { "closed" } else { "still in front" }
                );
            }
            Ok::<_, buddy_see::remote::RemoteError>(())
        }
        .await;
        let ended = remote.done().await;
        println!(
            "Buddy itself runs as administrator: {}",
            buddy_win::elevate::is_elevated()
        );
        match result.and(ended) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("buddy: {e}");
                ExitCode::FAILURE
            }
        }
    })
}
