//! `buddy task`: M4's task engine from the command line: one typed goal on
//! the real PC (`run`), or the benchmark (`bench`, bench.rs). The person's
//! side (consent, questions) is scripted by flags, so runs repeat without
//! voice; by voice it goes through Live (M4 step 5).

use std::path::Path;
use std::process::ExitCode;
use std::sync::Mutex;

use buddy_task::brains::{InteractionsBrain, LiveBrain};
use buddy_task::real::RealWorld;
use buddy_task::{BoxFut, Brain, MindLimits, Person, TaskReport};

/// The brain named by `spec`: `live:<model>` or an Interactions model ID.
pub fn brain(spec: &str, key: &str, usage_file: &Path) -> Box<dyn Brain> {
    match spec.strip_prefix("live:") {
        Some(model) => Box::new(LiveBrain {
            model: model.into(),
            key: key.into(),
            usage_file: usage_file.into(),
        }),
        None => Box::new(InteractionsBrain {
            model: spec.into(),
            key: key.into(),
            thinking: "low".into(),
        }),
    }
}

/// The person, scripted: a fixed answer to every read-back, and answers to
/// questions in order. Everything asked is recorded and printed.
#[derive(Debug, Default)]
pub struct Scripted {
    pub yes: bool,
    pub answers: Mutex<Vec<String>>,
    pub quiet: bool,
}

impl Person for Scripted {
    fn ask<'a>(&'a self, q: &'a str) -> BoxFut<'a, Option<String>> {
        let a = {
            let mut v = self.answers.lock().unwrap_or_else(|p| p.into_inner());
            (!v.is_empty()).then(|| v.remove(0))
        };
        if !self.quiet {
            println!(
                "  Buddy asks: {q}\n  answer: {}",
                a.as_deref().unwrap_or("(none)")
            );
        }
        Box::pin(async move { a })
    }
    fn confirm<'a>(&'a self, r: &'a str) -> BoxFut<'a, bool> {
        if !self.quiet {
            println!(
                "  Buddy asks first: {r}? -> {}",
                if self.yes { "yes" } else { "no" }
            );
        }
        let y = self.yes;
        Box::pin(async move { y })
    }
    fn progress(&self, line: &str) {
        if !self.quiet {
            println!("  ({line})");
        }
    }
}

pub fn print_report(r: &TaskReport) {
    for s in &r.steps {
        println!(
            "  {:>2}. [{}] {} {}{}  ({} ms brain, {} ms act)",
            s.n,
            s.result,
            s.asked,
            s.target
                .as_deref()
                .map(|t| format!("on {t} "))
                .unwrap_or_default(),
            if s.detail.is_empty() {
                String::new()
            } else {
                format!("-> {}", clip(&s.detail, 160))
            },
            s.brain_ms,
            s.act_ms
        );
    }
    println!(
        "  END: {} | {} steps | {} brain calls | {:.1} s | tokens in {} out {}{}",
        r.end.kind(),
        r.steps.len(),
        r.calls,
        r.elapsed.as_secs_f64(),
        r.tokens_in,
        r.tokens_out,
        if r.estimated_steps > 0 {
            format!(" ({} steps estimated)", r.estimated_steps)
        } else {
            String::new()
        }
    );
    println!("  Buddy says: {}", r.spoken());
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_owned()
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    goal: &str,
    brain_spec: &str,
    images: bool,
    yes: bool,
    answers: Vec<String>,
    private: &[String],
    usage_file: &Path,
    no_memory: bool,
) -> ExitCode {
    let mut memory = if no_memory {
        None
    } else {
        match crate::memory_cmd::open_default() {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("buddy: memory: {e}");
                return ExitCode::FAILURE;
            }
        }
    };
    let Some((key, rt)) = crate::voice::key_and_runtime() else {
        return ExitCode::FAILURE;
    };
    let brain = brain(brain_spec, key.expose(), usage_file);
    let person = Scripted {
        yes,
        answers: Mutex::new(answers),
        quiet: false,
    };
    println!(
        "Task: {goal}  (brain {}, images {})",
        brain.name(),
        if images { "on" } else { "off" }
    );
    let halt = buddy_win::halt::Mark::now();
    let eyes = buddy_see::Eyes::with_privacy(private);
    let mut world = RealWorld::new(eyes, halt, images);
    let _one_writer = crate::memory_cmd::IN_USE
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    let r = rt.block_on(buddy_task::run_mind(
        goal,
        brain.as_ref(),
        &mut world,
        &person,
        memory.as_mut(),
        MindLimits::default(),
        &move || halt.stopped(),
    ));
    print_report(&r);
    // Learning, after the report (§5.2: off the task's critical path).
    if let Some(m) = memory.as_mut() {
        let l = rt.block_on(buddy_task::learning::distill(brain.as_ref(), m, 1));
        crate::memory_cmd::print_learned(&l);
    }
    ExitCode::SUCCESS
}
