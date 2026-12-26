//! The real world: M2's eyes and hands on this PC, plus the M4 hands that
//! act between windows (open, switch, wait). Every action goes through the
//! hands' own checks (presence, privacy, administrator windows, hung apps,
//! the stop line) and comes back with their verified outcome.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use buddy_see::gesture::{Gesture as G, Target};
use buddy_see::hands::{self, Changes, Outcome, Report, has_phrase};
use buddy_see::{Eyes, Observation, Options, marks};
use buddy_win::halt::Mark;
use buddy_win::pointer::Button;

use crate::BoxFut;
use crate::action::{Action, ExpectSpec, Gesture, Spot, Verb};
use crate::world::{Control, Performed, View, World};

pub struct RealWorld {
    eyes: Eyes,
    halt: Mark,
    /// Send the numbered screenshot with each look.
    pub images: bool,
    last: Option<Observation>,
    /// How each window looked when Buddy last saw it in front (no pixels),
    /// to say what changed in it while another window (a dialog) was in
    /// front.
    seen_windows: std::collections::HashMap<isize, Observation>,
    apps: Option<Vec<buddy_win::apps::App>>,
    goal: String,
    /// The windows open after the last action, and the program it acted in:
    /// a window of another program that shows up later (an app slow to
    /// start) is said at the next look. None after `open`, which opens
    /// windows on purpose.
    after_action: Option<(HashSet<isize>, String)>,
}

impl std::fmt::Debug for RealWorld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealWorld")
            .field("images", &self.images)
            .finish()
    }
}

impl RealWorld {
    /// `halt`: the task's stop mark; a stop raised after it ends every
    /// action at its next check.
    pub fn new(eyes: Eyes, halt: Mark, images: bool) -> Self {
        Self {
            eyes,
            halt,
            images,
            last: None,
            seen_windows: Default::default(),
            apps: None,
            goal: String::new(),
            after_action: None,
        }
    }

    /// Windows of programs other than `program` (the one acted in) that are
    /// open now and not in `had`, as lines for the brain (private ones
    /// without their title). By program, not process: one app's dialogs can
    /// come from another of its processes (Explorer's do).
    fn opened_elsewhere(&self, had: &HashSet<isize>, program: &str) -> Vec<String> {
        buddy_win::display::app_windows()
            .into_iter()
            .filter(|w| {
                !had.contains(&w.handle.0)
                    && !w
                        .process
                        .as_deref()
                        .is_some_and(|p| p.eq_ignore_ascii_case(program))
            })
            .map(|w| {
                let program = w.process.clone().unwrap_or_else(|| "a program".into());
                if self.eyes.is_private(&w) {
                    format!("a private window of {program}")
                } else {
                    format!("{program} \"{}\"", w.title)
                }
            })
            .collect()
    }

    fn options() -> Options {
        Options::default()
    }

    /// The other open windows a person could switch to: never private ones,
    /// whose titles may themselves be private.
    fn others(&self, front: Option<&buddy_win::WindowInfo>) -> Vec<buddy_win::WindowInfo> {
        buddy_win::display::app_windows()
            .into_iter()
            .filter(|w| front.is_none_or(|f| f.handle != w.handle))
            .filter(|w| !self.eyes.is_private(w) && !w.minimized)
            .collect()
    }
}

fn view_of(obs: &Observation, others: &[buddy_win::WindowInfo], images: bool) -> View {
    let mut texts: Vec<String> = Vec::new();
    texts.extend(obs.app_texts.iter().map(|t| t.text.clone()));
    texts.extend(obs.ocr_texts.iter().map(|t| t.text.clone()));
    for e in &obs.elements {
        texts.extend(e.details.iter().cloned());
    }
    let controls = obs
        .elements
        .iter()
        .map(|e| Control {
            id: e.id,
            role: e.role.as_str().to_owned(),
            name: e.name.clone(),
            value: e.value.clone(),
            enabled: e.enabled,
            focused: e.focused,
            password: e.password,
            dialog: e.dialog.clone(),
        })
        .collect();
    let image = if images && !obs.private {
        window_image(obs)
    } else {
        None
    };
    View {
        text: obs.describe(),
        image,
        window: obs.window.as_ref().map(|w| w.title.clone()),
        app: obs.window.as_ref().and_then(|w| w.process.clone()),
        window_class: obs.window.as_ref().map(|w| w.class.clone()),
        controls,
        texts,
        windows: others.iter().map(|w| w.title.clone()).collect(),
        private: obs.private,
        not_responding: obs.not_responding,
        notes: file_name_note(obs).into_iter().collect(),
    }
}

