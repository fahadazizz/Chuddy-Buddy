//! Audio on this PC's real devices. Ignored by default.
//!
//! - `microphone_*` plays nothing.
//! - `speaker_*` and `streams_*` play quiet 1 kHz beeps. What reaches the
//!   speaker is checked through Windows' loopback (the exact mix sent to the
//!   device, before the volume knob), so it works at any volume.
//! - `echo_*` says one sentence out loud with Windows' offline voice and
//!   measures how much of it the microphone hears back. Stay quiet during it.
//!
//! cargo test -p buddy-win --test audio -- --ignored --nocapture --test-threads 1

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use buddy_win::audio::signal::{amplitude_at, dbfs, echo_fit, envelope, quantile, rms, tone};
use buddy_win::audio::{
    Flow, Mic, MicConfig, MicFrame, Processing, Source, Speaker, SpeakerConfig, default_device,
    speaker_volume, synthesize,
};

type Frames = Arc<Mutex<Vec<(MicFrame, Instant)>>>;

fn record(cfg: MicConfig) -> (Mic, Frames) {
    let frames: Frames = Arc::default();
    let f = frames.clone();
    let mic = Mic::start(cfg, move |fr| f.lock().unwrap().push((fr, Instant::now())))
        .expect("capture opens");
    (mic, frames)
}

/// The mic mode these older measurements compare: voice-call processing or not.
fn mode(communications: bool) -> Processing {
    if communications {
        Processing::Communications
    } else {
        Processing::Default
    }
}

fn loopback() -> (Mic, Frames) {
    record(MicConfig {
        source: Source::Loopback,
        processing: Processing::Default,
        ..MicConfig::default()
    })
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

fn busy_load(secs: u64) -> Vec<std::thread::JoinHandle<()>> {
    let n = std::thread::available_parallelism().map_or(4, |n| n.get());
    (0..n)
        .map(|_| {
            std::thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(secs);
                let mut x = 1u64;
                while Instant::now() < end {
                    x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
                }
                std::hint::black_box(x);
            })
        })
        .collect()
}

#[test]
#[ignore = "uses the real microphone"]
fn microphone_frames_arrive_steadily_even_under_full_cpu_load() {
    println!(
        "microphone: {:?}",
        default_device(Flow::Mic).map(|d| d.name)
    );
    for load in [false, true] {
        let (mic, frames) = record(MicConfig::default());
        let info = mic.info();
        let workers = if load { busy_load(5) } else { Vec::new() };
        std::thread::sleep(Duration::from_secs(5));
        let stats = mic.stats();
        drop(mic);
        for w in workers {
            w.join().unwrap();
        }
        let f = frames.lock().unwrap();
        let first = f.first().expect("frames arrived").0.captured_at;
        let last = f.last().unwrap().0.captured_at;
        let expected = (ms(last - first) / 20.0).round() as usize + 1;
        let steps: Vec<f64> = f
            .windows(2)
            .map(|w| ms(w[1].0.captured_at - w[0].0.captured_at))
            .collect();
        let delays: Vec<f64> = f
            .iter()
            .map(|(fr, got)| ms(*got - fr.captured_at))
            .collect();
        let levels: Vec<f64> = f.iter().map(|(fr, _)| rms(&fr.pcm)).collect();
        let gaps = f.iter().skip(1).filter(|(fr, _)| fr.after_gap).count();
        println!(
            "{} load: {} frames over {:.0} ms (expected {expected}); step {:.2}..{:.2} ms; \
             delivered {:.1} ms median, {:.1} ms p99, {:.1} ms max after capture; \
             gaps {gaps}; digital-silence frames {}; noise floor {:.1} dBFS; buffer {:.0} ms; {:?}",
            if load { "full CPU" } else { "no" },
            f.len(),
            ms(last - first),
            quantile(&steps, 0.0),
            quantile(&steps, 1.0),
            quantile(&delays, 0.5),
            quantile(&delays, 0.99),
            quantile(&delays, 1.0),
            stats.zero_frames,
            dbfs(quantile(&levels, 0.5)),
            ms(info.buffer),
            info.echo,
        );
        assert!(f.iter().all(|(fr, _)| fr.pcm.len() == 320), "20 ms frames");
        assert!(f.len().abs_diff(expected) <= 1, "no frame lost or doubled");
        assert!(f.len() >= 240, "about 5 s of audio: {}", f.len());
        assert_eq!(gaps, 0, "no audio lost");
        assert_eq!(stats.gaps, 0);
        assert!(
            quantile(&steps, 1.0) - quantile(&steps, 0.0) < 2.0,
            "frames evenly timed"
        );
        assert!(quantile(&delays, 0.99) < 60.0, "frames reach Buddy quickly");
        assert!(
            stats.zero_frames < stats.frames / 2,
            "the microphone sends only digital silence: muted or blocked in Windows privacy settings"
        );
    }
}

