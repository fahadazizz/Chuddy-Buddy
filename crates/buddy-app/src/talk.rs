//! `buddy voice talk`: a spoken conversation with Gemini, push-to-talk.
//!
//! The microphone stays open the whole time (a new stream is silent for its
//! first 0.7 s, measured), and the talk key decides what is sent: while the
//! key is held, and from 150 ms before it went down, since the person starts
//! speaking as they press. Pressing the key while Buddy speaks stops it at
//! once and drops the rest of that reply. Nothing is sent while the key is up.

use std::collections::VecDeque;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use buddy_core::config::{Connection, MicProcessing, TalkKey, Voice};
use buddy_voice::{Event, Mode, Session, SessionConfig};
use buddy_win::audio::signal::{self, tone};
use buddy_win::audio::{Mic, MicConfig, MicFrame, Processing, Speaker, SpeakerConfig};
use buddy_win::talk::{TalkConfig, TalkEvent, TalkKeyThread};
use tokio::sync::mpsc;

/// Audio kept from before the key went down.
const PREROLL: Duration = Duration::from_millis(150);

pub const SYSTEM: &str = "You are Buddy, a voice assistant on the person's Windows PC. \
Answer by speaking, briefly and plainly. You cannot see or operate the computer yet; \
if asked to, say so in one sentence.";

enum Input {
    Frame(MicFrame),
    Talk(TalkEvent),
}

fn bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A short soft cue: rising when listening starts, falling when it ends.
fn cue(speaker: &Speaker, rising: bool) {
    let (a, b) = if rising {
        (660.0, 880.0)
    } else {
        (880.0, 660.0)
    };
    let mut s = tone(24_000, a, 0.04, 0.04);
    s.extend(tone(24_000, b, 0.04, 0.04));
    speaker.play(&s);
}

#[derive(Default)]
struct Stats {
    turns: u32,
    answered: u32,
    interrupted: u32,
    unanswered: u32,
    shortcuts: u32,
    latencies: Vec<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Outcome {
    Answered,
    /// The person spoke over the answer.
    Interrupted,
    /// The person pressed again (or quit) before any answer came.
    NoAnswer,
    /// Buddy was quit while answering.
    Quit,
    Shortcut,
}

/// One push-to-talk turn, measured.
struct Turn {
    n: u32,
    pressed: Instant,
    released: Option<Instant>,
    /// When `activityEnd` was handed to the session.
    end_sent: Option<Instant>,
    connected: Option<Instant>,
    first_audio: Option<Instant>,
    frames: u32,
    /// Frames of digital silence (Windows' processing gating the sound off).
    silent: u32,
    /// The first frame with any sound, after the press.
    first_sound: Option<Instant>,
    peak: f64,
    heard: String,
    said: String,
    notes: Vec<&'static str>,
}

fn ms(from: Instant, to: Instant) -> i64 {
    if to >= from {
        to.duration_since(from).as_millis() as i64
    } else {
        -(from.duration_since(to).as_millis() as i64)
    }
}

impl Turn {
    fn new(n: u32, pressed: Instant) -> Self {
        Self {
            n,
            pressed,
            released: None,
            end_sent: None,
            connected: None,
            first_audio: None,
            frames: 0,
            silent: 0,
            first_sound: None,
            peak: f64::NEG_INFINITY,
            heard: String::new(),
            said: String::new(),
            notes: Vec::new(),
        }
    }

    fn frame(&mut self, f: &MicFrame) {
        self.frames += 1;
        if signal::is_digital_silence(&f.pcm) {
            self.silent += 1;
        } else if self.first_sound.is_none() {
            self.first_sound = Some(f.captured_at);
        }
        self.peak = self.peak.max(signal::dbfs(signal::rms(&f.pcm)));
    }

