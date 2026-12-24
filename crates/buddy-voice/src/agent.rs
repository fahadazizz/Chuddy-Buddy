//! The voice agent: push-to-talk turns between the person and Gemini.
//!
//! It owns no device. Microphone frames, talk-key events and stops arrive on
//! one channel ([`Input`]); what Buddy says goes to an [`Out`] (the speaker,
//! or a recorder in tests); every finished turn and every connection change
//! comes back as a [`Note`]. So the same code runs inside `buddy run` and,
//! fed recorded or synthesized audio, in automated tests.
//!
//! The microphone stays open (a new stream is silent for its first 0.7 s,
//! measured), and the talk key decides what is sent: while the key is held,
//! and from `preroll` before it went down, since people start speaking as
//! they press. Pressing the key while Buddy speaks stops it at once and drops
//! the rest of that answer; so does a stop.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use crate::protocol::FunctionResponse;
use crate::tools::{Behavior, Cancel, Tool, Tools};
use crate::{Event, Session};

/// 16 kHz 16-bit mono audio, as captured.
#[derive(Debug, Clone)]
pub struct Frame {
    pub pcm: Vec<i16>,
    /// When its first sample was captured (the device clock).
    pub captured_at: Instant,
}

/// The talk key (buddy_win::talk), as the agent needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Talk {
    Start {
        pressed_at: Instant,
    },
    End {
        released_at: Instant,
    },
    /// The key turned out to be part of a shortcut: drop the turn.
    Cancel,
}

#[derive(Debug, Clone)]
pub enum Input {
    Frame(Frame),
    Talk(Talk),
    /// The person said stop (stop key, stop word, the model's stop tool):
    /// silence now, and drop the answer under way.
    Stop,
    /// The offline stop word heard a stop phrase. The agent judges it
    /// ([`Note::StopWord`]); it does not stop by itself.
    StopWord(StopHeard),
    /// Cut the connection as a network failure would (acceptance runs: the
    /// session's recovery is what is measured).
    Cut,
    Quit,
}

/// A stop phrase as the offline stop word heard it.
#[derive(Debug, Clone)]
pub struct StopHeard {
    pub text: String,
    /// When it was spoken, on the microphone's clock.
    pub spoken: (Instant, Instant),
}

/// The tool Gemini calls when the person tells Buddy to stop, in words
/// the stop word doesn't act on (while holding the talk key: "never mind,
/// stop").
pub const STOP_TOOL: &str = "stop";

/// The stop tool: `stop` is the one stop (everything Buddy is doing,
/// voice included); it must return at once.
pub fn stop_tool(stop: impl Fn() + Send + Sync + 'static) -> Tool {
    Tool::new(
        STOP_TOOL,
        "Stop at once everything you are doing and saying. Call it when the person tells \
         you to stop, cancel or never mind what you are doing or saying. Not for stopping \
         something else, such as a timer, music or a download.",
        None,
        Duration::from_secs(1),
        move |_, _| {
            stop();
            async { Ok(serde_json::json!("stopped")) }
        },
    )
}

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolEnd {
    /// The tool answered.
    Answered,
    /// The tool said why it could not.
    Failed,
    /// It ran past its limit: cancelled, answered with an error.
    TimedOut,
    /// It panicked: answered with an error.
    Crashed,
    /// Gemini cancelled it: cancelled, not answered.
    CancelledByGemini,
    /// The person stopped Buddy while it ran: cancelled, answered so.
    Stopped,
    /// Buddy has no such tool: answered with an error.
    Unknown,
}

/// One tool call, once it ended.
#[derive(Debug, Clone)]
pub struct ToolRecord {
    pub id: String,
    pub name: String,
    pub args: serde_json::Value,
    pub ended: ToolEnd,
    /// What Gemini was told (none when Gemini cancelled it).
    pub response: Option<serde_json::Value>,
    pub took: Duration,
}

/// A tool call running on its own task.
struct Call {
    name: String,
    args: serde_json::Value,
    cancel: Cancel,
    started: Instant,
    behavior: Behavior,
    /// The turn it was called in, if one was open.
    turn: Option<u32>,
}

/// What a heard stop phrase was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopWordVerdict {
    /// The person said stop: stop everything.
    Stop,
    /// Said while the talk key was held: part of what the person is saying
    /// to Buddy ("stop the timer"), not a stop.
    WhileTalking,
    /// Buddy's own voice from the speakers: it was speaking then and had
    /// just said those words.
    Echo,
}

/// How long after Buddy's voice was queued to end it may still be heard:
/// the output device's own latency and the room.
const ECHO_TAIL: Duration = Duration::from_millis(400);
/// How far back Buddy's words and the talk key are remembered for judging:
/// the stop word reports within about a second of the speech.
const REMEMBER: Duration = Duration::from_secs(15);

