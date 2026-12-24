//! A fake Gemini Live server for tests: it speaks the protocol, counts what
//! it was sent, and can drop connections, hand them over, or stay down.
#![allow(dead_code)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_voice::{Mode, SessionConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

pub const KEY: &str = "test-key";

#[derive(Default)]
pub struct State {
    pub connections: u32,
    /// The handle each connection's setup carried.
    pub setups: Vec<Option<String>>,
    pub handle_to_session: HashMap<String, u32>,
    pub words: HashMap<u32, String>,
    pub sessions: u32,
    pub handles: u32,
    pub newest: u32,
    pub open: u32,
    pub max_open: u32,
    pub speech_bytes: usize,
    /// Per connection: bytes of speech in the turn being marked
    /// (activityStart..activityEnd). Like Gemini, a connection only knows
    /// the turns it was given.
    pub activity: HashMap<u32, usize>,
    /// Per connection: whether setup turned the server's own speech detection off.
    pub vad_disabled: Vec<bool>,
    /// Per connection: the order of realtime input kinds received.
    pub order: Vec<Vec<&'static str>>,
    pub silence_frames: u32,
    pub refuse_handles: bool,
    pub idle_close: Option<Duration>,
    /// Don't answer finished turns (the answer is lost with the connection).
    pub no_answers: bool,
    /// Answer push-to-talk turns as Gemini speaks: this many 100 ms pieces
    /// of audio in real time, cut off (`interrupted`) when a new turn starts.
    pub spoken_pieces: u32,
    /// Answers cut off because a new turn started.
    pub interruptions: u32,
    /// With `spoken_pieces`: what Buddy says (its transcript), instead of
    /// "heard N bytes".
    pub reply_text: Option<String>,
    /// With `spoken_pieces`: before answering a turn, call this tool and
    /// answer only once its response comes, as Gemini does.
    pub call_tool: Option<String>,
    /// Tool responses received: (id, name, response).
    pub tool_responses: Vec<(String, String, Value)>,
    /// With `call_tool`: the call's arguments.
    pub call_args: Value,
    /// With `call_tool`: cancel the call this long after making it (as
    /// Gemini does when the person speaks over it), then answer without it.
    pub cancel_call_after: Option<Duration>,
    pub down: bool,
    /// Connections are accepted and then never answered (a network that
    /// hangs rather than refuses).
    pub hangs: bool,
    /// With `call_tool`: as Gemini with a non-blocking function: the reply
    /// is spoken at once, and the tool's answer, unless scheduled SILENT,
    /// brings a second reply ("follow-up") once the first is done.
    pub tool_non_blocking: bool,
    /// With `tool_non_blocking`: speak the follow-up even for SILENT (a
    /// server that misbehaves, to test Buddy's own guard).
    pub follow_up_even_if_silent: bool,
    /// With `tool_non_blocking`: as real Gemini does, say nothing and close
    /// the turn at once; the reply comes only with the tool's answer.
    pub quiet_until_tool_answer: bool,
    /// With `call_tool` (blocking): close the turn right after the call,
    /// before its answer (the reply still comes after the answer).
    pub complete_before_tool_answer: bool,
    /// Each tool response's `scheduling`, as sent.
    pub tool_schedulings: Vec<Option<String>>,
    /// As real Gemini (measured with `buddy voice probe-resume` and an
    /// acceptance run's trace): one resumption handle per connection, at
    /// setup, and resuming with it restores the session as it is now, turn
    /// and all; an answer under way when the connection drops goes on
    /// being generated in real time, and a connection resuming the session
    /// streams the rest from wherever it has got to.
    pub like_gemini: bool,
    /// With `like_gemini`, per session: the answer generated while no one
    /// is connected: pieces left, since when, its text.
    pub generating: HashMap<u32, (u32, Instant, String)>,
    /// With `like_gemini`: answers resumed on a new connection.
    pub resumed_answers: u32,
    /// With `spoken_pieces`: a push-to-talk answer starts this long after
    /// the turn ends.
    pub answer_delay: Option<Duration>,
    /// A new turn doesn't cancel an answer that hasn't begun: it is spoken
    /// anyway, as seen on real Gemini when the person asked again quickly.
    pub late_answers: bool,
    /// History given at the start of a connection: its session, whether
    /// setup asked for it (`historyConfig`), and its turns (role, text).
    pub histories: Vec<(u32, bool, Turns)>,
    /// Realtime input that came before the history ended (Google's rule:
    /// none until the history's `turnComplete`); the connection is closed.
    pub history_out_of_order: u32,
}

