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

pub fn probe(model: &str, usage_file: &Path) -> ExitCode {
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