/// Where files are listed (Explorer, a file dialog) and Windows hides known
/// extensions, the names shown aren't the files' whole names: said, since
/// nothing on screen says it (seen live: a rename typed with the extension
/// made "beta-budget-final.csv.csv").
fn file_name_note(obs: &Observation) -> Option<String> {
    let explorer = obs
        .window
        .as_ref()
        .and_then(|w| w.process.as_deref())
        .is_some_and(|p| p.eq_ignore_ascii_case("explorer.exe"));
    let file_dialog = obs.elements.iter().any(|e| {
        e.name
            .trim_end_matches(':')
            .eq_ignore_ascii_case("file name")
    });
    ((explorer || file_dialog) && buddy_win::apps::hides_file_extensions()).then(|| {
        "File names here are shown without their extensions (a Windows setting): the file \
         \"report\" may be report.txt. A rename box holds the name without the extension, and \
         an extension typed into it becomes part of the name."
            .to_owned()
    })
}

/// The numbered screenshot of the active window as PNG, its long side at
/// most 1280 pixels (the rest of the screen is not the task's).
fn window_image(obs: &Observation) -> Option<Vec<u8>> {
    let w = obs.window.as_ref()?;
    let img = marks::render(&obs.frame, &obs.elements, obs.monitor.scale());
    let m = obs.monitor.rect;
    let x = (w.rect.x - m.x).max(0) as u32;
    let y = (w.rect.y - m.y).max(0) as u32;
    let cw = (w.rect.w.max(0) as u32).min(img.width().saturating_sub(x));
    let ch = (w.rect.h.max(0) as u32).min(img.height().saturating_sub(y));
    if cw < 8 || ch < 8 {
        return None;
    }
    let mut crop = image::DynamicImage::ImageRgba8(img).crop_imm(x, y, cw, ch);
    if crop.width().max(crop.height()) > 1280 {
        crop = crop.resize(1280, 1280, image::imageops::FilterType::Triangle);
    }
    let mut png = Vec::new();
    crop.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    Some(png)
}

fn performed(r: Report) -> Performed {
    Performed {
        summary: outcome_line(&r.outcome),
        outcome: r.outcome,
    }
}

/// What changed, in one line for the brain.
pub fn changes_line(c: &Changes) -> String {
    ch(c)
}

/// The outcome in one line for the brain.
pub fn outcome_line(o: &Outcome) -> String {
    ch_outcome(o)
}

fn ch(c: &Changes) -> String {
    if c.is_empty() {
        return "nothing changed on screen".into();
    }
    let mut parts = Vec::new();
    if let Some(w) = &c.window {
        parts.push(w.clone());
    }
    if !c.appeared.is_empty() {
        parts.push(format!("appeared: {}", c.appeared.join(", ")));
    }
    if !c.disappeared.is_empty() {
        parts.push(format!("gone: {}", c.disappeared.join(", ")));
    }
    if !c.changed.is_empty() {
        parts.push(format!("changed: {}", c.changed.join(", ")));
    }
    if let Some(f) = &c.focus {
        parts.push(format!("focus now {f}"));
    }
    if !c.text_appeared.is_empty() {
        parts.push(format!("text appeared: {}", c.text_appeared.join(" | ")));
    }
    if !c.text_gone.is_empty() {
        parts.push(format!("text gone: {}", c.text_gone.join(" | ")));
    }
    if c.clipboard {
        parts.push("the clipboard changed (something was cut or copied)".into());
    }
    let s = parts.join("; ");
    if s.chars().count() > 600 {
        format!("{}…", s.chars().take(600).collect::<String>())
    } else {
        s
    }
}

fn ch_outcome(o: &Outcome) -> String {
    match o {
        Outcome::Verified { how, changes } => format!("Verified ({how}); {}", ch(changes)),
        Outcome::Happened { changes } => {
            format!("Happened (no expectation checked); {}", ch(changes))
        }
        Outcome::NoEffect { detail } => format!("NoEffect: {detail}"),
        Outcome::Unexpected { wanted, changes } => {
            format!("Unexpected: wanted {wanted}, but {}", ch(changes))
        }
        Outcome::Interrupted { reason, changes } => {
            format!("Interrupted: {reason}; {}", ch(changes))
        }
        Outcome::Stopped { .. } => "Stopped by the person".into(),
        Outcome::Refused { reason } => format!("Refused: {reason}"),
        Outcome::NeedsAdmin { window } => format!(
            "NeedsAdmin: \"{window}\" runs as administrator; Buddy can't act in it without the person's approval"
        ),
        Outcome::StoppedResponding { changes } => format!(
            "StoppedResponding: the app stopped answering; the action may or may not have worked; {}",
            ch(changes)
        ),
    }
}

fn refused(reason: impl Into<String>) -> Performed {
    let o = Outcome::Refused {
        reason: reason.into(),
    };
    Performed {
        summary: outcome_line(&o),
        outcome: o,
    }
}

