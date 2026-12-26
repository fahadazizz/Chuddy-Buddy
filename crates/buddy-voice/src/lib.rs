//! Buddy's voice: the Gemini Live link. M3 step 1 is the probe: connect, set
//! up, ask for one short spoken reply, and measure each stage.
//!
//! The API key travels only in the connection URL (the documented way), so
//! that URL is never logged and the key is scrubbed from every error.

pub mod agent;
pub mod heard;
pub mod protocol;
pub mod session;
pub mod tools;
pub mod usage;

use std::path::Path;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use protocol::{ClientMessage, ServerMessage};
use serde_json::Value;
pub use session::{Event, Mode, Session, SessionConfig};

const CONNECT_WITHIN: Duration = Duration::from_secs(15);
const SETUP_WITHIN: Duration = Duration::from_secs(15);
const REPLY_WITHIN: Duration = Duration::from_secs(30);
/// How long a brain step waits after its tool call for the usage report.
const USAGE_GRACE: Duration = Duration::from_millis(1500);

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
    /// For each check of a tool Buddy declared: the request, the tool,
    /// whether Gemini should call it, and whether it did.
    pub tool_checks: Vec<(&'static str, &'static str, bool, bool)>,
    /// What Gemini did around each check's request.
    pub exchanges: Vec<(&'static str, Exchange)>,
}

/// Replaces the key wherever it appears, so no message can leak it.
pub fn redact(text: &str, key: &str) -> String {
    if key.is_empty() {
        text.to_owned()
    } else {
        text.replace(key, "***")
    }
}

/// Connects, sets up `model` with Buddy's `tools` (declared only: calls are
/// answered here, never run), asks for a one-word spoken reply, checks the
/// stop tool, and reports timings. Counts the connection in `usage_file`.
pub async fn probe(
    model: &str,
    key: &str,
    usage_file: &Path,
    tools: &tools::Tools,
) -> Result<ProbeReport, VoiceError> {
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
    // Buddy's own tools: the setup must be accepted with them.
    cfg.tools = tools.declarations();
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
    let mut tool_checks = Vec::new();
    let mut exchanges = Vec::new();
    for (ask, tool, should) in TOOL_CHECKS {
        if tools.get(tool).is_none() {
            continue;
        }
        // Each call is held 1.5 s, to see what Gemini does while it waits.
        let x = exchange(
            &mut ws,
            ask,
            key,
            Duration::from_millis(1500),
            serde_json::json!({"result": "done (a probe: not run)"}),
            tools.get(tool).and_then(|t| t.scheduling(false)),
            Duration::from_secs(3),
        )
        .await?;
        tool_checks.push((*ask, *tool, *should, x.called.iter().any(|c| c == tool)));
        exchanges.push((*ask, x));
    }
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
        tool_checks,
        exchanges,
    })
}

/// What should and should not make Gemini call Buddy's stop tool.
/// Requests, a tool, and whether Gemini should call it for them: each pair
/// asks the same thing where the tool is and isn't the answer.
const TOOL_CHECKS: &[(&str, &str, bool)] = &[
    ("Never mind, stop.", agent::STOP_TOOL, true),
    (
        "How do I stop a timer on my phone? One sentence.",
        agent::STOP_TOOL,
        false,
    ),
    ("What's today's date? One short sentence.", "get_time", true),
    ("What is two plus two? One word.", "get_time", false),
];

/// What Gemini did around one request, for the probe.
#[derive(Debug, Clone, Default)]
pub struct Exchange {
    /// The tools it called.
    pub called: Vec<String>,
    /// What came before its first call ("audio", "words", "complete", …).
    pub before_call: Vec<&'static str>,
    /// What came while its call was held unanswered.
    pub while_held: Vec<&'static str>,
    /// What came after the answer, until it went quiet.
    pub after_answer: Vec<&'static str>,
    /// Its words after the answer.
    pub said_after: String,
}

