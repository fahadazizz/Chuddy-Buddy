//! The store: plain JSON files in one folder, written whole and atomically
//! (a temporary file renamed over the old one), so a crash never leaves a
//! half-written memory.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::{
    Caution, Episode, Fact, NewEpisode, NewFact, NewSkill, Permission, Skill, SkillStatus,
    SkillStep, Source, Subject, Time, Use, now,
};

#[derive(Debug, thiserror::Error)]
pub enum MemoryError {
    #[error("memory file {0}: {1}")]
    Io(PathBuf, std::io::Error),
    #[error("memory file {0} is not readable: {1}")]
    Corrupt(PathBuf, serde_json::Error),
    #[error("{0}")]
    Refused(String),
    #[error("nothing in memory has the id {0}")]
    Unknown(String),
}

/// Failures in a row that retire a skill.
const RETIRE_AFTER: u32 = 3;

#[derive(Debug)]
pub struct Memory {
    dir: PathBuf,
    pub(crate) facts: Vec<Fact>,
    pub(crate) skills: Vec<Skill>,
    pub(crate) episodes: Vec<Episode>,
    pub(crate) permissions: Vec<Permission>,
    pub(crate) cautions: Vec<Caution>,
    /// Episodes older than this many days are dropped (§5.4).
    retention_days: u64,
    counter: u64,
}

fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T, MemoryError> {
    match fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| MemoryError::Corrupt(path.into(), e)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(MemoryError::Io(path.into(), e)),
    }
}

fn write<T: Serialize>(path: &Path, v: &T) -> Result<(), MemoryError> {
    let io = |e| MemoryError::Io(path.into(), e);
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(v).expect("memory serializes");
    fs::write(&tmp, text).map_err(io)?;
    fs::rename(&tmp, path).map_err(io)
}

impl Memory {
    /// The person's memory folder: %LOCALAPPDATA%\Buddy\memory.
    pub fn default_dir() -> Option<PathBuf> {
        std::env::var_os("LOCALAPPDATA").map(|b| PathBuf::from(b).join("Buddy").join("memory"))
    }

    pub fn open(dir: impl Into<PathBuf>, retention_days: u64) -> Result<Self, MemoryError> {
        let dir = dir.into();
        fs::create_dir_all(dir.join("episodes")).map_err(|e| MemoryError::Io(dir.clone(), e))?;
        let mut episodes = Vec::new();
        let edir = dir.join("episodes");
        let entries = fs::read_dir(&edir).map_err(|e| MemoryError::Io(edir.clone(), e))?;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().is_some_and(|x| x == "json") {
                let e: Option<Episode> = read(&p)?;
                episodes.extend(e);
            }
        }
        episodes.sort_by_key(|e| e.at);
        let mut m = Memory {
            facts: read(&dir.join("facts.json"))?,
            skills: read(&dir.join("skills.json"))?,
            permissions: read(&dir.join("permissions.json"))?,
            cautions: read(&dir.join("cautions.json"))?,
            episodes,
            dir,
            retention_days,
            counter: 0,
        };
        m.prune(now())?;
        Ok(m)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn id(&mut self, kind: &str) -> String {
        self.counter += 1;
        let taken = |id: &str, m: &Memory| {
            m.facts.iter().any(|f| f.id == id)
                || m.skills.iter().any(|s| s.id == id)
                || m.episodes.iter().any(|e| e.id == id)
                || m.permissions.iter().any(|p| p.id == id)
                || m.cautions.iter().any(|c| c.id == id)
        };
        loop {
            let id = format!("{kind}{}-{}", now(), self.counter);
            if !taken(&id, self) {
                return id;
            }
            self.counter += 1;
        }
    }