    /// Prints the turn and its measurements, and counts it.
    fn finish(self, outcome: Outcome, stats: &mut Stats) {
        if !self.heard.trim().is_empty() {
            println!("You:   {}", self.heard.trim());
        }
        if !self.said.trim().is_empty() {
            println!("Buddy: {}", self.said.trim());
        }
        let mut m = vec![format!("{:.1} s sent", f64::from(self.frames) * 0.02)];
        if self.silent > 0 {
            m.push(format!(
                "{}% digital silence",
                100 * self.silent / self.frames.max(1)
            ));
        }
        match self.first_sound {
            Some(t) => m.push(format!("sound from {} ms after press", ms(self.pressed, t))),
            None => m.push("no sound at all".into()),
        }
        if self.peak.is_finite() {
            m.push(format!("loudest {:.0} dBFS", self.peak));
        }
        if let Some(c) = self.connected {
            m.push(format!("connected {} ms after press", ms(self.pressed, c)));
        }
        let latency = self.released.zip(self.first_audio).map(|(r, a)| ms(r, a));
        match (outcome, latency) {
            (Outcome::Answered | Outcome::Interrupted | Outcome::Quit, Some(l)) => {
                let sent = self.released.zip(self.end_sent).map(|(r, e)| ms(r, e));
                m.push(match sent {
                    Some(s) => format!("answer began {l} ms after release (end sent at {s} ms)"),
                    None => format!("answer began {l} ms after release"),
                });
                stats.latencies.push(l as f64);
            }
            (Outcome::Answered, None) => m.push("answered without sound".into()),
            _ => {}
        }
        let what = match outcome {
            Outcome::Answered => {
                stats.answered += 1;
                "answered"
            }
            Outcome::Interrupted => {
                stats.interrupted += 1;
                "you spoke over the answer"
            }
            Outcome::Quit => {
                stats.answered += 1;
                "quit during the answer"
            }
            Outcome::NoAnswer => {
                stats.unanswered += 1;
                "NO ANSWER"
            }
            Outcome::Shortcut => {
                stats.shortcuts += 1;
                "a shortcut: dropped"
            }
        };
        let notes = self.notes.join("; ");
        println!(
            "  [turn {}: {what}; {}{}{notes}]",
            self.n,
            m.join(", "),
            if notes.is_empty() { "" } else { "; " }
        );
        tracing::info!(
            turn = self.n,
            outcome = ?outcome,
            measurements = %m.join(", "),
            "turn"
        );
    }
}

pub fn talk(voice: &Voice, key: &str, usage_file: &Path) -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    rt.block_on(run(voice, key, usage_file))
}