/// Frames of `f` captured in [from, to), with the 1 kHz amplitude of each.
fn tone_track(f: &[(MicFrame, Instant)], from: Instant, to: Instant) -> Vec<(Instant, f64)> {
    f.iter()
        .filter(|(fr, _)| fr.captured_at >= from && fr.captured_at < to)
        .map(|(fr, _)| (fr.captured_at, amplitude_at(&fr.pcm, 16_000, 1000.0)))
        .collect()
}

const BEEP: f64 = 0.05; // -26 dBFS: quiet
const PRESENT: f64 = BEEP / 2.0;

fn quiet_enough(lb: &Frames) {
    std::thread::sleep(Duration::from_millis(400));
    let f = lb.lock().unwrap();
    let base: Vec<f64> = f
        .iter()
        .map(|(fr, _)| amplitude_at(&fr.pcm, 16_000, 1000.0))
        .collect();
    let worst = quantile(&base, 1.0);
    println!("other audio at 1 kHz before the test: {worst:.4} (beep is {BEEP})");
    assert!(
        worst < PRESENT / 5.0,
        "something else is playing; pause other audio and rerun"
    );
}

#[test]
#[ignore = "plays quiet beeps"]
fn speaker_plays_the_right_sound_and_a_flush_silences_it_at_once() {
    let (_lb, lb) = loopback();
    quiet_enough(&lb);
    let spk = Speaker::start(SpeakerConfig::default()).expect("speaker opens");
    println!("speaker: {:?}, volume {:?}", spk.info(), speaker_volume());

    // One second of 1 kHz at 24 kHz, as Gemini's audio comes.
    let t_play = Instant::now();
    spk.play(&tone(24_000, 1000.0, 1.0, BEEP));
    std::thread::sleep(Duration::from_millis(1600));

    // Five flushes in the middle of a 3 s beep.
    let mut flushes = Vec::new();
    for _ in 0..5 {
        spk.play(&tone(24_000, 1000.0, 3.0, BEEP));
        std::thread::sleep(Duration::from_millis(700));
        let t = Instant::now();
        spk.flush();
        let call = t.elapsed();
        assert_eq!(spk.pending(), Duration::ZERO);
        flushes.push((t, call));
        std::thread::sleep(Duration::from_millis(500));
    }
    let stats = spk.stats();
    std::thread::sleep(Duration::from_millis(100));
    let f = lb.lock().unwrap().clone();

    let track = tone_track(&f, t_play, t_play + Duration::from_millis(1600));
    let on: Vec<&(Instant, f64)> = track.iter().filter(|(_, a)| *a > PRESENT).collect();
    let (start, end) = (
        on.first().expect("the beep reached the speaker").0,
        on.last().unwrap().0,
    );
    let holes = track
        .iter()
        .filter(|(t, a)| *t > start && *t < end && *a <= PRESENT)
        .count();
    let level = quantile(&on.iter().map(|(_, a)| *a).collect::<Vec<_>>(), 0.5);
    let mid: Vec<i16> = f
        .iter()
        .filter(|(fr, _)| {
            fr.captured_at > start + Duration::from_millis(100) && fr.captured_at < end
        })
        .flat_map(|(fr, _)| fr.pcm.clone())
        .collect();
    let (a1k, a13, a2k) = (
        amplitude_at(&mid, 16_000, 1000.0),
        amplitude_at(&mid, 16_000, 1300.0),
        amplitude_at(&mid, 16_000, 2000.0),
    );
    let heard = ms(end - start) + 20.0;
    println!(
        "beep: started {:.0} ms after play(), sounded {heard:.0} ms of 1000, {holes} holes, \
         level {level:.4} of {BEEP}; 1 kHz {:.1} dB above 1.3 kHz, {:.1} dB above 2 kHz",
        ms(start - t_play),
        dbfs(a1k) - dbfs(a13),
        dbfs(a1k) - dbfs(a2k),
    );
    assert!(
        (960.0..=1040.0).contains(&heard),
        "played at the right speed"
    );
    assert_eq!(holes, 0, "no gaps");
    assert!(
        dbfs(a1k) - dbfs(a13) > 20.0 && dbfs(a1k) - dbfs(a2k) > 20.0,
        "the right pitch"
    );
    assert!((level / BEEP - 1.0).abs() < 0.2, "the right loudness");
    assert!(ms(start - t_play) < 150.0, "starts promptly");

    let mut silenced = Vec::new();
    for (t, call) in &flushes {
        let tr = tone_track(
            &f,
            *t - Duration::from_millis(300),
            *t + Duration::from_millis(450),
        );
        let last_on = tr
            .iter()
            .rev()
            .find(|(_, a)| *a > PRESENT)
            .expect("beep before flush")
            .0;
        // The last beep frame ends 20 ms after it starts; 0 if it ended before the call.
        let s = ms((last_on + Duration::from_millis(20)).saturating_duration_since(*t));
        silenced.push(s);
        println!(
            "flush: call returned in {:.1} ms; sound gone {s:.0} ms after the call",
            ms(*call)
        );
        assert!(ms(*call) < 30.0, "flush() returns at once");
    }
    println!("stats: {stats:?}");
    assert!(
        quantile(&silenced, 1.0) <= 60.0,
        "silence within 60 ms of a flush"
    );
    assert_eq!(stats.stutters, 0);
    assert_eq!(stats.flushes, 5);
}

