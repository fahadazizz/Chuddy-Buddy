//! Buddy's voice on this PC: the microphone, the speaker and the talk key
//! around the voice agent (buddy-voice agent.rs), which owns the turns. Used
//! by `buddy run` and, on its own, by `buddy voice talk`.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_core::config::{Connection, MicProcessing, TalkKey, Voice};
use buddy_core::supervisor::{StopReason, Supervisor};
use buddy_voice::agent::{
    self, AgentConfig, Frame, Input, Note, Out, Outcome, StopHeard, StopWordVerdict, Talk,
    TurnRecord,
};
use buddy_voice::tools::{Tool, Tools};

use crate::transcript::Transcript;
use buddy_voice::{Mode, Session, SessionConfig};
use buddy_win::audio::signal::tone;
use buddy_win::audio::{Mic, MicConfig, Processing, Speaker, SpeakerConfig};
use buddy_win::stopword::{StopWord, StopWordConfig};
use buddy_win::talk::{TalkConfig, TalkEvent, TalkKeyThread};
use tokio::sync::mpsc;

pub const SYSTEM: &str = "You are Buddy, a voice assistant on the person's Windows PC. \
Answer by speaking, briefly and plainly. You cannot see or operate the computer yet; \
if asked to, say so in one sentence.";

/// The conversation's instructions when Buddy can do tasks on the PC.
pub const SYSTEM_WITH_HANDS: &str = "You are Buddy, a voice assistant on the person's Windows PC. \
Answer by speaking, briefly and plainly. You can do things on the PC with do_task: when the \
person asks for something done on the computer (open, click, type, fill in, find on screen), \
say in a few words that you're on it and call do_task with their whole request. Never claim \
a task is done, or describe its result, before do_task's answer says so; then tell them its \
\"say\" in a sentence. When a task's answer has ask_the_person, ask exactly that, wait for \
their reply, and call answer_task with their exact words; never answer it yourself. Only one \
task runs at a time.";

/// The speaker as the agent's voice.
struct Voiced(Speaker);

impl Out for Voiced {
    fn play(&self, pcm24: &[u8]) {
        self.0.play_bytes(pcm24);
    }
    fn cue(&self, rising: bool) {
        let (a, b) = if rising {
            (660.0, 880.0)
        } else {
            (880.0, 660.0)
        };
        let mut s = tone(24_000, a, 0.04, 0.04);
        s.extend(tone(24_000, b, 0.04, 0.04));
        self.0.play(&s);
    }
    fn flush(&self) {
        self.0.flush();
    }
    fn pending(&self) -> Duration {
        self.0.pending()
    }
}

#[derive(Default)]
struct Stats {
    turns: u32,
    answered: u32,
    interrupted: u32,
    stopped: u32,
    unanswered: u32,
    shortcuts: u32,
    unreachable: u32,
    timed_out: u32,
    latencies: Vec<f64>,
}

