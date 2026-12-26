//! `buddy memory`: the person sees, corrects and erases what Buddy remembers
//! (PLAN.md §5.4).

use std::process::ExitCode;

use buddy_memory::{Memory, NewFact, Source, Subject};

/// Episodes are kept this many days; what they taught lives on.
pub const RETENTION_DAYS: u64 = 30;

#[derive(Debug, clap::Subcommand)]
pub enum MemoryAction {
    /// List what Buddy remembers: facts, skills, permissions, recent tasks.
    List,
    /// Show one memory in full.
    Show { id: String },
    /// Tell Buddy something about you, in your words.
    Remember {
        text: String,
        /// Keep it on this PC; send it to the brain only when a task needs it.
        #[arg(long)]
        private: bool,
    },
    /// Replace a fact with your own words.
    Correct { id: String, text: String },
    /// Forget one memory, everywhere it is used.
    Forget { id: String },
    /// Erase everything Buddy remembers.
    ForgetEverything {
        /// Required: the erase can't be undone.
        #[arg(long)]
        yes: bool,
    },
    /// Let Buddy do something without asking each time.
    Allow {
        /// What it covers, in your words.
        covers: String,
        /// The kind of consequence: destructive, outbound, money or privileged.
        #[arg(long)]
        class: String,
        /// Only in these programs (process names); all if none.
        #[arg(long)]
        program: Vec<String>,
    },
    /// Learn now from finished tasks not learned from yet (one brain call
    /// each): draft skills, refined skills, facts about programs.
    Learn {
        /// The brain: `live:<model>` or an Interactions model ID.
        #[arg(long, default_value = "live:gemini-4-live")]
        brain: String,
        /// At most this many tasks.
        #[arg(long, default_value_t = 3)]
        max: usize,
    },
    /// Correct Buddy in your own words, about its last task or what it
    /// remembers ("don't do it that way", "my report is D:\x.docx").
    Tell {
        words: String,
        #[arg(long, default_value = "live:gemini-4-live")]
        brain: String,
    },
}

fn line(s: &str, n: usize) -> String {
    let one = s.replace('\n', " ");
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else {
        one
    }
}

/// One writer at a time: a task (from its start until it has learned) or
/// a voice tool holds this while it uses the memory store.
pub static IN_USE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// The person's memory store, at its usual place.
pub fn open_default() -> Result<Memory, String> {
    let dir = Memory::default_dir().ok_or("%LOCALAPPDATA% is not set")?;
    Memory::open(&dir, RETENTION_DAYS).map_err(|e| e.to_string())
}

/// What a learning run did, for the console.
pub fn print_learned(l: &buddy_task::learning::Learned) {
    println!(
        "Learned from {} task(s) in {} brain call(s), {} tokens in, {} out.",
        l.episodes, l.calls, l.tokens_in, l.tokens_out
    );
    println!("  new draft skills: {:?}", l.skills_added);
    println!("  skills with another verified instance: {:?}", l.instances);
    println!("  refined skills: {:?}", l.refined);
    println!("  facts: {:?}", l.facts);
    for d in &l.dropped {
        println!("  not kept: {}", line(d, 140));
    }
}

/// The brain and a runtime, from the stored key.
fn brain_and_runtime(spec: &str) -> Option<(Box<dyn buddy_task::Brain>, tokio::runtime::Runtime)> {
    let usage = crate::known_folder("LOCALAPPDATA", &["Buddy", "usage.json"])
        .inspect_err(|e| eprintln!("buddy: {e}"))
        .ok()?;
    let (key, rt) = crate::voice::key_and_runtime()?;
    Some((crate::task::brain(spec, key.expose(), &usage), rt))
}

