//! `buddy voice accept`: M3's acceptance runs, on real Gemini and this PC's
//! own speaker, without a person.
//!
//! Buddy runs as in `buddy run` (agent, stop word, supervisor, tools,
//! transcripts, the real speaker) with only its ears replaced: what a
//! laptop microphone would hear is fed in. That is room noise, the person's
//! questions spoken by Windows' offline voice, and Buddy's own voice from
//! the speaker (Windows' loopback) at the echo level measured on this
//! laptop. What Buddy plays is timed on that loopback, by the device clock.
//!
//! `use`: barge-in, spoken stop, false stops, connection cuts with the
//! conversation kept, and answer latency. `idle`: a quiet connection kept
//! (or resumed) across 15 minutes. Results are printed and written as JSON
//! under %LOCALAPPDATA%\Buddy\acceptance (on this PC only).

mod measure;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_core::config::Voice;
use buddy_core::supervisor::{StopReason, Supervisor};
use buddy_voice::agent::{Note, Outcome, StopWordVerdict, Talk};
use buddy_voice::{Event, Mode, Session, SessionConfig};
use buddy_win::audio::signal::{dbfs, rms};
use buddy_win::audio::{Mic, MicConfig, Processing, Source, synthesize};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use measure::{Timeline, cue, cue_len};

use crate::talk::{self, Ears, Feed};

/// Room noise in the fed audio (Speech mode's floor on this laptop was
/// measured at about -36 dBFS).
const NOISE_DBFS: f64 = -40.0;
/// The person's speech, while words are spoken.
const SPEECH_DBFS: f64 = -22.0;
/// Buddy's voice as the laptop mic hears it, relative to what it plays
/// (measured: Buddy at about -20 dBFS reached the mic at -34 to -37).
const ECHO_GAIN: f64 = 0.2;
/// A person presses this long before speaking and lets go this long after.
const KEY_LEAD: Duration = Duration::from_millis(200);
const KEY_TAIL: Duration = Duration::from_millis(200);
const FRAME: Duration = Duration::from_millis(20);

/// Pass lines (PLAN.md, M3 Accept).
const BARGE_IN_WITHIN: Duration = Duration::from_millis(100);
const STOP_WITHIN: Duration = Duration::from_millis(800);
/// Early-release questions in every run (whatever `--trials` says).
const EARLY_TRIALS: usize = 10;
/// The key comes up this long before the last word ends.
const RELEASE_EARLY: Duration = Duration::from_millis(250);
/// Words that can't be guessed from the rest of the question.
const LAST_WORDS: &[&str] = &[
    "pomegranate",
    "saxophone",
    "lighthouse",
    "cinnamon",
    "telescope",
    "avalanche",
    "marigold",
    "porcupine",
    "trampoline",
    "kaleidoscope",
    "watermelon",
    "harmonica",
    "chandelier",
    "accordion",
    "sycamore",
    "tangerine",
    "submarine",
    "caterpillar",
    "periscope",
    "lavender",
];
/// After a stop, the next question's answer begins within this of the
/// key's release (a judgement: ordinary answers began 0.7-1.1 s after it;
/// the one slow case seen took 4.3 s).
const AFTER_STOP_WITHIN: Duration = Duration::from_millis(2000);

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// `b - a` in ms, negative if b is first.
fn ms_between(a: Instant, b: Instant) -> f64 {
    if b >= a { ms(b - a) } else { -ms(a - b) }
}

fn quantile(xs: &[f64], q: f64) -> Option<f64> {
    if xs.is_empty() {
        return None;
    }
    let mut v = xs.to_vec();
    v.sort_by(f64::total_cmp);
    let i = ((v.len() - 1) as f64 * q).round() as usize;
    Some(v[i])
}

/// Speech from the offline voice: 16 kHz, silence trimmed, at the
/// person's level.
fn speech(text: &str) -> Result<Vec<i16>, String> {
    let s = synthesize(text).map_err(|e| format!("the offline voice: {e}"))?;
    let pcm = buddy_core::resample::resample(&s.pcm, s.rate, measure::RATE);
    let blocks: Vec<&[i16]> = pcm.chunks(320).collect();
    let loud = |b: &&[i16]| dbfs(rms(b)) > -45.0;
    let first = blocks
        .iter()
        .position(loud)
        .ok_or("the offline voice said nothing")?;
    let last = blocks.iter().rposition(loud).unwrap_or(first);
    let words: Vec<i16> = blocks[first..=last].concat();
    let active: Vec<i16> = blocks[first..=last]
        .iter()
        .filter(|b| loud(b))
        .flat_map(|b| b.iter().copied())
        .collect();
    let gain = 10f64.powf(SPEECH_DBFS / 20.0) / rms(&active).max(1e-6);
    Ok(words
        .iter()
        .map(|&v| (f64::from(v) * gain).clamp(-32768.0, 32767.0) as i16)
        .collect())
}

/// Something the fed mic says: with the talk key held around it, or not.
struct Say {
    pcm: Arc<Vec<i16>>,
    key: bool,
    /// Let go of the key this long before the words end (people release
    /// as the last word still sounds); zero: 200 ms after they end.
    early: Duration,
    done: oneshot::Sender<Spoken>,
}

#[derive(Debug, Clone, Copy)]
struct Spoken {
    /// The key went down (`Talk::Start` carries this as `pressed_at`).
    down: Option<Instant>,
    /// `Talk::Start` was sent: the key had been held alone for the hold
    /// time, as the real talk key does. Barge-in starts here.
    talking: Option<Instant>,
    start: Instant,
    end: Instant,
    released: Option<Instant>,
}

/// One utterance under way in the feeder.
struct Job {
    say: Say,
    lead: u32,
    pos: usize,
    tail: u32,
    /// When the key came up, if before the words ended.
    released: Option<Instant>,
    down: Option<Instant>,
    talking: Option<Instant>,
    start: Option<Instant>,
    end: Option<Instant>,
}

/// What the feeder shares with the rig.
struct Wires {
    /// Buddy's voice from loopback, waiting to be mixed in.
    echo: Arc<Mutex<VecDeque<i16>>>,
    echo_levels: Arc<Mutex<Vec<f64>>>,
    /// Everything the fed microphone delivered.
    heard: Arc<Mutex<Timeline>>,
    /// Whether the echo is mixed in (laptop speakers) or not (a headset).
    echo_on: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
}