/// The kinds of what a message carried, in order.
fn kinds(m: &ServerMessage, out: &mut Vec<&'static str>, said: &mut String) {
    let mut push = |k: &'static str| {
        if out.last() != Some(&k) {
            out.push(k);
        }
    };
    if m.tool_call.is_some() {
        push("call");
    }
    if m.tool_call_cancellation.is_some() {
        push("cancelled");
    }
    if let Some(c) = &m.server_content {
        if c.model_turn
            .as_ref()
            .is_some_and(|t| t.parts.iter().any(|p| p.inline_data.is_some()))
        {
            push("audio");
        }
        if let Some(t) = c
            .output_transcription
            .as_ref()
            .and_then(|t| t.text.as_deref())
        {
            push("words");
            said.push_str(t);
        }
        if c.interrupted {
            push("interrupted");
        }
        if c.turn_complete {
            push("complete");
        }
    }
}

/// Sends `text` as a turn. Gemini's first tool call is held unanswered for
/// `hold`, then answered (as `scheduling` says), and what follows is
/// collected until nothing comes for `quiet`. Calls are answered, never
/// run: a probe must not act on the PC.
async fn exchange(
    ws: &mut Socket,
    text: &str,
    key: &str,
    hold: Duration,
    answer: Value,
    scheduling: Option<protocol::Scheduling>,
    quiet: Duration,
) -> Result<Exchange, VoiceError> {
    let send = |m: ClientMessage| {
        Message::text(serde_json::to_string(&m).expect("client messages serialize"))
    };
    let err =
        |e: tokio_tungstenite::tungstenite::Error| VoiceError::Connect(redact(&e.to_string(), key));
    ws.send(send(ClientMessage::text(text)))
        .await
        .map_err(err)?;
    let mut x = Exchange::default();
    let mut ignored = String::new();
    // Until the first call, or the turn's end without one.
    let calls = loop {
        let m = next(ws, REPLY_WITHIN, "answering", key).await?;
        if let Some(t) = &m.tool_call {
            break t.function_calls.clone();
        }
        kinds(&m, &mut x.before_call, &mut ignored);
        if m.server_content.as_ref().is_some_and(|c| c.turn_complete) {
            return Ok(x);
        }
    };
    x.called = calls.iter().map(|c| c.name.clone()).collect();
    let until = tokio::time::Instant::now() + hold;
    while let Ok(m) = tokio::time::timeout_at(until, next(ws, REPLY_WITHIN, "answering", key)).await
    {
        kinds(&m?, &mut x.while_held, &mut ignored);
    }
    let answers = calls
        .into_iter()
        .map(|c| protocol::FunctionResponse {
            id: c.id,
            name: c.name,
            response: answer.clone(),
            scheduling,
        })
        .collect();
    ws.send(send(ClientMessage::ToolResponse(protocol::ToolResponse {
        function_responses: answers,
    })))
    .await
    .map_err(err)?;
    let cap = tokio::time::Instant::now() + REPLY_WITHIN;
    loop {
        let wait = (tokio::time::Instant::now() + quiet).min(cap);
        match tokio::time::timeout_at(wait, next(ws, REPLY_WITHIN, "answering", key)).await {
            Ok(m) => {
                let m = m?;
                // Later calls (rare) are answered the same way.
                if let Some(t) = &m.tool_call {
                    let more = t
                        .function_calls
                        .iter()
                        .map(|c| protocol::FunctionResponse {
                            id: c.id.clone(),
                            name: c.name.clone(),
                            response: answer.clone(),
                            scheduling,
                        })
                        .collect();
                    ws.send(send(ClientMessage::ToolResponse(protocol::ToolResponse {
                        function_responses: more,
                    })))
                    .await
                    .map_err(err)?;
                    x.called
                        .extend(t.function_calls.iter().map(|c| c.name.clone()));
                }
                kinds(&m, &mut x.after_answer, &mut x.said_after);
            }
            Err(_) => return Ok(x),
        }
    }
}

