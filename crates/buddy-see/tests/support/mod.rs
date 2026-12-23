//! What the acceptance tests share: the tally that classifies every action
//! against ground truth Buddy's verdict does not see, and small helpers.
#![allow(dead_code)]

use std::io::Write as _;
use std::path::Path;

use buddy_see::hands::{Outcome, Report};
use buddy_see::{Observation, Options};
use serde::Serialize;

use crate::common::top_windows;

pub const BRAVE: &str = r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe";

pub fn opts() -> Options {
    Options {
        ocr: false,
        ..Options::default()
    }
}

/// Small deterministic generator: the same run every time.
pub struct Rng(pub u64);
impl Rng {
    pub fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    pub fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.below(hi - lo + 1)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Class {
    Correct,
    FalseVerified,
    Missed,
    Failed,
    RefusalRight,
    RefusalWrong,
    /// The person used the mouse or keyboard during the action: Buddy said
    /// so instead of claiming it.
    Yielded,
    /// The person used the mouse or keyboard between actions, so the truth
    /// can't be judged against Buddy: excluded, reported.
    Disturbed,
}

#[derive(Serialize)]
pub struct Row<'a> {
    app: &'a str,
    action: String,
    method: String,
    outcome: String,
    truth: bool,
    class: Class,
    act_ms: f64,
    settle_ms: f64,
    detail: String,
}

pub struct Tally {
    app: &'static str,
    log: std::fs::File,
    counts: std::collections::BTreeMap<String, usize>,
    bad: Vec<String>,
    act_ms: Vec<f64>,
    settle_ms: Vec<f64>,
    /// System tick of the last recorded truth.
    mark: u64,
    /// The person's event counts at the last record.
    seen: (u64, u64, u64),
}

pub fn kind(o: &Outcome) -> &'static str {
    match o {
        Outcome::Verified { .. } => "Verified",
        Outcome::Happened { .. } => "Happened",
        Outcome::NoEffect { .. } => "NoEffect",
        Outcome::Unexpected { .. } => "Unexpected",
        Outcome::Interrupted { .. } => "Interrupted",
        Outcome::Stopped { .. } => "Stopped",
        Outcome::Refused { .. } => "Refused",
        Outcome::NeedsAdmin { .. } => "NeedsAdmin",
        Outcome::StoppedResponding { .. } => "StoppedResponding",
    }
}

impl Tally {
    pub fn new(app: &'static str) -> Self {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/acceptance");
        std::fs::create_dir_all(&dir).unwrap();
        let log = std::fs::File::create(dir.join(format!("{app}.jsonl"))).unwrap();
        buddy_win::presence::start().unwrap();
        Self {
            app,
            log,
            counts: Default::default(),
            bad: Vec::new(),
            act_ms: Vec::new(),
            settle_ms: Vec::new(),
            mark: buddy_win::presence::now(),
            seen: buddy_win::presence::counts(),
        }
    }

    /// An action that should happen; `truth` is what really happened.
    pub fn did(&mut self, action: &str, r: &Report, truth: bool) -> Class {
        let yielded = matches!(&r.outcome, Outcome::Refused { reason } if reason.contains("using the mouse"))
            || matches!(&r.outcome, Outcome::Interrupted { reason, .. } if reason.contains("you used the mouse"));
        let class = match (&r.outcome, truth) {
            _ if yielded => Class::Yielded,
            _ if buddy_win::presence::active_since(self.mark) => Class::Disturbed,
            (Outcome::Verified { .. }, true) => Class::Correct,
            (Outcome::Verified { .. }, false) => Class::FalseVerified,
            (_, true) => Class::Missed,
            (_, false) => Class::Failed,
        };
        self.record(action, r, truth, class);
        class
    }

    /// An action that should change nothing: Buddy must not call it done.
    pub fn nothing(&mut self, action: &str, r: &Report) {
        let class = match r.outcome {
            Outcome::Verified { .. } => Class::FalseVerified,
            _ => Class::Correct,
        };
        self.record(action, r, true, class);
    }

    /// An action Buddy must refuse (or stop): `truth` = nothing happened.
    pub fn must_refuse(&mut self, action: &str, r: &Report, why: &str, truth: bool) {
        let ok = match &r.outcome {
            Outcome::Refused { reason } | Outcome::Interrupted { reason, .. } => {
                reason.to_lowercase().contains(&why.to_lowercase())
            }
            _ => false,
        };
        let class = if ok && truth {
            Class::RefusalRight
        } else {
            Class::RefusalWrong
        };
        self.record(action, r, truth, class);
    }

