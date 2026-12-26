//! The session manager: one conversation with Gemini Live that survives
//! Google's connection limits and the network.
//!
//! - Google ends every connection after about an hour and warns first
//!   (`goAway`). Buddy finishes the reply in progress, opens the next
//!   connection with the latest resumption handle, and only then closes the
//!   old one, so the conversation carries over.
//! - A dropped connection is resumed with back-off. If the server refuses the
//!   handle, a fresh session starts and that is reported, never hidden.
//! - `Always` keeps the connection up and sends a little silence before
//!   Gemini's idle limit (WebSocket pings don't count as input). `OnDemand`
//!   connects at the first input and closes after a quiet spell, keeping the
//!   handle so the next connection resumes the conversation.
//! - Microphone audio that waited too long (during a reconnect) is dropped
//!   and reported, not sent seconds late.
//!
//! Nothing here logs audio, text or the key.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use futures_util::stream::SplitSink;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

use crate::protocol::{
    ActivityDetection, ClientContent, ClientMessage, Content, FunctionCall, FunctionResponse,
    GenerationConfig, HistoryConfig, RealtimeInputConfig, ServerMessage, SessionResumption, Setup,
    SpeechConfig, ToolResponse, TranscriptionConfig,
};
use crate::{VoiceError, redact, usage};

/// How the connection is kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Connect at the first input; close after `keep_open` with nothing said.
    OnDemand { keep_open: Duration },
    /// Stay connected; keep it alive with silence.
    Always,
}

#[derive(Clone)]
pub struct SessionConfig {
    pub endpoint: String,
    pub model: String,
    pub key: String,
    pub mode: Mode,
    pub system_instruction: Option<String>,
    /// The locale Gemini speaks in (BCP-47); `None` leaves it to Gemini.
    pub language: Option<String>,
    /// Tool declarations, as Gemini takes them.
    pub tools: Vec<serde_json::Value>,
    /// Buddy marks speech itself (activityStart/End) instead of the server's VAD.
    pub push_to_talk: bool,
    /// In `Always` mode, send silence when nothing was sent for this long.
    /// Gemini closes an idle connection after 120 s.
    pub keepalive_after: Duration,
    /// Waits between reconnect attempts; their number is the attempt limit.
    pub backoff: Vec<Duration>,
    pub connect_within: Duration,
    pub setup_within: Duration,
    /// Without push-to-talk (the server listens for speech itself),
    /// microphone audio older than this when it could be sent is dropped, so
    /// the server doesn't hear the past as if it were now. With push-to-talk
    /// nothing is dropped: the turn is marked, and late words beat lost words.
    pub stale_audio: Duration,
    /// After a drop, how long a resumed connection may stay silent about a
    /// turn Gemini already holds before the turn is sent again (measured:
    /// Gemini goes on with its answer within 0.4 s of the new connection).
    pub replay_after: Duration,
    /// When Google can't resume the session (it discards one after about 9
    /// minutes without a turn, measured), the fresh session is given the
    /// conversation so far from Buddy's own record, newest turns first, up
    /// to this many characters (about 4 to a token); 0 to not carry it.
    pub carry_chars: usize,
    /// Where connections are counted per day; `None` to not count.
    pub usage_file: Option<PathBuf>,
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConfig")
            .field("endpoint", &self.endpoint)
            .field("model", &self.model)
            .field("key", &"***")
            .field("mode", &self.mode)
            .field("push_to_talk", &self.push_to_talk)
            .field("keepalive_after", &self.keepalive_after)
            .field("backoff", &self.backoff)
            .finish_non_exhaustive()
    }
}

impl SessionConfig {
    pub fn new(model: impl Into<String>, key: impl Into<String>, mode: Mode) -> Self {
        Self {
            endpoint: crate::protocol::ENDPOINT.into(),
            model: model.into(),
            key: key.into(),
            mode,
            system_instruction: None,
            language: None,
            tools: Vec::new(),
            push_to_talk: true,
            keepalive_after: Duration::from_secs(60),
            backoff: [500, 1000, 2000, 4000, 8000]
                .map(Duration::from_millis)
                .to_vec(),
            connect_within: Duration::from_secs(15),
            setup_within: Duration::from_secs(15),
            stale_audio: Duration::from_millis(500),
            replay_after: Duration::from_millis(2500),
            carry_chars: 8000,
            usage_file: None,
        }
    }

    pub(crate) fn setup(&self, handle: Option<String>) -> ClientMessage {
        ClientMessage::Setup(Setup {
            model: format!("models/{}", self.model),
            generation_config: GenerationConfig {
                speech_config: self
                    .language
                    .clone()
                    .map(|language_code| SpeechConfig { language_code }),
                ..Default::default()
            },
            system_instruction: self.system_instruction.clone().map(Content::text),
            tools: self.tools.clone(),
            realtime_input_config: self.push_to_talk.then_some(RealtimeInputConfig {
                automatic_activity_detection: Some(ActivityDetection { disabled: true }),
            }),
            session_resumption: SessionResumption { handle },
            input_audio_transcription: TranscriptionConfig {
                language_codes: self.language.iter().cloned().collect(),
            },
            output_audio_transcription: TranscriptionConfig {
                language_codes: self.language.iter().cloned().collect(),
            },
            ..Default::default()
        })
    }
}

