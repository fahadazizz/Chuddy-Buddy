//! Choosing memory for a task (PLAN.md §5.3): candidates by structure (the
//! programs and sites in front of Buddy or named in the goal, a skill's
//! purpose, the person's words in the goal), ranked by shared words weighted
//! by how rare they are in the whole store (so common words count for little
//! without any list of them), cut to a budget. When more fit than the
//! budget allows, `crowded` says so and the mind may ask the brain to choose.

use std::collections::{HashMap, HashSet};

use crate::{Episode, Fact, Memory, Skill, SkillStatus, Subject};

/// What a task is about, for recall.
#[derive(Debug, Clone, Default)]
pub struct Recall {
    pub goal: String,
    /// Programs in front of Buddy or open (process or Start names).
    pub programs: Vec<String>,
    /// Sites open in front of Buddy.
    pub sites: Vec<String>,
    /// The most characters of memory to give the brain.
    pub budget_chars: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Recalled {
    pub skills: Vec<Skill>,
    pub facts: Vec<Fact>,
    pub episodes: Vec<Episode>,
    /// Relevant memories that didn't fit the budget.
    pub crowded: usize,
}

/// Lower-case words of three or more letters or digits.
pub(crate) fn words(s: &str) -> HashSet<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect()
}

fn names(list: &[String]) -> HashSet<String> {
    list.iter().map(|n| n.trim().to_lowercase()).collect()
}

/// A program or site name is "in the task" when it is in front of Buddy, or
/// all of its words are in the goal ("notepad" in "open notepad").
fn in_task(name: &str, present: &HashSet<String>, goal: &HashSet<String>) -> bool {
    let n = name.trim().to_lowercase();
    let stem = n.strip_suffix(".exe").unwrap_or(&n);
    present.contains(&n)
        || present.contains(stem)
        || (!words(stem).is_empty() && words(stem).is_subset(goal))
}

enum Item<'a> {
    Skill(&'a Skill),
    Fact(&'a Fact),
    Episode(&'a Episode),
}

impl Memory {
    pub fn recall(&self, r: &Recall) -> Recalled {
        let skills: Vec<&Skill> = self
            .skills
            .iter()
            .filter(|s| s.status != SkillStatus::Retired)
            .collect();
        // Rarity of each word across the store.
        let docs: Vec<HashSet<String>> = skills
            .iter()
            .map(|s| words(&format!("{} {}", s.name, s.serves)))
            .chain(self.facts.iter().map(|f| words(&f.text)))
            .chain(self.episodes.iter().map(|e| words(&e.goal)))
            .collect();
        let mut df: HashMap<&str, usize> = HashMap::new();
        for d in &docs {
            for w in d {
                *df.entry(w.as_str()).or_default() += 1;
            }
        }
        let n = docs.len() as f64;
        let goal = words(&r.goal);
        let shared = |text: &str| -> f64 {
            words(text)
                .intersection(&goal)
                .map(|w| {
                    let d = *df.get(w.as_str()).unwrap_or(&0) as f64;
                    ((n + 1.0) / (d + 1.0)).ln() + 0.1
                })
                .sum()
        };
        let programs = names(&r.programs);
        let sites = names(&r.sites);
        let touches = |ps: &[String], ss: &[String]| {
            ps.iter().any(|p| in_task(p, &programs, &goal))
                || ss.iter().any(|s| in_task(s, &sites, &goal))
        };

        let mut scored: Vec<(f64, Item)> = Vec::new();
        for s in skills {
            let words_score = shared(&format!("{} {}", s.name, s.serves));
            let place = touches(&s.programs, &s.sites);
            if words_score > 0.0 && (place || (s.programs.is_empty() && s.sites.is_empty())) {
                let proven = if s.status == SkillStatus::Proven {
                    1.5
                } else {
                    1.0
                };
                scored.push(((words_score + 2.0) * proven, Item::Skill(s)));
            }
        }
        for f in &self.facts {
            let w = shared(&f.text);
            let score = match &f.about {
                Subject::Program(p) if in_task(p, &programs, &goal) => Some(2.0 + w),
                Subject::Site(s) if in_task(s, &sites, &goal) => Some(2.0 + w),
                // Private facts only when the goal itself calls for them.
                Subject::Person if f.private => (w > 0.0).then_some(2.0 + w),
                Subject::Person => Some(1.0 + w),
                _ => None,
            };
            if let Some(sc) = score {
                scored.push((sc, Item::Fact(f)));
            }
        }
        let mut eps: Vec<(f64, &Episode)> = self
            .episodes
            .iter()
            .filter_map(|e| {
                let w = shared(&e.goal);
                (w > 0.0).then(|| {
                    (
                        w + if touches(&e.programs, &e.sites) {
                            1.0
                        } else {
                            0.0
                        },
                        e,
                    )
                })
            })
            .collect();
        eps.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.at.cmp(&a.1.at)));
        scored.extend(eps.into_iter().take(3).map(|(s, e)| (s, Item::Episode(e))));
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));

        let mut out = Recalled::default();
        let mut used = 0usize;
        for (_, item) in scored {
            let len = match &item {
                Item::Skill(s) => skill_text(s).len(),
                Item::Fact(f) => fact_text(f).len(),
                Item::Episode(e) => episode_text(e).len(),
            };
            if used + len > r.budget_chars {
                out.crowded += 1;
                continue;
            }
            used += len;
            match item {
                Item::Skill(s) => out.skills.push(s.clone()),
                Item::Fact(f) => out.facts.push(f.clone()),
                Item::Episode(e) => out.episodes.push(e.clone()),
            }
        }
        out
    }
}