/// Prints a finished turn, logs it, and counts it.
fn report(t: &TurnRecord, stats: &mut Stats) {
    if !t.heard.is_empty() {
        println!("You:   {}", t.heard);
    }
    if !t.said.is_empty() {
        println!("Buddy: {}", t.said);
    }
    let mut m = vec![format!("{:.1} s sent", t.sent_s)];
    if t.silent_share > 0.0 {
        m.push(format!("{:.0}% digital silence", 100.0 * t.silent_share));
    }
    match t.first_sound_ms {
        Some(ms) => m.push(format!("sound from {ms} ms after press")),
        None => m.push("no sound at all".into()),
    }
    if let Some(p) = t.peak_dbfs {
        m.push(format!("loudest {p:.0} dBFS"));
    }
    if let Some(c) = t.connected_ms {
        m.push(format!("connected {c} ms after press"));
    }
    if let Some(l) = t.answer_ms {
        m.push(match t.end_sent_ms {
            Some(s) => format!("answer began {l} ms after release (end sent at {s} ms)"),
            None => format!("answer began {l} ms after release"),
        });
        if let Some(tail) = t.tail_ms {
            m.push(format!(
                "you were still speaking at the release: {tail} ms more sent"
            ));
        }
        if matches!(
            t.outcome,
            Outcome::Answered | Outcome::Interrupted | Outcome::Quit
        ) {
            stats.latencies.push(l as f64);
        }
    } else if t.outcome == Outcome::Answered {
        m.push("answered without sound".into());
    }
    stats.turns += 1;
    let what = match t.outcome {
        Outcome::Answered | Outcome::Quit => {
            stats.answered += 1;
            if t.outcome == Outcome::Quit {
                "quit during the answer"
            } else {
                "answered"
            }
        }
        Outcome::Interrupted => {
            stats.interrupted += 1;
            "you spoke over the answer"
        }
        Outcome::Stopped => {
            stats.stopped += 1;
            "stopped"
        }
        Outcome::NoAnswer => {
            stats.unanswered += 1;
            "NO ANSWER"
        }
        Outcome::Shortcut => {
            stats.shortcuts += 1;
            "a shortcut: dropped"
        }
        Outcome::Unreachable => {
            stats.unreachable += 1;
            "COULDN'T REACH GEMINI"
        }
        Outcome::TimedOut => {
            stats.timed_out += 1;
            "GEMINI DIDN'T ANSWER"
        }
    };
    let notes = t.notes.join("; ");
    println!(
        "  [turn {}{}: {what}; {}{}{notes}]",
        t.n,
        if t.follow_up { " (Buddy, unasked)" } else { "" },
        m.join(", "),
        if notes.is_empty() { "" } else { "; " }
    );
    tracing::info!(
        target: "buddy::voice",
        turn = t.n,
        outcome = ?t.outcome,
        measurements = %m.join(", "),
        "turn"
    );
}

/// What Buddy says when Gemini can't be reached.
pub const UNREACHABLE: &str = "Sorry, I can't reach Gemini right now.";
/// What Buddy says when Gemini, connected, gives no answer in time.
pub const NO_ANSWER: &str = "Sorry, Gemini didn't answer. Please ask again.";

/// `text`, spoken by Windows' offline voice as 24 kHz PCM bytes for the
/// speaker; `None` (said why in the log) if that voice is unavailable.
fn offline_line(text: &str) -> Option<Arc<[u8]>> {
    match buddy_win::audio::synthesize(text) {
        Ok(s) => {
            let pcm = buddy_core::resample::resample(&s.pcm, s.rate, 24_000);
            tracing::info!(
                target: "buddy::voice",
                voice = %s.voice,
                rate = s.rate,
                secs = pcm.len() as f64 / 24_000.0,
                text,
                "offline line ready"
            );
            Some(pcm.iter().flat_map(|x| x.to_le_bytes()).collect())
        }
        Err(e) => {
            tracing::warn!(target: "buddy::voice", "no offline voice ({e}): {text:?} is only printed");
            None
        }
    }
}

/// The tools Buddy offers Gemini. `stop` is the one stop. M4 adds the
/// tools that see and operate the PC here.
pub fn tools(
    stop: impl Fn() + Send + Sync + 'static,
    tasks: Option<crate::voice_task::TaskSetup>,
) -> Tools {
    let get_time = Tool::new(
        "get_time",
        "The current local date, time and time zone on the person's PC. Call it whenever \
         the answer depends on today's date or the time.",
        None,
        Duration::from_secs(2),
        |_, _| async {
            let (now, zone) = buddy_win::clock::now();
            Ok(serde_json::json!({
                "local_time": now.rfc3339(),
                "said": now.spoken(),
                "time_zone": zone,
            }))
        },
    );
    let mut all = vec![agent::stop_tool(stop), get_time];
    if let Some(t) = tasks {
        all.extend(crate::voice_task::tools(t));
    }
    Tools::new(all).expect("Buddy's tools have distinct names")
}

