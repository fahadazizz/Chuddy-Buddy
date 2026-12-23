//! The session manager against a fake Gemini Live server that speaks the same
//! protocol and misbehaves on command: drops connections (between and during
//! replies), warns before closing (goAway), refuses a resumption handle or a
//! key, closes idle connections, and goes offline. Each conversation keeps a
//! remembered word, so "the context carried over" is checked by asking for it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_voice::{Event, Mode, Session, SessionConfig};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

const KEY: &str = "test-key";

#[derive(Default)]
struct State {
    connections: u32,
    /// The handle each connection's setup carried.
    setups: Vec<Option<String>>,
    handle_to_session: HashMap<String, u32>,
    words: HashMap<u32, String>,
    sessions: u32,
    handles: u32,
    newest: u32,
    open: u32,
    max_open: u32,
    speech_bytes: usize,
    /// Per connection: bytes of speech in the turn being marked
    /// (activityStart..activityEnd). Like Gemini, a connection only knows
    /// the turns it was given.
    activity: HashMap<u32, usize>,
    /// Per connection: whether setup turned the server's own speech detection off.
    vad_disabled: Vec<bool>,
    /// Per connection: the order of realtime input kinds received.
    order: Vec<Vec<&'static str>>,
    silence_frames: u32,
    refuse_handles: bool,
    idle_close: Option<Duration>,
    /// Don't answer finished turns (the answer is lost with the connection).
    no_answers: bool,
    down: bool,
}

#[derive(Clone, Copy, Debug)]
enum Ctl {
    Drop,
    GoAway(f64),
}

struct Fake {
    url: String,
    state: Arc<Mutex<State>>,
    ctl: broadcast::Sender<Ctl>,
}

impl Fake {
    async fn start() -> Self {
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
                tokio::spawn(serve(tcp, st.clone(), c.subscribe()));
            }
        });
        Self { url, state, ctl }
    }

    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn send(&self, c: Ctl) {
        let _ = self.ctl.send(c);
    }

    fn config(&self, mode: Mode) -> SessionConfig {
        let mut c = SessionConfig::new("fake-live", KEY, mode);
        c.endpoint = self.url.clone();
        c.backoff = [50, 100, 200, 400].map(Duration::from_millis).to_vec();
        c.connect_within = Duration::from_secs(3);
        c.setup_within = Duration::from_secs(3);
        c
    }
}

fn new_handle(st: &mut State, session: u32) -> String {
    st.handles += 1;
    let h = format!("h{}", st.handles);
    st.handle_to_session.insert(h.clone(), session);
    h
}

async fn serve(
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
    let audio = |n: usize| {
        use base64::Engine;
        json!({"serverContent": {"modelTurn": {"parts": [{"inlineData": {
            "mimeType": "audio/pcm;rate=24000",
            "data": base64::engine::general_purpose::STANDARD.encode(vec![1u8; n])}}]}}})
    };
    let mut last_input = Instant::now();
    let mut ends_at: Option<Instant> = None;
    loop {
        let idle = st.lock().unwrap().idle_close;
        let mut wake = idle.map(|d| last_input + d);
        if let Some(e) = ends_at {
            wake = Some(wake.map_or(e, |w| w.min(e)));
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
                if ends_at.is_some_and(|e| Instant::now() >= e) {
                    let _ = ws.send(close(1000, "connection lifetime reached")).await;
                } else {
                    let _ = ws.send(close(1008, "idle")).await;
                }
                break;
            }
        }
    }
    return_open(&st);
}

fn return_open(st: &Arc<Mutex<State>>) {
    st.lock().unwrap().open -= 1;
}

/// Events until `done` matches one; panics with what came if it takes longer than `within`.
async fn until(s: &mut Session, within: Duration, done: impl Fn(&Event) -> bool) -> Vec<Event> {
    let mut seen = Vec::new();
    let end = Instant::now() + within;
    loop {
        match tokio::time::timeout_at(end.into(), s.next_event()).await {
            Ok(Some(e)) => {
                let stop = done(&e);
                seen.push(e);
                if stop {
                    return seen;
                }
            }
            Ok(None) => panic!("the session ended; saw {seen:?}"),
            Err(_) => panic!("timed out; saw {seen:?}"),
        }
    }
}

