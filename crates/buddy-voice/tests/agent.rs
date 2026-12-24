//! The voice agent, driven like `buddy run` drives it (microphone frames,
//! talk-key events, stops) against the fake Gemini Live server, with Buddy's
//! voice going to a recorder that drains in real time like a speaker.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_voice::Session;
use buddy_voice::agent::{
    self, AgentConfig, Frame, Input, Note, Out, Outcome, StopHeard, StopWordVerdict, Talk, ToolEnd,
    ToolRecord, TurnRecord,
};
use buddy_voice::tools::{Scheduling, Tool, Tools};
use tokio::sync::mpsc;

mod support;
use support::*;

/// 20 ms of 16 kHz audio.
const FRAME: Duration = Duration::from_millis(20);
const FRAME_BYTES: usize = 640;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Heard {
    Play(usize),
    Cue(bool),
    Flush,
}

/// What Buddy played, when: a speaker that plays 24 kHz audio in real time.
#[derive(Default)]
struct Recorder {
    log: Mutex<Vec<(Instant, Heard)>>,
    /// When what is queued will have been heard.
    done_at: Mutex<Option<Instant>>,
}

impl Out for Recorder {
    fn play(&self, pcm24: &[u8]) {
        let now = Instant::now();
        let mut d = self.done_at.lock().unwrap();
        let from = d.filter(|t| *t > now).unwrap_or(now);
        *d = Some(from + Duration::from_secs_f64(pcm24.len() as f64 / 48_000.0));
        self.log
            .lock()
            .unwrap()
            .push((now, Heard::Play(pcm24.len())));
    }
    fn cue(&self, rising: bool) {
        self.log
            .lock()
            .unwrap()
            .push((Instant::now(), Heard::Cue(rising)));
    }
    fn flush(&self) {
        *self.done_at.lock().unwrap() = None;
        self.log
            .lock()
            .unwrap()
            .push((Instant::now(), Heard::Flush));
    }
    fn pending(&self) -> Duration {
        self.done_at
            .lock()
            .unwrap()
            .map(|t| t.saturating_duration_since(Instant::now()))
            .unwrap_or_default()
    }
}

impl Recorder {
    fn played(&self) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .map(|(_, h)| if let Heard::Play(n) = h { *n } else { 0 })
            .sum()
    }
    fn flushes(&self) -> Vec<Instant> {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, h)| *h == Heard::Flush)
            .map(|(t, _)| *t)
            .collect()
    }
    /// Bytes played after `t`.
    fn played_after(&self, t: Instant) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|(at, _)| *at > t)
            .map(|(_, h)| if let Heard::Play(n) = h { *n } else { 0 })
            .sum()
    }
}

/// A running agent and what it reported.
struct Rig {
    fake: Fake,
    tx: mpsc::UnboundedSender<Input>,
    out: Arc<Recorder>,
    notes: Arc<Mutex<Vec<Note>>>,
    task: tokio::task::JoinHandle<()>,
    /// The microphone's clock: the next frame's capture time.
    clock: Instant,
}

impl Rig {
    async fn start(pieces: u32) -> Self {
        Self::with_tools(pieces, |_| Tools::default()).await
    }

    /// With tools, made knowing the agent's input (as the app's stop is).
    async fn with_tools(
        pieces: u32,
        tools: impl FnOnce(mpsc::UnboundedSender<Input>) -> Tools,
    ) -> Self {
        Self::with(pieces, AgentConfig::default(), Fake::start().await, tools).await
    }

    async fn with(
        pieces: u32,
        agent_cfg: AgentConfig,
        fake: Fake,
        tools: impl FnOnce(mpsc::UnboundedSender<Input>) -> Tools,
    ) -> Self {
        fake.st().spoken_pieces = pieces;
        let mut cfg = fake.config(buddy_voice::Mode::OnDemand {
            keep_open: Duration::from_secs(30),
        });
        cfg.push_to_talk = true;
        let (tx, rx) = mpsc::unbounded_channel();
        let tools = tools(tx.clone());
        cfg.tools = tools.declarations();
        let session = Session::start(cfg);
        let out = Arc::new(Recorder::default());
        let notes = Arc::new(Mutex::new(Vec::new()));
        let (o, n) = (out.clone(), notes.clone());
        let task = tokio::spawn(async move {
            agent::run(session, rx, &*o, agent_cfg, tools, move |note| {
                n.lock().unwrap().push(note);
            })
            .await;
        });
        Self {
            fake,
            tx,
            out,
            notes,
            task,
            // A clock one second back, so the first frames are in the past.
            clock: Instant::now() - Duration::from_secs(1),
        }
    }

    /// `n` frames of sound, captured one after another.
    fn speak(&mut self, n: usize) {
        for _ in 0..n {
            let pcm = (0..320).map(|i| ((i % 40) * 400 - 8000) as i16).collect();
            self.tx
                .send(Input::Frame(Frame {
                    pcm,
                    captured_at: self.clock,
                }))
                .unwrap();
            self.clock += FRAME;
        }
    }

    /// `n` frames of the room's quiet (not digital silence), about -55 dBFS.
    fn quiet(&mut self, n: usize) {
        for _ in 0..n {
            let pcm = (0..320).map(|i| ((i % 7) * 20 - 60) as i16).collect();
            self.tx
                .send(Input::Frame(Frame {
                    pcm,
                    captured_at: self.clock,
                }))
                .unwrap();
            self.clock += FRAME;
        }
    }

    /// `n` frames of digital silence.
    fn silence(&mut self, n: usize) {
        for _ in 0..n {
            self.tx
                .send(Input::Frame(Frame {
                    pcm: vec![0; 320],
                    captured_at: self.clock,
                }))
                .unwrap();
            self.clock += FRAME;
        }
    }

    fn press(&self) {
        self.tx
            .send(Input::Talk(Talk::Start {
                pressed_at: self.clock,
            }))
            .unwrap();
    }

    fn release(&self) {
        self.tx
            .send(Input::Talk(Talk::End {
                released_at: self.clock,
            }))
            .unwrap();
    }

