//! The session manager against a fake Gemini Live server that speaks the same
//! protocol and misbehaves on command: drops connections (between and during
//! replies), warns before closing (goAway), refuses a resumption handle or a
//! key, closes idle connections, and goes offline. Each conversation keeps a
//! remembered word, so "the context carried over" is checked by asking for it.

use std::time::{Duration, Instant};

use buddy_voice::{Event, Mode, Session};

mod support;
use support::*;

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
    // A fresh session at Google's end, given Buddy's record of the
    // conversation: it still knows the word.
    assert_eq!(word(&mut s).await, "olive");
    s.close().await;
}

/// With carrying turned off, a refused handle means a fresh conversation
/// that knows nothing of the old one.
#[tokio::test(flavor = "multi_thread")]
async fn with_carrying_off_a_refused_handle_forgets() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.carry_chars = 0;
    let mut s = Session::start(cfg);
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
    assert_eq!(word(&mut s).await, "none", "a fresh conversation");
    assert!(fake.st().histories.is_empty());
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

/// Gemini unreachable while the person speaks a turn: the session gives up
/// once for that turn, not once per microphone frame queued behind it, and
/// the next turn tries again.
#[tokio::test(flavor = "multi_thread")]
async fn a_turn_spoken_while_offline_is_given_up_once() {
    let fake = Fake::start().await;
    fake.st().down = true;
    let mut s = Session::start(fake.config(LONG));
    let t = Instant::now();
    // One second of speech: 25 frames of 40 ms, as the microphone sends.
    s.activity_start();
    for _ in 0..25 {
        s.audio(vec![0u8; 1280]);
    }
    s.activity_end();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Lost(_))
    })
    .await;
    let given_up = t.elapsed();
    // Nothing more comes for the same turn.
    let more = tokio::time::timeout(Duration::from_secs(3), s.next_event()).await;
    let tries = ev
        .iter()
        .filter(|e| matches!(e, Event::Reconnecting { .. }))
        .count();
    assert_eq!(tries, 4, "{ev:?}");
    assert!(more.is_err(), "the turn was tried again: {more:?}");
    assert!(given_up < Duration::from_secs(2), "{given_up:?}");
    // Back up: the next turn connects and is answered.
    fake.st().down = false;
    s.text("hello");
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        ev.iter().any(|e| matches!(e, Event::Connected { .. })),
        "{ev:?}"
    );
    s.close().await;
}

/// Without push-to-talk audio streams all the time: while the server stays
/// down it tries again at most once per longest back-off wait, not once per
/// frame.
#[tokio::test(flavor = "multi_thread")]
async fn streamed_audio_while_offline_tries_again_only_now_and_then() {
    let fake = Fake::start().await;
    fake.st().down = true;
    let mut cfg = fake.config(LONG);
    cfg.push_to_talk = false;
    cfg.stale_audio = Duration::from_secs(60);
    let mut s = Session::start(cfg);
    let feeding = {
        let started = Instant::now();
        let mut n = 0;
        while started.elapsed() < Duration::from_secs(3) {
            s.audio(vec![0u8; 1280]);
            n += 1;
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        n
    };
    let mut lost = 0;
    while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(1500), s.next_event()).await
    {
        lost += usize::from(matches!(e, Event::Lost(_)));
    }
    // A cycle is ~750 ms of back-off, then 400 ms quiet: 2 or 3 in 3 s.
    assert!(
        (1..=3).contains(&lost),
        "{lost} give-ups for {feeding} frames"
    );
    s.close().await;
}