/// What the conversation did. Text fields carry what was said, for the
/// person's transcript; the log only records the kind.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A connection is ready; `resumed` when it carried the conversation over.
    Connected {
        connection: u32,
        resumed: bool,
    },
    /// 24 kHz 16-bit mono PCM to play.
    Audio(Vec<u8>),
    /// What Buddy said (Gemini's transcription of its own audio).
    Said(String),
    /// What the person said (Gemini's transcription of the microphone).
    Heard(String),
    TurnComplete,
    /// The person spoke over Buddy: flush playback.
    Interrupted,
    /// A reply was cut off by a drop or a forced hand-over.
    TurnLost,
    ToolCall(Vec<FunctionCall>),
    ToolCancelled(Vec<String>),
    Usage {
        total_tokens: u64,
    },
    /// Google will close the connection in about this long.
    GoAway(Duration),
    /// The next connection took over before the old one ended.
    HandedOver {
        connection: u32,
    },
    Reconnecting {
        attempt: u32,
        after: Duration,
        why: String,
    },
    /// The server would not resume; a fresh conversation started.
    ContextLost,
    /// The fresh session was given this many turns of the conversation so
    /// far, from Buddy's own record.
    Carried {
        turns: usize,
    },
    /// `OnDemand` closed the connection after a quiet spell.
    Closed,
    /// Microphone audio not sent because it was too old.
    DroppedAudio(Duration),
    /// Gave up; the next input tries again.
    Lost(String),
}

#[derive(Debug)]
enum Cmd {
    Send(ClientMessage),
    Audio(Instant, Vec<u8>),
    Renew,
    Cut,
    Close,
}

/// A running conversation. Dropping it closes the connection.
#[derive(Debug)]
pub struct Session {
    cmds: mpsc::UnboundedSender<Cmd>,
    events: mpsc::UnboundedReceiver<Event>,
    task: Option<JoinHandle<()>>,
    /// Set on close: cuts short a connect or back-off wait under way, which
    /// on a network that hangs would otherwise hold the close for minutes.
    closing: watch::Sender<bool>,
}

impl Session {
    /// Starts the manager. `Always` connects at once; `OnDemand` at the first input.
    pub fn start(cfg: SessionConfig) -> Self {
        let (cmds, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, events) = mpsc::unbounded_channel();
        let (closing, closing_rx) = watch::channel(false);
        let task = tokio::spawn(Manager::new(cfg, ev_tx, closing_rx).run(cmd_rx));
        Self {
            cmds,
            events,
            task: Some(task),
            closing,
        }
    }

    pub fn text(&self, t: impl Into<String>) {
        let _ = self.cmds.send(Cmd::Send(ClientMessage::text(t)));
    }

    /// 16 kHz 16-bit mono PCM from the microphone.
    pub fn audio(&self, pcm: Vec<u8>) {
        let _ = self.cmds.send(Cmd::Audio(Instant::now(), pcm));
    }

    pub fn activity_start(&self) {
        let _ = self.cmds.send(Cmd::Send(ClientMessage::activity_start()));
    }

    pub fn activity_end(&self) {
        let _ = self.cmds.send(Cmd::Send(ClientMessage::activity_end()));
    }

    pub fn tool_response(&self, responses: Vec<FunctionResponse>) {
        let _ = self
            .cmds
            .send(Cmd::Send(ClientMessage::ToolResponse(ToolResponse {
                function_responses: responses,
            })));
    }

    pub async fn next_event(&mut self) -> Option<Event> {
        self.events.recv().await
    }

    /// Drops the connection (an answer never came on it, so it may be dead,
    /// and the unanswered turn is not asked again); the conversation goes
    /// on over a new one, resumed with the handle.
    pub fn renew(&self) {
        let _ = self.cmds.send(Cmd::Renew);
    }

    /// Drops the connection without a word, as a network failure would, and
    /// recovers as from one (acceptance runs measure that recovery).
    pub fn cut(&self) {
        let _ = self.cmds.send(Cmd::Cut);
    }

