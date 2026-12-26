//! The real brains (PLAN.md, M4: two free candidates, chosen by numbers).
//! Both get the same instructions, tools and step text; each step is one
//! self-contained request.

use std::path::PathBuf;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};

use crate::BoxFut;
use crate::action;
use crate::brain::{
    Brain, BrainError, CHECK_SYSTEM, CheckRequest, SYSTEM, StepAnswer, StepRequest, Thought,
    Verdict, read_verdict, verdict_tool,
};

/// A Live model as the brain: a fresh connection per step (so its context
/// never grows), the screenshot and text sent as one turn (a video frame was
/// measured to be ignored), closed the moment the tool call arrives.
#[derive(Debug, Clone)]
pub struct LiveBrain {
    pub model: String,
    pub key: String,
    pub usage_file: PathBuf,
}

/// A Live step's tokens before its prompt, measured (live_cost test, after
/// the tools were compacted): Live's own, Buddy's instructions and tools.
const LIVE_FIXED_TOKENS: u64 = 5_700;
/// A window image sent in the turn, measured on Calculator.
const LIVE_IMAGE_TOKENS: u64 = 2_200;

impl Brain for LiveBrain {
    fn name(&self) -> String {
        format!("live:{}", self.model)
    }

    fn step<'a>(&'a self, req: &'a StepRequest) -> BoxFut<'a, Result<StepAnswer, BrainError>> {
        Box::pin(async move {
            self.ask(
                SYSTEM,
                action::declarations(),
                &req.prompt(),
                req.image.as_deref(),
            )
            .await
        })
    }

    fn check<'a>(&'a self, req: &'a CheckRequest) -> BoxFut<'a, Result<Verdict, BrainError>> {
        Box::pin(async move {
            self.ask(
                CHECK_SYSTEM,
                vec![verdict_tool()],
                &req.prompt(),
                req.image.as_deref(),
            )
            .await
            .map(read_verdict)
        })
    }

    fn think<'a>(&'a self, t: &'a Thought) -> BoxFut<'a, Result<StepAnswer, BrainError>> {
        Box::pin(async move {
            self.ask(&t.system, t.tools.clone(), &t.text, t.image.as_deref())
                .await
        })
    }
}

impl LiveBrain {
    async fn ask(
        &self,
        system: &str,
        tools: Vec<Value>,
        text: &str,
        image: Option<&[u8]>,
    ) -> Result<StepAnswer, BrainError> {
        {
            let image = image.map(|p| ("image/png", p));
            let r = buddy_voice::probe_brain_step(
                &self.model,
                &self.key,
                &self.usage_file,
                system,
                action::upper_case_types(tools),
                text,
                image,
                "AUDIO",
                true,
                true,
            )
            .await;
            match r {
                Ok(s) => {
                    let n = |k: &str| {
                        s.usage
                            .as_ref()
                            .and_then(|u| u.get(k))
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                    };
                    // Live's usage report comes after the call, and now and
                    // then not within the grace: then the step is counted by
                    // an estimate from what was measured (live_cost test),
                    // so the token limit still holds.
                    let estimated = s.usage.is_none();
                    let (tokens_in, tokens_out) = if estimated {
                        tracing::warn!(target: "buddy::task", "no usage report from Live; tokens estimated");
                        (
                            LIVE_FIXED_TOKENS
                                + (text.len() as u64).div_ceil(4)
                                + if image.is_some() {
                                    LIVE_IMAGE_TOKENS
                                } else {
                                    0
                                },
                            (s.said.len() as u64).div_ceil(4) + 60,
                        )
                    } else {
                        (
                            n("promptTokenCount"),
                            n("responseTokenCount") + n("thoughtsTokenCount"),
                        )
                    };
                    Ok(StepAnswer {
                        call: s.calls.first().map(|c| (c.name.clone(), c.args.clone())),
                        said: s.said,
                        tokens_in,
                        tokens_out,
                        estimated,
                    })
                }
                Err(e) => Err(classify(&e.to_string())),
            }
        }
    }
}

/// A model through the Interactions API (stateless: store=false).
#[derive(Debug, Clone)]
pub struct InteractionsBrain {
    pub model: String,
    pub key: String,
    /// "low", "medium" or "high".
    pub thinking: String,
}

const INTERACTIONS: &str = "https://generativelanguage.googleapis.com/v1beta/interactions";

impl Brain for InteractionsBrain {
    fn name(&self) -> String {
        self.model.clone()
    }

    fn step<'a>(&'a self, req: &'a StepRequest) -> BoxFut<'a, Result<StepAnswer, BrainError>> {
        Box::pin(async move {
            self.ask(
                SYSTEM,
                action::declarations(),
                &req.prompt(),
                req.image.as_deref(),
            )
            .await
        })
    }