/// What the agent remembers to judge the stop word.
#[derive(Default)]
struct StopJudge {
    /// The talk key's turns: from the first audio sent (preroll) to the
    /// turn's end; open while held.
    keys: VecDeque<(Instant, Option<Instant>)>,
    /// When Buddy's voice was audible.
    voice: VecDeque<(Instant, Instant)>,
    /// Buddy's words as Gemini transcribed them, as they came.
    said: VecDeque<(Instant, String)>,
}

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

impl StopJudge {
    fn forget(&mut self, now: Instant) {
        let old = |t: Instant| now.saturating_duration_since(t) > REMEMBER;
        while self.keys.front().is_some_and(|&(_, e)| e.is_some_and(old)) {
            self.keys.pop_front();
        }
        while self.voice.front().is_some_and(|&(_, e)| old(e)) {
            self.voice.pop_front();
        }
        while self.said.front().is_some_and(|(t, _)| old(*t)) {
            self.said.pop_front();
        }
    }

    fn key_down(&mut self, from: Instant) {
        self.keys.push_back((from, None));
    }

    fn key_up(&mut self, until: Instant) {
        if let Some(k) = self.keys.back_mut()
            && k.1.is_none()
        {
            k.1 = Some(until);
        }
    }

    /// Buddy's voice is queued to play until `until`.
    fn speaking(&mut self, now: Instant, until: Instant) {
        match self.voice.back_mut() {
            Some(v) if v.1 >= now => v.1 = v.1.max(until),
            _ => self.voice.push_back((now, until)),
        }
    }

    fn silenced(&mut self, now: Instant) {
        if let Some(v) = self.voice.back_mut()
            && v.1 > now
        {
            v.1 = now;
        }
    }

    fn judge(&mut self, h: &StopHeard, now: Instant) -> StopWordVerdict {
        self.forget(now);
        let (from, to) = h.spoken;
        let overlaps = |a: Instant, b: Option<Instant>| from < b.unwrap_or(now.max(to)) && to > a;
        if self.keys.iter().any(|&(a, b)| overlaps(a, b)) {
            return StopWordVerdict::WhileTalking;
        }
        let audible = self
            .voice
            .iter()
            .any(|&(a, b)| overlaps(a, Some(b + ECHO_TAIL)));
        if audible {
            let said: Vec<String> = self.said.iter().flat_map(|(_, t)| words(t)).collect();
            let echoed = words(&h.text)
                .iter()
                .all(|w| said.iter().any(|s| s.starts_with(w.as_str())));
            if echoed {
                return StopWordVerdict::Echo;
            }
        }
        StopWordVerdict::Stop
    }
}

/// Where Buddy's voice goes. Called from the agent's task; each call must
/// return at once (queue, don't wait).
pub trait Out: Send + Sync {
    /// 24 kHz 16-bit mono little-endian PCM, appended to what is playing.
    fn play(&self, pcm24: &[u8]);
    /// A short cue: rising when listening starts, falling when it ends.
    fn cue(&self, rising: bool);
    /// Silence now: drop everything queued.
    fn flush(&self);
    /// Sound still to be heard.
    fn pending(&self) -> Duration;
}

#[derive(Debug, Clone)]
pub struct AgentConfig {
    /// Audio kept from before the key went down.
    pub preroll: Duration,
    /// After the key comes up, frames captured before it still belong to the
    /// turn; the turn ends by this long after even if the microphone stalls.
    pub end_grace: Duration,
    /// People let go of the key as their last word is still sounding (seen:
    /// 4 of 9 real turns lost their end, and Gemini once said the question
    /// was cut off). While the person is still speaking after the release
    /// the turn goes on, up to this long; if they had finished, it ends at
    /// once, as before.
    pub tail_max: Duration,
    /// ...and it ends once this long has passed without speech, counted
    /// from before the release too: words have quiet moments inside them
    /// (the closure before a "k", a soft "f" or "n"), which a turn ending
    /// at the first quiet frame cut off (measured: 4 of 10 last words lost).
    pub tail_hang: Duration,
    /// Said (24 kHz mono 16-bit PCM, made offline) when a turn can't reach
    /// Gemini; `None` says nothing (the turn still ends as
    /// [`Outcome::Unreachable`]).
    pub unreachable_line: Option<Arc<[u8]>>,
    /// A turn sent without a connection waits this long for one before the
    /// person is told. Connecting normally takes ~1.5 s from the press.
    pub unreachable_after: Duration,
    /// A turn sent over a working connection with no sign of an answer
    /// (sound, words or a tool call) for this long is given up: the person
    /// is told, a late answer is dropped, and the connection renewed. Not
    /// counted while Gemini waits on a blocking tool (each has its limit).
    pub answer_within: Duration,
    /// Said when that happens (24 kHz PCM, like `unreachable_line`).
    pub no_answer_line: Option<Arc<[u8]>>,
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            preroll: Duration::from_millis(150),
            end_grace: Duration::from_millis(200),
            tail_max: Duration::from_millis(500),
            tail_hang: Duration::from_millis(200),
            unreachable_line: None,
            unreachable_after: Duration::from_secs(3),
            answer_within: Duration::from_secs(10),
            no_answer_line: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Answered,
    /// The person spoke over the answer.
    Interrupted,
    /// The person pressed again (or quit) before any answer came.
    NoAnswer,
    /// A stop ended the turn or its answer.
    Stopped,
    /// Buddy was quit while answering.
    Quit,
    /// The key was part of a shortcut: dropped.
    Shortcut,
    /// Gemini couldn't be reached; the person was told.
    Unreachable,
    /// Connected, but Gemini gave no sign of an answer in time; the person
    /// was told.
    TimedOut,
}

