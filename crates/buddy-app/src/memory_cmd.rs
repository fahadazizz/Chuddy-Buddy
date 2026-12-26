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
}

fn line(s: &str, n: usize) -> String {
    let one = s.replace('\n', " ");
    if one.chars().count() > n {
        format!("{}…", one.chars().take(n).collect::<String>())
    } else {
        one
    }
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
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("buddy: {e}");
            ExitCode::from(1)
        }
    }
}