#[test]
#[ignore = "plays a quiet beep"]
fn streams_keep_going_when_the_device_is_reopened() {
    let (_lb, lb) = loopback();
    quiet_enough(&lb);
    let (mic, mframes) = record(MicConfig::default());
    let spk = Speaker::start(SpeakerConfig::default()).expect("speaker opens");
    let t0 = Instant::now();
    spk.play(&tone(24_000, 1000.0, 3.0, BEEP));
    std::thread::sleep(Duration::from_secs(1));
    let t_switch = Instant::now();
    spk.reopen();
    mic.reopen();
    std::thread::sleep(Duration::from_millis(2500));
    let (ms_, ss) = (mic.stats(), spk.stats());
    let f = lb.lock().unwrap().clone();
    let track = tone_track(&f, t0, t0 + Duration::from_millis(3500));
    let on: Vec<_> = track.iter().filter(|(_, a)| *a > PRESENT).collect();
    let (start, end) = (on.first().unwrap().0, on.last().unwrap().0);
    let hole = track
        .iter()
        .filter(|(t, a)| *t > start && *t < end && *a <= PRESENT)
        .count() as f64
        * 20.0;
    let m = mframes.lock().unwrap();
    let resumed = m
        .iter()
        .find(|(fr, _)| fr.captured_at > t_switch && fr.after_gap)
        .map(|(fr, _)| ms(fr.captured_at - t_switch));
    // Real sound again, not the driver's start-up zeros.
    let sound = m
        .iter()
        .find(|(fr, _)| {
            fr.captured_at > t_switch
                && fr.pcm.iter().filter(|v| **v == 0).count() < fr.pcm.len() / 2
        })
        .map(|(fr, _)| ms(fr.captured_at - t_switch));
    let mic_gap = m
        .windows(2)
        .map(|w| ms(w[1].0.captured_at - w[0].0.captured_at))
        .fold(0.0, f64::max);
    println!(
        "speaker: {hole:.0} ms of the beep missing around the switch, {:.0} ms heard in total; \
         microphone: frames back {resumed:?} ms and real sound {sound:?} ms after the switch, longest step {mic_gap:.0} ms; {ms_:?} {ss:?}",
        ms(end - start) + 20.0
    );
    assert_eq!((ms_.reopened, ss.reopened), (1, 1));
    assert!(hole <= 200.0, "the speaker recovers quickly");
    assert!(mic_gap <= 300.0, "the microphone recovers quickly");
    assert!(
        sound.is_some_and(|s| s <= 1200.0),
        "real sound returns after the start-up mute"
    );
    assert!(m.last().unwrap().0.captured_at > t_switch + Duration::from_secs(2));
}

