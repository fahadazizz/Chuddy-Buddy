//! `buddy key ...` and `buddy voice probe`.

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

pub fn probe(model: &str, usage_file: &Path) -> ExitCode {
    let key = match secret::load("gemini") {
        Ok(Some(k)) => k,
        Ok(None) => {
            eprintln!("buddy: no Gemini key is stored. Add one with: buddy key set gemini");
            return ExitCode::FAILURE;
        }
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
    };
    let rt = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::FAILURE;
        }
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