/// Runs a command (PLAN.md §7.2): its prediction holds when it exits 0 and,
/// if it said what would appear, that is in the output. The output is the
/// summary, which the mind gives the brain as data.
async fn run_command(command: &str, expect: &ExpectSpec) -> Performed {
    let cmd = command.to_owned();
    let ran = tokio::task::spawn_blocking(move || {
        crate::command::run(&cmd, std::time::Duration::from_secs(120))
    })
    .await
    .unwrap_or_else(|e| Err(e.to_string()));
    let r = match ran {
        Ok(r) => r,
        Err(e) => return refused(e),
    };
    let summary = format!(
        "exit code {}{}; output:\n{}",
        r.exit,
        if r.timed_out {
            " (ended after 2 minutes)"
        } else {
            ""
        },
        if r.output.trim().is_empty() {
            "(none)"
        } else {
            r.output.trim_end()
        }
    );
    let wanted = match &expect.expect {
        Some(hands::Expect::Appears(p)) => Some(p.clone()),
        _ => None,
    };
    let changes = Changes {
        text_appeared: vec![format!("command output ({} characters)", r.output.len())],
        ..Default::default()
    };
    let outcome = match (&wanted, r.exit == 0 && !r.timed_out) {
        (Some(p), true) if has_phrase(&r.output, p) => Outcome::Verified {
            how: format!("the output shows \"{p}\""),
            changes,
        },
        (None, true) => Outcome::Verified {
            how: "it ran and exited with code 0".into(),
            changes,
        },
        (Some(p), true) => Outcome::Unexpected {
            wanted: format!("\"{p}\" in the output"),
            changes,
        },
        (_, false) => Outcome::Unexpected {
            wanted: "exit code 0".into(),
            changes,
        },
    };
    Performed { outcome, summary }
}

impl World for RealWorld {
    fn set_goal(&mut self, goal: &str) {
        self.goal = goal.to_owned();
    }