#[derive(Clone, Copy, Debug)]
pub enum Ctl {
    Drop,
    GoAway(f64),
}

pub struct Fake {
    pub url: String,
    pub state: Arc<Mutex<State>>,
    pub ctl: broadcast::Sender<Ctl>,
}

impl Fake {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/live", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let (ctl, _) = broadcast::channel(16);
        let (st, c) = (state.clone(), ctl.clone());
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                if st.lock().unwrap().down {
                    drop(tcp);
                    continue;
                }
                if st.lock().unwrap().hangs {
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_secs(120)).await;
                        drop(tcp);
                    });
                    continue;
                }
                tokio::spawn(serve(tcp, st.clone(), c.subscribe()));
            }
        });
        Self { url, state, ctl }
    }

    pub fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub fn send(&self, c: Ctl) {
        let _ = self.ctl.send(c);
    }

    pub fn config(&self, mode: Mode) -> SessionConfig {
        let mut c = SessionConfig::new("fake-live", KEY, mode);
        c.endpoint = self.url.clone();
        c.backoff = [50, 100, 200, 400].map(Duration::from_millis).to_vec();
        c.connect_within = Duration::from_secs(3);
        c.setup_within = Duration::from_secs(3);
        c
    }
}

/// Conversation turns as (role, text).
pub type Turns = Vec<(String, String)>;

pub fn new_handle(st: &mut State, session: u32) -> String {
    st.handles += 1;
    let h = format!("h{}", st.handles);
    st.handle_to_session.insert(h.clone(), session);
    h
}

