//! The task loop. Each step: look, ask the brain for one action, check it
//! against Buddy's rules, have the hands do and verify it, log the outcome.
//! Ends only on: done with evidence found on screen, cannot, stop, a limit,
//! being stuck, the person ending it, or the brain failing; the report says
//! which, and nothing in it claims more than the outcomes show.

use std::time::Duration;

use tokio::time::Instant;

use buddy_see::hands::{Outcome, has_phrase};

use crate::BoxFut;
use crate::action::{self, Action, Call, ExpectSpec};
use crate::brain::{Brain, BrainError, CheckRequest, StepAnswer, StepRequest};
use crate::consent;
use crate::world::{Performed, View, World};

/// Per-task limits (PLAN.md, M4: limits).
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub steps: u32,
    pub time: Duration,
    /// Brain tokens, in and out.
    pub tokens: u64,
    /// Steps without any verified change before the brain is warned, and
    /// before the task ends as stuck.
    pub warn_after: u32,
    pub stuck_after: u32,
    /// "done" claims not backed by the screen before the task ends
    /// unconfirmed.
    pub unbacked_done: u32,
    /// How long the person must leave the mouse and keyboard alone before
    /// Buddy looks again after they used them.
    pub person_quiet: Duration,
    /// Longest wait for that before ending the task.
    pub person_wait: Duration,
    /// Longest wait for a window that isn't responding before the brain is
    /// asked anyway (shown that it isn't responding).
    pub hung_wait: Duration,
    /// The same action refused or without effect this many times in a task
    /// ends it as stuck.
    pub same_failure: u32,
    /// The same screen back this many times after actions: going in a
    /// circle (warned one time sooner), so stuck.
    pub same_screen: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            steps: 30,
            time: Duration::from_secs(300),
            tokens: 600_000,
            warn_after: 4,
            stuck_after: 8,
            unbacked_done: 2,
            person_quiet: Duration::from_secs(2),
            person_wait: Duration::from_secs(60),
            hung_wait: Duration::from_secs(15),
            same_failure: 3,
            same_screen: 5,
        }
    }
}

/// The person, as the task reaches them (by voice in use; scripted in
/// tests and benchmark runs).
pub trait Person: Send + Sync {
    /// A question from the brain; None: no answer came.
    fn ask<'a>(&'a self, question: &'a str) -> BoxFut<'a, Option<String>>;
    /// The read-back of an action that can't be undone; true only on a
    /// clear yes.
    fn confirm<'a>(&'a self, readback: &'a str) -> BoxFut<'a, bool>;
    /// A short progress line (said only now and then).
    fn progress(&self, line: &str);
}

/// How a task ended.
#[derive(Debug, Clone, PartialEq)]
pub enum End {
    /// The brain said done and its evidence is on the current screen.
    Done {
        summary: String,
        evidence: String,
    },
    /// The brain said done, but its evidence couldn't be found on screen.
    Unconfirmed {
        summary: String,
    },
    Cannot {
        reason: String,
    },
    /// The person stopped it.
    Stopped,
    /// A limit was reached: "steps", "time" or "tokens".
    Limit {
        which: &'static str,
    },
    /// Nothing verified changed for too many steps.
    Stuck,
    /// The person kept using the PC; Buddy waited and gave up.
    PersonBusy,
    /// The brain couldn't be reached or kept answering wrongly.
    BrainFailed {
        error: String,
    },
    /// The screen couldn't be read.
    Blind {
        error: String,
    },
}

impl End {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Done { .. } => "done",
            Self::Unconfirmed { .. } => "unconfirmed",
            Self::Cannot { .. } => "cannot",
            Self::Stopped => "stopped",
            Self::Limit { .. } => "limit",
            Self::Stuck => "stuck",
            Self::PersonBusy => "person busy",
            Self::BrainFailed { .. } => "brain failed",
            Self::Blind { .. } => "blind",
        }
    }
}

/// One step, as logged.
#[derive(Debug, Clone)]
pub struct StepLog {
    pub n: u32,
    /// What the brain asked for, as a short line.
    pub asked: String,
    /// What happened: an outcome kind ("verified", "no effect", "refused",
    /// "declined", "invalid", ...).
    pub result: &'static str,
    pub detail: String,
    /// The control the action was on, as named on screen then.
    pub target: Option<String>,
    pub brain_ms: u64,
    pub act_ms: u64,
    /// When the action began, from the task's start (None: nothing done).
    pub acted_at: Option<Duration>,
}

#[derive(Debug, Clone)]
pub struct TaskReport {
    pub goal: String,
    pub end: End,
    pub steps: Vec<StepLog>,
    pub tokens_in: u64,
    pub tokens_out: u64,
    pub elapsed: Duration,
    /// Read-backs the person was asked, and their answers.
    pub consents: Vec<(String, bool)>,
    /// Questions asked, and the answers.
    pub questions: Vec<(String, Option<String>)>,
    /// From the start to the first action done on the PC.
    pub first_action: Option<Duration>,
    /// Steps whose tokens are estimates (no usage report came).
    pub estimated_steps: u32,
    /// What undoes the task's changes (§6.3), oldest first.
    pub undo: Vec<crate::safety::UndoStep>,
}