/// Buddy's voice, running. Dropping it without [`Running::quit`] cuts it off.
pub struct Running {
    tx: mpsc::UnboundedSender<Input>,
    task: tokio::task::JoinHandle<()>,
    stats: Arc<Mutex<Stats>>,
    /// None when fed (`Ears::Fed`).
    mic: Option<Mic>,
    feed: Feed,
    out: Arc<Voiced>,
    _talk: Option<TalkKeyThread>,
    /// Ended after the microphone (which feeds it).
    _stop_word: Option<Arc<StopWord>>,
    /// Closed (all lines written) once the agent has ended.
    _transcript: Option<Arc<Transcript>>,
}

/// Where the voice hears from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ears {
    /// The microphone and the talk key: real use.
    Real,
    /// Fed through [`Running::feed`] (frames and key events): the
    /// acceptance runs. Everything else is as in real use.
    Fed,
}

/// What reaches Buddy's ears: microphone frames go to the agent and the
/// stop word alike, and talk-key events to the agent. The microphone uses
/// it too, so a fed run takes the same path.
#[derive(Clone)]
pub struct Feed {
    tx: mpsc::UnboundedSender<Input>,
    stop_word: Option<Arc<StopWord>>,
}

impl Feed {
    pub fn frame(&self, pcm: Vec<i16>, captured_at: Instant) {
        if let Some(sw) = &self.stop_word {
            sw.feed(&pcm, captured_at);
        }
        let _ = self.tx.send(Input::Frame(Frame { pcm, captured_at }));
    }

    pub fn talk(&self, t: Talk) {
        let _ = self.tx.send(Input::Talk(t));
    }

    /// Cuts the connection as a network failure would (acceptance runs).
    pub fn cut(&self) {
        let _ = self.tx.send(Input::Cut);
    }
}

/// The offline stop word, if it is on and Windows can do it; what it hears
/// goes to the agent to be judged. Its absence is said, not fatal.
fn stop_word(voice: &Voice, tx: &mpsc::UnboundedSender<Input>) -> Option<Arc<StopWord>> {
    if !voice.stop_word {
        tracing::info!(target: "buddy::voice", "stop word off ([voice] stop_word = false)");
        return None;
    }
    let to_agent = tx.clone();
    let cfg = StopWordConfig {
        phrases: voice.stop_phrases.clone(),
        ..StopWordConfig::default()
    };
    let started = StopWord::start(cfg, move |h| {
        // Everything it heard, for judging it later on real use.
        tracing::debug!(
            target: "buddy::stopword",
            text = %h.text,
            stop = h.stop,
            rejected = h.rejected,
            confidence = h.confidence,
            score = h.engine_score,
            after_ms = h.spoken.map(|(_, e)| h.recognized_at.saturating_duration_since(e).as_millis()),
            "heard"
        );
        if h.stop {
            let at = h.recognized_at;
            let _ = to_agent.send(Input::StopWord(StopHeard {
                text: h.text,
                spoken: h.spoken.unwrap_or((at, at)),
            }));
        }
    });
    match started {
        Ok(sw) => {
            tracing::info!(target: "buddy::voice", engine = %sw.info().engine, "stop word on");
            Some(Arc::new(sw))
        }
        Err(e) => {
            println!("  (no spoken stop word: {e}; the stop key still works)");
            tracing::warn!(target: "buddy::voice", "no stop word: {e}");
            None
        }
    }
}