/// Asks for the remembered word and returns what Buddy "said".
async fn word(s: &mut Session) -> String {
    s.text("what word?");
    let ev = until(s, Duration::from_secs(5), |e| *e == Event::TurnComplete).await;
    ev.iter()
        .filter_map(|e| match e {
            Event::Said(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

async fn remember(s: &mut Session, w: &str) {
    s.text(format!("remember {w}"));
    until(s, Duration::from_secs(5), |e| *e == Event::TurnComplete).await;
}

const LONG: Mode = Mode::OnDemand {
    keep_open: Duration::from_secs(60),
};

#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_works_and_connections_are_counted() {
    let fake = Fake::start().await;
    let usage = std::env::temp_dir().join(format!("buddy-voice-usage-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&usage);
    let mut cfg = fake.config(LONG);
    cfg.usage_file = Some(usage.clone());
    let mut s = Session::start(cfg);
    s.text("remember cobalt");
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert_eq!(
        ev[0],
        Event::Connected {
            connection: 1,
            resumed: false
        }
    );
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Audio(a) if a.len() == 480))
    );
    assert!(ev.contains(&Event::Said("ok".into())));
    assert_eq!(word(&mut s).await, "cobalt");
    assert_eq!(buddy_voice::usage::requests_today(&usage, "fake-live"), 1);
    s.close().await;
    let _ = std::fs::remove_file(&usage);
}

#[tokio::test(flavor = "multi_thread")]
async fn ten_drops_are_resumed_and_the_conversation_is_kept() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "saffron").await;
    for n in 2..=11 {
        let t = Instant::now();
        fake.send(Ctl::Drop);
        let ev = until(&mut s, Duration::from_secs(5), |e| {
            matches!(e, Event::Connected { .. })
        })
        .await;
        assert_eq!(
            ev.last(),
            Some(&Event::Connected {
                connection: n,
                resumed: true
            }),
            "drop {n}: {ev:?}"
        );
        assert!(
            t.elapsed() < Duration::from_secs(2),
            "drop {n} took {:?}",
            t.elapsed()
        );
        assert_eq!(word(&mut s).await, "saffron", "after drop {n}");
    }
    {
        let st = fake.st();
        assert_eq!(st.connections, 11);
        assert!(
            st.setups[1..].iter().all(Option::is_some),
            "every reconnect resumed"
        );
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_drop_mid_reply_is_reported_and_resumed() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "teal").await;
    s.text("long");
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Audio(_))
    })
    .await;
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    assert!(ev.contains(&Event::TurnLost), "{ev:?}");
    assert_eq!(
        ev.last(),
        Some(&Event::Connected {
            connection: 2,
            resumed: true
        })
    );
    assert_eq!(word(&mut s).await, "teal");
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn go_away_hands_over_before_the_old_connection_ends() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "indigo").await;
    // Between replies: hands over at once.
    fake.send(Ctl::GoAway(3.0));
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::HandedOver { .. })
    })
    .await;
    assert!(ev.iter().any(|e| matches!(e, Event::GoAway(_))), "{ev:?}");
    assert_eq!(ev.last(), Some(&Event::HandedOver { connection: 2 }));
    assert!(
        !ev.iter()
            .any(|e| matches!(e, Event::Reconnecting { .. } | Event::TurnLost))
    );
    assert_eq!(word(&mut s).await, "indigo");
    // During a reply: the reply finishes first, then the hand-over.
    s.text("long");
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Audio(_))
    })
    .await;
    fake.send(Ctl::GoAway(5.0));
    let ev = until(&mut s, Duration::from_secs(8), |e| {
        matches!(e, Event::HandedOver { .. })
    })
    .await;
    let done = ev
        .iter()
        .position(|e| *e == Event::TurnComplete)
        .expect("reply finished");
    let over = ev
        .iter()
        .position(|e| matches!(e, Event::HandedOver { .. }))
        .unwrap();
    assert!(done < over, "handed over mid-reply: {ev:?}");
    assert!(!ev.contains(&Event::TurnLost));
    assert_eq!(word(&mut s).await, "indigo");
    {
        let st = fake.st();
        assert_eq!(
            st.max_open, 2,
            "the next connection opened before the old one closed"
        );
        assert_eq!(st.connections, 3);
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn always_mode_keeps_an_idle_connection_alive_with_silence() {
    let fake = Fake::start().await;
    fake.st().idle_close = Some(Duration::from_millis(1500));
    // Control: without keep-alive the fake really closes idle connections.
    let mut cfg = fake.config(Mode::Always);
    cfg.keepalive_after = Duration::from_secs(60);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Reconnecting { .. })
    })
    .await;
    s.close().await;

    let fake = Fake::start().await;
    fake.st().idle_close = Some(Duration::from_millis(1500));
    let mut cfg = fake.config(Mode::Always);
    cfg.keepalive_after = Duration::from_millis(500);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    let quiet = tokio::time::timeout(Duration::from_secs(5), s.next_event()).await;
    assert!(quiet.is_err(), "something happened while idle: {quiet:?}");
    {
        let st = fake.st();
        assert_eq!(st.connections, 1, "never closed for idleness");
        assert!(
            st.silence_frames >= 8,
            "keep-alive frames: {}",
            st.silence_frames
        );
        assert_eq!(st.speech_bytes, 0);
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn on_demand_closes_when_quiet_and_resumes_on_the_next_input() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::OnDemand {
        keep_open: Duration::from_millis(800),
    }));
    // Nothing connects until there is input.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.st().connections, 0);
    remember(&mut s, "amber").await;
    until(&mut s, Duration::from_secs(3), |e| *e == Event::Closed).await;
    // The server sees the close a moment after Buddy sends it.
    let t = Instant::now();
    while fake.st().open != 0 {
        assert!(
            t.elapsed() < Duration::from_secs(1),
            "the connection stayed open"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    s.text("what word?");
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert_eq!(
        ev[0],
        Event::Connected {
            connection: 2,
            resumed: true
        }
    );
    assert!(ev.contains(&Event::Said("amber".into())), "{ev:?}");
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_wrong_key_is_reported_at_once() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(LONG);
    cfg.key = "wrong-key".into();
    let mut s = Session::start(cfg);
    s.text("hello");
    let ev = until(&mut s, Duration::from_secs(3), |e| {
        matches!(e, Event::Lost(_))
    })
    .await;
    let Some(Event::Lost(why)) = ev.last() else {
        unreachable!()
    };
    assert!(
        why.contains("1008") && why.contains("API key not valid"),
        "{why}"
    );
    assert!(!why.contains("wrong-key"), "the key leaked: {why}");
    assert!(
        !ev.iter().any(|e| matches!(e, Event::Reconnecting { .. })),
        "{ev:?}"
    );
    assert_eq!(fake.st().connections, 1);
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_handle_starts_fresh_and_says_so() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "olive").await;
    fake.st().refuse_handles = true;
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    assert!(ev.contains(&Event::ContextLost), "{ev:?}");
    assert_eq!(
        ev.last(),
        Some(&Event::Connected {
            connection: 3,
            resumed: false
        })
    );
    assert_eq!(word(&mut s).await, "none", "a fresh conversation");
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_is_given_up_after_the_backoff() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    fake.st().down = true;
    let t = Instant::now();
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Lost(_))
    })
    .await;
    let waits: Vec<_> = ev
        .iter()
        .filter_map(|e| match e {
            Event::Reconnecting { after, .. } => Some(after.as_millis()),
            _ => None,
        })
        .collect();
    assert_eq!(waits, [50, 100, 200, 400]);
    assert!(t.elapsed() >= Duration::from_millis(750));
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn microphone_audio_that_waited_through_an_outage_is_dropped() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(900)];
    // Without push-to-talk: the server listens for speech itself.
    cfg.push_to_talk = false;
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    fake.send(Ctl::Drop);
    until(&mut s, Duration::from_secs(3), |e| {
        matches!(e, Event::Reconnecting { .. })
    })
    .await;
    // Speech during the outage: 10 frames of 20 ms.
    for _ in 0..10 {
        s.audio(vec![7u8; 640]);
    }
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::DroppedAudio(_))
    })
    .await;
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Connected { resumed: true, .. })),
        "{ev:?}"
    );
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(
        fake.st().speech_bytes,
        0,
        "stale speech must not be sent late"
    );
    // Fresh speech is sent.
    s.audio(vec![7u8; 640]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.st().speech_bytes, 640);
    s.close().await;
}

