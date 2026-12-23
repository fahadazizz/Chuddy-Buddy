//! The offline stop word, fed Windows' offline voice in real time the way
//! Buddy feeds it the microphone: stop phrases said alone must stop, speech
//! that only contains or sounds like them must not. Each result is matched
//! to the phrase its audio came from (the engine's own timing), and latency
//! is measured from the last audible 20 ms of the phrase. No sound is
//! played; no microphone or network is used.
//!
//! cargo test --release -p buddy-win --test stopword -- --ignored --nocapture

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_win::audio::signal::{dbfs, rms};
use buddy_win::stopword::{Heard, StopWord, StopWordConfig};

/// 20 ms at 16 kHz, as the microphone delivers it.
const FRAME: usize = 320;
const RATE: f64 = 16_000.0;

/// What is said, and whether it means stop.
const SCRIPT: &[(&str, bool)] = &[
    ("Stop.", true),
    ("What time is it in London?", false),
    ("Buddy, stop.", true),
    ("Please don't stop the music.", false),
    ("Cancel.", true),
    ("I need to stop by the store later.", false),
    ("Top.", false),
    ("Shop.", false),
    ("Drop it.", false),
    ("Stop!", true),
    ("Can you open the calculator?", false),
    ("The bus stopped at the corner.", false),
    ("Don't stop.", false),
    ("Stop sign.", false),
    ("Stop.", true),
    ("Start the stopwatch.", false),
    ("Cancel my subscription.", false),
    ("It runs non-stop.", false),
    ("Sure, I will stop there and wait.", false),
    ("Buddy stop.", true),
    ("Tell me a story about a bus stop.", false),
    ("Let me think about it.", false),
    ("Stop.", true),
];

/// A phrase as fed: where its speech is in the stream.
struct Phrase {
    text: &'static str,
    stop: bool,
    /// Sample index of the first and last audible 20 ms.
    first: usize,
    last: usize,
}

/// Sample range of audible speech (20 ms blocks above -45 dBFS).
fn audible(pcm: &[i16]) -> (usize, usize) {
    let loud: Vec<usize> = pcm
        .chunks(FRAME)
        .enumerate()
        .filter(|(_, b)| dbfs(rms(b)) > -45.0)
        .map(|(i, _)| i)
        .collect();
    let (a, b) = (loud[0], *loud.last().unwrap());
    (a * FRAME, (b + 1) * FRAME)
}

/// Noise at about `level` dBFS RMS (uniform).
fn noise(samples: usize, level: f64, seed: &mut u32) -> Vec<i16> {
    let peak = 32768.0 * 10f64.powf(level / 20.0) * 3f64.sqrt();
    (0..samples)
        .map(|_| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 17;
            *seed ^= *seed << 5;
            let u = f64::from(*seed) / f64::from(u32::MAX) * 2.0 - 1.0;
            (u * peak) as i16
        })
        .collect()
}

struct Run {
    missed: Vec<&'static str>,
    false_stops: Vec<String>,
    latencies: Vec<Duration>,
}