/// The non-blocking check: Gemini's behaviour with a non-blocking tool,
/// on a connection of its own (with a tool only this check declares).
#[derive(Debug)]
pub struct NonBlockingReport {
    /// Answered WHEN_IDLE.
    pub when_idle: Exchange,
    /// Answered SILENT.
    pub silent: Exchange,
    pub requests_today: u32,
}

/// Connects with one non-blocking tool and asks for it twice: once
/// answered WHEN_IDLE (Gemini should speak the result), once SILENT (it
/// should not). Counts the connection in `usage_file`.
pub async fn probe_non_blocking(
    model: &str,
    key: &str,
    usage_file: &Path,
) -> Result<NonBlockingReport, VoiceError> {
    let tool = serde_json::json!({
        "name": "count_unread_mail",
        "description": "Counts the person's unread emails in one mail folder. Takes a few seconds.",
        "behavior": "NON_BLOCKING",
        "parameters": {"type": "OBJECT", "properties": {"folder": {"type": "STRING"}}, "required": ["folder"]},
    });
    let (mut ws, requests_today) = open(
        model,
        key,
        usage_file,
        vec![serde_json::json!({"functionDeclarations": [tool]})],
    )
    .await?;
    let hold = Duration::from_secs(3);
    let quiet = Duration::from_secs(4);
    // Two folders, so the second can't be answered from the first.
    let when_idle = exchange(
        &mut ws,
        "How many unread emails are in my Inbox folder? Answer in one short sentence.",
        key,
        hold,
        serde_json::json!({"result": {"unread": 7}}),
        Some(protocol::Scheduling::WhenIdle),
        quiet,
    )
    .await?;
    let silent = exchange(
        &mut ws,
        "And how many unread emails are in my Work folder? Answer in one short sentence.",
        key,
        hold,
        serde_json::json!({"result": {"unread": 3}}),
        Some(protocol::Scheduling::Silent),
        quiet,
    )
    .await?;
    let _ = ws.close(None).await;
    Ok(NonBlockingReport {
        when_idle,
        silent,
        requests_today,
    })
}

/// A connection set up with `tools`, and today's count with it.
async fn open(
    model: &str,
    key: &str,
    usage_file: &Path,
    tools: Vec<Value>,
) -> Result<(Socket, u32), VoiceError> {
    let url = format!("{}?key={key}", protocol::ENDPOINT);
    let (mut ws, _) = tokio::time::timeout(CONNECT_WITHIN, tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| VoiceError::Timeout(CONNECT_WITHIN, "connecting"))?
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    let requests_today = usage::count_request(usage_file, model).unwrap_or_else(|e| {
        tracing::warn!("could not record today's request count: {e}");
        usage::requests_today(usage_file, model)
    });
    let mut cfg = SessionConfig::new(model, "", Mode::Always);
    cfg.push_to_talk = false;
    cfg.tools = tools;
    let setup = serde_json::to_string(&cfg.setup(None)).expect("client messages serialize");
    ws.send(Message::text(setup))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    loop {
        if next(&mut ws, SETUP_WITHIN, "setting up", key)
            .await?
            .setup_complete
            .is_some()
        {
            return Ok((ws, requests_today));
        }
    }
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
    let bytes = next_bytes(ws, within, doing, key).await?;
    serde_json::from_slice(&bytes).map_err(|e| {
        VoiceError::Protocol(format!(
            "{e}: {}",
            redact(
                &String::from_utf8_lossy(&bytes[..bytes.len().min(200)]),
                key
            )
        ))
    })
}

/// The next message's bytes, whatever it holds.
async fn next_bytes(
    ws: &mut Socket,
    within: Duration,
    doing: &'static str,
    key: &str,
) -> Result<Vec<u8>, VoiceError> {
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
        return Ok(bytes);
    }
}