    fn look(&mut self) -> BoxFut<'_, Result<View, String>> {
        Box::pin(async move {
            let obs = self
                .eyes
                .look(Self::options())
                .await
                .map_err(|e| e.to_string())?;
            let front = obs
                .window
                .as_ref()
                .map(|w| buddy_win::display::window_info(w.handle));
            let others = self.others(front.as_ref());
            let mut v = view_of(&obs, &others, self.images);
            if let Some((had, program)) = self.after_action.take() {
                let opened = self.opened_elsewhere(&had, &program);
                if !opened.is_empty() {
                    v.notes.push(format!(
                        "After your last action, a window of another program opened: {}. If the \
                         goal didn't ask for it, your action opened it by mistake: say so, and don't \
                         act in it.",
                        opened.join(", ")
                    ));
                }
            }
            let private: Vec<buddy_win::WindowInfo> = buddy_win::display::app_windows()
                .into_iter()
                .filter(|w| front.as_ref().is_none_or(|f| f.handle != w.handle))
                .filter(|w| self.eyes.is_private(w))
                .collect();
            let private_open = private.len();
            // A private window the goal itself names (a part of its title,
            // as the person wrote it): said plainly, no title given.
            let front_named = v.private
                && front
                    .as_ref()
                    .is_some_and(|f| names_window(&self.goal, &f.title));
            if front_named || private.iter().any(|w| names_window(&self.goal, &w.title)) {
                v.notes.push(
                    "The window this goal is about is private: Buddy doesn't read, switch to or \
                     act in it. Call cannot now, saying it is private; don't look for it elsewhere."
                        .into(),
                );
            } else if private_open > 0 {
                // Their titles stay private; that they exist is said, so a
                // goal that needs one ends instead of a search of the PC
                // (seen live).
                v.notes.push(format!(
                    "{private_open} other open window(s) are private: Buddy doesn't read, \
                     list, switch to or act in them. If the goal needs one, call cannot."
                ));
            }
            // Back in a window after another (a dialog closed): what changed
            // in it meanwhile, which the last action's outcome compared
            // against the dialog can't show (seen live: a form's "Reset."
            // went unseen, and the task reset it again and again).
            let here = obs.window.as_ref().map(|w| (w.handle.0, w.title.clone()));
            let was = self
                .last
                .as_ref()
                .and_then(|o| o.window.as_ref())
                .map(|w| w.handle.0);
            if let Some((h, title)) = &here
                && was != Some(*h)
                && let Some(prev) = self.seen_windows.get(h)
            {
                let c = hands::changes(prev, &obs);
                v.notes.push(if c.is_empty() {
                    format!("Back in \"{title}\": nothing in it changed since you were last in it.")
                } else {
                    format!(
                        "Back in \"{title}\": since you were last in it, {}.",
                        changes_line(&c)
                    )
                });
            }
            if let Some((h, _)) = here {
                if self.seen_windows.len() > 30 {
                    self.seen_windows.clear();
                }
                self.seen_windows.insert(h, obs.without_pixels());
            }
            self.last = Some(obs);
            Ok(v)
        })
    }

    fn perform<'a>(&'a mut self, action: &'a Action) -> BoxFut<'a, Performed> {
        Box::pin(async move {
            let Some(before) = self.last.take() else {
                return refused("there is no current look to act on");
            };
            // Acting in one window must not open another program (pressing a
            // file opens it; seen live): any such window is said, and the
            // step is not counted as verified.
            let program = before
                .window
                .as_ref()
                .and_then(|w| buddy_win::display::window_info(w.handle).process)
                .unwrap_or_default();
            let opens = matches!(action, Action::Open { .. });
            let had: HashSet<isize> = buddy_win::display::app_windows()
                .iter()
                .map(|w| w.handle.0)
                .collect();
            let mut p = self.perform_on(&before, action).await;
            self.last = Some(before);
            if opens {
                self.after_action = None;
                return p;
            }
            let opened = self.opened_elsewhere(&had, &program);
            if !opened.is_empty() {
                p = opened_another_program(p, &opened);
            }
            self.after_action = Some((
                buddy_win::display::app_windows()
                    .iter()
                    .map(|w| w.handle.0)
                    .collect(),
                program,
            ));
            p
        })
    }

    fn command_facts<'a>(
        &'a mut self,
        cmd: &'a str,
    ) -> BoxFut<'a, Result<crate::command::CommandFacts, String>> {
        let cmd = cmd.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || crate::command::facts(&cmd))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        })
    }

    fn command_preview<'a>(&'a mut self, cmd: &'a str) -> BoxFut<'a, Result<Vec<String>, String>> {
        let cmd = cmd.to_owned();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || crate::command::preview(&cmd))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        })
    }

    fn set_aside<'a>(&'a mut self, paths: &'a [String]) -> BoxFut<'a, Vec<(String, String)>> {
        let paths = paths.to_vec();
        Box::pin(async move {
            let Some(base) = std::env::var_os("LOCALAPPDATA") else {
                return Vec::new();
            };
            let dir = std::path::PathBuf::from(base)
                .join("Buddy")
                .join("undo")
                .join(buddy_memory::now().to_string());
            tokio::task::spawn_blocking(move || crate::command::set_aside(&paths, &dir))
                .await
                .unwrap_or_default()
        })
    }

    fn restore<'a>(
        &'a mut self,
        copy: &'a str,
        original: &'a str,
    ) -> BoxFut<'a, Result<(), String>> {
        let (c, o) = (copy.to_owned(), original.to_owned());
        Box::pin(async move {
            tokio::task::spawn_blocking(move || crate::command::restore(&c, &o))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        })
    }

    fn person_idle(&self) -> Duration {
        let _ = buddy_win::presence::start();
        buddy_win::presence::idle()
    }

    fn needs_yes(&mut self, action: &Action) -> Option<String> {
        let Action::Open { what } = action else {
            return None;
        };
        let w = what.trim().trim_matches('"');
        let l = w.to_lowercase();
        if l.starts_with("http://")
            || l.starts_with("https://")
            || w.contains(":\\")
            || w.contains(":/")
        {
            return None;
        }
        if self.apps.is_none() {
            self.apps = buddy_win::apps::list().ok();
        }
        let listed = self
            .apps
            .as_deref()
            .is_some_and(|a| buddy_win::apps::find(a, w).is_some());
        // Some of Windows' own programs act the moment they start (logoff
        // signs you out); only Start-menu apps open without asking.
        (!listed && windows_program(w).is_some())
            .then(|| format!("Run the Windows program \"{w}\", which isn't in the Start menu"))
    }
}