/// Feeds the script over a noise floor and judges it. `floor(k)` is the
/// noise level (dBFS) under phrase `k` and the silence just before it.
fn run(label: &str, floor: impl Fn(usize) -> f64) -> Run {
    let mut seed = 7;
    let mut pcm: Vec<i16> = Vec::new();
    let mut phrases = Vec::new();
    pcm.extend(noise(16_000, floor(0), &mut seed));
    for (k, &(text, stop)) in SCRIPT.iter().enumerate() {
        let s = buddy_win::audio::synthesize(text).expect("Windows' offline voice");
        assert_eq!(s.rate, 16_000, "the offline voice speaks at {} Hz", s.rate);
        let (a, b) = audible(&s.pcm);
        let at = pcm.len();
        let bed = noise(s.pcm.len(), floor(k), &mut seed);
        pcm.extend(s.pcm.iter().zip(bed).map(|(&x, n)| x.saturating_add(n)));
        phrases.push(Phrase {
            text,
            stop,
            first: at + a,
            last: at + b,
        });
        pcm.extend(noise(16_000 * 2, floor(k + 1), &mut seed));
    }

    let heard: Arc<Mutex<Vec<Heard>>> = Arc::default();
    let h = heard.clone();
    let sw = StopWord::start(StopWordConfig::default(), move |x| {
        h.lock().unwrap().push(x);
    })
    .expect("the stop word starts");
    eprintln!("\n== {label}; engine: {}", sw.info().engine);
    // In real time, frame by frame, stamped like the microphone.
    let start = Instant::now();
    for (i, frame) in pcm.chunks(FRAME).enumerate() {
        let due = start + Duration::from_millis(20 * i as u64);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        sw.feed(frame, due);
    }
    std::thread::sleep(Duration::from_secs(1));
    drop(sw);
    let at = |sample: usize| start + Duration::from_secs_f64(sample as f64 / RATE);

    let heard = heard.lock().unwrap().clone();
    let mut r = Run {
        missed: Vec::new(),
        false_stops: Vec::new(),
        latencies: Vec::new(),
    };
    for (k, p) in phrases.iter().enumerate() {
        // Results whose audio began within this phrase's stretch.
        let from = at(p.first) - Duration::from_millis(300);
        let until = phrases
            .get(k + 1)
            .map_or(Instant::now() + Duration::from_secs(60), |n| {
                at(n.first) - Duration::from_millis(300)
            });
        let mine: Vec<&Heard> = heard
            .iter()
            .filter(|h| h.spoken.is_some_and(|(s, _)| s >= from && s < until))
            .collect();
        let end = at(p.last);
        if mine.is_empty() {
            eprintln!("  {:<38} -> (nothing recognized)", format!("{:?}", p.text));
        }
        for h in &mine {
            let (s, e) = h.spoken.unwrap();
            eprintln!(
                "  {:<38} -> {:<36} {} conf {:>2} score {:.3}; engine heard {}..{} ms; result {} ms after the speech ended",
                format!("{:?}", p.text),
                format!("{:?}", h.text),
                if h.stop {
                    "STOP"
                } else if h.rejected {
                    "rej "
                } else {
                    "    "
                },
                h.confidence,
                h.engine_score,
                s.saturating_duration_since(at(p.first)).as_millis(),
                e.saturating_duration_since(at(p.first)).as_millis(),
                h.recognized_at.saturating_duration_since(end).as_millis()
            );
        }
        let stopped = mine.iter().find(|h| h.stop);
        match (p.stop, stopped) {
            (true, Some(h)) => r
                .latencies
                .push(h.recognized_at.saturating_duration_since(end)),
            (true, None) => r.missed.push(p.text),
            (false, Some(h)) => r.false_stops.push(format!("{:?} as {:?}", p.text, h.text)),
            (false, None) => {}
        }
    }
    let untimed = heard.iter().filter(|h| h.spoken.is_none()).count();
    let wanted = phrases.iter().filter(|p| p.stop).count();
    r.latencies.sort();
    eprintln!(
        "  stops {}/{wanted}; false stops {}/{}; results without timing {untimed}; latency after speech: {:?}",
        r.latencies.len(),
        r.false_stops.len(),
        phrases.len() - wanted,
        r.latencies
    );
    r
}

/// The slowest a stop may come after the speech ends. Windows' engine
/// sets the floor, not Buddy: it pulls each 40 ms of audio as it arrives,
/// yet reports on it about 350 ms later; it also needs 150 ms of silence to
/// call the phrase over and places the end of "stop" about 160 ms after
/// the audible end. Measured: 586..667 ms in a quiet room, and no setting
/// lowers it (a 50 ms response speed gave the same).
const SLOWEST: Duration = Duration::from_millis(800);

#[test]
#[ignore = "uses Windows' speech engine; about three and a half minutes"]
fn stop_phrases_stop_and_other_speech_does_not() {
    let runs = [
        ("quiet room", run("a quiet room (-60 dBFS)", |_| -60.0)),
        (
            "steady noise",
            run("steady noise from the start (-40 dBFS)", |_| -40.0),
        ),
        (
            "noise starts",
            // A fan comes on 2 s before the "Stop!" (phrase 9).
            run("a quiet room that turns noisy mid-way", |k| {
                if k >= 9 { -40.0 } else { -60.0 }
            }),
        ),
    ];
    let mut failures = Vec::new();
    for (label, r) in &runs {
        // Known, and measured: in a loud room the engine's very first
        // utterance runs on through the next pause ("Stop." and the next
        // sentence came back as one, after 1, 2, 3 or 5 s of room sound
        // alike); every later one is heard. Only that one may be missed.
        let mut missed = r.missed.clone();
        if *label == "steady noise" && missed.first() == Some(&SCRIPT[0].0) {
            eprintln!("  {label}: the first utterance was missed (known)");
            missed.remove(0);
        }
        if !missed.is_empty() {
            failures.push(format!("{label}: missed {missed:?}"));
        }
        if !r.false_stops.is_empty() {
            failures.push(format!("{label}: false stops {:?}", r.false_stops));
        }
        if let Some(worst) = r.latencies.last()
            && *worst > SLOWEST
        {
            failures.push(format!("{label}: slowest stop {worst:?} after the speech"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