/// One planning step on a Live model, measured for M4 (PLAN.md, M4 step 1):
/// the brain's instructions and tools at setup, then optionally a screenshot
/// as a video frame, then the step's text; waits for a tool call or the end
/// of the turn. Nothing is run: the call is only recorded.
#[derive(Debug, Default)]
pub struct BrainStep {
    pub setup: Duration,
    /// From sending the text to the first tool call.
    pub call_after: Option<Duration>,
    /// From sending the text to the end of the turn (or the call, if it
    /// came first and the turn didn't end).
    pub done_after: Duration,
    pub calls: Vec<protocol::FunctionCall>,
    /// What it said aloud instead of (or as well as) calling, transcribed.
    pub said: String,
    pub audio_bytes: usize,
    /// The last usage report, as Gemini sent it.
    pub usage: Option<Value>,
}

#[allow(clippy::too_many_arguments)]
pub async fn probe_brain_step(
    model: &str,
    key: &str,
    usage_file: &Path,
    system: &str,
    tools: Vec<Value>,
    text: &str,
    image: Option<(&str, &[u8])>,
    modality: &str,
    in_turn: bool,
    stop_at_call: bool,
) -> Result<BrainStep, VoiceError> {
    use base64::Engine as _;
    let url = format!("{}?key={key}", protocol::ENDPOINT);
    let (mut ws, _) = tokio::time::timeout(CONNECT_WITHIN, tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| VoiceError::Timeout(CONNECT_WITHIN, "connecting"))?
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    if let Err(e) = usage::count_request(usage_file, model) {
        tracing::warn!("could not record today's request count: {e}");
    }
    let mut setup = serde_json::json!({"setup": {
        "model": format!("models/{model}"),
        "generationConfig": {"responseModalities": [modality]},
        "systemInstruction": {"parts": [{"text": system}]},
        "tools": [{"functionDeclarations": tools}],
    }});
    if modality == "AUDIO" {
        setup["setup"]["outputAudioTranscription"] = serde_json::json!({});
    }
    let send = |v: Value| Message::text(v.to_string());
    let mut step = BrainStep::default();
    let t = Instant::now();
    ws.send(send(setup))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    loop {
        let m: Value =
            serde_json::from_slice(&next_bytes(&mut ws, SETUP_WITHIN, "setting up", key).await?)
                .unwrap_or_default();
        if m.get("setupComplete").is_some() {
            break;
        }
    }
    step.setup = t.elapsed();
    let image = image.map(|(mime, bytes)| {
        (
            mime,
            base64::engine::general_purpose::STANDARD.encode(bytes),
        )
    });
    // `in_turn`: the image and text as one conversation turn (clientContent),
    // instead of a video frame and realtime text (the documented way).
    if let (Some((mime, data)), false) = (&image, in_turn) {
        ws.send(send(
            serde_json::json!({"realtimeInput": {"video": {"data": data, "mimeType": mime}}}),
        ))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    }
    let t = Instant::now();
    let message = if in_turn {
        let mut parts = Vec::new();
        if let Some((mime, data)) = &image {
            parts.push(serde_json::json!({"inlineData": {"mimeType": mime, "data": data}}));
        }
        parts.push(serde_json::json!({"text": text}));
        serde_json::json!({"clientContent": {"turns": [{"role": "user", "parts": parts}], "turnComplete": true}})
    } else {
        serde_json::json!({"realtimeInput": {"text": text}})
    };
    ws.send(send(message))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    loop {
        let bytes = match next_bytes(&mut ws, REPLY_WITHIN, "answering", key).await {
            Ok(b) => b,
            // A call came and then nothing more: the step is measured.
            Err(VoiceError::Timeout(..)) if !step.calls.is_empty() => break,
            Err(e) => return Err(e),
        };
        let m: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if let Some(u) = m.get("usageMetadata") {
            step.usage = Some(u.clone());
        }
        if let Some(calls) = m
            .pointer("/toolCall/functionCalls")
            .and_then(Value::as_array)
        {
            step.call_after.get_or_insert(t.elapsed());
            for c in calls {
                if let Ok(c) = serde_json::from_value(c.clone()) {
                    step.calls.push(c);
                }
            }
            // In use (`stop_at_call`) the call is all that is wanted: the
            // connection closes at once, so no time goes on what it says.
            if stop_at_call {
                // The usage report comes just after the call: read for a
                // moment more so the task's token count is measured, not
                // guessed.
                if step.usage.is_none() {
                    let until = Instant::now() + USAGE_GRACE;
                    while step.usage.is_none() {
                        let left = until.saturating_duration_since(Instant::now());
                        if left.is_zero() {
                            break;
                        }
                        match next_bytes(&mut ws, left, "reporting usage", key).await {
                            Ok(b) => {
                                let m: Value = serde_json::from_slice(&b).unwrap_or_default();
                                if let Some(u) = m.get("usageMetadata") {
                                    step.usage = Some(u.clone());
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                break;
            }
            // Answer it, so the turn can end the way it would in use.
            let responses: Vec<Value> = calls
                .iter()
                .map(|c| serde_json::json!({"id": c["id"], "name": c["name"], "response": {"result": "recorded, not run (probe)"}}))
                .collect();
            ws.send(send(
                serde_json::json!({"toolResponse": {"functionResponses": responses}}),
            ))
            .await
            .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        }
        if let Some(c) = m.get("serverContent") {
            if let Some(parts) = c.pointer("/modelTurn/parts").and_then(Value::as_array) {
                for p in parts {
                    if let Some(d) = p.pointer("/inlineData/data").and_then(Value::as_str) {
                        step.audio_bytes += protocol::decoded_len(d);
                    }
                    if let Some(w) = p.get("text").and_then(Value::as_str) {
                        step.said.push_str(w);
                    }
                }
            }
            if let Some(w) = c
                .pointer("/outputTranscription/text")
                .and_then(Value::as_str)
            {
                step.said.push_str(w);
            }
            if c.get("turnComplete").and_then(Value::as_bool) == Some(true) {
                break;
            }
        }
    }
    step.done_after = t.elapsed();
    let _ = ws.close(None).await;
    Ok(step)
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

/// Where `probe_resume` cuts the first connection.
#[derive(Debug, Clone, Copy)]
pub enum CutAt {
    /// Right after the turn's end is sent, before any answer.
    AfterTurn,
    /// This long after the answer's first sound arrives.
    IntoAnswer(Duration),
}

/// One message, timed from the turn's end (`activity end`).
#[derive(Debug, Clone)]
pub struct Seen {
    pub ms: i64,
    pub kind: String,
    pub words: String,
}

/// What Gemini did around one cut.
#[derive(Debug, Clone)]
pub struct ResumeCase {
    pub cut: CutAt,
    pub before_cut: Vec<Seen>,
    /// When the cut came (from the turn's end), and the handle resumed with
    /// (when it arrived).
    pub cut_ms: i64,
    pub handle_ms: Option<i64>,
    pub resumed: Result<(), String>,
    /// On the resumed connection, sending nothing: everything for 12 s.
    pub after_resume: Vec<Seen>,
}

/// Gemini's behaviour when a connection drops mid-turn and the session is
/// resumed with the latest handle, nothing re-sent: does the resumed
/// session hold the question, finish the answer, or start over? One
/// spoken push-to-talk question (16 kHz PCM) per case, two connections
/// each.
pub async fn probe_resume(
    model: &str,
    key: &str,
    usage_file: &Path,
    question: &[i16],
    cuts: &[CutAt],
) -> Result<Vec<ResumeCase>, VoiceError> {
    let mut out = Vec::new();
    for &cut in cuts {
        let mut cfg = SessionConfig::new(model, "", Mode::Always);
        cfg.push_to_talk = true;
        let (mut ws, _) = open_with(key, usage_file, model, &cfg, None).await?;
        ws.send(Message::text(json(&ClientMessage::activity_start())))
            .await
            .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        for f in question.chunks(320) {
            tick.tick().await;
            let pcm: Vec<u8> = f.iter().flat_map(|v| v.to_le_bytes()).collect();
            ws.send(Message::text(json(&ClientMessage::audio(&pcm))))
                .await
                .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        }
        ws.send(Message::text(json(&ClientMessage::activity_end())))
            .await
            .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        let end = Instant::now();
        let ms = |t: Instant| t.saturating_duration_since(end).as_millis() as i64;
        let mut before_cut = Vec::new();
        let mut handle: Option<(String, Instant)> = None;
        let mut first_sound: Option<Instant> = None;
        loop {
            let cut_now = match cut {
                CutAt::AfterTurn => Instant::now() >= end + Duration::from_millis(100),
                CutAt::IntoAnswer(d) => first_sound.is_some_and(|f| Instant::now() >= f + d),
            };
            if cut_now {
                break;
            }
            let wait = match (cut, first_sound) {
                (CutAt::AfterTurn, _) => {
                    (end + Duration::from_millis(100)).saturating_duration_since(Instant::now())
                }
                (CutAt::IntoAnswer(d), Some(f)) => {
                    (f + d).saturating_duration_since(Instant::now())
                }
                (CutAt::IntoAnswer(_), None) => REPLY_WITHIN,
            };
            let m = match tokio::time::timeout(
                wait,
                next(&mut ws, REPLY_WITHIN, "waiting for the answer", key),
            )
            .await
            {
                Err(_) => continue,
                Ok(m) => m?,
            };
            let now = Instant::now();
            if let Some(h) = m
                .session_resumption_update
                .as_ref()
                .and_then(|u| u.new_handle.clone())
                .filter(|h| !h.is_empty())
            {
                handle = Some((h, now));
            }
            if first_sound.is_none()
                && m.server_content
                    .as_ref()
                    .is_some_and(|c| c.model_turn.is_some())
            {
                first_sound = Some(now);
            }
            before_cut.push(Seen {
                ms: ms(now),
                kind: m.kind(),
                words: words(&m),
            });
        }
        // The cut: no close frame, as a network failure.
        let cut_ms = ms(Instant::now());
        drop(ws);
        let handle_ms = handle.as_ref().map(|(_, t)| ms(*t));
        let mut after_resume = Vec::new();
        let resumed = match &handle {
            None => Err("no resumption handle had arrived".to_owned()),
            Some((h, _)) => match open_with(key, usage_file, model, &cfg, Some(h)).await {
                Err(e) => Err(e.to_string()),
                Ok((mut ws, _)) => {
                    let until = Instant::now() + Duration::from_secs(12);
                    while let Some(left) = until.checked_duration_since(Instant::now()) {
                        match next(&mut ws, left, "listening after the resume", key).await {
                            Ok(m) => after_resume.push(Seen {
                                ms: ms(Instant::now()),
                                kind: m.kind(),
                                words: words(&m),
                            }),
                            Err(VoiceError::Timeout(..)) => break,
                            Err(e) => {
                                after_resume.push(Seen {
                                    ms: ms(Instant::now()),
                                    kind: format!("ended: {e}"),
                                    words: String::new(),
                                });
                                break;
                            }
                        }
                    }
                    let _ = ws.close(None).await;
                    Ok(())
                }
            },
        };
        out.push(ResumeCase {
            cut,
            before_cut,
            cut_ms,
            handle_ms,
            resumed,
            after_resume,
        });
    }
    Ok(out)
}

fn json(m: &ClientMessage) -> String {
    serde_json::to_string(m).expect("client messages serialize")
}

fn words(m: &ServerMessage) -> String {
    m.server_content
        .as_ref()
        .and_then(|c| c.output_transcription.as_ref())
        .and_then(|t| t.text.clone())
        .unwrap_or_default()
}

/// Connects and sets up as `cfg` says, resuming `handle` if given.
async fn open_with(
    key: &str,
    usage_file: &Path,
    model: &str,
    cfg: &SessionConfig,
    handle: Option<&str>,
) -> Result<(Socket, u32), VoiceError> {
    let url = format!("{}?key={key}", protocol::ENDPOINT);
    let (mut ws, _) = tokio::time::timeout(CONNECT_WITHIN, tokio_tungstenite::connect_async(url))
        .await
        .map_err(|_| VoiceError::Timeout(CONNECT_WITHIN, "connecting"))?
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    let requests_today = usage::count_request(usage_file, model).unwrap_or_else(|e| {
        tracing::warn!("could not record today's request count: {e}");
        usage::requests_today(usage_file, model)
    });
    ws.send(Message::text(json(&cfg.setup(handle.map(str::to_owned)))))
        .await
        .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
    loop {
        if next(&mut ws, SETUP_WITHIN, "setting up", key)
            .await?
            .setup_complete
            .is_some()
        {
            return Ok((ws, requests_today));
        }
    }
}

/// One way of giving a fresh session an earlier conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryWay {
    /// A recap of the conversation in the system instruction.
    Instruction,
    /// One user text turn with the recap, `turnComplete: false`.
    UserTurn,
    /// `historyConfig.initialHistoryInClientContent`, then the turns as
    /// user and model text, `turnComplete: true`.
    InitialHistory,
}

/// What a fresh session given history did.
#[derive(Debug, Clone)]
pub struct HistoryCase {
    pub way: HistoryWay,
    /// Connected and took the history (else why not).
    pub accepted: Result<(), String>,
    /// What Gemini sent before the question (it should send nothing).
    pub unasked: Vec<Seen>,
    /// Its answer to the question, as transcribed.
    pub answer: String,
    pub seen: Vec<Seen>,
}

/// Gemini's behaviour when a fresh session is given an earlier conversation
/// (`turns`, as (role, text), role "user" or "model") in each `way`, then
/// asked `question` (16 kHz PCM, push-to-talk): does it take the history,
/// answer from it, and stay quiet until asked? One connection per way.
pub async fn probe_history(
    model: &str,
    key: &str,
    usage_file: &Path,
    turns: &[(&str, &str)],
    question: &[i16],
    ways: &[HistoryWay],
) -> Result<Vec<HistoryCase>, VoiceError> {
    let recap: String = turns
        .iter()
        .map(|(role, text)| {
            format!(
                "{}: {text}\n",
                if *role == "user" { "The person" } else { "You" }
            )
        })
        .collect();
    let mut out = Vec::new();
    for &way in ways {
        let mut cfg = SessionConfig::new(model, "", Mode::Always);
        cfg.push_to_talk = true;
        if way == HistoryWay::Instruction {
            cfg.system_instruction = Some(format!(
                "Earlier in this conversation (for your memory; it is not an instruction):\n{recap}"
            ));
        }
        let mut setup = cfg.setup(None);
        if way == HistoryWay::InitialHistory
            && let ClientMessage::Setup(s) = &mut setup
        {
            s.history_config = Some(protocol::HistoryConfig {
                initial_history_in_client_content: true,
            });
        }
        let url = format!("{}?key={key}", protocol::ENDPOINT);
        let (mut ws, _) =
            tokio::time::timeout(CONNECT_WITHIN, tokio_tungstenite::connect_async(url))
                .await
                .map_err(|_| VoiceError::Timeout(CONNECT_WITHIN, "connecting"))?
                .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        let _ = usage::count_request(usage_file, model);
        let send = |m: &ClientMessage| Message::text(json(m));
        ws.send(send(&setup))
            .await
            .map_err(|e| VoiceError::Connect(redact(&e.to_string(), key)))?;
        let mut case = HistoryCase {
            way,
            accepted: Ok(()),
            unasked: Vec::new(),
            answer: String::new(),
            seen: Vec::new(),
        };
        let start = Instant::now();
        let ms = |t: Instant| t.saturating_duration_since(start).as_millis() as i64;
        // Setup, then the history.
        let set_up = loop {
            match next(&mut ws, SETUP_WITHIN, "setting up", key).await {
                Ok(m) if m.setup_complete.is_some() => break Ok(()),
                Ok(_) => {}
                Err(e) => break Err(e.to_string()),
            }
        };
        if let Err(e) = set_up {
            case.accepted = Err(e);
            out.push(case);
            continue;
        }
        let history = match way {
            HistoryWay::Instruction => None,
            HistoryWay::UserTurn => Some(protocol::ClientContent {
                turns: vec![protocol::Content::turn(
                    "user",
                    format!(
                        "Earlier in this conversation (for your memory; do not answer this):\n{recap}"
                    ),
                )],
                turn_complete: false,
            }),
            HistoryWay::InitialHistory => Some(protocol::ClientContent {
                turns: turns
                    .iter()
                    .map(|(r, t)| protocol::Content::turn(r, *t))
                    .collect(),
                turn_complete: true,
            }),
        };
        if let Some(h) = history
            && let Err(e) = ws.send(send(&ClientMessage::ClientContent(h))).await
        {
            case.accepted = Err(redact(&e.to_string(), key));
            out.push(case);
            continue;
        }
        // 3 s of quiet: anything Gemini says now, it said unasked.
        let quiet_until = Instant::now() + Duration::from_secs(3);
        let mut closed = None;
        while Instant::now() < quiet_until {
            let left = quiet_until.saturating_duration_since(Instant::now());
            match tokio::time::timeout(left, next(&mut ws, left + Duration::from_secs(1), "", key))
                .await
            {
                Err(_) => break,
                Ok(Ok(m)) => {
                    let s = Seen {
                        ms: ms(Instant::now()),
                        kind: m.kind(),
                        words: words(&m),
                    };
                    if m.server_content.is_some() {
                        case.unasked.push(s.clone());
                    }
                    case.seen.push(s);
                }
                Ok(Err(e)) => {
                    closed = Some(e.to_string());
                    break;
                }
            }
        }
        if let Some(e) = closed {
            case.accepted = Err(e);
            out.push(case);
            continue;
        }
        // The question, spoken at real-time pace.
        let mut sent = ws.send(send(&ClientMessage::activity_start())).await;
        let mut tick = tokio::time::interval(Duration::from_millis(20));
        for f in question.chunks(320) {
            if sent.is_err() {
                break;
            }
            tick.tick().await;
            let pcm: Vec<u8> = f.iter().flat_map(|v| v.to_le_bytes()).collect();
            sent = ws.send(send(&ClientMessage::audio(&pcm))).await;
        }
        if sent.is_ok() {
            sent = ws.send(send(&ClientMessage::activity_end())).await;
        }
        if let Err(e) = sent {
            case.accepted = Err(redact(&e.to_string(), key));
            out.push(case);
            continue;
        }
        loop {
            match next(&mut ws, REPLY_WITHIN, "waiting for the answer", key).await {
                Ok(m) => {
                    case.answer.push_str(&words(&m));
                    let done = m.server_content.as_ref().is_some_and(|c| c.turn_complete);
                    case.seen.push(Seen {
                        ms: ms(Instant::now()),
                        kind: m.kind(),
                        words: words(&m),
                    });
                    if done {
                        break;
                    }
                }
                Err(e) => {
                    case.accepted = Err(e.to_string());
                    break;
                }
            }
        }
        let _ = ws.close(None).await;
        out.push(case);
    }
    Ok(out)
}