#[test]
#[ignore = "speaks out loud; stay quiet while it runs"]
fn echo_from_speaker_to_microphone_is_measured() {
    let speech = synthesize(
        "This is Buddy measuring echo. Please stay quiet for a moment while I listen to myself.",
    )
    .expect("offline voice");
    let secs = speech.pcm.len() as f64 / f64::from(speech.rate);
    println!(
        "voice {:?}, {secs:.1} s; speaker {:?} at volume {:?}; microphone {:?}",
        speech.voice,
        default_device(Flow::Speaker).map(|d| d.name),
        speaker_volume(),
        default_device(Flow::Mic).map(|d| d.name)
    );
    println!(
        "\n{:<15} {:>8} {:>8} {:>8} {:>8} {:>9} {:>6} {:>6}  echo control",
        "mode", "before", "after", "played", "echo", "loss", "corr", "delay"
    );
    // Alternating modes, so a change in room noise can't pose as a mode difference.
    let mut results: Vec<(bool, bool, f64, f64)> = Vec::new();
    for communications in [false, true, false, true] {
        let (_lb, lb) = loopback();
        let (mic, mf) = record(MicConfig {
            // Buddy's own mode against voice-call processing (echo
            // cancellation where the device offers it).
            processing: if communications {
                Processing::Communications
            } else {
                Processing::Speech
            },
            ..MicConfig::default()
        });
        let spk = Speaker::start(SpeakerConfig {
            rate: speech.rate,
            communications,
            ..SpeakerConfig::default()
        })
        .expect("speaker opens");
        let t0 = Instant::now();
        // The driver keeps a new stream silent for its first ~0.7 s; the
        // background is measured from 1.0 s until the speech starts.
        std::thread::sleep(Duration::from_millis(2600));
        let t_speak = Instant::now();
        spk.play(&speech.pcm);
        std::thread::sleep(Duration::from_secs_f64(secs + 1.6));
        let info = mic.info();
        drop((spk, mic));
        let (lbf, mfr) = (lb.lock().unwrap().clone(), mf.lock().unwrap().clone());

        // Both recordings on one 20 ms timeline from t0.
        let n = ((ms(t_speak - t0) + secs * 1000.0 + 1500.0) / 20.0) as usize;
        let lay = |f: &[(MicFrame, Instant)]| {
            let mut v = vec![0.0; n];
            for (fr, _) in f {
                if let Some(d) = fr.captured_at.checked_duration_since(t0) {
                    let i = (ms(d) / 20.0).round() as usize;
                    if i < n {
                        v[i] = envelope(&fr.pcm, 320)[0];
                    }
                }
            }
            v
        };
        let (r, m) = (lay(&lbf), lay(&mfr));
        let speak = (ms(t_speak - t0) / 20.0) as usize;
        let active: Vec<usize> = (speak..n).filter(|&i| dbfs(r[i]) > -50.0).collect();
        assert!(
            active.len() > 100,
            "the speech reached the speaker ({} frames)",
            active.len()
        );
        let (first, last) = (active[0], *active.last().unwrap());
        // Background before the speech, and after it (once any echo has died).
        let before = quantile(&m[50..speak], 0.5);
        let after = quantile(&m[last + 20..n - 1], 0.5);
        let steady = (dbfs(before) - dbfs(after)).abs() <= 6.0;
        let fit = echo_fit(&r[first..=last], &m[first..(last + 26).min(n)], 25);
        let played_power = active.iter().map(|&i| r[i].powi(2)).sum::<f64>() / active.len() as f64;
        let loss = -10.0 * fit.gain.max(1e-12).log10();
        let echo = dbfs(played_power.sqrt()) - loss;
        // Echo is "handled" when what comes back is below the room's own noise.
        let below_noise = echo < dbfs(before.max(after));
        println!(
            "{:<15} {:>6.1}dB {:>6.1}dB {:>6.1}dB {:>6.1}dB {:>7.1}dB {:>6.2} {:>4}ms  {:?}{}",
            if communications {
                "communications"
            } else {
                "speech (Buddy)"
            },
            dbfs(before),
            dbfs(after),
            dbfs(played_power.sqrt()),
            echo,
            loss,
            fit.corr,
            fit.lag * 20,
            info.echo,
            if steady {
                ""
            } else {
                "  (room noise changed: unreliable)"
            },
        );
        results.push((
            communications,
            steady,
            if below_noise { 1.0 } else { 0.0 },
            fit.corr,
        ));
    }
    println!(
        "\nbefore/after: the microphone's background level around the speech. played: the \
         speech as sent to the speaker. echo: the part of the microphone signal that follows \
         the speech. loss: how much quieter the echo is than what was played. corr: how well \
         the microphone follows the speech (above ~0.3 the echo is clearly present)."
    );
    for c in [false, true] {
        let rounds: Vec<_> = results.iter().filter(|r| r.0 == c).collect();
        let reliable = rounds.iter().all(|r| r.1);
        let handled = rounds.iter().all(|r| r.2 == 1.0);
        println!(
            "{}: echo {} the background noise{}",
            if c {
                "communications"
            } else {
                "speech (Buddy)"
            },
            if handled {
                "stays below"
            } else {
                "rises above"
            },
            if reliable {
                ""
            } else {
                " (some rounds unreliable)"
            }
        );
    }
    // Correlation holds up in a noisy room where levels don't: an echo makes
    // the microphone follow the speech (>= 0.3, at a steady delay).
    for c in [false, true] {
        let corrs: Vec<String> = results
            .iter()
            .filter(|r| r.0 == c)
            .map(|r| format!("{:.2}", r.3))
            .collect();
        let followed = results.iter().filter(|r| r.0 == c && r.3 >= 0.3).count();
        println!(
            "{}: the microphone followed the speech in {followed} of {} rounds (corr {})",
            if c {
                "communications"
            } else {
                "speech (Buddy)"
            },
            corrs.len(),
            corrs.join(", ")
        );
    }
    assert!(
        results.iter().filter(|r| r.1).count() >= 2,
        "the room was too noisy to measure; rerun when it is quiet"
    );
}

