//! Buddy's eyes and hands in another process: its elevated copy, which can
//! work in windows that run as administrator (buddy-win elevate.rs says why
//! and how the pipe between them is guarded).
//!
//! One JSON message per line. Buddy asks; the copy looks and acts with its
//! own `Eyes` and answers. The copy keeps its last looks with their pixels
//! and numbers them; actions name a look by that number, so every check and
//! verification happens where the pixels and controls are.

use std::collections::VecDeque;
use std::path::Path;
use std::time::{Duration, Instant};

use buddy_win::Verb;
use buddy_win::elevate::{self, ElevateError, Started};
use buddy_win::halt::{Link, Mark};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeServer};

use crate::hands::{Expect, Gesture, Report, Target};
use crate::{Eyes, Observation, Options};

/// How many looks the copy keeps (as many as Buddy's held snapshots).
const KEPT: usize = 4;
/// The longest message: a look with hundreds of controls is ~200 kB.
const MAX_LINE: usize = 8 << 20;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Look {
        ocr: bool,
    },
    // `halt` on an action: the task's stop mark, counted in stops sent on
    // the stop line since it was made (buddy_win::halt::Link).
    Act {
        look: u64,
        id: u32,
        verb: Verb,
        expect: Option<Expect>,
        #[serde(default)]
        halt: u64,
    },
    Type {
        look: u64,
        target: Option<u32>,
        text: String,
        expect: Option<Expect>,
        #[serde(default)]
        halt: u64,
    },
    Keys {
        look: u64,
        target: Option<u32>,
        keys: String,
        expect: Option<Expect>,
        #[serde(default)]
        halt: u64,
    },
    Pointer {
        look: u64,
        gesture: Gesture,
        expect: Option<Expect>,
        #[serde(default)]
        halt: u64,
    },
    WheelUntil {
        look: u64,
        at: Target,
        down: bool,
        phrase: String,
        max: u32,
        #[serde(default)]
        halt: u64,
    },
    ReleasePointer,
    /// Bring this window to the front (only the approved app's).
    Front {
        window: buddy_win::Handle,
    },
    /// The task is over: the copy puts the pointer back and exits.
    Done,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "re", rename_all = "snake_case")]
pub enum Response {
    Hello {
        pid: u32,
        elevated: bool,
    },
    Look {
        look: Box<Observation>,
    },
    Report {
        report: Box<Report>,
        after: Option<Box<Observation>>,
    },
    Ok,
    Error {
        message: String,
    },
}

/// When the copy gives up waiting and exits.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// No request for this long.
    pub idle: Duration,
    /// However busy: the task has gone on too long to stay elevated.
    pub total: Duration,
    /// The administrator app the person approved (its process id): the copy
    /// looks and acts in no other administrator window. None: no limit
    /// (the copy as a normal program can't reach such windows anyway).
    pub only: Option<u32>,
}

/// Whether a look shows an administrator window the person did not approve.
pub fn not_approved(look: &Observation, only: Option<u32>) -> Option<String> {
    let w = look.window.as_ref()?;
    let only = only?;
    (w.elevated == Some(true) && w.pid != only).then(|| {
        format!(
            "{:?} runs as administrator and is not the window you approved; ask again for it",
            w.title
        )
    })
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            idle: Duration::from_secs(120),
            total: Duration::from_secs(15 * 60),
            only: None,
        }
    }
}

async fn send<W: AsyncWrite + Unpin>(w: &mut W, msg: &impl Serialize) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(msg).map_err(std::io::Error::other)?;
    line.push(b'\n');
    w.write_all(&line).await?;
    w.flush().await
}

async fn receive<R: AsyncBufReadExt + Unpin, T: for<'de> Deserialize<'de>>(
    r: &mut R,
) -> std::io::Result<Option<T>> {
    let mut line = String::new();
    let n = r.read_line(&mut line).await?;
    if n == 0 {
        return Ok(None);
    }
    if line.len() > MAX_LINE {
        return Err(std::io::Error::other("message too long"));
    }
    serde_json::from_str(&line)
        .map(Some)
        .map_err(std::io::Error::other)
}

/// The copy's last looks, numbered, with their pixels.
#[derive(Default)]
struct Kept {
    looks: VecDeque<(u64, Observation)>,
    next: u64,
}

