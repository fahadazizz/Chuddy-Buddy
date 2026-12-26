//! `buddy`: the Buddy desktop assistant. M0: settings, logging, the DPI check
//! and the stop hotkey. M1: `buddy see`, what Buddy sees on screen.
#![forbid(unsafe_code)]

mod accept;
mod bench;
mod bench_checks;
mod brain_probe;
mod helper;
mod logging;
mod memory_cmd;
mod see;
mod talk;
mod task;
mod transcript;
mod voice;
mod voice_task;
mod watch;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, bail};
use buddy_core::config::{DEFAULT_TOML, MicProcessing};
use buddy_core::{Config, ConfigError, StopReason, Supervisor};
use buddy_win::{HotkeyError, HotkeyThread, InstanceError, SingleInstance};
use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "buddy",
    version,
    about = "A voice-first desktop assistant for Windows"
)]
struct Cli {
    /// Settings file [default: %APPDATA%\Buddy\buddy.toml]
    #[arg(long, global = true, value_name = "FILE")]
    config: Option<PathBuf>,
    /// Log folder [default: %LOCALAPPDATA%\Buddy\logs]
    #[arg(long, global = true, value_name = "DIR")]
    log_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Run Buddy (the default).
    Run {
        /// Keep every CPU core busy and run a dummy task, to check that the
        /// stop hotkey still answers quickly under load.
        #[arg(long)]
        simulate_load: bool,
    },
    /// Write a commented buddy.toml with the default settings.
    InitConfig {
        /// Replace an existing file.
        #[arg(long)]
        force: bool,
    },
    /// Check buddy.toml and exit.
    CheckConfig,
    /// Look at the screen once and save what Buddy sees: the screenshot, the
    /// numbered controls and the text it would give a model.
    See {
        /// Folder for screen.png, marks.png, observation.json and elements.txt.
        #[arg(long, value_name = "DIR", default_value = "buddy-see")]
        out: PathBuf,
        /// Seconds to wait first, so you can switch to the window to check.
        #[arg(long, default_value_t = 3.0)]
        delay: f32,
        /// Skip text recognition.
        #[arg(long)]
        no_ocr: bool,
    },
    /// Store, check or remove an API key (kept in Windows Credential Manager).
    Key {
        #[command(subcommand)]
        action: KeyAction,
    },
    /// Voice: check the link to Gemini Live.
    Voice {
        #[command(subcommand)]
        action: VoiceAction,
    },
    /// Do a task on this PC (M4): Buddy works through your apps until the
    /// goal is met, asking first before anything that can't be undone.
    Task {
        #[command(subcommand)]
        action: TaskAction,
    },
    /// What Buddy remembers: see, correct and erase it.
    Memory {
        #[command(subcommand)]
        action: memory_cmd::MemoryAction,
    },
    /// The task brain (M4): measure the free candidates on saved test looks.
    Brain {
        #[command(subcommand)]
        action: BrainAction,
    },
    /// Buddy's copy for administrator windows: Buddy starts it, with the
    /// person's approval, for one task. Not for people to run.
    #[command(hide = true)]
    Hands {
        #[arg(long)]
        pipe: String,
        /// The Buddy that started it; only its pipe is served.
        #[arg(long)]
        parent: u32,
        /// The administrator app (process id) the person approved.
        #[arg(long)]
        only: Option<u32>,
        /// Buddy's stop line: every stop Buddy raises ends the copy's
        /// action too.
        #[arg(long)]
        halt: String,
    },
    /// Tests: Buddy's side of that pipe, with the copy as a normal program;
    /// requests on stdin, answers on stdout.
    #[command(hide = true)]
    HandsRelay,
    /// Try working in the administrator window in front: asks you, then
    /// Windows asks (UAC). With --close, closes it to show it can act there.
    #[command(hide = true)]
    AdminCheck {
        #[arg(long)]
        close: bool,
    },
}