/// Text Buddy typed shows in the field it typed into, so "appears X" after
/// typing X proves nothing by itself (seen live: a search for a file that
/// doesn't exist was "verified" by the search box echoing the name). When
/// the phrase shows nowhere but in a field that holds the typed text, the
/// step is reported as having happened, not verified, and says why.
fn echo_only(action: &Action, r: Report) -> Performed {
    let p = &r;
    let (typed, expect) = match action {
        Action::Type { text, expect, .. } => (text.as_str(), expect),
        Action::Act {
            verb: Verb::SetText,
            text: Some(text),
            expect,
            ..
        } => (text.as_str(), expect),
        _ => return performed(r),
    };
    let Some(hands::Expect::Appears(phrase)) = &expect.expect else {
        return performed(r);
    };
    let Outcome::Verified { changes, .. } = &p.outcome else {
        return performed(r);
    };
    if !has_phrase(typed, phrase) {
        return performed(r);
    }
    let Some(after) = &p.after else {
        return performed(r);
    };
    let typed_t = typed.trim().to_lowercase();
    let elsewhere = after.elements.iter().any(|e| {
        let holds_typed = e
            .value
            .as_deref()
            .is_some_and(|v| v.to_lowercase().contains(&typed_t));
        !holds_typed
            && (has_phrase(&e.name, phrase)
                || e.value.as_deref().is_some_and(|v| has_phrase(v, phrase)))
    }) || after
        .app_texts
        .iter()
        .any(|t| has_phrase(&t.text, phrase) && !t.text.to_lowercase().contains(&typed_t));
    if elsewhere {
        return performed(r);
    }
    let outcome = Outcome::Happened {
        changes: changes.clone(),
    };
    Performed {
        summary: format!(
            "Happened, but {phrase:?} shows only in the text you typed, which is not a result; {}",
            outcome_line(&outcome)
        ),
        outcome,
    }
}

/// The step's result when it opened a window of another program: never
/// counted as verified, and said.
fn opened_another_program(p: Performed, opened: &[String]) -> Performed {
    let wanted = "only the window acted in to change".to_string();
    let outcome = match p.outcome {
        Outcome::Verified { changes, .. } | Outcome::Happened { changes } => {
            Outcome::Unexpected { wanted, changes }
        }
        o => o,
    };
    Performed {
        outcome,
        summary: format!(
            "{} It also opened a window of another program: {}. If the goal didn't ask for that, \
             it was a mistake: say so, and don't act in that window.",
            p.summary,
            opened.join(", ")
        ),
    }
}

/// Explorer shows file names without known extensions (a Windows setting),
/// and its rename box then holds the name without it: an extension typed
/// there becomes part of the name ("a.csv" makes "a.csv.csv"), and the
/// screen afterwards shows exactly the name that was meant, so nothing
/// on screen can catch it (seen live, twice, with a false "done"). Buddy
/// refuses it and says what to type. A box whose text already has an
/// extension (the setting is off for it) is left alone.
fn extension_into_bare_name(before: &Observation, action: &Action) -> Option<String> {
    let (control, text) = match action {
        Action::Type { control, text, .. } => (*control, text.trim()),
        Action::Act {
            control,
            verb: Verb::SetText,
            text: Some(text),
            ..
        } => (*control, text.trim()),
        _ => return None,
    };
    let explorer = before
        .window
        .as_ref()
        .and_then(|w| w.process.as_deref())
        .is_some_and(|p| p.eq_ignore_ascii_case("explorer.exe"));
    if !explorer {
        return None;
    }
    let e = before.elements.iter().find(|e| e.id == control)?;
    if e.role != buddy_core::Role::Edit {
        return None;
    }
    let current = e.value.as_deref().unwrap_or(&e.name).trim();
    // A rename box: it holds the name of an item listed on screen.
    let renaming = !current.is_empty()
        && before
            .elements
            .iter()
            .any(|o| o.id != control && o.name.trim() == current);
    if !renaming || extension(current).is_some() {
        return None;
    }
    let ext = extension(text)?;
    if !buddy_win::apps::hides_file_extensions() {
        return None;
    }
    let bare = &text[..text.len() - ext.len() - 1];
    Some(format!(
        "this box holds the file's name without its extension (Windows hides known \
         extensions), so \"{text}\" would make the name end in \".{ext}.{ext}\" or similar; \
         type \"{bare}\": the extension is kept"
    ))
}

/// Whether the goal names this window: a part of its title (split at the
/// " - " apps put between document and app), of at least 3 letters, is a
/// phrase of the goal.
fn names_window(goal: &str, title: &str) -> bool {
    !goal.is_empty()
        && title
            .replace(" \u{2014} ", " - ")
            .replace(" | ", " - ")
            .split(" - ")
            .map(str::trim)
            .filter(|p| p.chars().filter(|c| c.is_alphabetic()).count() >= 3)
            .any(|p| has_phrase(goal, p))
}

/// A file extension at the end of a name: 1 to 5 letters or digits after
/// the last dot, with something before it.
fn extension(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.trim().is_empty()
        && (1..=5).contains(&ext.len())
        && ext.chars().all(|c| c.is_ascii_alphanumeric())
        && ext.chars().any(|c| c.is_ascii_alphabetic()))
    .then_some(ext)
}