    /// The stop word heard `text`, spoken over `spoken`; returns the verdict.
    async fn stop_word(&self, text: &str, spoken: (Instant, Instant)) -> StopWordVerdict {
        let before = self.verdicts().len();
        self.tx
            .send(Input::StopWord(StopHeard {
                text: text.into(),
                spoken,
            }))
            .unwrap();
        self.wait("a verdict", Duration::from_secs(1), |r| {
            r.verdicts().len() > before
        })
        .await;
        self.verdicts()[before]
    }

    fn verdicts(&self) -> Vec<StopWordVerdict> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Note::StopWord { verdict, .. } => Some(*verdict),
                _ => None,
            })
            .collect()
    }

    fn turns(&self) -> Vec<TurnRecord> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Note::Turn(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    async fn wait(&self, what: &str, within: Duration, done: impl Fn(&Self) -> bool) {
        let t = Instant::now();
        while !done(self) {
            assert!(
                t.elapsed() < within,
                "{what}: not within {within:?}; turns {:#?}",
                self.turns()
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    async fn quit(self) -> (Fake, Arc<Recorder>, Vec<TurnRecord>) {
        let _ = self.tx.send(Input::Quit);
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("the agent quits")
            .unwrap();
        let turns = self
            .notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Note::Turn(t) => Some(t.clone()),
                _ => None,
            })
            .collect();
        (self.fake, self.out, turns)
    }
}

/// A turn sends exactly the speech from 150 ms before the press up to the
/// release, nothing before, nothing of the quiet after, and Buddy's answer
/// is played.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_key_sends_its_speech_and_buddy_answers() {
    let mut rig = Rig::start(0).await;
    rig.speak(20); // 400 ms before the press: only the last 150 ms count
    rig.press();
    rig.speak(50); // 1 s held
    rig.release();
    rig.quiet(10); // after the release, finished: not part of the turn
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, out, turns) = rig.quit().await;
    let t = &turns[0];
    // Preroll: the frames captured at -140..-20 ms (7), then 50 held.
    let sent = (7 + 50) * FRAME_BYTES;
    assert_eq!(t.outcome, Outcome::Answered);
    assert_eq!(t.said, format!("heard {sent} bytes"), "{t:#?}");
    assert!((t.sent_s - 57.0 * 0.02).abs() < 1e-9, "{}", t.sent_s);
    assert!(out.played() > 0, "the answer was played");
    assert_eq!(t.silent_share, 0.0);
    assert!(t.notes.is_empty(), "{:?}", t.notes);
}

/// The microphone stops delivering right at the release: the turn still
/// ends, within the grace time, and is answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_microphone_that_stalls_at_the_release_still_ends_the_turn() {
    let mut rig = Rig::start(0).await;
    rig.press();
    rig.speak(25);
    rig.release();
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    assert_eq!(t.outcome, Outcome::Answered);
    assert_eq!(t.said, format!("heard {} bytes", 25 * FRAME_BYTES));
    assert!(t.notes.contains(&"the microphone stalled at the end"));
}

/// Pressing while Buddy speaks silences it at once; the rest of that answer
/// is never played, Gemini is told (the new turn interrupts it), and the new
/// turn is answered.
#[tokio::test(flavor = "multi_thread")]
async fn pressing_while_buddy_speaks_silences_it_at_once() {
    let mut rig = Rig::start(20).await; // 2 s answers
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() > 0
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let pressed = Instant::now();
    rig.press();
    rig.wait("silence", Duration::from_secs(1), |r| {
        !r.out.flushes().is_empty()
    })
    .await;
    let flushed = rig.out.flushes()[0];
    let silence = flushed.duration_since(pressed);
    let before = rig.out.played();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the new answer", Duration::from_secs(8), |r| {
        r.turns().len() == 2
    })
    .await;
    let (fake, out, turns) = rig.quit().await;
    eprintln!("silenced {silence:?} after the press");
    assert!(silence < Duration::from_millis(20), "{silence:?}");
    assert_eq!(fake.st().interruptions, 1, "Gemini was told");
    assert!(before < 20 * 4800, "the first answer was cut short");
    // After the flush only the new turn's whole answer played.
    assert_eq!(out.played_after(flushed), 20 * 4800);
    assert_eq!(turns[0].outcome, Outcome::Interrupted);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    // The frame captured at the first release is within the preroll of the
    // second press (the microphone's clock ran on by one frame between).
    assert_eq!(
        turns[1].said,
        format!("heard {} bytes", (1 + 25) * FRAME_BYTES)
    );
}

/// A stop while Buddy speaks: silence at once, the rest of the answer is
/// dropped as it keeps coming, and the next turn works as usual.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_silences_buddy_and_drops_the_answer() {
    let mut rig = Rig::start(20).await;
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() > 0
    })
    .await;
    let stop = Instant::now();
    rig.tx.send(Input::Stop).unwrap();
    rig.wait("silence", Duration::from_secs(1), |r| {
        !r.out.flushes().is_empty()
    })
    .await;
    let flushed = rig.out.flushes()[0];
    // The rest of the answer (about 2 s) arrives and must not be played.
    tokio::time::sleep(Duration::from_millis(2300)).await;
    assert_eq!(rig.out.played_after(flushed), 0, "nothing after the stop");
    assert!(rig.out.pending().is_zero());
    rig.press();
    rig.speak(10);
    rig.release();
    rig.speak(1);
    rig.wait("the next answer", Duration::from_secs(8), |r| {
        r.turns().len() == 2
    })
    .await;
    let notes = rig.notes.lock().unwrap().clone();
    let (_, out, turns) = rig.quit().await;
    let silence = flushed.duration_since(stop);
    eprintln!("silenced {silence:?} after the stop");
    assert!(silence < Duration::from_millis(20), "{silence:?}");
    assert!(
        notes
            .iter()
            .any(|n| matches!(n, Note::Stopped { speaking: true }))
    );
    assert_eq!(turns[0].outcome, Outcome::Stopped);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    // With the frame from the first release as preroll, as above.
    assert_eq!(
        turns[1].said,
        format!("heard {} bytes", (1 + 10) * FRAME_BYTES)
    );
    assert_eq!(out.played_after(flushed), 20 * 4800, "only the new answer");
}