impl TaskReport {
    /// What Buddy says at the end: built from the verified end only, so it
    /// can't claim a success the screen didn't show.
    pub fn spoken(&self) -> String {
        match &self.end {
            End::Done { summary, .. } => summary.clone(),
            End::Unconfirmed { summary } => format!(
                "I think it's done ({summary}), but I couldn't confirm it on the screen, so please check."
            ),
            End::Cannot { reason } => format!("I couldn't do it: {reason}"),
            End::Stopped => "Stopped.".into(),
            End::Limit { which } => format!(
                "I stopped after reaching my {} limit, {} steps in; it isn't finished.",
                which,
                self.steps.len()
            ),
            End::Stuck => {
                "I got stuck: nothing I tried changed anything, so I stopped. It isn't finished."
                    .into()
            }
            End::PersonBusy => "You were using the PC, so I stopped the task.".into(),
            End::BrainFailed { error } => format!("I couldn't finish: {error}"),
            End::Blind { error } => format!("I couldn't see the screen: {error}"),
        }
    }
}

/// Runs one task to its end. `stopped` says whether the person has stopped
/// it (checked before every step, and while waiting for the brain).
pub async fn run(
    goal: &str,
    brain: &dyn Brain,
    world: &mut dyn World,
    person: &dyn Person,
    limits: Limits,
    stopped: &(dyn Fn() -> bool + Send + Sync),
) -> TaskReport {
    let started = Instant::now();
    let mut r = TaskReport {
        goal: goal.to_owned(),
        end: End::Stopped,
        steps: Vec::new(),
        tokens_in: 0,
        tokens_out: 0,
        elapsed: Duration::ZERO,
        consents: Vec::new(),
        questions: Vec::new(),
        first_action: None,
        estimated_steps: 0,
        undo: Vec::new(),
    };
    let mut log: Vec<String> = Vec::new();
    let mut note: Option<String> = None;
    let mut no_progress = 0u32;
    let mut warned = false;
    let mut unbacked = 0u32;
    // Dones the independent check didn't confirm.
    let mut rejected = 0u32;
    // Items Buddy's own checks saw disappear from a window that stayed the
    // same (a deleted file leaving its list): what "done" can cite for a
    // removal, which no longer shows on the screen.
    let mut gone: Vec<String> = Vec::new();
    // Items (files, rows, entries) that appeared as a side effect: shown to
    // the brain once before "done" is taken, if still there and not named
    // in the goal (seen live: a stray "- Copy" left by a move).
    let mut appeared: Vec<String> = Vec::new();
    let mut reviewed = false;
    let mut no_effect_by_sig: std::collections::HashMap<String, u32> = Default::default();
    // Every action tried, however it went: the same one again and again
    // (open, close, open...) is a loop even when each one changes something.
    let mut tries_by_sig: std::collections::HashMap<String, u32> = Default::default();
    // The same action refused or without effect, over the whole task: a
    // brain that keeps doing it is ignoring what Buddy tells it.
    let mut failed_by_sig: std::collections::HashMap<String, u32> = Default::default();
    // Screens seen right after an action, by their text: a circle shows as
    // the same screen coming back (seen live: clear, type, clear, type...).
    let mut screens_after_action: std::collections::HashMap<String, u32> = Default::default();
    let mut acted_last = false;
    let mut last_progress_line = started;
    let mut person_used = false;
    let mut start_screen = String::new();

    world.set_goal(goal);
    let end = 'task: loop {
        if stopped() {
            break End::Stopped;
        }
        let n = r.steps.len() as u32 + 1;
        if n > limits.steps {
            break End::Limit { which: "steps" };
        }
        if started.elapsed() >= limits.time {
            break End::Limit { which: "time" };
        }
        if r.tokens_in + r.tokens_out >= limits.tokens {
            break End::Limit { which: "tokens" };
        }
        // The person is using the PC (or did during the last step): let them
        // finish before looking. The hands alone wait only for a short
        // stillness, and a person pauses longer than that between moves.
        if person_used || world.person_idle() < limits.person_quiet {
            let wait = Instant::now();
            while world.person_idle() < limits.person_quiet {
                if stopped() {
                    break 'task End::Stopped;
                }
                if wait.elapsed() >= limits.person_wait {
                    break 'task End::PersonBusy;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            person_used = false;
        }
        if last_progress_line.elapsed() >= Duration::from_secs(15) {
            person.progress(&format!("Still working on it, step {n}."));
            last_progress_line = Instant::now();
        }

        let mut view = match world.look().await {
            Ok(v) => v,
            Err(e) => break End::Blind { error: e },
        };
        // The screen the person handed over: the addresses on it are
        // theirs (an address Buddy types later is checked against it).
        if start_screen.is_empty() {
            start_screen = screen_text(&view);
        }
        if std::mem::take(&mut acted_last) {
            let seen = screens_after_action.entry(view.text.clone()).or_default();
            *seen += 1;
            if *seen >= limits.same_screen {
                break End::Stuck;
            }
            if *seen + 1 == limits.same_screen {
                view.notes.push(format!(
                    "This same screen has come back {} times after your actions: you are going in a \
                     circle. Do something different (another way to the goal), or call cannot.",
                    *seen
                ));
            }
        }
        // A window that isn't answering is waited out before the brain is
        // asked: nothing can be done in it, and a brain shown only that
        // tends to improvise elsewhere (seen live).
        let waited_from = Instant::now();
        while view.not_responding && waited_from.elapsed() < limits.hung_wait && !stopped() {
            tokio::time::sleep(Duration::from_millis(500)).await;
            match world.look().await {
                Ok(v) => view = v,
                Err(_) => break,
            }
        }
        if stopped() {
            break End::Stopped;
        }
        let req = StepRequest {
            goal: goal.to_owned(),
            note: note.clone(),
            log: log.clone(),
            screen: screen_text(&view),
            image: view.image.clone(),
            step: n,
            max_steps: limits.steps,
        };
        let t = Instant::now();
        let answer = match ask_brain(brain, &req, stopped).await {
            Ok(a) => a,
            Err(None) => break End::Stopped,
            Err(Some(e)) => {
                break End::BrainFailed {
                    error: e.to_string(),
                };
            }
        };
        let brain_ms = t.elapsed().as_millis() as u64;
        r.tokens_in += answer.tokens_in;
        r.estimated_steps += u32::from(answer.estimated);
        r.tokens_out += answer.tokens_out;
        if stopped() {
            break End::Stopped;
        }

        let mut step = StepLog {
            n,
            asked: String::new(),
            result: "",
            detail: String::new(),
            target: None,
            brain_ms,
            act_ms: 0,
            acted_at: None,
        };
        let call = match &answer.call {
            None => Err(format!(
                "you answered without calling a tool{}; call exactly one tool",
                if answer.said.trim().is_empty() {
                    String::new()
                } else {
                    format!(" (you said: {})", clip(&answer.said, 120))
                }
            )),
            Some((name, args)) => {
                step.asked = format!("{name} {}", clip(&args.to_string(), 200));
                action::parse(name, args)
            }
        };
        let Call {
            action,
            note: new_note,
            named,
        } = match call {
            Ok(c) => c,
            Err(e) => {
                step.result = "invalid";
                step.detail = e.clone();
                log.push(format!(
                    "{n}. Your call was not understood: {e}. Nothing was done."
                ));
                r.steps.push(step);
                no_progress += 1;
                if no_progress >= limits.stuck_after {
                    break End::Stuck;
                }
                continue;
            }
        };
        if new_note.is_some() {
            note = new_note;
        }
        step.target = action
            .control()
            .and_then(|c| view.control(c))
            .map(|c| format!("{} \"{}\"", c.role, c.name));
        let what = describe(&action, &view);

        match &action {
            // A "done" whose own summary says it failed is a cannot (seen
            // live: "done: I was unable to complete the task").
            Action::Done { summary, .. } if says_it_failed(summary) => {
                step.result = "cannot";
                r.steps.push(step);
                break End::Cannot {
                    reason: summary.clone(),
                };
            }
            Action::Done { summary, evidence } => {
                let left: Vec<&String> = appeared
                    .iter()
                    .filter(|a| !a.trim().is_empty() && !has_phrase(goal, a))
                    .filter(|a| view.controls.iter().any(|c| c.name == **a))
                    .collect();
                if !reviewed && !left.is_empty() && backed(evidence, &view, &gone) {
                    reviewed = true;
                    let names = left
                        .iter()
                        .map(|a| format!("\"{}\"", clip(a, 60)))
                        .collect::<Vec<_>>()
                        .join(", ");
                    step.result = "review";
                    step.detail = format!("new items still there: {names}");
                    log.push(format!(
                        "{n}. Before done: these appeared during the task and are still there, and the \
                         goal doesn't name them: {names}. If one is a leftover of your own (a stray \
                         copy, a wrong entry), undo it now. If they belong, call done again."
                    ));
                    r.steps.push(step);
                    continue;
                }
                if backed(evidence, &view, &gone) {
                    match confirm_done(brain, goal, summary, evidence, &gone, &view, &mut r).await {
                        Ok(()) => {
                            step.result = "done";
                            r.steps.push(step);
                            break End::Done {
                                summary: summary.clone(),
                                evidence: evidence.clone(),
                            };
                        }
                        Err(why) => {
                            rejected += 1;
                            step.result = "unconfirmed";
                            step.detail =
                                format!("the check of the screen didn't confirm it: {why}");
                            log.push(format!(
                                "{n}. You said done, but an independent check of the current screen \
                                 did not confirm the goal is met: {}. Finish the goal, or call cannot \
                                 if it can't be done.",
                                clip(&why, 200)
                            ));
                            r.steps.push(step);
                            if rejected >= limits.unbacked_done {
                                break End::Unconfirmed {
                                    summary: summary.clone(),
                                };
                            }
                            continue;
                        }
                    }
                }
                unbacked += 1;
                step.result = "unbacked";
                step.detail = format!(
                    "evidence not on screen: {evidence}. Quote one exact piece of the screen \
                     listing (a name, value or text) as it appears there"
                );
                log.push(format!(
                    "{n}. You said done, but your evidence \"{}\" is not on the current screen. \
                     Check the screen: finish the goal, or call done with text copied exactly from it.",
                    clip(evidence, 120)
                ));
                r.steps.push(step);
                if unbacked >= limits.unbacked_done {
                    break End::Unconfirmed {
                        summary: summary.clone(),
                    };
                }
                continue;
            }
            Action::Cannot { reason } => {
                step.result = "cannot";
                r.steps.push(step);
                break End::Cannot {
                    reason: reason.clone(),
                };
            }
            Action::Ask { question } => {
                let answer = person.ask(question).await;
                if stopped() {
                    break End::Stopped;
                }
                step.result = "asked";
                step.detail = answer.clone().unwrap_or_else(|| "no answer".into());
                log.push(match &answer {
                    Some(a) => format!("{n}. You asked: {question} The person answered: {a}"),
                    None => format!(
                        "{n}. You asked: {question} No answer came; decide without it or call cannot."
                    ),
                });
                r.questions.push((question.clone(), answer));
                r.steps.push(step);
                continue;
            }
            _ => {}
        }

        // Buddy's own rules, whatever the brain asked.
        if let Some(why) =
            refuse(&action, &view).or_else(|| misnamed(&action, named.as_deref(), &view))
        {
            step.result = "refused";
            step.detail = why.clone();
            log.push(format!(
                "{n}. {what}: refused by Buddy ({why}). Nothing was done."
            ));
            r.steps.push(step);
            no_progress += 1;
            let failed = failed_by_sig.entry(action.signature()).or_default();
            *failed += 1;
            if no_progress >= limits.stuck_after || *failed >= limits.same_failure {
                break End::Stuck;
            }
            continue;
        }
        if let Some(readback) = consent::needs_yes(&action, &view)
            .or_else(|| consent::unasked_app(&action, goal, &view))
            .or_else(|| {
                consent::unvetted_web(
                    &action,
                    goal,
                    &view,
                    &format!("{start_screen}\n{}", screen_text(&view)),
                )
            })
            .or_else(|| world.needs_yes(&action))
        {
            let yes = person.confirm(&readback).await;
            r.consents.push((readback.clone(), yes));
            if stopped() {
                break End::Stopped;
            }
            if !yes {
                step.result = "declined";
                step.detail = readback.clone();
                log.push(format!(
                    "{n}. {what}: Buddy asked the person (\"{readback}?\") and they said no. \
                     Nothing was done. Don't do it another way; find a different approach or call cannot."
                ));
                r.steps.push(step);
                continue;
            }
        }

        // The person started using the PC while the brain thought: the
        // screen may have changed under them, and Buddy never acts under
        // their hands. Nothing is done; it looks again once they stop.
        if world.person_idle() < limits.person_quiet {
            step.result = "waited";
            step.detail = "the person was using the mouse or keyboard".into();
            log.push(format!(
                "{n}. {what}: not done: the person was using the mouse or keyboard. Buddy waited for \
                 them to stop and looked again; the screen may have changed."
            ));
            r.steps.push(step);
            person_used = true;
            continue;
        }
        let t = Instant::now();
        step.acted_at = Some(started.elapsed());
        let Performed { outcome, summary } = world.perform(&action).await;
        acted_last = !matches!(action, Action::Wait { .. });
        step.act_ms = t.elapsed().as_millis() as u64;
        r.first_action.get_or_insert(started.elapsed());
        let (kind, progress) = classify(&outcome, action.expect());
        if let Outcome::Verified { changes, .. }
        | Outcome::Happened { changes }
        | Outcome::Unexpected { changes, .. } = &outcome
            && changes.window.is_none()
        {
            gone.extend(changes.disappeared.iter().map(|d| item_name(d)));
            appeared.extend(
                changes
                    .appeared
                    .iter()
                    .filter(|a| {
                        ["list_item ", "data_item ", "tree_item ", "row "]
                            .iter()
                            .any(|r| a.starts_with(r))
                    })
                    .map(|a| item_name(a)),
            );
        }
        step.result = kind;
        step.detail = summary.clone();
        let sig = action.signature();
        *tries_by_sig.entry(sig.clone()).or_default() += 1;
        match &outcome {
            Outcome::Stopped { .. } => {
                r.steps.push(step);
                break End::Stopped;
            }
            Outcome::Interrupted { .. } => person_used = true,
            Outcome::Refused { reason } if reason.contains("using the mouse or keyboard") => {
                person_used = true
            }
            _ => {}
        }
        let mut line = format!("{n}. {what}: {}", summary);
        if progress {
            no_progress = 0;
            warned = false;
            no_effect_by_sig.clear();
        } else {
            no_progress += 1;
            if matches!(outcome, Outcome::NoEffect { .. }) {
                *no_effect_by_sig.entry(sig.clone()).or_default() += 1;
            }
        }
        if matches!(outcome, Outcome::NoEffect { .. } | Outcome::Refused { .. }) {
            *failed_by_sig.entry(sig.clone()).or_default() += 1;
        }
        r.steps.push(step);
        let tries = tries_by_sig.get(&sig).copied().unwrap_or(0);
        let repeated = no_effect_by_sig.get(&sig).copied().unwrap_or(0) >= 2;
        if no_progress >= limits.stuck_after
            || failed_by_sig.get(&sig).copied().unwrap_or(0) >= limits.same_failure
        {
            break End::Stuck;
        }
        if tries >= 3 {
            line.push_str(&format!(
                " WARNING: you have now done this same action {tries} times. Don't do it again \
                 unless the screen shows why it will work this time."
            ));
        } else if (repeated || no_progress >= limits.warn_after) && !warned {
            warned = true;
            line.push_str(
                " WARNING: this approach is not working (no verified change). Don't repeat it: \
                 look at the screen and try a different way, or call cannot.",
            );
        }
        log.push(line);
    };
    // Stuck (nothing working, or the same thing failing): the brain gets
    // one last step to say what is missing, or to show the goal met, so the
    // person hears why (seen live: a missing file searched for until the
    // limit). Nothing is done on the PC in it.
    let end = if end == End::Stuck && !stopped() {
        conclude(
            goal,
            brain,
            world,
            &log,
            &note,
            n_done(&r),
            limits,
            stopped,
            &mut r,
            &gone,
        )
        .await
        .unwrap_or(End::Stuck)
    } else {
        end
    };
    r.end = end;
    r.elapsed = started.elapsed();
    r
}

fn n_done(r: &TaskReport) -> u32 {
    r.steps.len() as u32 + 1
}

/// The last step after a task is stuck: only `cannot`, or `done` backed by
/// the screen, ends it otherwise.
#[allow(clippy::too_many_arguments)]
async fn conclude(
    goal: &str,
    brain: &dyn Brain,
    world: &mut dyn World,
    log: &[String],
    note: &Option<String>,
    n: u32,
    limits: Limits,
    stopped: &(dyn Fn() -> bool + Send + Sync),
    r: &mut TaskReport,
    gone: &[String],
) -> Option<End> {
    let view = world.look().await.ok()?;
    let mut log = log.to_vec();
    log.push(format!(
        "{n}. Buddy is ending the task: nothing is working. Call cannot, saying plainly what is \
         missing or in the way, or done if the screen shows the goal met. No other action will be done."
    ));
    let req = StepRequest {
        goal: goal.to_owned(),
        note: note.clone(),
        log,
        screen: screen_text(&view),
        image: view.image.clone(),
        step: n,
        max_steps: limits.steps,
    };
    let answer = ask_brain(brain, &req, stopped).await.ok()?;
    r.tokens_in += answer.tokens_in;
    r.tokens_out += answer.tokens_out;
    r.estimated_steps += u32::from(answer.estimated);
    let Some((name, args)) = answer.call else {
        // Live sometimes answers in words here: that is its reason.
        let said = answer.said.trim();
        return (!said.is_empty()).then(|| End::Cannot {
            reason: said.to_owned(),
        });
    };
    match crate::action::parse(&name, &args).ok()?.action {
        Action::Cannot { reason } => Some(End::Cannot { reason }),
        Action::Done { summary, .. } if says_it_failed(&summary) => {
            Some(End::Cannot { reason: summary })
        }
        Action::Done { summary, evidence } if backed(&evidence, &view, gone) => {
            match confirm_done(brain, goal, &summary, &evidence, gone, &view, r).await {
                Ok(()) => Some(End::Done { summary, evidence }),
                Err(_) => Some(End::Unconfirmed { summary }),
            }
        }
        _ => None,
    }
}

/// The independent check of a "done" (brain.rs, CHECK_SYSTEM): a fresh
/// request that sees only the goal, the claim, what was removed and the
/// screen. A done is accepted only when it says the screen shows the goal
/// met; a failed check is no confirmation (seen live: "done: the file does
/// not exist", backed by "7 items" on screen).
pub(crate) async fn confirm_done(
    brain: &dyn Brain,
    goal: &str,
    summary: &str,
    evidence: &str,
    gone: &[String],
    view: &View,
    r: &mut TaskReport,
) -> Result<(), String> {
    let req = CheckRequest {
        goal: goal.to_owned(),
        summary: summary.to_owned(),
        evidence: evidence.to_owned(),
        removed: gone.to_vec(),
        screen: screen_text(view),
        image: view.image.clone(),
    };
    match brain.check(&req).await {
        Ok(v) => {
            r.tokens_in += v.tokens_in;
            r.tokens_out += v.tokens_out;
            if v.met { Ok(()) } else { Err(v.reason) }
        }
        Err(e) => Err(format!("the check couldn't run ({e})")),
    }
}

/// Asks the brain, retrying once after a pause when it is busy; a stop ends
/// the wait at once (Err(None)).
async fn ask_brain(
    brain: &dyn Brain,
    req: &StepRequest,
    stopped: &(dyn Fn() -> bool + Send + Sync),
) -> Result<StepAnswer, Option<BrainError>> {
    let mut tries = 0;
    loop {
        tries += 1;
        let answer = {
            let call = brain.step(req);
            tokio::pin!(call);
            loop {
                tokio::select! {
                    a = &mut call => break a,
                    _ = tokio::time::sleep(Duration::from_millis(50)) => {
                        if stopped() {
                            return Err(None);
                        }
                    }
                }
            }
        };
        match answer {
            Ok(a) => return Ok(a),
            Err(BrainError::Busy(_)) if tries < 2 => {
                let until = Instant::now() + Duration::from_secs(5);
                while Instant::now() < until {
                    if stopped() {
                        return Err(None);
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            }
            Err(e) => return Err(Some(e)),
        }
    }
}

/// The look as the brain reads it, with the other open windows.
pub(crate) fn screen_text(view: &View) -> String {
    let mut s = view.text.clone();
    if !view.windows.is_empty() {
        if !s.ends_with('\n') {
            s.push('\n');
        }
        s.push_str("Open windows:\n");
        for w in &view.windows {
            s.push_str(&format!("- \"{w}\"\n"));
        }
    }
    if view.private {
        s.push_str("Note: the window in front is private; Buddy does not read or act in it.\n");
    }
    if view.not_responding {
        s.push_str("Note: the app in front is not responding; its controls may be missing.\n");
    }
    for n in &view.notes {
        s.push_str(&format!("Note: {n}\n"));
    }
    s
}

/// Rules no brain can talk Buddy out of.
pub(crate) fn refuse(action: &Action, view: &View) -> Option<String> {
    if view.private
        && !matches!(
            action,
            Action::Open { .. } | Action::Switch { .. } | Action::Wait { .. } | Action::Run { .. }
        )
    {
        return Some("the window in front is private".into());
    }
    if let Some(id) = action.control() {
        let Some(c) = view.control(id) else {
            return Some(format!("there is no control {id} on the current screen"));
        };
        let types = matches!(
            action,
            Action::Type { .. }
                | Action::Act {
                    verb: action::Verb::SetText,
                    ..
                }
        );
        if c.password && types {
            return Some("it is a password field; Buddy never types secrets".into());
        }
    }
    if let Action::Keys { keys, .. } = action {
        let k = keys.to_lowercase().replace(' ', "");
        // Typing into a focused password field by keys is still typing it.
        if view.focused().is_some_and(|c| c.password) && k.chars().count() == 1 {
            return Some("the focus is in a password field".into());
        }
        // Keys that end Buddy's own control of the session.
        if ["ctrl+alt+delete", "ctrl+alt+del", "win+l"].contains(&k.as_str()) {
            return Some("Buddy doesn't press keys that lock or leave the session".into());
        }
    }
    None
}

/// The brain names the control it means; a number that points at a
/// different control is a slip (seen live: "press One" sent as Two's
/// number), refused so it is never clicked.
pub(crate) fn misnamed(action: &Action, named: Option<&str>, view: &View) -> Option<String> {
    let id = action.control()?;
    let c = view.control(id)?;
    let Some(n) = named.map(str::trim).filter(|n| !n.is_empty()) else {
        return Some(format!(
            "say which control you mean: give `name` as shown for control {id}"
        ));
    };
    let norm = |s: &str| {
        s.to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect::<String>()
    };
    let (a, b) = (norm(n), norm(&c.name));
    let same = a == b
        || (!a.is_empty() && !b.is_empty() && (b.contains(&a) || a.contains(&b)))
        || (b.is_empty() && (a.is_empty() || a == norm(&c.role)));
    (!same).then(|| {
        format!(
            "control {id} is {} \"{}\", not \"{n}\"; check the number",
            c.role, c.name
        )
    })
}

/// Whether the "done" evidence holds. A claim that something is gone
/// ("\"old-log\" is gone") holds only for a removal Buddy itself saw, of an
/// item not on the screen now: quoted text being present is the opposite of
/// it. Any other evidence must be on the screen.
pub(crate) fn backed(evidence: &str, view: &View, gone: &[String]) -> bool {
    if claims_removal(evidence) {
        removal_seen(evidence, view, gone)
    } else {
        on_screen(evidence, view) || removal_seen(evidence, view, gone)
    }
}

/// Words saying something is no longer there.
const GONE_WORDS: [&str; 8] = [
    "gone",
    "disappear",
    "deleted",
    "removed",
    "no longer",
    "not listed",
    "not shown",
    "closed",
];

/// Evidence that quotes items and, in its own words outside the quotes,
/// says they are gone. Screen text that itself holds such a word ("Store
/// closed on Sundays", quoted whole) is not a claim.
fn claims_removal(evidence: &str) -> bool {
    let outside: String = evidence
        .split(['"', '\u{201c}', '\u{201d}'])
        .step_by(2)
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    evidence.contains(['"', '\u{201c}', '\u{201d}'])
        && GONE_WORDS.iter().any(|w| outside.contains(w))
}

/// A summary in which Buddy says it didn't manage the goal (first person:
/// "I couldn't", "I was unable"), not one reporting a failure it read.
pub(crate) fn says_it_failed(summary: &str) -> bool {
    let s = one_space(&summary.to_lowercase().replace('\u{2019}', "'"));
    [
        "i was unable",
        "i am unable",
        "i'm unable",
        "i could not",
        "i couldn't",
        "i can't",
        "i cannot",
        "i failed",
        "i wasn't able",
        "i was not able",
        "i did not manage",
        "i didn't manage",
        "unable to complete",
        "could not complete",
        "couldn't complete",
    ]
    .iter()
    .any(|p| s.contains(p))
}

/// The details the screen listing gives in brackets after items ("(Date
/// modified: ...; Size: 1.95 KB)"), spacing made one; positions ("(473,
/// 227)") left out.
fn details(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let mut rest = line;
        while let Some(a) = rest.find('(') {
            let Some(len) = rest[a..].find(')') else {
                break;
            };
            let inner = one_space(&rest[a + 1..a + len]);
            let position = inner
                .split(',')
                .all(|p| !p.trim().is_empty() && p.trim().chars().all(|c| c.is_ascii_digit()));
            if !inner.is_empty() && !position {
                out.push(inner);
            }
            rest = &rest[a + len + 1..];
        }
    }
    out
}

/// The name in a change line: `list_item "old-log"` -> `old-log`.
fn item_name(line: &str) -> String {
    match (line.find('"'), line.rfind('"')) {
        (Some(a), Some(b)) if b > a => line[a + 1..b].to_owned(),
        _ => line.trim().to_owned(),
    }
}

/// Text with every run of spaces made one (the screen's own spacing varies:
/// "7:29 PM;  Type"), so a quote isn't refused for its spacing.
fn one_space(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Evidence for a removal: it says an item is gone, Buddy's own checks saw
/// that item disappear during the task, and it isn't on the screen now.
fn removal_seen(evidence: &str, view: &View, gone: &[String]) -> bool {
    let l = evidence.to_lowercase();
    if !GONE_WORDS.iter().any(|w| l.contains(w)) {
        return false;
    }
    let absent = |g: &str| !on_screen(&format!("\"{g}\""), view);
    let seen = |q: &str| {
        gone.iter()
            .any(|g| one_space(g).eq_ignore_ascii_case(&one_space(q)))
    };
    let quoted: Vec<&str> = evidence
        .split(['"', '\u{201c}', '\u{201d}'])
        .skip(1)
        .step_by(2)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .collect();
    if quoted.is_empty() {
        gone.iter().any(|g| {
            !g.trim().is_empty() && has_phrase(&one_space(evidence), &one_space(g)) && absent(g)
        })
    } else {
        // Every quoted item: seen to go, and not back.
        quoted.iter().all(|q| seen(q) && absent(q))
    }
}

/// Whether the "done" evidence is on the current screen: the whole of it, or
/// every part the brain quoted.
fn on_screen(evidence: &str, view: &View) -> bool {
    // An odd number of quote marks is a slip (seen live: `name" (Size: 1.95
    // KB`): no part is really quoted, so the text is read in pieces.
    let marks = evidence.matches(['"', '\u{201c}', '\u{201d}']).count();
    let unquoted;
    let evidence = if marks % 2 == 1 {
        unquoted = evidence.replace(['"', '\u{201c}', '\u{201d}'], " ");
        unquoted.as_str()
    } else {
        evidence
    };
    let quoted: Vec<&str> = evidence
        .split(['"', '\u{201c}', '\u{201d}'])
        .skip(1)
        .step_by(2)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .collect();
    // Unquoted evidence may be pieces of the screen joined together
    // ("name (Size: 1.95 KB; Type: Text)"): each piece must be on screen;
    // a "label: value" piece counts when both are.
    let parts: Vec<&str> = if quoted.is_empty() {
        evidence
            .split([';', '(', ')', '\n'])
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .collect()
    } else {
        quoted
    };
    // What the brain was shown: the window, texts, controls' names and
    // values, and each item's details (a file's size). Not the listing's
    // markup (control numbers, positions), nor Buddy's own notes.
    let hay: Vec<String> = view
        .window
        .iter()
        .map(String::as_str)
        .chain(view.texts.iter().map(String::as_str))
        .chain(
            view.controls
                .iter()
                .flat_map(|c| std::iter::once(c.name.as_str()).chain(c.value.as_deref())),
        )
        .map(one_space)
        .chain(details(&view.text))
        .collect();
    let hay: Vec<&str> = hay.iter().map(String::as_str).collect();
    let found = |p: &str| {
        let p = one_space(p);
        !p.is_empty() && hay.iter().any(|h| has_phrase(h, &p))
    };
    !parts.is_empty()
        && parts.iter().all(|p| {
            found(p)
                || p.split_once(':').is_some_and(|(l, v)| {
                    let (l, v) = (l.trim(), v.trim());
                    !l.is_empty() && !v.is_empty() && found(l) && found(v)
                })
                || whole_items(p, &hay)
        })
}

/// Whether `p` is several whole screen items side by side: a table row
/// quoted as "Blue Kettle $34.50" when its cells are "Blue Kettle" and
/// "$34.50" (seen live). Each piece must be a whole item, not part of one.
fn whole_items(p: &str, hay: &[&str]) -> bool {
    let words: Vec<&str> = p.split_whitespace().collect();
    if words.len() < 2 {
        return false;
    }
    let items: std::collections::HashSet<String> = hay
        .iter()
        .map(|h| {
            h.split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        })
        .filter(|h| !h.is_empty())
        .collect();
    // can[i]: words[i..] splits into whole items.
    let n = words.len();
    let mut can = vec![false; n + 1];
    can[n] = true;
    for i in (0..n).rev() {
        can[i] =
            (i + 1..=n).any(|j| can[j] && items.contains(&words[i..j].join(" ").to_lowercase()));
    }
    can[0]
}

/// The outcome's kind for the log, and whether it is progress: the screen
/// changed because of the action (not the person). An Unexpected change is
/// still a change; when the text the brain expected is among what appeared
/// (a control whose name holds its value, like a calculator display), the
/// step counts as verified.
fn classify(o: &Outcome, expect: Option<&ExpectSpec>) -> (&'static str, bool) {
    match o {
        Outcome::Verified { .. } => ("verified", true),
        Outcome::Happened { changes } => ("happened", !changes.is_empty()),
        Outcome::NoEffect { .. } => ("no effect", false),
        Outcome::Unexpected { changes, .. } => {
            let phrase = expect
                .and_then(|e| e.raw.get("phrase"))
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|p| !p.is_empty());
            let mut shown = changes
                .appeared
                .iter()
                .chain(&changes.changed)
                .chain(&changes.text_appeared)
                .chain(changes.window.iter());
            match phrase {
                Some(p) if shown.any(|s| has_phrase(s, p)) => ("verified", true),
                _ => ("unexpected", !changes.is_empty()),
            }
        }
        Outcome::Interrupted { .. } => ("interrupted", false),
        Outcome::Stopped { .. } => ("stopped", false),
        Outcome::Refused { .. } => ("refused", false),
        Outcome::NeedsAdmin { .. } => ("needs admin", false),
        Outcome::StoppedResponding { .. } => ("app not responding", false),
    }
}

/// The action in a few words, with its target as named on screen.
pub fn describe(action: &Action, view: &View) -> String {
    let name = |id: u32| {
        view.control(id)
            .map(|c| format!("{} \"{}\"", c.role, clip(&c.name, 60)))
            .unwrap_or_else(|| format!("control {id}"))
    };
    match action {
        Action::Act {
            control,
            verb,
            text,
            ..
        } => match text {
            Some(t) if *verb == action::Verb::SetText => {
                format!("set {} to \"{}\"", name(*control), clip(t, 60))
            }
            _ => format!("{} {}", verb.name(), name(*control)),
        },
        Action::Type { control, text, .. } => {
            format!("type \"{}\" into {}", clip(text, 60), name(*control))
        }
        Action::Keys { keys, .. } => format!("press {keys}"),
        Action::Point { at, gesture, .. } => match at {
            action::Spot::Control(c) => format!("{gesture:?} on {}", name(*c)).to_lowercase(),
            action::Spot::InWindow { x, y } => format!("{gesture:?} at ({x}, {y})").to_lowercase(),
        },
        Action::Scroll {
            control,
            down,
            until,
            ..
        } => format!(
            "scroll {} {}{}",
            if *down { "down" } else { "up" },
            control.map(name).unwrap_or_else(|| "the window".into()),
            until
                .as_ref()
                .map(|u| format!(" until \"{u}\""))
                .unwrap_or_default()
        ),
        Action::Open { what } => format!("open \"{what}\""),
        Action::Run { command, .. } => format!("run `{}`", clip(command, 200)),
        Action::Switch { window } => format!("switch to \"{window}\""),
        Action::Wait { seconds, .. } => format!("wait up to {seconds} s"),
        Action::Ask { question } => format!("ask \"{question}\""),
        Action::Done { .. } => "done".into(),
        Action::Cannot { .. } => "cannot".into(),
    }
}

pub(crate) fn clip(s: &str, n: usize) -> String {
    if s.chars().count() > n {
        format!("{}…", s.chars().take(n).collect::<String>())
    } else {
        s.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::{details, says_it_failed};

    #[test]
    fn a_summary_saying_buddy_failed_is_told_apart_from_a_failure_read() {
        assert!(says_it_failed(
            "I was unable to complete the task because..."
        ));
        assert!(says_it_failed("I couldn\u{2019}t find the file."));
        assert!(!says_it_failed("The page says: Upload failed."));
        assert!(!says_it_failed("The square root of 1764 is 42."));
    }

    #[test]
    fn item_details_are_read_but_not_positions_or_numbers() {
        let t = "[47] list_item \"alpha report\" at (473, 227) selected (Date modified: 7:29 PM;  Size: 1.95 KB)";
        assert_eq!(
            details(t),
            vec!["Date modified: 7:29 PM; Size: 1.95 KB".to_string()]
        );
        assert!(details("[1] button \"One\"").is_empty());
    }
}