#[test]
#[ignore = "uses the real microphone; diagnostic"]
fn microphone_background_second_by_second() {
    for processing in [
        Processing::Speech,
        Processing::Unprocessed,
        Processing::Default,
        Processing::Communications,
    ] {
        let (mic, frames) = record(MicConfig {
            processing,
            ..MicConfig::default()
        });
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_secs(8));
        let (stats, info) = (mic.stats(), mic.info());
        drop(mic);
        let f = frames.lock().unwrap();
        let breaks: Vec<String> = f
            .windows(2)
            .filter(|w| ms(w[1].0.captured_at - w[0].0.captured_at) > 25.0 || w[1].0.after_gap)
            .map(|w| {
                format!(
                    "at {:.0} ms: {:.0} ms",
                    ms(w[0].0.captured_at.saturating_duration_since(t0)),
                    ms(w[1].0.captured_at - w[0].0.captured_at)
                )
            })
            .collect();
        // Where the background's energy is: below ~300 Hz (hum, rumble) or
        // above ~2 kHz (hiss), from 20 ms blocks after the start-up mute.
        let settled: Vec<i16> = f
            .iter()
            .filter(|(fr, _)| fr.captured_at.saturating_duration_since(t0) > Duration::from_secs(1))
            .flat_map(|(fr, _)| fr.pcm.iter().copied())
            .collect();
        let x: Vec<f64> = settled.iter().map(|&v| f64::from(v) / 32768.0).collect();
        // A 16-tap moving average keeps < ~500 Hz; the first difference
        // weighs high frequencies.
        let low: Vec<f64> = x
            .windows(16)
            .map(|w| w.iter().sum::<f64>() / 16.0)
            .collect();
        let high: Vec<f64> = x.windows(2).map(|w| (w[1] - w[0]) / 2.0).collect();
        let level =
            |v: &[f64]| dbfs((v.iter().map(|a| a * a).sum::<f64>() / v.len().max(1) as f64).sqrt());
        println!(
            "\n{processing:?}: {} frames in 8 s; {stats:?}; device {:?}; breaks: {breaks:?}\n  all {:.1} dBFS, low (< ~500 Hz) {:.1} dBFS, high (first difference) {:.1} dBFS",
            f.len(),
            info.device.name,
            level(&x),
            level(&low),
            level(&high)
        );
        let line: Vec<String> = f
            .chunks(50)
            .map(|s| {
                let l: Vec<f64> = s.iter().map(|(fr, _)| rms(&fr.pcm)).collect();
                let peak = s
                    .iter()
                    .flat_map(|(fr, _)| fr.pcm.iter())
                    .map(|v| v.unsigned_abs())
                    .max()
                    .unwrap_or(0);
                format!(
                    "{:.0}/{:.0}/{:.0} pk{}",
                    dbfs(quantile(&l, 0.1)),
                    dbfs(quantile(&l, 0.5)),
                    dbfs(quantile(&l, 0.9)),
                    peak
                )
            })
            .collect();
        println!(
            "  per second p10/p50/p90 dBFS and peak sample: {}",
            line.join(" | ")
        );
    }
}