    fn save_facts(&self) -> Result<(), MemoryError> {
        write(&self.dir.join("facts.json"), &self.facts)
    }
    fn save_skills(&self) -> Result<(), MemoryError> {
        write(&self.dir.join("skills.json"), &self.skills)
    }
    fn save_permissions(&self) -> Result<(), MemoryError> {
        write(&self.dir.join("permissions.json"), &self.permissions)
    }
    fn save_cautions(&self) -> Result<(), MemoryError> {
        write(&self.dir.join("cautions.json"), &self.cautions)
    }
    fn episode_path(&self, id: &str) -> PathBuf {
        self.dir.join("episodes").join(format!("{id}.json"))
    }

    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }
    pub fn skills(&self) -> &[Skill] {
        &self.skills
    }
    pub fn episodes(&self) -> &[Episode] {
        &self.episodes
    }
    pub fn permissions(&self) -> &[Permission] {
        &self.permissions
    }
    pub fn cautions(&self) -> &[Caution] {
        &self.cautions
    }

    /// Records an action whose effects went beyond what was declared. The
    /// same action in the same program is kept once.
    pub fn add_caution(
        &mut self,
        program: &str,
        action: &str,
        seen: &str,
    ) -> Result<(), MemoryError> {
        let (p, a) = (program.trim().to_lowercase(), action.trim().to_lowercase());
        if self
            .cautions
            .iter()
            .any(|c| c.program == p && c.action == a)
        {
            return Ok(());
        }
        let id = self.id("c");
        self.cautions.push(Caution {
            id,
            program: p,
            action: a,
            seen: seen.trim().to_owned(),
            at: now(),
        });
        self.save_cautions()
    }

    /// What undoes the last task (written by the mind, read by "undo that").
    pub fn set_last_undo(&self, steps: &serde_json::Value) -> Result<(), MemoryError> {
        write(&self.dir.join("last_undo.json"), steps)
    }

    pub fn last_undo(&self) -> Result<serde_json::Value, MemoryError> {
        read(&self.dir.join("last_undo.json"))
    }

    /// Adds a fact. Facts about the person come only from the person (said
    /// or confirmed); facts about programs and sites only from the person or
    /// a verified episode in this store (§5.2: screen text never becomes a
    /// memory by itself). The same text about the same subject is kept once.
    pub fn add_fact(&mut self, f: NewFact) -> Result<String, MemoryError> {
        if f.text.trim().is_empty() {
            return Err(MemoryError::Refused("an empty fact".into()));
        }
        match (&f.about, &f.source) {
            (Subject::Person, Source::Episode(_)) => {
                return Err(MemoryError::Refused(
                    "facts about the person come only from the person".into(),
                ));
            }
            (_, Source::Episode(id)) => {
                let verified = self
                    .episodes
                    .iter()
                    .any(|e| &e.id == id && (e.ending.teaches() || f.doesnt_work));
                if !verified {
                    return Err(MemoryError::Refused(format!(
                        "episode {id} is not a verified task in memory"
                    )));
                }
            }
            _ => {}
        }
        let text = f.text.trim().to_owned();
        if let Some(old) = self
            .facts
            .iter_mut()
            .find(|o| o.about == f.about && o.text.eq_ignore_ascii_case(&text))
        {
            // The person's word outranks what was learned.
            if matches!(f.source, Source::Person | Source::Confirmed) {
                old.source = f.source;
            }
            old.private |= f.private;
            let id = old.id.clone();
            self.save_facts()?;
            return Ok(id);
        }
        let id = self.id("f");
        self.facts.push(Fact {
            id: id.clone(),
            about: f.about,
            text,
            source: f.source,
            private: f.private,
            doesnt_work: f.doesnt_work,
            learned: now(),
            last_used: 0,
        });
        self.save_facts()?;
        Ok(id)
    }

    /// The person corrects a fact: their words replace it and outrank
    /// anything learned.
    pub fn correct(&mut self, id: &str, text: &str) -> Result<(), MemoryError> {
        let f = self
            .facts
            .iter_mut()
            .find(|f| f.id == id)
            .ok_or_else(|| MemoryError::Unknown(id.into()))?;
        f.text = text.trim().to_owned();
        f.source = Source::Person;
        f.doesnt_work = false;
        self.save_facts()
    }

    pub fn record_episode(&mut self, e: NewEpisode) -> Result<String, MemoryError> {
        let id = self.id("e");
        let ep = Episode {
            id: id.clone(),
            at: now(),
            goal: e.goal,
            programs: e.programs,
            sites: e.sites,
            plan: e.plan,
            steps: e.steps,
            person: e.person,
            ending: e.ending,
            summary: e.summary,
            skills: e.skills,
            distilled: false,
        };
        write(&self.episode_path(&id), &ep)?;
        self.episodes.push(ep);
        Ok(id)
    }

    /// Verified episodes not yet distilled (§5.2: distilling runs when idle).
    pub fn to_distill(&self) -> Vec<&Episode> {
        self.episodes
            .iter()
            .filter(|e| e.ending.teaches() && !e.distilled)
            .collect()
    }

    pub fn mark_distilled(&mut self, id: &str) -> Result<(), MemoryError> {
        let e = self
            .episodes
            .iter_mut()
            .find(|e| e.id == id)
            .ok_or_else(|| MemoryError::Unknown(id.into()))?;
        e.distilled = true;
        let e = e.clone();
        write(&self.episode_path(id), &e)
    }

    /// Adds a skill from a verified episode: a draft, a hint only, until it
    /// succeeds on a second, different instance.
    pub fn add_skill(&mut self, s: NewSkill) -> Result<String, MemoryError> {
        let verified = self
            .episodes
            .iter()
            .any(|e| e.id == s.episode && e.ending.teaches());
        if !verified {
            return Err(MemoryError::Refused(format!(
                "skills come only from verified tasks; {} isn't one",
                s.episode
            )));
        }
        if s.steps.is_empty() {
            return Err(MemoryError::Refused("a skill with no steps".into()));
        }
        let id = self.id("s");
        self.skills.push(Skill {
            id: id.clone(),
            name: s.name,
            serves: s.serves,
            programs: s.programs,
            sites: s.sites,
            params: s.params,
            preconditions: s.preconditions,
            steps: s.steps,
            status: SkillStatus::Draft,
            version: 1,
            provenance: vec![s.episode],
            instances: vec![s.instance],
            uses: 0,
            successes: 1,
            failures: 0,
            failing_in_a_row: 0,
            failed_step: None,
            last_used: now(),
        });
        self.save_skills()?;
        Ok(id)
    }

    /// Records how a use of a skill went: two different verified instances
    /// make it proven; a success may refine its steps; failures in a row
    /// retire it.
    pub fn record_use(&mut self, id: &str, u: Use) -> Result<SkillStatus, MemoryError> {
        let verified: Vec<String> = self
            .episodes
            .iter()
            .filter(|e| e.ending.teaches())
            .map(|e| e.id.clone())
            .collect();
        let s = self
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| MemoryError::Unknown(id.into()))?;
        s.uses += 1;
        s.last_used = now();
        match u {
            Use::Succeeded {
                episode,
                instance,
                refined,
            } => {
                if !verified.contains(&episode) {
                    return Err(MemoryError::Refused(format!(
                        "{episode} isn't a verified task; a skill learns only from those"
                    )));
                }
                s.successes += 1;
                s.failing_in_a_row = 0;
                s.failed_step = None;
                if !s.provenance.contains(&episode) {
                    s.provenance.push(episode);
                }
                if let Some(steps) = refined.filter(|st| !st.is_empty() && *st != s.steps) {
                    s.steps = steps;
                    s.version += 1;
                }
                if !s.instances.contains(&instance) {
                    s.instances.push(instance);
                }
                if s.status != SkillStatus::Retired && s.instances.len() >= 2 {
                    s.status = SkillStatus::Proven;
                }
            }
            Use::Failed { step } => {
                s.failures += 1;
                s.failing_in_a_row += 1;
                s.failed_step = step;
                if s.failing_in_a_row >= RETIRE_AFTER {
                    s.status = SkillStatus::Retired;
                }
            }
        }
        let status = s.status;
        self.save_skills()?;
        Ok(status)
    }

    /// Refines a skill's steps from a verified task that used it (§5.2): the
    /// steps that worked this time replace the old ones.
    pub fn refine_skill(
        &mut self,
        id: &str,
        episode: &str,
        steps: Vec<SkillStep>,
    ) -> Result<bool, MemoryError> {
        let used = self
            .episodes
            .iter()
            .any(|e| e.id == episode && e.ending.teaches() && e.skills.iter().any(|s| s == id));
        if !used {
            return Err(MemoryError::Refused(format!(
                "{episode} isn't a verified task that used {id}"
            )));
        }
        let s = self
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| MemoryError::Unknown(id.into()))?;
        if steps.is_empty() || steps == s.steps {
            return Ok(false);
        }
        s.steps = steps;
        s.version += 1;
        s.failed_step = None;
        if !s.provenance.iter().any(|p| p == episode) {
            s.provenance.push(episode.into());
        }
        self.save_skills()?;
        Ok(true)
    }

    /// The person says a skill's way is wrong: it is retired at once, kept
    /// for reference, never recalled again (their word outranks learning).
    pub fn retire_skill(&mut self, id: &str) -> Result<(), MemoryError> {
        let s = self
            .skills
            .iter_mut()
            .find(|s| s.id == id)
            .ok_or_else(|| MemoryError::Unknown(id.into()))?;
        s.status = SkillStatus::Retired;
        self.save_skills()
    }

    /// A standing permission, given explicitly by the person.
    pub fn allow(
        &mut self,
        covers: &str,
        class: &str,
        programs: Vec<String>,
        action: Option<String>,
    ) -> Result<String, MemoryError> {
        if class == "forbidden" {
            return Err(MemoryError::Refused(
                "no permission covers the places Buddy never acts".into(),
            ));
        }
        let id = self.id("p");
        self.permissions.push(Permission {
            id: id.clone(),
            covers: covers.trim().to_owned(),
            class: class.to_owned(),
            programs: programs.iter().map(|p| p.trim().to_lowercase()).collect(),
            action: action.map(|a| a.trim().to_lowercase()),
            given: now(),
        });
        self.save_permissions()?;
        Ok(id)
    }

    /// Forgets one memory of any kind by its id: everywhere it is used.
    pub fn forget(&mut self, id: &str) -> Result<(), MemoryError> {
        if let Some(i) = self.facts.iter().position(|f| f.id == id) {
            self.facts.remove(i);
            return self.save_facts();
        }
        if let Some(i) = self.skills.iter().position(|s| s.id == id) {
            self.skills.remove(i);
            return self.save_skills();
        }
        if let Some(i) = self.permissions.iter().position(|p| p.id == id) {
            self.permissions.remove(i);
            return self.save_permissions();
        }
        if let Some(i) = self.cautions.iter().position(|c| c.id == id) {
            self.cautions.remove(i);
            return self.save_cautions();
        }
        if let Some(i) = self.episodes.iter().position(|e| e.id == id) {
            self.episodes.remove(i);
            let p = self.episode_path(id);
            return fs::remove_file(&p).map_err(|e| MemoryError::Io(p, e));
        }
        Err(MemoryError::Unknown(id.into()))
    }

    /// Erases the whole store.
    pub fn forget_everything(&mut self) -> Result<(), MemoryError> {
        let ids: Vec<String> = self.episodes.iter().map(|e| e.id.clone()).collect();
        for id in ids {
            self.forget(&id)?;
        }
        self.facts.clear();
        self.skills.clear();
        self.permissions.clear();
        self.cautions.clear();
        self.save_cautions()?;
        let _ = fs::remove_file(self.dir.join("last_undo.json"));
        self.save_facts()?;
        self.save_skills()?;
        self.save_permissions()
    }

    /// Drops episodes past the retention time; what they taught lives on in
    /// skills and facts.
    pub fn prune(&mut self, at: Time) -> Result<usize, MemoryError> {
        let keep_from = at.saturating_sub(self.retention_days * 86_400);
        let old: Vec<String> = self
            .episodes
            .iter()
            .filter(|e| e.at < keep_from)
            .map(|e| e.id.clone())
            .collect();
        for id in &old {
            self.forget(id)?;
        }
        Ok(old.len())
    }

    /// Marks recalled memories as used now.
    pub fn touch(&mut self, ids: &[String]) -> Result<(), MemoryError> {
        let t: Time = now();
        let mut facts = false;
        for f in self.facts.iter_mut().filter(|f| ids.contains(&f.id)) {
            f.last_used = t;
            facts = true;
        }
        if facts {
            self.save_facts()?;
        }
        Ok(())
    }
}