/// One turn, measured. Times are from the key press unless named otherwise.
#[derive(Debug, Clone)]
pub struct TurnRecord {
    pub n: u32,
    pub outcome: Outcome,
    pub pressed: Instant,
    /// What the person said, as Gemini heard it.
    pub heard: String,
    /// What Buddy said, as far as it was played.
    pub said: String,
    /// Seconds of audio sent.
    pub sent_s: f64,
    /// Of the frames sent, the share that was digital silence.
    pub silent_share: f64,
    pub first_sound_ms: Option<i64>,
    pub peak_dbfs: Option<f64>,
    pub connected_ms: Option<i64>,
    /// From the key's release to the first sound of the answer.
    pub answer_ms: Option<i64>,
    /// From the key's release to the turn's end being sent.
    pub end_sent_ms: Option<i64>,
    /// How long the person went on speaking after the release (sent as
    /// part of the turn); `None` when they had finished.
    pub tail_ms: Option<i64>,
    pub notes: Vec<&'static str>,
    /// Gemini spoke without being asked: the answer of a non-blocking tool
    /// that finished after the turn that called it.
    pub follow_up: bool,
}

/// What happened, for the person and the log.
#[derive(Debug, Clone)]
pub enum Note {
    Listening(u32),
    Turn(TurnRecord),
    /// A stop silenced Buddy (`speaking`: it was speaking then).
    Stopped {
        speaking: bool,
    },
    Connected {
        connection: u32,
        resumed: bool,
    },
    Reconnecting {
        attempt: u32,
        why: String,
    },
    ContextLost,
    /// The fresh session was given this many turns of the conversation so
    /// far from Buddy's own record, so it goes on remembering.
    Carried(usize),
    /// Gemini can't be reached; the next turn tries again.
    Lost(String),
    /// A tool call ended (see [`ToolRecord::ended`]).
    Tool(ToolRecord),
    /// The stop word heard `text`. Only [`StopWordVerdict::Stop`] means
    /// stop; whoever owns the stop acts on it (the agent does not).
    StopWord {
        text: String,
        verdict: StopWordVerdict,
    },
}

