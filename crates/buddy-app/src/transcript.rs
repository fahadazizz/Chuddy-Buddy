//! What was said and done, as JSON lines: one file per local day under
//! Buddy's local data folder. Local only; `[voice] transcripts = false`
//! turns it off. Written on a thread of its own, so a slow disk never holds
//! up the voice.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use buddy_core::clock::LocalTime;
use buddy_voice::agent::{ToolRecord, TurnRecord};
use serde_json::{Value, json};

/// The transcript writer. Lines are written in the order given; dropping it
/// writes what is queued, then ends.
pub struct Transcript {
    tx: Option<mpsc::Sender<(LocalTime, Value)>>,
    thread: Option<JoinHandle<()>>,
}

impl Transcript {
    /// Writes into `dir` (created if missing).
    pub fn start(dir: PathBuf) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dir)?;
        let (tx, rx) = mpsc::channel::<(LocalTime, Value)>();
        let thread = std::thread::Builder::new()
            .name("buddy-transcript".into())
            .spawn(move || {
                let mut failed = false;
                for (at, line) in rx {
                    if let Err(e) = append(&dir, at, &line)
                        && !failed
                    {
                        // Said once, not once per line.
                        failed = true;
                        tracing::error!("can't write the transcript in {}: {e}", dir.display());
                    }
                }
            })?;
        Ok(Self {
            tx: Some(tx),
            thread: Some(thread),
        })
    }

    fn line(&self, at: LocalTime, mut line: Value) {
        line["time"] = json!(at.rfc3339());
        if let Some(tx) = &self.tx {
            let _ = tx.send((at, line));
        }
    }

    /// Both sides of a turn: what the person said (if Gemini heard words)
    /// and what Buddy said, with how the turn ended and its measurements.
    pub fn turn(&self, now: LocalTime, t: &TurnRecord) {
        let at = earlier(now, t.pressed.elapsed());
        if !t.heard.is_empty() {
            self.line(at, json!({"turn": t.n, "who": "you", "text": t.heard}));
        }
        self.line(
            at,
            json!({
                "turn": t.n,
                "who": "buddy",
                "text": t.said,
                "outcome": format!("{:?}", t.outcome),
                "sent_s": t.sent_s,
                "answer_ms": t.answer_ms,
                "connected_ms": t.connected_ms,
                "notes": t.notes,
                "unasked": t.follow_up,
            }),
        );
    }

    pub fn tool(&self, now: LocalTime, t: &ToolRecord) {
        self.line(
            earlier(now, t.took),
            json!({
                "who": "tool",
                "name": t.name,
                "args": t.args,
                "ended": format!("{:?}", t.ended),
                "response": t.response,
                "took_ms": t.took.as_millis(),
            }),
        );
    }

    /// A stop, and what caused it.
    pub fn stop(&self, now: LocalTime, cause: &str) {
        self.line(now, json!({"who": "stop", "cause": cause}));
    }
}

impl Drop for Transcript {
    fn drop(&mut self) {
        drop(self.tx.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// `now`, `ago` earlier.
fn earlier(now: LocalTime, ago: Duration) -> LocalTime {
    LocalTime {
        unix_ms: now.unix_ms - i64::try_from(ago.as_millis()).unwrap_or(0),
        ..now
    }
}

/// The file for `at`'s local day.
pub fn file_for(dir: &Path, at: LocalTime) -> PathBuf {
    dir.join(format!("{}.jsonl", at.date()))
}

fn append(dir: &Path, at: LocalTime, line: &Value) -> std::io::Result<()> {
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(file_for(dir, at))?;
    let mut text = serde_json::to_string(line).map_err(std::io::Error::other)?;
    text.push('\n');
    // One write per line: lines from one process never interleave.
    f.write_all(text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use buddy_voice::agent::{Outcome, ToolEnd};
    use std::time::Instant;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!(
            "buddy-transcript-test-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn lines(path: &Path) -> Vec<Value> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    fn turn(n: u32, heard: &str, said: &str, outcome: Outcome) -> TurnRecord {
        TurnRecord {
            n,
            outcome,
            pressed: Instant::now() - Duration::from_secs(3),
            heard: heard.into(),
            said: said.into(),
            sent_s: 1.5,
            silent_share: 0.0,
            first_sound_ms: Some(10),
            peak_dbfs: Some(-12.0),
            connected_ms: Some(300),
            answer_ms: Some(750),
            end_sent_ms: Some(20),
            tail_ms: None,
            notes: vec![],
            follow_up: false,
        }
    }

    #[test]
    fn turns_tools_and_stops_are_written_as_lines_of_their_local_day() {
        let d = dir("lines");
        // 2026-12-24T23:59:59.000+05:00, then 00:00:05 the next day (a
        // turn is filed by when its key went down: 3 s before each).
        let night = LocalTime {
            unix_ms: 1_798_138_799_000,
            offset_minutes: 300,
        };
        let morning = LocalTime {
            unix_ms: night.unix_ms + 6000,
            ..night
        };
        {
            let t = Transcript::start(d.clone()).unwrap();
            t.turn(
                night,
                &turn(1, "What time is it?", "It's midnight.", Outcome::Answered),
            );
            t.tool(
                night,
                &ToolRecord {
                    id: "c1".into(),
                    name: "get_time".into(),
                    args: json!({}),
                    ended: ToolEnd::Answered,
                    response: Some(json!({"result": {"said": "now"}})),
                    took: Duration::from_millis(3),
                },
            );
            t.turn(morning, &turn(2, "", "", Outcome::Stopped));
            t.stop(morning, "Hotkey");
        } // dropped: everything written
        let first = lines(&d.join("2026-12-24.jsonl"));
        assert_eq!(first.len(), 3, "{first:#?}");
        assert_eq!(first[0]["who"], "you");
        assert_eq!(first[0]["text"], "What time is it?");
        // The turn's time is when the key went down (3 s earlier).
        assert_eq!(first[0]["time"], "2026-12-24T23:59:56.000+05:00");
        assert_eq!(first[1]["who"], "buddy");
        assert_eq!(first[1]["outcome"], "Answered");
        assert_eq!(first[1]["answer_ms"], 750);
        assert_eq!(first[2]["who"], "tool");
        assert_eq!(first[2]["name"], "get_time");
        assert_eq!(first[2]["ended"], "Answered");
        let second = lines(&d.join("2026-12-25.jsonl"));
        // A turn Gemini heard no words in still records Buddy's side.
        assert_eq!(second.len(), 2, "{second:#?}");
        assert_eq!(second[0]["outcome"], "Stopped");
        assert_eq!(second[1]["who"], "stop");
        assert_eq!(second[1]["cause"], "Hotkey");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_said_not_fatal() {
        let d = dir("blocked");
        std::fs::create_dir_all(&d).unwrap();
        let t = Transcript::start(d.clone()).unwrap();
        // A folder where the day's file should be: the write fails.
        let now = LocalTime {
            unix_ms: 1_798_138_799_000,
            offset_minutes: 300,
        };
        std::fs::create_dir_all(file_for(&d, now)).unwrap();
        t.stop(now, "Hotkey");
        t.stop(now, "Word");
        drop(t); // ends cleanly
        let _ = std::fs::remove_dir_all(&d);
    }
}