/// Closing while a connect hangs (the network neither answers nor refuses)
/// ends the session at once, not after the connect and back-off timeouts.
#[tokio::test(flavor = "multi_thread")]
async fn closing_during_a_hanging_connect_is_prompt() {
    let fake = Fake::start().await;
    fake.st().hangs = true;
    let mut cfg = fake.config(LONG);
    cfg.connect_within = Duration::from_secs(30);
    let s = Session::start(cfg);
    s.activity_start();
    for _ in 0..25 {
        s.audio(vec![0u8; 1280]);
    }
    s.activity_end();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let t = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), s.close())
        .await
        .expect("closed");
    assert!(
        t.elapsed() < Duration::from_millis(300),
        "{:?}",
        t.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_by_buddy_mid_turn_is_recovered_like_a_network_drop() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.replay_after = Duration::from_millis(300);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "plum").await;
    // A turn whose answer has not arrived when the cut comes.
    fake.st().no_answers = true;
    s.activity_start();
    for _ in 0..25 {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
    tokio::time::sleep(Duration::from_millis(150)).await;
    fake.st().no_answers = false;
    s.cut();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    let lost = ev.iter().position(|e| *e == Event::TurnLost);
    let back = ev
        .iter()
        .position(|e| matches!(e, Event::Connected { resumed: true, .. }));
    // This server's resumed session doesn't go on with the turn: after
    // `replay_after` it is reported lost and asked again.
    assert!(
        lost.is_some() && back.is_some() && back < lost,
        "the connection resumed, then the turn was reported lost: {ev:?}"
    );
    assert!(
        ev.contains(&Event::Said("heard 16000 bytes".into())),
        "asked again and answered: {ev:?}"
    );
    assert!(
        !ev.iter()
            .any(|e| matches!(e, Event::ContextLost | Event::Lost(_))),
        "{ev:?}"
    );
    assert_eq!(word(&mut s).await, "plum");
    assert_eq!(fake.st().connections, 2);
    s.close().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cut_with_no_connection_open_does_nothing() {
    let fake = Fake::start().await;
    let s = Session::start(fake.config(LONG));
    // On demand, nothing sent: no connection to cut, none opened.
    s.cut();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(fake.st().connections, 0);
    s.close().await;
}

/// One push-to-talk turn of `frames` 20 ms frames.
fn ptt_turn(s: &Session, frames: usize) {
    s.activity_start();
    for _ in 0..frames {
        s.audio(vec![7u8; 640]);
    }
    s.activity_end();
}

/// As on real Gemini: the session holds a finished turn, so after a drop
/// mid-answer the resumed connection goes on with the answer by itself;
/// sending the turn again would have it asked twice.
#[tokio::test(flavor = "multi_thread")]
async fn a_drop_mid_answer_goes_on_without_asking_again() {
    let fake = Fake::start().await;
    {
        let mut st = fake.st();
        st.like_gemini = true;
        st.spoken_pieces = 20; // a 2 s answer
    }
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.push_to_talk = true;
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "pear").await;
    ptt_turn(&s, 25);
    // Three pieces of the answer arrive, then the connection drops.
    let pieces = std::cell::Cell::new(0);
    until(&mut s, Duration::from_secs(5), |e| {
        if matches!(e, Event::Audio(_)) {
            pieces.set(pieces.get() + 1);
        }
        pieces.get() == 3
    })
    .await;
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        !ev.contains(&Event::TurnLost),
        "not lost: Gemini goes on: {ev:?}"
    );
    let back = ev
        .iter()
        .position(|e| matches!(e, Event::Connected { resumed: true, .. }))
        .expect("resumed");
    assert!(
        ev[back..].iter().any(|e| matches!(e, Event::Audio(_))),
        "the rest of the answer came on the new connection: {ev:?}"
    );
    assert!(
        ev.iter()
            .any(|e| matches!(e, Event::Said(t) if t.ends_with("(went on)")))
    );
    {
        let st = fake.st();
        assert_eq!(st.resumed_answers, 1);
        assert!(
            st.order[1].is_empty(),
            "nothing sent again: {:?}",
            st.order[1]
        );
        assert_eq!(st.interruptions, 0);
    }
    assert_eq!(word(&mut s).await, "pear");
    s.close().await;
}