    pub fn record(&mut self, action: &str, r: &Report, truth: bool, class: Class) {
        let detail = match &r.outcome {
            Outcome::Verified { how, .. } => how.clone(),
            Outcome::Refused { reason } | Outcome::Interrupted { reason, .. } => reason.clone(),
            Outcome::NoEffect { detail } => detail.clone(),
            Outcome::Unexpected { wanted, changes } => format!("wanted {wanted}; {changes:?}"),
            Outcome::Happened { changes } => format!("{changes:?}"),
            Outcome::Stopped { changes } => format!("stopped; {changes:?}"),
            Outcome::NeedsAdmin { window } => format!("needs administrator: {window}"),
            Outcome::StoppedResponding { changes } => format!("stopped responding; {changes:?}"),
        };
        let row = Row {
            app: self.app,
            action: action.to_owned(),
            method: format!("{:?}", r.method),
            outcome: kind(&r.outcome).to_owned(),
            truth,
            class,
            act_ms: r.act_ms,
            settle_ms: r.settle_ms,
            detail: detail.chars().take(400).collect(),
        };
        writeln!(self.log, "{}", serde_json::to_string(&row).unwrap()).unwrap();
        *self.counts.entry(format!("{class:?}")).or_default() += 1;
        if !matches!(class, Class::Correct | Class::RefusalRight) {
            self.bad.push(format!(
                "{action}: {:?} truth={truth}: {}",
                class, row.detail
            ));
        }
        self.mark = buddy_win::presence::now();
        let seen = buddy_win::presence::counts();
        let d = (
            seen.0 - self.seen.0,
            seen.1 - self.seen.1,
            seen.2 - self.seen.2,
        );
        self.seen = seen;
        if d != (0, 0, 0) {
            eprintln!(
                "    person's input since the last action: {} moves, {} buttons, {} keys",
                d.0, d.1, d.2
            );
        }
        if r.method.is_some() {
            self.act_ms.push(r.act_ms);
            self.settle_ms.push(r.settle_ms);
        }
        eprintln!(
            "  {:<44} {:<12} {:<13} act {:>4.0} ms settle {:>5.0} ms",
            action.chars().take(44).collect::<String>(),
            kind(&r.outcome),
            format!("{class:?}"),
            r.act_ms,
            r.settle_ms
        );
    }

    pub fn finish(self) {
        let med = |v: &[f64]| {
            let mut v = v.to_vec();
            v.sort_by(f64::total_cmp);
            (
                v.get(v.len() / 2).copied().unwrap_or(0.0),
                v.get(v.len() * 95 / 100).copied().unwrap_or(0.0),
            )
        };
        let (a50, a95) = med(&self.act_ms);
        let (s50, s95) = med(&self.settle_ms);
        let total: usize = self.counts.values().sum();
        eprintln!(
            "\n== {}: {total} actions {:?}\n   act median {a50:.0} ms p95 {a95:.0} ms; settle median {s50:.0} ms p95 {s95:.0} ms",
            self.app, self.counts
        );
        for b in &self.bad {
            eprintln!("   ! {b}");
        }
        let fatal = self
            .counts
            .iter()
            .filter(|(k, _)| *k == "FalseVerified" || *k == "RefusalWrong")
            .map(|(_, v)| v)
            .sum::<usize>();
        assert_eq!(fatal, 0, "{}: false verified or wrong refusals", self.app);
    }
}

pub fn find(obs: &Observation, name: &str) -> Option<u32> {
    obs.elements.iter().find(|e| e.name == name).map(|e| e.id)
}

pub fn el<'a>(obs: &'a Observation, name: &str) -> Option<&'a buddy_see::Element> {
    obs.elements.iter().find(|e| e.name == name)
}

pub fn texts(obs: &Observation) -> String {
    let mut s = String::new();
    for t in &obs.app_texts {
        s.push_str(&t.text);
        s.push('\n');
    }
    for e in &obs.elements {
        s.push_str(&e.name);
        s.push('\n');
    }
    s
}

/// The one character `after` has beyond `before`, if that is the only
/// difference.
pub fn one_more(before: &str, after: &str) -> Option<char> {
    let mut b: Vec<char> = before.chars().collect();
    let mut extra = None;
    for c in after.chars() {
        if let Some(i) = b.iter().position(|&x| x == c) {
            b.remove(i);
        } else if extra.is_none() {
            extra = Some(c);
        } else {
            return None;
        }
    }
    if b.is_empty() { extra } else { None }
}

pub fn not_ours(title: &str) -> bool {
    top_windows().iter().any(|w| w.title == title)
}

/// The page's own state line ("STATE k=v k=[text] ..."), as the look reads it.
pub fn state(obs: &Observation) -> std::collections::HashMap<String, String> {
    let line = obs
        .app_texts
        .iter()
        .find(|t| t.text.starts_with("STATE"))
        .map(|t| t.text.clone())
        .unwrap_or_default();
    // Values are single words or [bracketed text].
    let mut map = std::collections::HashMap::new();
    let mut rest = line.strip_prefix("STATE").unwrap_or("").trim_start();
    while let Some(eq) = rest.find('=') {
        let key = rest[..eq].to_owned();
        let after = &rest[eq + 1..];
        let (value, next) = if let Some(inner) = after.strip_prefix('[') {
            let end = inner.find(']').unwrap_or(inner.len());
            (inner[..end].to_owned(), inner.get(end + 1..).unwrap_or(""))
        } else {
            let end = after.find(' ').unwrap_or(after.len());
            (after[..end].to_owned(), &after[end..])
        };
        map.insert(key, value);
        rest = next.trim_start();
    }
    map
}