/// The fed microphone: a thread that delivers a 20 ms frame every 20 ms
/// (noise + Buddy's echo + whatever is being said), each stamped with the
/// time of its first sample as a real microphone's are, and the talk key
/// as the real one behaves: `Start` once held alone for `hold`, carrying
/// the moment it went down.
fn feeder(
    feed: Feed,
    hold: Duration,
    mut says: mpsc::UnboundedReceiver<Say>,
    wires: Wires,
) -> std::thread::JoinHandle<()> {
    let Wires {
        echo,
        echo_levels,
        heard,
        echo_on,
        quit,
    } = wires;
    std::thread::spawn(move || {
        let amp = 10f64.powf(NOISE_DBFS / 20.0) * 32767.0 * 3f64.sqrt();
        let mut x = 0x2545_F491u32;
        let mut job: Option<Job> = None;
        let mut next = Instant::now() + FRAME;
        let lead = (KEY_LEAD.as_millis() / FRAME.as_millis()) as u32;
        let tail = (KEY_TAIL.as_millis() / FRAME.as_millis()) as u32;
        while !quit.load(Ordering::Relaxed) {
            if let Some(d) = next.checked_duration_since(Instant::now()) {
                std::thread::sleep(d);
            }
            // This frame's first sample; it is delivered 20 ms later (now).
            let at = next - FRAME;
            next += FRAME;
            let mut frame: Vec<f64> = (0..320)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 17;
                    x ^= x << 5;
                    (f64::from(x) / f64::from(u32::MAX) * 2.0 - 1.0) * amp
                })
                .collect();
            {
                let mut e = echo.lock().unwrap();
                let got: Vec<i16> = (0..320).map_while(|_| e.pop_front()).collect();
                let level = dbfs(rms(&got));
                if level > -60.0 && echo_on.load(Ordering::Relaxed) {
                    echo_levels.lock().unwrap().push(level);
                }
                if echo_on.load(Ordering::Relaxed) {
                    for (f, s) in frame.iter_mut().zip(got) {
                        *f += f64::from(s);
                    }
                }
            }
            if job.is_none()
                && let Ok(s) = says.try_recv()
            {
                job = Some(Job {
                    lead: if s.key { lead } else { 0 },
                    tail: if s.key { tail } else { 0 },
                    down: s.key.then_some(at),
                    say: s,
                    pos: 0,
                    released: None,
                    talking: None,
                    start: None,
                    end: None,
                });
            }
            let mut finished = false;
            if let Some(j) = job.as_mut() {
                if j.lead > 0 {
                    j.lead -= 1;
                } else if j.pos < j.say.pcm.len() {
                    if j.start.is_none() {
                        j.start = Some(at);
                    }
                    let chunk = &j.say.pcm[j.pos..(j.pos + 320).min(j.say.pcm.len())];
                    for (f, s) in frame.iter_mut().zip(chunk) {
                        *f += f64::from(*s);
                    }
                    j.pos += chunk.len();
                    if j.pos >= j.say.pcm.len() {
                        j.end = Some(at + Duration::from_secs_f64(chunk.len() as f64 / 16_000.0));
                    }
                    let early = (j.say.early.as_secs_f64() * 16_000.0) as usize;
                    if j.say.key
                        && early > 0
                        && j.released.is_none()
                        && j.talking.is_some()
                        && j.pos + early >= j.say.pcm.len()
                    {
                        // The key comes up; the words go on into the mic.
                        let now = Instant::now();
                        feed.talk(Talk::End { released_at: now });
                        j.released = Some(now);
                        j.tail = 0;
                    }
                } else if j.tail > 0 {
                    j.tail -= 1;
                } else {
                    finished = true;
                }
            }
            let pcm: Vec<i16> = frame
                .iter()
                .map(|v| v.round().clamp(-32768.0, 32767.0) as i16)
                .collect();
            heard.lock().unwrap().push(at, pcm.clone());
            feed.frame(pcm, at);
            if let Some(j) = job.as_mut()
                && let Some(down) = j.down
                && j.talking.is_none()
                && (finished || Instant::now() >= down + hold)
            {
                feed.talk(Talk::Start { pressed_at: down });
                j.talking = Some(Instant::now());
            }
            if finished && let Some(j) = job.take() {
                let released = if j.released.is_some() {
                    j.released
                } else if j.say.key {
                    let now = Instant::now();
                    feed.talk(Talk::End { released_at: now });
                    Some(now)
                } else {
                    None
                };
                let start = j.start.unwrap_or(at);
                let _ = j.say.done.send(Spoken {
                    down: j.down,
                    talking: j.talking,
                    start,
                    end: j.end.unwrap_or(start),
                    released,
                });
            }
        }
    })
}

/// Buddy, fed, with everything it does recorded.
struct Rig {
    running: Option<talk::Running>,
    /// Buddy's supervisor: a stop here is what the stop hotkey does.
    supervisor: Arc<Supervisor>,
    feed: Feed,
    says: mpsc::UnboundedSender<Say>,
    played: Arc<Mutex<Timeline>>,
    notes: Arc<Mutex<Vec<(Instant, Note)>>>,
    stops: Arc<Mutex<Vec<(Instant, StopReason)>>>,
    echo_levels: Arc<Mutex<Vec<f64>>>,
    quit: Arc<AtomicBool>,
    feeder: Option<std::thread::JoinHandle<()>>,
    /// What the fed microphone delivered.
    heard: Arc<Mutex<Timeline>>,
    /// Whether Buddy's voice reaches the fed microphone (laptop speakers)
    /// or not (a headset).
    echo_on: Arc<AtomicBool>,
    /// What the harness did, when (for `--keep-audio`).
    marks: Mutex<Vec<(Instant, String)>>,
    /// Each question asked: when its key went down, and its words.
    asked: Mutex<Vec<(Instant, Arc<str>)>>,
    started: Instant,
    _loopback: Mic,
    speaker: String,
    /// Cues found, set aside when looking for Buddy's voice.
    cues: Vec<(Instant, Instant)>,
}

/// One question asked with the talk key.
/// A question to ask: its words and their speech.
#[derive(Clone)]
struct Question {
    text: Arc<str>,
    pcm: Arc<Vec<i16>>,
}

impl Question {
    fn new(text: &str) -> Result<Self, String> {
        Ok(Self {
            text: text.into(),
            pcm: Arc::new(speech(text)?),
        })
    }
}

/// How many of `asked`'s words Gemini's transcript of the turn has (0..1).
/// The transcript of synthesized speech is close but not exact ("calm" is
/// often heard "com"), so a turn counts as heard wrong only well below 1.
fn heard_share(asked: &str, heard: &str) -> f64 {
    let words = |t: &str| -> Vec<String> {
        t.split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.len() > 2)
            .map(str::to_lowercase)
            .collect()
    };
    let asked = words(asked);
    let heard = words(heard);
    if asked.is_empty() {
        return 1.0;
    }
    asked.iter().filter(|w| heard.contains(w)).count() as f64 / asked.len() as f64
}

/// Below this share of the asked words, a turn's transcript is of some other
/// question. Gemini's transcripts of these questions were word for word in
/// the runs so far; every share is in the results, to check this floor.
const HEARD_FLOOR: f64 = 0.4;

#[derive(Debug, Clone, Copy)]
struct Asked {
    said: Spoken,
    /// Buddy's first sound after the question (cues aside).
    answer: Option<Instant>,
}

impl Rig {
    async fn start(
        voice: &Voice,
        key: &str,
        usage: &Path,
        transcripts: Option<PathBuf>,
    ) -> Result<Self, String> {
        let supervisor = Arc::new(Supervisor::new());
        let stops: Arc<Mutex<Vec<(Instant, StopReason)>>> = Arc::default();
        let s = stops.clone();
        supervisor.on_stop("acceptance", move |r| {
            s.lock().unwrap().push((Instant::now(), r))
        });
        let notes: Arc<Mutex<Vec<(Instant, Note)>>> = Arc::default();
        let (watch, mut watched) = mpsc::unbounded_channel::<Note>();
        let n = notes.clone();
        tokio::spawn(async move {
            while let Some(note) = watched.recv().await {
                n.lock().unwrap().push((Instant::now(), note));
            }
        });
        let running = talk::start(
            voice,
            key,
            usage,
            transcripts,
            Some(supervisor.clone()),
            Ears::Fed,
            Some(watch),
            None,
        )?;
        let feed = running.feed();
        let played: Arc<Mutex<Timeline>> = Arc::default();
        let echo: Arc<Mutex<VecDeque<i16>>> = Arc::default();
        let (p, e) = (played.clone(), echo.clone());
        let loopback = Mic::start(
            MicConfig {
                source: Source::Loopback,
                processing: Processing::Default,
                ..MicConfig::default()
            },
            move |f| {
                {
                    let mut e = e.lock().unwrap();
                    e.extend(f.pcm.iter().map(|&v| (f64::from(v) * ECHO_GAIN) as i16));
                    // The feeder takes 20 ms each 20 ms; anything more
                    // than 100 ms waiting is drift, and the echo would lag.
                    while e.len() > 1600 {
                        e.pop_front();
                    }
                }
                p.lock()
                    .unwrap()
                    .push_frame(f.captured_at, f.pcm, f.after_gap);
            },
        )
        .map_err(|e| format!("loopback of the speaker: {e}"))?;
        let speaker = loopback.info().device.name;
        let (says, rx) = mpsc::unbounded_channel();
        let quit = Arc::new(AtomicBool::new(false));
        let echo_levels: Arc<Mutex<Vec<f64>>> = Arc::default();
        let heard: Arc<Mutex<Timeline>> = Arc::default();
        let echo_on = Arc::new(AtomicBool::new(true));
        let hold = Duration::from_millis(u64::from(voice.talk_hold_ms));
        let feeder = feeder(
            feed.clone(),
            hold,
            rx,
            Wires {
                echo,
                echo_levels: echo_levels.clone(),
                heard: heard.clone(),
                echo_on: echo_on.clone(),
                quit: quit.clone(),
            },
        );
        Ok(Self {
            running: Some(running),
            supervisor,
            feed,
            says,
            played,
            notes,
            stops,
            echo_levels,
            quit,
            feeder: Some(feeder),
            heard,
            echo_on,
            marks: Mutex::default(),
            asked: Mutex::default(),
            started: Instant::now(),
            _loopback: loopback,
            speaker,
            cues: Vec::new(),
        })
    }