/// The session holds the turn (a handle came after its end) but the
/// resumed connection never goes on with it: after `replay_after` the turn
/// is sent again and answered, and the agent is told the first answer is
/// gone.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_turn_gemini_does_not_go_on_with_is_asked_again() {
    let fake = Fake::start().await;
    {
        let mut st = fake.st();
        st.like_gemini = true;
        st.no_answers = true;
    }
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.push_to_talk = true;
    cfg.replay_after = Duration::from_millis(300);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    ptt_turn(&s, 25);
    tokio::time::sleep(Duration::from_millis(150)).await;
    fake.st().no_answers = false;
    fake.send(Ctl::Drop);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { resumed: true, .. })
    })
    .await;
    let back = Instant::now();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    let waited = back.elapsed();
    assert!(ev.contains(&Event::TurnLost), "{ev:?}");
    assert!(
        ev.contains(&Event::Said("heard 16000 bytes".into())),
        "{ev:?}"
    );
    assert!(
        waited >= Duration::from_millis(300),
        "asked again only after the wait: {waited:?}"
    );
    assert_eq!(fake.st().order[1], ["start", "audio", "end"]);
    s.close().await;
}

/// While a tool call Gemini made is unanswered, its silence on the
/// resumed connection is a wait, not a lost turn: nothing is sent again.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_turn_waiting_on_a_tool_is_not_asked_again() {
    let fake = Fake::start().await;
    {
        let mut st = fake.st();
        st.like_gemini = true;
        st.spoken_pieces = 5;
        st.call_tool = Some("slow".into());
    }
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.push_to_talk = true;
    cfg.replay_after = Duration::from_millis(300);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    ptt_turn(&s, 25);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::ToolCall(_))
    })
    .await;
    fake.send(Ctl::Drop);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { resumed: true, .. })
    })
    .await;
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(fake.st().order[1].is_empty(), "{:?}", fake.st().order[1]);
    s.close().await;
}

/// The session held the turn, but the server won't resume it: the fresh
/// session never had the turn, so it is reported lost and asked again at
/// once, without waiting for an answer that cannot come.
#[tokio::test(flavor = "multi_thread")]
async fn a_held_turn_on_a_session_that_cannot_resume_is_asked_again_at_once() {
    let fake = Fake::start().await;
    {
        let mut st = fake.st();
        st.like_gemini = true;
        st.no_answers = true;
    }
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.push_to_talk = true;
    cfg.replay_after = Duration::from_secs(10);
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    ptt_turn(&s, 25);
    tokio::time::sleep(Duration::from_millis(150)).await;
    {
        let mut st = fake.st();
        st.no_answers = false;
        st.refuse_handles = true;
    }
    fake.send(Ctl::Drop);
    let start = Instant::now();
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    assert!(
        start.elapsed() < Duration::from_secs(3),
        "not after replay_after: {:?}",
        start.elapsed()
    );
    let fresh = ev
        .iter()
        .position(|e| matches!(e, Event::Connected { resumed: false, .. }));
    let lost = ev.iter().position(|e| *e == Event::TurnLost);
    assert!(ev.contains(&Event::ContextLost), "{ev:?}");
    assert!(fresh.is_some() && lost.is_some() && fresh < lost, "{ev:?}");
    assert!(
        ev.contains(&Event::Said("heard 16000 bytes".into())),
        "{ev:?}"
    );
    s.close().await;
}