async fn run(voice: &Voice, key: &str, usage_file: &Path) -> ExitCode {
    let (tx, mut rx) = mpsc::unbounded_channel::<Input>();
    let frames = tx.clone();
    let mic_cfg = MicConfig {
        processing: match voice.mic_processing {
            MicProcessing::Default => Processing::Default,
            MicProcessing::Communications => Processing::Communications,
            MicProcessing::Speech => Processing::Speech,
            MicProcessing::Unprocessed => Processing::Unprocessed,
        },
        ..MicConfig::default()
    };
    let mic = match Mic::start(mic_cfg, move |f| {
        let _ = frames.send(Input::Frame(f));
    }) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("buddy: microphone: {e}");
            return ExitCode::FAILURE;
        }
    };
    let speaker = match Speaker::start(SpeakerConfig::default()) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("buddy: speaker: {e}");
            return ExitCode::FAILURE;
        }
    };
    let talk_cfg = TalkConfig {
        key: match voice.talk_key {
            TalkKey::RightCtrl => buddy_win::talk::TalkKey::RightCtrl,
            TalkKey::RightShift => buddy_win::talk::TalkKey::RightShift,
        },
        hold: Duration::from_millis(u64::from(voice.talk_hold_ms)),
        ..TalkConfig::default()
    };
    let keys = tx.clone();
    let _talk = match TalkKeyThread::start(talk_cfg, move |e| {
        let _ = keys.send(Input::Talk(e));
    }) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("buddy: talk key: {e}");
            return ExitCode::FAILURE;
        }
    };
    drop(tx);

    let mode = match voice.connection {
        Connection::OnDemand => Mode::OnDemand {
            keep_open: Duration::from_secs(u64::from(voice.keep_open_seconds)),
        },
        Connection::Always => Mode::Always,
    };
    let mut cfg = SessionConfig::new(&voice.model, key, mode);
    cfg.system_instruction = Some(SYSTEM.into());
    cfg.push_to_talk = true;
    cfg.usage_file = Some(usage_file.to_owned());
    let mut session = Session::start(cfg);

    let key_name = match voice.talk_key {
        TalkKey::RightCtrl => "Right Ctrl",
        TalkKey::RightShift => "Right Shift",
    };
    println!(
        "Buddy is listening for {key_name}: hold it alone and speak, release to send. \
         Ctrl+C quits.\n  microphone: {} ({:?} processing; echo cancellation {})\n  speaker:    {}\n  model:      {} ({:?})",
        mic.info().device.name,
        voice.mic_processing,
        if mic.info().echo.on {
            "on"
        } else if mic.info().echo.offered {
            "offered, off"
        } else {
            "not offered"
        },
        speaker.info().device.name,
        voice.model,
        voice.connection
    );

    let mut preroll: VecDeque<MicFrame> = VecDeque::new();
    let mut talking = false;
    // Set on release: frames captured before this still belong to the turn.
    let mut ending: Option<Instant> = None;
    // ...and the turn ends by this time even if the mic stalls.
    let mut ending_by: Option<tokio::time::Instant> = None;
    // The turn being spoken or answered; finished turns are reported.
    let mut turn: Option<Turn> = None;
    // Reply audio of an abandoned turn (barge-in, shortcut) is dropped until
    // Gemini closes that turn.
    let mut discard = false;
    let mut replying = false;
    let mut stats = Stats::default();
    let ctrl_c = tokio::signal::ctrl_c();
    tokio::pin!(ctrl_c);

    loop {
        tokio::select! {
            _ = &mut ctrl_c => {
                tracing::info!("Ctrl+C; stopping");
                break;
            }
            () = async { tokio::time::sleep_until(ending_by.unwrap()).await }, if ending_by.is_some() => {
                session.activity_end();
                if let Some(t) = turn.as_mut() {
                    t.end_sent = Some(Instant::now());
                    t.notes.push("the microphone stalled at the end");
                }
                ending = None;
                ending_by = None;
                talking = false;
                cue(&speaker, false);
            }
            input = rx.recv() => {
                let Some(input) = input else { break };
                match input {
                    Input::Frame(f) => {
                        if let Some(end) = ending && f.captured_at >= end {
                            session.activity_end();
                            if let Some(t) = turn.as_mut() {
                                t.end_sent = Some(Instant::now());
                            }
                            ending = None;
                            ending_by = None;
                            talking = false;
                            cue(&speaker, false);
                        }
                        if talking {
                            if let Some(t) = turn.as_mut() {
                                t.frame(&f);
                            }
                            session.audio(bytes(&f.pcm));
                        } else {
                            preroll.push_back(f);
                            // Enough for the longest hold (1 s) plus PREROLL.
                            while preroll.len() > 64 {
                                preroll.pop_front();
                            }
                        }
                    }
                    Input::Talk(TalkEvent::Start { pressed_at }) => {
                        if ending.take().is_some() {
                            // The last turn's end is still waiting for its frames.
                            session.activity_end();
                            ending_by = None;
                        }
                        let barge_in = replying || !speaker.pending().is_zero();
                        if barge_in {
                            speaker.flush();
                        }
                        if let Some(old) = turn.take() {
                            let why = if replying { Outcome::Interrupted } else { Outcome::NoAnswer };
                            old.finish(why, &mut stats);
                            // The rest of the answer being spoken is not wanted.
                            // Gemini closes that answer (interrupted) once it
                            // hears the new turn start.
                            discard = replying;
                        }
                        cue(&speaker, true);
                        session.activity_start();
                        stats.turns += 1;
                        let mut t = Turn::new(stats.turns, pressed_at);
                        let from = pressed_at.checked_sub(PREROLL).unwrap_or(pressed_at);
                        for f in preroll.drain(..).filter(|f| f.captured_at >= from) {
                            t.frame(&f);
                            session.audio(bytes(&f.pcm));
                        }
                        turn = Some(t);
                        talking = true;
                        println!("● listening… (turn {})", stats.turns);
                    }
                    Input::Talk(TalkEvent::End { released_at: at }) => {
                        // Keep sending what was captured up to the release.
                        ending = Some(at);
                        ending_by = Some(tokio::time::Instant::now() + Duration::from_millis(200));
                        if let Some(t) = turn.as_mut() {
                            t.released = Some(at);
                            if discard {
                                // Gemini never closed the answer that was
                                // spoken over: stop dropping, or this turn's
                                // own answer would be lost.
                                discard = false;
                                t.notes.push("the answer spoken over was never closed");
                            }
                        }
                    }
                    Input::Talk(TalkEvent::Cancel) => {
                        if talking || ending.is_some() {
                            session.activity_end();
                            talking = false;
                            ending = None;
                            ending_by = None;
                            if let Some(t) = turn.take() {
                                t.finish(Outcome::Shortcut, &mut stats);
                            }
                            discard = true;
                        }
                    }
                }
            }
            event = session.next_event() => {
                let Some(event) = event else { break };
                match event {
                    Event::Audio(pcm) => {
                        replying = true;
                        if !discard {
                            if let Some(t) = turn.as_mut()
                                && t.first_audio.is_none()
                            {
                                t.first_audio = Some(Instant::now());
                            }
                            speaker.play_bytes(&pcm);
                        }
                    }
                    Event::Heard(text) => {
                        // What the person says is always the current turn.
                        if let Some(t) = turn.as_mut() {
                            t.heard.push_str(&text);
                        }
                    }
                    Event::Said(text) => {
                        if !discard && let Some(t) = turn.as_mut() {
                            t.said.push_str(&text);
                        }
                    }
                    Event::TurnComplete | Event::Interrupted => {
                        replying = false;
                        if discard {
                            // That was the abandoned turn closing.
                            discard = false;
                        } else if !talking
                            && let Some(t) = turn.take()
                        {
                            t.finish(Outcome::Answered, &mut stats);
                        }
                    }
                    Event::TurnLost => {
                        speaker.flush();
                        if let Some(t) = turn.as_mut() {
                            t.said.clear();
                            t.first_audio = None;
                            t.notes.push("connection dropped mid-answer; asked again");
                        }
                    }
                    Event::Connected { connection, resumed } => {
                        tracing::info!(connection, resumed, "connected");
                        if let Some(t) = turn.as_mut() {
                            t.connected = Some(Instant::now());
                        }
                    }
                    Event::Reconnecting { attempt, why, .. } => {
                        println!("  (reconnecting, attempt {attempt}: {why})");
                    }
                    Event::ContextLost => println!("  (Gemini lost the conversation; starting fresh)"),
                    Event::Lost(why) => println!("  (can't reach Gemini: {why})"),
                    Event::DroppedAudio(d) => tracing::warn!(?d, "microphone audio dropped"),
                    Event::Usage { total_tokens } => tracing::debug!(total_tokens, "usage"),
                    _ => {}
                }
            }
        }
    }
    if let Some(t) = turn.take() {
        let why = if t.first_audio.is_some() {
            Outcome::Quit
        } else {
            Outcome::NoAnswer
        };
        t.finish(why, &mut stats);
    }
    session.close().await;
    let mut l = stats.latencies.clone();
    l.sort_by(f64::total_cmp);
    let (sp, mc) = (speaker.stats(), mic.stats());
    println!(
        "Bye. {} turns: {} answered, {} interrupted, {} unanswered, {} shortcuts.",
        stats.turns, stats.answered, stats.interrupted, stats.unanswered, stats.shortcuts
    );
    if !l.is_empty() {
        println!(
            "  answer began {:.0} ms (median) after release, {:.0}..{:.0} ms",
            l[l.len() / 2],
            l[0],
            l[l.len() - 1]
        );
    }
    println!(
        "  speaker: {} stutters, {} flushes; mic: {} frames, {:.0}% digital silence, {} gaps, {} reopened",
        sp.stutters,
        sp.flushes,
        mc.frames,
        100.0 * mc.zero_frames as f64 / mc.frames.max(1) as f64,
        mc.gaps,
        mc.reopened
    );
    ExitCode::SUCCESS
}
