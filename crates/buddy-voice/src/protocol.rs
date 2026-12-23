//! Gemini Live messages, as Google's Live API reference defines them
//! (aistudio.google.com/api-reference/live, read 2026-12-23). Only the fields
//! Buddy uses are typed; unknown fields are ignored, so additions on Google's
//! side don't break the link.

use serde::Deserialize;
use serde_json::{Value, json};

pub const ENDPOINT: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";

/// The first message of every session (and only the first).
pub fn setup(model: &str) -> Value {
    json!({
        "setup": {
            "model": format!("models/{model}"),
            "generationConfig": { "responseModalities": ["AUDIO"] },
            "outputAudioTranscription": {}
        }
    })
}

/// A typed message from the person, as the docs send text.
pub fn text(t: &str) -> Value {
    json!({ "realtimeInput": { "text": t } })
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerMessage {
    pub setup_complete: Option<Value>,
    pub server_content: Option<ServerContent>,
    pub go_away: Option<GoAway>,
    pub usage_metadata: Option<Usage>,
    pub tool_call: Option<Value>,
    pub tool_call_cancellation: Option<Value>,
    pub session_resumption_update: Option<Value>,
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
}

#[derive(Debug, Default, Deserialize)]
pub struct Content {
    #[serde(default)]
    pub parts: Vec<Part>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Part {
    pub inline_data: Option<Blob>,
    pub text: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Blob {
    #[serde(default)]
    pub mime_type: String,
    /// Base64.
    #[serde(default)]
    pub data: String,
}

#[derive(Debug, Default, Deserialize)]
pub struct Transcription {
    pub text: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GoAway {
    pub time_left: Option<String>,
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

    #[test]
    fn setup_and_text_have_the_documented_shape() {
        let s = setup("gemini-4-live");
        assert_eq!(s["setup"]["model"], "models/gemini-4-live");
        assert_eq!(
            s["setup"]["generationConfig"]["responseModalities"][0],
            "AUDIO"
        );
        assert_eq!(text("hi")["realtimeInput"]["text"], "hi");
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
        assert_eq!(blob.mime_type, "audio/pcm;rate=24000");
        assert_eq!(decoded_len(&blob.data), 3);
        assert_eq!(
            c.output_transcription.unwrap().text.as_deref(),
            Some("ready")
        );
        let m: ServerMessage = serde_json::from_str(
            r#"{"serverContent":{"turnComplete":true},"usageMetadata":{"totalTokenCount":42}}"#,
        )
        .unwrap();
        assert!(m.server_content.unwrap().turn_complete);
        assert_eq!(m.usage_metadata.unwrap().total_token_count, Some(42));
    }

    #[test]
    fn base64_lengths() {
        assert_eq!(decoded_len(""), 0);
        assert_eq!(decoded_len("AA=="), 1);
        assert_eq!(decoded_len("AAA="), 2);
        assert_eq!(decoded_len("AAAAAAAA"), 6);
    }
}