pub fn run(action: MemoryAction) -> ExitCode {
    let Some(dir) = Memory::default_dir() else {
        eprintln!("buddy: %LOCALAPPDATA% is not set");
        return ExitCode::from(1);
    };
    let mut m = match Memory::open(&dir, RETENTION_DAYS) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("buddy: {e}");
            return ExitCode::from(1);
        }
    };
    let r = match action {
        MemoryAction::List => {
            println!("Buddy's memory ({}):", m.dir().display());
            println!("Facts ({}):", m.facts().len());
            for f in m.facts() {
                let about = match &f.about {
                    Subject::Person => "you".to_owned(),
                    Subject::Program(p) | Subject::Site(p) => p.clone(),
                };
                let private = if f.private { ", private" } else { "" };
                println!("  {}  [{about}{private}] {}", f.id, line(&f.text, 90));
            }
            println!("Skills ({}):", m.skills().len());
            for s in m.skills() {
                println!(
                    "  {}  [{:?}, v{}, {} of {} uses ok] {}",
                    s.id,
                    s.status,
                    s.version,
                    s.successes,
                    s.uses + 1,
                    line(&s.name, 70)
                );
            }
            println!("Permissions ({}):", m.permissions().len());
            for p in m.permissions() {
                println!("  {}  [{}] {}", p.id, p.class, line(&p.covers, 80));
            }
            println!("Recent tasks ({} kept):", m.episodes().len());
            for e in m.episodes().iter().rev().take(10) {
                println!("  {}  [{:?}] {}", e.id, e.ending, line(&e.goal, 80));
            }
            Ok(())
        }
        MemoryAction::Show { id } => {
            let json = m
                .facts()
                .iter()
                .find(|f| f.id == id)
                .map(serde_json::to_string_pretty)
                .or_else(|| {
                    m.skills()
                        .iter()
                        .find(|s| s.id == id)
                        .map(serde_json::to_string_pretty)
                })
                .or_else(|| {
                    m.permissions()
                        .iter()
                        .find(|p| p.id == id)
                        .map(serde_json::to_string_pretty)
                })
                .or_else(|| {
                    m.episodes()
                        .iter()
                        .find(|e| e.id == id)
                        .map(serde_json::to_string_pretty)
                });
            match json {
                Some(Ok(j)) => {
                    println!("{j}");
                    Ok(())
                }
                _ => Err(buddy_memory::MemoryError::Unknown(id)),
            }
        }
        MemoryAction::Remember { text, private } => m
            .add_fact(NewFact {
                about: Subject::Person,
                text,
                source: Source::Person,
                private,
                doesnt_work: false,
            })
            .map(|id| println!("Remembered ({id}).")),
        MemoryAction::Correct { id, text } => {
            m.correct(&id, &text).map(|()| println!("Corrected."))
        }
        MemoryAction::Forget { id } => m.forget(&id).map(|()| println!("Forgotten.")),
        MemoryAction::ForgetEverything { yes } => {
            if !yes {
                eprintln!(
                    "buddy: this erases all of Buddy's memory and can't be undone; add --yes"
                );
                return ExitCode::from(1);
            }
            m.forget_everything()
                .map(|()| println!("Everything forgotten."))
        }
        MemoryAction::Allow {
            covers,
            class,
            program,
        } => {
            const CLASSES: [&str; 4] = ["destructive", "outbound", "money", "privileged"];
            if !CLASSES.contains(&class.as_str()) {
                eprintln!("buddy: --class must be one of {}", CLASSES.join(", "));
                return ExitCode::from(1);
            }
            m.allow(&covers, &class, program, None)
                .map(|id| println!("Allowed ({id})."))
        }
        MemoryAction::Learn { brain, max } => {
            let Some((brain, rt)) = brain_and_runtime(&brain) else {
                return ExitCode::from(1);
            };
            let l = rt.block_on(buddy_task::learning::distill(brain.as_ref(), &mut m, max));
            print_learned(&l);
            Ok(())
        }
        MemoryAction::Tell { words, brain } => {
            let Some((brain, rt)) = brain_and_runtime(&brain) else {
                return ExitCode::from(1);
            };
            let c = rt.block_on(buddy_task::learning::correct(
                brain.as_ref(),
                &mut m,
                &words,
            ));
            println!("  about you (private): {:?}", c.person_facts);
            println!("  facts corrected: {:?}", c.fixed_facts);
            println!("  skills retired: {:?}", c.retired_skills);
            println!("  ways that don't work: {:?}", c.doesnt_work);
            for d in &c.dropped {
                println!("  not kept: {}", line(d, 140));
            }
            Ok(())
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("buddy: {e}");
            ExitCode::from(1)
        }
    }
}
