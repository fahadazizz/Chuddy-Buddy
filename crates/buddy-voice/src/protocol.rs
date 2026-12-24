//! Gemini Live messages, as Google's Live API reference defines them
//! (aistudio.google.com/api-reference/live, read 2026-12-23). Every message
//! Buddy sends is typed; every server message Buddy reads is typed, and
//! unknown fields are ignored, so additions on Google's side don't break the
//! link.

use base64::Engine;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const ENDPOINT: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// Microphone audio as Gemini takes it.
pub const INPUT_AUDIO: &str = "audio/pcm;rate=16000";

// ------------------------------------------------------------ client → server

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ClientMessage {
    /// The first message of every connection, and only the first.
    Setup(Setup),
    RealtimeInput(RealtimeInput),
    /// Turns appended to the conversation in order (history, context).
    ClientContent(ClientContent),
    ToolResponse(ToolResponse),
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClientContent {
    pub turns: Vec<Content>,
    /// True: Gemini answers now; false: it waits for more.
    pub turn_complete: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryConfig {
    /// After setup, Gemini takes `clientContent` as history (no answer)
    /// until one has `turnComplete`; realtime input only after that.
    pub initial_history_in_client_content: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Setup {
    /// `models/{model}`.
    pub model: String,
    pub generation_config: GenerationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_instruction: Option<Content>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime_input_config: Option<RealtimeInputConfig>,
    /// Always sent, so the server keeps sending handles to resume with.
    pub session_resumption: SessionResumption,
    /// Always on: without it an audio session ends after 15 minutes.
    pub context_window_compression: ContextWindowCompression,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_config: Option<HistoryConfig>,
    pub input_audio_transcription: TranscriptionConfig,
    pub output_audio_transcription: TranscriptionConfig,
}

/// How a side of the conversation is transcribed.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscriptionConfig {
    /// The languages in the audio (BCP-47). Empty: Google guesses, and
    /// guessed wrong (measured: an English answer written in Hindi script).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub language_codes: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    pub response_modalities: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speech_config: Option<SpeechConfig>,
}

impl Default for GenerationConfig {
    fn default() -> Self {
        Self {
            response_modalities: vec!["AUDIO".into()],
            speech_config: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeechConfig {
    /// The locale the voice speaks in (BCP-47), e.g. "en-US".
    pub language_code: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeInputConfig {
    /// Off for push-to-talk: Buddy marks speech with activityStart/End.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub automatic_activity_detection: Option<ActivityDetection>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityDetection {
    pub disabled: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionResumption {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextWindowCompression {
    pub sliding_window: Empty,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq)]
pub struct Empty {}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeInput {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<Blob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_start: Option<Empty>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity_end: Option<Empty>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResponse {
    pub function_responses: Vec<FunctionResponse>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FunctionResponse {
    pub id: String,
    pub name: String,
    pub response: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scheduling: Option<Scheduling>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Scheduling {
    Interrupt,
    WhenIdle,
    Silent,
}

impl ClientMessage {
    pub fn text(t: impl Into<String>) -> Self {
        Self::RealtimeInput(RealtimeInput {
            text: Some(t.into()),
            ..Default::default()
        })
    }

    /// 16 kHz 16-bit mono PCM, little-endian.
    pub fn audio(pcm: &[u8]) -> Self {
        Self::RealtimeInput(RealtimeInput {
            audio: Some(Blob {
                mime_type: INPUT_AUDIO.into(),
                data: base64::engine::general_purpose::STANDARD.encode(pcm),
            }),
            ..Default::default()
        })
    }

    pub fn activity_start() -> Self {
        Self::RealtimeInput(RealtimeInput {
            activity_start: Some(Empty {}),
            ..Default::default()
        })
    }

    pub fn activity_end() -> Self {
        Self::RealtimeInput(RealtimeInput {
            activity_end: Some(Empty {}),
            ..Default::default()
        })
    }

    /// What the log may say about it: never audio, never the text itself.
    pub fn kind(&self) -> String {
        match self {
            Self::Setup(s) => format!(
                "setup {} (resume {})",
                s.model,
                s.session_resumption.handle.is_some()
            ),
            Self::RealtimeInput(r) => {
                if let Some(a) = &r.audio {
                    format!("audio {} bytes", decoded_len(&a.data))
                } else if let Some(t) = &r.text {
                    format!("text {} chars", t.chars().count())
                } else if r.activity_start.is_some() {
                    "activity start".into()
                } else if r.activity_end.is_some() {
                    "activity end".into()
                } else {
                    "realtime input".into()
                }
            }
            Self::ClientContent(c) => format!(
                "client content: {} turns, {} chars (turn complete {})",
                c.turns.len(),
                c.turns
                    .iter()
                    .flat_map(|t| &t.parts)
                    .filter_map(|p| p.text.as_ref())
                    .map(|t| t.chars().count())
                    .sum::<usize>(),
                c.turn_complete
            ),
            Self::ToolResponse(t) => format!("tool response x{}", t.function_responses.len()),
        }
    }
}

// ------------------------------------------------------------ both directions

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Content {
    /// "user" or "model" in conversation turns; none in instructions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default)]
    pub parts: Vec<Part>,
}

impl Content {
    pub fn text(t: impl Into<String>) -> Self {
        Self {
            role: None,
            parts: vec![Part {
                text: Some(t.into()),
                inline_data: None,
            }],
        }
    }

    /// A conversation turn: `role` is "user" or "model".
    pub fn turn(role: &str, t: impl Into<String>) -> Self {
        Self {
            role: Some(role.into()),
            ..Self::text(t)
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inline_data: Option<Blob>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    #[serde(default)]
    pub mime_type: String,
    /// Base64.
    #[serde(default)]
    pub data: String,
}

impl Blob {
    pub fn decode(&self) -> Option<Vec<u8>> {
        base64::engine::general_purpose::STANDARD
            .decode(&self.data)
            .ok()
    }
}

// ------------------------------------------------------------ server → client

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerMessage {
    pub setup_complete: Option<Value>,
    pub server_content: Option<ServerContent>,
    pub tool_call: Option<ToolCall>,
    pub tool_call_cancellation: Option<ToolCallCancellation>,
    pub go_away: Option<GoAway>,
    pub session_resumption_update: Option<ResumptionUpdate>,
    pub usage_metadata: Option<Usage>,
    /// Fields Buddy doesn't read: their names go to the trace log.
    #[serde(flatten)]
    pub other: serde_json::Map<String, Value>,
}

impl ServerMessage {
    /// What the message carries, for the log: kinds and sizes only, never
    /// words or audio.
    pub fn kind(&self) -> String {
        let mut k: Vec<String> = Vec::new();
        if self.setup_complete.is_some() {
            k.push("setup complete".into());
        }
        if let Some(c) = &self.server_content {
            if let Some(t) = &c.model_turn {
                let bytes: usize = t
                    .parts
                    .iter()
                    .filter_map(|p| p.inline_data.as_ref())
                    .map(|b| decoded_len(&b.data))
                    .sum();
                k.push(format!("audio {bytes} bytes"));
            }
            if c.output_transcription
                .as_ref()
                .is_some_and(|t| t.text.is_some())
            {
                k.push("words".into());
            }
            if c.input_transcription
                .as_ref()
                .is_some_and(|t| t.text.is_some())
            {
                k.push("heard".into());
            }
            if c.generation_complete {
                k.push("generation complete".into());
            }
            if c.interrupted {
                k.push("interrupted".into());
            }
            if c.turn_complete {
                k.push("turn complete".into());
            }
            if c.output_transcription
                .as_ref()
                .is_some_and(|t| t.text.is_none())
                || c.input_transcription
                    .as_ref()
                    .is_some_and(|t| t.text.is_none())
            {
                k.push("a transcription without text".into());
            }
            for name in c.other.keys() {
                k.push(format!("content.{name}"));
            }
        }
        for name in self.other.keys() {
            k.push(format!("unread {name}"));
        }
        if let Some(t) = &self.tool_call {
            k.push(format!("tool call x{}", t.function_calls.len()));
        }
        if self.tool_call_cancellation.is_some() {
            k.push("tool cancellation".into());
        }
        if self.go_away.is_some() {
            k.push("go away".into());
        }
        if let Some(u) = &self.session_resumption_update {
            k.push(format!(
                "resumption update (resumable {}, handle {})",
                u.resumable,
                u.new_handle.as_ref().is_some_and(|h| !h.is_empty())
            ));
        }
        if self.usage_metadata.is_some() {
            k.push("usage".into());
        }
        if k.is_empty() {
            "empty".into()
        } else {
            k.join(" + ")
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerContent {
    pub model_turn: Option<Content>,
    #[serde(default)]
    pub turn_complete: bool,
    #[serde(default)]
    pub generation_complete: bool,
    #[serde(default)]
    pub interrupted: bool,
    pub output_transcription: Option<Transcription>,
    pub input_transcription: Option<Transcription>,
    /// Fields Buddy doesn't read: their names go to the trace log.
    #[serde(flatten)]
    pub other: serde_json::Map<String, Value>,
}

#[derive(Debug, Default, Deserialize)]
pub struct Transcription {
    pub text: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    #[serde(default)]
    pub function_calls: Vec<FunctionCall>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
pub struct FunctionCall {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub args: Value,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ToolCallCancellation {
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoAway {
    /// A protobuf duration such as "50s" or "0.5s".
    pub time_left: Option<String>,
}

impl GoAway {
    pub fn time_left(&self) -> Option<std::time::Duration> {
        let t = self.time_left.as_deref()?.trim().strip_suffix('s')?;
        t.parse::<f64>()
            .ok()
            .filter(|s| s.is_finite() && *s >= 0.0)
            .map(std::time::Duration::from_secs_f64)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResumptionUpdate {
    pub new_handle: Option<String>,
    #[serde(default)]
    pub resumable: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub prompt_token_count: Option<u64>,
    pub response_token_count: Option<u64>,
    pub total_token_count: Option<u64>,
}

/// Bytes a base64 string decodes to (audio length without decoding it).
pub fn decoded_len(b64: &str) -> usize {
    let b = b64.trim_end();
    let pad = b.bytes().rev().take_while(|&c| c == b'=').count();
    (b.len() / 4 * 3).saturating_sub(pad)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json(m: &ClientMessage) -> Value {
        serde_json::to_value(m).unwrap()
    }

    #[test]
    fn client_messages_have_the_documented_shape() {
        let s = json(&ClientMessage::Setup(Setup {
            model: "models/gemini-4-live".into(),
            session_resumption: SessionResumption {
                handle: Some("h1".into()),
            },
            ..Default::default()
        }));
        assert_eq!(s["setup"]["model"], "models/gemini-4-live");
        assert_eq!(
            s["setup"]["generationConfig"]["responseModalities"][0],
            "AUDIO"
        );
        assert_eq!(s["setup"]["sessionResumption"]["handle"], "h1");
        assert!(s["setup"]["contextWindowCompression"]["slidingWindow"].is_object());
        assert!(s["setup"]["outputAudioTranscription"].is_object());
        assert!(s["setup"].get("tools").is_none());
        // Nothing pinned: Gemini picks (the probes leave it so).
        assert!(s["setup"]["generationConfig"].get("speechConfig").is_none());
        assert!(
            s["setup"]["inputAudioTranscription"]
                .get("languageCodes")
                .is_none()
        );

        assert_eq!(
            json(&ClientMessage::text("hi"))["realtimeInput"]["text"],
            "hi"
        );
        let a = json(&ClientMessage::audio(&[1, 2, 3]));
        assert_eq!(a["realtimeInput"]["audio"]["mimeType"], INPUT_AUDIO);
        assert_eq!(a["realtimeInput"]["audio"]["data"], "AQID");
        assert!(
            json(&ClientMessage::activity_start())["realtimeInput"]["activityStart"].is_object()
        );
        let r = json(&ClientMessage::ToolResponse(ToolResponse {
            function_responses: vec![FunctionResponse {
                id: "1".into(),
                name: "get_time".into(),
                response: serde_json::json!({"time": "10:00"}),
                scheduling: Some(Scheduling::WhenIdle),
            }],
        }));
        assert_eq!(
            r["toolResponse"]["functionResponses"][0]["scheduling"],
            "WHEN_IDLE"
        );
    }

    #[test]
    fn logged_kinds_never_carry_content() {
        assert_eq!(
            ClientMessage::text("my secret plan").kind(),
            "text 14 chars"
        );
        assert_eq!(ClientMessage::audio(&[0; 320]).kind(), "audio 320 bytes");
    }

    #[test]
    fn server_messages_parse_and_unknown_fields_are_ignored() {
        let m: ServerMessage =
            serde_json::from_str(r#"{"setupComplete":{},"somethingNew":1}"#).unwrap();
        assert!(m.setup_complete.is_some());
        let m: ServerMessage = serde_json::from_str(
            r#"{"serverContent":{"modelTurn":{"parts":[{"inlineData":{"mimeType":"audio/pcm;rate=24000","data":"AAAA"}}]},"outputTranscription":{"text":"ready"}}}"#,
        )
        .unwrap();
        let c = m.server_content.unwrap();
        let blob = c.model_turn.unwrap().parts.remove(0).inline_data.unwrap();
        assert_eq!(blob.decode().unwrap(), vec![0, 0, 0]);
        assert_eq!(
            c.output_transcription.unwrap().text.as_deref(),
            Some("ready")
        );
        let m: ServerMessage = serde_json::from_str(
            r#"{"toolCall":{"functionCalls":[{"id":"7","name":"stop","args":{}}]},"goAway":{"timeLeft":"50s"},"sessionResumptionUpdate":{"newHandle":"h2","resumable":true}}"#,
        )
        .unwrap();
        assert_eq!(m.tool_call.unwrap().function_calls[0].name, "stop");
        assert_eq!(
            m.go_away.unwrap().time_left(),
            Some(std::time::Duration::from_secs(50))
        );
        let u = m.session_resumption_update.unwrap();
        assert_eq!((u.new_handle.as_deref(), u.resumable), (Some("h2"), true));
    }

    #[test]
    fn base64_lengths() {
        assert_eq!(decoded_len(""), 0);
        assert_eq!(decoded_len("AA=="), 1);
        assert_eq!(decoded_len("AAA="), 2);
        assert_eq!(decoded_len("AAAAAAAA"), 6);
    }
}