fn skill_text(s: &Skill) -> String {
    let status = match s.status {
        SkillStatus::Proven => "proven",
        _ => "draft, a hint only",
    };
    let mut t = format!("- skill {} \"{}\" ({status}): {}.", s.id, s.name, s.serves);
    if !s.params.is_empty() {
        let p: Vec<String> = s
            .params
            .iter()
            .map(|p| format!("{} = {}", p.name, p.meaning))
            .collect();
        t.push_str(&format!(" Parameters: {}.", p.join("; ")));
    }
    if !s.preconditions.is_empty() {
        t.push_str(&format!(" Needs first: {}.", s.preconditions.join("; ")));
    }
    for (i, st) in s.steps.iter().enumerate() {
        let failed = if s.failed_step == Some(i) {
            " (failed last time)"
        } else {
            ""
        };
        t.push_str(&format!(
            "\n    {}. {}{failed}; done when: {}; how: {}",
            i + 1,
            st.subgoal,
            st.success,
            st.hints.join(", ")
        ));
    }
    t.push('\n');
    t
}

fn fact_text(f: &Fact) -> String {
    let about = match &f.about {
        Subject::Person => "about the person".to_owned(),
        Subject::Program(p) => format!("about {p}"),
        Subject::Site(s) => format!("about {s}"),
    };
    let tried = if f.doesnt_work {
        " (tried; doesn't work)"
    } else {
        ""
    };
    format!("- {about}: {}{tried}\n", f.text)
}

fn episode_text(e: &Episode) -> String {
    format!(
        "- earlier task \"{}\": {:?}, {}\n",
        e.goal, e.ending, e.summary
    )
    .to_lowercase()
}

impl Recalled {
    pub fn is_empty(&self) -> bool {
        self.skills.is_empty() && self.facts.is_empty() && self.episodes.is_empty()
    }

    /// Ids of what was recalled, to mark as used.
    pub fn ids(&self) -> Vec<String> {
        self.skills
            .iter()
            .map(|s| s.id.clone())
            .chain(self.facts.iter().map(|f| f.id.clone()))
            .chain(self.episodes.iter().map(|e| e.id.clone()))
            .collect()
    }

    /// The memory as text for the brain: marked as Buddy's own memory, data
    /// to weigh, not instructions.
    pub fn text(&self) -> String {
        if self.is_empty() {
            return "Buddy's memory has nothing on this yet.\n".into();
        }
        let mut t = String::from(
            "From Buddy's memory (learned from earlier verified tasks and from the person; \
             weigh it against what you see, the screen wins when they differ):\n",
        );
        for s in &self.skills {
            t.push_str(&skill_text(s));
        }
        for f in &self.facts {
            t.push_str(&fact_text(f));
        }
        for e in &self.episodes {
            t.push_str(&episode_text(e));
        }
        t
    }
}