#[derive(Debug, Subcommand)]
enum KeyAction {
    /// Type the key once (hidden); it is stored for this Windows user.
    Set { service: voice::Service },
    /// Say whether a key is stored (never shows it).
    Status { service: voice::Service },
    /// Remove the stored key.
    Delete { service: voice::Service },
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum MicArg {
    Default,
    Communications,
    Speech,
    Unprocessed,
}

#[derive(Debug, Subcommand)]
enum TaskAction {
    /// One goal, typed: e.g. buddy task run "work out 12 times 7 in Calculator".
    Run {
        goal: String,
        /// The brain: live:<model> or an Interactions model ID.
        #[arg(long, default_value = "live:gemini-4-live")]
        brain: String,
        /// Send the numbered screenshot of the window with each step.
        #[arg(long)]
        images: bool,
        /// Answer yes when Buddy asks before an action that can't be undone
        /// (the default is no).
        #[arg(long)]
        yes: bool,
        /// Answers to Buddy's questions, in order.
        #[arg(long = "answer")]
        answers: Vec<String>,
        /// Run without Buddy's memory: nothing recalled, nothing recorded.
        #[arg(long)]
        no_memory: bool,
    },
    /// The M4 benchmark: tasks on test apps and pages, each checked against
    /// truth read apart from Buddy. Opens and closes windows on this PC.
    Bench {
        #[arg(long, default_value = "live:gemini-4-live")]
        brain: String,
        /// Run the held-out tasks (kept apart until the end) instead.
        #[arg(long)]
        held_out: bool,
        /// Only tasks whose id contains this.
        #[arg(long)]
        only: Option<String>,
        #[arg(long)]
        images: bool,
        /// Run the set this many times; the worst run is reported.
        #[arg(long, default_value_t = 1)]
        repeat: u32,
        /// Learn as it goes, in a fresh memory of the bench's own (under
        /// acceptance): each task is recorded and distilled, so repeats
        /// show the learning curve. Without it, no memory is used.
        #[arg(long)]
        learn: bool,
    },
}

#[derive(Debug, Subcommand)]
enum BrainAction {
    /// The same first planning step on each brain, from looks saved off test
    /// apps by the real_apps test; nothing is acted on.
    Probe {
        /// Folder of saved looks (calculator, explorer, winforms).
        #[arg(long, value_name = "DIR", default_value = "target/tmp/real_apps")]
        looks: PathBuf,
        /// Brains to try: an Interactions model ID, or live:<model>.
        #[arg(long, num_args = 1.., default_values_t = ["gemini-3.8-flash".to_string(), "gemini-4-hydrogen".to_string(), "live:gemini-4-live".to_string(), "live-turn:gemini-4-live".to_string()])]
        brains: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
enum VoiceAction {
    /// Connect, set up the model, ask for one spoken word, and report timings.
    Probe {
        /// Also play the reply on the speaker (checked on Windows' output).
        #[arg(long)]
        play: bool,
        /// Also check Gemini with a non-blocking tool, on a second
        /// connection (a probe-only tool; nothing is run).
        #[arg(long)]
        non_blocking: bool,
    },
    /// Check the microphone: stay quiet, then speak; hear back what Buddy heard.
    MicTest,
    /// Talk to Buddy: hold the talk key (Right Ctrl) alone, speak, release.
    Talk {
        /// Microphone processing for this run, instead of buddy.toml's
        /// `mic_processing`.
        #[arg(long, value_enum)]
        mic: Option<MicArg>,
    },
    /// Compare Windows' microphone processing modes on the same speech: all
    /// four record at once while you talk; nothing is sent anywhere.
    MicCompare {
        /// Also send each mode's recording to Gemini and compare what it
        /// understood (4 connections, one per mode).
        #[arg(long)]
        gemini: bool,
    },
    /// Check push-to-talk against Gemini without the key: a question spoken
    /// by Windows' offline voice is sent as one push-to-talk turn (1 connection).
    SpeechCheck {
        /// The question to speak (default: a sum with a one-word answer).
        #[arg(long)]
        question: Option<String>,
        /// Send `buddy voice talk`'s system instruction too.
        #[arg(long)]
        system: bool,
        /// End the turn right after the last word, as a person releasing
        /// the key does, instead of after the voice's trailing silence.
        #[arg(long)]
        trim: bool,
    },
    /// Check that a conversation survives a closed connection: tell Gemini a
    /// word, let the connection close, reconnect and ask for it (2 connections).
    Check,
    /// What Gemini does when a connection drops mid-turn and the session is
    /// resumed: a spoken question cut at three points, nothing re-sent
    /// (6 connections).
    ProbeResume,
    /// How a fresh session takes an earlier conversation: three ways of
    /// giving it, each asked a code word from it (3 connections).
    ProbeHistory,
    /// M3's acceptance runs on real Gemini and this PC's speaker, without a
    /// person: Buddy's microphone is fed with spoken questions, room noise
    /// and its own voice; what it plays is timed on Windows' loopback.
    /// Plays sound. Results go to %LOCALAPPDATA%\Buddy\acceptance.
    Accept {
        #[command(subcommand)]
        run: AcceptRun,
    },
}

#[derive(Debug, Subcommand)]
enum AcceptRun {
    /// Barge-in, spoken stop, false stops, connection cuts (conversation
    /// kept) and answer latency, in one conversation.
    Use {
        /// Barge-ins and spoken stops each (cuts: half as many).
        #[arg(long, default_value_t = 20)]
        trials: u32,
        /// Keep asking ordinary questions until the run has lasted this
        /// long (for the false-stop count).
        #[arg(long, default_value_t = 10)]
        minutes: u64,
        /// Also keep what was played and heard (WAV) and every event, in
        /// %LOCALAPPDATA%\Buddy\acceptance (for finding out why a trial
        /// failed).
        #[arg(long)]
        keep_audio: bool,
        /// Leave out the spoken-stop trials (set aside, 2026-12-24); the
        /// stop word still listens, so false stops are still counted.
        #[arg(long)]
        no_stop_trials: bool,
    },
    /// A quiet connection in both modes: kept open (always) and closed then
    /// resumed (on demand); the conversation must survive (2 connections+).
    Idle {
        #[arg(long, default_value_t = 15)]
        minutes: u64,
    },
}

/// Distinct exit codes so scripts can tell failures apart.
mod exit {
    pub const BAD_CONFIG: u8 = 2;
    pub const NO_DPI: u8 = 3;
    pub const ALREADY_RUNNING: u8 = 4;
    pub const HOTKEY: u8 = 5;
    pub const OTHER: u8 = 1;
}

fn known_folder(var: &str, tail: &[&str]) -> anyhow::Result<PathBuf> {
    let base = std::env::var_os(var).with_context(|| format!("%{var}% is not set"))?;
    Ok(tail.iter().fold(PathBuf::from(base), |p, t| p.join(t)))
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let config_path = match cli
        .config
        .clone()
        .map_or_else(|| known_folder("APPDATA", &["Buddy", "buddy.toml"]), Ok)
    {
        Ok(p) => p,
        Err(e) => return fail(exit::OTHER, &e),
    };
    match cli.command.unwrap_or(Command::Run {
        simulate_load: false,
    }) {
        Command::InitConfig { force } => init_config(&config_path, force),
        Command::CheckConfig => match Config::load(&config_path) {
            Ok(c) => {
                println!(
                    "{} is valid. Stop: {}",
                    config_path.display(),
                    c.hotkeys.stop
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail(exit::BAD_CONFIG, &e),
        },
        Command::See { out, delay, no_ocr } => {
            let delay = std::time::Duration::from_secs_f32(delay.clamp(0.0, 60.0));
            // Private windows stay black in what is saved, so a broken
            // settings file stops here rather than dropping the person's list.
            let private = match Config::load(&config_path) {
                Ok(c) => c.privacy.private,
                Err(ConfigError::NotFound(_)) => Vec::new(),
                Err(e) => return fail(exit::BAD_CONFIG, &e),
            };
            match see::see(&out, delay, !no_ocr, &private) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => fail(exit::OTHER, &format!("{e:#}")),
            }
        }
        Command::Hands {
            pipe,
            parent,
            only,
            halt,
        } => {
            let config = match Config::load(&config_path) {
                Ok(c) => c,
                Err(ConfigError::NotFound(_)) => Config::default(),
                Err(e) => return fail(exit::BAD_CONFIG, &e),
            };
            let log_dir = match cli
                .log_dir
                .map_or_else(|| known_folder("LOCALAPPDATA", &["Buddy", "logs"]), Ok)
            {
                Ok(p) => p,
                Err(e) => return fail(exit::OTHER, &e),
            };
            let _logging = match logging::init(config.log.level, &log_dir, logging::Console::All) {
                Ok(l) => l,
                Err(e) => return fail(exit::OTHER, &format!("{e:#}")),
            };
            helper::run(&pipe, parent, only, &halt, &config.privacy.private)
        }
        Command::HandsRelay => helper::relay(),
        Command::Memory { action } => memory_cmd::run(action),
        Command::Key { action } => match action {
            KeyAction::Set { service } => voice::key_set(service),
            KeyAction::Status { service } => voice::key_status(service),
            KeyAction::Delete { service } => voice::key_delete(service),
        },
        Command::Task {
            action:
                TaskAction::Run {
                    goal,
                    brain,
                    images,
                    yes,
                    answers,
                    no_memory,
                },
        } => {
            let private = match Config::load(&config_path) {
                Ok(c) => c.privacy.private,
                Err(ConfigError::NotFound(_)) => Vec::new(),
                Err(e) => return fail(exit::BAD_CONFIG, &e),
            };
            match known_folder("LOCALAPPDATA", &["Buddy", "usage.json"]) {
                Ok(usage) => task::run(
                    &goal, &brain, images, yes, answers, &private, &usage, no_memory,
                ),
                Err(e) => fail(exit::OTHER, &e),
            }
        }
        Command::Task {
            action:
                TaskAction::Bench {
                    brain,
                    held_out,
                    only,
                    images,
                    repeat,
                    learn,
                },
        } => {
            let private = match Config::load(&config_path) {
                Ok(c) => c.privacy.private,
                Err(ConfigError::NotFound(_)) => Vec::new(),
                Err(e) => return fail(exit::BAD_CONFIG, &e),
            };
            match known_folder("LOCALAPPDATA", &["Buddy", "usage.json"]) {
                Ok(usage) => bench::run(
                    &brain, held_out, only, images, &private, &usage, repeat, learn,
                ),
                Err(e) => fail(exit::OTHER, &e),
            }
        }
        Command::Brain {
            action: BrainAction::Probe { looks, brains },
        } => match known_folder("LOCALAPPDATA", &["Buddy", "usage.json"]) {
            Ok(usage) => brain_probe::probe(&looks, &brains, &usage),
            Err(e) => fail(exit::OTHER, &e),
        },
        Command::Voice { action } => {
            let config = match Config::load(&config_path) {
                Ok(c) => c,
                Err(ConfigError::NotFound(_)) => Config::default(),
                Err(e) => return fail(exit::BAD_CONFIG, &e),
            };
            let log_dir = match cli
                .log_dir
                .map_or_else(|| known_folder("LOCALAPPDATA", &["Buddy", "logs"]), Ok)
            {
                Ok(p) => p,
                Err(e) => return fail(exit::OTHER, &e),
            };
            let _logging =
                match logging::init(config.log.level, &log_dir, logging::Console::Warnings) {
                    Ok(l) => l,
                    Err(e) => return fail(exit::OTHER, &format!("{e:#}")),
                };
            let voice = config.voice;
            match known_folder("LOCALAPPDATA", &["Buddy", "usage.json"]) {
                Ok(usage) => match action {
                    VoiceAction::Probe { play, non_blocking } => {
                        voice::probe(&voice.model, &usage, play, non_blocking)
                    }
                    VoiceAction::ProbeResume => voice::probe_resume(&voice.model, &usage),
                    VoiceAction::ProbeHistory => voice::probe_history(&voice.model, &usage),
                    VoiceAction::Accept { run } => {
                        // Never beside a Buddy in use: both would play, and
                        // a real one would hear the run.
                        let _instance = match SingleInstance::acquire() {
                            Ok(i) => i,
                            Err(InstanceError::AlreadyRunning) => {
                                return fail(
                                    exit::ALREADY_RUNNING,
                                    &"Buddy is running; close it first",
                                );
                            }
                            Err(e) => return fail(exit::OTHER, &e),
                        };
                        match run {
                            AcceptRun::Use {
                                trials,
                                minutes,
                                keep_audio,
                                no_stop_trials,
                            } => accept::live(
                                &voice,
                                &usage,
                                known_folder(
                                    "LOCALAPPDATA",
                                    &["Buddy", "acceptance", "transcripts"],
                                )
                                .ok(),
                                trials,
                                minutes,
                                keep_audio
                                    .then(|| {
                                        known_folder(
                                            "LOCALAPPDATA",
                                            &["Buddy", "acceptance", "audio"],
                                        )
                                        .ok()
                                    })
                                    .flatten(),
                                !no_stop_trials,
                            ),
                            AcceptRun::Idle { minutes } => accept::idle(&voice, &usage, minutes),
                        }
                    }
                    VoiceAction::MicTest => voice::mic_test(),
                    VoiceAction::MicCompare { gemini } => voice::mic_compare(
                        gemini.then_some((voice.model.as_str(), usage.as_path())),
                    ),
                    VoiceAction::SpeechCheck {
                        question,
                        system,
                        trim,
                    } => {
                        voice::speech_check(&voice.model, &usage, question.as_deref(), system, trim)
                    }
                    VoiceAction::Talk { mic } => {
                        let mut voice = voice;
                        if let Some(m) = mic {
                            voice.mic_processing = match m {
                                MicArg::Default => MicProcessing::Default,
                                MicArg::Communications => MicProcessing::Communications,
                                MicArg::Speech => MicProcessing::Speech,
                                MicArg::Unprocessed => MicProcessing::Unprocessed,
                            };
                        }
                        // One Buddy per session: two would both hear the talk key.
                        let _instance = match SingleInstance::acquire() {
                            Ok(i) => i,
                            Err(InstanceError::AlreadyRunning) => {
                                return fail(
                                    exit::ALREADY_RUNNING,
                                    &"Buddy is already running (another window may have it open)",
                                );
                            }
                            Err(e) => return fail(exit::OTHER, &e),
                        };
                        match voice::stored_key() {
                            Some(key) => {
                                talk::talk(&voice, key.expose(), &usage, transcripts(&voice))
                            }
                            None => ExitCode::FAILURE,
                        }
                    }
                    VoiceAction::Check => voice::check(&voice.model, &usage),
                },
                Err(e) => fail(exit::OTHER, &e),
            }
        }
        Command::AdminCheck { close } => helper::admin_check(close),
        Command::Run { simulate_load } => {
            let log_dir = match cli
                .log_dir
                .map_or_else(|| known_folder("LOCALAPPDATA", &["Buddy", "logs"]), Ok)
            {
                Ok(p) => p,
                Err(e) => return fail(exit::OTHER, &e),
            };
            run(&config_path, &log_dir, simulate_load)
        }
    }
}

fn fail(code: u8, e: &dyn std::fmt::Display) -> ExitCode {
    eprintln!("buddy: {e}");
    ExitCode::from(code)
}

fn init_config(path: &Path, force: bool) -> ExitCode {
    let result = (|| -> anyhow::Result<()> {
        if path.exists() && !force {
            bail!(
                "{} already exists (use --force to replace it)",
                path.display()
            );
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        std::fs::write(path, DEFAULT_TOML).with_context(|| format!("writing {}", path.display()))
    })();
    match result {
        Ok(()) => {
            println!("Wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => fail(exit::OTHER, &format!("{e:#}")),
    }
}

fn run(config_path: &Path, log_dir: &Path, simulate_load: bool) -> ExitCode {
    // Settings first: a broken file stops Buddy before it does anything.
    let (config, from_file) = match Config::load(config_path) {
        Ok(c) => (c, true),
        Err(ConfigError::NotFound(_)) => (Config::default(), false),
        Err(e) => return fail(exit::BAD_CONFIG, &e),
    };
    let logging = match logging::init(config.log.level, log_dir, logging::Console::All) {
        Ok(l) => l,
        Err(e) => return fail(exit::OTHER, &format!("{e:#}")),
    };
    tracing::info!(version = env!("CARGO_PKG_VERSION"), logs = %log_dir.display(), "Buddy starting");
    if from_file {
        tracing::info!("settings: {}", config_path.display());
    } else {
        tracing::info!(
            "no {}; using defaults (run `buddy init-config` to create it)",
            config_path.display()
        );
    }

    if !buddy_win::per_monitor_v2() {
        tracing::error!("Per-Monitor-V2 DPI awareness is not active; the manifest is missing");
        return ExitCode::from(exit::NO_DPI);
    }
    tracing::info!("DPI awareness: Per-Monitor-V2");

    let _instance = match SingleInstance::acquire() {
        Ok(i) => i,
        Err(InstanceError::AlreadyRunning) => {
            tracing::error!("Buddy is already running");
            return ExitCode::from(exit::ALREADY_RUNNING);
        }
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::from(exit::OTHER);
        }
    };

    let supervisor = Arc::new(Supervisor::new());
    // Every stop ends what the hands are doing, here and in an administrator
    // copy, releasing whatever they hold.
    supervisor.on_stop("hands", |_| buddy_win::halt::raise());
    let sup = supervisor.clone();
    let hotkey = match HotkeyThread::spawn(config.hotkeys.stop, move |press| {
        // Cancel first; everything else is reporting.
        let stop = sup.stop(StopReason::Hotkey);
        tracing::info!(
            generation = stop.generation,
            queued_ms = press.queued.as_millis(),
            cancel_us = stop.at.duration_since(press.received).as_micros(),
            listeners_us = stop.took.as_micros(),
            "stop"
        );
    }) {
        Ok(h) => h,
        Err(e @ HotkeyError::Taken(_)) => {
            tracing::error!("{e} (edit [hotkeys] stop in {})", config_path.display());
            return ExitCode::from(exit::HOTKEY);
        }
        Err(e) => {
            tracing::error!("{e}");
            return ExitCode::from(exit::HOTKEY);
        }
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            tracing::error!("can't start the async runtime: {e}");
            return ExitCode::from(exit::OTHER);
        }
    };
    let burning = Arc::new(AtomicBool::new(false));
    let burners = if simulate_load {
        burn_all_cores(&burning)
    } else {
        Vec::new()
    };

    runtime.block_on(async {
        if simulate_load {
            tokio::spawn(dummy_task(supervisor.clone()));
        }
        let voice = start_voice(&config, &supervisor);
        // Our own settings folder. With it in place, a buddy.toml created
        // later (e.g. by `buddy init-config`) is picked up without a restart.
        if let Some(dir) = config_path.parent()
            && let Err(e) = std::fs::create_dir_all(dir)
        {
            tracing::warn!("can't create {}: {e}", dir.display());
        }
        let _watcher = match watch::watch(config_path) {
            Ok((watcher, mut changes)) => {
                let path = config_path.to_owned();
                let mut current = config;
                tokio::spawn(async move {
                    while let Some(next) = watch::next_valid(&path, &mut changes).await {
                        current = apply(&current, next, &hotkey, &logging);
                    }
                    drop((hotkey, logging));
                });
                Some(watcher)
            }
            Err(e) => {
                tracing::info!("not watching settings ({e}); changes need a restart");
                // Keep the hotkey alive for the whole run.
                tokio::spawn(async move {
                    std::future::pending::<()>().await;
                    drop((hotkey, logging));
                });
                None
            }
        };
        tracing::info!("ready. Press Ctrl+C in this window to quit");
        let why = shutdown_signal().await;
        tracing::info!("{why}; stopping");
        supervisor.stop(StopReason::Shutdown);
        if let Some(v) = voice {
            v.quit().await;
        }
        tracing::info!("Buddy stopped");
    });
    burning.store(true, Ordering::Relaxed);
    for b in burners {
        let _ = b.join();
    }
    // Dropping the runtime ends the watcher task, which releases the hotkey.
    runtime.shutdown_timeout(std::time::Duration::from_secs(2));
    ExitCode::SUCCESS
}

/// Where transcripts go, if they are on (and the folder can be named).
fn transcripts(voice: &buddy_core::config::Voice) -> Option<PathBuf> {
    if !voice.transcripts {
        return None;
    }
    known_folder("LOCALAPPDATA", &["Buddy", "transcripts"])
        .inspect_err(|e| tracing::warn!("no transcript: {e}"))
        .ok()
}

/// Buddy's voice, if it can have one; otherwise says why it runs without.
fn start_voice(config: &Config, supervisor: &Arc<Supervisor>) -> Option<talk::Running> {
    if !config.voice.enabled {
        tracing::info!("voice is off ([voice] enabled = false); the stop key still works");
        return None;
    }
    let key = match buddy_win::secret::load("gemini") {
        Ok(Some(k)) => k,
        Ok(None) => {
            tracing::warn!(
                "no voice: no Gemini key is stored. Add one with `buddy key set gemini`, then restart Buddy"
            );
            return None;
        }
        Err(e) => {
            tracing::error!("no voice: can't read the Gemini key: {e}");
            return None;
        }
    };
    let usage = match known_folder("LOCALAPPDATA", &["Buddy", "usage.json"]) {
        Ok(p) => p,
        Err(e) => {
            tracing::error!("no voice: {e}");
            return None;
        }
    };
    match talk::start(
        &config.voice,
        key.expose(),
        &usage,
        transcripts(&config.voice),
        Some(supervisor.clone()),
        talk::Ears::Real,
        None,
        Some(voice_task::TaskSetup {
            model: config.voice.model.clone(),
            key: key.expose().to_owned(),
            usage_file: usage.clone(),
            private: config.privacy.private.clone(),
        }),
    ) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::error!("no voice: {e}");
            None
        }
    }
}

/// Resolves when Buddy should exit: Ctrl+C or Ctrl+Break in the console, the
/// console window closing, the user signing out, or Windows shutting down.
/// Windows allows only a few seconds after the last three, so stop is immediate.
async fn shutdown_signal() -> &'static str {
    use tokio::signal::windows;
    let (Ok(mut brk), Ok(mut close), Ok(mut logoff), Ok(mut shutdown)) = (
        windows::ctrl_break(),
        windows::ctrl_close(),
        windows::ctrl_logoff(),
        windows::ctrl_shutdown(),
    ) else {
        tracing::warn!("only Ctrl+C will stop Buddy cleanly");
        let _ = tokio::signal::ctrl_c().await;
        return "Ctrl+C";
    };
    tokio::select! {
        _ = tokio::signal::ctrl_c() => "Ctrl+C",
        _ = brk.recv() => "Ctrl+Break",
        _ = close.recv() => "console closed",
        _ = logoff.recv() => "signing out",
        _ = shutdown.recv() => "Windows is shutting down",
    }
}

/// Applies what changed and returns the settings actually in force: a shortcut
/// Windows refused is not recorded as active.
fn apply(
    current: &Config,
    next: Config,
    hotkey: &HotkeyThread,
    logging: &logging::Logging,
) -> Config {
    if next == *current {
        return next;
    }
    let mut applied = next;
    if applied.hotkeys.stop != current.hotkeys.stop
        && let Err(e) = hotkey.rebind(applied.hotkeys.stop)
    {
        tracing::error!("{e}; the stop shortcut stays {}", current.hotkeys.stop);
        applied.hotkeys.stop = current.hotkeys.stop;
    }
    if applied.log.level != current.log.level {
        logging.set_level(applied.log.level);
        tracing::info!(level = applied.log.level.as_str(), "log level changed");
    }
    if applied.voice != current.voice {
        tracing::warn!("[voice] changes take effect when Buddy starts again");
    }
    tracing::info!("settings reloaded");
    applied
}

fn burn_all_cores(stop: &Arc<AtomicBool>) -> Vec<std::thread::JoinHandle<()>> {
    let n = std::thread::available_parallelism().map_or(4, |n| n.get());
    tracing::warn!(threads = n, "simulating full CPU load");
    (0..n)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                }
            })
        })
        .collect()
}

/// Stands in for real work until M2: waits to be stopped, reports how long the
/// stop took to reach it, then starts again.
async fn dummy_task(sup: Arc<Supervisor>) {
    loop {
        let token = sup.token();
        tracing::info!("dummy task running; press the stop hotkey");
        token.cancelled().await;
        if let Some(stop) = sup.last_stop().filter(|s| s.reason == StopReason::Hotkey) {
            tracing::info!(
                reached_us = stop.at.elapsed().as_micros(),
                "dummy task stopped"
            );
        } else {
            return;
        }
    }
}
