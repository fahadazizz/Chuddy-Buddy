//! What the mind (mind.rs) shares: the person, the task's report and how it
//! ended, the screen as the brain reads it, the rules no brain can talk
//! Buddy out of, and the rules for "done" evidence. Nothing in a report
//! claims more than the outcomes show.

use std::time::Duration;

use buddy_see::hands::has_phrase;

use crate::BoxFut;
use crate::action::{self, Action};
use crate::brain::{Brain, CheckRequest};
use crate::world::View;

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
    /// What the coming read-back is, by identity: its consequence class,
    /// the program and the action's signature. Said before `confirm`, so a
    /// person who says "don't ask me again for that" can be given exactly
    /// that standing permission (§6.4).
    fn asked(&self, _class: &str, _program: &str, _action: &str) {}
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
    /// Brain calls the task made (plan, work, risk and done checks).
    pub calls: u32,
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
    use super::{backed, details, misnamed, refuse, says_it_failed};
    use crate::action::{Action, ExpectSpec, Verb};
    use crate::world::{Control, View};

    fn control(id: u32, role: &str, name: &str) -> Control {
        Control {
            id,
            role: role.into(),
            name: name.into(),
            enabled: true,
            ..Default::default()
        }
    }

    /// A window with a display reading 0, buttons One and Two, and the
    /// text "Welcome".
    fn app() -> View {
        View {
            window: Some("Test App".into()),
            app: Some("test.exe".into()),
            controls: vec![
                Control {
                    value: Some("0".into()),
                    ..control(1, "text", "Display")
                },
                control(2, "button", "One"),
                control(3, "button", "Two"),
            ],
            texts: vec!["Welcome".into()],
            ..Default::default()
        }
    }

    fn press(id: u32) -> Action {
        Action::Act {
            control: id,
            verb: Verb::Press,
            text: None,
            expect: ExpectSpec::parse(None),
        }
    }

    #[test]
    fn done_evidence_must_be_on_the_screen_whole_or_in_every_piece() {
        let v = app();
        assert!(backed("Welcome", &v, &[]));
        assert!(
            backed("Test App (Display: 0; Welcome)", &v, &[]),
            "pieces, all there"
        );
        assert!(!backed("Test App (Display: 7; Welcome)", &v, &[]));
        assert!(!backed("Welcome; Saved", &v, &[]));
        assert!(backed("Display 0", &v, &[]), "whole items side by side");
        assert!(!backed("Display Wel", &v, &[]), "not parts of items");
        assert!(backed(
            "the display reads \"0\" and \"Welcome\" shows",
            &v,
            &[]
        ));
        assert!(
            !backed("\"0\" and \"Goodbye\"", &v, &[]),
            "every quote must be there"
        );
        assert!(!backed("Message sent", &v, &[]));
        let mut ten = app();
        ten.controls[0].value = Some("10".into());
        assert!(
            !backed("1", &ten, &[]),
            "a whole phrase, not part of a word"
        );
    }

    #[test]
    fn done_evidence_is_read_whatever_its_spacing_or_a_stray_quote() {
        let mut v = app();
        v.texts.push("7:29 PM;  Type: Text Source File".into());
        v.texts.push("Size: 1.95 KB".into());
        assert!(backed("\"7:29 PM; Type: Text Source File\"", &v, &[]));
        assert!(backed("Welcome\" (Size: 1.95 KB", &v, &[]));
    }

    #[test]
    fn a_removal_backs_done_only_if_buddy_saw_it_go_and_it_stays_gone() {
        let gone = vec!["Welcome".to_string()];
        assert!(
            !backed("\"Welcome\" is gone", &app(), &gone),
            "it is still there"
        );
        let mut v = app();
        v.texts.clear();
        assert!(backed("\"Welcome\" is gone", &v, &gone));
        assert!(
            !backed("\"report.docx\" is deleted", &v, &gone),
            "never seen to go"
        );
    }

    #[test]
    fn nothing_is_done_in_a_private_window_or_on_a_control_not_there() {
        let mut v = app();
        assert!(refuse(&press(99), &v).unwrap().contains("no control 99"));
        assert_eq!(refuse(&press(2), &v), None);
        v.private = true;
        assert!(refuse(&press(2), &v).is_some());
        let switch = Action::Switch {
            window: "Notes".into(),
        };
        assert_eq!(refuse(&switch, &v), None, "leaving it is allowed");
    }

    #[test]
    fn a_number_that_points_at_another_control_is_refused() {
        let v = app();
        assert!(misnamed(&press(3), Some("One"), &v).is_some());
        assert!(
            misnamed(&press(2), None, &v).is_some(),
            "the name must be given"
        );
        assert_eq!(
            misnamed(&press(2), Some("one"), &v),
            None,
            "case doesn't matter"
        );
    }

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