impl Kept {
    /// Keeps `o`; returns what goes back: the look without its pixels,
    /// numbered.
    fn keep(&mut self, o: Observation) -> Observation {
        self.next += 1;
        let mut copy = o.without_pixels();
        copy.remote = Some(self.next);
        self.looks.push_back((self.next, o));
        while self.looks.len() > KEPT {
            self.looks.pop_front();
        }
        copy
    }

    fn get(&self, id: u64) -> Option<&Observation> {
        self.looks.iter().find(|(n, _)| *n == id).map(|(_, o)| o)
    }
}

/// The copy's side: answers requests on `pipe` until Done, the pipe closes,
/// or a limit runs out. Returns why it stopped.
pub async fn serve<S: AsyncRead + AsyncWrite + Unpin>(
    pipe: S,
    eyes: &Eyes,
    limits: Limits,
) -> std::io::Result<&'static str> {
    let (r, mut w) = tokio::io::split(pipe);
    let mut r = BufReader::new(r);
    send(
        &mut w,
        &Response::Hello {
            pid: std::process::id(),
            elevated: elevate::is_elevated(),
        },
    )
    .await?;
    let started = Instant::now();
    let mut kept = Kept::default();
    let stop = loop {
        let left = limits.total.saturating_sub(started.elapsed());
        if left.is_zero() {
            break "the task went on too long to stay administrator";
        }
        let req: Request = match tokio::time::timeout(limits.idle.min(left), receive(&mut r)).await
        {
            Err(_) => break "no request for a while",
            Ok(Ok(None)) => break "Buddy hung up",
            Ok(Ok(Some(req))) => req,
            Ok(Err(e)) => return Err(e),
        };
        let response = match req {
            Request::Done => break "the task is done",
            Request::Front { window } => {
                let w = buddy_win::window_info(window);
                if limits.only.is_some_and(|p| p != w.pid) {
                    Response::Error {
                        message: format!("{:?} is not the app you approved", w.title),
                    }
                } else {
                    match eyes.bring_to_front(window).await {
                        Ok(()) => Response::Ok,
                        Err(message) => Response::Error { message },
                    }
                }
            }
            Request::ReleasePointer => {
                eyes.release_pointer().await;
                Response::Ok
            }
            Request::Look { ocr } => match eyes
                .look(Options {
                    ocr,
                    ..Options::default()
                })
                .await
            {
                Ok(o) => match not_approved(&o, limits.only) {
                    Some(message) => Response::Error { message },
                    None => Response::Look {
                        look: Box::new(kept.keep(o)),
                    },
                },
                Err(e) => Response::Error {
                    message: e.to_string(),
                },
            },
            other => {
                let look = match &other {
                    Request::Act { look, .. }
                    | Request::Type { look, .. }
                    | Request::Keys { look, .. }
                    | Request::Pointer { look, .. }
                    | Request::WheelUntil { look, .. } => *look,
                    _ => unreachable!("handled above"),
                };
                match kept.get(look) {
                    None => Response::Error {
                        message: "that look is too old to act on; look again".into(),
                    },
                    Some(before) => {
                        let mut report = match other {
                            Request::Act {
                                id,
                                verb,
                                expect,
                                halt,
                                ..
                            } => {
                                eyes.act(before, id, verb, expect, Mark::from_count(halt))
                                    .await
                            }
                            Request::Type {
                                target,
                                text,
                                expect,
                                halt,
                                ..
                            } => {
                                eyes.type_text(
                                    before,
                                    target,
                                    &text,
                                    expect,
                                    Mark::from_count(halt),
                                )
                                .await
                            }
                            Request::Keys {
                                target,
                                keys,
                                expect,
                                halt,
                                ..
                            } => {
                                eyes.press_keys(
                                    before,
                                    target,
                                    &keys,
                                    expect,
                                    Mark::from_count(halt),
                                )
                                .await
                            }
                            Request::Pointer {
                                gesture,
                                expect,
                                halt,
                                ..
                            } => {
                                eyes.pointer(before, gesture, expect, Mark::from_count(halt))
                                    .await
                            }
                            Request::WheelUntil {
                                at,
                                down,
                                phrase,
                                max,
                                halt,
                                ..
                            } => {
                                eyes.wheel_until(
                                    before,
                                    at,
                                    down,
                                    &phrase,
                                    max,
                                    Mark::from_count(halt),
                                )
                                .await
                            }
                            _ => unreachable!("handled above"),
                        };
                        // A look after that shows an unapproved administrator
                        // window is not kept or sent: nothing can act on it.
                        let after = report
                            .after
                            .take()
                            .filter(|o| not_approved(o, limits.only).is_none())
                            .map(|o| Box::new(kept.keep(o)));
                        Response::Report {
                            report: Box::new(report),
                            after,
                        }
                    }
                }
            }
        };
        send(&mut w, &response).await?;
    };
    eyes.release_pointer().await;
    Ok(stop)
}

