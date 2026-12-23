//! `buddy key ...`, `buddy voice probe` and `buddy voice check`.

use std::path::Path;
use std::process::ExitCode;

use buddy_win::secret;

/// Services whose keys Buddy keeps.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub enum Service {
    Gemini,
}

impl Service {
    fn id(self) -> &'static str {
        match self {
            Self::Gemini => "gemini",
        }
    }
}

pub fn key_set(service: Service) -> ExitCode {
    let id = service.id();
    match secret::load(id) {
        Ok(Some(_)) => println!("A {id} key is stored already; the one you type replaces it."),
        Ok(None) => {}
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    }
    let key = match secret::read_hidden(&format!(
        "Paste or type your {id} API key (it stays hidden), then Enter: "
    )) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("buddy: {e}; nothing was stored");
            return ExitCode::FAILURE;
        }
    };
    if key.expose().chars().any(char::is_whitespace) {
        eprintln!("buddy: the key has spaces in it; nothing was stored");
        return ExitCode::FAILURE;
    }
    match secret::store(id, &key) {
        Ok(()) => {
            println!(
                "Stored in Windows Credential Manager as Buddy/{id} ({} characters). Check it with: buddy voice probe",
                key.expose().chars().count()
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            ExitCode::FAILURE
        }
    }
}

