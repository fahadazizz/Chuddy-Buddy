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

/// The stored Gemini key, or why there is none (printed).
pub fn stored_key() -> Option<secret::Secret> {
    match secret::load("gemini") {
        Ok(Some(k)) => Some(k),
        Ok(None) => {
            eprintln!("buddy: no Gemini key is stored. Add one with: buddy key set gemini");
            None
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            None
        }
    }
}

pub fn key_and_runtime() -> Option<(secret::Secret, tokio::runtime::Runtime)> {
    let key = stored_key()?;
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

/// "audio → words → complete".
fn seq(k: &[&str]) -> String {
    if k.is_empty() {
        "nothing".into()
    } else {
        k.join(" → ")
    }
}

pub fn probe(model: &str, usage_file: &Path, play: bool, non_blocking: bool) -> ExitCode {
    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    println!("Probing {model} (one connection: a short spoken reply, then four tool checks)...");
    // Buddy's own tools, declared; the probe answers calls itself and runs none.
    let tools = crate::talk::tools(|| {}, None);
    match rt.block_on(buddy_voice::probe(model, key.expose(), usage_file, &tools)) {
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
            let mut wrong = 0;
            for (ask, tool, should, did) in &r.tool_checks {
                let verdict = match (should, did) {
                    (true, true) => "called it (right)",
                    (false, false) => "did not call it (right)",
                    (true, false) => "did NOT call it (wrong)",
                    (false, true) => "called it (WRONG)",
                };
                if should != did {
                    wrong += 1;
                }
                println!("  tool {tool:<11} {ask:?}: {verdict}");
            }
            println!("  around each call (held 1.5 s before answering):");
            for (ask, x) in &r.exchanges {
                if x.called.is_empty() {
                    continue;
                }
                println!(
                    "    {ask:?}\n      before the call: {}\n      while held:      {}\n      after answer:    {}{}",
                    seq(&x.before_call),
                    seq(&x.while_held),
                    seq(&x.after_answer),
                    if x.said_after.trim().is_empty() {
                        String::new()
                    } else {
                        format!(" ({:?})", x.said_after.trim())
                    }
                );
            }
            if non_blocking {
                println!("Non-blocking check (a second connection, a probe-only tool)...");
                match rt.block_on(buddy_voice::probe_non_blocking(
                    model,
                    key.expose(),
                    usage_file,
                )) {
                    Ok(nb) => {
                        println!("  connections today: {}", nb.requests_today);
                        for (how, x) in [("WHEN_IDLE", &nb.when_idle), ("SILENT", &nb.silent)] {
                            println!(
                                "  answered {how}: called {:?}\n      before the call: {}\n      while held 3 s:  {}\n      after answer:    {}{}",
                                x.called,
                                seq(&x.before_call),
                                seq(&x.while_held),
                                seq(&x.after_answer),
                                if x.said_after.trim().is_empty() {
                                    String::new()
                                } else {
                                    format!(" ({:?})", x.said_after.trim())
                                }
                            );
                        }
                    }
                    Err(e) => {
                        eprintln!("buddy: non-blocking check: {e}");
                        return ExitCode::FAILURE;
                    }
                }
            }
            if !r.audio_mime.contains("rate=24000") {
                eprintln!(
                    "buddy: Gemini labelled its audio {:?}; Buddy plays 24 kHz",
                    r.audio_mime
                );
                return ExitCode::FAILURE;
            }
            if wrong > 0 {
                eprintln!("buddy: Gemini used a tool wrongly {wrong} time(s)");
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
        processing: buddy_win::audio::Processing::Default,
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
        "Microphone: {} ({:?} processing; echo cancellation {})",
        info.device.name,
        MicConfig::default().processing,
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

/// `buddy voice speech-check`: a spoken question as one push-to-talk turn,
/// streamed in 20 ms frames at real-time pace, exactly as the microphone
/// path sends it. Checks Gemini heard it and answered it.
pub fn speech_check(
    model: &str,
    usage_file: &Path,
    question: Option<&str>,
    system: bool,
    trim: bool,
) -> ExitCode {
    use buddy_voice::{Event, Mode, Session, SessionConfig};
    use std::time::{Duration, Instant};

    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    let custom = question.is_some();
    let question = question.unwrap_or("What is two plus three? Answer with one word.");
    let mut speech = match buddy_win::audio::synthesize(question) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("buddy: offline voice: {e}");
            return ExitCode::FAILURE;
        }
    };
    if speech.rate != buddy_win::audio::MIC_RATE {
        eprintln!(
            "buddy: the offline voice speaks at {} Hz; this check needs {} Hz",
            speech.rate,
            buddy_win::audio::MIC_RATE
        );
        return ExitCode::FAILURE;
    }
    // Trailing silence: 20 ms blocks after the last one above -45 dBFS.
    let blocks: Vec<&[i16]> = speech.pcm.chunks(320).collect();
    let last = blocks
        .iter()
        .rposition(|b| buddy_win::audio::signal::dbfs(buddy_win::audio::signal::rms(b)) > -45.0)
        .unwrap_or(blocks.len().saturating_sub(1));
    let trailing_ms = (blocks.len() - 1 - last) * 20;
    println!(
        "The voice ends with {trailing_ms} ms of silence{}.",
        if trim { "; cut off" } else { "" }
    );
    if trim {
        speech.pcm.truncate((last + 1) * 320);
    }
    println!(
        "Sending {question:?} spoken by {} ({:.1} s) as one push-to-talk turn to {model}...",
        speech.voice,
        speech.pcm.len() as f64 / 16_000.0
    );
    let result = rt.block_on(async {
        let mut cfg = SessionConfig::new(
            model,
            key.expose(),
            Mode::OnDemand {
                keep_open: Duration::from_secs(10),
            },
        );
        cfg.push_to_talk = true;
        cfg.usage_file = Some(usage_file.to_owned());
        if system {
            cfg.system_instruction = Some(crate::talk::SYSTEM.into());
        }
        let mut s = Session::start(cfg);
        let t0 = Instant::now();
        s.activity_start();
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        let mut frames = speech.pcm.chunks(320);
        let mut released: Option<Instant> = None;
        let (mut heard, mut said, mut first, mut connected) =
            (String::new(), String::new(), None, None);
        // Stream the frames in real time and read events as they come.
        loop {
            tokio::select! {
                _ = tick.tick(), if released.is_none() => match frames.next() {
                    Some(f) => s.audio(f.iter().flat_map(|v| v.to_le_bytes()).collect()),
                    None => {
                        s.activity_end();
                        released = Some(Instant::now());
                    }
                },
                e = tokio::time::timeout(Duration::from_secs(30), s.next_event()) => {
                    let e = e.map_err(|_| "no answer within 30 s".to_owned())?
                        .ok_or("the session ended")?;
                    match e {
                        Event::Connected { .. } => connected = Some(t0.elapsed()),
                        Event::Heard(t) => heard.push_str(&t),
                        Event::Said(t) => said.push_str(&t),
                        Event::Audio(_) if first.is_none() => {
                            first = released.map(|r| r.elapsed());
                        }
                        Event::TurnComplete => break,
                        Event::Lost(w) => return Err(w),
                        _ => {}
                    }
                }
            }
        }
        s.close().await;
        Ok::<_, String>((heard, said, first, connected))
    });
    match result {
        Ok((heard, said, first, connected)) => {
            let ms = |d: Option<Duration>| {
                d.map_or("-".into(), |d| {
                    format!("{:.0} ms", d.as_secs_f64() * 1000.0)
                })
            };
            println!(
                "  connected        {} after the turn started (while \"speaking\")",
                ms(connected)
            );
            println!("  Gemini heard     {:?}", heard.trim());
            println!("  it said          {:?}", said.trim());
            println!("  first sound      {} after the end of the turn", ms(first));
            let answer = said.to_lowercase();
            let right = answer.contains("five") || answer.contains('5');
            let h = heard.to_lowercase();
            let understood =
                h.contains("two plus three") || h.contains("2 + 3") || h.contains("2+3");
            if custom {
                // No known answer to check: report what happened.
                return if first.is_some() && !said.trim().is_empty() {
                    println!("PASS: Gemini answered the spoken question.");
                    ExitCode::SUCCESS
                } else {
                    eprintln!("FAIL: no spoken answer");
                    ExitCode::FAILURE
                };
            }
            if right && first.is_some() {
                println!(
                    "PASS: Gemini answered the spoken question{}.",
                    if understood {
                        ""
                    } else {
                        " (its transcript of the question differs)"
                    }
                );
                ExitCode::SUCCESS
            } else {
                eprintln!("FAIL: expected a spoken \"five\"");
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `buddy voice mic-compare`: records the same speech through all four of
/// Windows' microphone processing modes at once (each mode is its own
/// processing pipeline), then measures, against the unprocessed signal, how
/// much of the speech each mode turned into digital silence and how late
/// each mode let the first word through. Nothing is sent anywhere.
pub fn mic_compare(gemini: Option<(&str, &Path)>) -> ExitCode {
    use buddy_win::audio::signal::{dbfs, is_digital_silence, quantile, rms, tone};
    use buddy_win::audio::{MicConfig, MicFrame, Processing, Speaker, SpeakerConfig};
    use std::time::{Duration, Instant};

    const MODES: [Processing; 4] = [
        Processing::Unprocessed,
        Processing::Default,
        Processing::Communications,
        Processing::Speech,
    ];
    let mut mics = Vec::new();
    for p in MODES {
        match recorder(MicConfig {
            processing: p,
            ..MicConfig::default()
        }) {
            Ok(v) => mics.push(v),
            Err(e) => {
                eprintln!("buddy: microphone ({p:?}): {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let info = mics[0].0.info();
    println!(
        "Microphone: {} (unprocessed signal supported: {})",
        info.device.name,
        match info.raw_supported {
            Some(true) => "yes",
            Some(false) => "no, so \"Unprocessed\" gets the default effects",
            None => "unknown",
        }
    );
    if info.raw_supported != Some(true) {
        eprintln!("buddy: without an unprocessed signal there is no reference to compare against");
        return ExitCode::FAILURE;
    }
    let beep = Speaker::start(SpeakerConfig::default()).ok();
    let beep = |hz: f64| {
        if let Some(b) = &beep {
            b.play(&tone(24_000, hz, 0.12, 0.08));
        }
    };
    // Past the start-up mute of every stream.
    std::thread::sleep(Duration::from_millis(1500));
    println!("Stay quiet for 3 seconds...");
    let quiet = (Instant::now(), Instant::now() + Duration::from_secs(3));
    std::thread::sleep(Duration::from_secs(3));
    let prompts = [
        (
            "normal voice",
            "Say in your normal voice: \"What time zone is Pakistan in?\"",
        ),
        (
            "quiet voice",
            "Now QUIETLY, as if someone nearby is asleep: \"testing one two three\"",
        ),
        (
            "instant start",
            "Start speaking the INSTANT you hear the beep: \"Tell me one fact about Rust.\"",
        ),
    ];
    let mut windows = Vec::new();
    for (name, text) in prompts {
        println!("{text}  (4 seconds, after the beep)");
        std::thread::sleep(Duration::from_millis(1200));
        beep(880.0);
        let from = Instant::now();
        std::thread::sleep(Duration::from_secs(4));
        windows.push((name, from, Instant::now()));
    }
    beep(660.0);
    std::thread::sleep(Duration::from_millis(300));

    // Frames of every mode in 20 ms bins on the capture clock.
    let t0 = quiet.0;
    let bin = |t: Instant| -> Option<i64> {
        t.checked_duration_since(t0)
            .map(|d| (d.as_millis() / 20) as i64)
    };
    let binned: Vec<std::collections::BTreeMap<i64, (bool, f64)>> = mics
        .iter()
        .map(|(_, frames)| {
            frames
                .lock()
                .unwrap()
                .iter()
                .filter_map(|f: &MicFrame| {
                    Some((
                        bin(f.captured_at)?,
                        (is_digital_silence(&f.pcm), dbfs(rms(&f.pcm))),
                    ))
                })
                .collect()
        })
        .collect();
    let (q0, q1) = (bin(quiet.0).unwrap_or(0), bin(quiet.1).unwrap_or(0));
    let reference = &binned[0];
    let bg: Vec<f64> = (q0..q1)
        .filter_map(|b| reference.get(&b))
        .filter(|(silent, _)| !silent)
        .map(|(_, l)| *l)
        .collect();
    if bg.len() < 50 {
        eprintln!(
            "buddy: the unprocessed signal was silent while you were quiet; it can't be the reference"
        );
        return ExitCode::FAILURE;
    }
    let background = quantile(&bg, 0.5);
    println!(
        "\nRoom (unprocessed): {background:.1} dBFS. Speech = unprocessed frames 6 dB or more above that.\n"
    );
    println!(
        "{:<15} {:<15} {:>13} {:>15} {:>13} {:>16}",
        "", "mode", "speech lost", "first word late", "speech level", "quiet: silenced"
    );
    let mut ok = true;
    for (name, from, to) in &windows {
        let (b0, b1) = (bin(*from).unwrap_or(0), bin(*to).unwrap_or(0));
        let speech: Vec<i64> = (b0..b1)
            .filter(|b| {
                reference
                    .get(b)
                    .is_some_and(|(s, l)| !s && *l > background + 6.0)
            })
            .collect();
        if speech.len() < 10 {
            println!(
                "{name:<15} (too little speech in the unprocessed signal: was anything said?)"
            );
            ok = false;
            continue;
        }
        let first = speech[0];
        for (m, mode) in MODES.iter().enumerate() {
            let map = &binned[m];
            // Streams tick on their own phase, so a frame can land one bin
            // off; look beside it before calling the speech lost.
            let near = |b: &i64| {
                map.get(b)
                    .or_else(|| map.get(&(b - 1)))
                    .or_else(|| map.get(&(b + 1)))
            };
            let lost = speech
                .iter()
                .filter(|b| near(b).is_none_or(|(s, _)| *s))
                .count();
            let first_here = (b0..b1).find(|b| map.get(b).is_some_and(|(s, _)| !s));
            let late = first_here.map(|f| (f - first).max(0) * 20);
            let levels: Vec<f64> = speech
                .iter()
                .filter_map(near)
                .filter(|(s, _)| !s)
                .map(|(_, l)| *l)
                .collect();
            let quiet_silenced = (q0..q1).filter(|b| near(b).is_none_or(|(s, _)| *s)).count();
            println!(
                "{:<15} {:<15} {:>12.0}% {:>15} {:>13} {:>15.0}%",
                if m == 0 { *name } else { "" },
                format!("{mode:?}"),
                100.0 * lost as f64 / speech.len() as f64,
                late.map_or("never".into(), |l| format!("{l} ms")),
                if levels.is_empty() {
                    "-".into()
                } else {
                    format!("{:.1} dBFS", quantile(&levels, 0.5))
                },
                100.0 * quiet_silenced as f64 / (q1 - q0).max(1) as f64
            );
        }
        println!();
    }
    for (mic, _) in &mics {
        let s = mic.stats();
        if s.gaps > 0 || s.failures > 0 {
            println!(
                "note: {:?} stream: {} gaps, {} failures",
                mic.info().device.name,
                s.gaps,
                s.failures
            );
        }
    }
    if let Some((model, usage)) = gemini {
        // Each mode's own recording of the three phrases, as push-to-talk
        // turns from 150 ms before each beep (what `voice talk` sends).
        let turns: Vec<Vec<Vec<u8>>> = mics
            .iter()
            .map(|(_, frames)| {
                let f = frames.lock().unwrap();
                windows
                    .iter()
                    .map(|(_, from, to)| {
                        let from = from
                            .checked_sub(Duration::from_millis(150))
                            .unwrap_or(*from);
                        f.iter()
                            .filter(|fr| fr.captured_at >= from && fr.captured_at < *to)
                            .flat_map(|fr| fr.pcm.iter().flat_map(|v| v.to_le_bytes()))
                            .collect()
                    })
                    .collect()
            })
            .collect();
        drop(mics);
        println!("What Gemini understood from each mode (one connection per mode):\n");
        for (m, mode) in MODES.iter().enumerate() {
            use std::io::Write;
            print!("  sending {mode:?}...\r");
            let _ = std::io::stdout().flush();
            let t = Instant::now();
            let result = heard_by_gemini(model, usage, &turns[m]);
            tracing::info!(
                ?mode,
                secs = t.elapsed().as_secs_f64(),
                "gemini transcripts"
            );
            match result {
                Ok(heard) => {
                    for (i, (name, _, _)) in windows.iter().enumerate() {
                        println!(
                            "{:<15} {:<15} {:?}",
                            if i == 0 {
                                format!("{mode:?}")
                            } else {
                                String::new()
                            },
                            name,
                            heard.get(i).map_or("", |s| s.as_str())
                        );
                    }
                    println!();
                }
                Err(e) => {
                    eprintln!("buddy: {mode:?}: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
    }
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Sends each recording as one push-to-talk turn on one connection and
/// returns Gemini's transcript of each.
fn heard_by_gemini(model: &str, usage: &Path, turns: &[Vec<u8>]) -> Result<Vec<String>, String> {
    use buddy_voice::{Event, Mode, Session, SessionConfig};
    use std::time::Duration;

    let key = stored_key().ok_or("no Gemini key")?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async {
        let mut cfg = SessionConfig::new(
            model,
            key.expose(),
            Mode::OnDemand {
                keep_open: Duration::from_secs(20),
            },
        );
        cfg.push_to_talk = true;
        cfg.usage_file = Some(usage.to_owned());
        // Only the transcripts matter: keep the replies short, so the test is quick.
        cfg.system_instruction = Some(
            "This is a microphone test. Reply to every message with only the word: okay.".into(),
        );
        let mut s = Session::start(cfg);
        let mut out = Vec::new();
        for pcm in turns {
            s.activity_start();
            for frame in pcm.chunks(640) {
                s.audio(frame.to_vec());
            }
            s.activity_end();
            let mut heard = String::new();
            loop {
                let e = tokio::time::timeout(Duration::from_secs(30), s.next_event())
                    .await
                    .map_err(|_| "no answer within 30 s".to_owned())?
                    .ok_or("the session ended")?;
                match e {
                    Event::Heard(t) => heard.push_str(&t),
                    Event::TurnComplete => break,
                    Event::Lost(w) => return Err(w),
                    _ => {}
                }
            }
            out.push(heard.trim().to_owned());
        }
        s.close().await;
        Ok(out)
    })
}

/// `buddy voice probe-resume`: what Gemini does when a connection drops
/// mid-turn and the session is resumed, nothing re-sent (6 connections).
pub fn probe_resume(model: &str, usage_file: &Path) -> ExitCode {
    use buddy_voice::CutAt;
    use std::time::Duration;

    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    let q = "Tell me a calm story about a lighthouse keeper, in about eighty words.";
    let speech = match buddy_win::audio::synthesize(q) {
        Ok(s) if s.rate == buddy_win::audio::MIC_RATE => s,
        Ok(s) => {
            eprintln!(
                "buddy: the offline voice speaks at {} Hz, not 16000",
                s.rate
            );
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("buddy: offline voice: {e}");
            return ExitCode::FAILURE;
        }
    };
    let cuts = [
        CutAt::AfterTurn,
        CutAt::IntoAnswer(Duration::from_millis(100)),
        CutAt::IntoAnswer(Duration::from_millis(1500)),
    ];
    println!("Asking {q:?} three times, cutting the connection at a different point each time...");
    let cases = match rt.block_on(buddy_voice::probe_resume(
        model,
        key.expose(),
        usage_file,
        &speech.pcm,
        &cuts,
    )) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    let show = |s: &buddy_voice::Seen| {
        let w = if s.words.is_empty() {
            String::new()
        } else {
            format!(" {:?}", s.words)
        };
        println!("      {:>6} ms  {}{w}", s.ms, s.kind);
    };
    for c in &cases {
        println!(
            "\n  cut {:?} (at {} ms; resumed with the handle from {})",
            c.cut,
            c.cut_ms,
            c.handle_ms.map_or("-".into(), |h| format!("{h} ms"))
        );
        println!("    before the cut (times from the turn's end):");
        c.before_cut.iter().for_each(show);
        match &c.resumed {
            Ok(()) => println!("    resumed; sent nothing; Gemini sent:"),
            Err(e) => println!("    NOT RESUMED: {e}"),
        }
        if c.resumed.is_ok() && c.after_resume.is_empty() {
            println!("      nothing in 12 s");
        }
        c.after_resume.iter().for_each(show);
    }
    ExitCode::SUCCESS
}

/// `buddy voice probe-history`.
pub fn probe_history(model: &str, usage_file: &Path) -> ExitCode {
    use buddy_voice::HistoryWay;

    let Some((key, rt)) = key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    let q = "What was the code word I asked you to remember? Answer with only the code word.";
    let speech = match buddy_win::audio::synthesize(q) {
        Ok(s) if s.rate == buddy_win::audio::MIC_RATE => s,
        Ok(s) => {
            eprintln!(
                "buddy: the offline voice speaks at {} Hz, not 16000",
                s.rate
            );
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("buddy: offline voice: {e}");
            return ExitCode::FAILURE;
        }
    };
    let turns = [
        (
            "user",
            "Remember this code word for later: copper heron. Just say okay.",
        ),
        ("model", "Okay."),
        ("user", "Tell me one short fact about owls."),
        (
            "model",
            "Owls can turn their heads about two hundred and seventy degrees.",
        ),
    ];
    let ways = [
        HistoryWay::Instruction,
        HistoryWay::UserTurn,
        HistoryWay::InitialHistory,
    ];
    println!(
        "Three fresh sessions, each given the same earlier conversation another way, then asked {q:?}..."
    );
    let cases = match rt.block_on(buddy_voice::probe_history(
        model,
        key.expose(),
        usage_file,
        &turns,
        &speech.pcm,
        &ways,
    )) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    for c in &cases {
        let lower = c.answer.to_lowercase();
        let kept = lower.contains("copper") && lower.contains("heron");
        println!("\n  {:?}:", c.way);
        match &c.accepted {
            Ok(()) => println!("    taken"),
            Err(e) => println!("    NOT TAKEN: {e}"),
        }
        println!(
            "    unasked before the question: {}",
            if c.unasked.is_empty() {
                "nothing".into()
            } else {
                format!("{:?}", c.unasked)
            }
        );
        println!(
            "    answer {:?}: {}",
            c.answer,
            if kept { "remembered" } else { "NOT remembered" }
        );
        for s in &c.seen {
            println!(
                "      {:>6} ms  {}{}",
                s.ms,
                s.kind,
                if s.words.is_empty() {
                    String::new()
                } else {
                    format!(" {:?}", s.words)
                }
            );
        }
    }
    ExitCode::SUCCESS
}