/// Starts the voice: microphone, speaker, talk key, stop word and the
/// agent, on the current tokio runtime. With `supervisor`, every stop
/// silences Buddy and drops the answer under way, and the spoken stop word
/// stops through it (everything Buddy is doing); without, it silences the
/// voice. Err: why there is no voice.
#[allow(clippy::too_many_arguments)] // each is a distinct part of the voice
pub fn start(
    voice: &Voice,
    key: &str,
    usage_file: &Path,
    transcripts: Option<PathBuf>,
    supervisor: Option<Arc<Supervisor>>,
    ears: Ears,
    watch: Option<mpsc::UnboundedSender<Note>>,
    tasks: Option<crate::voice_task::TaskSetup>,
) -> Result<Running, String> {
    let (tx, rx) = mpsc::unbounded_channel::<Input>();
    let transcript = match transcripts {
        Some(dir) => match Transcript::start(dir.clone()) {
            Ok(t) => {
                tracing::info!(target: "buddy::voice", folder = %dir.display(), "transcripts on");
                Some(Arc::new(t))
            }
            Err(e) => {
                println!("  (no transcript: {e})");
                tracing::warn!(target: "buddy::voice", "no transcript in {}: {e}", dir.display());
                None
            }
        },
        None => None,
    };
    let stop_word = stop_word(voice, &tx);
    let feed = Feed {
        tx: tx.clone(),
        stop_word: stop_word.clone(),
    };
    let mic_cfg = MicConfig {
        processing: match voice.mic_processing {
            MicProcessing::Default => Processing::Default,
            MicProcessing::Communications => Processing::Communications,
            MicProcessing::Speech => Processing::Speech,
            MicProcessing::Unprocessed => Processing::Unprocessed,
        },
        ..MicConfig::default()
    };
    let mic = match ears {
        Ears::Real => {
            let ears = feed.clone();
            Some(
                Mic::start(mic_cfg, move |f| ears.frame(f.pcm, f.captured_at))
                    .map_err(|e| format!("the microphone: {e}"))?,
            )
        }
        Ears::Fed => None,
    };
    let speaker =
        Speaker::start(SpeakerConfig::default()).map_err(|e| format!("the speaker: {e}"))?;
    let talk_cfg = TalkConfig {
        key: match voice.talk_key {
            TalkKey::RightCtrl => buddy_win::talk::TalkKey::RightCtrl,
            TalkKey::RightShift => buddy_win::talk::TalkKey::RightShift,
        },
        hold: Duration::from_millis(u64::from(voice.talk_hold_ms)),
        ..TalkConfig::default()
    };
    let talk = match ears {
        Ears::Real => {
            let keys = feed.clone();
            Some(
                TalkKeyThread::start(talk_cfg, move |e| {
                    keys.talk(match e {
                        TalkEvent::Start { pressed_at } => Talk::Start { pressed_at },
                        TalkEvent::End { released_at } => Talk::End { released_at },
                        TalkEvent::Cancel => Talk::Cancel,
                    });
                })
                .map_err(|e| format!("the talk key: {e}"))?,
            )
        }
        Ears::Fed => None,
    };
    if let Some(sup) = &supervisor {
        let stops = tx.clone();
        // Weak: a stop listener lives as long as the supervisor, and the
        // transcript must close (writing all it has) when the voice ends.
        let written = transcript.as_ref().map(Arc::downgrade);
        sup.on_stop("voice", move |reason| {
            let _ = stops.send(Input::Stop);
            if let Some(t) = written.as_ref().and_then(std::sync::Weak::upgrade) {
                t.stop(buddy_win::clock::now().0, &format!("{reason:?}"));
            }
        });
    }

    let stopper = tx.clone();
    // The one stop: everything Buddy is doing, voice included. Without a
    // supervisor (`buddy voice talk`) there is only the voice to stop.
    let stop: Arc<dyn Fn(StopReason) + Send + Sync> =
        Arc::new(move |reason: StopReason| match &supervisor {
            Some(sup) => {
                let s = sup.stop(reason);
                tracing::info!(
                    ?reason,
                    generation = s.generation,
                    listeners_us = s.took.as_micros(),
                    "stop"
                );
            }
            None => {
                let _ = stopper.send(Input::Stop);
            }
        });
    let by_tool = stop.clone();
    let hands = tasks.is_some();
    let tools = tools(move || by_tool(StopReason::Tool), tasks);

    let mode = match voice.connection {
        Connection::OnDemand => Mode::OnDemand {
            keep_open: Duration::from_secs(u64::from(voice.keep_open_seconds)),
        },
        Connection::Always => Mode::Always,
    };
    let mut cfg = SessionConfig::new(&voice.model, key, mode);
    cfg.system_instruction = Some(if hands { SYSTEM_WITH_HANDS } else { SYSTEM }.into());
    cfg.language = Some(voice.language.clone());
    cfg.push_to_talk = true;
    cfg.tools = tools.declarations();
    cfg.usage_file = Some(usage_file.to_owned());
    let session = Session::start(cfg);

    let key_name = match voice.talk_key {
        TalkKey::RightCtrl => "Right Ctrl",
        TalkKey::RightShift => "Right Shift",
    };
    println!(
        "Buddy is listening for {key_name}: hold it alone and speak, release to send.\n  \
         microphone: {} ({:?} processing; echo cancellation {})\n  speaker:    {}\n  model:      {} ({:?})",
        mic.as_ref()
            .map_or("(fed by an acceptance run)".into(), |m| m
                .info()
                .device
                .name),
        voice.mic_processing,
        match mic.as_ref().map(|m| m.info().echo) {
            Some(e) if e.on => "on",
            Some(e) if e.offered => "offered, off",
            Some(_) => "not offered",
            None => "-",
        },
        speaker.info().device.name,
        voice.model,
        voice.connection
    );
    tracing::info!(
        target: "buddy::voice",
        microphone = %mic.as_ref().map_or("(fed)".into(), |m| m.info().device.name),
        speaker = %speaker.info().device.name,
        model = %voice.model,
        "voice on"
    );

    let out = Arc::new(Voiced(speaker));
    let stats = Arc::new(Mutex::new(Stats::default()));
    let (o, s, tr) = (out.clone(), stats.clone(), transcript.clone());
    let agent_cfg = AgentConfig {
        unreachable_line: offline_line(UNREACHABLE),
        no_answer_line: offline_line(NO_ANSWER),
        ..AgentConfig::default()
    };
    let task = tokio::spawn(async move {
        agent::run(session, rx, &*o, agent_cfg, tools, move |n| {
            if let Some(w) = &watch {
                let _ = w.send(n.clone());
            }
            match n {
                Note::Listening(n) => println!("● listening… (turn {n})"),
                Note::Turn(t) => {
                    if let Some(tr) = &tr {
                        tr.turn(buddy_win::clock::now().0, &t);
                    }
                    report(&t, &mut s.lock().unwrap());
                }
                Note::Stopped { speaking } => {
                    tracing::info!(target: "buddy::voice", speaking, "stopped");
                    if speaking {
                        println!("  (stopped)");
                    }
                }
                Note::Connected {
                    connection,
                    resumed,
                } => {
                    tracing::info!(target: "buddy::voice", connection, resumed, "connected");
                }
                Note::Reconnecting { attempt, why } => {
                    println!("  (reconnecting, attempt {attempt}: {why})");
                }
                Note::ContextLost => println!("  (Gemini lost the conversation; starting fresh)"),
                Note::Carried(turns) => {
                    println!("  (gave the fresh conversation the last {turns} turns from Buddy's own record)");
                }
                Note::Lost(why) => println!("  (can't reach Gemini: {why})"),
                Note::Tool(t) => {
                    if let Some(tr) = &tr {
                        tr.tool(buddy_win::clock::now().0, &t);
                    }
                    println!(
                        "  [tool {}: {:?} in {} ms]",
                        t.name,
                        t.ended,
                        t.took.as_millis()
                    );
                    tracing::info!(
                        target: "buddy::voice",
                        tool = %t.name,
                        args = %t.args,
                        ended = ?t.ended,
                        took_ms = t.took.as_millis(),
                        response = ?t.response,
                        "tool"
                    );
                }
                Note::StopWord { text, verdict } => {
                    tracing::info!(target: "buddy::voice", %text, ?verdict, "stop word");
                    if verdict == StopWordVerdict::Stop {
                        println!("  (heard \"{text}\")");
                        stop(StopReason::Word);
                    }
                }
            }
        })
        .await;
    });
    Ok(Running {
        tx,
        task,
        stats,
        mic,
        feed,
        out,
        _talk: talk,
        _stop_word: stop_word,
        _transcript: transcript,
    })
}