    fn check<'a>(&'a self, req: &'a CheckRequest) -> BoxFut<'a, Result<Verdict, BrainError>> {
        Box::pin(async move {
            self.ask(
                CHECK_SYSTEM,
                vec![verdict_tool()],
                &req.prompt(),
                req.image.as_deref(),
            )
            .await
            .map(read_verdict)
        })
    }

    fn think<'a>(&'a self, t: &'a Thought) -> BoxFut<'a, Result<StepAnswer, BrainError>> {
        Box::pin(async move {
            self.ask(&t.system, t.tools.clone(), &t.text, t.image.as_deref())
                .await
        })
    }
}

impl InteractionsBrain {
    async fn ask(
        &self,
        system: &str,
        tools: Vec<Value>,
        text: &str,
        image: Option<&[u8]>,
    ) -> Result<StepAnswer, BrainError> {
        {
            let mut input = vec![json!({"type": "text", "text": text})];
            if let Some(p) = image {
                input.push(json!({"type": "image", "mime_type": "image/png",
                    "data": base64::engine::general_purpose::STANDARD.encode(p)}));
            }
            let tools: Vec<Value> = tools
                .into_iter()
                .map(|mut t| {
                    t["type"] = json!("function");
                    t
                })
                .collect();
            let body = json!({
                "model": self.model,
                "store": false,
                "system_instruction": system,
                "input": input,
                "tools": tools,
                "generation_config": {"thinking_level": self.thinking},
            });
            let a = buddy_win::http::post_json(
                INTERACTIONS,
                &[("x-goog-api-key", &self.key)],
                body.to_string(),
                Duration::from_secs(45),
            )
            .await
            .map_err(|e| BrainError::Busy(e.to_string()))?;
            let v: Value = serde_json::from_str(&a.body).unwrap_or_default();
            if a.status != 200 {
                let msg = v
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .unwrap_or("no message")
                    .to_owned();
                return Err(match a.status {
                    429 => BrainError::Quota(msg),
                    500 | 502 | 503 | 504 => BrainError::Busy(msg),
                    s => BrainError::Failed(format!("HTTP {s}: {msg}")),
                });
            }
            parse_interaction(&v)
        }
    }
}

/// The tool call and usage out of an Interactions response.
pub fn parse_interaction(v: &Value) -> Result<StepAnswer, BrainError> {
    let steps = v
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| BrainError::Failed("the answer had no steps".into()))?;
    let call = steps
        .iter()
        .find(|s| s["type"] == "function_call")
        .map(|c| {
            (
                c["name"].as_str().unwrap_or_default().to_owned(),
                c["arguments"].clone(),
            )
        });
    let said = steps
        .iter()
        .filter(|s| s["type"] == "model_output")
        .flat_map(|s| s["content"].as_array().cloned().unwrap_or_default())
        .filter_map(|c| c["text"].as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join(" ");
    let u = |k: &str| {
        v.pointer(&format!("/usage/{k}"))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    Ok(StepAnswer {
        call,
        said,
        tokens_in: u("total_input_tokens"),
        tokens_out: u("total_output_tokens") + u("total_thought_tokens"),
        estimated: v.pointer("/usage").is_none(),
    })
}

/// A Live failure, sorted: worth retrying, out of quota, or broken.
fn classify(e: &str) -> BrainError {
    let l = e.to_lowercase();
    if l.contains("quota") || l.contains("resource_exhausted") || l.contains("429") {
        BrainError::Quota(e.to_owned())
    } else if l.contains("unavailable")
        || l.contains("overloaded")
        || l.contains("high demand")
        || l.contains("timeout")
        || l.contains("no answer")
        || l.contains("1011")
        || l.contains("1013")
        || l.contains("could not connect")
    {
        BrainError::Busy(e.to_owned())
    } else {
        BrainError::Failed(e.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_call_and_usage_from_an_interaction() {
        let v = json!({"steps": [
            {"type": "thought", "signature": "x"},
            {"type": "function_call", "id": "1", "name": "act", "arguments": {"control": 44, "verb": "select"}}
        ], "usage": {"total_input_tokens": 3747, "total_output_tokens": 35, "total_thought_tokens": 5}});
        let a = parse_interaction(&v).unwrap();
        assert_eq!(a.call.unwrap().1["control"], 44);
        assert_eq!((a.tokens_in, a.tokens_out), (3747, 40));
    }

    #[test]
    fn live_failures_are_sorted() {
        assert!(matches!(
            classify("Gemini closed the connection (code 1011): quota exceeded"),
            BrainError::Quota(_)
        ));
        assert!(matches!(
            classify("no answer from Gemini within 30s (answering)"),
            BrainError::Busy(_)
        ));
        assert!(matches!(
            classify("Gemini closed the connection (code 1007): invalid argument"),
            BrainError::Failed(_)
        ));
    }
}
