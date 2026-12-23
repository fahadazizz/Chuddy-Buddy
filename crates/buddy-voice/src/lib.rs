//! Buddy's voice: the Gemini Live link. M3 step 1 is the probe: connect, set
//! up, ask for one short spoken reply, and measure each stage.
//!
//! The API key travels only in the connection URL (the documented way), so
//! that URL is never logged and the key is scrubbed from every error.

pub mod protocol;
pub mod session;
pub mod usage;

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use protocol::{ClientMessage, ServerMessage};
pub use session::{Event, Mode, Session, SessionConfig};

const CONNECT_WITHIN: Duration = Duration::from_secs(15);
const SETUP_WITHIN: Duration = Duration::from_secs(15);
const REPLY_WITHIN: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum VoiceError {
    #[error("could not connect to Gemini Live: {0}")]
    Connect(String),
    #[error("Gemini closed the connection (code {code}): {reason}")]
    Closed { code: u16, reason: String },
    #[error("no answer from Gemini within {0:?} ({1})")]
    Timeout(Duration, &'static str),
    #[error("unexpected message from Gemini: {0}")]
    Protocol(String),
}

/// What one probe measured.
#[derive(Debug)]
pub struct ProbeReport {
    pub model: String,
    /// TLS and WebSocket handshake.
    pub connect: Duration,
    /// From sending setup to `setupComplete`.
    pub setup: Duration,
    /// From sending the text to the first audio chunk.
    pub first_audio: Option<Duration>,
    /// From sending the text to `turnComplete`.
    pub turn: Duration,
    /// Seconds of 24 kHz 16-bit mono audio received.
    pub audio_seconds: f64,
    /// The audio itself, as Gemini sent it (little-endian 16-bit PCM).
    pub audio: Vec<u8>,
    /// Its MIME type as Gemini labelled it, e.g. "audio/pcm;rate=24000".
    pub audio_mime: String,
    /// What the model said, from its own transcription.
    pub said: String,
    pub total_tokens: Option<u64>,
    /// Connections counted today for this model, this one included.
    pub requests_today: u32,
}

/// Replaces the key wherever it appears, so no message can leak it.
pub fn redact(text: &str, key: &str) -> String {
    if key.is_empty() {
        text.to_owned()
    } else {
        text.replace(key, "***")
    }
}

/// Connects, sets up `model`, asks for a one-word spoken reply, and reports
/// timings. Counts the connection in `usage_file`.
pub async fn probe(model: &str, key: &str, usage_file: &Path) -> Result<ProbeReport, VoiceError> {
    let url = format!("{}?key={key}", protocol::ENDPOINT);
    let t0 = Instant::now();
    let (mut ws, _) = tokio::time::timeout(CONNECT_WITHIN, tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| VoiceError::Timeout(CONNECT_WITHIN, "connecting"))?
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    let connect = t0.elapsed();
    let requests_today = usage::count_request(usage_file, model).unwrap_or_else(|e| {
        tracing::warn!("could not record today's request count: {e}");
        usage::requests_today(usage_file, model)
    });
    tracing::info!(model, connect_ms = connect.as_millis(), "connected");

    let send = |m: ClientMessage| {
        Message::text(serde_json::to_string(&m).expect("client messages serialize"))
    };
    let mut cfg = SessionConfig::new(model, "", Mode::Always);
    cfg.push_to_talk = false;
    let t1 = Instant::now();
    ws.send(send(cfg.setup(None)))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    loop {
        let m = next(&mut ws, SETUP_WITHIN, "setting up", key).await?;
        if m.setup_complete.is_some() {
            break;
        }
    }
    let setup = t1.elapsed();

    let t2 = Instant::now();
    ws.send(send(ClientMessage::text(
        "Reply with exactly one word: ready.",
    )))
    .await
    .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    let mut first_audio = None;
    let mut audio = Vec::new();
    let mut audio_mime = String::new();
    let mut said = String::new();
    let mut total_tokens = None;
    loop {
        let m = next(&mut ws, REPLY_WITHIN, "answering", key).await?;
        if let Some(u) = &m.usage_metadata {
            total_tokens = u.total_token_count.or(total_tokens);
        }
        let Some(c) = m.server_content else { continue };
        if let Some(t) = c.output_transcription.and_then(|t| t.text) {
            said.push_str(&t);
        }
        for p in c.model_turn.map(|t| t.parts).unwrap_or_default() {
            if let Some(b) = p.inline_data {
                first_audio.get_or_insert_with(|| t2.elapsed());
                if audio_mime.is_empty() {
                    audio_mime.clone_from(&b.mime_type);
                }
                audio.extend(
                    b.decode()
                        .ok_or_else(|| VoiceError::Protocol("audio that is not base64".into()))?,
                );
            }
        }
        if c.turn_complete {
            break;
        }
    }
    let turn = t2.elapsed();
    let _ = ws.close(None).await;
    Ok(ProbeReport {
        model: model.to_owned(),
        connect,
        setup,
        first_audio,
        turn,
        audio_seconds: audio.len() as f64 / 48_000.0,
        audio,
        audio_mime,
        said: said.trim().to_owned(),
        total_tokens,
        requests_today,
    })
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// The next JSON message (Gemini sends them as text or binary frames).
async fn next(
    ws: &mut Socket,
    within: Duration,
    doing: &'static str,
    key: &str,
) -> Result<ServerMessage, VoiceError> {
    loop {
        let frame = tokio::time::timeout(within, ws.next())
            .await
            .map_err(|_| VoiceError::Timeout(within, doing))?;
        let bytes = match frame {
            None => {
                return Err(VoiceError::Closed {
                    code: 0,
                    reason: "the connection ended".into(),
                });
            }
            Some(Err(e)) => return Err(VoiceError::Connect(redact(&e.to_string(), key))),
            Some(Ok(Message::Text(t))) => t.as_bytes().to_vec(),
            Some(Ok(Message::Binary(b))) => b.to_vec(),
            Some(Ok(Message::Close(f))) => {
                return Err(match f {
                    Some(f) => VoiceError::Closed {
                        code: f.code.into(),
                        reason: redact(&f.reason, key),
                    },
                    None => VoiceError::Closed {
                        code: 0,
                        reason: "no reason given".into(),
                    },
                });
            }
            Some(Ok(_)) => continue, // ping/pong
        };
        return serde_json::from_slice(&bytes).map_err(|e| {
            VoiceError::Protocol(format!(
                "{e}: {}",
                redact(
                    &String::from_utf8_lossy(&bytes[..bytes.len().min(200)]),
                    key
                )
            ))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_is_scrubbed_from_any_text() {
        let url = format!("{}?key=AIzaSECRET123", protocol::ENDPOINT);
        let shown = redact(&format!("failed: {url}"), "AIzaSECRET123");
        assert!(!shown.contains("SECRET"));
        assert!(shown.ends_with("?key=***"));
        assert_eq!(redact("x", ""), "x");
    }
}