impl Running {
    /// What the speaker still has to play.
    pub fn pending(&self) -> Duration {
        self.out.pending()
    }

    /// Buddy's ears, for an acceptance run (`Ears::Fed`).
    pub fn feed(&self) -> Feed {
        self.feed.clone()
    }

    /// Ends the voice: the turn under way is reported, the connection
    /// closed, and a summary printed.
    pub async fn quit(self) {
        let _ = self.tx.send(Input::Quit);
        if tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .is_err()
        {
            tracing::warn!(target: "buddy::voice", "the voice did not end within 5 s");
        }
        let stats = self.stats.lock().unwrap();
        let mut l = stats.latencies.clone();
        l.sort_by(f64::total_cmp);
        let sp = self.out.0.stats();
        println!(
            "Bye. {} turns: {} answered, {} interrupted, {} stopped, {} unanswered, {} unreachable, {} timed out, {} shortcuts.",
            stats.turns,
            stats.answered,
            stats.interrupted,
            stats.stopped,
            stats.unanswered,
            stats.unreachable,
            stats.timed_out,
            stats.shortcuts
        );
        if !l.is_empty() {
            println!(
                "  answer began {:.0} ms (median) after release, {:.0}..{:.0} ms",
                l[l.len() / 2],
                l[0],
                l[l.len() - 1]
            );
        }
        print!(
            "  speaker: {} stutters, {} flushes",
            sp.stutters, sp.flushes
        );
        match &self.mic {
            Some(m) => {
                let mc = m.stats();
                println!(
                    "; mic: {} frames, {:.0}% digital silence, {} gaps, {} reopened",
                    mc.frames,
                    100.0 * mc.zero_frames as f64 / mc.frames.max(1) as f64,
                    mc.gaps,
                    mc.reopened
                );
            }
            None => println!("; mic: fed"),
        }
    }
}