/// The copy's side: connects to the pipe Buddy (process `parent`) made, and
/// checks that it is that process running this same program.
pub async fn connect(
    pipe: &str,
    parent: u32,
) -> Result<tokio::net::windows::named_pipe::NamedPipeClient, String> {
    let until = Instant::now() + Duration::from_secs(10);
    let client = loop {
        match ClientOptions::new().open(pipe) {
            Ok(c) => break c,
            Err(e) if Instant::now() < until && e.raw_os_error() == Some(231) => {
                // ERROR_PIPE_BUSY: the one instance is being set up.
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(e) => return Err(format!("could not open the pipe: {e}")),
        }
    };
    let server = elevate::pipe_server_pid(&client).ok_or("the pipe has no server")?;
    if server != parent {
        return Err(format!(
            "the pipe is served by process {server}, not by Buddy ({parent})"
        ));
    }
    let theirs = elevate::process_image(server).ok_or("the pipe's server is unknown")?;
    let mine = std::env::current_exe().map_err(|e| e.to_string())?;
    if !elevate::same_program(&theirs, &mine) {
        return Err(format!(
            "the pipe is served by {}, not by this Buddy",
            theirs.display()
        ));
    }
    Ok(client)
}

/// How the copy starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Launch {
    /// Through "Run as administrator": Windows asks the person (UAC).
    Elevated,
    /// As a normal program (tests of the pipe itself).
    Normal,
}

enum Child {
    Admin(Started),
    Normal(std::process::Child),
}

impl Child {
    fn pid(&self) -> u32 {
        match self {
            Self::Admin(s) => s.pid,
            Self::Normal(c) => c.id(),
        }
    }
    fn ended(&mut self) -> bool {
        match self {
            Self::Admin(s) => s.exit_code().is_some(),
            Self::Normal(c) => c.try_wait().ok().flatten().is_some(),
        }
    }
}

/// Buddy's side: the copy's eyes and hands, used like `Eyes`. Looks taken
/// through it carry `remote`, and actions must be given those looks.
pub struct Remote {
    reader: BufReader<tokio::io::ReadHalf<NamedPipeServer>>,
    writer: tokio::io::WriteHalf<NamedPipeServer>,
    child: Child,
    pub elevated: bool,
    /// The stop line to the copy; closed with it.
    link: Link,
}