pub async fn serve(
    tcp: tokio::net::TcpStream,
    st: Arc<Mutex<State>>,
    mut ctl: broadcast::Receiver<Ctl>,
) {
    let uri = Arc::new(Mutex::new(String::new()));
    let u = uri.clone();
    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(
        tcp,
        move |req: &tokio_tungstenite::tungstenite::handshake::server::Request, resp| {
            *u.lock().unwrap() = req.uri().to_string();
            Ok(resp)
        },
    )
    .await
    else {
        return;
    };
    let close = |code: u16, why: &str| {
        Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: why.to_owned().into(),
        }))
    };
    let Some(Ok(Message::Text(first))) = ws.next().await else {
        return;
    };
    let setup: Value = serde_json::from_str(&first).unwrap();
    assert!(
        setup["setup"]["model"]
            .as_str()
            .unwrap()
            .starts_with("models/")
    );
    assert!(setup["setup"]["contextWindowCompression"]["slidingWindow"].is_object());
    let handle = setup["setup"]["sessionResumption"]["handle"]
        .as_str()
        .map(str::to_owned);
    let asks_history = setup["setup"]["historyConfig"]["initialHistoryInClientContent"] == true;
    let key_ok = uri.lock().unwrap().ends_with(&format!("key={KEY}"));
    let accepted: Result<(u32, u32, String), &str> = (|| {
        let mut s = st.lock().unwrap();
        s.connections += 1;
        let id = s.connections;
        s.setups.push(handle.clone());
        s.vad_disabled.push(
            setup["setup"]["realtimeInputConfig"]["automaticActivityDetection"]["disabled"] == true,
        );
        s.order.push(Vec::new());
        if !key_ok {
            return Err("API key not valid");
        }
        let session = match &handle {
            Some(h) => match s.handle_to_session.get(h).copied() {
                Some(sess) if !s.refuse_handles => sess,
                _ => return Err("session not found"),
            },
            None => {
                s.sessions += 1;
                s.sessions
            }
        };
        s.newest = id;
        s.open += 1;
        s.max_open = s.max_open.max(s.open);
        let h = new_handle(&mut s, session);
        Ok((id, session, h))
    })();
    let (id, session, first_handle) = match accepted {
        Ok(a) => a,
        Err(why) => {
            let _ = ws.send(close(1008, why)).await;
            return;
        }
    };
    let j = |v: Value| Message::text(v.to_string());
    let _ = ws.send(j(json!({"setupComplete": {}}))).await;
    let _ = ws
        .send(j(
            json!({"sessionResumptionUpdate": {"newHandle": first_handle, "resumable": true}}),
        ))
        .await;
    const PIECE: Duration = Duration::from_millis(100);
    // An answer being spoken: pieces left, when the next is due, its text.
    let mut speaking: Option<(u32, Instant, String)> = None;
    {
        let mut s = st.lock().unwrap();
        if s.like_gemini
            && let Some((left, since, text)) = s.generating.remove(&session)
        {
            // Generated while away is lost; the rest streams from here.
            let gone = (since.elapsed().as_millis() / PIECE.as_millis()) as u32;
            if left > gone {
                s.resumed_answers += 1;
                speaking = Some((left - gone, Instant::now(), format!("{text} (went on)")));
            }
        }
    }
    if let Some((_, _, text)) = &speaking {
        let _ = ws
            .send(j(
                json!({"serverContent": {"outputTranscription": {"text": text}}}),
            ))
            .await;
    }
    let audio = |n: usize| {
        use base64::Engine;
        json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {
            "mimeType": "audio/pcm;rate=24000",
            "data": base64::engine::general_purpose::STANDARD.encode(vec![1u8; n])}}]}}})
    };
    let mut last_input = Instant::now();
    let mut ends_at: Option<Instant> = None;
    // An answer waiting for its tool call's response: pieces, text.
    let mut after_tool: Option<(u32, String)> = None;
    let mut calls = 0u32;
    // A non-blocking call's follow-up: owed (pieces), and one waiting for
    // the current reply to end.
    let mut follow_up_owed: Option<u32> = None;
    let mut follow_up_next: Option<u32> = None;
    // A call to cancel: when, and its id.
    let mut cancel_at: Option<(Instant, String)> = None;
    // Whether the answer being spoken has sent any audio yet.
    let mut begun = speaking.is_some();
    // Until the history's turnComplete, only history may come.
    let mut history_open = asks_history;
    loop {
        let idle = st.lock().unwrap().idle_close;
        let mut wake = idle.map(|d| last_input + d);
        if let Some(e) = ends_at {
            wake = Some(wake.map_or(e, |w| w.min(e)));
        }
        if let Some((at, _)) = &cancel_at {
            wake = Some(wake.map_or(*at, |w| w.min(*at)));
        }
        if let Some((_, at, _)) = &speaking {
            wake = Some(wake.map_or(*at, |w| w.min(*at)));
        }
        let sleeper = async move {
            match wake {
                Some(t) => tokio::time::sleep_until(t.into()).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            msg = ws.next() => {
                let Some(Ok(msg)) = msg else { break };
                let Message::Text(t) = msg else {
                    if matches!(msg, Message::Close(_)) { break }
                    continue;
                };
                last_input = Instant::now();
                let v: Value = serde_json::from_str(&t).unwrap();
                if let Some(turns) = v["clientContent"]["turns"].as_array() {
                    let got: Vec<(String, String)> = turns
                        .iter()
                        .map(|t| {
                            let text: String = t["parts"]
                                .as_array()
                                .map(|ps| ps.iter().filter_map(|p| p["text"].as_str()).collect())
                                .unwrap_or_default();
                            (t["role"].as_str().unwrap_or_default().to_owned(), text)
                        })
                        .collect();
                    let mut s = st.lock().unwrap();
                    for (role, text) in &got {
                        if role == "user" && let Some(w) = text.strip_prefix("remember ") {
                            s.words.insert(session, w.to_owned());
                        }
                    }
                    s.histories.push((session, asks_history, got));
                    if v["clientContent"]["turnComplete"] == true {
                        history_open = false;
                    }
                    continue;
                }
                if history_open && v.get("realtimeInput").is_some() {
                    st.lock().unwrap().history_out_of_order += 1;
                    let _ = ws.send(close(1007, "realtime input before the history ended")).await;
                    break;
                }
                if let Some(rs) = v["toolResponse"]["functionResponses"].as_array() {
                    let silent_ok = {
                        let mut s = st.lock().unwrap();
                        let mut silent = false;
                        for f in rs {
                            s.tool_responses.push((
                                f["id"].as_str().unwrap_or_default().to_owned(),
                                f["name"].as_str().unwrap_or_default().to_owned(),
                                f["response"].clone(),
                            ));
                            let sch = f["scheduling"].as_str().map(str::to_owned);
                            silent |= sch.as_deref() == Some("SILENT");
                            s.tool_schedulings.push(sch);
                        }
                        !silent || s.follow_up_even_if_silent
                    };
                    if let Some(pieces) = follow_up_owed.take() && silent_ok {
                        if speaking.is_some() {
                            follow_up_next = Some(pieces);
                        } else {
                            let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": "follow-up"}}}))).await;
                            speaking = Some((pieces, Instant::now(), "follow-up".into()));
                        }
                    }
                    if let Some((pieces, reply)) = after_tool.take() {
                        let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": reply}}}))).await;
                        speaking = Some((pieces, Instant::now(), reply));
                    }
                    continue;
                }
                let r = &v["realtimeInput"];
                if let Some(data) = r["audio"]["data"].as_str() {
                    use base64::Engine;
                    let pcm = base64::engine::general_purpose::STANDARD.decode(data).unwrap();
                    let mut s = st.lock().unwrap();
                    if pcm.iter().all(|&b| b == 0) { s.silence_frames += 1 } else { s.speech_bytes += pcm.len() }
                    if let Some(a) = s.activity.get_mut(&id) { *a += pcm.len() }
                    let c = (id - 1) as usize;
                    if s.order[c].last() != Some(&"audio") { s.order[c].push("audio") }
                    continue;
                }
                if r.get("activityStart").is_some() {
                    let keep = !begun && st.lock().unwrap().late_answers;
                    if !keep && speaking.take().is_some() {
                        // The person spoke over the answer: Gemini stops it.
                        st.lock().unwrap().interruptions += 1;
                        let _ = ws.send(j(json!({"serverContent": {"interrupted": true}}))).await;
                    }
                    let mut s = st.lock().unwrap();
                    s.activity.insert(id, 0);
                    s.order[(id - 1) as usize].push("start");
                    continue;
                }
                let heard = if r.get("activityEnd").is_some() {
                    let mut s = st.lock().unwrap();
                    s.order[(id - 1) as usize].push("end");
                    Some(s.activity.remove(&id).unwrap_or(0))
                } else {
                    None
                };
                let owned;
                let text: &str = match (heard, r["text"].as_str()) {
                    (Some(n), _) => { owned = format!("__heard {n}"); &owned }
                    (None, Some(t)) => t,
                    (None, None) => continue,
                };
                if heard.is_some() && st.lock().unwrap().no_answers { continue }
                let reply = if let Some(n) = text.strip_prefix("__heard ") {
                    format!("heard {n} bytes")
                } else if let Some(w) = text.strip_prefix("remember ") {
                    st.lock().unwrap().words.insert(session, w.to_owned());
                    "ok".to_owned()
                } else if text == "what word?" {
                    st.lock().unwrap().words.get(&session).cloned().unwrap_or_else(|| "none".into())
                } else if text == "long" {
                    // A reply that takes a second, in 10 pieces.
                    for _ in 0..10 {
                        if ws.send(j(audio(4800))).await.is_err() { return_open(&st); return; }
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_millis(100)) => {}
                            c = ctl.recv() => match c {
                                Ok(Ctl::Drop) if st.lock().unwrap().newest == id => { return_open(&st); return; }
                                Ok(Ctl::GoAway(secs)) if st.lock().unwrap().newest == id => {
                                    let _ = ws.send(j(json!({"goAway": {"timeLeft": format!("{secs}s")}}))).await;
                                    ends_at = Some(Instant::now() + Duration::from_secs_f64(secs));
                                }
                                _ => {}
                            }
                        }
                    }
                    "long done".to_owned()
                } else {
                    "?".to_owned()
                };
                let (pieces, text, tool) = {
                    let s = st.lock().unwrap();
                    (s.spoken_pieces, s.reply_text.clone(), s.call_tool.clone())
                };
                if heard.is_some() && pieces > 0 {
                    let reply = text.unwrap_or(reply);
                    if let Some(name) = tool {
                        calls += 1;
                        let args = st.lock().unwrap().call_args.clone();
                        let args = if args.is_null() { json!({}) } else { args };
                        let _ = ws.send(j(json!({"toolCall": {"functionCalls": [{"id": format!("call-{calls}"), "name": name, "args": args}]}}))).await;
                        let (non_blocking, complete_early) = {
                            let s = st.lock().unwrap();
                            (s.tool_non_blocking, s.complete_before_tool_answer)
                        };
                        if non_blocking {
                            follow_up_owed = Some(pieces);
                            if st.lock().unwrap().quiet_until_tool_answer {
                                let _ = ws.send(j(json!({"serverContent": {"turnComplete": true}}))).await;
                                continue;
                            }
                            let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": reply}}}))).await;
                            speaking = Some((pieces, Instant::now(), reply));
                            continue;
                        }
                        if complete_early {
                            let _ = ws.send(j(json!({"serverContent": {"turnComplete": true}}))).await;
                        }
                        after_tool = Some((pieces, reply));
                        if let Some(d) = st.lock().unwrap().cancel_call_after {
                            cancel_at = Some((Instant::now() + d, format!("call-{calls}")));
                        }
                        continue;
                    }
                    let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": reply}}}))).await;
                    let delay = st.lock().unwrap().answer_delay.unwrap_or_default();
                    speaking = Some((pieces, Instant::now() + delay, reply));
                    begun = false;
                    continue;
                }
                let _ = ws.send(j(audio(480))).await;
                let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": reply}}}))).await;
                let _ = ws.send(j(json!({"serverContent": {"turnComplete": true}, "usageMetadata": {"totalTokenCount": 100}}))).await;
                let h = new_handle(&mut st.lock().unwrap(), session);
                let _ = ws.send(j(json!({"sessionResumptionUpdate": {"newHandle": h, "resumable": true}}))).await;
            }
            c = ctl.recv() => match c {
                Ok(Ctl::Drop) if st.lock().unwrap().newest == id => break, // no close frame
                Ok(Ctl::GoAway(secs)) if st.lock().unwrap().newest == id => {
                    let _ = ws.send(j(json!({"goAway": {"timeLeft": format!("{secs}s")}}))).await;
                    ends_at = Some(Instant::now() + Duration::from_secs_f64(secs));
                }
                _ => {}
            },
            () = sleeper => {
                if cancel_at.as_ref().is_some_and(|(at, _)| Instant::now() >= *at) {
                    let (_, id) = cancel_at.take().unwrap();
                    let _ = ws.send(j(json!({"toolCallCancellation": {"ids": [id]}}))).await;
                    if let Some((pieces, reply)) = after_tool.take() {
                        let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": reply}}}))).await;
                        speaking = Some((pieces, Instant::now(), reply));
                    }
                    continue;
                }
                if let Some((left, at, _)) = speaking.as_mut() && Instant::now() >= *at {
                    // 100 ms of 24 kHz 16-bit audio.
                    if ws.send(j(audio(4800))).await.is_err() { break }
                    begun = true;
                    *left -= 1;
                    *at += PIECE;
                    if *left == 0 {
                        speaking = None;
                        let _ = ws.send(j(json!({"serverContent": {"turnComplete": true}, "usageMetadata": {"totalTokenCount": 100}}))).await;
                        let h = new_handle(&mut st.lock().unwrap(), session);
                        let _ = ws.send(j(json!({"sessionResumptionUpdate": {"newHandle": h, "resumable": true}}))).await;
                        if let Some(pieces) = follow_up_next.take() {
                            let _ = ws.send(j(json!({"serverContent": {"outputTranscription": {"text": "follow-up"}}}))).await;
                            speaking = Some((pieces, Instant::now(), "follow-up".into()));
                        }
                    }
                    continue;
                }
                if ends_at.is_some_and(|e| Instant::now() >= e) {
                    let _ = ws.send(close(1000, "connection lifetime reached")).await;
                } else {
                    let _ = ws.send(close(1008, "idle")).await;
                }
                break;
            }
        }
    }
    {
        let mut s = st.lock().unwrap();
        if s.like_gemini
            && let Some((left, _, text)) = speaking
        {
            s.generating.insert(session, (left, Instant::now(), text));
        }
    }
    return_open(&st);
}

pub fn return_open(st: &Arc<Mutex<State>>) {
    st.lock().unwrap().open -= 1;
}