    async fn say(&self, pcm: &Arc<Vec<i16>>, key: bool) -> Spoken {
        self.say_with(pcm, key, Duration::ZERO).await
    }

    async fn say_with(&self, pcm: &Arc<Vec<i16>>, key: bool, early: Duration) -> Spoken {
        let (done, rx) = oneshot::channel();
        let _ = self.says.send(Say {
            pcm: pcm.clone(),
            key,
            early,
            done,
        });
        let s = rx.await.expect("the feeder runs");
        let what = if key { "question" } else { "spoken, no key" };
        let mut m = self.marks.lock().unwrap();
        if let Some(d) = s.down {
            m.push((d, format!("key down ({what})")));
        }
        if let Some(t) = s.talking {
            m.push((t, "talk turn starts (Talk::Start sent)".into()));
        }
        m.push((s.start, format!("words start ({what})")));
        m.push((s.end, format!("words end ({what})")));
        if let Some(r) = s.released {
            m.push((r, "key released".into()));
        }
        s
    }

    /// What the speaker still has to play.
    fn pending(&self) -> Duration {
        self.running
            .as_ref()
            .map_or(Duration::ZERO, talk::Running::pending)
    }

    fn mark(&self, at: Instant, what: impl Into<String>) {
        self.marks.lock().unwrap().push((at, what.into()));
    }

    /// Writes what was played and heard, and every mark and note, timed
    /// from the run's start: for finding out why a trial failed.
    fn dump(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let end = Instant::now();
        let len = end - self.started;
        write_wav(
            &dir.join("loopback.wav"),
            &self.played.lock().unwrap().span(self.started, len),
        )?;
        write_wav(
            &dir.join("mic.wav"),
            &self.heard.lock().unwrap().span(self.started, len),
        )?;
        let at = |t: Instant| ms_between(self.started, t).round();
        let mut ev: Vec<(f64, String)> = self
            .marks
            .lock()
            .unwrap()
            .iter()
            .map(|(t, w)| (at(*t), w.clone()))
            .collect();
        for (t, n) in self.notes.lock().unwrap().iter() {
            let mut d = format!("note: {n:?}");
            d.truncate(300);
            ev.push((at(*t), d));
        }
        for (t, r) in self.stops.lock().unwrap().iter() {
            ev.push((at(*t), format!("supervisor stop: {r:?}")));
        }
        for (a, b) in &self.cues {
            ev.push((at(*a), format!("cue found ({:.0} ms)", ms_between(*a, *b))));
        }
        ev.sort_by(|a, b| a.0.total_cmp(&b.0));
        let lines: Vec<Value> = ev
            .into_iter()
            .map(|(t, w)| json!({"ms": t, "what": w}))
            .collect();
        std::fs::write(
            dir.join("events.json"),
            serde_json::to_string_pretty(&lines).unwrap_or_default(),
        )
    }

    /// Buddy's first sound after `after`, within `within`: cues are found,
    /// set aside and looked past.
    async fn first_voice(&mut self, after: Instant, within: Duration) -> Option<Instant> {
        let give_up = Instant::now() + within;
        while Instant::now() < give_up {
            tokio::time::sleep(Duration::from_millis(40)).await;
            let now = Instant::now();
            let found = self
                .played
                .lock()
                .unwrap()
                .first_sound(after, now, &self.cues);
            let Some(c) = found else { continue };
            // Let the whole of a cue arrive before judging it.
            tokio::time::sleep_until((c + Duration::from_millis(160)).into()).await;
            let p = self.played.lock().unwrap();
            let from = c - Duration::from_millis(20);
            let to = c + Duration::from_millis(140);
            let cue_at = p
                .find(&cue(true), from, to)
                .or_else(|| p.find(&cue(false), from, to));
            drop(p);
            // A cue counts only where the sound began; anything else
            // there is Buddy's voice.
            match cue_at {
                Some((at, _)) if ms_between(c, at).abs() <= 10.0 => {
                    self.cues.push((at, at + cue_len()));
                }
                _ => return Some(c),
            }
        }
        None
    }

    /// Asks with the talk key and waits for the answer's first sound.
    async fn ask(&mut self, q: &Question) -> Asked {
        self.ask_with(q, Duration::ZERO).await
    }

    /// Asks, letting go of the key `early` before the words end.
    async fn ask_with(&mut self, q: &Question, early: Duration) -> Asked {
        let said = self.say_with(&q.pcm, true, early).await;
        if let Some(d) = said.down {
            self.asked.lock().unwrap().push((d, q.text.clone()));
        }
        let answer = self.first_voice(said.end, Duration::from_secs(20)).await;
        Asked { said, answer }
    }

    /// Waits until `at`, then tells whether Buddy was making sound in the
    /// 300 ms before.
    async fn speaking_at(&self, at: Instant) -> bool {
        self.sounding(at, Duration::from_millis(300)).await
    }

    /// Whether Buddy's voice (cues aside) sounded in the `span` before `at`,
    /// once loopback has caught up.
    async fn sounding(&self, at: Instant, span: Duration) -> bool {
        tokio::time::sleep_until((at + Duration::from_millis(60)).into()).await;
        self.played
            .lock()
            .unwrap()
            .first_sound(at - span, at, &self.cues)
            .is_some()
    }

    /// Notes seen after `after`.
    /// Waits until the speaker has been quiet but for Buddy's cues for
    /// `quiet`; false if that doesn't happen within `within`: something
    /// else is playing, and every timing taken from the loopback would be
    /// wrong (measured: a run with other sound playing for its first 26 s
    /// failed both barge-ins on sound that wasn't Buddy's).
    async fn wait_quiet(&self, quiet: Duration, within: Duration) -> bool {
        let give_up = Instant::now() + within;
        let from = Instant::now();
        loop {
            let now = Instant::now();
            if now >= from + quiet {
                let p = self.played.lock().unwrap();
                if p.first_sound(now - quiet, now, &self.cues).is_none() {
                    return true;
                }
            }
            if now > give_up {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    fn notes_after(&self, after: Instant) -> Vec<Note> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, _)| *t > after)
            .map(|(_, n)| n.clone())
            .collect()
    }