impl std::fmt::Debug for Remote {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("pid", &self.child.pid())
            .field("elevated", &self.elevated)
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteError {
    #[error(transparent)]
    Elevate(#[from] ElevateError),
    #[error("Buddy's administrator copy: {0}")]
    Pipe(String),
}

impl Remote {
    /// Starts the copy (`exe hands ...`) and waits for it to connect. With
    /// `Launch::Elevated` Windows first asks the person; that wait counts in
    /// `wait`.
    /// `only`: the administrator app (process id) the person approved; the
    /// copy works in no other administrator window.
    pub async fn start(
        exe: &Path,
        launch: Launch,
        only: Option<u32>,
        wait: Duration,
    ) -> Result<Self, RemoteError> {
        let name = format!(r"\\.\pipe\buddy-hands-{}", elevate::random_hex(16));
        let server =
            elevate::user_only_pipe(&name).map_err(|e| RemoteError::Pipe(e.to_string()))?;
        // Stops reach the copy on their own line: the pipe is busy while
        // an action runs.
        let link = Link::new().map_err(|e| RemoteError::Pipe(e.to_string()))?;
        let mut args = format!(
            "hands --pipe {name} --parent {} --halt {}",
            std::process::id(),
            link.name()
        );
        if let Some(pid) = only {
            args.push_str(&format!(" --only {pid}"));
        }
        let mut child = match launch {
            Launch::Elevated => {
                let exe = exe.to_owned();
                let started =
                    tokio::task::spawn_blocking(move || elevate::run_as_admin(&exe, &args))
                        .await
                        .map_err(|e| RemoteError::Pipe(e.to_string()))??;
                Child::Admin(started)
            }
            Launch::Normal => Child::Normal(
                std::process::Command::new(exe)
                    .args(args.split(' '))
                    .spawn()
                    .map_err(|e| RemoteError::Pipe(e.to_string()))?,
            ),
        };
        let until = Instant::now() + wait;
        {
            let connected = server.connect();
            tokio::pin!(connected);
            loop {
                tokio::select! {
                    r = &mut connected => {
                        r.map_err(|e| RemoteError::Pipe(e.to_string()))?;
                        break;
                    }
                    _ = tokio::time::sleep(Duration::from_millis(100)) => {
                        if child.ended() {
                            return Err(RemoteError::Pipe("it ended before connecting".into()));
                        }
                        if Instant::now() > until {
                            return Err(RemoteError::Pipe("it did not connect in time".into()));
                        }
                    }
                }
            }
        }
        // Only the process Buddy started may be on the other end.
        let client = elevate::pipe_client_pid(&server);
        if client != Some(child.pid()) {
            return Err(RemoteError::Pipe(format!(
                "process {client:?} connected instead of the copy Buddy started ({})",
                child.pid()
            )));
        }
        let (r, writer) = tokio::io::split(server);
        let mut reader = BufReader::new(r);
        let hello: Option<Response> = receive(&mut reader)
            .await
            .map_err(|e| RemoteError::Pipe(e.to_string()))?;
        let Some(Response::Hello { pid, elevated }) = hello else {
            return Err(RemoteError::Pipe("it did not say hello".into()));
        };
        if pid != child.pid() {
            return Err(RemoteError::Pipe("it gave another process id".into()));
        }
        if launch == Launch::Elevated && !elevated {
            return Err(RemoteError::Pipe(
                "it is not running as administrator".into(),
            ));
        }
        Ok(Self {
            reader,
            writer,
            child,
            elevated,
            link,
        })
    }

    /// One request, one answer, as they cross the pipe.
    pub async fn ask(&mut self, req: &Request) -> Result<Response, RemoteError> {
        send(&mut self.writer, req)
            .await
            .map_err(|e| RemoteError::Pipe(e.to_string()))?;
        match receive(&mut self.reader).await {
            Ok(Some(r)) => Ok(r),
            Ok(None) => Err(RemoteError::Pipe("it hung up".into())),
            Err(e) => Err(RemoteError::Pipe(e.to_string())),
        }
    }

    pub async fn look(&mut self, ocr: bool) -> Result<Observation, RemoteError> {
        match self.ask(&Request::Look { ocr }).await? {
            Response::Look { look } => Ok(*look),
            Response::Error { message } => Err(RemoteError::Pipe(message)),
            _ => Err(RemoteError::Pipe("unexpected answer".into())),
        }
    }

    fn id(before: &Observation) -> Result<u64, RemoteError> {
        before
            .remote
            .ok_or_else(|| RemoteError::Pipe("that look was not taken by the copy".into()))
    }

    /// The report for a task stopped before this action: nothing is sent.
    fn stopped() -> Report {
        crate::hands::stopped(Default::default(), 0.0, 0.0, None)
    }

    async fn report(&mut self, req: Request) -> Result<Report, RemoteError> {
        match self.ask(&req).await? {
            Response::Report { report, after } => {
                let mut report = *report;
                report.after = after.map(|a| *a);
                Ok(report)
            }
            Response::Error { message } => Err(RemoteError::Pipe(message)),
            _ => Err(RemoteError::Pipe("unexpected answer".into())),
        }
    }

    pub async fn act(
        &mut self,
        before: &Observation,
        id: u32,
        verb: Verb,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Result<Report, RemoteError> {
        let look = Self::id(before)?;
        let Some(halt) = self.link.count(halt) else {
            return Ok(Self::stopped());
        };
        self.report(Request::Act {
            halt,
            look,
            id,
            verb,
            expect,
        })
        .await
    }

    pub async fn type_text(
        &mut self,
        before: &Observation,
        target: Option<u32>,
        text: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Result<Report, RemoteError> {
        let look = Self::id(before)?;
        let Some(halt) = self.link.count(halt) else {
            return Ok(Self::stopped());
        };
        self.report(Request::Type {
            halt,
            look,
            target,
            text: text.to_owned(),
            expect,
        })
        .await
    }

    pub async fn press_keys(
        &mut self,
        before: &Observation,
        target: Option<u32>,
        keys: &str,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Result<Report, RemoteError> {
        let look = Self::id(before)?;
        let Some(halt) = self.link.count(halt) else {
            return Ok(Self::stopped());
        };
        self.report(Request::Keys {
            halt,
            look,
            target,
            keys: keys.to_owned(),
            expect,
        })
        .await
    }

    pub async fn pointer(
        &mut self,
        before: &Observation,
        gesture: Gesture,
        expect: Option<Expect>,
        halt: Mark,
    ) -> Result<Report, RemoteError> {
        let look = Self::id(before)?;
        let Some(halt) = self.link.count(halt) else {
            return Ok(Self::stopped());
        };
        self.report(Request::Pointer {
            halt,
            look,
            gesture,
            expect,
        })
        .await
    }

    pub async fn wheel_until(
        &mut self,
        before: &Observation,
        at: Target,
        down: bool,
        phrase: &str,
        max: u32,
        halt: Mark,
    ) -> Result<Report, RemoteError> {
        let look = Self::id(before)?;
        let Some(halt) = self.link.count(halt) else {
            return Ok(Self::stopped());
        };
        self.report(Request::WheelUntil {
            halt,
            look,
            at,
            down,
            phrase: phrase.to_owned(),
            max,
        })
        .await
    }

    /// Brings `window` (in the approved app) to the front.
    pub async fn front(&mut self, window: buddy_win::Handle) -> Result<(), RemoteError> {
        match self.ask(&Request::Front { window }).await? {
            Response::Ok => Ok(()),
            Response::Error { message } => Err(RemoteError::Pipe(message)),
            _ => Err(RemoteError::Pipe("unexpected answer".into())),
        }
    }

    pub async fn release_pointer(&mut self) -> Result<(), RemoteError> {
        match self.ask(&Request::ReleasePointer).await? {
            Response::Ok => Ok(()),
            _ => Err(RemoteError::Pipe("unexpected answer".into())),
        }
    }

    /// Ends the task: the copy puts the pointer back and exits; Buddy is a
    /// normal program again. Waits up to 5 s for it to end.
    pub async fn done(mut self) -> Result<(), RemoteError> {
        let _ = send(&mut self.writer, &Request::Done).await;
        let until = Instant::now() + Duration::from_secs(5);
        while !self.child.ended() {
            if Instant::now() > until {
                return Err(RemoteError::Pipe("it did not end".into()));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(())
    }

    /// Whether the copy has ended (done, a limit, or a failure).
    pub fn ended(&mut self) -> bool {
        self.child.ended()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hands::tests::{el, obs};
    use buddy_core::Role;

    #[test]
    fn requests_and_looks_cross_the_pipe_intact() {
        let req = Request::Pointer {
            look: 7,
            gesture: Gesture::click(Target::InElement {
                id: 3,
                x: 10,
                y: 990,
            }),
            expect: Some(Expect::Appears("Saved".into())),
            halt: 3,
        };
        let line = serde_json::to_string(&req).unwrap();
        assert!(!line.contains('\n'));
        let back: Request = serde_json::from_str(&line).unwrap();
        assert_eq!(serde_json::to_string(&back).unwrap(), line);

        let mut look = obs(
            9,
            "Task Manager",
            vec![el(1, Role::TabItem, "Performance", None)],
            &["CPU"],
        );
        look.remote = Some(4);
        let line = serde_json::to_string(&Response::Look {
            look: Box::new(look),
        })
        .unwrap();
        let Response::Look { look } = serde_json::from_str(&line).unwrap() else {
            panic!("a look")
        };
        assert_eq!(look.remote, Some(4));
        assert_eq!(look.elements[0].name, "Performance");
        assert_eq!(look.window.unwrap().title, "Task Manager");
        // The pixels and the snapshot stay on the side that took the look.
        assert_eq!(look.frame.width, 0);
        assert_eq!(look.tree, None);
    }

    #[test]
    fn the_copy_keeps_to_the_administrator_app_the_person_approved() {
        let mut look = obs(9, "Task Manager", vec![], &[]);
        let w = look.window.as_mut().unwrap();
        w.pid = 100;
        w.elevated = Some(true);
        assert_eq!(not_approved(&look, Some(100)), None, "the approved app");
        let e = not_approved(&look, Some(200)).expect("another admin app");
        assert!(e.contains("not the window you approved"), "{e}");
        assert_eq!(not_approved(&look, None), None, "no limit");
        look.window.as_mut().unwrap().elevated = Some(false);
        assert_eq!(not_approved(&look, Some(200)), None, "a normal window");
    }
}