impl RealWorld {
    async fn perform_on(&mut self, before: &Observation, action: &Action) -> Performed {
        if let Some(why) = extension_into_bare_name(before, action) {
            return refused(why);
        }
        let halt = self.halt;
        let e = |s: &ExpectSpec| s.expect.clone();
        let h = &self.eyes;
        match action {
            Action::Act {
                control,
                verb,
                text,
                expect,
            } => {
                let verb = match verb {
                    Verb::Press => buddy_win::Verb::Press,
                    Verb::Toggle => buddy_win::Verb::Toggle,
                    Verb::Select => buddy_win::Verb::Select,
                    Verb::Open => buddy_win::Verb::Open,
                    Verb::Expand => buddy_win::Verb::Expand,
                    Verb::Collapse => buddy_win::Verb::Collapse,
                    Verb::Focus => buddy_win::Verb::Focus,
                    Verb::ScrollIntoView => buddy_win::Verb::ScrollIntoView,
                    Verb::SetText => buddy_win::Verb::SetText(text.clone().unwrap_or_default()),
                };
                echo_only(action, h.act(before, *control, verb, e(expect), halt).await)
            }
            Action::Type {
                control,
                text,
                expect,
            } => {
                // A new line is Enter, pressed after the text.
                let (line, enter) = match text.strip_suffix('\n') {
                    Some(t) => (t.replace('\n', " "), true),
                    None => (text.replace('\n', " "), false),
                };
                let first = if line.is_empty() {
                    None
                } else {
                    let r = h
                        .type_text(
                            before,
                            Some(*control),
                            &line,
                            if enter { None } else { e(expect) },
                            halt,
                        )
                        .await;
                    let ok = matches!(
                        r.outcome,
                        Outcome::Verified { .. } | Outcome::Happened { .. }
                    );
                    if !enter || !ok {
                        return echo_only(action, r);
                    }
                    r.after
                };
                let base = first.as_ref().unwrap_or(before);
                performed(
                    h.press_keys(base, Some(*control), "enter", e(expect), halt)
                        .await,
                )
            }
            Action::Keys { keys, expect } => {
                performed(h.press_keys(before, None, keys, e(expect), halt).await)
            }
            Action::Point {
                at,
                gesture,
                expect,
            } => {
                let target = match at {
                    Spot::Control(c) => Target::Element(*c),
                    Spot::InWindow { x, y } => Target::InWindow { x: *x, y: *y },
                };
                let g = match gesture {
                    Gesture::Click => G::click(target),
                    Gesture::DoubleClick => G::Click {
                        at: target,
                        button: Button::Left,
                        count: 2,
                        keys: buddy_core::Modifiers::NONE,
                    },
                    Gesture::RightClick => G::Click {
                        at: target,
                        button: Button::Right,
                        count: 1,
                        keys: buddy_core::Modifiers::NONE,
                    },
                    Gesture::Hover => G::Hover {
                        path: vec![target],
                        rest_ms: 600,
                    },
                };
                performed(h.pointer(before, g, e(expect), halt).await)
            }
            Action::Scroll {
                control,
                down,
                until,
            } => {
                let at = match control {
                    Some(c) => Target::Element(*c),
                    None => Target::InWindow { x: 500, y: 500 },
                };
                match until {
                    Some(p) => performed(h.wheel_until(before, at, *down, p, 25, halt).await),
                    None => {
                        let g = G::Wheel {
                            at,
                            down: if *down { 5 } else { -5 },
                            right: 0,
                            keys: buddy_core::Modifiers::NONE,
                        };
                        performed(h.pointer(before, g, None, halt).await)
                    }
                }
            }
            Action::Open { what } => self.open(before, what).await,
            Action::Run { command, expect } => run_command(command, expect).await,
            Action::Switch { window } => self.switch(before, window).await,
            Action::Wait { expect, seconds } => self.wait(before, expect, *seconds).await,
            Action::Ask { .. } | Action::Done { .. } | Action::Cannot { .. } => {
                refused("not an action on the PC")
            }
        }
    }