/// How long a freshly opened microphone stream stays near-silent, cold (no
/// other stream open) and warm (another stream already running).
fn onset_ms(f: &[(MicFrame, Instant)], opened: Instant) -> (f64, f64, f64) {
    let lv: Vec<(f64, f64)> = f
        .iter()
        .map(|(fr, _)| {
            (
                ms(fr.captured_at.saturating_duration_since(opened)),
                dbfs(rms(&fr.pcm)),
            )
        })
        .collect();
    let settled: Vec<f64> = lv
        .iter()
        .filter(|(t, _)| *t >= 1500.0)
        .map(|(_, l)| *l)
        .collect();
    let floor = quantile(&settled, 0.5);
    let first_ms = lv.first().map_or(f64::NAN, |(t, _)| *t);
    // The first frame from which the level stays within 15 dB of the settled background.
    let onset = lv
        .iter()
        .enumerate()
        .find(|(i, _)| lv[*i..].iter().take(10).all(|(_, l)| *l > floor - 15.0))
        .map_or(f64::NAN, |(_, (t, _))| *t);
    (first_ms, onset, floor)
}

#[test]
#[ignore = "uses the real microphone; plays nothing"]
fn microphone_start_up_silence_is_measured() {
    for communications in [false, true] {
        let cfg = MicConfig {
            processing: mode(communications),
            ..MicConfig::default()
        };
        let mut cold = Vec::new();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(1500));
            let opened = Instant::now();
            let (mic, f) = record(cfg.clone());
            std::thread::sleep(Duration::from_millis(2500));
            drop(mic);
            cold.push(onset_ms(&f.lock().unwrap(), opened));
        }
        // Warm: a second stream opened while one has been running for 2 s.
        let (keep, _) = record(cfg.clone());
        std::thread::sleep(Duration::from_secs(2));
        let opened = Instant::now();
        let (mic, f) = record(cfg.clone());
        std::thread::sleep(Duration::from_millis(2500));
        drop((mic, keep));
        let warm = onset_ms(&f.lock().unwrap(), opened);
        let fmt = |(first, onset, floor): (f64, f64, f64)| {
            format!(
                "first frame {first:.0} ms, normal level from {onset:.0} ms (background {floor:.1} dBFS)"
            )
        };
        println!(
            "{}:",
            if communications {
                "communications"
            } else {
                "raw"
            }
        );
        for c in &cold {
            println!("  cold: {}", fmt(*c));
        }
        println!("  warm: {}", fmt(warm));
    }
}

#[test]
#[ignore = "uses the real microphone; plays nothing; diagnostic"]
fn microphone_first_seconds_profile() {
    for communications in [false, true] {
        for _ in 0..2 {
            std::thread::sleep(Duration::from_millis(1500));
            let opened = Instant::now();
            let (mic, f) = record(MicConfig {
                processing: mode(communications),
                ..MicConfig::default()
            });
            std::thread::sleep(Duration::from_millis(3000));
            drop(mic);
            let f = f.lock().unwrap();
            let first = f.first().map_or(0.0, |(fr, _)| ms(fr.captured_at - opened));
            let profile: Vec<String> = f
                .chunks(5)
                .map(|c| {
                    let s: Vec<i16> = c.iter().flat_map(|(fr, _)| fr.pcm.clone()).collect();
                    let zeros = s.iter().filter(|v| **v == 0).count() * 100 / s.len().max(1);
                    format!("{:.0}{}", dbfs(rms(&s)), if zeros > 50 { "z" } else { "" })
                })
                .collect();
            println!(
                "{} first frame {first:.0} ms; dBFS per 100 ms (z = mostly exact zeros): {}",
                if communications { "comm" } else { "raw " },
                profile.join(" ")
            );
        }
    }
}