/// One push-to-talk turn: 20 ms frames between the markers.
async fn talk(s: &mut Session, frames: usize) -> Vec<Event> {
    s.activity_start();
    for _ in 0..frames {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    until(s, Duration::from_secs(5), |e| *e == Event::TurnComplete).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_push_to_talk_turn_arrives_whole_and_in_order() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(LONG));
    // On demand: the first turn also opens the connection.
    let ev = talk(&mut s, 50).await;
    assert_eq!(
        ev[0],
        Event::Connected {
            connection: 1,
            resumed: false
        }
    );
    assert!(
        ev.contains(&Event::Said("heard 32000 bytes".into())),
        "{ev:?}"
    );
    let ev = talk(&mut s, 10).await;
    assert!(
        ev.contains(&Event::Said("heard 6400 bytes".into())),
        "{ev:?}"
    );
    {
        let st = fake.st();
        assert_eq!(
            st.vad_disabled,
            vec![true],
            "the server's own speech detection is off"
        );
        assert_eq!(
            st.order[0],
            ["start", "audio", "end", "start", "audio", "end"]
        );
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_first_connection_loses_no_words() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(LONG);
    // Against Gemini the first connection takes about a second; here the
    // first attempts fail and the back-off takes ~1.5 s, all of it spent
    // while the person is talking.
    cfg.backoff = [500, 1000].map(Duration::from_millis).to_vec();
    let mut s = Session::start(cfg);
    fake.st().down = true;
    s.activity_start();
    for _ in 0..50 {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    tokio::time::sleep(Duration::from_millis(700)).await;
    fake.st().down = false;
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        !ev.iter().any(|e| matches!(e, Event::DroppedAudio(_))),
        "{ev:?}"
    );
    assert!(
        ev.iter().any(|e| matches!(e, Event::Reconnecting { .. })),
        "the connection really was slow: {ev:?}"
    );
    assert!(
        ev.contains(&Event::Said("heard 32000 bytes".into())),
        "{ev:?}"
    );
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn push_to_talk_speech_survives_a_drop_mid_turn() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(600)];
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    s.activity_start();
    for _ in 0..10 {
        s.audio(vec![7u8; 640]);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    fake.send(Ctl::Drop);
    until(&mut s, Duration::from_secs(3), |e| {
        matches!(e, Event::Reconnecting { .. })
    })
    .await;
    // Still talking during the outage.
    for _ in 0..10 {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        !ev.iter().any(|e| matches!(e, Event::DroppedAudio(_))),
        "{ev:?}"
    );
    // The new connection is given the whole turn: what was said before the
    // drop (sent to a connection that died) and during the outage.
    assert!(
        ev.contains(&Event::Said("heard 12800 bytes".into())),
        "{ev:?}"
    );
    {
        let st = fake.st();
        assert_eq!(
            st.order[1],
            ["start", "audio", "end"],
            "a marked turn on the new connection"
        );
    }
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_question_whose_answer_was_cut_off_is_asked_again() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    // The whole turn reaches Gemini, then the connection dies before the answer.
    fake.st().no_answers = true;
    s.activity_start();
    for _ in 0..25 {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert_eq!(fake.st().order[0], ["start", "audio", "end"]);
    fake.st().no_answers = false;
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        ev.contains(&Event::Said("heard 16000 bytes".into())),
        "{ev:?}"
    );
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_hand_over_while_the_person_talks_keeps_the_whole_turn() {
    let fake = Fake::start().await;
    let mut s = Session::start(fake.config(Mode::Always));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    s.activity_start();
    for _ in 0..10 {
        s.audio(vec![7u8; 640]);
    }
    // Google warns while the key is still held; the next connection takes over.
    fake.send(Ctl::GoAway(3.0));
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::HandedOver { .. })
    })
    .await;
    for _ in 0..10 {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        ev.contains(&Event::Said("heard 12800 bytes".into())),
        "{ev:?}"
    );
    s.close().await;
}