    /// Opens an app, file, folder or web address, and checks that a window
    /// for it came to the front.
    async fn open(&mut self, before: &Observation, what: &str) -> Performed {
        let what = what.trim().trim_matches('"');
        let lower = what.to_lowercase();
        let is_web = lower.starts_with("http://") || lower.starts_with("https://");
        let is_path = what.contains(":\\") || what.starts_with("\\\\") || what.contains(":/");
        let (target, label) = if is_web || is_path {
            if is_path && !is_web && !std::path::Path::new(what).exists() {
                return refused(format!("there is no file or folder at {what}"));
            }
            (what.to_owned(), what.to_owned())
        } else {
            if self.apps.is_none() {
                self.apps = buddy_win::apps::list().ok();
            }
            let found = self
                .apps
                .as_deref()
                .and_then(|a| buddy_win::apps::find(a, what))
                .cloned();
            match found {
                Some(app) => (format!("shell:AppsFolder\\{}", app.id), app.name),
                None => match windows_program(what) {
                    // One of Windows' own programs, not in the Start menu.
                    Some(p) => (p, what.to_owned()),
                    None => {
                        return refused(format!(
                            "there is no app called \"{what}\" in the Start menu"
                        ));
                    }
                },
            }
        };
        let had: Vec<isize> = buddy_win::display::app_windows()
            .iter()
            .map(|w| w.handle.0)
            .collect();
        if let Err(e) = buddy_win::apps::shell_open(&target) {
            return refused(e);
        }
        // Watch for its window: new, or brought to the front.
        let until = Instant::now() + Duration::from_secs(15);
        let front_before = before.window.as_ref().map(|w| w.handle.0);
        loop {
            if self.halt.stopped() {
                return Performed {
                    summary: "Stopped by the person".into(),
                    outcome: Outcome::Stopped {
                        changes: Changes::default(),
                    },
                };
            }
            let now = buddy_win::display::app_windows();
            let new = now.iter().find(|w| !had.contains(&w.handle.0));
            let front = buddy_win::display::foreground_window();
            let fronted = front
                .as_ref()
                .filter(|f| Some(f.handle.0) != front_before && !f.title.is_empty());
            if let Some(w) = new.or(fronted) {
                // A new app's window shows before its controls do (seen
                // live: Calculator looked empty, and the brain reopened it):
                // wait until its controls stop changing.
                self.settle(Duration::from_secs(6)).await;
                let o = Outcome::Verified {
                    how: format!("\"{}\" opened", w.title),
                    changes: Changes {
                        window: Some(w.title.clone()),
                        ..Default::default()
                    },
                };
                return Performed {
                    summary: format!(
                        "Verified: opened {label}; the front window is now \"{}\"",
                        w.title
                    ),
                    outcome: o,
                };
            }
            if Instant::now() >= until {
                let o = Outcome::NoEffect {
                    detail: format!(
                        "Windows was asked to open {label}, but no window for it appeared within 15 s"
                    ),
                };
                return Performed {
                    summary: outcome_line(&o),
                    outcome: o,
                };
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    /// Waits until the front window's controls stop changing (two looks in
    /// a row with the same controls), up to `max`.
    async fn settle(&self, max: Duration) {
        let until = Instant::now() + max;
        let opts = Options {
            ocr: false,
            ..Self::options()
        };
        let mut last: Option<Vec<String>> = None;
        while Instant::now() < until && !self.halt.stopped() {
            tokio::time::sleep(Duration::from_millis(300)).await;
            let Ok(o) = self.eyes.look(opts).await else {
                continue;
            };
            let now: Vec<String> = o
                .elements
                .iter()
                .map(|e| format!("{} {}", e.role.as_str(), e.name))
                .collect();
            if !now.is_empty() && last.as_ref() == Some(&now) {
                return;
            }
            last = Some(now);
        }
    }

    /// Brings the open window whose title holds `wanted` to the front.
    async fn switch(&mut self, before: &Observation, wanted: &str) -> Performed {
        let front = before
            .window
            .as_ref()
            .map(|w| buddy_win::display::window_info(w.handle));
        let all = self.others(front.as_ref());
        let pick = all
            .iter()
            .find(|w| w.title.eq_ignore_ascii_case(wanted.trim()))
            .or_else(|| all.iter().find(|w| has_phrase(&w.title, wanted)))
            .or_else(|| {
                let l = wanted.to_lowercase();
                all.iter().find(|w| w.title.to_lowercase().contains(&l))
            });
        let Some(w) = pick else {
            return refused(format!("no open window is called \"{wanted}\""));
        };
        if let Err(e) = self.eyes.bring_to_front(w.handle).await {
            return refused(format!(
                "Windows would not bring \"{}\" to the front: {e}",
                w.title
            ));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let now = buddy_win::display::foreground_window();
        let o = if now.as_ref().is_some_and(|f| f.handle == w.handle) {
            Outcome::Verified {
                how: format!("\"{}\" is in front", w.title),
                changes: Changes {
                    window: Some(w.title.clone()),
                    ..Default::default()
                },
            }
        } else {
            Outcome::NoEffect {
                detail: format!("\"{}\" did not come to the front", w.title),
            }
        };
        Performed {
            summary: outcome_line(&o),
            outcome: o,
        }
    }

    /// Looks every half second until `expect` holds (or, with none, until
    /// the screen changes), up to `seconds`.
    async fn wait(&mut self, before: &Observation, expect: &ExpectSpec, seconds: u32) -> Performed {
        let until = Instant::now() + Duration::from_secs(seconds as u64);
        let opts = Options {
            ocr: false,
            ..Self::options()
        };
        loop {
            if self.halt.stopped() {
                return Performed {
                    summary: "Stopped by the person".into(),
                    outcome: Outcome::Stopped {
                        changes: Changes::default(),
                    },
                };
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
            let Ok(now) = self.eyes.look(opts).await else {
                continue;
            };
            let changes = hands::changes(before, &now);
            let o = match &expect.expect {
                Some(x) if holds(x, before, &now) => Some(Outcome::Verified {
                    how: format!("{x:?} after waiting"),
                    changes,
                }),
                None if !changes.is_empty() => Some(Outcome::Happened { changes }),
                _ => None,
            };
            if let Some(o) = o {
                return Performed {
                    summary: outcome_line(&o),
                    outcome: o,
                };
            }
            if Instant::now() >= until {
                let o = Outcome::NoEffect {
                    detail: format!("waited {seconds} s; it did not show"),
                };
                return Performed {
                    summary: outcome_line(&o),
                    outcome: o,
                };
            }
        }
    }
}

/// Whether `expect` is true of the screen now (for `wait`: something that
/// is already there counts; it need not newly appear).
fn holds(expect: &hands::Expect, before: &Observation, now: &Observation) -> bool {
    use hands::Expect as E;
    let mentions = |o: &Observation, p: &str| {
        o.elements
            .iter()
            .any(|e| has_phrase(&e.name, p) || e.value.as_deref().is_some_and(|v| has_phrase(v, p)))
            || o.app_texts.iter().any(|t| has_phrase(&t.text, p))
            || o.ocr_texts.iter().any(|t| has_phrase(&t.text, p))
    };
    match expect {
        E::Window(p) => now.window.as_ref().is_some_and(|w| has_phrase(&w.title, p)),
        E::Appears(p) => mentions(now, p),
        E::Disappears(p) => !mentions(now, p),
        E::Value { of, is } => now.elements.iter().any(|e| {
            e.name.trim().eq_ignore_ascii_case(of.trim())
                && e.value
                    .as_deref()
                    .is_some_and(|v| v.trim().eq_ignore_ascii_case(is.trim()))
        }),
        E::Focus(p) => now
            .elements
            .iter()
            .any(|e| e.focused && has_phrase(&format!("{} \"{}\"", e.role.as_str(), e.name), p)),
        E::Changed(_) | E::Gains { .. } => hands::met(expect, before, now),
    }
}

/// A program of Windows' own (in the Windows folder) by its bare name, e.g.
/// "notepad": opened even when the Start menu doesn't list it. Nothing
/// outside the Windows folder is run this way.
fn windows_program(name: &str) -> Option<String> {
    let n = name.trim().to_lowercase();
    if n.is_empty()
        || !n
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    let win = std::env::var_os("WINDIR")?;
    let win = std::path::PathBuf::from(win);
    [win.join("System32"), win.clone()]
        .into_iter()
        .map(|d| d.join(format!("{n}.exe")))
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_step_that_opens_another_program_is_never_verified() {
        let p = Performed {
            outcome: Outcome::Verified {
                how: "x".into(),
                changes: Changes::default(),
            },
            summary: "Selected beta-budget.".into(),
        };
        let p = opened_another_program(p, &["Code.exe \"beta-budget.csv\"".into()]);
        assert!(
            matches!(p.outcome, Outcome::Unexpected { .. }),
            "{:?}",
            p.outcome
        );
        assert!(p.summary.contains("Code.exe"), "{}", p.summary);
        let r = Performed {
            outcome: Outcome::Refused {
                reason: "no".into(),
            },
            summary: "s".into(),
        };
        let r = opened_another_program(r, &["x".into()]);
        assert!(matches!(r.outcome, Outcome::Refused { .. }));
    }
    use super::{Changes, Outcome, Performed, extension, names_window, opened_another_program};

    #[test]
    fn a_goal_names_a_window_by_part_of_its_title() {
        assert!(names_window(
            "In Bench Form, turn on Express shipping",
            "Bench Form"
        ));
        assert!(names_window("Reply in Slack to Sam", "General - Slack"));
        assert!(!names_window("Open the calculator", "Bench Form"));
        assert!(!names_window("", "Bench Form"));
        assert!(
            !names_window("Make a PDF of it", "A - PD"),
            "parts under 3 letters don't count"
        );
    }

    #[test]
    fn extensions_are_told_from_names_with_dots() {
        assert_eq!(extension("beta-budget-final.csv"), Some("csv"));
        assert_eq!(extension("report.docx"), Some("docx"));
        assert_eq!(extension("photo.JPEG"), Some("JPEG"));
        assert_eq!(extension("beta-budget"), None);
        assert_eq!(
            extension("version 2.0"),
            None,
            "digits only: not an extension"
        );
        assert_eq!(extension(".gitignore"), None, "nothing before the dot");
        assert_eq!(extension("notes.backup-old"), None);
        assert_eq!(extension("archive.tar.gz"), Some("gz"));
    }
}