    /// Waits for the turn record of a turn that began after `after`.
    async fn turn_after(
        &self,
        after: Instant,
        within: Duration,
    ) -> Option<buddy_voice::agent::TurnRecord> {
        let give_up = Instant::now() + within;
        while Instant::now() < give_up {
            if let Some(t) = self
                .notes
                .lock()
                .unwrap()
                .iter()
                .find_map(|(at, n)| match n {
                    Note::Turn(t) if *at > after && t.pressed >= after => Some(t.clone()),
                    _ => None,
                })
            {
                return Some(t);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        None
    }

    async fn finish(mut self) {
        self.quit.store(true, Ordering::Relaxed);
        if let Some(f) = self.feeder.take() {
            let _ = f.join();
        }
        if let Some(r) = self.running.take() {
            r.quit().await;
        }
    }
}

/// What the stories and the fill-in questions are about.
const TOPICS: &[&str] = &[
    "a lighthouse keeper",
    "a lost kite",
    "a baker who wakes up early",
    "a city of bridges",
    "a fox learning to swim",
    "an old train station",
    "a robot gardener",
    "a desert well",
    "a forgotten library",
    "a fishing village",
    "a clockmaker",
    "a mountain road",
    "a paper boat",
    "a winter market",
    "a beekeeper",
    "a night ferry",
    "a mapmaker",
    "a garden on a roof",
    "a violin repairer",
    "a snowed-in cabin",
    "a postman on an island",
    "a tea farm",
    "a balloon festival",
    "a bicycle courier",
    "an orchard in autumn",
    "a radio operator",
    "a glassblower",
    "a river delta",
    "a museum guard",
    "a kite maker",
    "a salt marsh",
    "a rainy bus ride",
    "a carpenter's apprentice",
    "a stargazer",
    "a lantern festival",
    "a ship's cook",
    "a weaver",
    "a field of sunflowers",
    "a deep-sea diver",
    "a quiet bookshop",
    "a potter",
    "a mountain hut",
    "a tram driver",
    "a shepherd",
    "a street musician",
    "a printing press",
    "an ice-cream van",
    "a canal boat",
    "a tailor",
    "a wind farm",
    "a harbour at dawn",
    "a tree house",
];

/// Requests whose answers take a while (barge-in, stop and cut trials).
fn story(i: usize) -> String {
    const HOW: &[&str] = &[
        "in about eighty words",
        "for a child, in about eighty words",
        "set at night, in about eighty words",
    ];
    format!(
        "Tell me a calm story about {}, {}.",
        TOPICS[i % TOPICS.len()],
        HOW[(i / TOPICS.len()) % HOW.len()]
    )
}

/// Ordinary questions with short answers (filling the run to 10 minutes).
fn plain(i: usize) -> String {
    const Q: &[&str] = &[
        "What is the capital of Canada? One sentence.",
        "How many legs does a spider have? One sentence.",
        "What is the boiling point of water in Fahrenheit? One sentence.",
        "Name a fruit that is yellow. One sentence.",
        "How many minutes are in two hours? One sentence.",
        "What colour do you get by mixing blue and yellow? One sentence.",
        "Which planet is closest to the sun? One sentence.",
        "How do I stop a dripping tap? Two sentences.",
        "What is a good name for a cat? One sentence.",
        "How many days are in a leap year? One sentence.",
    ];
    // Every question different: Gemini given byte-identical audio of a
    // question it already answered transcribed it as its own answer and
    // said "That's correct" (2 of 7 repeats in a run), which a person
    // never causes.
    match i.checked_sub(Q.len()) {
        None => Q[i].to_owned(),
        Some(j) if j < TOPICS.len() => {
            format!(
                "Give me one interesting fact about {}. One sentence.",
                TOPICS[j]
            )
        }
        Some(j) => format!(
            "Why might someone enjoy {}? One sentence.",
            TOPICS[(j - TOPICS.len()) % TOPICS.len()]
        ),
    }
}

/// How many different fill-in questions there are.
fn plains_len() -> usize {
    10 + 2 * TOPICS.len()
}

/// `buddy voice accept use`.
pub fn live(
    voice: &Voice,
    usage: &Path,
    transcripts: Option<PathBuf>,
    trials: u32,
    fill_minutes: u64,
    keep_audio: Option<PathBuf>,
    stop_trials: bool,
) -> ExitCode {
    let Some(key) = crate::voice::stored_key() else {
        return ExitCode::FAILURE;
    };
    let mut voice = voice.clone();
    // The run measures the stop word, whatever buddy.toml says.
    voice.stop_word = true;
    let n = trials as usize;
    println!("Preparing the spoken questions with Windows' offline voice...");
    let prep = || -> Result<_, String> {
        // Each request different, so Gemini never answers from an earlier
        // one: enough for every trial plus the ones skipped.
        let stories: Vec<Question> = (0..(6 * n + 10))
            .map(|i| Question::new(&story(i)))
            .collect::<Result<_, _>>()?;
        let plains: Vec<Question> = (0..plains_len())
            .map(|i| Question::new(&plain(i)))
            .collect::<Result<_, _>>()?;
        let stop = Arc::new(speech("Stop.")?);
        let last_words: Vec<(Question, &str)> = LAST_WORDS
            .iter()
            .take(EARLY_TRIALS)
            .map(|w| {
                Ok((
                    Question::new(&format!("Say back only this word: {w}."))?,
                    *w,
                ))
            })
            .collect::<Result<_, String>>()?;
        let remember =
            Question::new("Remember this code word for later: amber falcon. Just say okay.")?;
        let recall = Question::new(
            "What was the code word I asked you to remember? Answer with only the code word.",
        )?;
        Ok((stories, plains, stop, remember, recall, last_words))
    };
    let (stories, plains, stop_pcm, remember, recall, last_words) = match prep() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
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
    let result = rt.block_on(async {
        let started = Instant::now();
        let mut rig = Rig::start(&voice, key.expose(), usage, transcripts.clone()).await?;
        println!(
            "Buddy is running fed; timing on the loopback of {:?}. Keep other sound off.",
            rig.speaker
        );
        // Let the speaker and the stop word settle, and check nothing else
        // is playing.
        if !rig.wait_quiet(Duration::from_secs(2), Duration::from_secs(20)).await {
            let speaker = rig.speaker.clone();
            rig.finish().await;
            return Err(format!(
                "other sound is playing on {speaker:?} (2 s of quiet never came in 20 s). Turn it off and run again: timings are read from what the speaker plays."
            ));
        }
        let mut latencies: Vec<f64> = Vec::new();
        let mut from_release: Vec<f64> = Vec::new();
        let mut record_latency = |a: &Asked| {
            if let Some(x) = a.answer {
                latencies.push(ms_between(a.said.end, x));
                if let Some(r) = a.said.released {
                    from_release.push(ms_between(r, x));
                }
            }
        };
        // The conversation's memory, checked after the cuts.
        println!("Warm-up: a code word to remember...");
        let a = rig.ask(&remember).await;
        record_latency(&a);
        rig.turn_after(a.said.down.expect("keyed"), Duration::from_secs(20)).await;
        let mut stories_used = 0usize;
        let mut next_story = || {
            stories_used += 1;
            stories[stories_used % stories.len()].clone()
        };
        // A pseudo-random wait into an answer, so presses, words and cuts
        // land at different points of it.
        let spread = |i: usize, base: u64, width: u64| Duration::from_millis(base + (i as u64 * 373) % width);
        let near = Duration::from_millis(150);

        // Barge-in: each question's press comes while the last answer plays.
        println!("Barge-in: {n} presses while Buddy speaks...");
        let mut barge: Vec<Value> = Vec::new();
        let mut skipped = 0u32;
        let mut prev = rig.ask(&next_story()).await;
        record_latency(&prev);
        let mut tries = 0usize;
        while barge.len() < n && tries < 3 * n {
            tries += 1;
            let first = match prev.answer {
                Some(f) if rig.speaking_at(f + spread(tries, 800, 1200)).await => f,
                _ => {
                    // No answer, or it ended first: nothing to talk over.
                    skipped += 1;
                    prev = rig.ask(&next_story()).await;
                    record_latency(&prev);
                    continue;
                }
            };
            let _ = first;
            let next = rig.ask(&next_story()).await;
            record_latency(&next);
            let (down, talking) = (next.said.down.expect("keyed"), next.said.talking.expect("keyed"));
            let interrupted = rig
                .turn_after(prev.said.down.expect("keyed"), Duration::from_secs(1))
                .await
                .map(|t| format!("{:?}", t.outcome));
            let p = rig.played.lock().unwrap();
            // Buddy must have been speaking when the turn started.
            let valid = p.first_sound(talking - near, talking, &rig.cues).is_some();
            let cue_at = p.find(&cue(true), talking, talking + Duration::from_millis(700)).map(|c| c.0);
            let mut except = rig.cues.clone();
            if let Some(c) = cue_at {
                except.push((c, c + cue_len()));
            }
            let window_end = cue_at.unwrap_or(talking + Duration::from_millis(700));
            let voice_end = p.last_sound(talking - Duration::from_secs(2), window_end, &except);
            let after_cue = cue_at.map_or(window_end, |c| c + cue_len());
            // Nothing of the old answer may sound after the cut, up to the
            // end of the new question.
            let leftover = p.first_sound(after_cue, next.said.end, &except);
            drop(p);
            prev = next;
            if !valid {
                skipped += 1;
                continue;
            }
            let silent = voice_end.map_or(0.0, |e| ms_between(talking, e).max(0.0));
            let from_down = voice_end.map_or(0.0, |e| ms_between(down, e).max(0.0));
            let pass = leftover.is_none() && silent <= ms(BARGE_IN_WITHIN);
            println!(
                "  {:>2}: silent {silent:>4.0} ms after the talk turn began ({from_down:>4.0} ms after the key went down){}{}",
                barge.len() + 1,
                if cue_at.is_none() { "; no cue found" } else { "" },
                if leftover.is_some() { "; SOUND AFTER THE CUT" } else { "" }
            );
            barge.push(json!({
                "trial": barge.len() + 1, "silent_ms": silent, "from_key_down_ms": from_down,
                "cue_found": cue_at.is_some(), "sound_after": leftover.is_some(),
                "interrupted_turn": interrupted, "pass": pass,
            }));
        }

        // Spoken stop, no key, over Buddy's own voice: first with its
        // echo as the laptop's own speakers give it, then with none (a
        // headset).
        let mut stops: Vec<Value> = Vec::new();
        let mut stop_windows: Vec<(Instant, Instant)> = Vec::new();
        let setups: &[(&str, bool)] = if stop_trials {
            &[("laptop speakers", true), ("headset", false)]
        } else {
            println!("Stop word: trials left out (set aside); false stops still counted.");
            &[]
        };
        for &(setup, echo) in setups {
            rig.echo_on.store(echo, Ordering::Relaxed);
            println!("Stop word ({setup}): {n} times \"stop\" while Buddy speaks...");
            let mut done = 0usize;
            let mut tries = 0usize;
            while done < n && tries < 3 * n {
                tries += 1;
                let a = rig.ask(&next_story()).await;
                record_latency(&a);
                let Some(first) = a.answer else {
                    skipped += 1;
                    continue;
                };
                if !rig.speaking_at(first + spread(tries, 1000, 1000)).await {
                    skipped += 1;
                    continue;
                }
                let w = rig.say(&stop_pcm, false).await;
                stop_windows.push((w.start, w.end + Duration::from_secs(3)));
                tokio::time::sleep_until((w.end + Duration::from_secs(3)).into()).await;
                let valid = rig.played.lock().unwrap().first_sound(w.start - near, w.start, &rig.cues).is_some();
                if !valid {
                    skipped += 1;
                    continue;
                }
                let stopped = rig
                    .stops
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(t, r)| *t > w.start && *r == StopReason::Word)
                    .map(|(t, _)| *t);
                let verdicts: Vec<String> = rig
                    .notes_after(w.start)
                    .iter()
                    .filter_map(|n| match n {
                        Note::StopWord { verdict, .. } => Some(format!("{verdict:?}")),
                        _ => None,
                    })
                    .collect();
                let voice_end = rig.played.lock().unwrap().last_sound(
                    w.start - Duration::from_secs(1),
                    w.end + Duration::from_secs(3),
                    &rig.cues,
                );
                let silent = voice_end.map_or(0.0, |e| ms_between(w.end, e).max(0.0));
                let heard = stopped.map(|t| ms_between(w.end, t));
                let pass = stopped.is_some() && silent <= ms(STOP_WITHIN);
                done += 1;
                println!(
                    "  {done:>2}: {} silent {silent:>4.0} ms after the word{}",
                    match heard {
                        Some(h) => format!("stopped {h:>4.0} ms after the word,"),
                        None => "NOT STOPPED,".into(),
                    },
                    if verdicts.is_empty() { String::new() } else { format!(" (judged {})", verdicts.join(", ")) }
                );
                stops.push(json!({
                    "setup": setup, "trial": done, "stopped_ms": heard, "silent_ms": silent,
                    "verdicts": verdicts, "pass": pass,
                }));
            }
        }
        rig.echo_on.store(true, Ordering::Relaxed);

        // Cuts while the answer is still arriving: resumed, the answer
        // goes on (or, if Gemini lacks the turn, is asked again), the
        // conversation kept, and no answer twice.
        let n_cuts = (n / 2).max(1);
        println!("Cuts: the connection cut {n_cuts} times while an answer arrives...");
        let mut cuts: Vec<Value> = Vec::new();
        let mut tries = 0usize;
        while cuts.len() < n_cuts && tries < 3 * n_cuts {
            tries += 1;
            let a = rig.ask(&next_story()).await;
            record_latency(&a);
            let Some(first) = a.answer else {
                skipped += 1;
                continue;
            };
            tokio::time::sleep_until((first + spread(tries, 50, 300)).into()).await;
            let cut_at = Instant::now();
            rig.mark(cut_at, "cut");
            rig.feed.cut();
            let give_up = Instant::now() + Duration::from_secs(30);
            let connected = loop {
                let at = rig.notes.lock().unwrap().iter().find_map(|(t, n)| {
                    (*t > cut_at && matches!(n, Note::Connected { .. })).then_some(*t)
                });
                if at.is_some() || Instant::now() > give_up {
                    break at;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            };
            let turn = rig.turn_after(a.said.down.expect("keyed"), Duration::from_secs(40)).await;
            // Let the speaker finish what it was given.
            tokio::time::sleep(Duration::from_millis(500) + rig.pending()).await;
            let went_on = turn
                .as_ref()
                .is_some_and(|t| t.notes.iter().any(|n| n.contains("Gemini went on")));
            let asked_again = turn
                .as_ref()
                .is_some_and(|t| t.notes.iter().any(|n| n.contains("asked again")));
            let seen: Vec<String> = rig
                .notes_after(cut_at)
                .iter()
                .filter_map(|n| match n {
                    Note::Connected { resumed, .. } => Some(format!("connected (resumed: {resumed})")),
                    Note::ContextLost => Some("CONTEXT LOST".into()),
                    Note::Lost(w) => Some(format!("LOST: {w}")),
                    Note::Reconnecting { attempt, .. } => Some(format!("reconnecting {attempt}")),
                    _ => None,
                })
                .collect();
            if !went_on && !asked_again {
                // Gemini had finished sending before the cut: not this test.
                skipped += 1;
                println!("     (cut after the answer had fully arrived; not counted)");
                continue;
            }
            let resumed = seen.iter().any(|s| s == "connected (resumed: true)");
            let lost = seen.iter().any(|s| s.starts_with("CONTEXT") || s.starts_with("LOST"));
            let answered = turn.as_ref().is_some_and(|t| t.outcome == Outcome::Answered);
            let resume_ms = connected.map(|c| ms_between(cut_at, c));
            // The silence the person hears: the longest pause in Buddy's
            // voice from the cut to the end of the answer.
            let gap_ms = rig
                .played
                .lock()
                .unwrap()
                .longest_silence(cut_at, Instant::now() - Duration::from_millis(400), &rig.cues)
                .map(ms);
            println!(
                "  {:>2}: {}; resumed in {}; {}; longest silence {}; {}",
                cuts.len() + 1,
                seen.join(", "),
                resume_ms.map_or("NEVER".into(), |g| format!("{g:.0} ms")),
                if went_on { "Gemini went on" } else { "asked again" },
                gap_ms.map_or("-".into(), |g| format!("{g:.0} ms")),
                turn.as_ref().map_or("NO TURN RECORD".into(), |t| format!("{:?}", t.outcome))
            );
            cuts.push(json!({
                "trial": cuts.len() + 1, "events": seen, "resumed": resumed,
                "resume_ms": resume_ms, "went_on": went_on, "asked_again": asked_again,
                "longest_silence_ms": gap_ms,
                "outcome": turn.as_ref().map(|t| format!("{:?}", t.outcome)),
                "pass": resumed && !lost && answered,
            }));
        }
        // Stop mid-answer (the stop hotkey's path), then a new question,
        // right away (Gemini still sending the stopped answer) or after a
        // few seconds: Buddy silent at once, nothing of the stopped answer
        // heard again, and the new question answered promptly.
        println!("Stop, then ask: {n} stops mid-answer, each followed by a new question...");
        let mut after_stop: Vec<Value> = Vec::new();
        let mut tries = 0usize;
        while after_stop.len() < n && tries < 3 * n {
            tries += 1;
            let a = rig.ask(&next_story()).await;
            record_latency(&a);
            let Some(first) = a.answer else {
                skipped += 1;
                continue;
            };
            if !rig.speaking_at(first + spread(tries, 800, 1500)).await {
                skipped += 1;
                continue;
            }
            let stop_at = Instant::now();
            rig.mark(stop_at, "stop (hotkey path)");
            rig.supervisor.stop(StopReason::Hotkey);
            // Alternately: ask at once, or after the stopped answer would
            // have had time to finish arriving.
            let wait = if tries.is_multiple_of(2) { spread(tries, 200, 400) } else { spread(tries, 2500, 2000) };
            tokio::time::sleep(wait).await;
            let next = rig.ask(&next_story()).await;
            // A whole story can run past 20 s from the key going down.
            let turn = rig.turn_after(next.said.down.expect("keyed"), Duration::from_secs(45)).await;
            let (valid, voice_end, came_back) = {
                let p = rig.played.lock().unwrap();
                let valid = p.first_sound(stop_at - near, stop_at, &rig.cues).is_some();
                let voice_end = p.last_sound(stop_at - Duration::from_secs(1), (stop_at + Duration::from_millis(600)).min(next.said.down.expect("keyed")), &rig.cues);
                // From just after the stop until the new question's key, nothing
                // may sound: no part of the stopped answer coming back.
                let came_back = p.first_sound(stop_at + Duration::from_millis(200), next.said.down.expect("keyed"), &rig.cues);
                (valid, voice_end, came_back)
            };
            if !valid {
                skipped += 1;
                continue;
            }
            let silent = voice_end.map_or(0.0, |e| ms_between(stop_at, e).max(0.0));
            let answer_ms = match (next.said.released, next.answer) {
                (Some(r), Some(x)) => Some(ms_between(r, x)),
                _ => None,
            };
            let answered = turn.as_ref().is_some_and(|t| t.outcome == Outcome::Answered);
            let pass = silent <= ms(BARGE_IN_WITHIN)
                && came_back.is_none()
                && answered
                && answer_ms.is_some_and(|m| m <= ms(AFTER_STOP_WITHIN));
            // Not counted in the ordinary latency: reported on its own.
            println!(
                "  {:>2}: silent {silent:>4.0} ms after the stop; asked {:>4.0} ms later; answer began {} after the release{}{}",
                after_stop.len() + 1,
                ms(wait),
                answer_ms.map_or("NEVER".into(), |m| format!("{m:.0} ms")),
                if came_back.is_some() { "; THE STOPPED ANSWER CAME BACK" } else { "" },
                if answered { "" } else { "; NOT ANSWERED" },
            );
            after_stop.push(json!({
                "trial": after_stop.len() + 1, "silent_ms": silent, "asked_after_ms": ms(wait),
                "answer_ms": answer_ms, "came_back": came_back.is_some(),
                "outcome": turn.as_ref().map(|t| format!("{:?}", t.outcome)),
                "notes": turn.as_ref().map(|t| t.notes.clone()).unwrap_or_default(),
                "pass": pass,
            }));
            tokio::time::sleep(Duration::from_millis(300) + rig.pending()).await;
        }
        // The key let go while the last word still sounds, as people do:
        // Gemini must still get the whole word.
        println!("Early release: {} questions, the key let go {} ms before the last word ends...", last_words.len(), ms(RELEASE_EARLY));
        let mut early: Vec<Value> = Vec::new();
        for (q, word) in &last_words {
            let a = rig.ask_with(q, RELEASE_EARLY).await;
            let turn = rig.turn_after(a.said.down.expect("keyed"), Duration::from_secs(20)).await;
            let (heard, said, tail) = turn
                .as_ref()
                .map(|t| (t.heard.to_lowercase(), t.said.to_lowercase(), t.tail_ms))
                .unwrap_or_default();
            let got_heard = heard.contains(word);
            let got_said = said.contains(word);
            println!(
                "  {:>2}: {word}: {} in your words, {} in Buddy's; {}",
                early.len() + 1,
                if got_heard { "heard" } else { "MISSING" },
                if got_said { "said" } else { "NOT said" },
                tail.map_or("nothing sent after the release".into(), |t| format!("{t} ms sent after the release"))
            );
            early.push(json!({
                "word": word, "heard": heard, "said": said, "tail_ms": tail,
                "pass": got_heard && got_said,
            }));
            tokio::time::sleep(Duration::from_millis(500) + rig.pending()).await;
        }
        println!("Memory: asking for the code word...");
        let a = rig.ask(&recall).await;
        record_latency(&a);
        let said = rig
            .turn_after(a.said.down.expect("keyed"), Duration::from_secs(20))
            .await
            .map(|t| t.said)
            .unwrap_or_default();
        let lower = said.to_lowercase();
        let kept = lower.contains("amber") && lower.contains("falcon");
        println!("  Buddy said {said:?}: {}", if kept { "kept" } else { "NOT KEPT" });

        // Ordinary turns until the run has lasted long enough for the
        // false-stop count.
        let mut i = 0usize;
        while started.elapsed() < Duration::from_secs(fill_minutes * 60) {
            let Some(q) = plains.get(i) else {
                println!("  (no more different questions; the run ends here)");
                break;
            };
            let a = rig.ask(q).await;
            record_latency(&a);
            if let Some(d) = a.said.down {
                rig.turn_after(d, Duration::from_secs(20)).await;
            }
            tokio::time::sleep(Duration::from_millis(800)).await;
            i += 1;
        }
        let ran = started.elapsed();
        let buddy_spoke = {
            let p = rig.played.lock().unwrap();
            p.sound_secs(started, Instant::now())
        };
        let false_stops: Vec<f64> = rig
            .stops
            .lock()
            .unwrap()
            .iter()
            .filter(|(t, r)| *r == StopReason::Word && !stop_windows.iter().any(|(a, b)| t >= a && t <= b))
            .map(|(t, _)| (*t - started).as_secs_f64())
            .collect();
        // Gemini's stop tool, called unasked, would be a false stop too.
        let tool_stops: Vec<f64> = rig
            .stops
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, r)| *r == StopReason::Tool)
            .map(|(t, _)| (*t - started).as_secs_f64())
            .collect();
        let verdict_counts = {
            let notes = rig.notes.lock().unwrap();
            let count = |v: StopWordVerdict| {
                notes
                    .iter()
                    .filter(|(_, n)| matches!(n, Note::StopWord { verdict, .. } if *verdict == v))
                    .count()
            };
            json!({"stop": count(StopWordVerdict::Stop), "while_talking": count(StopWordVerdict::WhileTalking), "echo": count(StopWordVerdict::Echo)})
        };
        let records: Vec<buddy_voice::agent::TurnRecord> = rig
            .notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(_, n)| match n {
                Note::Turn(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        let turns = records.len();
        // Each asked question against Gemini's transcript of its turn: a
        // turn that heard some other question means questions and answers
        // have slipped (e.g. one asked twice after a cut).
        let heard: Vec<Value> = {
            let asked = rig.asked.lock().unwrap();
            asked
                .iter()
                .map(|(down, text)| {
                    let t = records.iter().find(|t| t.pressed >= *down - Duration::from_millis(50) && !t.follow_up);
                    let got = t.map(|t| t.heard.clone()).unwrap_or_default();
                    let share = heard_share(text, &got);
                    json!({"asked": &**text, "heard": got, "share": share, "pass": share >= HEARD_FLOOR})
                })
                .collect()
        };
        // Gemini speaking unasked: with no non-blocking tools here, only a
        // question answered twice does that.
        let unasked: Vec<String> = records
            .iter()
            .filter(|t| t.follow_up)
            .map(|t| t.said.chars().take(80).collect())
            .collect();
        // The agent's own measure (from the release to the first answer
        // audio handed to the speaker), for comparison with the loopback.
        let agent_answer_ms: Vec<i64> = records.iter().filter_map(|t| t.answer_ms).collect();
        let echo = quantile(&rig.echo_levels.lock().unwrap(), 0.5);
        if let Some(dir) = &keep_audio {
            match rig.dump(dir) {
                Ok(()) => println!("Audio and events kept in {}", dir.display()),
                Err(e) => eprintln!("buddy: could not keep the audio: {e}"),
            }
        }
        let stretches = rig.played.lock().unwrap().stretches;
        rig.finish().await;
        Ok::<_, String>(json!({
            "wanted": {"barge_in": n, "stop": if stop_trials { n } else { 0 }, "cuts": n_cuts, "after_stop": n, "early_release": EARLY_TRIALS},
            "echo_gain": ECHO_GAIN,
            "skipped_trials": skipped,
            "talk_hold_ms": voice.talk_hold_ms,
            "tool_stops_at_s": tool_stops,
            "ran_s": ran.as_secs_f64(),
            "buddy_spoke_s": buddy_spoke,
            "turns": turns,
            "unasked": unasked,
            "heard": heard,
            "agent_answer_ms": agent_answer_ms,
            "loopback_stretches": stretches,
            "barge_in": barge,
            "stop": stops,
            "cuts": cuts,
            "after_stop": after_stop,
            "early_release": early,
            "memory": {"said": said, "kept": kept},
            "false_stops_at_s": false_stops,
            "stop_word_verdicts": verdict_counts,
            "latency_ms": {"from_speech_end": latencies, "from_release": from_release},
            "fed_echo_median_dbfs": echo,
        }))
    });
    match result {
        Ok(r) => report(&r, "use"),
        Err(e) => {
            eprintln!("buddy: {e}");
            ExitCode::FAILURE
        }
    }
}

/// 16 kHz mono 16-bit WAV.
fn write_wav(path: &Path, pcm: &[i16]) -> std::io::Result<()> {
    let data = (pcm.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + pcm.len() * 2);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&measure::RATE.to_le_bytes());
    b.extend_from_slice(&(measure::RATE * 2).to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for v in pcm {
        b.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, b)
}

/// Prints the pass lines and writes the results.
fn report(r: &Value, part: &str) -> ExitCode {
    let mut failed = false;
    let mut line = |name: &str, ok: bool, what: String| {
        failed |= !ok;
        println!("  {} {name:<26} {what}", if ok { "PASS" } else { "FAIL" });
    };
    println!("\nResults ({part}):");
    let rows = |k: &str| r[k].as_array().cloned().unwrap_or_default();
    let nums =
        |v: &[Value], k: &str| -> Vec<f64> { v.iter().filter_map(|x| x[k].as_f64()).collect() };
    if part == "use" {
        let wanted = |k: &str| r["wanted"][k].as_u64().unwrap_or(0) as usize;
        let barge = rows("barge_in");
        let ok = barge.iter().filter(|b| b["pass"] == true).count();
        let silent = nums(&barge, "silent_ms");
        let down = nums(&barge, "from_key_down_ms");
        line(
            "barge-in",
            ok == wanted("barge_in"),
            format!(
                "{ok}/{} silent within {} ms of the talk turn's start (median {:.0}, max {:.0}); from the key going down: median {:.0}, max {:.0} (includes the {} ms hold)",
                wanted("barge_in"),
                ms(BARGE_IN_WITHIN),
                quantile(&silent, 0.5).unwrap_or(f64::NAN),
                quantile(&silent, 1.0).unwrap_or(f64::NAN),
                quantile(&down, 0.5).unwrap_or(f64::NAN),
                quantile(&down, 1.0).unwrap_or(f64::NAN),
                r["talk_hold_ms"]
            ),
        );
        let stops = rows("stop");
        if wanted("stop") == 0 {
            println!("  ---- stop word       trials left out (set aside)");
        }
        for setup in ["laptop speakers", "headset"]
            .into_iter()
            .filter(|_| wanted("stop") > 0)
        {
            let mine: Vec<Value> = stops
                .iter()
                .filter(|b| b["setup"] == setup)
                .cloned()
                .collect();
            let ok = mine.iter().filter(|b| b["pass"] == true).count();
            let silent = nums(&mine, "silent_ms");
            let stopped = nums(&mine, "stopped_ms");
            line(
                &format!("stop word, {setup}"),
                ok == wanted("stop"),
                format!(
                    "{ok}/{} silent within {} ms of the word (silent: median {:.0}, max {:.0}; stop heard: median {:.0}, {} of {})",
                    wanted("stop"),
                    ms(STOP_WITHIN),
                    quantile(&silent, 0.5).unwrap_or(f64::NAN),
                    quantile(&silent, 1.0).unwrap_or(f64::NAN),
                    quantile(&stopped, 0.5).unwrap_or(f64::NAN),
                    stopped.len(),
                    mine.len()
                ),
            );
        }
        let fs = rows("false_stops_at_s").len();
        let ts = rows("tool_stops_at_s").len();
        line(
            "false stops",
            fs == 0 && ts == 0,
            format!(
                "{fs} by the stop word, {ts} by Gemini's stop tool, over {:.1} min ({:.1} min of Buddy's own voice); verdicts {}",
                r["ran_s"].as_f64().unwrap_or(0.0) / 60.0,
                r["buddy_spoke_s"].as_f64().unwrap_or(0.0) / 60.0,
                r["stop_word_verdicts"]
            ),
        );
        let cuts = rows("cuts");
        let ok = cuts.iter().filter(|b| b["pass"] == true).count();
        let went_on = cuts.iter().filter(|b| b["went_on"] == true).count();
        let gaps = nums(&cuts, "longest_silence_ms");
        let resume = nums(&cuts, "resume_ms");
        line(
            "cuts",
            ok == wanted("cuts") && r["memory"]["kept"] == true,
            format!(
                "{ok}/{} resumed and answered ({went_on} went on, {} asked again); resumed in median {:.0} ms, max {:.0}; longest silence median {:.0} ms, max {:.0}; code word {}",
                wanted("cuts"),
                cuts.len() - went_on,
                quantile(&resume, 0.5).unwrap_or(f64::NAN),
                quantile(&resume, 1.0).unwrap_or(f64::NAN),
                quantile(&gaps, 0.5).unwrap_or(f64::NAN),
                quantile(&gaps, 1.0).unwrap_or(f64::NAN),
                if r["memory"]["kept"] == true {
                    "kept"
                } else {
                    "NOT kept"
                }
            ),
        );
        let after = rows("after_stop");
        let ok = after.iter().filter(|b| b["pass"] == true).count();
        let came_back = after.iter().filter(|b| b["came_back"] == true).count();
        let silent = nums(&after, "silent_ms");
        let answer = nums(&after, "answer_ms");
        let (soon, later): (Vec<&Value>, Vec<&Value>) = after
            .iter()
            .partition(|b| b["asked_after_ms"].as_f64().unwrap_or(0.0) < 1000.0);
        let med = |v: &[&Value]| {
            let xs: Vec<f64> = v.iter().filter_map(|x| x["answer_ms"].as_f64()).collect();
            quantile(&xs, 0.5).unwrap_or(f64::NAN)
        };
        line(
            "stop, then ask",
            ok == wanted("after_stop"),
            format!(
                "{ok}/{} silent within {} ms, nothing of the stopped answer back ({came_back} came back), next answer within {} ms of the release; silent median {:.0}, max {:.0}; answer began median {:.0}, max {:.0} (asked at once: median {:.0}, n={}; asked after 2.5 s or more: median {:.0}, n={})",
                wanted("after_stop"),
                ms(BARGE_IN_WITHIN),
                ms(AFTER_STOP_WITHIN),
                quantile(&silent, 0.5).unwrap_or(f64::NAN),
                quantile(&silent, 1.0).unwrap_or(f64::NAN),
                quantile(&answer, 0.5).unwrap_or(f64::NAN),
                quantile(&answer, 1.0).unwrap_or(f64::NAN),
                med(&soon),
                soon.len(),
                med(&later),
                later.len(),
            ),
        );
        let early = rows("early_release");
        let ok = early.iter().filter(|b| b["pass"] == true).count();
        let tails = nums(&early, "tail_ms");
        line(
            "early release",
            ok == wanted("early_release"),
            format!(
                "{ok}/{} last words heard and said back with the key let go {} ms before the word ended; sent after the release: median {:.0} ms, max {:.0} (n={})",
                wanted("early_release"),
                ms(RELEASE_EARLY),
                quantile(&tails, 0.5).unwrap_or(f64::NAN),
                quantile(&tails, 1.0).unwrap_or(f64::NAN),
                tails.len()
            ),
        );
        let heard = rows("heard");
        let wrong: Vec<&Value> = heard.iter().filter(|h| h["pass"] != true).collect();
        let shares = nums(&heard, "share");
        line(
            "each turn heard its question",
            wrong.is_empty(),
            format!(
                "{}/{} (share of the asked words in Gemini's transcript: min {:.2}, median {:.2}){}",
                heard.len() - wrong.len(),
                heard.len(),
                quantile(&shares, 0.0).unwrap_or(f64::NAN),
                quantile(&shares, 0.5).unwrap_or(f64::NAN),
                wrong
                    .iter()
                    .map(|h| format!("\n        asked {} / heard {}", h["asked"], h["heard"]))
                    .collect::<String>()
            ),
        );
        let unasked = rows("unasked");
        line(
            "no repeats",
            unasked.is_empty(),
            format!(
                "{} answers Gemini gave unasked (a question answered twice): {unasked:?}",
                unasked.len()
            ),
        );
        let lat: Vec<f64> = r["latency_ms"]["from_speech_end"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        let rel: Vec<f64> = r["latency_ms"]["from_release"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        println!(
            "  ---- latency       end of speech → Buddy's first sound: median {:.0} ms, p95 {:.0} ms, n={} (from the release: median {:.0}, p95 {:.0})",
            quantile(&lat, 0.5).unwrap_or(f64::NAN),
            quantile(&lat, 0.95).unwrap_or(f64::NAN),
            lat.len(),
            quantile(&rel, 0.5).unwrap_or(f64::NAN),
            quantile(&rel, 0.95).unwrap_or(f64::NAN)
        );
        let agent: Vec<f64> = r["agent_answer_ms"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_f64).collect())
            .unwrap_or_default();
        println!(
            "  ---- by the agent  release → answer audio handed to the speaker: median {:.0} ms, p95 {:.0} ms, n={}",
            quantile(&agent, 0.5).unwrap_or(f64::NAN),
            quantile(&agent, 0.95).unwrap_or(f64::NAN),
            agent.len()
        );
        println!(
            "  ---- fed echo      Buddy's voice in the fed mic (laptop speakers): median {:.1} dBFS; loopback stretches {}; trials not counted {}",
            r["fed_echo_median_dbfs"].as_f64().unwrap_or(f64::NAN),
            r["loopback_stretches"],
            r["skipped_trials"]
        );
    } else {
        for k in ["always", "on_demand"] {
            let x = &r[k];
            line(k, x["pass"] == true, format!("{x}"));
        }
    }
    match save(r, part) {
        Ok(p) => println!("Written to {}", p.display()),
        Err(e) => eprintln!("buddy: could not write the results: {e}"),
    }
    if failed {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}

fn save(r: &Value, part: &str) -> std::io::Result<PathBuf> {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .ok_or_else(|| std::io::Error::other("no LOCALAPPDATA"))?;
    let dir = base.join("Buddy").join("acceptance");
    std::fs::create_dir_all(&dir)?;
    let (now, _) = buddy_win::clock::now();
    let name = format!("{}-{part}.json", now.rfc3339().replace(':', "-"));
    let path = dir.join(name);
    std::fs::write(&path, serde_json::to_string_pretty(r).unwrap_or_default())?;
    Ok(path)
}

/// One spoken push-to-talk turn on a bare session: what Gemini said, and
/// the events that came with it.
async fn spoken_turn(s: &mut Session, pcm: &[i16]) -> Result<(String, Vec<Event>), String> {
    s.activity_start();
    let mut tick = tokio::time::interval(FRAME);
    for f in pcm.chunks(320) {
        tick.tick().await;
        s.audio(f.iter().flat_map(|v| v.to_le_bytes()).collect());
    }
    s.activity_end();
    let mut said = String::new();
    let mut events = Vec::new();
    loop {
        let e = tokio::time::timeout(Duration::from_secs(30), s.next_event())
            .await
            .map_err(|_| "no answer within 30 s".to_owned())?
            .ok_or("the session ended")?;
        match &e {
            Event::Said(t) => said.push_str(t),
            Event::TurnComplete => return Ok((said, events)),
            Event::Lost(w) => return Err(format!("lost: {w}")),
            _ => {}
        }
        if !matches!(
            e,
            Event::Audio(_) | Event::Said(_) | Event::Heard(_) | Event::Usage { .. }
        ) {
            events.push(e);
        }
    }
}

/// Remember a word, stay quiet `minutes`, ask for it: in one mode.
async fn idle_one(mut cfg: SessionConfig, minutes: u64, remember: &[i16], recall: &[i16]) -> Value {
    cfg.push_to_talk = true;
    let mut s = Session::start(cfg);
    let first = match spoken_turn(&mut s, remember).await {
        Ok(x) => x,
        Err(e) => return json!({"pass": false, "error": e}),
    };
    let quiet_from = Instant::now();
    let mut during: Vec<String> = Vec::new();
    let until = tokio::time::Instant::now() + Duration::from_secs(minutes * 60);
    while let Ok(Some(e)) = tokio::time::timeout_at(until, s.next_event()).await {
        if !matches!(e, Event::Usage { .. }) {
            during.push(format!(
                "{:.0} s: {e:?}",
                quiet_from.elapsed().as_secs_f64()
            ));
        }
    }
    let answer = spoken_turn(&mut s, recall).await;
    s.close().await;
    let (said, at_ask) = match answer {
        Ok(x) => x,
        Err(e) => return json!({"pass": false, "error": e, "during": during}),
    };
    let lower = said.to_lowercase();
    let kept = lower.contains("silver") && lower.contains("otter");
    let at_ask: Vec<String> = at_ask.iter().map(|e| format!("{e:?}")).collect();
    // What matters to the person: the conversation survives the quiet,
    // and Buddy never gives up. How (kept open, resumed, or Google's
    // session discarded and the conversation carried into a fresh one by
    // Buddy) is reported, not judged: Google discards a session after
    // about 9 minutes without a turn whatever Buddy does (measured).
    let everything = || during.iter().chain(&at_ask);
    let gave_up = everything().any(|e| e.contains("Lost("));
    let lost_unrecovered = everything().any(|e| e.contains("ContextLost"))
        && !everything().any(|e| e.contains("Carried"));
    let pass = kept && !gave_up && !lost_unrecovered;
    let how = if everything().any(|e| e.contains("Carried")) {
        "Google discarded the session; Buddy carried the conversation into a fresh one"
    } else if everything().any(|e| e.contains("resumed: true")) {
        "resumed"
    } else if during.is_empty() {
        "kept open"
    } else {
        "other (see the events)"
    };
    json!({
        "pass": pass, "how": how, "said": said.trim(), "kept": kept,
        "first_turn": first.1.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>(),
        "while_quiet": during, "at_the_question": at_ask,
    })
}

/// `buddy voice accept idle`: both connection modes, at once.
pub fn idle(voice: &Voice, usage: &Path, minutes: u64) -> ExitCode {
    let Some(key) = crate::voice::stored_key() else {
        return ExitCode::FAILURE;
    };
    let words = (|| -> Result<_, String> {
        Ok((
            speech("Remember this code word for later: silver otter. Just say okay.")?,
            speech(
                "What was the code word I asked you to remember? Answer with only the code word.",
            )?,
        ))
    })();
    let (remember, recall) = match words {
        Ok(w) => w,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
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
    println!(
        "Idle: two connections (always open; on demand), {minutes} min quiet, then the code word..."
    );
    let r = rt.block_on(async {
        let mk = |mode| {
            let mut c = SessionConfig::new(&voice.model, key.expose(), mode);
            c.system_instruction = Some(talk::SYSTEM.into());
            c.language = Some(voice.language.clone());
            c.usage_file = Some(usage.to_owned());
            c
        };
        let on_demand = Mode::OnDemand {
            keep_open: Duration::from_secs(u64::from(voice.keep_open_seconds)),
        };
        let (a, b) = tokio::join!(
            idle_one(mk(Mode::Always), minutes, &remember, &recall),
            async {
                // Not at the same moment as the other: both count
                // connections in the same usage file.
                tokio::time::sleep(Duration::from_secs(5)).await;
                idle_one(mk(on_demand), minutes, &remember, &recall).await
            }
        );
        json!({"minutes": minutes, "always": a, "on_demand": b})
    });
    report(&r, "idle")
}

#[cfg(test)]
mod tests {
    use super::{HEARD_FLOOR, heard_share, plain, plains_len, story};
    use std::collections::HashSet;

    #[test]
    fn no_question_is_asked_twice_in_a_run() {
        let plains: HashSet<String> = (0..plains_len()).map(plain).collect();
        assert_eq!(plains.len(), plains_len());
        // Enough stories for 20 trials of each kind plus the skipped ones.
        let stories: HashSet<String> = (0..90).map(story).collect();
        assert_eq!(stories.len(), 90);
    }

    #[test]
    fn a_turn_heard_as_another_question_is_told_apart() {
        let asked =
            "What was the code word I asked you to remember? Answer with only the code word.";
        // As Gemini transcribes it, and with a few words misheard.
        assert!(
            heard_share(
                asked,
                "What was the code word I asked you to remember? Answer with only the code word."
            ) > 0.99
        );
        assert!(
            heard_share(
                asked,
                "what was the coat word i ask you to remember answer with the code word"
            ) >= HEARD_FLOOR
        );
        // The question before it, heard again in its place.
        assert!(
            heard_share(
                asked,
                "Tell me a calm story about a forgotten library. In about 80 words."
            ) < HEARD_FLOOR
        );
        assert!(heard_share(asked, "") < HEARD_FLOOR);
    }
}