/// A stop before the answer came (Gemini is still thinking): when it comes
/// it is dropped, not spoken.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_before_the_answer_drops_it_when_it_comes() {
    let mut rig = Rig::start(5).await;
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.tx.send(Input::Stop).unwrap();
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let played = rig.out.played();
    let (fake, _, turns) = rig.quit().await;
    assert_eq!(played, 0, "the stopped turn's answer was spoken");
    assert_eq!(turns[0].outcome, Outcome::Stopped);
    assert_eq!(fake.st().interruptions, 0);
}

/// A stop while the person still holds the key ends the turn there; its
/// answer is never spoken.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_while_the_person_talks_ends_the_turn_unanswered() {
    let mut rig = Rig::start(5).await;
    rig.press();
    rig.speak(25);
    rig.tx.send(Input::Stop).unwrap();
    rig.speak(10);
    rig.release(); // the key comes up after the stop
    rig.speak(1);
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let played = rig.out.played();
    let (fake, _, turns) = rig.quit().await;
    assert_eq!(played, 0);
    assert_eq!(turns.len(), 1, "{turns:#?}");
    assert_eq!(turns[0].outcome, Outcome::Stopped);
    // The speech before the stop was all that was sent.
    assert_eq!(fake.st().speech_bytes, 25 * FRAME_BYTES);
}

/// The talk key turned out to be part of a shortcut: the turn is dropped,
/// its answer never spoken, and the next turn is answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_shortcut_drops_the_turn() {
    let mut rig = Rig::start(0).await;
    rig.press();
    rig.speak(10);
    rig.tx.send(Input::Talk(Talk::Cancel)).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        rig.out.played(),
        0,
        "the shortcut's turn was answered aloud"
    );
    rig.press();
    rig.speak(15);
    rig.release();
    rig.speak(1);
    rig.wait("the next answer", Duration::from_secs(5), |r| {
        r.turns().len() == 2
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    assert_eq!(turns[0].outcome, Outcome::Shortcut);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    assert_eq!(turns[1].said, format!("heard {} bytes", 15 * FRAME_BYTES));
}

/// The stop word is judged by what was happening when the phrase was
/// spoken: a stop when nothing else explains it; part of the person's
/// request while the talk key is held; Buddy's own voice when Buddy was
/// speaking and had just said those words. Judging changes nothing by
/// itself: Buddy keeps speaking until whoever owns the stop acts.
#[tokio::test(flavor = "multi_thread")]
async fn the_stop_word_is_judged_by_what_was_happening() {
    let ms = Duration::from_millis;
    let mut rig = Rig::start(30).await; // 3 s answers
    rig.fake.st().reply_text = Some("Say stop whenever you want me to stop.".into());

    // Nothing going on.
    let now = Instant::now();
    assert_eq!(
        rig.stop_word("stop", (now - ms(500), now - ms(100))).await,
        StopWordVerdict::Stop
    );

    // Said while the key is held, and just before the press (preroll).
    rig.speak(5);
    rig.press();
    let pressed = rig.clock;
    rig.speak(40);
    assert_eq!(
        rig.stop_word("stop", (pressed + ms(200), pressed + ms(500)))
            .await,
        StopWordVerdict::WhileTalking
    );
    assert_eq!(
        rig.stop_word("stop", (pressed - ms(100), pressed + ms(300)))
            .await,
        StopWordVerdict::WhileTalking
    );
    rig.release();
    let released = rig.clock;
    rig.speak(1);
    // Overlapping the end of the turn (within the release grace).
    assert_eq!(
        rig.stop_word("stop", (released - ms(200), released + ms(100)))
            .await,
        StopWordVerdict::WhileTalking
    );

    // While Buddy says "...stop...": its own voice.
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() > 0
    })
    .await;
    tokio::time::sleep(ms(600)).await;
    let now = Instant::now();
    assert_eq!(
        rig.stop_word("stop", (now - ms(500), now - ms(100))).await,
        StopWordVerdict::Echo
    );
    // ...but not a word Buddy did not say.
    assert_eq!(
        rig.stop_word("cancel", (now - ms(500), now - ms(100)))
            .await,
        StopWordVerdict::Stop
    );
    assert!(
        rig.out.flushes().is_empty() && !rig.out.pending().is_zero(),
        "a verdict alone does not silence Buddy"
    );

    // Once Buddy is silenced (and the 400 ms allowed for its voice still
    // leaving the speakers has passed), its words no longer explain a stop.
    rig.tx.send(Input::Stop).unwrap();
    rig.wait("silence", Duration::from_secs(1), |r| {
        !r.out.flushes().is_empty()
    })
    .await;
    tokio::time::sleep(ms(800)).await;
    let now = Instant::now();
    assert_eq!(
        rig.stop_word("stop", (now - ms(300), now - ms(50))).await,
        StopWordVerdict::Stop
    );
    let _ = rig.quit().await;
}

/// While Buddy speaks words that are not a stop phrase, a spoken "stop" is
/// the person's and stops.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_said_over_other_words_of_buddys_is_a_stop() {
    let ms = Duration::from_millis;
    let mut rig = Rig::start(30).await;
    rig.fake.st().reply_text = Some("Here is the weather for today.".into());
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() > 0
    })
    .await;
    tokio::time::sleep(ms(600)).await;
    let now = Instant::now();
    assert_eq!(
        rig.stop_word("buddy stop", (now - ms(500), now - ms(100)))
            .await,
        StopWordVerdict::Stop
    );
    let _ = rig.quit().await;
}

impl Rig {
    fn tool_records(&self) -> Vec<ToolRecord> {
        self.notes
            .lock()
            .unwrap()
            .iter()
            .filter_map(|n| match n {
                Note::Tool(t) => Some(t.clone()),
                _ => None,
            })
            .collect()
    }