fn bytes(pcm: &[i16]) -> Vec<u8> {
    pcm.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// Every sample within ±2 (-84 dBFS): Windows' processing gated the sound
/// off. No microphone's own noise is that quiet.
/// One microphone frame: 20 ms.
const FRAME_LEN: Duration = Duration::from_millis(20);

fn digital_silence(pcm: &[i16]) -> bool {
    pcm.iter().all(|&x| x.unsigned_abs() <= 2)
}

fn dbfs(pcm: &[i16]) -> f64 {
    if pcm.is_empty() {
        return -120.0;
    }
    let sum: f64 = pcm.iter().map(|&s| (f64::from(s) / 32768.0).powi(2)).sum();
    let rms = (sum / pcm.len() as f64).sqrt();
    if rms <= 1e-6 {
        -120.0
    } else {
        20.0 * rms.log10()
    }
}

fn ms(from: Instant, to: Instant) -> i64 {
    if to >= from {
        to.duration_since(from).as_millis() as i64
    } else {
        -(from.duration_since(to).as_millis() as i64)
    }
}

/// A turn being spoken or answered.
struct Turn {
    n: u32,
    pressed: Instant,
    released: Option<Instant>,
    end_sent: Option<Instant>,
    connected: Option<Instant>,
    first_audio: Option<Instant>,
    samples: usize,
    frames: u32,
    silent: u32,
    first_sound: Option<Instant>,
    peak: f64,
    /// Each frame's level (dBFS) and when it was captured.
    levels: Vec<(Instant, f64)>,
    /// The room's level in the second before the press.
    room: Vec<f64>,
    /// Set at the release: the level that counts as speech, and the last
    /// frame that was speech (before or after the release).
    speech_level: Option<f64>,
    last_speech: Option<Instant>,
    /// The last frame of speech after the release.
    tail_until: Option<Instant>,
    heard: String,
    said: String,
    notes: Vec<&'static str>,
    /// The session gave up reaching Gemini during this turn.
    lost: bool,
    /// The person was told Gemini can't be reached.
    told: bool,
    /// Gemini spoke unasked (see [`TurnRecord::follow_up`]).
    follow_up: bool,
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
            samples: 0,
            frames: 0,
            silent: 0,
            first_sound: None,
            peak: f64::NEG_INFINITY,
            levels: Vec::new(),
            room: Vec::new(),
            speech_level: None,
            last_speech: None,
            tail_until: None,
            heard: String::new(),
            said: String::new(),
            notes: Vec::new(),
            lost: false,
            told: false,
            follow_up: false,
        }
    }

    fn frame(&mut self, f: &Frame) {
        self.frames += 1;
        self.samples += f.pcm.len();
        if digital_silence(&f.pcm) {
            self.silent += 1;
        } else if self.first_sound.is_none() {
            self.first_sound = Some(f.captured_at);
        }
        self.peak = self.peak.max(dbfs(&f.pcm));
        self.levels.push((f.captured_at, dbfs(&f.pcm)));
    }

    /// The level that counts as speech: 10 dB over the room's background,
    /// taken as the quietest tenth of the turn's frames and of the second
    /// before the press (the microphone is always open), so a turn spoken
    /// without pauses still has its background; never below -55 dBFS.
    fn speech_level(&self) -> f64 {
        let mut all: Vec<f64> = self
            .room
            .iter()
            .copied()
            .chain(self.levels.iter().map(|l| l.1))
            .collect();
        let floor = if all.len() >= 10 {
            all.sort_by(f64::total_cmp);
            all[all.len() / 10]
        } else {
            -60.0
        };
        (floor + 10.0).max(-55.0)
    }

    /// A frame captured `after` the release: whether it still belongs to
    /// the turn. It does until `hang` has passed without speech, counting
    /// the speech before the release, and never past `max`. A person who
    /// had finished `hang` or more before the release is not waited for.
    fn tail(&mut self, f: &Frame, after: Duration, max: Duration, hang: Duration) -> bool {
        let level = match self.speech_level {
            Some(l) => l,
            None => {
                let l = self.speech_level();
                self.speech_level = Some(l);
                self.last_speech = self.levels.iter().rev().find(|x| x.1 >= l).map(|x| x.0);
                l
            }
        };
        if after >= max {
            return false;
        }
        if dbfs(&f.pcm) >= level {
            self.last_speech = Some(f.captured_at);
            self.tail_until = Some(f.captured_at);
        }
        self.last_speech
            .is_some_and(|t| f.captured_at.saturating_duration_since(t) < hang)
    }

    /// Gemini speaking unasked, from now.
    fn follow_up(n: u32) -> Self {
        let now = Instant::now();
        let mut t = Self::new(n, now);
        t.released = Some(now);
        t.end_sent = Some(now);
        t.follow_up = true;
        t
    }

    /// Sent, and nothing of an answer yet.
    fn waiting(&self) -> bool {
        self.end_sent.is_some() && self.first_audio.is_none() && self.said.is_empty()
    }

    fn record(self, outcome: Outcome) -> TurnRecord {
        let since = |t: Option<Instant>| t.map(|t| ms(self.pressed, t));
        let after_release = |t: Option<Instant>| self.released.zip(t).map(|(r, t)| ms(r, t));
        TurnRecord {
            n: self.n,
            outcome,
            pressed: self.pressed,
            heard: self.heard.trim().to_owned(),
            said: self.said.trim().to_owned(),
            sent_s: self.samples as f64 / 16_000.0,
            silent_share: f64::from(self.silent) / f64::from(self.frames.max(1)),
            first_sound_ms: since(self.first_sound),
            peak_dbfs: self.peak.is_finite().then_some(self.peak),
            connected_ms: since(self.connected),
            answer_ms: after_release(self.first_audio),
            end_sent_ms: after_release(self.end_sent),
            // Up to the end of the last frame of speech.
            tail_ms: after_release(self.tail_until.map(|t| t + FRAME_LEN)),
            notes: self.notes,
            follow_up: self.follow_up,
        }
    }
}