/// How often each processing mode turns the room into digital silence (a
/// noise gate), and how loud the room is. The gate matters: in real use it
/// cut quiet speech ("testing one two three" came out as "wrestling").
/// Run in a quiet room; nothing is played.
#[test]
#[ignore = "uses the real microphone; plays nothing; diagnostic"]
fn microphone_processing_modes_compared() {
    let modes = [
        Processing::Default,
        Processing::Communications,
        Processing::Speech,
        Processing::Unprocessed,
    ];
    println!(
        "\n{:<16} {:>8} {:>9} {:>9} {:>9}  raw supported",
        "mode", "frames", "silence", "room p50", "room p90"
    );
    // Two rounds, alternating, so a change in the room can't pose as a mode difference.
    for _round in 0..2 {
        for processing in modes {
            let (mic, frames) = record(MicConfig {
                processing,
                ..MicConfig::default()
            });
            // Past the start-up mute (0.7 s measured).
            std::thread::sleep(Duration::from_millis(1500));
            frames.lock().unwrap().clear();
            std::thread::sleep(Duration::from_secs(6));
            let f = frames.lock().unwrap().clone();
            let info = mic.info();
            drop(mic);
            let silent = f
                .iter()
                .filter(|(fr, _)| buddy_win::audio::signal::is_digital_silence(&fr.pcm))
                .count();
            let levels: Vec<f64> = f
                .iter()
                .filter(|(fr, _)| !buddy_win::audio::signal::is_digital_silence(&fr.pcm))
                .map(|(fr, _)| dbfs(rms(&fr.pcm)))
                .collect();
            let (p50, p90) = if levels.is_empty() {
                (f64::NAN, f64::NAN)
            } else {
                (quantile(&levels, 0.5), quantile(&levels, 0.9))
            };
            println!(
                "{:<16} {:>8} {:>8.0}% {:>9.1} {:>9.1}  {:?}",
                format!("{processing:?}"),
                f.len(),
                100.0 * silent as f64 / f.len().max(1) as f64,
                p50,
                p90,
                info.raw_supported
            );
            assert!(f.len() > 250, "frames keep coming in {processing:?}");
        }
    }
}

/// Whether another program opening the same microphone (in each processing
/// mode) disturbs Buddy's open stream: in real use Buddy's capture was
/// invalidated (0x88890004) and reopened while other streams came and went.
#[test]
#[ignore = "uses the real microphone; plays nothing; diagnostic"]
fn another_stream_opening_the_microphone_disturbs_ours_or_not() {
    let (ours, frames) = record(MicConfig::default());
    std::thread::sleep(Duration::from_millis(1500));
    println!("\nours: {:?} processing", MicConfig::default().processing);
    for other in [
        Processing::Default,
        Processing::Communications,
        Processing::Speech,
        Processing::Unprocessed,
    ] {
        let before = ours.stats();
        let n0 = frames.lock().unwrap().len();
        let (theirs, _) = record(MicConfig {
            processing: other,
            ..MicConfig::default()
        });
        std::thread::sleep(Duration::from_secs(2));
        drop(theirs);
        std::thread::sleep(Duration::from_secs(2));
        let after = ours.stats();
        let f = frames.lock().unwrap();
        let silent = f[n0..]
            .iter()
            .filter(|(fr, _)| buddy_win::audio::signal::is_digital_silence(&fr.pcm))
            .count();
        println!(
            "another stream {:<15} ours: {} frames in 4 s, {} reopened, {} failures, {} gaps, {} silent frames",
            format!("{other:?}:"),
            f.len() - n0,
            after.reopened - before.reopened,
            after.failures - before.failures,
            after.gaps - before.gaps,
            silent
        );
    }
}