    /// One turn whose answer starts with a call to the fake's tool.
    fn ask(&mut self) {
        self.press();
        self.speak(10);
        self.release();
        self.speak(1);
    }
}

/// A tool that waits until cancelled, or `secs`, then answers "done".
fn waiting_tool(limit: Duration, cancelled: Arc<Mutex<Option<Instant>>>) -> Tool {
    Tool::new("wait", "waits", None, limit, move |_, cancel| {
        let cancelled = cancelled.clone();
        async move {
            tokio::select! {
                () = cancel.cancelled() => {
                    *cancelled.lock().unwrap() = Some(Instant::now());
                    Err("cancelled".into())
                }
                () = tokio::time::sleep(Duration::from_secs(30)) => Ok(serde_json::json!("done")),
            }
        }
    })
}

/// Gemini calls a tool with arguments: it runs with them, its answer goes
/// back as `result`, and Gemini's answer that follows is spoken.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_runs_with_its_arguments_and_gemini_gets_its_result() {
    let mut rig = Rig::with_tools(5, |_| {
        Tools::new(vec![Tool::new(
            "add",
            "adds",
            Some(serde_json::json!({"type": "OBJECT", "properties": {"a": {"type": "NUMBER"}, "b": {"type": "NUMBER"}}})),
            Duration::from_secs(1),
            |args, _| async move {
                let n = |k: &str| args[k].as_f64().ok_or(format!("no {k}"));
                Ok(serde_json::json!(n("a")? + n("b")?))
            },
        )])
        .unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("add".into());
    rig.fake.st().call_args = serde_json::json!({"a": 2, "b": 3.5});
    rig.ask();
    rig.wait("the answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let records = rig.tool_records();
    let (fake, out, turns) = rig.quit().await;
    assert_eq!(
        fake.st().tool_responses,
        [(
            "call-1".to_owned(),
            "add".to_owned(),
            serde_json::json!({"result": 5.5})
        )]
    );
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].ended, ToolEnd::Answered);
    assert_eq!(records[0].args, serde_json::json!({"a": 2, "b": 3.5}));
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert_eq!(out.played(), 5 * 4800);
}

/// A tool that fails, panics or outlives its limit: Gemini still gets an
/// answer (an error), a late tool is told to give up, and the answer that
/// follows is spoken.
#[tokio::test(flavor = "multi_thread")]
async fn a_tool_that_fails_panics_or_hangs_is_still_answered() {
    let cancelled: Arc<Mutex<Option<Instant>>> = Arc::default();
    let c = cancelled.clone();
    let mut rig = Rig::with_tools(3, move |_| {
        Tools::new(vec![
            Tool::new(
                "fails",
                "fails",
                None,
                Duration::from_secs(1),
                |_, _| async { Err("the file is gone".into()) },
            ),
            Tool::new(
                "panics",
                "panics",
                None,
                Duration::from_secs(1),
                |_, _| async {
                    if true {
                        panic!("a bug in a tool");
                    }
                    Ok(serde_json::Value::Null)
                },
            ),
            waiting_tool(Duration::from_millis(300), c),
        ])
        .unwrap()
    })
    .await;
    for (n, name) in ["fails", "panics", "wait"].into_iter().enumerate() {
        rig.fake.st().call_tool = Some(name.into());
        rig.ask();
        rig.wait("the answer", Duration::from_secs(5), |r| {
            r.turns().len() == n + 1
        })
        .await;
    }
    let records = rig.tool_records();
    let (fake, out, turns) = rig.quit().await;
    let responses = fake.st().tool_responses.clone();
    assert_eq!(responses.len(), 3, "{responses:?}");
    assert_eq!(
        responses[0].2,
        serde_json::json!({"error": "the file is gone"})
    );
    assert!(responses[1].2["error"].is_string(), "{:?}", responses[1]);
    assert!(
        responses[2].2["error"]
            .as_str()
            .unwrap()
            .contains("longer than 0.3 s")
    );
    let ended: Vec<ToolEnd> = records.iter().map(|r| r.ended).collect();
    assert_eq!(
        ended,
        [ToolEnd::Failed, ToolEnd::Crashed, ToolEnd::TimedOut]
    );
    let late = &records[2];
    assert!(
        late.took >= Duration::from_millis(300) && late.took < Duration::from_millis(600),
        "{:?}",
        late.took
    );
    assert!(
        cancelled.lock().unwrap().is_some(),
        "the late tool was told to give up"
    );
    assert!(turns.iter().all(|t| t.outcome == Outcome::Answered));
    assert_eq!(out.played(), 3 * 3 * 4800);
}

