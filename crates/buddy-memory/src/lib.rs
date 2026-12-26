//! Buddy's memory (PLAN.md §5): what happened (episodes), what it knows
//! (facts), how to do things (skills), and what the person has allowed
//! (standing permissions). Kept on this PC as plain JSON files the person
//! can read, correct and erase. Nothing here knows about any particular
//! program: programs and sites are just names that facts and skills carry.

mod recall;
mod store;

pub use recall::{Recall, Recalled};
pub use store::{Memory, MemoryError};

use serde::{Deserialize, Serialize};

/// Seconds since 1970, the store's clock.
pub type Time = u64;

pub fn now() -> Time {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// What a fact is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "name", rename_all = "snake_case")]
pub enum Subject {
    /// The person: their preferences, words, routines, places.
    Person,
    /// A program, by the name Windows gives its process or Start entry.
    Program(String),
    /// A web site, by its host.
    Site(String),
}

/// Where a fact came from (§5.2, no memory poisoning).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum Source {
    /// The person said it.
    Person,
    /// Buddy proposed it and the person confirmed it.
    Confirmed,
    /// Learned from a verified episode (its id).
    Episode(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fact {
    pub id: String,
    pub about: Subject,
    pub text: String,
    pub source: Source,
    /// Used locally; sent to the brain only when the task needs it (§5.4).
    pub private: bool,
    /// Something tried that doesn't work (from a recovered mistake).
    #[serde(default)]
    pub doesnt_work: bool,
    pub learned: Time,
    #[serde(default)]
    pub last_used: Time,
}

/// A fact to add.
#[derive(Debug, Clone, PartialEq)]
pub struct NewFact {
    pub about: Subject,
    pub text: String,
    pub source: Source,
    pub private: bool,
    pub doesnt_work: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillStatus {
    /// One verified success: a hint only.
    Draft,
    /// Succeeded on two different instances.
    Proven,
    /// Kept failing: kept for reference, never recalled.
    Retired,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub name: String,
    pub meaning: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SkillStep {
    pub subgoal: String,
    /// What will be true when the step is done, and how to check it.
    pub success: String,
    /// How it was done, by identity (a control's role and name, a key, a
    /// command), never by coordinates.
    pub hints: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Skill {
    pub id: String,
    pub name: String,
    /// The kind of goal it serves, in words.
    pub serves: String,
    pub programs: Vec<String>,
    pub sites: Vec<String>,
    pub params: Vec<Param>,
    /// What must be true before it starts (checked on every use).
    pub preconditions: Vec<String>,
    pub steps: Vec<SkillStep>,
    pub status: SkillStatus,
    pub version: u32,
    /// The episodes it was learned and refined from.
    pub provenance: Vec<String>,
    /// The parameter values of each verified success, to tell instances
    /// apart (draft → proven needs two different ones).
    pub instances: Vec<Vec<String>>,
    pub uses: u32,
    pub successes: u32,
    pub failures: u32,
    /// Failures since the last success.
    pub failing_in_a_row: u32,
    /// The step that failed last, until a success refines it.
    pub failed_step: Option<usize>,
    pub last_used: Time,
}

/// A skill distilled from a verified episode.
#[derive(Debug, Clone, PartialEq)]
pub struct NewSkill {
    pub name: String,
    pub serves: String,
    pub programs: Vec<String>,
    pub sites: Vec<String>,
    pub params: Vec<Param>,
    pub preconditions: Vec<String>,
    pub steps: Vec<SkillStep>,
    pub episode: String,
    pub instance: Vec<String>,
}

/// How a use of a skill went.
#[derive(Debug, Clone, PartialEq)]
pub enum Use {
    /// Verified success, with this instance's parameter values. A refined
    /// version of the steps may come with it.
    Succeeded {
        episode: String,
        instance: Vec<String>,
        refined: Option<Vec<SkillStep>>,
    },
    Failed {
        step: Option<usize>,
    },
}

/// How a task ended (§4.8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ending {
    /// Done, every success condition met and the independent check agreed.
    Verified,
    /// The person confirmed it was done.
    Confirmed,
    Unconfirmed,
    Cannot,
    Stopped,
}

impl Ending {
    /// Only these teach skills (§5.2).
    pub fn teaches(self) -> bool {
        matches!(self, Ending::Verified | Ending::Confirmed)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EpisodeStep {
    /// The action, by identity.
    pub action: String,
    pub predicted: String,
    pub happened: String,
    pub as_predicted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Episode {
    pub id: String,
    pub at: Time,
    pub goal: String,
    pub programs: Vec<String>,
    pub sites: Vec<String>,
    pub plan: Vec<String>,
    pub steps: Vec<EpisodeStep>,
    /// The person's answers and corrections during the task.
    pub person: Vec<String>,
    pub ending: Ending,
    /// What Buddy reported, built from verified outcomes.
    pub summary: String,
    /// Skills it used.
    pub skills: Vec<String>,
    /// Distilled into skills and facts already.
    #[serde(default)]
    pub distilled: bool,
}

/// An episode to record (the store gives it an id and time).
#[derive(Debug, Clone, PartialEq)]
pub struct NewEpisode {
    pub goal: String,
    pub programs: Vec<String>,
    pub sites: Vec<String>,
    pub plan: Vec<String>,
    pub steps: Vec<EpisodeStep>,
    pub person: Vec<String>,
    pub ending: Ending,
    pub summary: String,
    pub skills: Vec<String>,
}

/// An action whose effects went beyond what was declared (§6.2, the
/// after-effect audit): such actions ask first from then on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Caution {
    pub id: String,
    /// The program it happened in.
    pub program: String,
    /// The action, by identity (verb, role, name).
    pub action: String,
    /// What it did that wasn't declared.
    pub seen: String,
    pub at: Time,
}

/// A standing permission the person gave explicitly (§6.4).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Permission {
    pub id: String,
    /// What it covers, as the person put it.
    pub covers: String,
    /// The consequence class it covers ("destructive", "outbound", ...).
    pub class: String,
    pub programs: Vec<String>,
    /// One action by identity, when the permission was given for it;
    /// None covers the class in those programs.
    #[serde(default)]
    pub action: Option<String>,
    pub given: Time,
}