/// `buddy voice talk`: the voice alone, until Ctrl+C.
pub fn talk(voice: &Voice, key: &str, usage_file: &Path, transcripts: Option<PathBuf>) -> ExitCode {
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
    rt.block_on(async {
        let running = match start(
            voice,
            key,
            usage_file,
            transcripts,
            None,
            Ears::Real,
            None,
            None,
        ) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("buddy: {e}");
                return ExitCode::FAILURE;
            }
        };
        println!("  Ctrl+C quits.");
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("Ctrl+C; stopping");
        running.quit().await;
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Windows' offline voice says the line, and it comes out as 24 kHz
    /// speech of a plausible length and loudness.
    #[test]
    #[ignore = "needs Windows' offline voice"]
    fn the_unreachable_line_is_made_offline_at_24_khz() {
        let line = offline_line(UNREACHABLE).expect("the offline voice speaks");
        assert_eq!(line.len() % 2, 0);
        let pcm: Vec<i16> = line
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect();
        let secs = pcm.len() as f64 / 24_000.0;
        let peak = pcm.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        println!("{secs:.2} s, peak {peak}");
        assert!((1.0..5.0).contains(&secs), "{secs} s");
        assert!(peak > 3000, "audible: peak {peak}");
    }

    #[test]
    fn buddys_tools_are_declared_together() {
        let tools = tools(|| {}, None);
        let d = tools.declarations();
        let names: Vec<&str> = d[0]["functionDeclarations"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["stop", "get_time"]);
    }
}