pub fn key_status(service: Service) -> ExitCode {
    let id = service.id();
    match secret::load(id) {
        Ok(Some(_)) => println!("A {id} key is stored (Windows Credential Manager, Buddy/{id})."),
        Ok(None) => println!("No {id} key is stored. Add one with: buddy key set {id}"),
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

pub fn key_delete(service: Service) -> ExitCode {
    let id = service.id();
    match secret::delete(id) {
        Ok(true) => println!("The {id} key was removed."),
        Ok(false) => println!("No {id} key was stored."),
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

fn key_and_runtime() -> Option<(secret::Secret, tokio::runtime::Runtime)> {
    let key = match secret::load("gemini") {
        Ok(Some(k)) => k,
        Ok(None) => {
            eprintln!("buddy: no Gemini key is stored. Add one with: buddy key set gemini");
            return None;
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            return None;
        }
    };
    match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => Some((key, rt)),
        Err(e) => {
            eprintln!("buddy: {e}");
            None
        }
    }
}

pub fn probe(model: &str, usage_file: &Path, play: bool) -> ExitCode {
    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    println!("Probing {model} (one connection, one short spoken reply)...");
    match rt.block_on(buddy_voice::probe(model, key.expose(), usage_file)) {
        Ok(r) => {
            let ms = |d: std::time::Duration| d.as_secs_f64() * 1000.0;
            println!("  model            {}", r.model);
            println!("  connect          {:.0} ms", ms(r.connect));
            println!("  setup            {:.0} ms", ms(r.setup));
            match r.first_audio {
                Some(d) => println!("  first sound      {:.0} ms after the question", ms(d)),
                None => println!("  first sound      none (no audio came back)"),
            }
            println!(
                "  whole reply      {:.0} ms, {:.2} s of audio",
                ms(r.turn),
                r.audio_seconds
            );
            println!("  it said          {:?}", r.said);
            if let Some(t) = r.total_tokens {
                println!("  tokens           {t}");
            }
            println!(
                "  connections today ({}, UTC day): {}",
                r.model, r.requests_today
            );
            if r.first_audio.is_none() {
                eprintln!("buddy: connected, but no audio came back");
                return ExitCode::FAILURE;
            }
            println!("  audio format     {}", r.audio_mime);
            if !r.audio_mime.contains("rate=24000") {
                eprintln!(
                    "buddy: Gemini labelled its audio {:?}; Buddy plays 24 kHz",
                    r.audio_mime
                );
                return ExitCode::FAILURE;
            }
            if play && let Err(e) = play_checked(&r.audio) {
                eprintln!("buddy: {e}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            if let buddy_voice::VoiceError::Closed { code, .. } = e {
                let hint = match code {
                    1007 | 1008 => {
                        "the key, the model name or the request was refused; check `[voice] model` and the key"
                    }
                    1011 => "a problem on Google's side; try again later",
                    _ => "",
                };
                if !hint.is_empty() {
                    eprintln!("  hint: {hint}");
                }
            }
            ExitCode::FAILURE
        }
    }
}

/// One conversation over two connections, through the session manager:
/// what Buddy will use for every conversation.
pub fn check(model: &str, usage_file: &Path) -> ExitCode {
    use buddy_voice::{Event, Mode, Session, SessionConfig};
    use std::time::{Duration, Instant};

    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    let word = format!("word{}", buddy_win::elevate::random_hex(2));
    println!(
        "Checking {model}: tell it \"{word}\", let the connection close, reconnect, ask for it."
    );
    let result = rt.block_on(async {
        let mut cfg = SessionConfig::new(
            model,
            key.expose(),
            Mode::OnDemand {
                keep_open: Duration::from_secs(3),
            },
        );
        cfg.push_to_talk = false;
        cfg.usage_file = Some(usage_file.to_owned());
        let mut s = Session::start(cfg);
        let tokens = std::cell::Cell::new(0u64);
        // One turn: returns (what it said, ms to first sound).
        let turn =
            async |s: &mut Session, text: String| -> Result<(String, Option<u128>, bool), String> {
                let t = Instant::now();
                s.text(text);
                let (mut said, mut first, mut resumed) = (String::new(), None, false);
                loop {
                    let e = tokio::time::timeout(Duration::from_secs(30), s.next_event())
                        .await
                        .map_err(|_| "no answer within 30 s".to_owned())?
                        .ok_or("the session ended")?;
                    match e {
                        Event::Connected {
                            connection,
                            resumed: r,
                        } => {
                            resumed = r;
                            println!(
                                "  connection {connection} ready after {} ms{}",
                                t.elapsed().as_millis(),
                                if r { ", resumed" } else { "" }
                            );
                        }
                        Event::Audio(_) if first.is_none() => first = Some(t.elapsed().as_millis()),
                        Event::Said(w) => said.push_str(&w),
                        Event::Usage { total_tokens } => tokens.set(tokens.get() + total_tokens),
                        Event::TurnComplete => return Ok((said, first, resumed)),
                        Event::ContextLost => {
                            println!("  the server would not resume: a fresh conversation started")
                        }
                        Event::Lost(why) => return Err(why),
                        Event::Reconnecting { attempt, why, .. } => {
                            println!("  reconnecting (attempt {attempt}): {why}")
                        }
                        Event::TurnLost => return Err("the reply was cut off".into()),
                        _ => {}
                    }
                }
            };
        let (said1, first1, _) = turn(
            &mut s,
            format!("Remember this word for later: {word}. Reply only: noted."),
        )
        .await?;
        println!(
            "  it said          {:?} (first sound {} ms)",
            said1.trim(),
            first1.map_or("-".into(), |m| m.to_string())
        );
        let t = Instant::now();
        loop {
            match tokio::time::timeout(Duration::from_secs(15), s.next_event()).await {
                Ok(Some(Event::Closed)) => break,
                Ok(Some(Event::Usage { total_tokens })) => tokens.set(tokens.get() + total_tokens),
                Ok(Some(_)) => {}
                _ => return Err("the connection did not close after the quiet spell".to_owned()),
            }
        }
        println!("  closed after {} ms of quiet", t.elapsed().as_millis());
        let (said2, first2, resumed) = turn(
            &mut s,
            "What word did I ask you to remember? Reply with only that word.".into(),
        )
        .await?;
        println!(
            "  it said          {:?} (first sound {} ms)",
            said2.trim(),
            first2.map_or("-".into(), |m| m.to_string())
        );
        s.close().await;
        Ok::<_, String>((said2, resumed, tokens.get()))
    });
    let today = buddy_voice::usage::requests_today(usage_file, model);
    match result {
        Ok((said, resumed, tokens)) => {
            println!("  tokens           {tokens}");
            println!("  connections today ({model}, UTC day): {today}");
            let remembered = said.to_lowercase().contains(&word.to_lowercase());
            if resumed && remembered {
                println!("PASS: the conversation carried over to a new connection.");
                ExitCode::SUCCESS
            } else {
                eprintln!(
                    "FAIL: resumed {resumed}, remembered the word {remembered} (it said {said:?})"
                );
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            println!("  connections today ({model}, UTC day): {today}");
            ExitCode::FAILURE
        }
    }
}

type Frames = std::sync::Arc<std::sync::Mutex<Vec<buddy_win::audio::MicFrame>>>;

fn recorder(
    cfg: buddy_win::audio::MicConfig,
) -> Result<(buddy_win::audio::Mic, Frames), buddy_win::audio::AudioError> {
    let frames: Frames = Default::default();
    let f = frames.clone();
    let mic = buddy_win::audio::Mic::start(cfg, move |fr| f.lock().unwrap().push(fr))?;
    Ok((mic, frames))
}

/// Plays 24 kHz audio and checks on Windows' output (loopback) that all of it sounded.
fn play_checked(audio: &[u8]) -> Result<(), String> {
    use buddy_win::audio::signal::{dbfs, rms};
    use buddy_win::audio::{MicConfig, Source, Speaker, SpeakerConfig};
    use std::time::{Duration, Instant};

    let (_lb, frames) = recorder(MicConfig {
        source: Source::Loopback,
        communications: false,
        ..MicConfig::default()
    })
    .map_err(|e| e.to_string())?;
    let spk = Speaker::start(SpeakerConfig::default()).map_err(|e| e.to_string())?;
    let secs = audio.len() as f64 / 48_000.0;
    let t = Instant::now();
    spk.play_bytes(audio);
    std::thread::sleep(Duration::from_millis(100));
    while !spk.pending().is_zero() && t.elapsed() < Duration::from_secs_f64(secs + 3.0) {
        std::thread::sleep(Duration::from_millis(20));
    }
    std::thread::sleep(Duration::from_millis(150));
    let f = frames.lock().unwrap();
    let loud: Vec<_> = f
        .iter()
        .filter(|fr| fr.captured_at >= t && dbfs(rms(&fr.pcm)) > -55.0)
        .collect();
    let (Some(a), Some(b)) = (loud.first(), loud.last()) else {
        return Err("nothing reached the speaker".into());
    };
    let heard = (b.captured_at - a.captured_at).as_secs_f64() + 0.02;
    // The same measure on what Gemini sent: its audible span, in 20 ms blocks.
    let pcm: Vec<i16> = audio
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| i16::from_le_bytes(*c))
        .collect();
    let blocks: Vec<bool> = pcm.chunks(480).map(|c| dbfs(rms(c)) > -55.0).collect();
    let sent = match (
        blocks.iter().position(|&x| x),
        blocks.iter().rposition(|&x| x),
    ) {
        (Some(a), Some(b)) => (b - a + 1) as f64 * 0.02,
        _ => 0.0,
    };
    println!(
        "  played           {heard:.2} s audible on the output, {sent:.2} s audible in the {secs:.2} s Gemini sent; on {} (checked on Windows' output), starting {:.0} ms after it was queued; {:?}",
        spk.info().device.name,
        (a.captured_at - t).as_secs_f64() * 1000.0,
        spk.stats()
    );
    // Block edges differ by at most one block at each end.
    if (heard - sent).abs() > 0.045 {
        return Err(format!(
            "the reply sounded for {heard:.2} s, but {sent:.2} s of it is audible"
        ));
    }
    Ok(())
}

/// `buddy voice mic-test`: background, then speech, then play it back.
pub fn mic_test() -> ExitCode {
    use buddy_win::audio::signal::{dbfs, is_digital_silence, quantile, rms, tone};
    use buddy_win::audio::{MicConfig, Speaker, SpeakerConfig};
    use std::time::{Duration, Instant};

    let start = Instant::now();
    let (mic, frames) = match recorder(MicConfig::default()) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    let info = mic.info();
    println!(
        "Microphone: {} (Windows communications processing; echo cancellation {})",
        info.device.name,
        if info.echo.on {
            "on"
        } else if info.echo.offered {
            "offered but off"
        } else {
            "not offered by this device"
        }
    );
    println!("Stay quiet for 3 seconds...");
    std::thread::sleep(Duration::from_secs(3));
    let beep = Speaker::start(SpeakerConfig::default());
    if let Ok(b) = &beep {
        b.play(&tone(24_000, 880.0, 0.15, 0.1));
    }
    println!(
        "Now say a sentence, for example \"Buddy, what's on my calendar tomorrow?\" (5 seconds)"
    );
    let t_talk = Instant::now();
    std::thread::sleep(Duration::from_secs(5));
    let stats = mic.stats();
    drop(mic);
    let f = frames.lock().unwrap();
    let within = |from: Instant, to: Instant| -> Vec<&buddy_win::audio::MicFrame> {
        f.iter()
            .filter(|fr| fr.captured_at >= from && fr.captured_at < to)
            .collect()
    };
    // The first second is skipped: some drivers keep a new stream silent briefly.
    let quiet = within(start + Duration::from_secs(1), t_talk);
    let talk = within(
        t_talk + Duration::from_millis(300),
        t_talk + Duration::from_secs(5),
    );
    let level = |v: &[&buddy_win::audio::MicFrame], q: f64| {
        quantile(&v.iter().map(|fr| rms(&fr.pcm)).collect::<Vec<_>>(), q)
    };
    // The background: the quieter part of the real sound before the beep
    // (digital-silence frames are mutes, not the room).
    let live: Vec<&buddy_win::audio::MicFrame> = quiet
        .iter()
        .copied()
        .filter(|fr| !is_digital_silence(&fr.pcm))
        .collect();
    let floor = if live.is_empty() {
        -96.0
    } else {
        dbfs(level(&live, 0.25))
    };
    // Speech is sustained: at least 1 s of 20 ms frames 10 dB over the background.
    let voiced = talk
        .iter()
        .filter(|fr| dbfs(rms(&fr.pcm)) > floor + 10.0)
        .count();
    let speech = dbfs(level(&talk, 0.9));
    let samples: Vec<i16> = talk.iter().flat_map(|fr| fr.pcm.iter().copied()).collect();
    let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    let clipped = samples
        .iter()
        .filter(|s| s.unsigned_abs() >= 32_700)
        .count();
    println!("  background       {floor:.1} dBFS");
    println!(
        "  your speech      {speech:.1} dBFS (loud parts), peak {:.1} dBFS",
        dbfs(f64::from(peak) / 32768.0)
    );
    println!("  clipped samples  {clipped}");
    println!("  sustained sound  {:.1} s of 4.7 s", voiced as f64 * 0.02);
    if std::env::var_os("BUDDY_MIC_PROFILE").is_some() {
        let all = within(start, t_talk + Duration::from_secs(5));
        let p: Vec<String> = all
            .chunks(5)
            .map(|c| {
                let v: Vec<i16> = c.iter().flat_map(|fr| fr.pcm.iter().copied()).collect();
                format!("{:.0}", dbfs(rms(&v)))
            })
            .collect();
        println!(
            "  per 100 ms       {} (talk from {:.1} s)",
            p.join(" "),
            (t_talk - start).as_secs_f64()
        );
    }
    println!(
        "  frames           {} ({} of digital silence, {} gaps)",
        stats.frames, stats.zero_frames, stats.gaps
    );
    let verdict: Result<String, String> = if stats.frames > 0
        && stats.zero_frames * 10 >= stats.frames * 9
    {
        Err("the microphone sends only digital silence: it is muted (keyboard mute key, Sound settings) or the wrong input is selected".into())
    } else if speech - floor < 10.0 || voiced < 50 {
        Err(format!(
            "Buddy heard no sustained speech ({:.1} s of sound, {:.1} dB above the background): check Sound settings > Input is the mic you talk into, that it isn't muted, and its level",
            voiced as f64 * 0.02,
            speech - floor
        ))
    } else if clipped * 1000 > samples.len() {
        Err("too loud: your voice is clipped; lower the input level in Sound settings".into())
    } else if speech < -45.0 {
        Err("quiet: raise the input level in Sound settings".into())
    } else {
        Ok(format!(
            "Buddy hears you clearly: your speech is {:.1} dB above the background",
            speech - floor
        ))
    };
    if !samples.is_empty()
        && let Ok(spk) = Speaker::start(SpeakerConfig {
            rate: 16_000,
            ..SpeakerConfig::default()
        })
    {
        println!("Playing back what Buddy heard...");
        spk.play(&samples);
        let t = Instant::now();
        std::thread::sleep(Duration::from_millis(100));
        while !spk.pending().is_zero() && t.elapsed() < Duration::from_secs(8) {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    match verdict {
        Ok(m) => {
            println!("OK: {m}.");
            ExitCode::SUCCESS
        }
        Err(m) => {
            eprintln!("PROBLEM: {m}.");
            ExitCode::FAILURE
        }
    }
}