/// Runs the agent until `Input::Quit`, the input channel closing, or the
/// session ending. Closes the session before returning.
pub async fn run<O: Out + ?Sized>(
    mut session: Session,
    mut inputs: mpsc::UnboundedReceiver<Input>,
    out: &O,
    cfg: AgentConfig,
    tools: Tools,
    mut note: impl FnMut(Note),
) {
    // Tool calls running, by id, and their results as they end.
    let mut calls: HashMap<String, Call> = HashMap::new();
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<(String, ToolEnd, serde_json::Value)>();
    let mut preroll: VecDeque<Frame> = VecDeque::new();
    let mut talking = false;
    // Set on release: frames captured before this still belong to the turn.
    let mut ending: Option<Instant> = None;
    // ...and the turn ends by this time even if the microphone stalls.
    let mut ending_by: Option<tokio::time::Instant> = None;
    let mut turn: Option<Turn> = None;
    // Answer audio of an abandoned turn (barge-in, shortcut, stop) is dropped
    // until Gemini closes that turn.
    let mut discard = false;
    let mut replying = false;
    let mut turns = 0u32;
    let mut judge = StopJudge::default();
    // Whether the session has a connection, as its events tell.
    let mut online = false;
    // When to tell the person Gemini can't be reached, if still so then.
    let mut tell_at: Option<tokio::time::Instant> = None;
    // When a sent turn with no sign of an answer is given up.
    let mut answer_by: Option<tokio::time::Instant> = None;
    // After a stop, or a turn given up: nothing Gemini says is played
    // until the next press.
    let mut hush = false;
    // Buddy's words that came with no turn open: the start of a follow-up
    // whose sound is still to come, or a late part of a finished turn.
    let mut unplaced = String::new();

    loop {
        // A sent turn over a working connection, with no tool at work,
        // waits `answer_within` for a sign of its answer.
        let waiting = online && calls.is_empty() && turn.as_ref().is_some_and(Turn::waiting);
        if !waiting {
            answer_by = None;
        } else if answer_by.is_none() {
            answer_by = Some(tokio::time::Instant::now() + cfg.answer_within);
        }
        tokio::select! {
            Some((id, ended, response)) = done_rx.recv() => {
                // Gone already when Gemini cancelled it or a stop answered it.
                if let Some(c) = calls.remove(&id) {
                    session.tool_response(vec![FunctionResponse {
                        id: id.clone(),
                        name: c.name.clone(),
                        response: response.clone(),
                        scheduling: c.behavior.scheduling(hush),
                    }]);
                    note(Note::Tool(c.record(id, ended, Some(response))));
                    answer_by = None;
                }
            }
            () = async { tokio::time::sleep_until(answer_by.unwrap()).await }, if answer_by.is_some() => {
                answer_by = None;
                if let Some(mut t) = turn.take() {
                    tracing::warn!(target: "buddy::voice", turn = t.n, within = ?cfg.answer_within, "no answer; renewing the connection");
                    t.notes.push("no sign of an answer in time; connection renewed");
                    if let Some(line) = &cfg.no_answer_line {
                        out.play(line);
                        let now = Instant::now();
                        judge.speaking(now, now + out.pending());
                    }
                    note(Note::Turn(t.record(Outcome::TimedOut)));
                    hush = true;
                    session.renew();
                }
            }
            () = async { tokio::time::sleep_until(tell_at.unwrap()).await }, if tell_at.is_some() => {
                tell_at = None;
                if !online {
                    unreachable(&mut turn, out, &cfg, &mut judge, &mut note);
                }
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
                out.cue(false);
                tell_at = arm(&mut turn, online, &cfg, out, &mut judge, &mut note);
            }
            input = inputs.recv() => {
                let Some(input) = input else { break };
                match input {
                    Input::Quit => break,
                    Input::Cut => session.cut(),
                    Input::Frame(f) => {
                        let ends = match ending {
                            Some(end) if f.captured_at >= end => {
                                let after = f.captured_at.saturating_duration_since(end);
                                !turn.as_mut().is_some_and(|t| t.tail(&f, after, cfg.tail_max, cfg.tail_hang))
                            }
                            _ => false,
                        };
                        if ends {
                            session.activity_end();
                            if let Some(t) = turn.as_mut() {
                                t.end_sent = Some(Instant::now());
                            }
                            ending = None;
                            ending_by = None;
                            talking = false;
                            out.cue(false);
                            tell_at = arm(&mut turn, online, &cfg, out, &mut judge, &mut note);
                        }
                        if talking {
                            if let Some(t) = turn.as_mut() {
                                t.frame(&f);
                            }
                            session.audio(bytes(&f.pcm));
                        } else {
                            let keep = f.captured_at;
                            preroll.push_back(f);
                            // Only what a press could still claim: the longest
                            // hold before a press is reported, plus preroll.
                            while preroll.front().is_some_and(|p| {
                                keep.saturating_duration_since(p.captured_at)
                                    > cfg.preroll + Duration::from_secs(1)
                            }) {
                                preroll.pop_front();
                            }
                        }
                    }
                    Input::Talk(Talk::Start { pressed_at }) => {
                        if ending.take().is_some() {
                            // The last turn's end is still waiting for its frames.
                            session.activity_end();
                            ending_by = None;
                        }
                        let barge_in = replying || !out.pending().is_zero();
                        if barge_in {
                            out.flush();
                            judge.silenced(Instant::now());
                        }
                        if let Some(old) = turn.take() {
                            let why = if replying { Outcome::Interrupted } else { Outcome::NoAnswer };
                            note(Note::Turn(old.record(why)));
                            // The rest of the answer being spoken is not
                            // wanted. Gemini closes it (interrupted) once it
                            // hears the new turn start.
                            discard = replying;
                        }
                        hush = false;
                        if !unplaced.is_empty() {
                            tracing::debug!(target: "buddy::voice", chars = unplaced.len(), "Buddy's words that came after their turn ended");
                            unplaced.clear();
                        }
                        out.cue(true);
                        session.activity_start();
                        turns += 1;
                        let mut t = Turn::new(turns, pressed_at);
                        let from = pressed_at.checked_sub(cfg.preroll).unwrap_or(pressed_at);
                        judge.key_down(from);
                        // The room before the press: its level only.
                        t.room.extend(
                            preroll
                                .iter()
                                .filter(|f| f.captured_at < from)
                                .map(|f| dbfs(&f.pcm)),
                        );
                        for f in preroll.drain(..).filter(|f| f.captured_at >= from) {
                            t.frame(&f);
                            session.audio(bytes(&f.pcm));
                        }
                        turn = Some(t);
                        talking = true;
                        note(Note::Listening(turns));
                    }
                    Input::Talk(Talk::End { released_at }) => {
                        // Keep sending what was captured up to the release.
                        ending = Some(released_at);
                        ending_by = Some(tokio::time::Instant::now() + cfg.tail_max + cfg.end_grace);
                        judge.key_up(released_at + cfg.end_grace);
                        if let Some(t) = turn.as_mut() {
                            t.released = Some(released_at);
                            if discard {
                                // Gemini never closed the answer that was
                                // spoken over: stop dropping, or this turn's
                                // own answer would be lost.
                                discard = false;
                                t.notes.push("the answer spoken over was never closed");
                            }
                        }
                    }
                    Input::Talk(Talk::Cancel) => {
                        judge.key_up(Instant::now());
                        if talking || ending.is_some() {
                            session.activity_end();
                            talking = false;
                            ending = None;
                            ending_by = None;
                            if let Some(t) = turn.take() {
                                note(Note::Turn(t.record(Outcome::Shortcut)));
                            }
                            discard = true;
                        }
                    }
                    Input::StopWord(h) => {
                        let verdict = judge.judge(&h, Instant::now());
                        note(Note::StopWord { text: h.text, verdict });
                    }
                    Input::Stop => {
                        let speaking = replying || !out.pending().is_zero();
                        out.flush();
                        judge.silenced(Instant::now());
                        if talking || ending.is_some() {
                            // What was said so far is sent as a turn; its
                            // answer is dropped like the rest.
                            session.activity_end();
                            talking = false;
                            ending = None;
                            ending_by = None;
                            out.cue(false);
                        }
                        // An answer still to come, or coming, is not wanted.
                        if let Some(t) = turn.take() {
                            discard = true;
                            note(Note::Turn(t.record(Outcome::Stopped)));
                        } else if replying {
                            discard = true;
                        }
                        hush = true;
                        // Tools at work stop too; Gemini is told why.
                        let stopped: Vec<FunctionResponse> = calls
                            .drain()
                            .map(|(id, c)| {
                                c.cancel.cancel();
                                let response = serde_json::json!({"result": "stopped by the person"});
                                let r = FunctionResponse {
                                    id: id.clone(),
                                    name: c.name.clone(),
                                    response: response.clone(),
                                    scheduling: c.behavior.scheduling(true),
                                };
                                note(Note::Tool(c.record(id, ToolEnd::Stopped, Some(response))));
                                r
                            })
                            .collect();
                        if !stopped.is_empty() {
                            session.tool_response(stopped);
                        }
                        note(Note::Stopped { speaking });
                    }
                }
            }
            event = session.next_event() => {
                let Some(event) = event else { break };
                match event {
                    Event::Audio(pcm) => {
                        replying = true;
                        if hush || discard {
                            // The rest of an answer that was stopped, given
                            // up or spoken over: not this turn's.
                            tracing::debug!(target: "buddy::voice", "answer audio dropped: stopped, given up or spoken over");
                        } else if talking {
                            // The person is talking: their turn isn't over,
                            // so this answers an earlier one. Not over them.
                            if let Some(t) = turn.as_mut()
                                && !t.notes.contains(&DROPPED_WHILE_TALKING)
                            {
                                t.notes.push(DROPPED_WHILE_TALKING);
                            }
                        } else {
                            if turn.is_none() && !talking {
                                // Gemini speaks unasked: a non-blocking
                                // tool's answer arriving after its turn.
                                turns += 1;
                                let mut t = Turn::follow_up(turns);
                                t.said = std::mem::take(&mut unplaced);
                                turn = Some(t);
                            }
                            if let Some(t) = turn.as_mut()
                                && t.first_audio.is_none()
                            {
                                t.first_audio = Some(Instant::now());
                            }
                            out.play(&pcm);
                            let now = Instant::now();
                            judge.speaking(now, now + out.pending());
                        }
                    }
                    Event::Heard(text) => {
                        // What the person says is always the current turn.
                        if let Some(t) = turn.as_mut() {
                            t.heard.push_str(&text);
                        }
                    }
                    Event::Said(text) => {
                        if !discard && !hush && !talking {
                            judge.said.push_back((Instant::now(), text.clone()));
                            if let Some(t) = turn.as_mut() {
                                t.said.push_str(&text);
                            } else {
                                unplaced.push_str(&text);
                            }
                        }
                    }
                    Event::TurnComplete | Event::Interrupted => {
                        replying = false;
                        // Gemini still owes this turn its answer: it waits
                        // on a blocking tool, or it closed the turn without
                        // a sound while the turn's own tool runs (on real
                        // Gemini a non-blocking call does that, then speaks
                        // when the answer comes).
                        let owed = calls.values().any(|c| c.behavior == Behavior::Blocking)
                            || turn.as_ref().is_some_and(|t| {
                                t.first_audio.is_none() && calls.values().any(|c| c.turn == Some(t.n))
                            });
                        if discard {
                            // That was the abandoned turn closing.
                            discard = false;
                        } else if hush {
                        } else if owed {
                            // Gemini closed its turn while it waits on a
                            // blocking tool: the answer is still to come.
                            if let Some(t) = turn.as_mut() {
                                t.notes.push("Gemini closed its turn before a tool's answer");
                            }
                        } else if !talking
                            && let Some(t) = turn.take()
                        {
                            note(Note::Turn(t.record(Outcome::Answered)));
                        }
                    }
                    Event::TurnLost => {
                        online = false;
                        out.flush();
                        judge.silenced(Instant::now());
                        if let Some(t) = turn.as_mut() {
                            t.said.clear();
                            t.first_audio = None;
                            t.notes.push("connection dropped mid-answer; asked again");
                        }
                    }
                    Event::Connected { connection, resumed } => {
                        online = true;
                        tell_at = None;
                        if let Some(t) = turn.as_mut() {
                            t.connected = Some(Instant::now());
                        }
                        note(Note::Connected { connection, resumed });
                    }
                    Event::Reconnecting { attempt, why, .. } => {
                        online = false;
                        if let Some(t) = turn.as_mut()
                            && t.first_audio.is_some()
                            && !t.notes.contains(&DROPPED_MID_ANSWER)
                        {
                            t.notes.push(DROPPED_MID_ANSWER);
                        }
                        if tell_at.is_none() {
                            tell_at = arm(&mut turn, online, &cfg, out, &mut judge, &mut note);
                        }
                        note(Note::Reconnecting { attempt, why });
                    }
                    Event::Closed => online = false,
                    Event::ContextLost => note(Note::ContextLost),
                    Event::Carried { turns } => note(Note::Carried(turns)),
                    Event::Lost(why) => {
                        online = false;
                        tell_at = None;
                        note(Note::Lost(why));
                        // The session dropped the turn: it won't be answered.
                        if let Some(t) = turn.as_mut() {
                            t.lost = true;
                        }
                        arm(&mut turn, online, &cfg, out, &mut judge, &mut note);
                    }
                    Event::DroppedAudio(d) => tracing::warn!(?d, "microphone audio dropped"),
                    Event::Usage { total_tokens } => tracing::debug!(total_tokens, "usage"),
                    Event::ToolCall(called) => {
                        for c in called {
                            tracing::info!(tool = %c.name, id = %c.id, args = %c.args, "tool call");
                            // The wait for an answer starts again once
                            // the tools have answered.
                            answer_by = None;
                            let call = Call {
                                name: c.name.clone(),
                                args: c.args.clone(),
                                cancel: Cancel::default(),
                                started: Instant::now(),
                                behavior: tools.get(&c.name).map_or(Behavior::Blocking, |t| t.behavior),
                                turn: turn.as_ref().map(|t| t.n),
                            };
                            let Some(tool) = tools.get(&c.name) else {
                                // Answered at once: Gemini waits for every call.
                                let response = serde_json::json!({"error": format!("Buddy has no tool named {:?}", c.name)});
                                session.tool_response(vec![FunctionResponse {
                                    id: c.id.clone(),
                                    name: c.name,
                                    response: response.clone(),
                                    scheduling: None,
                                }]);
                                note(Note::Tool(call.record(c.id, ToolEnd::Unknown, Some(response))));
                                continue;
                            };
                            spawn_call(tool, c.id.clone(), c.args, call.cancel.clone(), done_tx.clone());
                            calls.insert(c.id, call);
                        }
                    }
                    Event::ToolCancelled(ids) => {
                        for id in ids {
                            if let Some(c) = calls.remove(&id) {
                                c.cancel.cancel();
                                note(Note::Tool(c.record(id, ToolEnd::CancelledByGemini, None)));
                            }
                        }
                    }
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
        note(Note::Turn(t.record(why)));
    }
    for c in calls.into_values() {
        c.cancel.cancel();
    }
    session.close().await;
}

/// A turn just sent, or one whose connection just went: when to tell the
/// person if no connection comes. A turn the session gave up on is told and
/// ended now.
fn arm<O: Out + ?Sized>(
    turn: &mut Option<Turn>,
    online: bool,
    cfg: &AgentConfig,
    out: &O,
    judge: &mut StopJudge,
    note: &mut impl FnMut(Note),
) -> Option<tokio::time::Instant> {
    let t = turn.as_ref()?;
    let sent = t.end_sent?;
    if online || t.told {
        return None;
    }
    if t.lost {
        // Given up, even mid-answer: the rest will never come.
        unreachable(turn, out, cfg, judge, note);
        return None;
    }
    if t.first_audio.is_some() {
        // The answer has begun: Gemini goes on with it once reconnected.
        return None;
    }
    let at = (sent + cfg.unreachable_after).max(Instant::now());
    Some(tokio::time::Instant::from_std(at))
}

/// Tells the person (once a turn) that Gemini can't be reached, if their
/// turn is sent and still waits; ends it if the session gave up on it.
fn unreachable<O: Out + ?Sized>(
    turn: &mut Option<Turn>,
    out: &O,
    cfg: &AgentConfig,
    judge: &mut StopJudge,
    note: &mut impl FnMut(Note),
) {
    let Some(t) = turn.as_mut() else { return };
    if t.end_sent.is_none() || (t.first_audio.is_some() && !t.lost) {
        return;
    }
    if !t.told {
        t.told = true;
        t.notes.push("couldn't reach Gemini; said so");
        if let Some(line) = &cfg.unreachable_line {
            out.play(line);
            let now = Instant::now();
            judge.speaking(now, now + out.pending());
        }
    }
    if t.lost
        && let Some(t) = turn.take()
    {
        note(Note::Turn(t.record(Outcome::Unreachable)));
    }
}

impl Call {
    fn record(self, id: String, ended: ToolEnd, response: Option<serde_json::Value>) -> ToolRecord {
        ToolRecord {
            id,
            name: self.name,
            args: self.args,
            ended,
            response,
            took: self.started.elapsed(),
        }
    }
}

/// Turn notes.
const DROPPED_WHILE_TALKING: &str = "Gemini's audio while the person was talking was dropped";
const DROPPED_MID_ANSWER: &str = "connection dropped mid-answer; Gemini went on with it";

/// How long a cancelled tool may take to wind down (release what it holds)
/// before it is aborted.
const WIND_DOWN: Duration = Duration::from_secs(1);

/// Runs one call on its own task and reports how it ended. A call that
/// panics or outlives its limit is still reported, so Gemini always gets an
/// answer; a late one is told to give up, given [`WIND_DOWN`] to do so, and
/// only then aborted.
fn spawn_call(
    tool: &Tool,
    id: String,
    args: serde_json::Value,
    cancel: Cancel,
    done: mpsc::UnboundedSender<(String, ToolEnd, serde_json::Value)>,
) {
    let mut work = tokio::spawn((tool.run)(args, cancel.clone()));
    let (limit, name) = (tool.limit, tool.name.clone());
    tokio::spawn(async move {
        let (ended, response) = match tokio::time::timeout(limit, &mut work).await {
            Ok(Ok(Ok(v))) => (ToolEnd::Answered, serde_json::json!({"result": v})),
            Ok(Ok(Err(why))) => (ToolEnd::Failed, serde_json::json!({"error": why})),
            Ok(Err(_)) => (
                ToolEnd::Crashed,
                serde_json::json!({"error": "the tool failed unexpectedly"}),
            ),
            Err(_) => {
                cancel.cancel();
                (
                    ToolEnd::TimedOut,
                    serde_json::json!({"error": format!("it took longer than {} s and was stopped", limit.as_secs_f64())}),
                )
            }
        };
        let _ = done.send((id, ended, response));
        if ended == ToolEnd::TimedOut && tokio::time::timeout(WIND_DOWN, &mut work).await.is_err() {
            tracing::warn!(tool = %name, "a tool ignored its cancel; aborted");
            work.abort();
        }
    });
}