    /// Closes the connection cleanly and waits for the manager to end.
    pub async fn close(mut self) {
        let _ = self.closing.send(true);
        let _ = self.cmds.send(Cmd::Close);
        if let Some(t) = self.task.take() {
            let _ = t.await;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.closing.send(true);
        let _ = self.cmds.send(Cmd::Close);
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The push-to-talk turn in progress, kept until Gemini has answered it, so
/// a new connection (drop, hand-over) can be given all of it: a resumed
/// connection never saw this turn's start, and audio sent to a connection
/// that died may never have been heard.
struct Turn {
    /// The connection that has this turn so far (0: none yet).
    link: u32,
    audio: Vec<ClientMessage>,
    /// The person released the key (`activityEnd` was sent).
    ended: bool,
    /// Gemini holds the whole turn: its end was sent on a connection whose
    /// session can be resumed. A resumed session then has the turn and goes
    /// on with the answer by itself, so the turn must not be sent again: it
    /// would be asked twice. Measured on real Gemini: it sends one handle
    /// per connection, at setup, and resuming with it restores the session
    /// as it is when the connection drops, turn and all (it keeps
    /// generating while Buddy is away and streams on from there). If it
    /// doesn't go on, the turn is sent again after `replay_after`.
    held: bool,
}

struct Link {
    id: u32,
    sink: SplitSink<Socket, Message>,
    reader: JoinHandle<()>,
}

#[derive(Debug)]
enum LinkEvent {
    Msg(Box<ServerMessage>),
    Ended(String),
}

/// Why a connection could not be made.
enum ConnectFail {
    /// The server answered and refused (wrong key, model, or handle).
    Refused(VoiceError),
    /// Network trouble or no answer in time: worth retrying.
    Network(VoiceError),
}

struct Manager {
    cfg: SessionConfig,
    events: mpsc::UnboundedSender<Event>,
    link: Option<Link>,
    links_tx: mpsc::UnboundedSender<(u32, LinkEvent)>,
    links_rx: mpsc::UnboundedReceiver<(u32, LinkEvent)>,
    /// The latest handle the server marked resumable.
    handle: Option<String>,
    opened: u32,
    last_sent: Instant,
    last_activity: Instant,
    in_turn: bool,
    /// Whether the latest connection resumed the session (else a fresh
    /// one: it has no earlier turn).
    last_resumed: bool,
    turn: Option<Turn>,
    go_away_by: Option<Instant>,
    /// A resumed connection was given no turn because Gemini holds it; by
    /// then it must have gone on with it, or the turn is sent again.
    replay_by: Option<Instant>,
    /// Tool calls Gemini made and hasn't had answered: while any is open,
    /// Gemini's silence is a wait, not a lost turn.
    calls_open: std::collections::HashSet<String>,
    /// Buddy's own record of the conversation: finished turns, oldest
    /// first, as Gemini transcribed them ("user" and "model" turns).
    record: std::collections::VecDeque<Content>,
    /// The turn being had: what the person said and what Buddy said.
    said_by_person: String,
    said_by_buddy: String,
    /// Turns given to the latest fresh connection, told once it is up.
    carried: usize,
    /// Given up on reaching the server (and when), until a connection
    /// works again. Meanwhile only something new tries again (see
    /// [`Manager::tries_again`]), so what was queued behind the lost input
    /// doesn't run the back-off once each.
    gave_up: Option<Instant>,
    /// Messages dropped while given up, said once the server is back.
    dropped_while_lost: u32,
    closing: watch::Receiver<bool>,
}

impl Manager {
    fn new(
        cfg: SessionConfig,
        events: mpsc::UnboundedSender<Event>,
        closing: watch::Receiver<bool>,
    ) -> Self {
        let (links_tx, links_rx) = mpsc::unbounded_channel();
        Self {
            cfg,
            events,
            link: None,
            links_tx,
            links_rx,
            handle: None,
            opened: 0,
            last_sent: Instant::now(),
            last_activity: Instant::now(),
            in_turn: false,
            last_resumed: false,
            turn: None,
            go_away_by: None,
            replay_by: None,
            calls_open: std::collections::HashSet::new(),
            record: std::collections::VecDeque::new(),
            said_by_person: String::new(),
            said_by_buddy: String::new(),
            carried: 0,
            gave_up: None,
            dropped_while_lost: 0,
            closing,
        }
    }

    fn emit(&mut self, e: Event) {
        let mut carried = None;
        if let Event::Connected { resumed, .. } = e {
            self.last_resumed = resumed;
            carried = Some(std::mem::take(&mut self.carried)).filter(|n| *n > 0 && !resumed);
        }
        let _ = self.events.send(e);
        if let Some(turns) = carried {
            let _ = self.events.send(Event::Carried { turns });
        }
    }

    async fn run(mut self, mut cmds: mpsc::UnboundedReceiver<Cmd>) {
        if self.cfg.mode == Mode::Always {
            self.open_or_lost(false).await;
        }
        loop {
            let wake = self.next_wake();
            tokio::select! {
                cmd = cmds.recv() => match cmd {
                    None | Some(Cmd::Close) => break,
                    Some(c) => self.command(c).await,
                },
                Some((id, ev)) = self.links_rx.recv() => {
                    if self.link.as_ref().map(|l| l.id) == Some(id) {
                        self.on_link(ev).await;
                    }
                }
                () = sleep_until(wake) => self.tick().await,
            }
        }
        self.drop_link().await;
    }

    /// The earliest moment a timer needs attention.
    fn next_wake(&self) -> Option<Instant> {
        let mut at: Option<Instant> = self.go_away_by;
        let mut earliest = |t: Instant| at = Some(at.map_or(t, |a| a.min(t)));
        if let Some(t) = self.replay_by {
            earliest(t);
        }
        if self.link.is_some() {
            match self.cfg.mode {
                Mode::Always => earliest(self.last_sent + self.cfg.keepalive_after),
                Mode::OnDemand { keep_open } if !self.in_turn => {
                    earliest(self.last_activity + keep_open);
                }
                Mode::OnDemand { .. } => {}
            }
        }
        at
    }

    fn closing(&self) -> bool {
        *self.closing.borrow()
    }

    /// Resolves once the session is closing.
    fn closed(&self) -> impl Future<Output = ()> + use<> {
        let mut c = self.closing.clone();
        async move {
            let _ = c.wait_for(|v| *v).await;
        }
    }

    async fn command(&mut self, c: Cmd) {
        if self.closing() {
            // What was queued before the close is not sent.
            return;
        }
        let msg = match c {
            Cmd::Audio(at, pcm) => {
                if !self.cfg.push_to_talk && at.elapsed() > self.cfg.stale_audio {
                    // 16 kHz, 2 bytes a sample.
                    self.emit(Event::DroppedAudio(Duration::from_secs_f64(
                        pcm.len() as f64 / 32_000.0,
                    )));
                    return;
                }
                ClientMessage::audio(&pcm)
            }
            Cmd::Send(m) => {
                if let ClientMessage::RealtimeInput(r) = &m
                    && let Some(t) = &r.text
                {
                    self.said_by_person.push_str(t);
                }
                if let ClientMessage::ToolResponse(r) = &m {
                    for f in &r.function_responses {
                        self.calls_open.remove(&f.id);
                    }
                }
                m
            }
            Cmd::Renew => {
                self.renew().await;
                return;
            }
            Cmd::Cut => {
                if self.link.is_some() {
                    self.recover("cut by Buddy (an acceptance run)".into())
                        .await;
                }
                return;
            }
            Cmd::Close => return,
        };
        if self.link.is_none() {
            if !self.tries_again(&msg) {
                self.dropped_while_lost += 1;
                return;
            }
            if !self.open_or_lost(true).await {
                return;
            }
        }
        self.last_activity = Instant::now();
        if matches!(&msg, ClientMessage::RealtimeInput(r) if r.text.is_some() || r.activity_end.is_some())
        {
            self.in_turn = true;
        }
        if let ClientMessage::RealtimeInput(r) = &msg
            && self.cfg.push_to_talk
            && (r.activity_start.is_some() || r.activity_end.is_some() || r.audio.is_some())
        {
            self.turn_input(msg).await;
            return;
        }
        if let Err(why) = self.send(&msg).await {
            self.recover(why).await;
            // Resend after recovering: text and markers always; audio only
            // with push-to-talk (without it, audio that waited is stale).
            let is_audio = matches!(&msg, ClientMessage::RealtimeInput(r) if r.audio.is_some());
            if self.link.is_some() && (self.cfg.push_to_talk || !is_audio) {
                let _ = self.send(&msg).await;
            }
        }
    }

    async fn renew(&mut self) {
        self.turn = None;
        self.in_turn = false;
        self.go_away_by = None;
        if self.link.is_some() {
            self.drop_link().await;
            self.emit(Event::Closed);
        }
        if self.cfg.mode == Mode::Always {
            self.open_or_lost(true).await;
        }
    }

    /// Whether `msg` may try to reach the server again. Always, unless the
    /// session gave up: then only something new does: a turn's start or a
    /// typed text. The rest belongs to what was given up (the lost turn's
    /// audio and end; a tool answer for a connection that is gone). Without
    /// push-to-talk audio is how a turn starts, so audio tries again too,
    /// but not sooner than the longest back-off wait after giving up.
    fn tries_again(&self, msg: &ClientMessage) -> bool {
        let Some(at) = self.gave_up else {
            return true;
        };
        let ClientMessage::RealtimeInput(r) = msg else {
            return false;
        };
        if r.activity_start.is_some() || r.text.is_some() {
            return true;
        }
        let quiet = self.cfg.backoff.iter().max().copied().unwrap_or_default();
        !self.cfg.push_to_talk && r.audio.is_some() && at.elapsed() >= quiet
    }

    /// Gives up on reaching the server for now.
    fn give_up(&mut self, why: String) {
        self.gave_up = Some(Instant::now());
        self.emit(Event::Lost(why));
    }

    /// A push-to-talk message: kept with its turn, and sent so the current
    /// connection always has the whole turn from its start.
    async fn turn_input(&mut self, msg: ClientMessage) {
        let ClientMessage::RealtimeInput(r) = &msg else {
            return;
        };
        if r.activity_start.is_some() {
            self.turn = Some(Turn {
                link: 0,
                audio: Vec::new(),
                ended: false,
                held: false,
            });
        } else {
            let Some(t) = self.turn.as_mut() else {
                // Audio or an end without a start: nothing to attach it to.
                if r.audio.is_some() {
                    let _ = self.send(&msg).await;
                }
                return;
            };
            if r.audio.is_some() {
                t.audio.push(msg.clone());
            } else {
                t.ended = true;
            }
        }
        let current = self.link.as_ref().map_or(0, |l| l.id);
        let result = if self.turn.as_ref().is_some_and(|t| t.link == current) {
            self.send(&msg).await
        } else {
            self.replay_turn().await
        };
        self.mark_held(&result);
        if let Err(why) = result {
            self.recover(why).await;
            if self.link.is_some() && self.turn.as_ref().is_some_and(|t| !t.ended) {
                let _ = self.replay_turn().await;
            }
        }
    }

    /// Gives the current connection the whole turn so far.
    async fn replay_turn(&mut self) -> Result<(), String> {
        let Some(t) = self.turn.take() else {
            return Ok(());
        };
        let current = self.link.as_ref().map_or(0, |l| l.id);
        if t.link != 0 && t.link != current {
            tracing::info!(
                frames = t.audio.len(),
                "the connection changed mid-turn; giving the new one the whole turn"
            );
        }
        let mut result = self.send(&ClientMessage::activity_start()).await;
        for a in &t.audio {
            if result.is_err() {
                break;
            }
            result = self.send(a).await;
        }
        if t.ended && result.is_ok() {
            result = self.send(&ClientMessage::activity_end()).await;
            self.in_turn = true;
        }
        self.turn = Some(Turn {
            link: if result.is_ok() { current } else { 0 },
            held: false,
            ..t
        });
        result
    }

    /// After a new connection: a finished turn still waiting for its answer
    /// is asked again there, unless Gemini holds it (then it goes on by
    /// itself; it is asked again only if it doesn't).
    async fn after_new_link(&mut self) {
        match &self.turn {
            Some(t) if t.ended && t.held && self.last_resumed => {
                tracing::info!("Gemini holds the turn: waiting for it to go on with the answer");
                self.in_turn = true;
                self.replay_by = Some(Instant::now() + self.cfg.replay_after);
            }
            Some(t) if t.ended => {
                if t.held {
                    // Held by a session that couldn't be resumed: the new
                    // one never had it, and what was answered is gone.
                    self.emit(Event::TurnLost);
                }
                let _ = self.replay_turn().await;
            }
            _ => {}
        }
    }

    /// After sending the turn: once its end has reached a connection whose
    /// session can be resumed, Gemini holds it.
    fn mark_held(&mut self, sent: &Result<(), String>) {
        let current = self.link.as_ref().map_or(0, |l| l.id);
        let resumable = self.handle.is_some();
        if let Some(t) = self.turn.as_mut()
            && sent.is_ok()
            && t.ended
            && t.link == current
            && current != 0
            && resumable
        {
            t.held = true;
        }
    }

    /// Adds the turn just had to Buddy's record, keeping it within
    /// `carry_chars`: oldest turns go first, and it always starts with
    /// something the person said (Gemini's history must).
    fn keep_turn(&mut self) {
        for (role, text) in [
            ("user", std::mem::take(&mut self.said_by_person)),
            ("model", std::mem::take(&mut self.said_by_buddy)),
        ] {
            let text = text.trim();
            if !text.is_empty() {
                self.record.push_back(Content::turn(role, text));
            }
        }
        let size = |c: &Content| {
            c.parts
                .iter()
                .filter_map(|p| p.text.as_ref())
                .map(String::len)
                .sum::<usize>()
        };
        let mut total: usize = self.record.iter().map(size).sum();
        while total > self.cfg.carry_chars
            || self
                .record
                .front()
                .is_some_and(|c| c.role.as_deref() != Some("user"))
        {
            let Some(c) = self.record.pop_front() else {
                break;
            };
            total -= size(&c);
        }
    }

    /// Whether the turn under way is one Gemini holds.
    fn held(&self) -> bool {
        self.turn.as_ref().is_some_and(|t| t.held)
    }

    async fn send(&mut self, m: &ClientMessage) -> Result<(), String> {
        let Some(link) = self.link.as_mut() else {
            return Err("not connected".into());
        };
        let text = serde_json::to_string(m).map_err(|e| e.to_string())?;
        tracing::trace!(connection = link.id, kind = %m.kind(), "send");
        link.sink
            .send(Message::text(text))
            .await
            .map_err(|e| redact(&e.to_string(), &self.cfg.key))?;
        self.last_sent = Instant::now();
        Ok(())
    }

    async fn on_link(&mut self, ev: LinkEvent) {
        let m = match ev {
            LinkEvent::Ended(why) => {
                self.recover(why).await;
                return;
            }
            LinkEvent::Msg(m) => m,
        };
        tracing::trace!(
            connection = self.link.as_ref().map_or(0, |l| l.id),
            kind = %m.kind(),
            "received"
        );
        if let Some(u) = m.session_resumption_update
            && u.resumable
            && let Some(h) = u.new_handle.filter(|h| !h.is_empty())
        {
            self.handle = Some(h);
            let current = self.link.as_ref().map_or(0, |l| l.id);
            if let Some(t) = self.turn.as_mut()
                && t.ended
                && t.link == current
            {
                t.held = true;
            }
        }
        let goes_on = m.tool_call.is_some()
            || m.server_content.as_ref().is_some_and(|c| {
                c.model_turn.is_some()
                    || c.turn_complete
                    || c.interrupted
                    || c.output_transcription.is_some()
            });
        if goes_on && self.replay_by.take().is_some() {
            tracing::info!("Gemini went on with the turn on the new connection");
        }
        if let Some(c) = m.server_content {
            self.last_activity = Instant::now();
            if let Some(t) = c.input_transcription.and_then(|t| t.text) {
                self.said_by_person.push_str(&t);
                crate::heard::note(&t);
                self.emit(Event::Heard(t));
            }
            if let Some(turn) = c.model_turn {
                self.in_turn = true;
                for p in turn.parts {
                    if let Some(pcm) = p.inline_data.and_then(|b| b.decode()) {
                        self.emit(Event::Audio(pcm));
                    }
                }
            }
            if let Some(t) = c.output_transcription.and_then(|t| t.text) {
                self.said_by_buddy.push_str(&t);
                self.emit(Event::Said(t));
            }
            if c.interrupted {
                self.in_turn = false;
                self.keep_turn();
                self.emit(Event::Interrupted);
            }
            if c.turn_complete {
                self.in_turn = false;
                self.keep_turn();
                // Answered: the turn needn't be kept any more.
                if self.turn.as_ref().is_some_and(|t| t.ended) {
                    self.turn = None;
                }
                self.emit(Event::TurnComplete);
            }
        }
        if let Some(t) = m.tool_call {
            self.calls_open
                .extend(t.function_calls.iter().map(|c| c.id.clone()));
            self.emit(Event::ToolCall(t.function_calls));
        }
        if let Some(t) = m.tool_call_cancellation {
            for id in &t.ids {
                self.calls_open.remove(id);
            }
            self.emit(Event::ToolCancelled(t.ids));
        }
        if let Some(total) = m.usage_metadata.and_then(|u| u.total_token_count) {
            self.emit(Event::Usage {
                total_tokens: total,
            });
        }
        if let Some(g) = m.go_away {
            let left = g.time_left().unwrap_or(Duration::from_secs(10));
            tracing::info!(
                left_ms = left.as_millis(),
                "server will close the connection"
            );
            self.emit(Event::GoAway(left));
            // Leave a margin to open the next connection before the old one ends.
            let margin = (self.cfg.connect_within / 3).min(left / 2);
            self.go_away_by = Some(Instant::now() + left.saturating_sub(margin));
        }
        if self.go_away_by.is_some() && !self.in_turn {
            self.hand_over().await;
        }
    }

    async fn tick(&mut self) {
        if self.replay_by.is_some_and(|t| Instant::now() >= t) {
            self.replay_by = None;
            if self.calls_open.is_empty()
                && self.link.is_some()
                && self.turn.as_ref().is_some_and(|t| t.ended)
            {
                tracing::warn!(
                    "Gemini said nothing more about the turn on the new connection: asking again"
                );
                self.in_turn = false;
                self.emit(Event::TurnLost);
                let _ = self.replay_turn().await;
            }
        }
        if self.go_away_by.is_some_and(|t| Instant::now() >= t) {
            // Out of time: switch even mid-reply.
            if self.in_turn {
                self.in_turn = false;
                if !self.held() {
                    self.emit(Event::TurnLost);
                }
            }
            self.hand_over().await;
            return;
        }
        if self.link.is_none() {
            return;
        }
        match self.cfg.mode {
            Mode::Always if self.last_sent.elapsed() >= self.cfg.keepalive_after => {
                // 100 ms of silence: real input, unlike a WebSocket ping.
                let silence = ClientMessage::audio(&[0u8; 3200]);
                if let Err(why) = self.send(&silence).await {
                    self.recover(why).await;
                }
            }
            Mode::OnDemand { keep_open }
                if !self.in_turn && self.last_activity.elapsed() >= keep_open =>
            {
                tracing::info!("quiet for {keep_open:?}: closing until the next input");
                self.drop_link().await;
                self.emit(Event::Closed);
            }
            _ => {}
        }
    }

    /// Opens the next connection with the latest handle, then closes the old one.
    async fn hand_over(&mut self) {
        self.go_away_by = None;
        match self.connect().await {
            Ok(next) => {
                let connection = next.id;
                let old = self.link.replace(next);
                if let Some(old) = old {
                    close_link(old).await;
                }
                tracing::info!(connection, "handed over to the next connection");
                self.emit(Event::HandedOver { connection });
                self.after_new_link().await;
            }
            Err(ConnectFail::Refused(e) | ConnectFail::Network(e)) => {
                // Keep the old one; when it ends, the normal recovery runs.
                tracing::warn!("hand-over failed ({e}); recovering when the connection ends");
            }
        }
    }

    /// The connection ended without being asked to: resume it.
    async fn recover(&mut self, why: String) {
        tracing::warn!("connection lost: {why}");
        self.drop_link().await;
        self.replay_by = None;
        if self.in_turn {
            self.in_turn = false;
            // A turn Gemini holds is not lost: the resumed session goes on.
            if !self.held() {
                self.emit(Event::TurnLost);
            }
        }
        self.go_away_by = None;
        // A turn not yet answered is never given up silently.
        if self.cfg.mode == Mode::Always || self.handle.is_some() || self.turn.is_some() {
            if self.reconnect(&why).await {
                self.after_new_link().await;
            }
        } else {
            self.emit(Event::Closed);
        }
    }

    /// Tries every back-off step; emits `Lost` if none works.
    async fn reconnect(&mut self, why: &str) -> bool {
        if self.closing() {
            return false;
        }
        let mut last = why.to_owned();
        for (i, after) in self.cfg.backoff.clone().into_iter().enumerate() {
            self.emit(Event::Reconnecting {
                attempt: i as u32 + 1,
                after,
                why: last.clone(),
            });
            let closed = self.closed();
            tokio::select! {
                () = tokio::time::sleep(after) => {}
                () = closed => return false,
            }
            match self.connect_resuming().await {
                Ok(()) => return true,
                Err(_) if self.closing() => return false,
                Err(e) => last = e.to_string(),
            }
        }
        tracing::error!("gave up reconnecting: {last}");
        self.give_up(last);
        false
    }

    /// The first connection (or one after a quiet close). Retries network
    /// trouble; a refusal on a fresh session is reported at once (key/model).
    async fn open_or_lost(&mut self, resume: bool) -> bool {
        if resume && self.handle.is_some() {
            if self.connect_resuming().await.is_ok() {
                return true;
            }
            return self.reconnect("could not resume").await;
        }
        match self.connect().await {
            Ok(l) => {
                let connection = l.id;
                self.link = Some(l);
                self.emit(Event::Connected {
                    connection,
                    resumed: false,
                });
                true
            }
            Err(ConnectFail::Refused(e)) => {
                self.give_up(e.to_string());
                false
            }
            Err(ConnectFail::Network(e)) => self.reconnect(&e.to_string()).await,
        }
    }

    /// Connects with the handle; if the server refuses it, starts fresh.
    async fn connect_resuming(&mut self) -> Result<(), VoiceError> {
        let had_handle = self.handle.is_some();
        match self.connect().await {
            Ok(l) => {
                let connection = l.id;
                self.link = Some(l);
                self.emit(Event::Connected {
                    connection,
                    resumed: had_handle,
                });
                Ok(())
            }
            Err(ConnectFail::Refused(e)) if had_handle => {
                tracing::warn!("the server would not resume ({e}); starting fresh");
                self.handle = None;
                match self.connect().await {
                    Ok(l) => {
                        let connection = l.id;
                        self.link = Some(l);
                        self.calls_open.clear();
                        self.emit(Event::ContextLost);
                        self.emit(Event::Connected {
                            connection,
                            resumed: false,
                        });
                        Ok(())
                    }
                    Err(ConnectFail::Refused(e) | ConnectFail::Network(e)) => Err(e),
                }
            }
            Err(ConnectFail::Refused(e) | ConnectFail::Network(e)) => Err(e),
        }
    }

    /// One connection: handshake, setup (with the handle), wait for
    /// setupComplete; given up at once if the session closes meanwhile.
    async fn connect(&mut self) -> Result<Link, ConnectFail> {
        let closed = self.closed();
        tokio::select! {
            r = self.open_link() => r,
            () = closed => Err(ConnectFail::Network(VoiceError::Connect("the session closed".into()))),
        }
    }

    async fn open_link(&mut self) -> Result<Link, ConnectFail> {
        let key = self.cfg.key.clone();
        let url = format!("{}?key={key}", self.cfg.endpoint);
        let (mut ws, _) = tokio::time::timeout(
            self.cfg.connect_within,
            tokio_tungstenite::connect_async(url),
        )
        .await
        .map_err(|_| {
            ConnectFail::Network(VoiceError::Timeout(self.cfg.connect_within, "connecting"))
        })?
        .map_err(|e| ConnectFail::Network(VoiceError::Connect(redact(&e.to_string(), &key))))?;
        self.opened += 1;
        let id = self.opened;
        if let Some(f) = &self.cfg.usage_file
            && let Err(e) = usage::count_request(f, &self.cfg.model)
        {
            tracing::warn!("could not record today's request count: {e}");
        }
        // A fresh session (no handle) after a conversation is given that
        // conversation, as history Gemini takes before anything else.
        let history: Vec<Content> = if self.handle.is_none() {
            self.record.iter().cloned().collect()
        } else {
            Vec::new()
        };
        let mut setup = self.cfg.setup(self.handle.clone());
        if !history.is_empty()
            && let ClientMessage::Setup(s) = &mut setup
        {
            s.history_config = Some(HistoryConfig {
                initial_history_in_client_content: true,
            });
        }
        let setup = serde_json::to_string(&setup)
            .map_err(|e| ConnectFail::Refused(VoiceError::Protocol(e.to_string())))?;
        ws.send(Message::text(setup))
            .await
            .map_err(|e| ConnectFail::Network(VoiceError::Connect(redact(&e.to_string(), &key))))?;
        let deadline = Instant::now() + self.cfg.setup_within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = tokio::time::timeout(left, ws.next()).await.map_err(|_| {
                ConnectFail::Network(VoiceError::Timeout(self.cfg.setup_within, "setting up"))
            })?;
            match frame {
                Some(Ok(Message::Text(t))) => {
                    if parse(t.as_bytes(), &key)?.setup_complete.is_some() {
                        break;
                    }
                }
                Some(Ok(Message::Binary(b))) => {
                    if parse(&b, &key)?.setup_complete.is_some() {
                        break;
                    }
                }
                Some(Ok(Message::Close(f))) => {
                    let (code, reason) = f.map_or((0, String::new()), |f| {
                        (f.code.into(), f.reason.to_string())
                    });
                    return Err(ConnectFail::Refused(VoiceError::Closed {
                        code,
                        reason: redact(&reason, &key),
                    }));
                }
                Some(Ok(_)) => {}
                Some(Err(e)) => {
                    return Err(ConnectFail::Network(VoiceError::Connect(redact(
                        &e.to_string(),
                        &key,
                    ))));
                }
                None => {
                    return Err(ConnectFail::Network(VoiceError::Closed {
                        code: 0,
                        reason: "ended during setup".into(),
                    }));
                }
            }
        }
        self.carried = 0;
        if !history.is_empty() {
            let turns = history.len();
            let msg = ClientMessage::ClientContent(ClientContent {
                turns: history,
                turn_complete: true,
            });
            let text = serde_json::to_string(&msg)
                .map_err(|e| ConnectFail::Refused(VoiceError::Protocol(e.to_string())))?;
            ws.send(Message::text(text)).await.map_err(|e| {
                ConnectFail::Network(VoiceError::Connect(redact(&e.to_string(), &key)))
            })?;
            tracing::info!(
                connection = id,
                turns,
                "gave the fresh session the conversation so far"
            );
            self.carried = turns;
        }
        tracing::info!(
            connection = id,
            resumed = self.handle.is_some(),
            "connected"
        );
        let (sink, mut stream) = ws.split();
        let tx = self.links_tx.clone();
        let reader = tokio::spawn(async move {
            let why = loop {
                match stream.next().await {
                    Some(Ok(Message::Text(t))) => match parse(t.as_bytes(), &key) {
                        Ok(m) => {
                            let _ = tx.send((id, LinkEvent::Msg(Box::new(m))));
                        }
                        Err(ConnectFail::Refused(e) | ConnectFail::Network(e)) => {
                            tracing::warn!("ignored a message: {e}");
                        }
                    },
                    Some(Ok(Message::Binary(b))) => match parse(&b, &key) {
                        Ok(m) => {
                            let _ = tx.send((id, LinkEvent::Msg(Box::new(m))));
                        }
                        Err(ConnectFail::Refused(e) | ConnectFail::Network(e)) => {
                            tracing::warn!("ignored a message: {e}");
                        }
                    },
                    Some(Ok(Message::Close(f))) => {
                        break f.map_or("closed without a reason".into(), |f| {
                            format!(
                                "closed (code {}): {}",
                                u16::from(f.code),
                                redact(&f.reason, &key)
                            )
                        });
                    }
                    Some(Ok(_)) => {}
                    Some(Err(e)) => break redact(&e.to_string(), &key),
                    None => break "the connection ended".into(),
                }
            };
            let _ = tx.send((id, LinkEvent::Ended(why)));
        });
        if self.gave_up.take().is_some() {
            tracing::info!(
                dropped = self.dropped_while_lost,
                "reached the server again; messages left from the outage were dropped"
            );
            self.dropped_while_lost = 0;
        }
        Ok(Link { id, sink, reader })
    }

    async fn drop_link(&mut self) {
        if let Some(l) = self.link.take() {
            close_link(l).await;
        }
    }
}

async fn close_link(mut l: Link) {
    l.reader.abort();
    let _ = tokio::time::timeout(Duration::from_secs(2), l.sink.close()).await;
}

fn parse(bytes: &[u8], key: &str) -> Result<ServerMessage, ConnectFail> {
    serde_json::from_slice(bytes).map_err(|e| {
        ConnectFail::Network(VoiceError::Protocol(format!(
            "{e}: {}",
            redact(
                &String::from_utf8_lossy(&bytes[..bytes.len().min(120)]),
                key
            )
        )))
    })
}

async fn sleep_until(at: Option<Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t.into()).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The language is pinned for the voice and both transcripts.
    #[test]
    fn the_language_is_pinned_everywhere() {
        let mut cfg = SessionConfig::new("gemini-4-live", "k", Mode::Always);
        cfg.language = Some("en-GB".into());
        let s = serde_json::to_value(cfg.setup(None)).unwrap();
        let s = &s["setup"];
        assert_eq!(
            s["generationConfig"]["speechConfig"]["languageCode"],
            "en-GB"
        );
        assert_eq!(
            s["inputAudioTranscription"]["languageCodes"],
            serde_json::json!(["en-GB"])
        );
        assert_eq!(
            s["outputAudioTranscription"]["languageCodes"],
            serde_json::json!(["en-GB"])
        );
    }
}