/// The words Gemini was given as history on its latest fresh connection.
fn last_history(fake: &Fake) -> Vec<(String, String)> {
    // The fake reads the history a moment after the session reports it.
    let until = Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(h) = fake.st().histories.last() {
            return h.2.clone();
        }
        if Instant::now() > until {
            return Vec::new();
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// Google discards a quiet session and won't resume it: the fresh session
/// is given the conversation so far from Buddy's own record, before
/// anything else (Google's rule), so it still knows the word; a turn
/// waiting for its answer is then asked again there and answered.
#[tokio::test(flavor = "multi_thread")]
async fn a_conversation_google_cannot_resume_goes_on_in_a_fresh_session() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    cfg.push_to_talk = true;
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    assert!(
        fake.st().histories.is_empty(),
        "a first connection is given no history"
    );
    remember(&mut s, "plum").await;
    // A turn whose answer hasn't come when Google drops the session.
    fake.st().no_answers = true;
    ptt_turn(&s, 25);
    tokio::time::sleep(Duration::from_millis(150)).await;
    {
        let mut st = fake.st();
        st.no_answers = false;
        st.refuse_handles = true;
    }
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        *e == Event::TurnComplete
    })
    .await;
    let fresh = ev
        .iter()
        .position(|e| matches!(e, Event::Connected { resumed: false, .. }));
    let carried = ev.iter().position(|e| *e == Event::Carried { turns: 2 });
    assert!(ev.contains(&Event::ContextLost), "{ev:?}");
    assert!(fresh.is_some() && carried == fresh.map(|f| f + 1), "{ev:?}");
    assert!(
        ev.contains(&Event::Said("heard 16000 bytes".into())),
        "asked again: {ev:?}"
    );
    {
        let st = fake.st();
        assert_eq!(
            st.history_out_of_order, 0,
            "history before any realtime input"
        );
        let (_, asked, turns) = st.histories.last().cloned().unwrap();
        assert!(asked, "setup asked for history (historyConfig)");
        assert_eq!(
            turns,
            [
                ("user".to_owned(), "remember plum".to_owned()),
                ("model".to_owned(), "ok".to_owned())
            ]
        );
    }
    assert_eq!(word(&mut s).await, "plum");
    s.close().await;
}

/// On demand: closed when quiet, and by the next question Google has
/// discarded the session; the fresh one is given the conversation.
#[tokio::test(flavor = "multi_thread")]
async fn on_demand_a_discarded_session_goes_on_in_a_fresh_one() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::OnDemand {
        keep_open: Duration::from_millis(200),
    });
    cfg.backoff = vec![Duration::from_millis(100)];
    let mut s = Session::start(cfg);
    remember(&mut s, "fig").await;
    until(&mut s, Duration::from_secs(5), |e| *e == Event::Closed).await;
    fake.st().refuse_handles = true;
    assert_eq!(word(&mut s).await, "fig");
    assert_eq!(
        last_history(&fake)[0],
        ("user".to_owned(), "remember fig".to_owned())
    );
    assert_eq!(fake.st().history_out_of_order, 0);
    s.close().await;
}

/// The record carried is capped: the oldest turns go first, and it starts
/// with something the person said, as Gemini's history must.
#[tokio::test(flavor = "multi_thread")]
async fn the_conversation_carried_is_capped_newest_first() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    // "remember pear" + "ok" is 15 characters; each word check 14 (10 + 4).
    // At 20, dropping the oldest whole turns leaves Buddy's "pear" first,
    // which must go too: history starts with what the person said.
    cfg.carry_chars = 20;
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "pear").await;
    for _ in 0..3 {
        assert_eq!(word(&mut s).await, "pear");
    }
    fake.st().refuse_handles = true;
    fake.send(Ctl::Drop);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Carried { .. })
    })
    .await;
    let h = last_history(&fake);
    let chars: usize = h.iter().map(|(_, t)| t.len()).sum();
    assert!(chars <= 20, "{h:?}");
    assert_eq!(
        h,
        [
            ("user".to_owned(), "what word?".to_owned()),
            ("model".to_owned(), "pear".to_owned()),
        ],
        "the newest turns, from what the person said"
    );
    s.close().await;
}

/// A resumed session already has the conversation: it is not given it
/// again (it would hear everything twice).
#[tokio::test(flavor = "multi_thread")]
async fn a_resumed_session_is_not_given_the_conversation_again() {
    let fake = Fake::start().await;
    let mut cfg = fake.config(Mode::Always);
    cfg.backoff = vec![Duration::from_millis(100)];
    let mut s = Session::start(cfg);
    until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { .. })
    })
    .await;
    remember(&mut s, "kiwi").await;
    fake.send(Ctl::Drop);
    let ev = until(&mut s, Duration::from_secs(5), |e| {
        matches!(e, Event::Connected { resumed: true, .. })
    })
    .await;
    assert!(
        !ev.iter().any(|e| matches!(e, Event::Carried { .. })),
        "{ev:?}"
    );
    assert_eq!(word(&mut s).await, "kiwi");
    assert!(fake.st().histories.is_empty(), "{:?}", fake.st().histories);
    s.close().await;
}