/// Gemini cancels a call (the person spoke over it): the tool is told to
/// give up at once and Gemini is not answered, because it no longer waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_call_gemini_cancels_is_cancelled_and_not_answered() {
    let cancelled: Arc<Mutex<Option<Instant>>> = Arc::default();
    let c = cancelled.clone();
    let mut rig = Rig::with_tools(3, move |_| {
        Tools::new(vec![waiting_tool(Duration::from_secs(10), c)]).unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("wait".into());
    rig.fake.st().cancel_call_after = Some(Duration::from_millis(200));
    rig.ask();
    rig.wait("the cancellation", Duration::from_secs(5), |r| {
        !r.tool_records().is_empty()
    })
    .await;
    let gemini_cancelled = Instant::now();
    rig.wait("the answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let records = rig.tool_records();
    let (fake, _, turns) = rig.quit().await;
    assert!(fake.st().tool_responses.is_empty(), "not answered");
    assert_eq!(records[0].ended, ToolEnd::CancelledByGemini);
    assert!(records[0].response.is_none());
    let at = cancelled.lock().unwrap().expect("the tool was told");
    assert!(at <= gemini_cancelled, "told at once");
    assert_eq!(turns[0].outcome, Outcome::Answered);
}

/// A stop while tools work: each is told to give up, Gemini is told it was
/// stopped (it waits for an answer), and the answer that follows is dropped.
#[tokio::test(flavor = "multi_thread")]
async fn a_stop_ends_running_tools_and_tells_gemini() {
    let cancelled: Arc<Mutex<Option<Instant>>> = Arc::default();
    let c = cancelled.clone();
    let mut rig = Rig::with_tools(20, move |_| {
        Tools::new(vec![waiting_tool(Duration::from_secs(10), c)]).unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("wait".into());
    rig.ask();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let stop = Instant::now();
    rig.tx.send(Input::Stop).unwrap();
    rig.wait("the answer", Duration::from_secs(2), |r| {
        !r.fake.st().tool_responses.is_empty()
    })
    .await;
    // The answer after the call (2 s) comes and must not be played.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    let records = rig.tool_records();
    let (fake, out, turns) = rig.quit().await;
    assert_eq!(
        fake.st().tool_responses[0].2,
        serde_json::json!({"result": "stopped by the person"})
    );
    assert_eq!(records[0].ended, ToolEnd::Stopped);
    let at = cancelled.lock().unwrap().expect("the tool was told");
    assert!(
        at.duration_since(stop) < Duration::from_millis(50),
        "{:?}",
        at.duration_since(stop)
    );
    assert_eq!(turns[0].outcome, Outcome::Stopped);
    assert_eq!(out.played(), 0, "nothing spoken after a stop");
}

/// Gemini calls the stop tool: it stops through the one stop (here, as in
/// `buddy voice talk`, the agent's own Stop), Gemini gets its answer, and
/// what Gemini says after it is never spoken. The next turn works.
#[tokio::test(flavor = "multi_thread")]
async fn the_stop_tool_stops_and_its_answer_is_dropped() {
    let mut rig = Rig::with_tools(20, |tx| {
        Tools::new(vec![agent::stop_tool(move || {
            let _ = tx.send(Input::Stop);
        })])
        .unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some(agent::STOP_TOOL.into());
    rig.fake.st().reply_text = Some("Okay, stopping.".into());
    rig.ask();
    rig.wait("the stop", Duration::from_secs(5), |r| {
        r.notes
            .lock()
            .unwrap()
            .iter()
            .any(|n| matches!(n, Note::Stopped { .. }))
    })
    .await;
    rig.wait("the call answered", Duration::from_secs(2), |r| {
        !r.fake.st().tool_responses.is_empty()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert_eq!(rig.out.played(), 0, "nothing spoken after a stop");
    rig.fake.st().call_tool = None;
    rig.ask();
    rig.wait("the next answer", Duration::from_secs(8), |r| {
        r.turns().len() == 2
    })
    .await;
    let (fake, out, turns) = rig.quit().await;
    let responses = fake.st().tool_responses.clone();
    assert_eq!(responses.len(), 1, "{responses:?}");
    assert_eq!(responses[0].1, "stop");
    assert_eq!(turns[0].outcome, Outcome::Stopped);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    assert_eq!(out.played(), 20 * 4800, "only the next answer");
}

/// A tool Buddy doesn't have is answered with an error, so Gemini is never
/// left waiting, and its answer is spoken as usual.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_tool_is_answered_with_an_error() {
    let mut rig = Rig::start(5).await;
    rig.fake.st().call_tool = Some("open_the_pod_bay_doors".into());
    rig.ask();
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let records = rig.tool_records();
    let (fake, out, turns) = rig.quit().await;
    let responses = fake.st().tool_responses.clone();
    assert_eq!(responses.len(), 1);
    assert!(responses[0].2["error"].is_string(), "{responses:?}");
    assert_eq!(records[0].ended, ToolEnd::Unknown);
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert_eq!(out.played(), 5 * 4800);
}

/// The line Buddy says when Gemini can't be reached, in the tests: 0.5 s.
const LINE: usize = 24_000;

fn offline_cfg(after: Duration) -> AgentConfig {
    AgentConfig {
        unreachable_line: Some(vec![7u8; LINE].into()),
        unreachable_after: after,
        ..AgentConfig::default()
    }
}

/// Gemini refuses connections: each turn sent is told once that Gemini
/// can't be reached and ends as unreachable; nothing else is played. Back
/// up, the next turn is answered and the line isn't said.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_that_cannot_reach_gemini_is_told_so_once() {
    let fake = Fake::start().await;
    fake.st().down = true;
    let mut rig = Rig::with(5, offline_cfg(Duration::from_secs(3)), fake, |_| {
        Tools::default()
    })
    .await;
    for n in 1..=2 {
        rig.ask();
        rig.wait("the give-up", Duration::from_secs(5), |r| {
            r.turns().len() == n
        })
        .await;
    }
    // Nothing more comes of either turn.
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(rig.out.played(), 2 * LINE, "the line, once a turn");
    let after_outage = Instant::now();
    rig.fake.st().down = false;
    rig.ask();
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 3
    })
    .await;
    let (_, out, turns) = rig.quit().await;
    let outcomes: Vec<Outcome> = turns.iter().map(|t| t.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::Unreachable,
            Outcome::Unreachable,
            Outcome::Answered
        ]
    );
    assert!(turns[0].notes.contains(&"couldn't reach Gemini; said so"));
    assert_eq!(out.played_after(after_outage), 5 * 4800, "only the answer");
}

/// A network that hangs gives no error for a long time (each connect
/// waits for its timeout): the person is told after `unreachable_after`,
/// not when the session finally gives up.
#[tokio::test(flavor = "multi_thread")]
async fn a_hanging_network_is_told_without_waiting_for_the_give_up() {
    let fake = Fake::start().await;
    fake.st().hangs = true;
    let mut rig = Rig::with(5, offline_cfg(Duration::from_millis(800)), fake, |_| {
        Tools::default()
    })
    .await;
    rig.ask();
    let sent = Instant::now();
    rig.wait("the line", Duration::from_secs(3), |r| r.out.played() > 0)
        .await;
    let told = sent.elapsed();
    let lost = rig
        .notes
        .lock()
        .unwrap()
        .iter()
        .any(|n| matches!(n, Note::Lost(_)));
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (_, out, _) = rig.quit().await;
    assert!(
        told >= Duration::from_millis(700) && told < Duration::from_millis(1500),
        "{told:?}"
    );
    assert!(!lost, "told before the session gave up");
    assert_eq!(out.played(), LINE, "once");
}

/// The session gives up while the person still holds the key: nothing is
/// said over them; they're told once they let go.
#[tokio::test(flavor = "multi_thread")]
async fn the_line_waits_for_the_key_to_come_up() {
    let fake = Fake::start().await;
    fake.st().down = true;
    let mut rig = Rig::with(5, offline_cfg(Duration::from_secs(3)), fake, |_| {
        Tools::default()
    })
    .await;
    rig.press();
    rig.speak(10);
    rig.wait("the give-up", Duration::from_secs(5), |r| {
        r.notes
            .lock()
            .unwrap()
            .iter()
            .any(|n| matches!(n, Note::Lost(_)))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(rig.out.played(), 0, "not while the key is held");
    rig.speak(5);
    rig.release();
    rig.speak(1);
    rig.wait("the line", Duration::from_secs(2), |r| r.out.played() > 0)
        .await;
    let (_, out, turns) = rig.quit().await;
    assert_eq!(out.played(), LINE);
    assert_eq!(turns[0].outcome, Outcome::Unreachable);
}

/// A tool that takes `ms`, then answers "done".
fn slow_tool(name: &str, ms: u64) -> Tool {
    Tool::new(
        name,
        "takes a while",
        None,
        Duration::from_secs(5),
        move |_, _| async move {
            tokio::time::sleep(Duration::from_millis(ms)).await;
            Ok(serde_json::json!("done"))
        },
    )
}

fn connections(rig: &Rig) -> u32 {
    rig.fake.st().connections
}

/// A non-blocking tool: Gemini goes on talking while it runs; its answer
/// is sent WHEN_IDLE, and what Gemini then says unasked is played and
/// recorded as a follow-up, not lost.
#[tokio::test(flavor = "multi_thread")]
async fn a_non_blocking_tools_answer_is_spoken_as_a_follow_up() {
    let mut rig = Rig::with_tools(5, |_| {
        Tools::new(vec![
            slow_tool("slow", 1000).non_blocking(Scheduling::WhenIdle),
        ])
        .unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("slow".into());
    rig.fake.st().tool_non_blocking = true;
    rig.ask();
    rig.wait("the reply and the follow-up", Duration::from_secs(8), |r| {
        r.turns().len() == 2
    })
    .await;
    let (fake, out, turns) = rig.quit().await;
    assert_eq!(fake.st().tool_schedulings, [Some("WHEN_IDLE".to_owned())]);
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert!(!turns[0].follow_up);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    assert!(turns[1].follow_up);
    assert_eq!(turns[1].said, "follow-up");
    assert_eq!(out.played(), 2 * 5 * 4800);
}

/// Stopped while a non-blocking tool runs: its answer is sent SILENT, and
/// even if Gemini speaks anyway nothing is played until the next press.
#[tokio::test(flavor = "multi_thread")]
async fn after_a_stop_gemini_is_not_heard_until_the_next_press() {
    for misbehaves in [false, true] {
        let mut rig = Rig::with_tools(5, |_| {
            Tools::new(vec![
                slow_tool("slow", 3000).non_blocking(Scheduling::WhenIdle),
            ])
            .unwrap()
        })
        .await;
        rig.fake.st().call_tool = Some("slow".into());
        rig.fake.st().tool_non_blocking = true;
        rig.fake.st().follow_up_even_if_silent = misbehaves;
        rig.ask();
        tokio::time::sleep(Duration::from_millis(250)).await;
        let stop = Instant::now();
        rig.tx.send(Input::Stop).unwrap();
        tokio::time::sleep(Duration::from_millis(2000)).await;
        let after_stop = rig.out.played_after(stop + Duration::from_millis(50));
        rig.fake.st().call_tool = None;
        rig.ask();
        rig.wait("the next answer", Duration::from_secs(5), |r| {
            r.turns().iter().any(|t| t.outcome == Outcome::Answered)
        })
        .await;
        let (fake, _, turns) = rig.quit().await;
        assert_eq!(fake.st().tool_schedulings, [Some("SILENT".to_owned())]);
        assert_eq!(after_stop, 0, "misbehaving server: {misbehaves}");
        assert_eq!(turns[0].outcome, Outcome::Stopped);
        assert!(
            turns.iter().all(|t| !t.follow_up),
            "{misbehaves}: {turns:?}"
        );
    }
}

/// Gemini closes its turn before a blocking tool has answered: the turn
/// stays open and the answer that follows is that turn's.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_closed_before_a_blocking_tools_answer_waits_for_it() {
    let mut rig = Rig::with_tools(5, |_| Tools::new(vec![slow_tool("slow", 400)]).unwrap()).await;
    rig.fake.st().call_tool = Some("slow".into());
    rig.fake.st().complete_before_tool_answer = true;
    rig.ask();
    rig.wait("the answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (fake, out, turns) = rig.quit().await;
    assert_eq!(
        fake.st().tool_schedulings,
        [None],
        "blocking: no scheduling"
    );
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert!(turns[0].answer_ms.unwrap() >= 400);
    assert_eq!(out.played(), 5 * 4800);
}

fn no_answer_cfg(within: Duration) -> AgentConfig {
    AgentConfig {
        answer_within: within,
        no_answer_line: Some(vec![9u8; LINE].into()),
        ..AgentConfig::default()
    }
}

/// Connected, but Gemini never answers: the person is told once, the turn
/// ends as timed out, the connection is renewed, and the next turn is
/// answered on the new one.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_gemini_never_answers_is_told_and_the_connection_renewed() {
    let fake = Fake::start().await;
    fake.st().spoken_pieces = 5;
    fake.st().no_answers = true;
    let mut rig = Rig::with(5, no_answer_cfg(Duration::from_millis(700)), fake, |_| {
        Tools::default()
    })
    .await;
    rig.ask();
    let sent = Instant::now();
    rig.wait("the give-up", Duration::from_secs(3), |r| {
        r.turns().len() == 1
    })
    .await;
    let gave_up = sent.elapsed();
    assert_eq!(rig.out.played(), LINE, "told once");
    assert_eq!(connections(&rig), 1);
    rig.fake.st().no_answers = false;
    rig.ask();
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 2
    })
    .await;
    let (fake, out, turns) = rig.quit().await;
    assert!(
        gave_up >= Duration::from_millis(650) && gave_up < Duration::from_millis(1300),
        "{gave_up:?}"
    );
    assert_eq!(turns[0].outcome, Outcome::TimedOut);
    assert_eq!(turns[1].outcome, Outcome::Answered);
    assert_eq!(fake.st().connections, 2, "renewed");
    assert_eq!(out.played(), LINE + 5 * 4800);
}

/// A blocking tool that takes longer than `answer_within` is not a missing
/// answer: the wait starts again once the tool has answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tool_does_not_count_as_no_answer() {
    let fake = Fake::start().await;
    let mut rig = Rig::with(5, no_answer_cfg(Duration::from_millis(500)), fake, |_| {
        Tools::new(vec![slow_tool("slow", 1200)]).unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("slow".into());
    rig.ask();
    rig.wait("the answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, out, turns) = rig.quit().await;
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert_eq!(out.played(), 5 * 4800, "no line");
}

/// As real Gemini does with a non-blocking tool: it closes the turn in
/// silence and speaks once the tool answers. That speech is the turn's
/// answer (not an unasked follow-up), timed from the release.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_closed_in_silence_while_its_tool_runs_is_answered_by_the_result() {
    let mut rig = Rig::with_tools(5, |_| {
        Tools::new(vec![
            slow_tool("slow", 600).non_blocking(Scheduling::WhenIdle),
        ])
        .unwrap()
    })
    .await;
    rig.fake.st().call_tool = Some("slow".into());
    rig.fake.st().tool_non_blocking = true;
    rig.fake.st().quiet_until_tool_answer = true;
    rig.ask();
    rig.wait("the answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, out, turns) = rig.quit().await;
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert!(!turns[0].follow_up);
    assert_eq!(turns[0].said, "follow-up");
    assert!(
        turns[0].answer_ms.unwrap() >= 600,
        "{:?}",
        turns[0].answer_ms
    );
    assert_eq!(out.played(), 5 * 4800);
}

/// A drop mid-answer, on a server that goes on with the answer as Gemini
/// does: what was already received keeps playing (no flush), the rest
/// follows, and it is one answered turn, not a second "unasked" one.
#[tokio::test(flavor = "multi_thread")]
async fn a_drop_mid_answer_keeps_playing_and_gemini_goes_on() {
    let fake = Fake::start().await;
    fake.st().like_gemini = true;
    let mut rig = Rig::with(20, AgentConfig::default(), fake, |_| Tools::default()).await;
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() >= 3 * 4800
    })
    .await;
    rig.fake.send(Ctl::Drop);
    rig.wait("the answer ends", Duration::from_secs(8), |r| {
        r.turns().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (fake, out, turns) = rig.quit().await;
    assert_eq!(turns.len(), 1, "{turns:#?}");
    assert_eq!(turns[0].outcome, Outcome::Answered);
    assert!(turns[0].said.ends_with("(went on)"), "{:?}", turns[0].said);
    assert!(
        turns[0].notes.iter().any(|n| n.contains("Gemini went on")),
        "{:?}",
        turns[0].notes
    );
    assert!(out.flushes().is_empty(), "nothing received was thrown away");
    assert_eq!(fake.st().resumed_answers, 1);
    // The answer played once: what was generated while away (if anything)
    // is lost, never repeated.
    let played = out.played();
    assert!(played > 3 * 4800 && played <= 20 * 4800, "{played}");
    assert_eq!(fake.st().interruptions, 0, "nothing sent again over it");
    // A resumed connection keeps its session's record: one start in all.
    let order = fake.st().order.clone();
    let starts = order.iter().flatten().filter(|k| **k == "start").count();
    assert_eq!(starts, 1, "the question was not sent again: {order:?}");
}

/// The person asks again before the first question is answered, and the
/// first answer arrives while they are still talking: it is not played
/// over them; their new question is answered.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_arriving_while_the_person_talks_is_not_played() {
    let fake = Fake::start().await;
    {
        let mut st = fake.st();
        st.answer_delay = Some(Duration::from_millis(300));
        st.late_answers = true;
    }
    let mut rig = Rig::with(5, AgentConfig::default(), fake, |_| Tools::default()).await;
    rig.press();
    rig.speak(10);
    rig.release();
    rig.speak(1);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let second = Instant::now();
    rig.press();
    // Talking for a second, in real time: the first answer arrives meanwhile.
    for _ in 0..50 {
        rig.speak(1);
        tokio::time::sleep(FRAME).await;
    }
    let during = rig.out.played_after(second);
    rig.release();
    rig.speak(1);
    rig.wait("the second answer", Duration::from_secs(5), |r| {
        r.turns().len() == 2
    })
    .await;
    let (_, out, turns) = rig.quit().await;
    assert_eq!(during, 0, "nothing played over the person");
    assert_eq!(turns[0].outcome, Outcome::NoAnswer);
    assert_eq!(turns[1].outcome, Outcome::Answered, "{turns:#?}");
    assert!(
        turns[1]
            .notes
            .iter()
            .any(|n| n.contains("while the person was talking")),
        "{:?}",
        turns[1].notes
    );
    assert_eq!(out.played_after(second), 5 * 4800, "only the second answer");
}

/// The connection drops mid-answer and Gemini can't be reached again: the
/// rest will never come, so the person is told (after what was received)
/// and the turn ends as unreachable instead of staying open.
#[tokio::test(flavor = "multi_thread")]
async fn an_answer_cut_off_for_good_is_told_and_ended() {
    let fake = Fake::start().await;
    fake.st().like_gemini = true;
    let mut rig = Rig::with(20, offline_cfg(Duration::from_secs(3)), fake, |_| {
        Tools::default()
    })
    .await;
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(1);
    rig.wait("the answer starts", Duration::from_secs(5), |r| {
        r.out.played() >= 3 * 4800
    })
    .await;
    let received = rig.out.played();
    rig.fake.st().down = true;
    rig.fake.send(Ctl::Drop);
    rig.wait("the give-up", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (_, out, turns) = rig.quit().await;
    assert_eq!(turns[0].outcome, Outcome::Unreachable, "{turns:#?}");
    assert!(turns[0].notes.contains(&"couldn't reach Gemini; said so"));
    assert!(out.flushes().is_empty(), "what was received still played");
    assert_eq!(out.played(), received + LINE, "then the line, once");
}

/// The person lets go of the key while their last word still sounds: the
/// rest of the word is sent with the turn, which ends 200 ms after it.
#[tokio::test(flavor = "multi_thread")]
async fn a_word_still_sounding_at_the_release_is_sent_whole() {
    let mut rig = Rig::start(0).await;
    rig.quiet(20); // the room before the press
    rig.press();
    rig.speak(25); // 0..480 ms
    rig.release(); // at 500
    rig.speak(10); // the end of the last word: 500..680
    rig.quiet(15);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    assert_eq!(t.outcome, Outcome::Answered);
    // Preroll 7, held 25, the word's end 10, then quiet until 200 ms after
    // the last speech (frames at 700..860: 9).
    assert_eq!(
        t.said,
        format!("heard {} bytes", (7 + 25 + 10 + 9) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, Some(200), "{t:#?}");
}

/// Finished speaking 200 ms or more before the release: the turn ends at
/// the first frame after it, as before: nothing waits.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_finished_before_the_release_ends_at_once() {
    let mut rig = Rig::start(0).await;
    rig.quiet(20);
    rig.press();
    rig.speak(25);
    rig.quiet(10);
    rig.release();
    rig.quiet(10);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    assert_eq!(
        t.said,
        format!("heard {} bytes", 42 * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, None, "{t:#?}");
}

/// Finished 100 ms before the release: waited for only the rest of the
/// 200 ms, in case the word wasn't over.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_finished_just_before_the_release_waits_only_the_rest() {
    let mut rig = Rig::start(0).await;
    rig.quiet(20);
    rig.press();
    rig.speak(25); // last speech at 480
    rig.quiet(5); // 500..580
    rig.release(); // at 600
    rig.quiet(15);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    // Frames at 600..660 (4) are within 200 ms of the last speech; 680 ends it.
    assert_eq!(
        t.said,
        format!("heard {} bytes", (7 + 25 + 5 + 4) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, None, "{t:#?}");
}

/// Sound that never stops after the release (the person talking on, or a
/// loud room) is sent for at most `tail_max`, then the turn ends.
#[tokio::test(flavor = "multi_thread")]
async fn sound_after_the_release_is_sent_for_at_most_half_a_second() {
    let mut rig = Rig::start(0).await;
    rig.quiet(20);
    rig.press();
    rig.speak(25);
    rig.release();
    rig.speak(60); // 1.2 s more
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    // 500 ms after the release: 25 frames.
    assert_eq!(
        t.said,
        format!("heard {} bytes", (7 + 25 + 25) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, Some(500), "{t:#?}");
}

/// A quiet moment inside the last word (the closure before a "k") doesn't
/// end the turn: the rest of the word is still sent.
#[tokio::test(flavor = "multi_thread")]
async fn a_quiet_moment_inside_the_last_word_does_not_end_the_turn() {
    let mut rig = Rig::start(0).await;
    rig.quiet(20);
    rig.press();
    rig.speak(25);
    rig.release(); // at 500
    rig.speak(3); // 500..540
    rig.quiet(5); // 560..640: 100 ms of closure
    rig.speak(3); // 660..700
    rig.quiet(15);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    // Then quiet frames at 720..880 (9); 900 ends it.
    assert_eq!(
        t.said,
        format!("heard {} bytes", (7 + 25 + 3 + 5 + 3 + 9) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, Some(220), "{t:#?}");
}

/// A long turn spoken without a pause: the room's level comes from the
/// moment before the press, so the last word's end is still told from it.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_spoken_without_pauses_still_keeps_its_last_word() {
    let mut rig = Rig::start(0).await;
    rig.quiet(40); // the room, the second before the press
    rig.press();
    rig.speak(80); // 1.6 s without a pause
    rig.release(); // at 1600
    rig.speak(8); // 1600..1740
    rig.quiet(15);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    assert_eq!(
        t.said,
        format!("heard {} bytes", (7 + 80 + 8 + 9) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, Some(160), "{t:#?}");
}

/// The microphone can deliver digital silence between words (the fed
/// microphone always does): it counts as quiet, so speech is still told
/// from it and the last word is kept.
#[tokio::test(flavor = "multi_thread")]
async fn digital_silence_counts_as_the_rooms_quiet() {
    let mut rig = Rig::start(0).await;
    // Nothing before the press: only the turn's own silence is the room.
    rig.press();
    rig.silence(5);
    rig.speak(25); // 100..580
    rig.release(); // at 600
    rig.speak(5); // 600..680
    rig.silence(15);
    rig.wait("an answer", Duration::from_secs(5), |r| {
        r.turns().len() == 1
    })
    .await;
    let (_, _, turns) = rig.quit().await;
    let t = &turns[0];
    assert_eq!(
        t.said,
        format!("heard {} bytes", (5 + 25 + 5 + 9) * FRAME_BYTES),
        "{t:#?}"
    );
    assert_eq!(t.tail_ms, Some(100), "{t:#?}");
}
