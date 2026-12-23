//! `buddy hands`: Buddy's copy that works in administrator windows. Buddy
//! starts it through "Run as administrator" for a task the person approved;
//! it serves Buddy's eyes and hands over a private pipe and exits when the
//! task ends (buddy-see remote.rs).

use std::process::ExitCode;

use buddy_see::Eyes;
use buddy_see::remote::{self, Limits};

pub fn run(pipe: &str, parent: u32, only: Option<u32>, private: &[String]) -> ExitCode {
    if !pipe.starts_with(r"\\.\pipe\buddy-hands-") {
        tracing::error!("hands: {pipe:?} is not a Buddy pipe");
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
        let stdin = std::io::stdin();
        let mut out = std::io::stdout();
        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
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

    use buddy_see::hands::Outcome;
    use buddy_see::remote::{Launch, Remote};

    let rt = match runtime() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(async {
        println!("Switch to the administrator window within 5 seconds...");
        tokio::time::sleep(Duration::from_secs(5)).await;
        let eyes = Eyes::new();
        let look = match eyes.look(buddy_see::Options::default()).await {
            Ok(o) => o,
            Err(e) => {
                eprintln!("buddy: {e}");
                return ExitCode::FAILURE;
            }
        };
        let Some(window) = look.window.clone() else {
            eprintln!("buddy: no window in front");
            return ExitCode::FAILURE;
        };
        let r = eyes.press_keys(&look, None, "Shift", None).await;
        let Outcome::NeedsAdmin { .. } = r.outcome else {
            println!(
                "{:?} does not need administrator: Buddy works in it as it is ({:?}).",
                window.title, r.outcome
            );
            return ExitCode::SUCCESS;
        };
        println!(
            "Buddy as itself sees {} controls in {:?}: it runs as administrator.",
            look.elements.len(),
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
        println!(
            "Approved. Switch back to {:?} within 5 seconds...",
            window.title
        );
        tokio::time::sleep(Duration::from_secs(5)).await;
        let result = async {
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
                let r = remote.press_keys(&o, None, "Alt+F4", None).await?;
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
